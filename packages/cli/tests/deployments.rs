use anyhow::{Result, bail};
use async_trait::async_trait;
use miobridge::{
    deployments::Deployments,
    remote::{Output, Remote, Session, Target, Transport},
    subscriptions::Jobs,
};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore,
    nodes::{AgentClient, Node},
};
use miobridge_protocol::{VERSION, now_ms};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Machine {
    live: usize,
    fail_connection: bool,
    wrong_version: bool,
    fail_start: bool,
    stalled: bool,
    installed: bool,
    calls: Vec<String>,
    public_checks: usize,
}
#[derive(Clone, Default)]
struct Host {
    data: Arc<Mutex<Machine>>,
    probe: Arc<Notify>,
    resume: Arc<Notify>,
}
#[async_trait]
impl Transport for Host {
    async fn connect(
        &self,
        target: &mut Target,
        _: Duration,
        _: Duration,
    ) -> Result<Box<dyn Session>> {
        let mut s = self.data.lock().unwrap();
        if s.fail_connection {
            bail!("login failed agent-secret temp-password")
        }
        s.live += 1;
        target.host_key = "pinned".into();
        Ok(Box::new(self.clone()))
    }
}
impl Drop for Machine {
    fn drop(&mut self) {
        debug_assert_eq!(self.live, 0);
    }
}
#[async_trait]
impl Session for Host {
    async fn close(self: Box<Self>) -> Result<()> {
        self.data.lock().unwrap().live -= 1;
        Ok(())
    }
    async fn run(&self, cmd: &str, _: Option<&str>) -> Result<Output> {
        let probe = cmd.contains("url [name]");
        let stalled = self.data.lock().unwrap().stalled;
        if stalled && probe {
            self.probe.notify_one();
            self.resume.notified().await;
        }
        let mut state = self.data.lock().unwrap();
        state.calls.push(cmd.to_owned());
        let result = |text: &str| {
            Ok(Output {
                stdout: text.to_owned(),
                ..Default::default()
            })
        };
        let failure = |text: &str| {
            Ok(Output {
                code: 1,
                stderr: text.into(),
                ..Default::default()
            })
        };
        if cmd == "id -un" {
            return result("user");
        }
        if cmd == "printf %s \"$HOME\"" {
            return result("/home/user");
        }
        if cmd == "uname -m" {
            return result("aarch64");
        }
        if cmd.contains("loginctl show-user") {
            return result("yes");
        }
        if cmd.starts_with("test -x /usr/local/bin/miobridge-agent") {
            return failure("");
        }
        if cmd.contains("journalctl") {
            return result("invalid config agent-secret password=temp-password");
        }
        if cmd.contains("is-active") {
            return result("failed");
        }
        if state.fail_start && cmd.contains("daemon-reload") {
            return failure("invalid config agent-secret");
        }
        if probe {
            return if state.installed {
                result("Xray 1.1")
            } else {
                failure("missing")
            };
        }
        if cmd.starts_with("test -r") && cmd.contains("private.json") {
            return failure("");
        }
        if cmd.contains("install.sh") {
            state.installed = true;
        }
        if cmd.contains("uninstall") {
            state.installed = false;
        }
        result("")
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    service: Deployments,
    host: Host,
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = StateStore::local(root);
        state
            .set("config.yaml", "subscription:\n  auto_regenerate: false\n")
            .await
            .unwrap();
        let mut core = MioBridgeCore::new(RuntimePaths::new(root), state).unwrap();
        let host = Host::default();
        let observed = host.clone();
        core.agent = AgentClient::with_transport(Arc::new(move |_, path| {
            let data = observed.data.clone();
            Box::pin(async move {
                let mut s = data.lock().unwrap();
                assert_eq!(s.live, 0);
                assert_eq!(path, "/health");
                s.public_checks += 1;
                Ok(json!({"status":"healthy","version":if s.wrong_version{"0.1.0"}else{VERSION}}))
            })
        }))
        .unwrap();
        for id in ["first", "second"] {
            let node = Node::parse(&json!({"name":id,"id":id,"host":format!("{id}.example"),
                "secret":"agent-secret","ssh":{"user":"alice","credentialRef":format!("ssh-credentials/{id}"),"authMethod":"password","hostKey":""},
                "kernels":[{"type":"xray","configPath":"/etc/xray/custom.json"},{"type":"v2ray","configPath":"/etc/v2ray/private.json"}]}))
            .unwrap();
            core.repository.add(node).await.unwrap();
            core.state
                .set(&format!("ssh-credentials/{id}"), "temp-password")
                .await
                .unwrap();
        }
        let core = Arc::new(core);
        let mut remote = Remote::new(core.clone());
        remote.acceptance.stabilization = Duration::ZERO;
        remote.transport = Arc::new(host.clone());
        let service = Deployments::new(remote, Jobs::new(core));
        Self {
            _dir: dir,
            service,
            host,
        }
    }
    async fn start(&self, node: &str, kind: &str, op: &str, key: &str) -> String {
        self.service
            .start(node, kind, op, &json!({"idempotencyKey":key}))
            .await
            .unwrap()["taskId"]
            .as_str()
            .unwrap()
            .into()
    }
    async fn wait(&self, id: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let v = self.service.require(id).await.unwrap();
                if matches!(
                    v["status"].as_str(),
                    Some("error" | "success" | "cancelled")
                ) {
                    return v;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("task did not finish")
    }
}
#[tokio::test]
async fn agent_install_pins_the_host_and_monitors_only_readable_existing_kernels() {
    let f = Fixture::new().await;
    f.host.data.lock().unwrap().installed = true;
    let task = f.start("first", "agent", "install", "deploy").await;
    let result = f.wait(&task).await;
    assert_eq!(result["status"], "success", "{result}");
    assert_eq!(result["afterVersion"], VERSION);
    let node = f
        .service
        .remote
        .core
        .repository
        .find("first")
        .await
        .unwrap();
    assert_eq!(node.ssh["hostKey"], "pinned");
    assert_eq!(node.ssh["credentialRef"], "ssh-credentials/first");
    assert_eq!(node.kernels.len(), 1);
    assert_eq!(
        node.kernels[0].config_path.as_deref(),
        Some("/etc/xray/custom.json")
    );
    assert_eq!(node.agent["status"], "running");
    let progress = f.service.progress("first").await.unwrap().unwrap();
    assert_eq!(node.agent["deploymentId"], progress["deploymentId"]);
    assert_eq!(progress["status"], "success");
    let s = f.host.data.lock().unwrap();
    assert_eq!(s.public_checks, 1);
    assert!(s.calls.iter().any(|cmd| cmd.contains("linux-arm64.gz")));
    assert!(!s.calls.iter().any(|cmd| cmd.contains("install.sh")));
}
#[tokio::test]
async fn cancellation_during_precheck_blocks_remote_writes_and_preserves_ordered_events() {
    let f = Fixture::new().await;
    f.host.data.lock().unwrap().stalled = true;
    let id = f.start("first", "xray", "install", "same").await;
    f.host.probe.notified().await;
    assert_eq!(f.start("first", "xray", "install", "same").await, id);
    assert!(
        f.service
            .start("first", "agent", "uninstall", &Value::Null)
            .await
            .is_err()
    );
    assert!(
        f.service
            .start("first", "xray", "repair", &Value::Null)
            .await
            .is_err()
    );
    assert_eq!(f.service.cancel(&id).await.unwrap()["status"], "cancelled");
    f.host.data.lock().unwrap().stalled = false;
    f.host.resume.notify_one();
    let other = f.start("second", "xray", "install", "same").await;
    assert_ne!(other, id);
    assert_eq!(f.wait(&other).await["status"], "success");
    assert_eq!(f.wait(&id).await["status"], "cancelled");
    let events = f.service.events(&id, "00000001").await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["status"], "cancelled");
    assert_eq!(
        f.host
            .data
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|s| s.contains("install.sh"))
            .count(),
        1
    );
    assert!(f.service.log(&id).await.unwrap().contains("CANCELLED"));
    assert_eq!(
        f.service
            .list(&["second"])
            .await
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        1
    );
}
#[tokio::test]
async fn failed_signed_health_can_retry_without_creating_another_node() {
    let f = Fixture::new().await;
    f.host.data.lock().unwrap().wrong_version = true;
    let id = f.start("first", "agent", "install", "key").await;
    let task = f.wait(&id).await;
    assert_eq!(task["errorCode"], "VERSION_MISMATCH");
    assert_eq!(
        f.service
            .remote
            .core
            .repository
            .find("first")
            .await
            .unwrap()
            .agent["status"],
        "error"
    );
    let logs = f.service.log(&id).await.unwrap();
    for sensitive in ["agent-secret", "temp-password"] {
        assert!(!task.to_string().contains(sensitive));
        assert!(!logs.contains(sensitive));
    }
    f.host.data.lock().unwrap().wrong_version = false;
    let retry = f.service.retry(&id).await.unwrap();
    let retried = f.wait(retry["taskId"].as_str().unwrap()).await;
    assert_eq!(retried["retryOf"], id);
    assert_eq!(retried["status"], "success");
    assert_eq!(
        f.service
            .remote
            .core
            .repository
            .list(false)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        f.service
            .retry(retry["taskId"].as_str().unwrap())
            .await
            .is_err()
    );
}
#[tokio::test]
async fn failed_start_keeps_diagnostics_and_connection_failures_are_redacted() {
    for code in ["SERVICE_NOT_STARTED", "DEPLOYMENT_FAILED"] {
        let f = Fixture::new().await;
        {
            let mut s = f.host.data.lock().unwrap();
            s.fail_connection = code == "DEPLOYMENT_FAILED";
            s.fail_start = !s.fail_connection;
        }
        let id = f.start("first", "agent", "install", "x").await;
        let item = f.wait(&id).await;
        assert_eq!(item["errorCode"], code, "{item}");
        assert!(
            !item.to_string().contains("agent-secret")
                && !item.to_string().contains("temp-password")
        );
        if code == "SERVICE_NOT_STARTED" {
            assert!(item["message"].as_str().unwrap().contains("invalid config"));
        }
    }
}
#[tokio::test]
async fn service_restart_resumes_pending_reports_interrupted_and_prunes_expired_history() {
    let f = Fixture::new().await;
    let store = &f.service.remote.core.state;
    for (id, status) in [
        ("run", "running"),
        ("queued", "pending"),
        ("expired", "success"),
    ] {
        let mut data = json!({"taskId":id,"nodeId":"first","component":"xray","operation":"install","status":status,"step":"install"});
        if id == "expired" {
            data["finishedAt"] = (now_ms() - 40 * 86400000i64).into();
        }
        store
            .write(&format!("deployment-tasks/{id}.json"), &data)
            .await
            .unwrap();
    }
    store
        .set("deployment-events/expired/00000001.json", "{}")
        .await
        .unwrap();
    assert_eq!(
        f.service.require("run").await.unwrap()["step"],
        "installing"
    );
    f.service.recover().await.unwrap();
    f.service.recover().await.unwrap();
    assert_eq!(f.wait("run").await["errorCode"], "TASK_INTERRUPTED");
    assert_eq!(f.wait("queued").await["status"], "success");
    assert!(
        store
            .keys("deployment-events/expired/")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(f.service.get("expired").await.unwrap().is_none());
    assert!(
        f.service
            .start("first", "mihomo", "install", &Value::Null)
            .await
            .is_err()
    );
}
