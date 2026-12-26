use super::provider::Provider;
use crate::{
    platform::{home, remove_file},
    remote::runtime_user,
};
use anyhow::{Context, Result, bail, ensure};
use miobridge_core::{Config, RuntimePaths, proxy::host_literal, runtime::atomic_write};
use miobridge_protocol::{VERSION, process::run};
use serde::Serialize;
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, process::Command, time::sleep};
const UNIT: &str = "miobridge-dashboard.service";
const JOURNAL: &str = "journalctl --user -u miobridge-dashboard.service -f";

#[derive(Clone, Debug)]
pub struct Address {
    pub host: String,
    pub port: u16,
    pub public: String,
}
impl Address {
    pub fn from_config(config: &Config) -> Result<Self> {
        let document = config.load()?;
        let app = &document["app"];
        let host = env::var("MIOBRIDGE_DASHBOARD_HOST")
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "0.0.0.0".into());
        let configured = app["port"].as_u64().unwrap_or(3000);
        let port = env::var("MIOBRIDGE_DASHBOARD_PORT")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<u64>())
            .transpose()?
            .unwrap_or(configured);
        ensure!(
            (1..=65535).contains(&port),
            "Invalid dashboard port: {port}"
        );
        let public = app["public_base_url"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
        Ok(Self {
            host,
            port: port as u16,
            public,
        })
    }
    fn health_url(&self) -> String {
        let host = match self.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" => "::1",
            other => other,
        };
        format!("http://{}:{}/health", host_literal(host), self.port)
    }
    pub async fn version(&self) -> Option<String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(1500))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        let mut response = client.get(self.health_url()).send().await.ok()?;
        if response.status() != 200 {
            return None;
        }
        let mut data = vec![];
        while let Some(chunk) = response.chunk().await.ok()? {
            if data.len() + chunk.len() > 16384 {
                return None;
            }
            data.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&data).ok()?;
        if value["status"] != "healthy" {
            return None;
        }
        Some(value["version"].as_str()?.to_owned())
    }
    async fn wait(&self, expected: Option<&str>) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(version) = self.version().await
                && expected.is_none_or(|e| version == e)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "Dashboard service did not become ready at {}. Inspect logs with: {JOURNAL}",
                    self.health_url()
                );
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}
#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: &'static str,
    pub active: bool,
    pub enabled: bool,
    pub linger: bool,
    pub unit_path: PathBuf,
    pub journal_command: &'static str,
    pub message: String,
}
impl Status {
    pub fn success(&self) -> bool {
        matches!(self.state, "running" | "stopped")
    }
    pub fn display(&self) -> String {
        let yn = |v| if v { "yes" } else { "no" };
        format!(
            "{}\nState: {}\nEnabled: {}\nLingering: {}\nUnit: {}",
            self.message,
            self.state,
            yn(self.enabled),
            yn(self.linger),
            self.unit_path.display()
        )
    }
}
#[derive(Clone)]
pub struct Daemon {
    pub paths: RuntimePaths,
    pub address: Address,
    pub cli: PathBuf,
    unit: PathBuf,
    username: String,
    path: String,
    linux: bool,
}

fn quote(s: &str) -> Result<String> {
    ensure!(
        !s.contains(['\r', '\n', '\0']),
        "systemd value contains a control character"
    );
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}
struct Output {
    ok: bool,
    out: String,
    error: String,
}
impl Output {
    fn message(&self) -> String {
        format!("{}\n{}", self.out, self.error).trim().to_owned()
    }
    fn require(&self, command: &str) -> Result<()> {
        ensure!(self.ok, "{command} failed: {}", self.message());
        Ok(())
    }
}
impl Daemon {
    pub fn new(config: &Config) -> Result<Self> {
        let dir = env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home()?.join(".config"));
        ensure!(dir.is_absolute(), "Invalid XDG_CONFIG_HOME");
        Ok(Self {
            paths: config.paths.clone(),
            address: Address::from_config(config)?,
            cli: env::current_exe()?,
            unit: dir.join("systemd/user").join(UNIT),
            username: env::var("USER")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(runtime_user),
            path: env::var("PATH").unwrap_or_default(),
            linux: cfg!(target_os = "linux"),
        })
    }
    pub fn unit_text(&self) -> Result<String> {
        let cli = quote(&self.cli.to_string_lossy())?;
        let base = quote(&format!(
            "MIOBRIDGE_CONFIG_DIR={}",
            self.paths.base.display()
        ))?;
        let host = quote(&format!("MIOBRIDGE_DASHBOARD_HOST={}", self.address.host))?;
        let port = quote(&format!("MIOBRIDGE_DASHBOARD_PORT={}", self.address.port))?;
        let path = quote(&format!("PATH={}", self.path))?;
        Ok(format!(
            r#"[Unit]
Description=MioBridge dashboard
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={cli} dashboard foreground
Restart=on-failure
RestartSec=5s
TimeoutStopSec=30s
Environment={base}
Environment={host}
Environment={port}
Environment={path}

[Install]
WantedBy=default.target
"#
        ))
    }
    async fn invoke(&self, command: &str, args: &[&str]) -> Output {
        let mut cmd = Command::new(command);
        cmd.env("PATH", &self.path).args(args);
        match run(&mut cmd, None, Duration::from_secs(45), 1024 * 1024).await {
            Ok(v) => Output {
                ok: v.status.success(),
                out: v.stdout.trim().into(),
                error: v.stderr.trim().into(),
            },
            Err(e) => Output {
                ok: false,
                out: String::new(),
                error: e.to_string(),
            },
        }
    }
    async fn ctl(&self, args: &[&str]) -> Output {
        let mut full = vec!["--user"];
        full.extend_from_slice(args);
        self.invoke("systemctl", &full).await
    }
    async fn supported(&self) -> bool {
        self.linux && self.ctl(&["show-environment"]).await.ok
    }
    pub async fn status(&self) -> Status {
        let mut status=Status{unit_path:self.unit.clone(),journal_command:JOURNAL,state:"unsupported",active:false,enabled:false,linger:false,
            message:"systemd user manager is unavailable. Daemon mode requires Linux with a working user systemd session.".into()};
        if !self.supported().await {
            return status;
        }
        let args = ["show-user", &self.username, "--property=Linger", "--value"];
        let (linger, active, enabled) = tokio::join!(
            self.invoke("loginctl", &args),
            self.ctl(&["is-active", UNIT]),
            self.ctl(&["is-enabled", UNIT])
        );
        status.enabled = enabled.ok;
        status.linger = linger.ok && linger.out == "yes";
        let detail = active.message().to_lowercase();
        if active.ok && active.out == "active" {
            status.active = true;
            status.state = "running";
            status.message = format!("Dashboard is running. Logs: {JOURNAL}");
        } else if matches!(active.out.as_str(), "inactive" | "unknown")
            || ["not found", "not-found", "could not be found"]
                .iter()
                .any(|s| detail.contains(s))
        {
            status.state = "stopped";
            status.message = format!("Dashboard is stopped. Logs: {JOURNAL}");
        } else {
            status.state = "broken";
            status.message = if active.out == "failed" {
                format!("Dashboard service failed. Inspect provider logs with: {JOURNAL}")
            } else {
                format!(
                    "Could not inspect dashboard service: {}. Logs: {JOURNAL}",
                    active.message()
                )
            };
        }
        status
    }
    pub async fn refresh(&self) -> Result<()> {
        ensure!(
            self.supported().await,
            "Could not refresh dashboard unit: user systemd is unavailable"
        );
        self.write_unit().await
    }
    async fn write_unit(&self) -> Result<()> {
        atomic_write(&self.unit, self.unit_text()?)?;
        self.ctl(&["daemon-reload"])
            .await
            .require("systemctl daemon-reload")
    }
    pub async fn start(&self) -> Result<Status> {
        let mut status = self.status().await;
        ensure!(status.state != "unsupported", "{}", status.message);
        if status.state == "broken" {
            self.ctl(&["reset-failed", UNIT])
                .await
                .require("Could not reset failed dashboard service")?;
            status = self.status().await;
            ensure!(status.success(), "{}", status.message);
        }
        if status.active {
            self.reconcile(VERSION).await?;
            return Ok(status);
        }
        let addr = &self.address;
        let port = addr.port;
        drop(TcpListener::bind((addr.host.as_str(),port)).await.with_context(||format!("Dashboard port {port} is already occupied. Stop the conflicting process or choose another port."))?);
        Provider::load(&self.paths.dist.join("dashboard/provider.json"))
            .map_err(|e| anyhow::anyhow!("{e}. Logs: {JOURNAL}"))?;
        if !status.linger {
            let name = &self.username;
            if io::stdin().is_terminal() {
                print!("Enable systemd lingering for {name} to survive logout? [y/N] ");
                io::stdout().flush()?;
                let mut input = String::new();
                io::stdin().read_line(&mut input)?;
                ensure!(
                    matches!(input.trim().to_lowercase().as_str(), "yes" | "y"),
                    "Lingering is disabled. Run \"sudo loginctl enable-linger {name}\" to keep the dashboard running after logout."
                );
            }
            self.invoke("loginctl", &["enable-linger", name])
                .await
                .require(&format!("sudo loginctl enable-linger {name}"))?;
        }
        self.write_unit().await?;
        self.ctl(&["enable", "--now", UNIT])
            .await
            .require("systemctl enable --now")?;
        addr.wait(Some(VERSION)).await?;
        let next = self.status().await;
        ensure!(
            next.active,
            "Dashboard provider failed to start. Inspect logs with: {JOURNAL}"
        );
        Ok(next)
    }
    pub async fn restart(&self, expected: Option<&str>) -> Result<()> {
        self.ctl(&["restart", UNIT])
            .await
            .require("Could not restart dashboard")?;
        self.address.wait(expected).await
    }
    fn managed(&self, process: &Path, caller: &Path) -> Option<Address> {
        let args = fs::read_to_string(process.join("cmdline")).ok()?;
        let vars = fs::read_to_string(process.join("environ")).ok()?;
        let mut fields = args.split('\0');
        let file = fields.next()?;
        if fields.next()? != "dashboard"
            || fields.next()? != "foreground"
            || fs::read(process.join("cgroup")).ok()? == fs::read(caller.join("cgroup")).ok()?
            || fs::canonicalize(file).ok()? != fs::canonicalize(&self.cli).ok()?
        {
            return None;
        }
        let var = |name: &str| vars.split('\0').find_map(|s| s.strip_prefix(name));
        if Path::new(var("MIOBRIDGE_CONFIG_DIR=")?) != self.paths.base {
            return None;
        }
        let host = var("MIOBRIDGE_DASHBOARD_HOST=")?.to_owned();
        let port = var("MIOBRIDGE_DASHBOARD_PORT=")?.parse().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        Some(Address {
            host,
            port,
            public: String::new(),
        })
    }
    pub async fn reconcile(&self, expected: &str) -> Result<bool> {
        if !self.linux {
            return Ok(false);
        }
        let pid = self
            .ctl(&["show", "--property=MainPID", "--value", UNIT])
            .await;
        let Some(number) = pid.out.parse::<u32>().ok().filter(|&p| pid.ok && p > 0) else {
            return Ok(false);
        };
        let Some(managed) = self.managed(
            &PathBuf::from(format!("/proc/{number}")),
            Path::new("/proc/self"),
        ) else {
            return Ok(false);
        };
        if managed.version().await.is_none_or(|s| s == expected) {
            return Ok(false);
        }
        self.ctl(&["try-restart", UNIT])
            .await
            .require("Could not restart dashboard")?;
        managed.wait(Some(expected)).await?;
        Ok(true)
    }
    async fn disable(&self) -> Result<()> {
        let result = self.ctl(&["disable", "--now", UNIT]).await;
        let message = result.message().to_lowercase();
        if !result.ok
            && !["not loaded", "does not exist", "not found"]
                .iter()
                .any(|s| message.contains(s))
        {
            bail!("Could not stop dashboard: {}", result.message())
        }
        Ok(())
    }
    pub async fn stop(&self) -> Result<Status> {
        let status = self.status().await;
        ensure!(status.state != "unsupported", "{}", status.message);
        if !status.active && !status.enabled {
            return Ok(status);
        }
        self.disable().await?;
        Ok(self.status().await)
    }
    pub async fn uninstall(&self) -> Result<()> {
        let supported = self.supported().await;
        if supported {
            self.disable().await?;
        }
        remove_file(&self.unit)?;
        if supported {
            self.ctl(&["daemon-reload"])
                .await
                .require("Could not reload user systemd after dashboard removal")?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use miobridge_core::runtime::atomic_write_mode;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    fn fake(dir: &Path) -> Daemon {
        let paths = RuntimePaths::new(dir.join("config"));
        let provider = paths.dist.join("dashboard");
        atomic_write(
            &provider.join("provider.json"),
            json!({"schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact"})
                .to_string(),
        )
        .unwrap();
        atomic_write(&provider.join("artifact/index.html"), "index").unwrap();
        let cli = dir.join("miobridge");
        atomic_write(&cli, b"fixture").unwrap();
        let executable = dir.join("systemctl");
        let script = format!(
            r#"#!/bin/sh
set -eu
cd '{}'
echo "$*" >> calls
case "$2" in
  show-environment) exit 0 ;;
  is-active) if [ -f failed ]; then echo failed; exit 3; fi; if [ -f active ]; then echo active; else echo inactive; exit 3; fi ;;
  is-enabled) test -f enabled ;;
  enable) touch enabled active ;;
  reset-failed) rm -f failed ;;
  disable) rm -f active enabled ;;
  daemon-reload) exit 0 ;;
  *) exit 1 ;;
esac
"#,
            dir.display()
        );
        atomic_write_mode(&executable, script, 0o700).unwrap();
        let login = format!(
            "#!/bin/sh\ncd '{}'\nif [ \"$1\" = 'show-user' ]; then [ -f linger ] && echo yes || echo no; else touch linger; fi\n",
            dir.display()
        );
        atomic_write_mode(&dir.join("loginctl"), login, 0o700).unwrap();
        Daemon {
            paths,
            address: Address {
                host: "127.0.0.1".into(),
                port: 3000,
                public: String::new(),
            },
            cli,
            username: "test".into(),
            unit: dir.join("systemd/user").join(UNIT),
            path: format!("{}:/bin:/usr/bin", dir.display()),
            linux: true,
        }
    }
    #[test]
    fn unit_values_are_quoted_and_process_ownership_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut daemon = fake(root);
        daemon.path = "/a path/%h/\"name\"".into();
        let content = daemon.unit_text().unwrap();
        assert!(content.contains("PATH=/a path/%%h/\\\"name\\\""));
        daemon.path.push('\n');
        assert!(daemon.unit_text().is_err());
        let proc = root.join("proc");
        let caller = root.join("self");
        atomic_write(
            &proc.join("cmdline"),
            format!("{}\0dashboard\0foreground\0", daemon.cli.display()),
        )
        .unwrap();
        atomic_write(&proc.join("environ"),format!("MIOBRIDGE_CONFIG_DIR={}\0MIOBRIDGE_DASHBOARD_HOST=::\0MIOBRIDGE_DASHBOARD_PORT=2300\0",daemon.paths.base.display())).unwrap();
        atomic_write(&proc.join("cgroup"), "one").unwrap();
        atomic_write(&caller.join("cgroup"), "one").unwrap();
        assert!(daemon.managed(&proc, &caller).is_none());
        atomic_write(&caller.join("cgroup"), "two").unwrap();
        let probe = daemon.managed(&proc, &caller).unwrap();
        assert_eq!(probe.health_url(), "http://[::1]:2300/health");
        atomic_write(&proc.join("cmdline"), "other\0dashboard\0foreground\0").unwrap();
        assert!(daemon.managed(&proc, &caller).is_none());
    }
    #[tokio::test]
    async fn start_resets_failed_state_waits_for_version_and_uninstall_removes_only_unit() {
        let dir = tempfile::tempdir().unwrap();
        let mut daemon = fake(dir.path());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        daemon.address.port = addr.port();
        assert!(
            daemon
                .start()
                .await
                .unwrap_err()
                .to_string()
                .contains("occupied")
        );
        assert!(!daemon.unit.exists());
        drop(listener);
        atomic_write(&dir.path().join("failed"), "").unwrap();
        atomic_write(&dir.path().join("linger"), "").unwrap();
        let trigger = dir.path().join("active");
        let server = tokio::spawn(async move {
            while !trigger.is_file() {
                sleep(Duration::from_millis(5)).await;
            }
            let listener = TcpListener::bind(addr).await.unwrap();
            for version in ["previous", VERSION] {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                assert!(conn.read(&mut buf).await.unwrap() > 0);
                let body = json!({"status":"healthy","version":version}).to_string();
                conn.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
        });
        let status = daemon.start().await.unwrap();
        assert!(status.active && status.enabled && status.linger);
        server.await.unwrap();
        let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
        assert!(calls.contains("--user reset-failed"));
        assert!(
            fs::read_to_string(&daemon.unit)
                .unwrap()
                .contains("dashboard foreground")
        );
        assert_eq!(daemon.stop().await.unwrap().state, "stopped");
        daemon.uninstall().await.unwrap();
        assert!(!daemon.unit.exists());
        assert!(daemon.paths.dist.join("dashboard/provider.json").is_file());
    }
}
