use super::{Dashboard, HttpRequest};
use crate::{id_part, subscriptions::clean_diagnostic};
use anyhow::{Context, Result, ensure};
use axum::response::Response;
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use miobridge_core::{StateStore, config, metrics::timestamp};
use miobridge_protocol::{iso_now, now_ms};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

pub(super) async fn records(state: &StateStore, prefix: &str) -> Result<Vec<Value>> {
    let mut items = vec![];
    for key in state.keys(prefix).await? {
        if let Ok(Some(item)) = state.read::<Value>(&key).await
            && item.is_object()
        {
            items.push(item);
        }
    }
    Ok(items)
}
fn when(item: &Value) -> i64 {
    item["startedAt"]
        .as_i64()
        .or_else(|| timestamp(&item["createdAt"]))
        .or_else(|| timestamp(&item["timestamp"]))
        .unwrap_or(0)
}
fn average(values: &[i64]) -> Option<i64> {
    (!values.is_empty()).then(|| {
        (values.iter().map(|n| *n as f64).sum::<f64>() / values.len() as f64).round() as i64
    })
}
fn rate(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 0.0).then(|| (numerator / denominator * 10000.0).round() / 100.0)
}
async fn metrics(app: &Dashboard, range: &str) -> Result<Value> {
    let core = &app.core;
    let state = &core.state;
    let range = if range.is_empty() { "24h" } else { range };
    let cutoff = now_ms()
        - match range {
            "7d" => 7,
            "30d" => 30,
            _ => 1,
        } * 86_400_000i64;
    let (snapshot, history, mut tasks, jobs) = tokio::try_join!(
        core.metrics(),
        core.metric_history(cutoff),
        records(state, "deployment-tasks/"),
        app.jobs.list()
    )?;
    tasks
        .retain(|v| when(v) >= cutoff && matches!(v["status"].as_str(), Some("success" | "error")));
    let successful = tasks.iter().filter(|v| v["status"] == "success").count();
    let mut durations = vec![];
    let mut steps: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for task in &tasks {
        if let Some(end) = task["finishedAt"].as_i64()
            && when(task) > 0
        {
            durations.push(end - when(task));
        }
        let Some(id) = task["taskId"].as_str().filter(|s| id_part(s).is_ok()) else {
            continue;
        };
        let mut events = records(state, &format!("deployment-events/{id}/")).await?;
        events.sort_by_key(when);
        for pair in events.windows(2) {
            let step = pair[0]["step"].as_str().unwrap_or("unknown").to_owned();
            steps
                .entry(step)
                .or_default()
                .push(when(&pair[1]) - when(&pair[0]));
        }
    }
    let steps: BTreeMap<_, _> = steps
        .into_iter()
        .map(|(k, values)| (k, average(&values)))
        .collect();
    let completed: Vec<_> = jobs
        .iter()
        .filter(|j| {
            when(j) >= cutoff
                && matches!(
                    j["status"].as_str(),
                    Some("succeeded" | "partial" | "failed")
                )
        })
        .collect();
    let total = |key: &str| {
        completed
            .iter()
            .filter_map(|j| j[key].as_f64())
            .sum::<f64>()
    };
    let mut ages = vec![];
    let mut online = vec![];
    for item in history.iter().chain(std::iter::once(&snapshot)) {
        let enabled = item["enabledNodes"].as_f64().unwrap_or_default();
        if enabled > 0.0 {
            online.push(item["onlineNodes"].as_f64().unwrap_or_default() / enabled);
        }
        if let Some(age) = item["artifacts"]["clash"]["ageSeconds"].as_i64() {
            ages.push(age);
        }
    }
    let summary = json!({"deploymentSuccessRate":rate(successful as f64,tasks.len() as f64),"deploymentCompleted":tasks.len(),
        "deploymentAverageDurationMs":average(&durations),"deploymentStepAverageDurationMs":steps,
        "agentOnlineRate":rate(online.iter().sum(),online.len() as f64),"sourceSuccessRate":rate(total("sourcesSucceeded"),total("sourcesTotal")),
        "subscriptionSuccessRate":rate(completed.iter().filter(|j|j["status"]!="failed").count() as f64,completed.len() as f64),
        "subscriptionJobs":completed.len(),"artifactAverageAgeSeconds":average(&ages),"artifactMaximumAgeSeconds":ages.iter().max()});
    Ok(json!({"range":range,"snapshot":snapshot,"history":history,"summary":summary}))
}

fn parse_time(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|d| d.timestamp_millis())
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        })
        .or_else(|| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|d| d.and_utc().timestamp_millis())
        })
}
fn line_time(line: &str) -> Option<i64> {
    static ISO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}[T ][0-9:.+-]+Z?").unwrap());
    if line.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(line)
    {
        for field in ["timestamp", "time", "createdAt"] {
            if let Some(time) = timestamp(&v[field]) {
                return Some(time);
            }
        }
    }
    parse_time(ISO.find(line)?.as_str())
}
struct Filter {
    query: String,
    component: String,
    from: Option<i64>,
    to: Option<i64>,
}
impl Filter {
    fn new(req: &HttpRequest) -> Result<Self> {
        let read = |key: &str| {
            let value = req.q(key).trim();
            if value.is_empty() {
                Ok(None)
            } else {
                parse_time(value)
                    .map(Some)
                    .with_context(|| format!("无效时间: {value}"))
            }
        };
        Ok(Self {
            query: req.q("q").trim().to_lowercase(),
            component: req.q("component").trim().to_lowercase(),
            from: read("from")?,
            to: read("to")?,
        })
    }
    fn matches(&self, line: &str, remote: bool) -> bool {
        if !remote && (!self.query.is_empty() || !self.component.is_empty()) {
            let lower = line.to_lowercase();
            if !lower.contains(&self.query) || !lower.contains(&self.component) {
                return false;
            }
        }
        if self.from.is_none() && self.to.is_none() {
            return true;
        }
        line_time(line)
            .is_some_and(|t| self.from.is_none_or(|f| t >= f) && self.to.is_none_or(|to| t <= to))
    }
}
async fn subscription_log(app: &Dashboard, id: &str) -> Result<Vec<String>> {
    let job = app.jobs.get(id).await?.context("订阅任务不存在")?;
    let mut lines = vec![];
    for event in app.jobs.events(id, "").await? {
        let text = |key: &str| event[key].as_str().unwrap_or_default();
        lines.push(format!(
            "{} [{}] {} ({}%)",
            text("timestamp"),
            text("status"),
            clean_diagnostic(text("message")),
            event["progress"]
        ));
    }
    let stamp = ["finishedAt", "startedAt", "createdAt"]
        .into_iter()
        .find_map(|k| job[k].as_str())
        .unwrap_or_default();
    for (key, label) in [("warnings", "warn"), ("errors", "error")] {
        for message in job[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            for line in clean_diagnostic(message).lines().filter(|s| !s.is_empty()) {
                lines.push(format!("{stamp} [{label}] {line}"));
            }
        }
    }
    Ok(lines)
}
async fn logs(app: &Dashboard, req: &HttpRequest) -> Result<Response> {
    let node = req.q("node").trim();
    let file = req.q("file").trim();
    let level = req.q("level").trim();
    let task = if req.q("taskId").is_empty() {
        req.q("task")
    } else {
        req.q("taskId")
    }
    .trim();
    let filter = Filter::new(req)?;
    let source = match req.q("source").trim() {
        "" if node.is_empty() || node == "local" => "control",
        "" => "agent",
        s => s,
    };
    let data = match source {
        "control" => {
            let mut tail = app.core.log_tail(10_000, level)?;
            let snapshot = tokio::task::spawn_blocking(move || tail.poll()).await??;
            let entries: Vec<_> = snapshot
                .entries
                .iter()
                .filter(|e| {
                    (file.is_empty() || e.file == file) && filter.matches(&e.content, false)
                })
                .collect();
            let selected = if file.is_empty() {
                entries
                    .last()
                    .map(|e| &e.file)
                    .or(snapshot.files.last())
                    .map(String::as_str)
                    .unwrap_or_default()
            } else {
                file
            };
            let lines = entries
                .iter()
                .skip(entries.len().saturating_sub(2000))
                .map(|e| &e.content)
                .collect::<Vec<_>>();
            json!({"source":source,"file":selected,"files":snapshot.files,"lines":lines,"updatedAt":snapshot.updated_at,"nodeId":"local","nodeName":"控制面"})
        }
        "subscription" | "deployment" => {
            ensure!(
                !task.is_empty(),
                "{}任务日志需要 taskId",
                if source == "subscription" {
                    "订阅"
                } else {
                    "部署"
                }
            );
            let lines = if source == "subscription" {
                subscription_log(app, task).await?
            } else {
                let events = records(
                    &app.core.state,
                    &format!("deployment-events/{}/", id_part(task)?),
                )
                .await?;
                events
                    .iter()
                    .map(|v| {
                        format!(
                            "{} {} {} {}",
                            v["timestamp"].as_str().unwrap_or(""),
                            v["status"].as_str().unwrap_or("").to_uppercase(),
                            v["step"].as_str().unwrap_or(""),
                            v["message"].as_str().unwrap_or("")
                        )
                    })
                    .collect()
            };
            let expected = if level.is_empty() || level == "all" {
                None
            } else {
                Some(Regex::new(&format!(r"(?i)\b{}\b", regex::escape(level)))?)
            };
            let lines = lines
                .into_iter()
                .filter(|s| {
                    filter.matches(s, false) && expected.as_ref().is_none_or(|rx| rx.is_match(s))
                })
                .collect::<Vec<_>>();
            let name = format!("{task}.log");
            json!({"source":source,"file":name,"files":[name],"lines":&lines[lines.len().saturating_sub(2000)..],"updatedAt":iso_now(),"taskId":task})
        }
        _ => {
            ensure!(!node.is_empty(), "Agent 日志需要节点");
            let record = app.core.repository.find(node).await?;
            let query = [req.q("q"), req.q("component"), task]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            match app.core.agent.logs(&record, file, level, &query).await {
                Ok(mut data) => {
                    if let Some(lines) = data["lines"].as_array_mut() {
                        lines.retain(|s| s.as_str().is_some_and(|l| filter.matches(l, true)));
                    }
                    data
                }
                Err(e) => {
                    return Ok(req.problem(502, "LOG_QUERY_FAILED", &e.to_string(), true, None));
                }
            }
        }
    };
    Ok(req.ok(data))
}

pub(super) async fn route(app: &Dashboard, req: &HttpRequest) -> Result<Option<Response>> {
    let response = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/logs") => logs(app, req)
            .await
            .unwrap_or_else(|e| req.failure(400, "INVALID_LOG_QUERY", &e.to_string())),
        ("GET", "/api/metrics") => req.ok(metrics(app, req.q("range")).await?),
        ("GET", "/api/diagnostics") => {
            let (status, preflight, artifacts, components) = tokio::join!(
                app.core.status(),
                app.core.preflight_report(),
                app.jobs.artifacts(None),
                super::components::states(app, &[], false)
            );
            let validation = config::validate(&app.core.config.load()?);
            req.ok(json!({"generatedAt":iso_now(),"config":validation,"status":status?,"subscription":preflight?,
                "artifacts":{"artifacts":artifacts?},"components":components?}))
        }
        _ => return Ok(None),
    };
    Ok(Some(response))
}
