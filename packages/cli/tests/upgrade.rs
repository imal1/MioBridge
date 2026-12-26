//! Exercise Linux self-upgrade through a private copy of the actual CLI.
//! The fake release and its checksum are served on a random loopback port.
//! The original Cargo executable and all system services stay untouched.
#![cfg(target_os = "linux")]

use anyhow::{Result, ensure};
use axum::{Router, routing::get};
use flate2::{Compression, write::GzEncoder};
use miobridge::platform::linux_arch;
use miobridge_core::{digest, runtime::atomic_write};
use miobridge_protocol::VERSION;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
};
use tempfile::TempDir;
use tokio::{net::TcpListener, process::Command, task::JoinHandle};

const TARGET: &str = "98.0.1-test";
const NEW_BINARY: &str = r#"#!/bin/sh
case "$1" in
  --version) echo '98.0.1-test' ;;
  nodes) echo 'Simulated local agent failure' >&2; exit 19 ;;
  *) exit 21 ;;
esac
"#;

fn release(template: bool) -> Result<Vec<u8>> {
    let mut bundle = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, data) in [
        ("miobridge", NEW_BINARY),
        ("VERSION", TARGET),
        (
            "dashboard/provider.json",
            r#"{"schemaVersion":2,"dashboardVersion":"98.0.1-test","artifactRoot":"artifact"}"#,
        ),
        ("dashboard/artifact/index.html", "new dashboard"),
        ("template.yaml", "rules: []\n"),
    ] {
        if !template && path == "template.yaml" {
            continue;
        }
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        bundle.append_data(&mut header, path, data.as_bytes())?;
    }
    Ok(bundle.into_inner()?.finish()?)
}

struct Installation {
    home: TempDir,
    bin: PathBuf,
    config: PathBuf,
    port: u16,
    server: JoinHandle<()>,
}
impl Drop for Installation {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Installation {
    async fn create(valid: bool, template: bool, unmanaged: bool) -> Result<Self> {
        let home = tempfile::tempdir()?;
        let bin = home.path().join(".local/bin/miobridge");
        let config = home.path().join(".config/miobridge");
        fs::create_dir_all(bin.parent().unwrap())?;
        fs::copy(env!("CARGO_BIN_EXE_miobridge"), &bin)?;
        let archive = release(template)?;
        let name = format!(
            "miobridge-{TARGET}-linux-{}.tar.gz",
            linux_arch(env::consts::ARCH)?
        );
        let sum = if valid {
            digest(&archive)
        } else {
            "0".repeat(64)
        };
        let mut router = Router::new()
            .route(&format!("/{name}"), get(move || async move { archive }))
            .route(
                "/SHA256SUMS",
                get(move || async move { format!("{sum}  {name}\n") }),
            );
        if unmanaged {
            router = router.route(
                "/health",
                get(|| async { axum::Json(json!({"status":"healthy","version":VERSION})) }),
            );
        }
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let port = socket.local_addr()?.port();
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        atomic_write(
            &config.join("config.yaml"),
            format!("app:\n  port: {port}\n"),
        )?;
        atomic_write(
            &config.join("dist/dashboard/artifact/index.html"),
            "old dashboard",
        )?;
        atomic_write(&config.join("www/clash.yaml"), "published")?;
        Ok(Self {
            home,
            bin,
            config,
            port,
            server,
        })
    }
    fn command(&self) -> Command {
        let mut command = Command::new(&self.bin);
        command
            .env_clear()
            .envs(env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
            .env("HOME", self.home.path())
            .env("MIOBRIDGE_CONFIG_DIR", &self.config)
            .env("MIOBRIDGE_VERSION", TARGET)
            .env(
                "MIOBRIDGE_RELEASE_BASE_URL",
                format!("http://127.0.0.1:{}", self.port),
            )
            .env("PATH", self.home.path().join("empty-path"))
            .stdin(Stdio::null())
            .current_dir(self.home.path())
            .kill_on_drop(true);
        command
    }
    async fn upgrade(&self, success: bool) -> Result<String> {
        let result = self.command().arg("upgrade").output().await?;
        let text = format!(
            "{}{}",
            String::from_utf8(result.stdout)?,
            String::from_utf8(result.stderr)?
        );
        ensure!(result.status.success() == success, "{text}");
        Ok(text)
    }
    fn read(&self, path: &str) -> Result<String> {
        Ok(fs::read_to_string(self.config.join(path))?)
    }
    fn assert_installed(&self) -> Result<()> {
        assert_eq!(fs::read_to_string(&self.bin)?, NEW_BINARY);
        assert_eq!(
            fs::read_to_string(self.bin.with_file_name(".miobridge-cli-version"))?.trim(),
            TARGET
        );
        assert_eq!(
            self.read("dist/dashboard/artifact/index.html")?,
            "new dashboard"
        );
        assert_eq!(self.read("www/clash.yaml")?, "published");
        Ok(())
    }
}

#[tokio::test]
async fn verified_release_replaces_the_pair_without_editing_user_settings() -> Result<()> {
    let app = Installation::create(true, true, false).await?;
    let before = app.read("config.yaml")?;
    atomic_write(&app.config.join("template.yaml"), "custom")?;
    atomic_write(
        &app.config.join("nodes.yaml"),
        r#"nodes:
  - id: outdated
    name: update-this-node
    host: 192.0.2.3
    secret: fake-key
    port: 3001
    enabled: true
    agent: {deployed: true, version: "1.0.0"}
    kernels: []
"#,
    )?;
    let output = app.upgrade(true).await?;
    for message in [
        "Downloading miobridge-",
        "Verifying SHA-256",
        "Installing MioBridge",
        "update-this-node",
    ] {
        assert!(output.contains(message), "{output}");
    }
    assert!(!output.contains("Resolving latest release"));
    assert!(!output.contains("Restart it manually"));
    assert!(!output.contains("fake-key"));
    assert_eq!(app.read("template.yaml")?, "custom");
    assert_eq!(app.read("template.yaml.new")?, "rules: []\n");
    assert_eq!(app.read("config.yaml")?, before);
    app.assert_installed()
}

#[tokio::test]
async fn invalid_checksum_fails_before_replacing_either_component() -> Result<()> {
    let app = Installation::create(false, true, false).await?;
    let original = fs::metadata(&app.bin)?.len();
    let output = app.upgrade(false).await?;
    assert!(output.contains("Checksum verification failed"), "{output}");
    assert_eq!(fs::metadata(&app.bin)?.len(), original);
    assert!(!app.bin.with_file_name(".miobridge-cli-version").exists());
    assert_eq!(
        app.read("dist/dashboard/artifact/index.html")?,
        "old dashboard"
    );
    assert!(!app.config.join("template.yaml").exists());
    Ok(())
}

#[tokio::test]
async fn missing_release_template_is_reported_and_an_unmanaged_dashboard_is_left_running()
-> Result<()> {
    let app = Installation::create(true, false, true).await?;
    let output = app.upgrade(true).await?;
    assert!(
        output.contains("Could not install the Mihomo template"),
        "{output}"
    );
    assert!(output.contains("Restart it manually"), "{output}");
    app.assert_installed()
}

#[tokio::test]
async fn agent_failure_reports_partial_install_after_both_files_are_committed() -> Result<()> {
    let app = Installation::create(true, true, false).await?;
    atomic_write(
        &app.config.join("nodes.yaml"),
        r#"nodes:
  - id: local
    name: local
    host: 127.0.0.1
    port: 3001
    secret: fake-key
    enabled: true
    agent: {deployed: true}
    kernels: []
"#,
    )?;
    let output = app.upgrade(false).await?;
    assert!(output.contains("Simulated local agent failure"), "{output}");
    assert_eq!(app.read("template.yaml")?, "rules: []\n");
    app.assert_installed()
}

#[tokio::test]
async fn pinned_same_version_never_downloads_or_installs() -> Result<()> {
    let app = Installation::create(false, true, false).await?;
    let result = app
        .command()
        .env("MIOBRIDGE_VERSION", format!("v{VERSION}"))
        .arg("upgrade")
        .output()
        .await?;
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8(result.stdout)?.contains("already up to date"));
    assert_eq!(
        app.read("dist/dashboard/artifact/index.html")?,
        "old dashboard"
    );
    Ok(())
}

#[tokio::test]
async fn worker_claims_only_the_requested_task_and_records_download_phases() -> Result<()> {
    let app = Installation::create(true, true, false).await?;
    let key = "jobs/main-upgrade.json";
    let task = json!({"state":"running","targetVersion":TARGET,"id":"accepted","log":[],"message":"","pid":1});
    atomic_write(&app.config.join(key), task.to_string())?;
    let wrong = app
        .command()
        .arg("upgrade")
        .env("MIOBRIDGE_UPGRADE_TASK", "different")
        .output()
        .await?;
    assert!(!wrong.status.success());
    assert_eq!(serde_json::from_str::<Value>(&app.read(key)?)?, task);
    let right = app
        .command()
        .arg("upgrade")
        .env("MIOBRIDGE_UPGRADE_TASK", "accepted")
        .output()
        .await?;
    assert!(right.status.success(), "{right:?}");
    let record: Value = serde_json::from_str(&app.read(key)?)?;
    assert_eq!(record["state"], "manual");
    assert!(record["log"].to_string().contains("Verifying SHA-256"));
    assert!(
        record["message"]
            .as_str()
            .unwrap()
            .contains("Restart it manually")
    );
    app.assert_installed()
}

#[tokio::test]
async fn uninstallation_removes_only_the_private_installation_and_respects_explicit_purge()
-> Result<()> {
    // Avoid even detecting the developer's service when running on a real Agent host.
    if Path::new("/etc/systemd/system/miobridge-agent.service").exists() {
        return Ok(());
    }
    for purge in [false, true] {
        let app = Installation::create(true, true, false).await?;
        let unrelated = app.home.path().join(".config/other");
        atomic_write(&unrelated, "keep")?;
        let mut command = app.command();
        command.arg("uninstall");
        if purge {
            command.arg("--purge");
        }
        let result = command.output().await?;
        assert!(result.status.success(), "{result:?}");
        assert!(!app.bin.exists());
        assert_eq!(app.config.exists(), !purge);
        if !purge {
            assert_eq!(app.read("www/clash.yaml")?, "published");
        }
        assert_eq!(fs::read_to_string(unrelated)?, "keep");
    }
    Ok(())
}
