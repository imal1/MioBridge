use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug)]
pub struct RuntimePaths {
    pub base: PathBuf,
    pub config: PathBuf,
    pub template: PathBuf,
    pub data: PathBuf,
    pub logs: PathBuf,
    pub backups: PathBuf,
    pub dist: PathBuf,
    pub bin: PathBuf,
    pub repository_bin: Option<PathBuf>,
}

impl RuntimePaths {
    pub fn discover() -> Result<Self> {
        let base = match env::var_os("MIOBRIDGE_CONFIG_DIR") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => PathBuf::from(env::var_os("HOME").context("HOME is not set")?)
                .join(".config/miobridge"),
        };
        let mut paths = Self::new(std::path::absolute(base)?);
        // A development binary can use the checkout's tools. The installed
        // binary must never resolve arbitrary programs in its working directory.
        paths.repository_bin = env::current_exe().ok().and_then(|file| {
            file.ancestors()
                .find(|p| p.join("packages/core/resources/template.yaml").is_file())
                .map(|root| root.join("bin"))
        });
        Ok(paths)
    }

    pub fn new(base: impl Into<PathBuf>) -> Self {
        let base = base.into();
        Self {
            config: base.join("config.yaml"),
            template: base.join("template.yaml"),
            data: base.join("www"),
            logs: base.join("log"),
            backups: base.join("backup"),
            dist: base.join("dist"),
            bin: base.join("bin"),
            base,
            repository_bin: None,
        }
    }

    pub fn managed(&self, key: &str) -> Result<PathBuf> {
        validate_key(key)?;
        Ok(self.base.join(key))
    }

    pub fn binary_candidates(&self, name: &str) -> Result<Vec<PathBuf>> {
        ensure!(
            !name.is_empty() && !name.contains(['/', '\\']) && !matches!(name, "." | ".."),
            "Invalid binary name: {name}"
        );
        let mut dirs = vec![self.bin.clone()];
        dirs.extend(self.repository_bin.clone());
        if let Some(path) = env::var_os("PATH") {
            dirs.extend(env::split_paths(&path).filter(|p| p.is_absolute()));
        }
        Ok(dirs.iter().map(|d| d.join(name)).collect())
    }
}

pub fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn validate_key(key: &str) -> Result<()> {
    ensure!(
        !key.is_empty()
            && !key.contains(['\\', '\0'])
            && key
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..")
            && Path::new(key)
                .components()
                .all(|v| matches!(v, Component::Normal(_))),
        "非法的 state key: {key}"
    );
    Ok(())
}
pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("创建目录失败: {}", path.display()))
}

pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("读取失败: {}", path.display())),
    }
}

/// Never write live state in place. The temporary file lives in the destination
/// directory so the rename is atomic even if /tmp is on another filesystem.
pub fn atomic_write(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    atomic_write_mode(path, data, 0o600)
}
pub fn atomic_write_mode(path: &Path, data: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    private_dir(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(data.as_ref())?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| format!("写入失败: {}", path.display()))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_escaping_state_keys_and_binary_names() {
        let p = RuntimePaths::new("/isolated");
        for key in ["", "/tmp/file", "..", "dir/../secret", ".", "a//b", "x\\y"] {
            assert!(p.managed(key).is_err(), "{key}");
        }
        assert_eq!(
            p.managed("valid/file").unwrap(),
            PathBuf::from("/isolated/valid/file")
        );
        assert!(p.binary_candidates("../mihomo").is_err());
        assert_eq!(
            p.binary_candidates("mihomo").unwrap()[0],
            p.bin.join("mihomo")
        );
    }
    #[test]
    fn write_renames_private_files_and_leaves_no_partial_data() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a/b");
        atomic_write(&path, "old").unwrap();
        let old = File::open(&path).unwrap();
        atomic_write(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(old.metadata().unwrap().len(), 3);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
