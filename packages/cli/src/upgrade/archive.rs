//! Stream archives into private staging directories on the respective target
//! filesystems. No live file is touched before both entry points are verified.
use crate::{
    dashboard::provider::Provider,
    platform::{Progress, probe, sync_directory, version_string},
};
use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use miobridge_core::{
    RuntimePaths,
    runtime::{atomic_write_mode, private_dir},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
};
use tempfile::{Builder, TempDir};

const UNPACK_LIMIT: u64 = 512 * 1024 * 1024;

pub(super) fn expected(checksums: &str, name: &str) -> Result<String> {
    let mut matches = checksums.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let file = fields.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    });
    let value = matches
        .next()
        .with_context(|| format!("Checksum entry missing for {name}"))?;
    ensure!(
        matches.all(|item| item == value),
        "Conflicting checksums for {name}"
    );
    Ok(value)
}

pub(super) struct Staged {
    program: TempDir,
    assets: TempDir,
}
impl Staged {
    pub(super) fn extract(
        archive: impl Read,
        executable: &Path,
        paths: &RuntimePaths,
    ) -> Result<Self> {
        let parent = executable.parent().context("Invalid executable path")?;
        private_dir(parent)?;
        private_dir(&paths.dist)?;
        let program = Builder::new()
            .prefix(".miobridge-cli-")
            .tempdir_in(parent)?;
        let assets = Builder::new()
            .prefix(".miobridge-provider-")
            .tempdir_in(&paths.dist)?;
        let mut tar = tar::Archive::new(GzDecoder::new(archive).take(UNPACK_LIMIT + 1));
        let mut size = 0u64;
        for (index, entry) in tar.entries()?.enumerate() {
            ensure!(index < 50_000, "Release archive contains too many entries");
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let relative = path.strip_prefix("./").unwrap_or(&path);
            ensure!(
                !relative.is_absolute()
                    && relative
                        .components()
                        .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
                "Unsafe release archive entry: {}",
                path.display()
            );
            let kind = entry.header().entry_type();
            ensure!(
                kind.is_dir() || kind.is_file(),
                "Unsupported release archive entry: {}",
                path.display()
            );
            if kind.is_dir() {
                continue;
            }
            size = size
                .checked_add(entry.size())
                .context("Release too large")?;
            ensure!(size <= UNPACK_LIMIT, "Release archive exceeds unpack limit");
            let binary = relative == Path::new("miobridge");
            let target = if binary {
                program.path().join("miobridge")
            } else if relative.starts_with("dashboard")
                || relative == Path::new("template.yaml")
                || relative == Path::new("VERSION")
            {
                assets.path().join(relative)
            } else {
                continue;
            };
            let directory = target.parent().context("Release entry has no parent")?;
            private_dir(directory)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&target)?;
            let bytes = io::copy(&mut entry, &mut file)?;
            ensure!(
                bytes == entry.size(),
                "Truncated release archive entry: {}",
                relative.display()
            );
            file.set_permissions(fs::Permissions::from_mode(if binary {
                0o755
            } else {
                0o644
            }))?;
            file.sync_all()?;
        }
        // Read the gzip trailer too. A truncated input must not pass merely
        // because the tar decoder found two zero blocks before the trailer.
        let mut rest = tar.into_inner();
        io::copy(&mut rest, &mut io::sink())?;
        ensure!(rest.limit() > 0, "Release archive exceeds unpack limit");
        ensure!(
            program.path().join("miobridge").is_file(),
            "Release archive entry not found: miobridge"
        );
        let provider = Provider::load(&assets.path().join("dashboard/provider.json"))?;
        ensure!(
            provider.root.join("index.html").is_file(),
            "Release archive has no Dashboard entry point"
        );
        Ok(Self { program, assets })
    }

    pub(super) async fn validate(&self, version: &str) -> Result<()> {
        let reported = probe(&self.program.path().join("miobridge"), "--version").await?;
        let actual = version_string(&reported)?;
        ensure!(
            actual == version,
            "Release version validation failed: expected {version}, got {actual}"
        );
        let metadata = self.assets.path().join("VERSION");
        if metadata.is_file() {
            ensure!(
                version_string(&fs::read_to_string(metadata)?)? == version,
                "Release metadata version mismatch"
            );
        }
        Ok(())
    }
    pub(super) fn install(
        &self,
        executable: &Path,
        paths: &RuntimePaths,
        version: &str,
        progress: &Progress,
    ) -> Result<()> {
        let parent = executable.parent().context("Invalid executable path")?;
        let dashboard = paths.dist.join("dashboard");
        let old_dashboard = self.assets.path().join("previous");
        let old_bin = self.program.path().join("previous");
        let had_program = executable.try_exists()?;
        let had_dashboard = dashboard.try_exists()?;
        if had_program {
            ensure!(
                executable.symlink_metadata()?.file_type().is_file(),
                "Invalid executable target"
            );
            if fs::hard_link(executable, &old_bin).is_err() {
                fs::copy(executable, &old_bin)?;
            }
        }
        if had_dashboard {
            ensure!(
                dashboard.symlink_metadata()?.file_type().is_dir(),
                "Invalid Dashboard target"
            );
            fs::rename(&dashboard, &old_dashboard)?;
        }
        let mut moved_binary = false;
        let mut moved_dashboard = false;
        let committed: Result<()> = (|| {
            fs::rename(self.assets.path().join("dashboard"), &dashboard)?;
            moved_dashboard = true;
            fs::rename(self.program.path().join("miobridge"), executable)?;
            moved_binary = true;
            sync_directory(parent)?;
            sync_directory(&paths.dist)?;
            atomic_write_mode(
                &parent.join(".miobridge-cli-version"),
                format!("{version}\n"),
                0o644,
            )?;
            Ok(())
        })();
        if let Err(e) = committed {
            if moved_binary {
                if had_program {
                    fs::rename(&old_bin, executable)?;
                } else {
                    fs::remove_file(executable)?;
                }
            }
            if moved_dashboard {
                fs::rename(&dashboard, self.assets.path().join("dashboard"))?;
            }
            if had_dashboard {
                fs::rename(&old_dashboard, &dashboard)?;
            }
            bail!("Failed to install release: {e}");
        }
        match self.template(paths) {
            Ok(path) => progress(path),
            Err(e) => progress(format!(
                "Could not install the Mihomo template at {}: {e}",
                paths.template.display()
            )),
        }
        Ok(())
    }
    fn template(&self, paths: &RuntimePaths) -> Result<String> {
        let path = self.assets.path().join("template.yaml");
        let file = File::open(path)?;
        ensure!(
            file.metadata()?.len() <= 16 * 1024 * 1024,
            "Template too large"
        );
        let mut data = vec![];
        file.take(16 * 1024 * 1024).read_to_end(&mut data)?;
        ensure!(!data.is_empty(), "Empty template");
        if paths.template.try_exists()? {
            let staged = paths.base.join("template.yaml.new");
            atomic_write_mode(&staged, data, 0o644)?;
            Ok(format!(
                "Existing template preserved. Review {}. Use template.user.yaml for custom rules.",
                staged.display()
            ))
        } else {
            atomic_write_mode(&paths.template, data, 0o644)?;
            Ok(format!(
                "Mihomo template installed at {}",
                paths.template.display()
            ))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use miobridge_core::runtime::atomic_write;
    use std::sync::Arc;

    fn fixture(link: bool) -> Vec<u8> {
        let gzip = GzEncoder::new(Vec::new(), Compression::fast());
        let mut builder = tar::Builder::new(gzip);
        for (path, content) in [
            ("miobridge", "#!/bin/sh\necho 2.3.0\n"),
            ("VERSION", "2.3.0"),
            (
                "dashboard/provider.json",
                r#"{"schemaVersion":2,"dashboardVersion":"2.3.0","artifactRoot":"web"}"#,
            ),
            ("dashboard/web/index.html", "new dashboard"),
            ("template.yaml", "rules: []\n"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(content.len() as u64);
            builder
                .append_data(&mut header, path, content.as_bytes())
                .unwrap();
        }
        if link {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder
                .append_link(&mut header, "dashboard/web/unsafe", "/etc/passwd")
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }
    #[test]
    fn checksum_requires_the_exact_release_filename_and_unambiguous_hash() {
        let hash = "a".repeat(64);
        let sums = format!("{hash}  agent\n{hash} *cli\n");
        assert_eq!(expected(&sums, "cli").unwrap(), hash);
        assert!(expected(&sums, "li").is_err());
        assert!(expected(&format!("{sums}{} cli", "f".repeat(64)), "cli").is_err());
        assert!(expected("abc  agent", "agent").is_err());
    }
    #[test]
    fn symlinks_and_truncated_gzip_are_rejected_before_install() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("cfg"));
        let program = dir.path().join("cli");
        let release = fixture(false);
        for bytes in [&fixture(true)[..], &release[..release.len() - 3]] {
            assert!(Staged::extract(bytes, &program, &paths).is_err());
        }
        assert!(!program.exists());
        assert!(!paths.dist.join("dashboard").exists());
    }
    #[tokio::test]
    async fn validates_version_and_preserves_live_custom_template() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("cfg"));
        let program = dir.path().join("cli");
        atomic_write(&program, "old").unwrap();
        atomic_write(&paths.template, "custom").unwrap();
        let release = fixture(false);
        let staged = Staged::extract(&release[..], &program, &paths).unwrap();
        assert!(staged.validate("2.4.0").await.is_err());
        assert_eq!(fs::read_to_string(&program).unwrap(), "old");
        staged.validate("2.3.0").await.unwrap();
        let progress: Progress = Arc::new(|_| {});
        staged
            .install(&program, &paths, "2.3.0", &progress)
            .unwrap();
        assert_eq!(fs::read_to_string(&paths.template).unwrap(), "custom");
        assert_eq!(
            fs::read_to_string(paths.base.join("template.yaml.new")).unwrap(),
            "rules: []\n"
        );
        assert_eq!(
            fs::read_to_string(paths.dist.join("dashboard/web/index.html")).unwrap(),
            "new dashboard"
        );
        assert_eq!(probe(&program, "--version").await.unwrap(), "2.3.0");
    }
    #[test]
    fn failing_last_write_restores_old_binary_and_assets_together() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(dir.path().join("cfg"));
        let program = dir.path().join("cli");
        let page = paths.dist.join("dashboard/index.html");
        atomic_write(&program, "old").unwrap();
        atomic_write(&page, "old dashboard").unwrap();
        fs::create_dir(dir.path().join(".miobridge-cli-version")).unwrap();
        let staged = Staged::extract(&fixture(false)[..], &program, &paths).unwrap();
        let progress: Progress = Arc::new(|_| {});
        assert!(
            staged
                .install(&program, &paths, "2.3.0", &progress)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&program).unwrap(), "old");
        assert_eq!(fs::read_to_string(page).unwrap(), "old dashboard");
        assert!(!paths.template.exists());
    }
}
