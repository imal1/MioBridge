use super::{
    fetch,
    lines::{self, Line},
    parser::{self, Feed, Reason},
    probe::{self, Outcome},
};
use crate::{StateStore, conversion::Source, state::StateLock};
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use futures_util::{StreamExt, future::BoxFuture, stream};
use miobridge_protocol::{iso_now, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const KEY: &str = "external-subscriptions/sources.json";
const LOCK: &str = "external-subscriptions/config";
const MAX_AGE: i64 = 72 * 3600 * 1000;
fn uuid() -> String {
    Uuid::new_v4().to_string()
}

pub type Fetcher = Arc<dyn Fn(String) -> BoxFuture<'static, Result<String>> + Send + Sync>;
pub type Prober = Arc<dyn Fn(Value) -> BoxFuture<'static, Outcome> + Send + Sync>;

#[derive(Clone)]
pub struct ExternalSources {
    state: StateStore,
    fetch: Fetcher,
    probe: Prober,
    progress: Arc<Mutex<HashMap<String, Value>>>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
struct Stored {
    id: String,
    kind: String,
    name: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    enabled: bool,
    masked_url: String,
    status: String,
    last_attempt_at: Option<String>,
    last_success_at: Option<String>,
    node_count: usize,
    used_cache: bool,
    error: Option<String>,
    skipped_count: usize,
    skip_reasons: Vec<Reason>,
    revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_refresh_failed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_revision: Option<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    legacy_published_ids: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<Vec<Line>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    removed_ids: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
    accepted_at: Option<String>,
    accepted_urls: Vec<String>,
    accepted_clash_proxies: Vec<Value>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRead {
    pub id: String,
    pub revision: String,
    pub attempted_at: String,
    #[serde(default)]
    pub used_cache: bool,
    pub fresh_urls: Option<Vec<String>>,
    pub fresh_clash_proxies: Option<Vec<Value>>,
}

#[derive(Default)]
pub struct Collected {
    pub sources: Vec<Source>,
    pub errors: Vec<String>,
    pub reads: Vec<ExternalRead>,
    pub summaries: Vec<Value>,
}

#[derive(Default)]
pub struct Catalog {
    pub sources: Vec<Source>,
    pub rows: Vec<Value>,
    pub removed: HashSet<String>,
    pub refreshed: HashSet<String>,
}

pub struct Active {
    pub id: String,
    pub revision: String,
    pub legacy_revision: Option<String>,
}

impl Stored {
    fn owner(&self) -> String {
        format!("external:{}", self.revision)
    }
    fn summary(&self) -> Value {
        let mut result = json!({"id":self.id,"name":self.name,"kind":self.kind,"enabled":self.enabled,
            "maskedUrl":self.masked_url,"status":self.status,"lastAttemptAt":self.last_attempt_at,
            "lastSuccessAt":self.last_success_at,"nodeCount":self.node_count,"usedCache":self.used_cache,
            "error":self.error,"skippedCount":self.skipped_count,"skipReasons":self.skip_reasons});
        if let Some(at) = &self.catalog_updated_at {
            result["catalogUpdatedAt"] = at.clone().into();
        }
        if let Some(at) = &self.catalog_refresh_failed_at {
            result["catalogRefreshFailedAt"] = at.clone().into();
        }
        result
    }
    fn rows(&self) -> Vec<Value> {
        self.lines
            .iter()
            .flatten()
            .map(|line| line.summary(&self.id, &self.name))
            .collect()
    }
    fn fresh(&self) -> bool {
        self.accepted_at
            .as_ref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|at| (0..=MAX_AGE).contains(&(now_ms() - at.timestamp_millis())))
    }
    fn accepted(&self) -> Feed {
        Feed {
            urls: self.accepted_urls.clone(),
            clash_proxies: self.accepted_clash_proxies.clone(),
            ..Default::default()
        }
    }
    fn accept_lines<'a>(&mut self, lines: impl Iterator<Item = &'a Line>) {
        self.accepted_urls.clear();
        self.accepted_clash_proxies.clear();
        for line in lines {
            if let Some(url) = &line.url {
                self.accepted_urls.push(url.clone());
            } else {
                self.accepted_clash_proxies.push(line.proxy.clone());
            }
        }
    }
    fn replace_lines(&mut self, next: Vec<Line>) {
        let retained = next.iter().map(|l| &l.id).collect::<HashSet<_>>();
        for line in self.lines.iter().flatten() {
            if !retained.contains(&line.id) && !self.removed_ids.contains(&line.id) {
                self.removed_ids.push(line.id.clone());
            }
        }
        // Only update previously published IDs. A successful refresh alone
        // cannot promote a candidate to the offline fallback.
        let mut accepted = lines::candidates(&self.accepted());
        lines::identify(&mut accepted, self.lines.as_deref().unwrap_or(&next));
        let published = accepted.iter().map(|l| &l.id).collect::<HashSet<_>>();
        self.accept_lines(next.iter().filter(|l| published.contains(&l.id)));
        self.lines = Some(next);
    }
    fn adopt(&mut self, published: &[Source], next: &[Line]) {
        self.legacy_revision
            .get_or_insert_with(|| self.revision.clone());
        let old_owner = format!(
            "external:{}",
            self.legacy_revision.as_deref().unwrap_or_default()
        );
        let mut prior = published
            .iter()
            .filter(|s| {
                s.external()
                    && s.line_id.is_none()
                    && s.external_source_id
                        .as_ref()
                        .map_or(s.node_id == old_owner, |id| *id == self.id)
            })
            .filter_map(|s| s.as_proxy().map(|p| Line::new(p, None)))
            .collect::<Vec<_>>();
        lines::identify(&mut prior, next);
        for line in prior {
            let key = lines::legacy_key(&line.proxy);
            if line.id.is_empty() {
                let id = self.legacy_published_ids.entry(key).or_insert_with(uuid);
                if !self.removed_ids.contains(id) {
                    self.removed_ids.push(id.clone());
                }
            } else {
                self.legacy_published_ids.insert(key, line.id);
            }
        }
    }
    fn reset(&mut self) {
        self.status = if self.enabled { "pending" } else { "disabled" }.into();
        self.revision = uuid();
        self.refresh_token = None;
        self.last_attempt_at = None;
        self.last_success_at = None;
        self.used_cache = false;
        self.node_count = 0;
        self.error = None;
        self.skipped_count = 0;
        self.skip_reasons.clear();
        self.accepted_at = None;
        self.accepted_urls.clear();
        self.accepted_clash_proxies.clear();
    }
    fn configure(&mut self, input: &Value, new: bool) -> Result<()> {
        let field = |key: &str, prev: &str| -> Result<String> {
            match input.get(key) {
                Some(v) => Ok(v
                    .as_str()
                    .with_context(|| format!("字段 {key} 需要字符串"))?
                    .to_owned()),
                None => Ok(prev.to_owned()),
            }
        };
        let name = field("name", &self.name)?;
        ensure!(
            !name.trim().is_empty() && name.encode_utf16().count() <= 200,
            "来源名称需要 1 到 200 个字符"
        );
        let enabled = input
            .get("enabled")
            .map(|v| v.as_bool().context("启用状态必须是布尔值"))
            .transpose()?
            .unwrap_or(self.enabled);
        let kind = field("kind", &self.kind)?;
        ensure!(new || kind == self.kind, "已保存的来源不能更改类型");
        let mut changed = new;
        let mut pasted = None;
        if kind == "paste" {
            ensure!(input.get("url").is_none(), "粘贴来源只接收节点链接");
            let content = field("content", self.content.as_deref().unwrap_or(""))?;
            if self.content.as_deref() != Some(&content) {
                pasted = Some(parser::paste(&content)?);
                changed = true;
            }
            self.content = Some(content);
            self.masked_url = "粘贴的节点链接".into();
        } else {
            ensure!(
                kind == "url" && input.get("content").is_none(),
                "来源类型或内容无效"
            );
            let raw = field("url", &self.url)?;
            ensure!(
                !raw.trim().is_empty() && raw.len() <= 8192,
                "请填写有效的 HTTP(S) 订阅地址"
            );
            let url = fetch::validate_url(&raw)?;
            changed |= url.as_str() != self.url;
            self.masked_url = format!("{}/…", url.origin().ascii_serialization());
            self.url = url.to_string();
        }
        self.name = name.trim().to_owned();
        self.kind = kind;
        let enabled_changed = self.enabled != enabled;
        self.enabled = enabled;
        if changed || enabled_changed {
            self.reset();
        }
        if changed && (!new || pasted.is_some()) {
            self.catalog_refresh_failed_at = None;
            let next = if let Some(feed) = pasted {
                self.catalog_updated_at = Some(iso_now());
                lines::reconcile(&feed, self.lines.as_deref().unwrap_or_default())
            } else {
                self.catalog_updated_at = None;
                Vec::new()
            };
            self.node_count = next.len();
            self.replace_lines(next);
        }
        Ok(())
    }
    fn record(&mut self, attempt: &Attempt) {
        if self
            .last_attempt_at
            .as_ref()
            .is_some_and(|s| s > &attempt.started)
        {
            return;
        }
        self.last_attempt_at = Some(attempt.started.clone());
        self.error = attempt.error.clone();
        self.skip_reasons = attempt.reasons.clone();
        self.skipped_count = self.skip_reasons.iter().map(|r| r.count).sum();
        self.node_count = attempt.count;
        self.used_cache = attempt.cached;
        self.status = if attempt.cached {
            "cached"
        } else if attempt.error.is_some() {
            "failed"
        } else {
            "success"
        }
        .into();
    }
}

struct Attempt {
    started: String,
    error: Option<String>,
    reasons: Vec<Reason>,
    count: usize,
    cached: bool,
}

impl ExternalSources {
    pub fn new(state: StateStore, binary: Option<PathBuf>) -> Self {
        Self::with_adapters(
            state,
            Arc::new(|url| Box::pin(async move { fetch::fetch(&url).await })),
            Arc::new(move |proxy| Box::pin(probe::probe(binary.clone(), proxy))),
        )
    }
    pub fn with_adapters(state: StateStore, fetch: Fetcher, probe: Prober) -> Self {
        Self {
            state,
            fetch,
            probe,
            progress: Default::default(),
        }
    }
    async fn all(&self) -> Result<Vec<Stored>> {
        let raw = self
            .state
            .read::<Vec<Value>>(KEY)
            .await?
            .unwrap_or_default();
        let legacy = raw.iter().any(|r| r.get("acceptedUrls").is_none());
        let mut published = Vec::new();
        let mut last = None;
        if legacy {
            published = self
                .state
                .read::<Vec<Source>>("artifact-state/sources.json")
                .await?
                .unwrap_or_default();
            last = self
                .state
                .read::<Value>("artifact-state/last-update.json")
                .await?
                .and_then(|v| v["timestamp"].as_str().map(str::to_string));
        }
        let mut records = vec![];
        for item in raw {
            let old = item.get("acceptedUrls").is_none();
            let missing_at = item.get("acceptedAt").is_none();
            let mut record: Stored = serde_json::from_value(item)?;
            if record.kind.is_empty() {
                record.kind = "url".into();
            }
            if old {
                record.accepted_urls = published
                    .iter()
                    .filter(|s| s.external() && s.node_id == record.owner())
                    .map(|s| s.url.to_string())
                    .collect();
                record.legacy_revision = Some(record.revision.clone());
                record.last_success_at = if record.accepted_urls.is_empty() {
                    None
                } else {
                    last.clone()
                };
            }
            if missing_at {
                record.accepted_at = record.last_success_at.clone();
            }
            records.push(record);
        }
        Ok(records)
    }
    async fn mutate<T>(&self, change: impl FnOnce(&mut Vec<Stored>) -> Result<T>) -> Result<T> {
        let _guard = self.state.lock(LOCK).await?;
        let mut records = self.all().await?;
        let result = change(&mut records)?;
        self.state.write(KEY, &records).await?;
        Ok(result)
    }
    pub async fn list(&self) -> Result<Vec<Value>> {
        let records = self.all().await?;
        let progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        Ok(records
            .into_iter()
            .filter(|r| !r.deleted)
            .map(|r| {
                let mut value = r.summary();
                if let Some(p) = r.refresh_token.as_ref().and_then(|id| progress.get(id)) {
                    value["refreshProgress"] = p.clone();
                }
                value
            })
            .collect())
    }
    pub async fn create(&self, input: &Value) -> Result<Value> {
        let mut record = Stored {
            id: uuid(),
            enabled: true,
            kind: "url".into(),
            ..Default::default()
        };
        record.configure(input, true)?;
        self.mutate(move |records| {
            let summary = record.summary();
            records.push(record);
            Ok(summary)
        })
        .await
    }
    pub async fn update(&self, id: &str, input: &Value) -> Result<Option<Value>> {
        self.mutate(|records| {
            let Some(record) = records.iter_mut().find(|r| r.id == id && !r.deleted) else {
                return Ok(None);
            };
            record.configure(input, false)?;
            Ok(Some(record.summary()))
        })
        .await
    }
    pub async fn remove(&self, id: &str) -> Result<bool> {
        self.mutate(|records| {
            let Some(index) = records.iter().position(|r| r.id == id && !r.deleted) else {
                return Ok(false);
            };
            let old = records.remove(index);
            let mut removed = old.removed_ids;
            removed.extend(old.lines.into_iter().flatten().map(|l| l.id));
            if !removed.is_empty() {
                let mut tombstone = Stored {
                    id: old.id,
                    deleted: true,
                    removed_ids: removed,
                    ..Default::default()
                };
                tombstone.reset();
                records.insert(index, tombstone);
            }
            Ok(true)
        })
        .await
    }
    pub async fn lines(&self, id: &str) -> Result<Option<Vec<Value>>> {
        Ok(self
            .all()
            .await?
            .iter()
            .find(|r| r.id == id && !r.deleted)
            .map(Stored::rows))
    }
    pub async fn catalog(&self) -> Result<Catalog> {
        let mut catalog = Catalog::default();
        for r in self.all().await? {
            if r.enabled && !r.deleted {
                catalog.rows.extend(r.rows());
                catalog.sources.extend(
                    r.lines
                        .iter()
                        .flatten()
                        .map(|l| l.source(&r.id, &r.revision)),
                );
                if r.catalog_updated_at.is_some() {
                    catalog.refreshed.insert(r.id);
                }
            }
            catalog.removed.extend(r.removed_ids);
        }
        Ok(catalog)
    }
    pub async fn active(&self) -> Result<Vec<Active>> {
        Ok(self
            .all()
            .await?
            .into_iter()
            .filter(|r| r.enabled && !r.deleted)
            .map(|r| Active {
                id: r.id,
                revision: r.revision,
                legacy_revision: r.legacy_revision,
            })
            .collect())
    }
    pub async fn restore_ids(&self, previous: &mut [Source]) -> Result<()> {
        if !previous.iter().any(|s| s.external() && s.line_id.is_none()) {
            return Ok(());
        }
        let records = self.all().await?;
        for s in previous
            .iter_mut()
            .filter(|s| s.external() && s.line_id.is_none())
        {
            if let Some(owner) = records.iter().find(|r| {
                !r.deleted
                    && s.external_source_id.as_ref().map_or_else(
                        || {
                            r.legacy_revision
                                .as_ref()
                                .is_some_and(|rev| s.node_id == format!("external:{rev}"))
                        },
                        |id| id == &r.id,
                    )
            }) && let Some(proxy) = s.as_proxy()
            {
                s.line_id = owner
                    .legacy_published_ids
                    .get(&lines::legacy_key(&proxy))
                    .cloned();
            }
        }
        Ok(())
    }
}
struct Progress {
    map: Arc<Mutex<HashMap<String, Value>>>,
    token: String,
}
impl Progress {
    fn report(&self, value: Value) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.token.clone(), value);
    }
}
impl Drop for Progress {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.token);
    }
}

impl ExternalSources {
    async fn load(&self, r: &Stored, progress: Option<&Progress>) -> Result<Feed> {
        let content = if r.kind == "paste" {
            r.content.clone().context("请填写节点链接")?
        } else {
            (self.fetch)(r.url.clone()).await?
        };
        if let Some(p) = progress {
            p.report(json!({"phase":"parsing"}));
        }
        // Parsing and validation of a multi-megabyte YAML feed should not block
        // the health or cancellation routes on the HTTP event loop.
        Ok(tokio::task::spawn_blocking(move || parser::parse(&content)).await?)
    }

    pub async fn refresh(&self, id: &str) -> Result<Option<Value>> {
        let started = iso_now();
        let progress = Progress {
            map: self.progress.clone(),
            token: uuid(),
        };
        let Some(snapshot) = self
            .mutate(|records| {
                let Some(current) = records.iter_mut().find(|s| s.id == id && !s.deleted) else {
                    return Ok(None);
                };
                ensure!(current.enabled, "请先启用此来源");
                current.refresh_token = Some(progress.token.clone());
                Ok(Some(current.clone()))
            })
            .await?
        else {
            return Ok(None);
        };
        progress.report(json!({"phase":if snapshot.kind=="paste"{"parsing"}else{"fetching"}}));
        let mut reasons = Vec::new();
        let mut new_lines = None;
        let mut error = None;
        match self.load(&snapshot, Some(&progress)).await {
            Err(e) => error = Some(safe_error(&e)),
            Ok(feed) if !feed.skip_reasons.is_empty() => {
                error = Some(format!(
                    "上游解析未完成：{}",
                    feed.skip_reasons
                        .iter()
                        .map(|v| v.reason.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ));
                reasons = feed.skip_reasons;
            }
            Ok(feed) => {
                let mut next =
                    lines::reconcile(&feed, snapshot.lines.as_deref().unwrap_or_default());
                let total = next.len();
                if total > 0 {
                    progress.report(json!({"phase":"probing","completed":0,"total":total}));
                    let mut tasks = stream::iter(
                        next.iter()
                            .enumerate()
                            .map(|(index, line)| (index, line.proxy.clone()))
                            .collect::<Vec<_>>(),
                    )
                    .map(|(index, proxy)| {
                        let check = (self.probe)(proxy);
                        async move { (index, check.await) }
                    })
                    .buffer_unordered(4);
                    let mut completed = 0;
                    while let Some((index, result)) = tasks.next().await {
                        let line = &mut next[index];
                        match result {
                            Outcome::Untested(reason) => {
                                line.untested_reason = Some(reason.into());
                            }
                            Outcome::Reachable | Outcome::Unreachable => {
                                line.health = if result == Outcome::Reachable {
                                    "reachable"
                                } else {
                                    "unreachable"
                                }
                                .into();
                                line.checked_at = Some(iso_now());
                                line.untested_reason = None;
                            }
                        }
                        completed += 1;
                        progress
                            .report(json!({"phase":"probing","completed":completed,"total":total}));
                    }
                }
                new_lines = Some(next);
            }
        }
        progress.report(json!({"phase":"saving"}));
        // Acquire publication before source config, matching the generator.
        let _publication = if new_lines.is_some() && snapshot.lines.is_none() {
            Some(self.state.lock("subscription-publication").await?)
        } else {
            None
        };
        let published = if _publication.is_some() {
            self.state
                .read::<Vec<Source>>("artifact-state/sources.json")
                .await?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        self.mutate(|records| {
            let current = records
                .iter_mut()
                .find(|s| {
                    s.id == id
                        && !s.deleted
                        && s.revision == snapshot.revision
                        && s.refresh_token.as_deref() == Some(&progress.token)
                })
                .context("来源在刷新期间已变更，请重新刷新")?;
            current.refresh_token = None;
            let attempt = Attempt {
                count: new_lines.as_ref().map_or(current.node_count, Vec::len),
                started: started.clone(),
                error,
                reasons,
                cached: false,
            };
            if let Some(next) = new_lines {
                if current.lines.is_none() {
                    current.adopt(&published, &next);
                }
                current.revision = uuid();
                current.catalog_updated_at = Some(started.clone());
                current.catalog_refresh_failed_at = None;
                if current
                    .last_success_at
                    .as_ref()
                    .is_none_or(|s| s < &started)
                {
                    current.last_success_at = Some(started);
                }
                current.replace_lines(next);
            } else {
                current.catalog_refresh_failed_at = Some(started);
            }
            current.record(&attempt);
            let mut view = current.summary();
            view["lastAttemptAt"] = json!(attempt.started);
            view["error"] = json!(attempt.error);
            view["nodeCount"] = attempt.count.into();
            view["status"] = if attempt.error.is_some() {
                "failed"
            } else {
                "success"
            }
            .into();
            view["usedCache"] = false.into();
            view["skipReasons"] = json!(attempt.reasons);
            view["skippedCount"] = json!(attempt.reasons.iter().map(|r| r.count).sum::<usize>());
            Ok(Some(json!({"source":view,"lines":current.rows()})))
        })
        .await
    }

    pub async fn collect(&self) -> Result<Collected> {
        let initial = self.all().await?;
        let mut attempts = stream::iter(
            initial
                .iter()
                .filter(|r| r.enabled && !r.deleted)
                .cloned()
                .collect::<Vec<_>>(),
        )
        .map(|source| async move {
            let started = iso_now();
            let loaded = self.load(&source, None).await;
            (source, started, loaded)
        })
        .buffered(8);
        let mut results = HashMap::new();
        while let Some((source, started, loaded)) = attempts.next().await {
            let (parsed, error) = match loaded {
                Ok(parsed) if !parsed.empty && parsed.is_empty() => {
                    let reasons = parsed
                        .skip_reasons
                        .iter()
                        .map(|v| v.reason.as_str())
                        .collect::<Vec<_>>()
                        .join("、");
                    (
                        parsed,
                        Some(if reasons.is_empty() {
                            "订阅中没有代理节点".into()
                        } else {
                            reasons
                        }),
                    )
                }
                Ok(parsed) => (parsed, None),
                Err(e) => (Feed::default(), Some(safe_error(&e))),
            };
            results.insert(source.revision, (started, parsed, error));
        }
        let assemble = |records: &mut Vec<Stored>| -> Result<Collected> {
            let mut result = Collected::default();
            for item in records.iter_mut().filter(|s| !s.deleted) {
                if !item.enabled {
                    result.summaries.push(item.summary());
                    continue;
                }
                let (started, parsed, error) = results
                    .remove(&item.revision)
                    .context("订阅来源已变更，请重新生成")?;
                let reasons = parsed.skip_reasons.clone();
                let lines = if error.is_none() {
                    parsed
                } else if item.fresh() {
                    item.accepted()
                } else {
                    Feed::default()
                };
                let attempt = Attempt {
                    count: lines.len(),
                    cached: error.is_some() && !lines.is_empty(),
                    started,
                    error,
                    reasons,
                };
                let mut candidates = lines::candidates(&lines);
                lines::identify(&mut candidates, item.lines.as_deref().unwrap_or_default());
                result.sources.extend(
                    candidates
                        .iter()
                        .map(|line| line.source(&item.id, &item.revision)),
                );
                if let Some(e) = &attempt.error {
                    result.errors.push(format!(
                        "来源 {}：{e}{}",
                        item.name,
                        if attempt.cached {
                            "，已使用缓存"
                        } else {
                            ""
                        }
                    ));
                }
                if !attempt.reasons.is_empty() {
                    let text = attempt
                        .reasons
                        .iter()
                        .map(|r| format!("{} ({})", r.reason, r.count))
                        .collect::<Vec<_>>()
                        .join("、");
                    let count = attempt.reasons.iter().map(|r| r.count).sum::<usize>();
                    result
                        .errors
                        .push(format!("来源 {} 已跳过 {count} 项：{text}", item.name));
                }
                item.record(&attempt);
                result.summaries.push(item.summary());
                result.reads.push(ExternalRead {
                    id: item.id.clone(),
                    revision: item.revision.clone(),
                    attempted_at: attempt.started,
                    used_cache: attempt.cached,
                    fresh_urls: attempt.error.is_none().then_some(lines.urls),
                    fresh_clash_proxies: attempt.error.is_none().then_some(lines.clash_proxies),
                });
            }
            Ok(result)
        };
        if initial.is_empty() {
            return Ok(Collected::default());
        }
        self.mutate(assemble).await
    }

    /// Hold the registry lock from revision validation through the atomic
    /// artifact rename. Only a completed publication may advance acceptedAt.
    pub async fn begin_publish(
        &self,
        owners: &HashSet<String>,
        reads: &[ExternalRead],
    ) -> Result<Publication> {
        let guard = self.state.lock(LOCK).await?;
        let records = self.all().await?;
        let current = records
            .iter()
            .filter(|s| s.enabled && !s.deleted)
            .map(|s| (s.owner(), s))
            .collect::<HashMap<_, _>>();
        ensure!(
            owners.iter().all(|k| current.contains_key(k)),
            "订阅来源已变更，请重新生成"
        );
        for read in reads {
            let item = current
                .get(&format!("external:{}", read.revision))
                .filter(|r| r.id == read.id)
                .context("订阅来源已变更，请重新生成")?;
            ensure!(
                !read.used_cache || item.fresh(),
                "已发布的来源缓存超过 72 小时，请重新生成"
            );
        }
        Ok(Publication {
            state: self.state.clone(),
            records,
            _guard: guard,
        })
    }
}

fn safe_error(error: &anyhow::Error) -> String {
    let message = error.to_string();
    if [
        "订阅地址",
        "订阅内容",
        "上游",
        "读取订阅内容",
        "等待上游",
        "订阅格式",
    ]
    .iter()
    .any(|s| message.starts_with(s))
        && !message.contains("://")
    {
        message
    } else {
        "读取上游订阅失败".into()
    }
}

pub struct Publication {
    state: StateStore,
    records: Vec<Stored>,
    _guard: StateLock,
}
impl Publication {
    pub async fn accept(
        mut self,
        reads: &[ExternalRead],
        selected: Option<&HashSet<String>>,
        legacy: bool,
    ) -> Result<()> {
        let mut changed = false;
        for read in reads {
            let Some(urls) = &read.fresh_urls else {
                continue;
            };
            let item = self
                .records
                .iter_mut()
                .find(|s| s.id == read.id && s.revision == read.revision)
                .context("订阅来源已变更，请重新生成")?;
            let native = read.fresh_clash_proxies.clone().unwrap_or_default();
            if let Some(selected) = selected
                && (!legacy || item.catalog_updated_at.is_some())
            {
                let mut candidates = lines::candidates(&Feed {
                    urls: urls.clone(),
                    clash_proxies: native,
                    ..Default::default()
                });
                lines::identify(&mut candidates, item.lines.as_deref().unwrap_or_default());
                item.accept_lines(
                    candidates
                        .iter()
                        .filter(|l| !l.id.is_empty() && selected.contains(&l.id)),
                );
            } else {
                item.accepted_urls = urls.clone();
                item.accepted_clash_proxies = native;
            }
            item.accepted_at = Some(read.attempted_at.clone());
            if item
                .last_success_at
                .as_ref()
                .is_none_or(|s| s < &read.attempted_at)
            {
                item.last_success_at = item.accepted_at.clone();
            }
            changed = true;
        }
        if changed {
            self.state.write(KEY, &self.records).await?;
        }
        Ok(())
    }
}
