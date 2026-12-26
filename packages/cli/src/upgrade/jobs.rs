//! Upgrade receipts live on the host that owns the executable, even if the
//! subscription store uses Redis. A web restart cannot take the worker with it.
use super::Upgrade;
use crate::platform::{Progress, require_linux};
use anyhow::{Context, Result, ensure};
use miobridge_core::{StateStore, runtime::read_optional};
use miobridge_protocol::VERSION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    os::unix::process::CommandExt,
    path::Path,
    process::{self, Command, Stdio},
    sync::Arc,
};
use tokio::sync::mpsc;
use uuid::Uuid;

const KEY: &str = "jobs/main-upgrade.json";
const INSTALL: &str = "jobs/main-upgrade-install";

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Running,
    Failed,
    Installed,
    Manual,
    Partial,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    id: String,
    target_version: String,
    state: State,
    message: String,
    log: Vec<String>,
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    process_start: Option<String>,
}

fn identity(pid: u32) -> io::Result<Option<String>> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let info = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields = info
        .rsplit_once(')')
        .map(|(_, rest)| rest.trim())
        .unwrap_or_default();
    if fields.starts_with("Z ") {
        return Err(io::ErrorKind::NotFound.into());
    }
    let start = fields
        .split_whitespace()
        .nth(19)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(Some(format!("{}/{start}", boot.trim())))
}
impl Task {
    fn new(target: &str) -> Self {
        let message = "正在启动主控升级".to_owned();
        Self {
            id: Uuid::new_v4().to_string(),
            target_version: target.to_owned(),
            state: State::Running,
            log: vec![message.clone()],
            message,
            pid: process::id(),
            process_start: None,
        }
    }
    fn record(&mut self, state: State, message: String) {
        self.state = state;
        self.message = message.clone();
        if self.log.len() >= 200 {
            self.log.drain(..self.log.len() - 199);
        }
        self.log.push(message);
    }
    fn alive(&self) -> Result<bool> {
        if self.pid == 0 || self.pid > i32::MAX as u32 {
            return Ok(false);
        }
        // SAFETY: positive PID and signal 0 only query process existence.
        if unsafe { libc::kill(self.pid as i32, 0) } != 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::ESRCH | libc::EPERM)) {
                return Ok(false);
            }
            return Err(err.into());
        }
        match identity(self.pid) {
            Ok(now) => Ok(self.process_start.is_none() || self.process_start == now),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
    fn public(&self) -> Value {
        json!({"id":self.id,"targetVersion":self.target_version,"state":self.state,"message":self.message,"log":self.log})
    }
}

fn status(task: Option<&Task>) -> Value {
    json!({"currentVersion":VERSION,"task":task.map(Task::public)})
}

fn launch(path: &Path, task: &Task, managed: bool) -> Result<u32> {
    require_linux().context("Web 升级需要使用 Linux 发行版 miobridge 启动控制台")?;
    let mut command = if managed {
        let mut cmd = Command::new("systemd-run");
        cmd.args(["--user", "--scope", "--quiet", "--"]).arg(path);
        cmd
    } else {
        Command::new(path)
    };
    command
        .arg("upgrade")
        .env("MIOBRIDGE_UPGRADE_TASK", &task.id)
        .env("MIOBRIDGE_VERSION", &task.target_version)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and runs only in the child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}
async fn claim(store: &StateStore, id: &str, version: &str) -> Result<()> {
    let _lock = store.lock(KEY).await?;
    let mut task = store.read::<Task>(KEY).await?.context("未找到升级任务")?;
    ensure!(
        task.id == id && task.target_version == version && task.state == State::Running,
        "升级任务与当前记录不一致"
    );
    task.pid = process::id();
    task.process_start = identity(task.pid)?;
    store.write(KEY, &task).await
}
async fn record(store: &StateStore, id: &str, state: State, message: String) -> Result<()> {
    let _lock = store.lock(KEY).await?;
    let mut task = store.read::<Task>(KEY).await?.context("未找到升级任务")?;
    ensure!(
        task.id == id && task.pid == process::id() && task.state == State::Running,
        "升级任务与当前记录不一致"
    );
    task.record(state, message);
    store.write(KEY, &task).await
}

impl Upgrade {
    // Readers, worker claims and new starts all hold KEY during recovery.
    async fn recover(&self) -> Result<Option<Task>> {
        let Some(mut task) = self.store.read::<Task>(KEY).await? else {
            return Ok(None);
        };
        match task.state {
            State::Running if !task.alive()? => {
                task.record(
                    State::Failed,
                    "升级进程已中断，请核对当前版本和任务日志。".to_owned(),
                );
                self.store.write(KEY, &task).await?;
            }
            State::Installed | State::Manual | State::Partial => {
                let path = self.daemon.cli.with_file_name(".miobridge-cli-version");
                if read_optional(&path)?.is_some_and(|s| s.trim() != task.target_version) {
                    return Ok(None);
                }
            }
            _ => {}
        }
        Ok(Some(task))
    }
    pub async fn get(&self) -> Result<Value> {
        let _lock = self.store.lock(KEY).await?;
        Ok(status(self.recover().await?.as_ref()))
    }
    pub async fn start(&self, target: &str) -> Result<Value> {
        let current = self.get().await?;
        if current["task"]["state"] == "running" {
            return Ok(current);
        }
        ensure!(
            self.check().await? == target,
            "目标版本已变化，请重新检查更新"
        );
        let _lock = self.store.lock(KEY).await?;
        let previous = self.recover().await?;
        if let Some(ref last) = previous
            && (last.state == State::Running
                || (last.target_version == target && last.state != State::Failed))
        {
            return Ok(status(Some(last)));
        }
        let retry =
            previous.is_some_and(|t| t.target_version == target && t.state == State::Failed);
        ensure!(target != VERSION || retry, "当前已是目标版本");
        let mut task = Task::new(target);
        let managed = self.daemon.status().await.state == "running";
        match launch(&self.daemon.cli, &task, managed) {
            Ok(pid) => {
                task.pid = pid;
                task.process_start = identity(pid).unwrap_or(None);
            }
            Err(error) => task.record(State::Failed, error.to_string()),
        }
        self.store.write(KEY, &task).await?;
        Ok(status(Some(&task)))
    }
    pub async fn run(&self) -> Result<String> {
        let (Ok(id), Ok(target)) = (
            env::var("MIOBRIDGE_UPGRADE_TASK"),
            env::var("MIOBRIDGE_VERSION"),
        ) else {
            let _lock = self.store.lock(INSTALL).await?;
            let (state, message) = self.install(false, Arc::new(|s| println!("{s}"))).await?;
            ensure!(state != State::Partial, "{message}");
            return Ok(message);
        };
        claim(&self.store, &id, &target).await?;
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let store = self.store.clone();
        let key = id.clone();
        let writer = tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                record(&store, &key, State::Running, message).await?;
            }
            Ok::<_, anyhow::Error>(())
        });
        let progress: Progress = Arc::new(move |s| {
            let _ = tx.send(s);
        });
        let result = async {
            let _lock = self.store.lock(INSTALL).await?;
            self.install(true, progress).await
        }
        .await;
        writer.await??;
        let (state, message) = result.unwrap_or_else(|e| (State::Failed, format!("{e:#}")));
        record(&self.store, &id, state, message.clone()).await?;
        ensure!(
            !matches!(state, State::Failed | State::Partial),
            "{message}"
        );
        Ok(message)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use miobridge_core::{MioBridgeCore, RuntimePaths};
    use tempfile::tempdir;
    #[tokio::test]
    async fn crash_recovery_does_not_expose_process_identity_or_superseded_installs() {
        let dir = tempdir().unwrap();
        let store = StateStore::local(dir.path());
        let core = MioBridgeCore::new(RuntimePaths::new(dir.path()), store.clone()).unwrap();
        let mut upgrade = Upgrade::new(Arc::new(core)).unwrap();
        upgrade.daemon.cli = dir.path().join("miobridge");
        let mut task = Task::new("4.0.0");
        task.process_start = Some("different-boot/0".into());
        store.write(KEY, &task).await.unwrap();
        let receipt = upgrade.get().await.unwrap();
        assert_eq!(receipt["task"]["state"], "failed");
        assert!(receipt["task"].get("pid").is_none());
        assert!(receipt["task"].get("processStart").is_none());
        assert!(claim(&store, &task.id, "4.0.0").await.is_err());
        task.state = State::Manual;
        store.write(KEY, &task).await.unwrap();
        fs::write(dir.path().join(".miobridge-cli-version"), "3.0.0\n").unwrap();
        assert!(upgrade.get().await.unwrap()["task"].is_null());
    }
    #[tokio::test]
    async fn workers_must_claim_the_current_receipt_and_keep_only_200_log_entries() {
        let dir = tempdir().unwrap();
        let store = StateStore::local(dir.path());
        let mut task = Task::new("2.0.0");
        for i in 0..300 {
            task.record(State::Running, format!("progress {i}"));
        }
        store.write(KEY, &task).await.unwrap();
        assert!(claim(&store, &task.id, "1.0.0").await.is_err());
        claim(&store, &task.id, "2.0.0").await.unwrap();
        assert!(
            record(&store, "stale", State::Installed, "oops".into())
                .await
                .is_err()
        );
        record(&store, &task.id, State::Installed, "success".into())
            .await
            .unwrap();
        let task = store.read::<Task>(KEY).await.unwrap().unwrap();
        assert_eq!(task.log.len(), 200);
        assert_eq!(task.log[0], "progress 101");
        assert_eq!(task.log[199], "success");
        assert!(task.alive().unwrap());
    }
}
