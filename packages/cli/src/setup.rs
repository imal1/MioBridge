use crate::{
    platform::{self, Download, Downloader, MIHOMO_VERSION, Progress},
    remote::Remote,
};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use miobridge_core::{
    MioBridgeCore,
    runtime::{atomic_write, executable, private_dir},
};
use serde_json::json;
use std::{
    env,
    fs::{self, File},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;

fn confirm(message: &str) -> Result<bool> {
    if !io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{message} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn discover(core: &MioBridgeCore, name: &str) -> Result<Option<(&'static str, PathBuf)>> {
    let (var, key) = match name {
        "mihomo" => ("MIOBRIDGE_MIHOMO_PATH", "mihomo_path"),
        _ => ("MIOBRIDGE_SING_BOX_PATH", "sing_box_path"),
    };
    let doc = core.config.load()?;
    for value in [env::var(var).ok().as_deref(), doc["binaries"][key].as_str()]
        .into_iter()
        .flatten()
        .filter(|v| !v.is_empty())
    {
        let path = PathBuf::from(value);
        for p in [&path, &path.join(name)] {
            if executable(p) {
                return Ok(Some(("configured", p.clone())));
            }
        }
    }
    let paths = &core.config.paths;
    for p in paths.binary_candidates(name)? {
        if executable(&p) {
            return Ok(Some((
                if p.starts_with(&paths.bin) {
                    "managed"
                } else {
                    "PATH"
                },
                p,
            )));
        }
    }
    Ok(None)
}

async fn install_mihomo(file: Download, sha256: &str, destination: &Path) -> Result<()> {
    ensure!(
        file.sha256.eq_ignore_ascii_case(sha256),
        "Checksum mismatch for mihomo"
    );
    let parent = destination.parent().context("Invalid binary directory")?;
    private_dir(parent)?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    let mut reader = GzDecoder::new(file.file).take(256 * 1024 * 1024 + 1);
    let length = io::copy(&mut reader, &mut temporary)?;
    ensure!(
        length > 0 && length <= 256 * 1024 * 1024,
        "Invalid mihomo archive size"
    );
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    temporary.as_file().sync_all()?;
    // Linux refuses to run executables with an open writable descriptor.
    let path = temporary.into_temp_path();
    let actual = platform::probe(&path, "-v").await?;
    ensure!(
        actual.contains(MIHOMO_VERSION.trim_start_matches('v')),
        "Version validation failed for mihomo: expected {MIHOMO_VERSION}"
    );
    path.persist(destination).map_err(|e| e.error)?;
    platform::sync_directory(parent)?;
    Ok(())
}

pub async fn dependencies(core: &MioBridgeCore, yes: bool) -> Result<String> {
    let arch = platform::require_linux()?;
    let paths = &core.config.paths;
    core.auth.ensure(Some(!paths.config.exists())).await?;
    let _guard = core.state.lock("dependency-setup").await?;
    let mut lines = vec![];
    for (name, capability) in [
        ("mihomo", "Clash conversion and validation"),
        ("sing-box", "optional local source discovery"),
    ] {
        let mut origin = discover(core, name)?;
        let mut installed = false;
        if origin.is_none()
            && name == "mihomo"
            && (yes
                || confirm(&format!(
                    "Install pinned mihomo {MIHOMO_VERSION} to {}?",
                    paths.bin.display()
                ))?)
        {
            let artifact = platform::mihomo_artifact(arch)?;
            let progress: Progress = Arc::new(|text| eprintln!("{text}"));
            let file = Downloader::new()?
                .download(&artifact.url, name, 128 * 1024 * 1024, &progress)
                .await?;
            let target = paths.bin.join(name);
            install_mihomo(file, artifact.sha256, &target).await?;
            origin = Some(("managed", target));
            installed = true;
        }
        let status = origin
            .map(|(origin, path)| format!("{origin} ({})", path.display()))
            .unwrap_or_else(|| "missing".into());
        let optional = if name == "mihomo" { "" } else { " [optional]" };
        let marker = if installed { " [installed]" } else { "" };
        lines.push(format!("{name}: {status}{optional} — {capability}{marker}"));
    }
    Ok(lines.join("\n"))
}
pub async fn configure(
    core: &Arc<MioBridgeCore>,
    enabled: Option<bool>,
    yes: bool,
) -> Result<String> {
    let node = core
        .repository
        .list(false)
        .await?
        .into_iter()
        .find(|n| n.id == "local");
    let previous = node.is_some();
    let enabled = match enabled {
        Some(value) => value,
        None if yes => true,
        None => confirm(&format!(
            "Configure this server as a local node? (currently {})",
            if previous { "enabled" } else { "disabled" }
        ))?,
    };
    if !enabled
        && let Some(local) = node
        && confirm("同时卸载本机 Agent？配置将保留。")?
    {
        Remote::new(core.clone())
            .agent_action(
                &local,
                "uninstall",
                &json!({"preserveConfig":true,"preserveData":true}),
            )
            .await?;
    }
    core.repository.configure_local(enabled).await?;
    let state = if enabled { "enabled" } else { "disabled" };
    let changed = if previous != enabled {
        " [changed]"
    } else {
        ""
    };
    let message = if enabled {
        "Local node enabled. Agent installation is required for all-kernel monitoring."
    } else {
        "Local node disabled. Child nodes are unchanged."
    };
    Ok(format!("local-node: {state}{changed} — {message}"))
}
pub async fn export_agent(core: &MioBridgeCore, output: &Path) -> Result<()> {
    let mut node = core
        .repository
        .find("local")
        .await
        .context("Local node is not configured")?;
    if node.kernels.is_empty() {
        node = core
            .repository
            .configure_local(true)
            .await?
            .context("Local node is not configured")?;
    }
    let output = std::path::absolute(output)?;
    let parent = output.parent().context("Missing directory")?;
    ensure!(parent.is_dir(), "Output directory does not exist");
    atomic_write(&output, node.agent_yaml())?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    fn archive(payload: &str) -> Download {
        let mut writer = GzEncoder::new(NamedTempFile::new().unwrap(), Compression::fast());
        writer.write_all(payload.as_bytes()).unwrap();
        let mut file = writer.finish().unwrap();
        std::io::Seek::rewind(&mut file).unwrap();
        Download {
            sha256: miobridge_core::digest(fs::read(file.path()).unwrap()),
            file,
        }
    }
    #[tokio::test]
    async fn checksum_and_version_gate_atomic_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mihomo");
        fs::write(&path, "old").unwrap();
        for version in ["0.1.2", "1.19.12"] {
            let file = archive(&format!("#!/bin/sh\necho {version}\n"));
            let digest = file.sha256.clone();
            if version == "0.1.2" {
                assert!(install_mihomo(archive("bad"), "fake", &path).await.is_err());
                assert!(install_mihomo(file, &digest, &path).await.is_err());
                assert_eq!(fs::read_to_string(&path).unwrap(), "old");
            } else {
                install_mihomo(file, &digest, &path).await.unwrap();
                assert!(executable(&path));
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
    }
}
