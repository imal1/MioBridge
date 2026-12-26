//! Measure source text, including tests and the untouched dashboard. Read the
//! worktree so a deletion, an unstaged edit and a new file count consistently.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Default, Debug, Serialize)]
pub struct Count {
    files: usize,
    bytes: usize,
    lines: usize,
}
impl Count {
    fn add(&mut self, bytes: &[u8]) {
        self.files += 1;
        self.bytes += bytes.len();
        self.lines += bytes.iter().filter(|&&b| b == b'\n').count()
            + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    by_language: BTreeMap<&'static str, Count>,
    total: Count,
    rust_byte_percent: f64,
    rust_line_percent: f64,
}

fn language(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()? {
        "rs" => "Rust",
        "ts" | "tsx" | "mts" | "cts" => "TypeScript",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "css" | "scss" | "less" => "CSS",
        "html" => "HTML",
        "sh" | "bash" | "zsh" => "Shell",
        "py" => "Python",
        "Dockerfile" => "Dockerfile",
        _ => return None,
    })
}

fn inventory(paths: BTreeSet<PathBuf>) -> Result<Inventory> {
    let mut total = Count::default();
    let mut by_language = BTreeMap::<_, Count>::new();
    for path in paths {
        let Some(name) = language(&path) else {
            continue;
        };
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        let content = fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        by_language.entry(name).or_default().add(&content);
        total.add(&content);
    }
    let rust = by_language.get("Rust").context("no Rust sources found")?;
    ensure!(total.bytes > 0 && total.lines > 0, "empty source tree");
    Ok(Inventory {
        rust_byte_percent: 100.0 * rust.bytes as f64 / total.bytes as f64,
        rust_line_percent: 100.0 * rust.lines as f64 / total.lines as f64,
        by_language,
        total,
    })
}

pub fn workspace_sources() -> Result<Inventory> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let files = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(&root)
        .output()?;
    ensure!(files.status.success(), "git ls-files failed");
    let paths = files
        .stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| root.join(OsStr::from_bytes(p)))
        .collect();
    inventory(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_source_bytes_and_physical_lines_once_without_following_symlinks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = |name: &str| root.path().join(name);
        fs::write(file("one.rs"), "测\nabc\n")?;
        fs::write(file("test.tsx"), "ab\ncd")?;
        fs::write(file("type.d.ts"), "")?;
        fs::write(file("schema.json"), "ignore")?;
        std::os::unix::fs::symlink(file("one.rs"), file("alias.rs"))?;
        let result = inventory(
            [
                "one.rs",
                "one.rs",
                "test.tsx",
                "type.d.ts",
                "schema.json",
                "deleted.rs",
                "alias.rs",
            ]
            .into_iter()
            .map(file)
            .collect(),
        )?;
        assert_eq!(result.total.files, 3);
        assert_eq!(result.total.bytes, 13);
        assert_eq!(result.total.lines, 4);
        assert_eq!(result.by_language["Rust"].bytes, 8);
        assert_eq!(result.rust_line_percent, 50.0);
        assert!((result.rust_byte_percent - 800.0 / 13.0).abs() < 1e-10);
        Ok(())
    }
}
