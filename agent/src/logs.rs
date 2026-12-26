use crate::config::Identity;
use miobridge_protocol::{iso_now, process::run};
use serde_json::{Value, json};
use std::{collections::HashMap, env, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    process::Command,
};

const MAX_LINES: usize = 800;
const MAX_BYTES: usize = 4 * 1024 * 1024;

async fn journal() -> String {
    let mut failure = "journalctl unavailable".to_owned();
    for user in [true, false] {
        let mut command = Command::new("journalctl");
        if user {
            command.arg("--user");
        }
        command.args([
            "-u",
            "miobridge-agent.service",
            "-n",
            "800",
            "--no-pager",
            "--output=short-iso",
        ]);
        match run(&mut command, None, Duration::from_secs(5), MAX_BYTES)
            .await
            .and_then(|o| o.success())
        {
            Ok(text) if !text.trim().is_empty() => return text,
            Err(e) => failure = e.to_string(),
            _ => {}
        }
    }
    format!("journalctl 暂不可用: {failure}")
}

async fn agent_log() -> String {
    let home = PathBuf::from(env::var_os("HOME").unwrap_or_default());
    for path in [
        home.join(".local/share/miobridge-agent/agent.log"),
        home.join(".config/miobridge-agent/agent.log"),
        PathBuf::from("/var/log/miobridge-agent.log"),
        PathBuf::from("/etc/miobridge-agent/agent.log"),
    ] {
        let Ok(mut file) = tokio::fs::File::open(path).await else {
            continue;
        };
        let Ok(meta) = file.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let start = meta.len().saturating_sub(MAX_BYTES as u64);
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            continue;
        }
        let mut raw = Vec::new();
        if file
            .take(MAX_BYTES as u64)
            .read_to_end(&mut raw)
            .await
            .is_ok()
        {
            return String::from_utf8_lossy(&raw).into_owned();
        }
    }
    "agent.log 暂不可用".into()
}

fn filter<'a>(text: &'a str, level: &str, q: &str) -> Vec<&'a str> {
    let (level, q) = (level.to_lowercase(), q.to_lowercase());
    let mut lines = text
        .lines()
        .rev()
        .filter(|s| !s.is_empty())
        .take(MAX_LINES)
        .filter(|s| {
            let lower = s.to_lowercase();
            (level == "all" || lower.contains(&level)) && lower.contains(&q)
        })
        .collect::<Vec<_>>();
    lines.reverse();
    lines
}

pub async fn read(node: &Identity, query: &str) -> Value {
    let params = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect::<HashMap<_, _>>();
    let get = |key: &str| params.get(key).map(String::as_str).unwrap_or("");
    let (file, text) = if get("file") == "agent.log" {
        ("agent.log", agent_log().await)
    } else {
        ("journalctl", journal().await)
    };
    json!({"file":file,"files":["journalctl","agent.log"],"lines":filter(&text,get("level"),get("q")),
        "updatedAt":iso_now(),"nodeId":node.id,"nodeName":node.name})
}

#[test]
fn log_filters_are_case_insensitive_and_bounded() {
    let text = format!(
        "old\n{}ERROR Example\ninfo abc\nError other\n",
        "x\n".repeat(900)
    );
    assert_eq!(filter(&text, "error", "example"), vec!["ERROR Example"]);
    assert_eq!(filter(&text, "all", "").len(), MAX_LINES);
    assert!(filter(&text, "", "old").is_empty());
}
