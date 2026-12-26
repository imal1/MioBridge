use crate::{Config, MioBridgeCore, nodes::sensitive, runtime::private_dir};
use anyhow::Result;
use chrono::NaiveDate;
use miobridge_protocol::{iso_now, now_ms};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};

const MAX_LINE: u64 = 1024 * 1024;
const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
fn level(input: &str) -> Option<&'static str> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z])(debug|info|warn(?:ing)?|error)(?:$|[^a-z])").unwrap()
    });
    match PATTERN
        .captures(input)?
        .get(1)?
        .as_str()
        .to_ascii_lowercase()
        .as_str()
    {
        "debug" => Some("debug"),
        "info" => Some("info"),
        "warn" | "warning" => Some("warn"),
        "error" => Some("error"),
        _ => None,
    }
}

pub fn redact(text: &str, secrets: &[&str]) -> String {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)-----BEGIN [^-]*PRIVATE KEY-----.*?-----END [^-]*PRIVATE KEY-----")
            .unwrap()
    });
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:vless|vmess|trojan|ssr?|hysteria2|hy2|tuic|wireguard)://\S+").unwrap()
    });
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:password|secret|token|authorization|x-signature)\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap()
    });
    let mut cleaned = PRIVATE.replace_all(text, "[redacted]").into_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        cleaned = cleaned.replace(secret, "[redacted]");
    }
    let links = LINK.replace_all(&cleaned, "[代理凭据已隐藏]");
    FIELD.replace_all(&links, "$1[redacted]").into_owned()
}
fn redact_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = redact(s, &[]),
        Value::Array(a) => a.iter_mut().for_each(redact_value),
        Value::Object(o) => {
            for (k, v) in o {
                if sensitive(k) {
                    *v = "[已隐藏]".into()
                } else {
                    redact_value(v)
                }
            }
        }
        _ => {}
    }
}
#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub file: String,
    pub line_number: usize,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<&'static str>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogResult {
    pub entries: VecDeque<LogEntry>,
    pub files: Vec<String>,
    pub updated_at: String,
}

fn log_files(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(list) => list,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut files = vec![];
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str().filter(|s| s.ends_with(".log"))
        {
            files.push(name.to_owned())
        }
    }
    files.sort();
    Ok(files)
}

#[derive(Default)]
struct Cursor {
    inode: u64,
    length: u64,
    modified: Option<SystemTime>,
    offset: u64,
    line: usize,
}
pub struct LogTail {
    directory: PathBuf,
    initial: Option<usize>,
    expected: String,
    cursors: HashMap<String, Cursor>,
}
impl LogTail {
    pub fn new(directory: PathBuf, lines: usize, level: &str) -> Self {
        let mut expected = level.trim().to_ascii_lowercase();
        if expected == "warning" {
            expected = "warn".into();
        }
        if expected == "all" {
            expected.clear();
        }
        Self {
            directory,
            initial: Some(lines),
            expected,
            cursors: Default::default(),
        }
    }
    /// Hold only the requested tail and a cursor for each file. Polls seek to
    /// the last complete line so subsequent appends cost O(new bytes).
    pub fn poll(&mut self) -> Result<LogResult> {
        let names = log_files(&self.directory)?;
        self.cursors
            .retain(|name, _| names.binary_search(name).is_ok());
        let mut entries = VecDeque::new();
        let mut files = vec![];
        let limit = self.initial.take().unwrap_or(usize::MAX);
        for name in names {
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(self.directory.join(&name))
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            files.push(name.clone());
            let stat = file.metadata()?;
            let cursor = self.cursors.entry(name.clone()).or_default();
            if stat.ino() == cursor.inode
                && stat.len() == cursor.length
                && stat.modified().ok() == cursor.modified
            {
                continue;
            }
            if stat.ino() != cursor.inode || stat.len() <= cursor.length {
                *cursor = Cursor::default();
            }
            cursor.inode = stat.ino();
            cursor.length = stat.len();
            cursor.modified = stat.modified().ok();
            let mut reader = BufReader::new(file);
            reader.seek(SeekFrom::Start(cursor.offset))?;
            let mut buffer = vec![];
            loop {
                buffer.clear();
                let bytes = reader
                    .by_ref()
                    .take(MAX_LINE)
                    .read_until(b'\n', &mut buffer)?;
                if bytes == 0 {
                    break;
                }
                let mut complete = buffer.last() == Some(&b'\n');
                let mut extra = 0;
                if !complete && bytes as u64 == MAX_LINE {
                    extra = reader.skip_until(b'\n')?;
                    complete = extra > 0;
                }
                if complete {
                    cursor.offset += (bytes + extra) as u64;
                }
                let text = String::from_utf8_lossy(&buffer);
                let content = text.trim_end_matches(['\r', '\n']);
                let number = cursor.line + 1;
                if complete {
                    cursor.line = number;
                }
                if limit == 0 || content.is_empty() {
                    continue;
                }
                let found = level(content);
                if !self.expected.is_empty() && found != Some(self.expected.as_str()) {
                    continue;
                }
                if entries.len() == limit {
                    entries.pop_front();
                }
                entries.push_back(LogEntry {
                    file: name.clone(),
                    line_number: number,
                    content: content.to_owned(),
                    level: found,
                });
            }
        }
        Ok(LogResult {
            entries,
            files,
            updated_at: iso_now(),
        })
    }
}

fn clean(dir: &Path, keep: i64) -> Result<()> {
    let cutoff = now_ms() - keep.clamp(1, 3650) * 86_400_000;
    for name in log_files(dir)? {
        if let Some(day) = name
            .strip_prefix("miobridge-")
            .and_then(|s| s.strip_suffix(".log"))
            && let Ok(date) = NaiveDate::parse_from_str(day, "%Y-%m-%d")
            && date
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis()
                < cutoff
        {
            let _ = fs::remove_file(dir.join(name));
        }
    }
    Ok(())
}
impl MioBridgeCore {
    pub fn log_tail(&self, lines: usize, level: &str) -> Result<LogTail> {
        Ok(LogTail::new(
            self.config.directory("log_dir")?,
            lines,
            level,
        ))
    }
    pub fn log(&self, kind: &str, message: &str, metadata: Value) {
        self.config.log(kind, message, metadata);
    }
}

impl Config {
    pub(crate) fn log(&self, kind: &str, message: &str, metadata: Value) {
        if let Err(e) = self.write_log(kind, message, metadata) {
            eprintln!("日志写入失败: {e}");
        }
    }
    fn write_log(&self, kind: &str, message: &str, mut metadata: Value) -> Result<()> {
        let doc = self.load()?;
        let rank = |name: &str| LEVELS.iter().position(|s| *s == name).unwrap_or(1);
        if rank(kind) < rank(doc["logs"]["level"].as_str().unwrap_or("info")) {
            return Ok(());
        }
        let timestamp = iso_now();
        let dir = self.directory("log_dir")?;
        private_dir(&dir)?;
        let path = dir.join(format!("miobridge-{}.log", &timestamp[..10]));
        if !path.exists() {
            clean(
                &dir,
                doc["logs"]["task_retention_days"].as_i64().unwrap_or(14),
            )?;
        }
        let mut entry = json!({"timestamp":timestamp,"level":kind,"message":redact(message,&[])});
        if !metadata.is_null() {
            redact_value(&mut metadata);
            entry["metadata"] = metadata;
        }
        let mut file: File = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        file.write_all(format!("{entry}\n").as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_tail_append_and_rotation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("a.log");
        fs::write(&file, "INFO started\r\nERROR first\r\n")?;
        fs::write(dir.path().join("b.log"), "WARNING message\nplain line\n")?;
        fs::write(dir.path().join("ignore.txt"), "error\n")?;
        let mut tail = LogTail::new(dir.path().into(), 1, "error");
        let items = tail.poll()?;
        assert_eq!(items.files, ["a.log", "b.log"]);
        assert_eq!(items.entries[0].line_number, 2);
        let mut writer = OpenOptions::new().append(true).open(&file)?;
        writeln!(writer, "WARN then\nERROR appended")?;
        assert_eq!(tail.poll()?.entries[0].content, "ERROR appended");
        assert!(tail.poll()?.entries.is_empty());
        fs::write(&file, "ERROR truncated\n")?;
        assert_eq!(tail.poll()?.entries[0].line_number, 1);
        let both = LogTail::new(dir.path().into(), 2, "").poll()?;
        assert_eq!(both.entries[0].level, Some("warn"));
        assert!(both.entries[1].level.is_none());
        Ok(())
    }
    #[test]
    fn redact_credentials_and_nested_metadata() {
        let mut item = json!({"ssh":{"privateKey":"forbidden"},"list":["trojan://forbidden@one.org:443",{"password":"forbidden"}],"message":"token=forbidden"});
        redact_value(&mut item);
        assert!(!item.to_string().contains("forbidden"));
        assert!(
            !redact(
                "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY----- secret=\"a b\"",
                &[]
            )
            .contains("abc")
        );
    }
}
