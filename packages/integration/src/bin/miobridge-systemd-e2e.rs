//! Runs only inside an explicitly marked disposable Linux systemd guest.
//! Test the installed binaries, provider, journal guidance and per-user unit
//! through the same public CLI and HTTP entry points used after an upgrade.
use anyhow::{Context, Result, bail, ensure};
use miobridge_core::runtime::atomic_write;
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use tokio::time::sleep;

const UNIT: &str = "miobridge-dashboard.service";
const MARKER: &str = "/etc/miobridge-disposable-systemd-test";
const DEADLINE: Duration = Duration::from_secs(20);

fn output(command: &mut Command) -> Result<Output> {
    command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to launch {:?}", command.get_program()))
}

fn required(command: &mut Command) -> Result<String> {
    let reply = output(command)?;
    ensure!(
        reply.status.success(),
        "{:?} exited with {}: {} {}",
        command.get_program(),
        reply.status,
        String::from_utf8_lossy(&reply.stdout),
        String::from_utf8_lossy(&reply.stderr)
    );
    Ok(String::from_utf8(reply.stdout)?.trim().to_owned())
}

fn expected_failure(command: &mut Command) -> Result<String> {
    let reply = output(command)?;
    ensure!(!reply.status.success(), "operation unexpectedly succeeded");
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&reply.stdout),
        String::from_utf8_lossy(&reply.stderr)
    ))
}

struct Host {
    user: String,
    home: PathBuf,
    bus: PathBuf,
    installed: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    root: PathBuf,
    version: String,
    old_version: String,
    base: String,
    client: Client,
    port: u16,
}

fn version(path: &Path) -> Result<String> {
    let value = required(Command::new(path).arg("--version"))?;
    ensure!(!value.is_empty(), "release has no version");
    Ok(value)
}

impl Host {
    async fn install(current: PathBuf, previous: PathBuf) -> Result<Self> {
        ensure!(
            cfg!(target_os = "linux")
                && Path::new(MARKER).is_file()
                && fs::read_to_string("/proc/1/comm")?.trim() == "systemd",
            "requires an isolated guest from scripts/systemd-e2e.Dockerfile"
        );
        let user = env::var("MIOBRIDGE_E2E_USER").unwrap_or_else(|_| "miobridge-e2e".into());
        ensure!(
            !user.is_empty()
                && !user.starts_with('-')
                && user.bytes().all(|c| c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || c == b'-'
                    || c == b'_'),
            "invalid disposable user"
        );
        let port = env::var("MIOBRIDGE_E2E_PORT")
            .unwrap_or_else(|_| "3000".into())
            .parse::<u16>()?;
        ensure!(port > 1024, "expected an unprivileged port");
        let version = version(&current)?;
        let old_version = required(Command::new(&previous).arg("--version"))?;
        ensure!(
            version != old_version && !old_version.is_empty(),
            "fixture versions must differ"
        );
        let home = Path::new("/home").join(&user);
        ensure!(!home.exists(), "the test user already has a home");
        let installed = home.join(".local/bin/miobridge");
        let root = home.join(".config/miobridge");
        required(Command::new("useradd").args(["--create-home", "--shell", "/bin/bash", &user]))?;
        let uid = required(Command::new("id").args(["-u", &user]))?.parse::<u32>()?;
        ensure!(uid != 0, "expected an unprivileged account");
        let bus = PathBuf::from(format!("/run/user/{uid}"));
        required(Command::new("loginctl").args(["enable-linger", &user]))?;
        let start = Instant::now();
        while !fs::metadata(bus.join("bus")).is_ok_and(|m| m.file_type().is_socket()) {
            ensure!(
                start.elapsed() < DEADLINE,
                "missing user bus after enable-linger"
            );
            sleep(Duration::from_millis(100)).await;
        }
        let host = Self {
            user,
            home,
            bus,
            installed,
            current,
            previous,
            root,
            version,
            old_version,
            port,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(4))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        };
        fs::create_dir_all(host.installed.parent().unwrap())?;
        let provider = host.provider();
        let data = host.root.join("www");
        fs::create_dir_all(&provider)?;
        fs::create_dir_all(&data)?;
        host.replace(&host.current)?;
        required(
            Command::new("cp")
                .arg("-R")
                .arg(host.current.parent().unwrap().join("dashboard/."))
                .arg(&provider),
        )?;
        fs::write(data.join("clash.yaml"), "proxies: []\n")?;
        for name in ["raw.txt", "subscription.txt"] {
            fs::write(data.join(name), "retired\n")?;
            fs::write(provider.join("artifact").join(name), "retired\n")?;
        }
        for dir in [host.home.join(".config"), host.home.join(".local")] {
            required(Command::new("chown").args(["-R", &host.owner()]).arg(dir))?;
        }
        Ok(host)
    }

    fn owner(&self) -> String {
        format!("{}:{}", self.user, self.user)
    }

    fn provider(&self) -> PathBuf {
        self.root.join("dist/dashboard")
    }

    fn replace(&self, source: &Path) -> Result<()> {
        let staged = self.installed.with_extension("next");
        required(
            Command::new("install")
                .args(["-m", "0755", "-o", &self.user, "-g", &self.user])
                .arg(source)
                .arg(&staged),
        )?;
        fs::rename(staged, &self.installed)?;
        Ok(())
    }

    fn as_user(&self) -> Command {
        let mut command = Command::new("runuser");
        command
            .args(["-u", &self.user, "--", "env"])
            .arg(format!("HOME={}", self.home.display()))
            .arg(format!("XDG_RUNTIME_DIR={}", self.bus.display()))
            .arg(format!(
                "DBUS_SESSION_BUS_ADDRESS=unix:path={}/bus",
                self.bus.display()
            ))
            .arg(format!("MIOBRIDGE_DASHBOARD_PORT={}", self.port))
            .arg("MIOBRIDGE_DASHBOARD_HOST=127.0.0.1");
        command
    }

    fn cli(&self, args: &[&str]) -> Result<String> {
        required(self.as_user().arg(&self.installed).args(args))
    }

    fn manager(&self, args: &[&str]) -> Result<String> {
        required(
            self.as_user()
                .args(["systemctl", "--user"])
                .args(args)
                .arg(UNIT),
        )
    }

    fn pid(&self) -> Result<u32> {
        let value = self
            .manager(&["show", "--property=MainPID", "--value"])?
            .parse()?;
        ensure!(value > 0, "dashboard has no running process");
        Ok(value)
    }

    fn state(&self, expected: &str) -> Result<Value> {
        let report: Value = serde_json::from_str(&self.cli(&["dashboard", "status", "--json"])?)?;
        ensure!(
            report["state"] == expected,
            "expected {expected} service: {report}"
        );
        Ok(report)
    }

    fn upgrade(&self, alternate: bool) -> Result<()> {
        let mut command = self.as_user();
        command.arg(format!("MIOBRIDGE_VERSION={}", self.version));
        if alternate {
            command.arg(format!(
                "MIOBRIDGE_CONFIG_DIR={}/unrelated",
                self.home.display()
            ));
        }
        required(command.arg(&self.installed).arg("upgrade"))?;
        Ok(())
    }

    async fn health(&self, version: &str) -> Result<()> {
        let start = Instant::now();
        let mut observed = None;
        while start.elapsed() < DEADLINE {
            if let Ok(response) = self
                .client
                .get(format!("{}/health", self.base))
                .send()
                .await
                && response.status() == StatusCode::OK
            {
                let json: Value = response.json().await?;
                if json["version"] == version && json["status"] == "healthy" {
                    return Ok(());
                }
                observed = Some(json["version"].clone());
            }
            sleep(Duration::from_millis(150)).await;
        }
        bail!("dashboard never became healthy at version {version}, observed {observed:?}")
    }
    async fn urls(&self) -> Result<()> {
        let url = Url::parse(&self.cli(&["subscription", "url"])?)?;
        ensure!(
            url.path() == "/clash.yaml" && url.query().is_some_and(|q| q.starts_with("token=")),
            "new installation did not return a protected subscription URL"
        );
        let request = |path: &str| self.client.get(format!("{}{path}", self.base));
        for path in ["/clash.yaml", "/api/status"] {
            ensure!(
                request(path).send().await?.status() == StatusCode::UNAUTHORIZED,
                "anonymous request was not rejected: {path}"
            );
        }
        let authenticated = format!("?{}", url.query().unwrap());
        let response = request(&format!("/clash.yaml{authenticated}"))
            .send()
            .await
            .map_err(|e| e.without_url())?;
        ensure!(
            response.status() == StatusCode::OK,
            "authenticated subscription was not available"
        );
        let content = response.bytes().await.map_err(|e| e.without_url())?;
        ensure!(
            content.as_ref() == fs::read(self.root.join("www/clash.yaml"))?,
            "HTTP subscription differs from published file"
        );
        for path in ["/raw.txt", "/subscription.txt"] {
            for query in ["", authenticated.as_str()] {
                let response = request(&format!("{path}{query}"))
                    .send()
                    .await
                    .map_err(|e| e.without_url())?;
                ensure!(
                    response.status() == StatusCode::NOT_FOUND,
                    "retired route still exists: {path}"
                );
            }
        }
        Ok(())
    }

    async fn legacy_login(&self) -> Result<()> {
        // Cross-runtime vector from the previous implementation (Node scrypt,
        // N=32768, r=8, p=3, 32-byte output). A Rust-generated test hash could
        // otherwise hide an incompatible change to the storage format.
        let file = self.root.join("auth.yaml");
        let mut state: Value = serde_json::from_slice(&fs::read(&file)?)?;
        state["administrator"] = json!({
            "username":"owner",
            "salt":"ab".repeat(32),
            "scrypt_hash":"95cb3419f3d4e486090faaefed62e1f40bd259f821d482eba9cb1fcf34437209"
        });
        atomic_write(&file, serde_json::to_vec(&state)?)?;
        required(Command::new("chown").arg(self.owner()).arg(file))?;
        for _ in 0..2 {
            let reply = self
                .client
                .post(format!("{}/api/auth/login", self.base))
                .json(&json!({"username":"owner","password":"fixture 密码"}))
                .send()
                .await?;
            ensure!(
                reply.status() == StatusCode::OK && reply.headers().contains_key("set-cookie"),
                "existing administrator could not sign in: {}",
                reply.status()
            );
        }
        Ok(())
    }

    async fn start_twice(&self) -> Result<()> {
        self.state("stopped")?;
        self.cli(&["dashboard", "start"])?;
        self.health(&self.version).await?;
        let first = self.pid()?;
        self.cli(&["dashboard", "start"])?;
        ensure!(self.pid()? == first, "start restarted a healthy service");
        self.urls().await?;
        self.legacy_login().await?;
        let reconnect = self.state("running")?;
        ensure!(
            reconnect["linger"] == true,
            "user service did not report lingering"
        );
        Ok(())
    }

    async fn exercise_switch(&self, operation: &str) -> Result<()> {
        self.manager(&["reset-failed"])?;
        self.replace(&self.previous)?;
        self.manager(&["restart"])?;
        self.health(&self.old_version).await?;
        let old_pid = self.pid()?;
        self.replace(&self.current)?;
        // A coincidentally identical version must not grant ownership of the
        // service running from another configuration directory.
        self.upgrade(true)?;
        ensure!(
            self.pid()? == old_pid,
            "changed another installation's dashboard"
        );
        match operation {
            "start" => {
                self.cli(&["dashboard", "start"])?;
            }
            "upgrade" => self.upgrade(false)?,
            "legacy-agent-failure" => {
                expected_failure(
                    self.as_user()
                        .arg(&self.installed)
                        .args(["nodes", "upgrade-local"]),
                )?;
            }
            _ => bail!("unknown test operation {operation}"),
        }
        self.health(&self.version).await?;
        let new_pid = self.pid()?;
        ensure!(
            old_pid != new_pid,
            "{operation} left the previous process running"
        );
        self.upgrade(false)?;
        self.cli(&["dashboard", "start"])?;
        ensure!(
            self.pid()? == new_pid,
            "changed a current healthy process after {operation}"
        );
        Ok(())
    }

    fn stop_and_remove_assets(&self) -> Result<()> {
        for _ in 0..2 {
            self.cli(&["dashboard", "stop"])?;
        }
        self.state("stopped")?;
        let provider = self.provider();
        fs::remove_dir_all(provider.join("artifact"))?;
        let error = expected_failure(
            self.as_user()
                .arg(&self.installed)
                .args(["dashboard", "start"]),
        )?;
        ensure!(
            error.contains("journalctl --user -u miobridge-dashboard.service"),
            "broken provider did not offer journal guidance: {error}"
        );
        fs::remove_dir_all(provider)?;
        let state: Value = serde_json::from_str(&self.cli(&["status", "--json"])?)?;
        ensure!(
            state["clashExists"] == true && self.root.is_dir(),
            "removing dashboard assets invalidated the headless installation"
        );
        Ok(())
    }

    async fn verify(&self) -> Result<()> {
        self.start_twice()
            .await
            .context("initial install and authentication")?;
        println!("PASS user service, reconnect, administrator login and protected subscription");
        for operation in ["start", "upgrade", "legacy-agent-failure"] {
            self.exercise_switch(operation)
                .await
                .with_context(|| format!("recovery via {operation}"))?;
            println!("PASS version handover via {operation}");
        }
        self.stop_and_remove_assets()?;
        println!("PASS idempotent stop, journal guidance, headless CLI");
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let [current, previous] = args.as_slice() else {
        bail!("usage: miobridge-systemd-e2e CURRENT_CLI PREVIOUS_CLI");
    };
    let host = Host::install(current.canonicalize()?, previous.canonicalize()?).await?;
    if let Err(error) = host.verify().await {
        let _ = host
            .as_user()
            .args(["journalctl", "--user", "--no-pager", "-n", "60", "-u", UNIT])
            .status();
        return Err(error);
    }
    println!("Linux user-systemd dashboard E2E passed");
    Ok(())
}
