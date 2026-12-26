use crate::{id_part, merge};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use miobridge_core::{
    MioBridgeCore,
    artifacts::{CLASH, Preflight, Progress, Snapshot},
    config,
    logs::redact,
    metrics::timestamp,
};
use miobridge_protocol::{iso_now, iso_time, now_ms};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
use uuid::Uuid;

const POLICY_KEYS: [(&str, &str); 6] = [
    ("enabled", "enabled"),
    ("cron", "cron"),
    ("freshnessHours", "freshness_hours"),
    ("nodeDropPercent", "node_drop_percent"),
    ("retryDelaysMinutes", "retry_delays_minutes"),
    ("backupRetention", "backup_retention"),
];
pub fn validate_policy(input: &Value) -> Result<Value> {
    ensure!(input.is_object(), "订阅策略无效");
    let mut policy = json!({"enabled":false,"cron":"0 */6 * * *","freshnessHours":24,"nodeDropPercent":30,"retryDelaysMinutes":[1,5,15],"backupRetention":30});
    for (name, _) in POLICY_KEYS {
        if !input[name].is_null() {
            policy[name] = input[name].clone();
        }
    }
    policy["enabled"] = (input["enabled"] == true).into();
    config::schedule(policy["cron"].as_str().context("Cron 必须是字符串")?)?;
    ensure!(
        policy["freshnessHours"].as_f64().is_some_and(|v| v >= 1.0),
        "新鲜度必须大于 0"
    );
    ensure!(
        policy["nodeDropPercent"]
            .as_f64()
            .is_some_and(|v| (0.0..=100.0).contains(&v)),
        "节点突降阈值必须为 0 到 100"
    );
    ensure!(
        policy["retryDelaysMinutes"]
            .as_array()
            .is_some_and(|a| a.iter().all(|v| v.as_f64().is_some_and(|v| v >= 0.0))),
        "重试退避配置无效"
    );
    ensure!(
        policy["backupRetention"].as_u64().is_some_and(|n| n > 0),
        "备份保留数必须大于 0"
    );
    Ok(policy)
}
fn timezone(doc: &Value) -> String {
    doc["app"]["timezone"]
        .as_str()
        .map(String::from)
        .or_else(|| std::env::var("TZ").ok())
        .or_else(|| iana_time_zone::get_timezone().ok())
        .unwrap_or_else(|| "UTC".into())
}
pub fn clean_diagnostic(message: &str) -> String {
    static AUTH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(\bauthorization[ \t]*[:=][ \t]*)(?:bearer|basic)[ \t]+[^\s,;]+").unwrap()
    });
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b[a-z][a-z\d+.-]*://\S+").unwrap());
    let value = AUTH.replace_all(message, "$1[redacted]");
    redact(&URL.replace_all(&value, "[地址已隐藏]"), &[])
}
fn clean_messages(input: &[String]) -> Vec<String> {
    input.iter().map(|s| clean_diagnostic(s)).collect()
}
fn job_key(id: &str) -> Result<String> {
    Ok(format!("subscription-jobs/{}.json", id_part(id)?))
}
pub fn finished(job: &Value) -> bool {
    matches!(
        job["status"].as_str(),
        Some("succeeded" | "partial" | "failed" | "blocked")
    )
}

#[derive(Clone)]
pub struct Jobs {
    core: Arc<MioBridgeCore>,
    queue: Arc<Mutex<()>>,
    change: Arc<AtomicU64>,
    last_purge: Arc<AtomicI64>,
}
impl Jobs {
    pub fn new(core: Arc<MioBridgeCore>) -> Self {
        Self {
            core,
            queue: Default::default(),
            change: Default::default(),
            last_purge: Default::default(),
        }
    }

    pub async fn policy(&self) -> Result<Value> {
        let state = &self.core.state;
        let _guard = state.lock("subscription-policy").await?;
        if let Some(raw) = state.get("subscription-policy.json").await? {
            self.update_policy(&serde_json::from_str(&raw)?).await?;
            state.set("subscription-policy.json.migrated", &raw).await?;
            state.delete("subscription-policy.json").await?;
        }
        let doc = self.core.config.load()?;
        let mut values = json!({});
        for (public, internal) in POLICY_KEYS {
            values[public] = doc["subscription"][internal].clone();
        }
        let mut policy = validate_policy(&values)?;
        let tz = timezone(&doc);
        if policy["enabled"] == true {
            let next = config::next_run(policy["cron"].as_str().unwrap(), Utc::now(), &tz)?;
            policy["nextRun"] = iso_time(next.timestamp_millis()).into();
        }
        policy["timezone"] = tz.into();
        Ok(policy)
    }
    pub async fn update_policy(&self, input: &Value) -> Result<Value> {
        let policy = validate_policy(input)?;
        config::next_run(
            policy["cron"].as_str().unwrap(),
            Utc::now(),
            &timezone(&self.core.config.load()?),
        )?;
        let changes = POLICY_KEYS
            .map(|(name, field)| (format!("subscription.{field}"), policy[name].clone()));
        self.core.config.set(&changes).await?;
        Ok(policy)
    }

    pub async fn artifacts(&self, name: Option<&str>) -> Result<Value> {
        if let Some(name) = name {
            ensure!(name == CLASH, "不支持的产物: {name}");
        }
        let policy = self.policy().await?;
        let status = self.core.artifact_status()?;
        if status["clashExists"] != true {
            return Ok(
                json!([{"name":CLASH,"exists":false,"valid":false,"size":0,"freshness":"invalid","validationError":"文件不存在"}]),
            );
        }
        let age =
            (now_ms() - timestamp(&status["clashLastUpdated"]).unwrap_or_default()).max(0) / 1000;
        let threshold = policy["freshnessHours"].as_f64().unwrap_or(24.0) * 3600.0;
        let valid = status["nodesCount"].is_number();
        let freshness = if !valid {
            "invalid"
        } else if policy["enabled"] != true {
            "fresh"
        } else if age as f64 > threshold {
            "stale"
        } else if age as f64 >= threshold * 0.8 {
            "expiring"
        } else {
            "fresh"
        };
        let mut result = json!({"name":CLASH,"exists":true,"valid":valid,"size":status["clashSize"],"updatedAt":status["clashLastUpdated"],"ageSeconds":age,"freshness":freshness});
        if !valid {
            result["validationError"] = if status["clashSize"] == 0 {
                "文件为空"
            } else {
                "Clash YAML 不包含 proxies"
            }
            .into();
        }
        Ok(json!([result]))
    }
    pub fn preview(&self, name: &str) -> Result<Value> {
        use std::io::Read;
        ensure!(name == CLASH, "不支持的产物: {name}");
        let mut bytes = vec![];
        fs::File::open(self.core.clash_path()?)?
            .take(200004)
            .read_to_end(&mut bytes)?;
        let input = String::from_utf8_lossy(&bytes);
        let mut units = 0;
        let mut content = String::new();
        for ch in input.chars() {
            units += ch.len_utf16();
            if units > 50000 {
                break;
            }
            content.push(ch);
        }
        Ok(json!({"name":CLASH,"content":content,"truncated":units>50000,"limit":50000}))
    }

    async fn save(&self, job: &Value) -> Result<()> {
        let id = id_part(job["id"].as_str().context("缺少任务编号")?)?;
        let prefix = format!("subscription-events/{id}/");
        let state = &self.core.state;
        let _guard = state.lock(&format!("subscription-event/{id}")).await?;
        let next = state
            .keys(&prefix)
            .await?
            .iter()
            .filter_map(|s| {
                s.strip_prefix(&prefix)?
                    .strip_suffix(".json")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0)
            + 1;
        let event_id = format!("{next:08}");
        let event = json!({"jobId":id,"eventId":event_id,"timestamp":iso_now(),"status":job["status"],"step":job["step"],"progress":job["progress"],"message":job["message"]});
        // Readers seeing the terminal snapshot must be able to resume all
        // events, even if the process exits immediately after the rename.
        state
            .write(&format!("{prefix}{event_id}.json"), &event)
            .await?;
        state.write(&job_key(id)?, job).await
    }
    async fn patch(&self, id: &str, changes: Value) -> Result<Value> {
        let mut job = self.require(id).await?;
        merge(&mut job, changes);
        self.save(&job).await?;
        Ok(job)
    }
    pub async fn list(&self) -> Result<Vec<Value>> {
        let state = &self.core.state;
        let now = now_ms();
        let purge = now - self.last_purge.load(Ordering::Relaxed) > 3600000;
        let mut jobs = vec![];
        for key in state.keys("subscription-jobs/").await? {
            let Ok(Some(job)) = state.read::<Value>(&key).await else {
                continue;
            };
            let Some(id) = job["id"].as_str().filter(|s| id_part(s).is_ok()) else {
                continue;
            };
            if key != job_key(id)? {
                continue;
            }
            if purge && timestamp(&job["finishedAt"]).is_some_and(|t| t < now - 30 * 86400000) {
                state.delete(&key).await?;
                for event in state.keys(&format!("subscription-events/{id}/")).await? {
                    state.delete(&event).await?;
                }
                continue;
            }
            jobs.push(job);
        }
        if purge {
            self.last_purge.store(now, Ordering::Relaxed);
        }
        jobs.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
        Ok(jobs)
    }
    pub async fn get(&self, id: &str) -> Result<Option<Value>> {
        self.core.state.read(&job_key(id)?).await
    }
    async fn require(&self, id: &str) -> Result<Value> {
        self.get(id)
            .await?
            .with_context(|| format!("订阅任务 {id} 不存在"))
    }
    pub async fn events(&self, id: &str, after: &str) -> Result<Vec<Value>> {
        self.require(id).await?;
        let prefix = format!("subscription-events/{}/", id_part(id)?);
        let mut keys = self.core.state.keys(&prefix).await?;
        keys.sort();
        let mut events = vec![];
        for key in keys {
            if let Ok(Some(value)) = self.core.state.read::<Value>(&key).await
                && value["eventId"].as_str().is_some_and(|v| v > after)
            {
                events.push(value);
            }
        }
        Ok(events)
    }
    pub async fn recover(&self) -> Result<()> {
        for mut job in self.list().await?.into_iter().rev() {
            let Some(id) = job["id"].as_str().map(String::from) else {
                continue;
            };
            match job["status"].as_str() {
                Some("running") => {
                    let mut errors = job["errors"].as_array().cloned().unwrap_or_default();
                    errors.push("TASK_INTERRUPTED".into());
                    merge(
                        &mut job,
                        json!({"status":"failed","step":"done","progress":100,"message":"服务重启导致任务中断，可重试","errors":errors,"finishedAt":iso_now()}),
                    );
                    self.save(&job).await?;
                }
                Some("queued") => self.dispatch(id, None),
                _ => {}
            }
        }
        Ok(())
    }

    async fn details(&self, p: &Preflight) -> Result<Value> {
        let mut warnings = clean_messages(&p.warnings);
        if p.ready {
            let policy = self.policy().await?;
            let drop = policy["nodeDropPercent"].as_f64().unwrap_or(30.0);
            if let Some(last) = self
                .list()
                .await?
                .into_iter()
                .find(|j| matches!(j["status"].as_str(), Some("succeeded" | "partial")))
                && let Some(old) = last["nodesGenerated"].as_u64()
                && (p.nodes_estimated as f64) < old as f64 * (1.0 - drop / 100.0)
            {
                warnings.push(format!(
                    "预计节点从 {old} 降至 {}，超过 {drop}% 突降阈值",
                    p.nodes_estimated
                ));
            }
        }
        Ok(
            json!({"sourcesTotal":p.sources_total,"sourcesSucceeded":p.sources_succeeded,"externalSources":p.external_sources,"warnings":warnings}),
        )
    }
    pub async fn start(&self, key: Option<&str>, force: bool) -> Result<Value> {
        self.enqueue(key, false, json!({"force":force})).await
    }
    pub async fn retry(&self, id: &str) -> Result<Value> {
        let job = self.require(id).await?;
        ensure!(
            matches!(job["status"].as_str(), Some("failed" | "partial")),
            "只有失败或部分成功任务可以重试"
        );
        self.enqueue(None, false, json!({"retryOf":id})).await
    }
    async fn enqueue(&self, key: Option<&str>, scheduled: bool, extra: Value) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        let key = key.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&id);
        let _guard = self
            .core
            .state
            .lock(&format!(
                "subscription-start/{}",
                miobridge_core::digest(key)
            ))
            .await?;
        if let Some(existing) = self
            .list()
            .await?
            .into_iter()
            .find(|j| j["idempotencyKey"] == key)
        {
            if existing["preflightRejected"] == true {
                bail!(
                    "{}",
                    existing["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
            return Ok(json!({"jobId":existing["id"]}));
        }
        let mut job = json!({"force":false,"id":id,"idempotencyKey":key,"actorRole":"admin","status":"queued","step":"collect",
            "progress":0,"message":"订阅生成任务已进入队列","nodesGenerated":0,"errors":[],"createdAt":iso_now(),"sourcesTotal":0,"sourcesSucceeded":0,"warnings":[]});
        merge(&mut job, extra);
        let mut snapshot = None;
        if scheduled {
            job["scheduled"] = true.into();
        } else {
            let errors = match self.core.preflight().await {
                Ok(p) => {
                    merge(&mut job, self.details(&p).await?);
                    if p.ready {
                        snapshot = Some(p.snapshot);
                        vec![]
                    } else {
                        clean_messages(&p.blocking_errors)
                    }
                }
                Err(e) => vec![clean_diagnostic(&e.to_string())],
            };
            if !errors.is_empty() {
                merge(
                    &mut job,
                    json!({"status":"failed","preflightRejected":true,"step":"done","progress":100,"message":"订阅来源预检失败","errors":errors,"finishedAt":iso_now()}),
                );
                self.save(&job).await?;
                bail!("{}", errors.join("; "));
            }
        }
        self.save(&job).await?;
        self.dispatch(id.clone(), snapshot);
        Ok(json!({"jobId":id}))
    }
    fn dispatch(&self, id: String, snapshot: Option<Snapshot>) {
        let service = self.clone();
        tokio::spawn(async move {
            if let Err(error) = service.run(&id, snapshot).await {
                service.core.log(
                    "error",
                    "订阅任务执行失败",
                    json!({"jobId":id,"error":clean_diagnostic(&error.to_string())}),
                );
            }
        });
    }

    async fn run(&self, id: &str, snapshot: Option<Snapshot>) -> Result<()> {
        let _queue = self.queue.lock().await;
        let _guard = self
            .core
            .state
            .lock(&format!("subscription-run/{}", id_part(id)?))
            .await?;
        let initial = self.require(id).await?;
        if initial["status"] != "queued" {
            return Ok(());
        }
        if let Err(error) = self.generate(id, initial, snapshot).await {
            let reason = clean_diagnostic(&error.to_string());
            let retry = self.schedule_retry(&self.require(id).await?).await;
            self.patch(id,json!({"status":"failed","step":"done","progress":100,"message":"订阅生成失败","clashGenerated":false,"errors":[reason],"finishedAt":iso_now()})).await?;
            self.core
                .notifications
                .notify("subscription.failed", "订阅生成失败，请查看任务日志".into());
            self.core
                .log("error", "订阅生成失败", json!({"jobId":id,"error":reason}));
            retry?;
        }
        Ok(())
    }

    async fn generate(
        &self,
        id: &str,
        mut job: Value,
        mut snapshot: Option<Snapshot>,
    ) -> Result<()> {
        let started = iso_now();
        if snapshot.is_none() {
            let p = self.core.preflight().await?;
            let mut patch = self.details(&p).await?;
            merge(
                &mut patch,
                json!({"status":"running","step":"collect","message":"订阅来源预检","startedAt":started}),
            );
            job = self.patch(id, patch).await?;
            ensure!(p.ready, "{}", p.blocking_errors.join("; "));
            snapshot = Some(p.snapshot);
        }
        let service = self.clone();
        let key = id.to_owned();
        let progress: Progress = Arc::new(move |step| {
            let (service, key, started) = (service.clone(), key.clone(), started.clone());
            Box::pin(async move {
                let percent = match step {
                    "collect" => 10,
                    "convert" => 50,
                    "validate" => 75,
                    "publish" => 90,
                    "backup" => 97,
                    _ => 0,
                };
                service.patch(&key,json!({"status":"running","step":step,"progress":percent,"message":format!("订阅生成：{step}"),"startedAt":started})).await?;
                Ok(())
            })
        });
        let result = self
            .core
            .update_subscription(snapshot, Some(progress))
            .await?;
        let policy = self.policy().await?;
        let clash = self.artifacts(None).await?;
        ensure!(
            clash[0]["valid"] == true,
            "{}",
            clash[0]["validationError"]
                .as_str()
                .unwrap_or("Clash 文件无效")
        );
        self.patch(id,json!({"status":"running","step":"backup","progress":97,"message":"保存订阅备份并清理保留范围"})).await?;
        self.cleanup(policy["backupRetention"].as_u64().unwrap_or(30) as usize)?;
        let mut seen = HashSet::new();
        let warnings: Vec<_> = [&job["warnings"], &result["warnings"]]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(Value::as_str)
            .map(clean_diagnostic)
            .filter(|s| seen.insert(s.clone()))
            .collect();
        let (status, message) = if warnings.is_empty() {
            ("succeeded", "订阅生成完成")
        } else {
            ("partial", "Clash 订阅已生成，部分来源有警告")
        };
        self.patch(id,json!({"status":status,"step":"done","progress":100,"message":message,"externalSources":result["externalSources"],
            "clashGenerated":true,"nodesGenerated":result["nodesCount"],"diff":result["diff"],"warnings":warnings,"errors":[],
            "backupId":result["backupCreated"],"finishedAt":iso_now()})).await?;
        Ok(())
    }

    fn cleanup(&self, retention: usize) -> Result<()> {
        static BACKUP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^clash_\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}\.yaml$").unwrap()
        });
        let dir = self.core.config.directory("backup_dir")?;
        if !dir.is_dir() {
            return Ok(());
        }
        let mut files = vec![];
        for item in fs::read_dir(dir)? {
            let item = item?;
            if item.file_type()?.is_file()
                && item
                    .file_name()
                    .to_str()
                    .is_some_and(|s| BACKUP.is_match(s))
            {
                files.push(item.path());
            }
        }
        files.sort();
        for file in files.into_iter().rev().skip(retention) {
            fs::remove_file(file)?;
        }
        Ok(())
    }

    pub fn sources_changed(&self) {
        let version = self.change.fetch_add(1, Ordering::Relaxed) + 1;
        if self
            .core
            .config
            .load()
            .is_ok_and(|doc| doc["subscription"]["auto_regenerate"] == false)
        {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if service.change.load(Ordering::Relaxed) == version {
                let _ = service.start(None, false).await;
            }
        });
    }
    async fn schedule_retry(&self, job: &Value) -> Result<()> {
        let policy = self.policy().await?;
        let attempt = job["retryAttempt"].as_u64().unwrap_or(0) as usize;
        let Some(delay) = policy["retryDelaysMinutes"][attempt].as_f64() else {
            return Ok(());
        };
        let id = id_part(job["id"].as_str().context("任务缺少 id")?)?;
        let root = job["retryRootId"].as_str().unwrap_or(id);
        self.core
            .state
            .write(
                &format!("subscription-retries/{id}.json"),
                &json!({"sourceJobId":id,"rootJobId":root,
            "attempt":attempt+1,"dueAt":now_ms().saturating_add((delay*60000.0) as i64)}),
            )
            .await
    }
    pub async fn tick(&self, now: i64) -> Result<()> {
        let state = &self.core.state;
        for key in state.keys("subscription-retries/").await? {
            let Ok(Some(record)) = state.read::<Value>(&key).await else {
                continue;
            };
            let Some(root) = record["rootJobId"].as_str() else {
                continue;
            };
            let Some(attempt) = record["attempt"].as_u64() else {
                continue;
            };
            if record["dueAt"].as_i64().is_some_and(|at|at<=now)
                && self.enqueue(Some(&format!("policy-retry:{root}:{attempt}")),true,json!({"retryOf":record["sourceJobId"],"retryAttempt":attempt,"retryRootId":root})).await.is_ok(){
                state.delete(&key).await?;
            }
        }
        let policy = self.policy().await?;
        if policy["enabled"] != true {
            return Ok(());
        }
        let minute = now.div_euclid(60000) * 60000;
        let after = DateTime::from_timestamp_millis(minute - 1).context("调度时间无效")?;
        let next = config::next_run(
            policy["cron"].as_str().unwrap(),
            after,
            policy["timezone"].as_str().unwrap_or("UTC"),
        )?;
        if next.timestamp_millis() != minute {
            return Ok(());
        }
        let slot = &iso_time(now)[..16];
        let last = "subscription-schedule/last-slot.txt";
        if state.get(last).await?.as_deref() != Some(slot) {
            self.enqueue(Some(&format!("schedule:{slot}")), true, json!({}))
                .await?;
            state.set(last, slot).await?;
        }
        Ok(())
    }
}
