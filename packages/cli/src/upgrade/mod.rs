mod archive;
mod jobs;
use crate::{
    dashboard::daemon::Daemon,
    platform::{
        Downloader, Progress, home, release_url, remove_file, repository, require_linux,
        version_string,
    },
    remote::Remote,
};
use anyhow::{Context, Result, ensure};
use archive::{Staged, expected};
use jobs::State;
use miobridge_core::{MioBridgeCore, StateStore};
use miobridge_protocol::{VERSION, process::run};
use semver::Version;
use serde_json::{Value, json};
use std::{env, fs, path::Path, sync::Arc, time::Duration};
use tokio::process::Command;

pub struct Upgrade {
    core: Arc<MioBridgeCore>,
    daemon: Daemon,
    store: StateStore,
}

impl Upgrade {
    pub fn new(core: Arc<MioBridgeCore>) -> Result<Self> {
        Ok(Self {
            daemon: Daemon::new(&core.config)?,
            store: StateStore::local(&core.config.paths.base),
            core,
        })
    }
    async fn target(&self) -> Result<String> {
        if let Ok(target) = env::var("MIOBRIDGE_VERSION")
            && !target.trim().is_empty()
        {
            return version_string(&target);
        }
        let url = format!(
            "https://api.github.com/repos/{}/releases/latest",
            repository()
        );
        let response = Downloader::new()?
            .client
            .get(url)
            .header("accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "Could not resolve latest release: HTTP {}",
            response.status().as_u16()
        );
        let data: Value = response.json().await?;
        version_string(
            data["tag_name"]
                .as_str()
                .context("Latest release response has no tag_name")?,
        )
    }
    pub async fn check(&self) -> Result<String> {
        let target = self.target().await?;
        if let (Ok(new), Ok(current)) = (Version::parse(&target), Version::parse(VERSION))
            && new < current
        {
            return Ok(VERSION.into());
        }
        Ok(target)
    }
    async fn install(&self, reinstall: bool, progress: Progress) -> Result<(State, String)> {
        let arch = require_linux()?;
        if env::var_os("MIOBRIDGE_VERSION").is_none() {
            progress(format!("Resolving latest release of {}...", repository()));
        }
        let version = self.target().await?;
        if !reinstall && VERSION == version {
            let restarted = self.daemon.reconcile(&version).await?;
            let msg = if restarted {
                format!("Dashboard service restarted and now serves MioBridge {version}.")
            } else {
                format!("MioBridge {version} is already up to date.")
            };
            return Ok((State::Installed, msg));
        }
        let name = format!("miobridge-{version}-linux-{arch}.tar.gz");
        let base = release_url(&version);
        progress(format!("Downloading {name}..."));
        let url = format!("{base}/{name}");
        let sums = format!("{base}/SHA256SUMS");
        let downloader = Downloader::new()?;
        let (archive, checksums) = tokio::try_join!(
            downloader.download(&url, &name, 256 * 1024 * 1024, &progress),
            downloader.download(&sums, "", 1024 * 1024, &progress)
        )?;
        progress("Verifying SHA-256 checksum...".into());
        let hash = expected(&fs::read_to_string(checksums.file.path())?, &name)?;
        ensure!(
            archive.sha256 == hash,
            "Checksum verification failed for {name}"
        );
        let paths = &self.core.config.paths;
        let program = &self.daemon.cli;
        let staged = Staged::extract(archive.file, program, paths)?;
        staged.validate(&version).await?;
        progress(format!(
            "Installing MioBridge {version} (CLI + dashboard)..."
        ));
        staged.install(program, paths, &version, &progress)?;
        drop(staged);
        let (state, handover) = self.hand_over(&version, &progress).await;
        let installed = format!("MioBridge and dashboard upgraded from {VERSION} to {version}.");
        let (state, linked) = match self.after_install(&version, &progress).await {
            Ok(notice) => (state, notice),
            Err(e) => (State::Partial, format!("本机 Agent 升级失败: {e:#}")),
        };
        let message = [installed, linked, handover]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Ok((state, message))
    }
    async fn hand_over(&self, version: &str, progress: &Progress) -> (State, String) {
        if self.daemon.status().await.state != "running" {
            if env::var_os("MIOBRIDGE_UPGRADE_TASK").is_some()
                || self.daemon.address.version().await.is_some()
            {
                return (
                    State::Manual,
                    format!(
                        "A running dashboard still serves the old version. Restart it manually to apply {version}."
                    ),
                );
            }
            return (State::Installed, String::new());
        }
        let handover = async {
            progress("Refreshing dashboard service definition...".into());
            self.daemon.refresh().await?;
            progress("Restarting dashboard service...".into());
            self.daemon.restart(Some(version)).await
        }
        .await;
        match handover {
            Ok(()) => (
                State::Installed,
                "Dashboard service definition refreshed and restarted.".into(),
            ),
            Err(e) => (
                State::Manual,
                format!(
                    "Dashboard refresh/restart failed: {e}. Run \"miobridge dashboard stop\" and \"miobridge dashboard start\" manually."
                ),
            ),
        }
    }
    async fn after_install(&self, version: &str, progress: &Progress) -> Result<String> {
        let nodes = self.core.repository.list(false).await?;
        let outdated = nodes
            .iter()
            .filter(|node| {
                node.enabled
                    && node.id != "local"
                    && node.agent["deployed"] == true
                    && node.agent["version"] != version
            })
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>();
        let notice = if outdated.is_empty() {
            String::new()
        } else {
            format!("需升级 Agent 的子服务器：{}", outdated.join("、"))
        };
        if !nodes
            .iter()
            .any(|node| node.id == "local" && node.agent["deployed"] == true)
        {
            return Ok(notice);
        }
        if !notice.is_empty() {
            progress(notice.clone());
        }
        progress("正在升级本机 Agent 并等待健康检查".into());
        let stdout = run(
            Command::new(&self.daemon.cli)
                .args(["nodes", "upgrade-local"])
                .env_remove("MIOBRIDGE_UPGRADE_TASK"),
            None,
            Duration::from_secs(1800),
            1024 * 1024,
        )
        .await?
        .success()?;
        Ok(format!("{}\n{}", stdout.trim(), notice)
            .trim_end()
            .to_owned())
    }
    pub async fn uninstall(&self, purge: bool) -> Result<String> {
        require_linux()?;
        let dir = &self.core.config.paths.base;
        let home = home()?;
        if purge && dir.try_exists()? {
            validate_purge(dir, &home)?;
        }
        let local = self
            .core
            .repository
            .list(false)
            .await?
            .into_iter()
            .find(|node| node.id == "local");
        let installed = home.join(".local/bin/miobridge-agent").exists()
            || Path::new("/etc/systemd/system/miobridge-agent.service").exists();
        if installed
            || local
                .as_ref()
                .is_some_and(|node| node.agent["deployed"] == true)
        {
            let local = match local {
                Some(node) => node,
                None => self
                    .core
                    .repository
                    .configure_local(true)
                    .await?
                    .context("无法注册本机 Agent")?,
            };
            Remote::new(self.core.clone())
                .agent_action(
                    &local,
                    "uninstall",
                    &json!({"preserveConfig":!purge,"preserveData":!purge}),
                )
                .await?;
        }
        self.daemon.uninstall().await?;
        remove_file(&self.daemon.cli)?;
        remove_file(&self.daemon.cli.with_file_name(".miobridge-cli-version"))?;
        if purge {
            if dir.try_exists()? {
                validate_purge(dir, &home)?;
                fs::remove_dir_all(dir)?;
            }
            Ok("MioBridge CLI, configuration, data, and managed dependencies removed.".into())
        } else {
            Ok("MioBridge CLI removed. Configuration and data were preserved.".into())
        }
    }
}

fn validate_purge(dir: &Path, home: &Path) -> Result<()> {
    let root = dir.canonicalize()?;
    let user = home.canonicalize()?;
    ensure!(
        dir.symlink_metadata()?.is_dir()
            && root.components().count() >= 3
            && !user.starts_with(&root)
            && root != user.join(".config")
            && root != user.join(".local")
            && (root == user.join(".config/miobridge")
                || root.join("config.yaml").is_file()
                || root.join("dist/dashboard/provider.json").is_file()),
        "拒绝清理非 MioBridge 配置目录: {}",
        root.display()
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn purge_rejects_home_ancestors_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let base = home.join(".config/miobridge");
        fs::create_dir_all(&base).unwrap();
        assert!(validate_purge(&base, &home).is_ok());
        for parent in [home.as_path(), dir.path(), Path::new("/")] {
            assert!(validate_purge(parent, &home).is_err());
        }
        let link = home.join("link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert!(validate_purge(&link, &home).is_err());
    }
}
