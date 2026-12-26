use crate::MioBridgeCore;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use miobridge_protocol::{VERSION, iso_now, iso_time, now_ms};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs::File, io::BufReader};

const DAY: i64 = 86_400_000;

#[derive(Deserialize)]
struct Counts {
    // IgnoredAny is zero-sized. No proxy configuration or secret is retained
    // while counting the top-level sequence.
    proxies: Vec<IgnoredAny>,
}

pub fn timestamp(v: &Value) -> Option<i64> {
    DateTime::parse_from_rfc3339(v.as_str()?)
        .ok()
        .map(|t| t.timestamp_millis())
}
fn day_key(file: &str) -> Option<(i64, bool)> {
    let name = file.strip_prefix("metrics/")?;
    if let Some(iso) = name.strip_suffix(".jsonl") {
        let date = NaiveDate::parse_from_str(iso, "%Y-%m-%d").ok()?;
        Some((
            date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis(),
            true,
        ))
    } else {
        Some((name.strip_suffix(".json")?.parse().ok()?, false))
    }
}
fn snapshots(text: &str) -> impl Iterator<Item = (i64, Value)> + '_ {
    text.lines().filter_map(|line| {
        let value: Value = serde_json::from_str(line).ok()?;
        Some((timestamp(&value["timestamp"])?, value))
    })
}

impl MioBridgeCore {
    pub fn artifact_status(&self) -> Result<Value> {
        let file = match File::open(self.clash_path()?) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(json!({"clashExists":false}));
            }
            Err(e) => return Err(e.into()),
        };
        let stat = file.metadata()?;
        let modified: DateTime<Utc> = stat.modified()?.into();
        let mut status = json!({"clashExists":true,"clashSize":stat.len(),"clashLastUpdated":iso_time(modified.timestamp_millis())});
        if let Ok(counts) = serde_yaml_ng::from_reader::<_, Counts>(BufReader::new(file)) {
            status["nodesCount"] = json!(counts.proxies.len());
        }
        Ok(status)
    }
    pub async fn status(&self) -> Result<Value> {
        let mut result = self.artifact_status()?;
        let version = self.mihomo.version().await;
        if let Err(error) = &version {
            self.log(
                "error",
                "获取 mihomo 版本失败",
                json!({"error": format!("Error: {error}")}),
            );
        }
        result["mihomoAvailable"] = version.is_ok().into();
        result["mihomoVersion"] = version.unwrap_or_else(|_| "unknown".to_owned()).into();
        result["uptime"] = json!(self.started.elapsed().as_secs_f64());
        result["version"] = VERSION.into();
        if let Some(commit) = option_env!("MIOBRIDGE_BUILD_COMMIT") {
            result["gitCommit"] = commit.into();
        }
        if let Some(time) = option_env!("MIOBRIDGE_BUILD_TIME") {
            result["buildTime"] = time.into();
        }
        Ok(result)
    }
    pub async fn metrics(&self) -> Result<Value> {
        let (status, cluster, last) = tokio::try_join!(
            self.status(),
            self.aggregation.status(false),
            self.state.get("artifact-state/last-update.json")
        )?;
        let mut clash = json!({"exists":status["clashExists"]});
        if let Some(ms) = timestamp(&status["clashLastUpdated"]) {
            clash["ageSeconds"] = json!((now_ms() - ms).max(0) / 1000);
        }
        if status["clashSize"].is_number() {
            clash["size"] = status["clashSize"].clone();
        }
        let mut snapshot = json!({"timestamp":iso_now(),"version":VERSION,"uptime":status["uptime"],
            "enabledNodes":cluster["totalNodes"],"onlineNodes":cluster["onlineNodes"],"sources":cluster["totalProxies"],
            "proxies":status["nodesCount"].as_u64().unwrap_or_default(),"mihomoAvailable":status["mihomoAvailable"],"artifacts":{"clash":clash}});
        if let Some(item) = last.and_then(|text| serde_json::from_str::<Value>(&text).ok())
            && matches!(
                item["status"].as_str(),
                Some("success" | "partial" | "failed")
            )
            && item["timestamp"].is_string()
        {
            let mut generation = json!({"status":item["status"],"timestamp":item["timestamp"]});
            if item["durationMs"].is_number() {
                generation["durationMs"] = item["durationMs"].clone();
            }
            snapshot["lastGeneration"] = generation;
        }
        Ok(snapshot)
    }
    pub async fn record_metric(&self, snapshot: &Value) -> Result<()> {
        let now = timestamp(&snapshot["timestamp"]).context("无法识别指标时间")?;
        let _guard = self.state.lock("metrics").await?;
        let key = format!("metrics/{}.jsonl", &iso_time(now)[..10]);
        let mut data = self.state.get(&key).await?.unwrap_or_default();
        if !data.is_empty() && !data.ends_with('\n') {
            data.push('\n');
        }
        data.push_str(&snapshot.to_string());
        data.push('\n');
        self.state.set(&key, &data).await?;
        for file in self.state.keys("metrics/").await? {
            let Some((at, daily)) = day_key(&file) else {
                continue;
            };
            if at < now - 30 * DAY {
                self.state.delete(&file).await?;
            } else if daily && at < now - 7 * DAY {
                let original = self.state.get(&file).await?.unwrap_or_default();
                let mut hourly = BTreeMap::new();
                for (time, sample) in snapshots(&original) {
                    hourly.insert(time.div_euclid(3600000), sample);
                }
                let mut output = String::new();
                for sample in hourly.into_values() {
                    output.push_str(&sample.to_string());
                    output.push('\n');
                }
                if output != original {
                    self.state.set(&file, &output).await?;
                }
            }
        }
        Ok(())
    }
    pub async fn metric_history(&self, cutoff: i64) -> Result<Vec<Value>> {
        let mut data = vec![];
        for file in self.state.keys("metrics/").await? {
            let Some((at, daily)) = day_key(&file) else {
                continue;
            };
            if at + if daily { DAY } else { 0 } < cutoff {
                continue;
            }
            let raw = self.state.get(&file).await?.unwrap_or_default();
            for (time, mut item) in snapshots(&raw).filter(|(t, _)| *t >= cutoff) {
                item["artifacts"] = if let Some(clash) = item["artifacts"].get("clash") {
                    json!({"clash":clash})
                } else {
                    json!({})
                };
                data.push((time, item));
            }
        }
        data.sort_by_key(|(t, _)| *t);
        Ok(data.into_iter().map(|(_, v)| v).collect())
    }
}
