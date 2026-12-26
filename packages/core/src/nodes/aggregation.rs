use super::{AgentClient, Node, NodeRepository};
use crate::{
    conversion::{Source, sources::directly_countable},
    digest,
    notifications::Webhook,
};
use anyhow::{Result, ensure};
use chrono::DateTime;
use futures_util::{StreamExt, stream};
use miobridge_protocol::{KERNELS, KernelStatus, VERSION, iso_now, iso_time, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol_str::SmolStr;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SOURCE_TIMEOUT: Duration = Duration::from_secs(10);
const STATUS_TTL: Duration = Duration::from_secs(15);
const SOURCE_TTL: Duration = Duration::from_secs(300);

#[derive(Default, Clone)]
pub struct Collection {
    pub sources: Vec<Source>,
    pub errors: Vec<String>,
    pub cached: bool,
    pub collected_at: Option<i64>,
    pub kernels: Option<Vec<KernelStatus>>,
}

// Historical on-disk snapshots can also contain location and proxy fields.
// Ignore them at decode time and bind only the current profile. Retain nodeId
// in the serialized form for installations rolling back to a 2.x controller.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedSource {
    url: SmolStr,
    kernel: SmolStr,
    node_id: SmolStr,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSnapshot {
    #[serde(skip)]
    etag: Option<String>,
    #[serde(skip)]
    direct_links: OnceLock<bool>,
    sources: Vec<CachedSource>,
    collected_at: i64,
    kernels: Option<Vec<KernelStatus>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
}

impl RawSnapshot {
    fn directly_countable(&self, node: &Node) -> bool {
        // validate_sources checks uniqueness and reconciles the exact number
        // of raw links per kernel. Profiles can change after that validation.
        node.proxy.is_none()
            && self.kernels.as_ref().is_some_and(|kernels| {
                kernels
                    .iter()
                    .all(|k| k.nodes_count == 0 || node.kernels.iter().any(|n| n.kind == k.kind))
            })
            && *self
                .direct_links
                .get_or_init(|| self.sources.iter().all(|s| directly_countable(&s.url)))
    }

    fn bind(&self, node: &Node) -> Vec<Source> {
        // This is deliberately the *last* step, after all cache and in-flight
        // paths. The same raw reply can serve callers with different profiles.
        let id = SmolStr::new(&node.id);
        let name = SmolStr::new(&node.name);
        let location = SmolStr::new(&node.location);
        let proxy = node.proxy.clone().map(Arc::new);
        let mut result = Vec::with_capacity(self.sources.len());
        for s in &self.sources {
            if s.kernel == "external" || !node.kernels.iter().any(|k| k.kind == s.kernel) {
                continue;
            }
            result.push(Source {
                url: s.url.clone(),
                kernel: s.kernel.clone(),
                node_id: id.clone(),
                node_name: Some(name.clone()),
                location: location.clone(),
                proxy: proxy.clone(),
                ..Default::default()
            });
        }
        result
    }
}

#[derive(Clone)]
struct FetchResult {
    snapshot: Option<Arc<RawSnapshot>>,
    warnings: Vec<String>,
    at: Instant,
    cached: bool,
}
impl FetchResult {
    fn bind(&self, node: &Node) -> Collection {
        Collection {
            sources: self
                .snapshot
                .as_ref()
                .map(|s| s.bind(node))
                .unwrap_or_default(),
            errors: self
                .warnings
                .iter()
                .map(|e| format!("节点 {} ({}): {e}", node.name, node.id))
                .collect(),
            cached: self.cached,
            collected_at: self.snapshot.as_ref().map(|s| s.collected_at),
            kernels: self.snapshot.as_ref().and_then(|s| s.kernels.clone()),
        }
    }
}

/// Last validated raw replies plus the profiles of this request. Defer the
/// potentially large allocations until a caller actually needs managed sources.
pub(crate) struct Observations(Vec<(Node, FetchResult)>);
impl Observations {
    pub(crate) fn direct_count(&self) -> Option<usize> {
        // Merging multiple origins needs cross-origin de-duplication.
        let [(node, reply)] = self.0.as_slice() else {
            return None;
        };
        let raw = reply.snapshot.as_ref()?;
        if reply.cached || !reply.warnings.is_empty() || raw.sources.is_empty() {
            return None;
        }
        raw.directly_countable(node).then_some(raw.sources.len())
    }

    pub(crate) fn materialize(self) -> Collection {
        let mut result = Collection::default();
        for (node, reply) in self.0 {
            if let Some(raw) = &reply.snapshot {
                let sources = raw.bind(&node);
                if result.sources.is_empty() {
                    result.sources = sources;
                } else {
                    result.sources.extend(sources);
                }
            }
            result.errors.extend(
                reply
                    .warnings
                    .iter()
                    .map(|e| format!("节点 {} ({}): {e}", node.name, node.id)),
            );
        }
        result
    }
}

type Slot = Arc<Mutex<Option<FetchResult>>>;
type StatusCache = Option<(Instant, Value)>;
#[derive(Default)]
struct Cache {
    sources: Mutex<HashMap<String, Slot>>,
    observations: Mutex<HashMap<String, Value>>,
    outdated: Mutex<HashSet<String>>,
    status: RwLock<StatusCache>,
    refresh: Arc<Mutex<()>>,
    generation: AtomicU64,
}

#[derive(Clone)]
pub struct Aggregation {
    pub repository: NodeRepository,
    pub client: AgentClient,
    webhook: Webhook,
    cache: Arc<Cache>,
}

fn endpoint(node: &Node) -> String {
    digest(format!(
        "{}\n{}\n{}\n{}",
        node.id, node.host, node.port, node.secret
    ))
}
fn source_key(node: &Node) -> String {
    format!("node-sources/{}.json", node.id)
}

impl Aggregation {
    pub fn new(repository: NodeRepository, client: AgentClient, webhook: Webhook) -> Self {
        Self {
            repository,
            client,
            webhook,
            cache: Default::default(),
        }
    }

    pub async fn invalidate(&self, node_id: Option<&str>) {
        self.cache.generation.fetch_add(1, Ordering::Relaxed);
        *self.cache.status.write().await = None;
        if let Some(id) = node_id {
            self.cache
                .sources
                .lock()
                .await
                .retain(|key, _| !key.starts_with(&format!("{id}:")));
            self.cache.observations.lock().await.remove(id);
        }
    }

    fn max_age_ms(&self) -> i64 {
        let hours = self
            .webhook
            .config
            .load()
            .ok()
            .and_then(|cfg| cfg["subscription"]["stale_source_max_hours"].as_f64())
            .unwrap_or(72.);
        (hours * 3_600_000.) as i64
    }
    async fn stored(&self, node: &Node) -> Option<RawSnapshot> {
        let data = self
            .repository
            .0
            .read::<RawSnapshot>(&source_key(node))
            .await
            .ok()??;
        if data.endpoint.as_ref().is_some_and(|k| *k != endpoint(node)) {
            return None;
        }
        let age = now_ms().checked_sub(data.collected_at)?;
        let max_age = self.max_age_ms();
        (max_age > 0 && (0..=max_age).contains(&age)).then_some(data)
    }

    async fn fetch(
        &self,
        node: &Node,
        deadline: Duration,
        validator: Option<&str>,
    ) -> Result<Option<RawSnapshot>> {
        let (reply, etag) = self.client.sources(node, deadline, validator).await?;
        let Some(data) = reply else { return Ok(None) };
        let errors = data
            .kernels
            .iter()
            .filter(|k| k.monitored && !k.accessible || k.error.is_some())
            .map(|k| {
                format!(
                    "内核 {}: {}",
                    k.kind,
                    k.error.as_deref().unwrap_or("已监控但不可访问")
                )
            })
            .collect::<Vec<_>>();
        ensure!(errors.is_empty(), "{}", errors.join("; "));
        let now = now_ms();
        let collected_at = DateTime::parse_from_rfc3339(&data.collected_at)
            .map_or(now, |d| d.timestamp_millis().min(now));
        let node_id = SmolStr::new(&node.id);
        let result = RawSnapshot {
            etag,
            direct_links: OnceLock::new(),
            sources: data
                .sources
                .into_iter()
                .map(|s| CachedSource {
                    kernel: s.kernel.into(),
                    url: s.url.into(),
                    node_id: node_id.clone(),
                })
                .collect(),
            kernels: Some(data.kernels),
            collected_at,
            agent_version: node.agent["version"].as_str().map(str::to_owned),
            endpoint: Some(endpoint(node)),
        };
        self.repository.0.write(&source_key(node), &result).await?;
        Ok(Some(result))
    }
    pub async fn collect_node(&self, node: &Node, force: bool, deadline: Duration) -> Collection {
        if !node.enabled {
            return Collection::default();
        }
        self.observe(node, force, deadline).await.bind(node)
    }

    async fn observe(&self, node: &Node, force: bool, deadline: Duration) -> FetchResult {
        let requested = Instant::now();
        let key = format!("{}:{}", node.id, endpoint(node));
        let slot = self
            .cache
            .sources
            .lock()
            .await
            .entry(key)
            .or_default()
            .clone();
        let mut entry = slot.lock().await;
        if let Some(result) = entry.as_ref()
            && (result.at >= requested
                || (!force && result.at.elapsed() < SOURCE_TTL && result.warnings.is_empty()))
        {
            return result.clone();
        }
        let mut warnings = Vec::new();
        let validator = entry
            .as_ref()
            .and_then(|e| e.snapshot.as_ref())
            // Renew the durable offline snapshot even when the Agent content
            // never changes. A 304 only updates the in-memory observation.
            .filter(|s| {
                (0..SOURCE_TTL.as_millis() as i64)
                    .contains(&(now_ms().saturating_sub(s.collected_at)))
            })
            .and_then(|s| s.etag.as_deref());
        let (snapshot, cached) = match self.fetch(node, deadline, validator).await {
            Ok(Some(snapshot)) => {
                self.webhook.config.log(
                    "info",
                    "服务器代理来源采集完成",
                    json!({"nodeId": node.id, "durationMs": requested.elapsed().as_millis(), "sources": snapshot.sources.len()}),
                );
                (Some(snapshot), false)
            }
            Ok(None) => {
                // Only an in-memory snapshot from this endpoint can have
                // supplied the validator. Profiles are always bound afresh.
                let current = entry.as_mut().expect("validated snapshot");
                current.at = Instant::now();
                return current.clone();
            }
            Err(error) => {
                self.webhook.config.log(
                    "warn",
                    "服务器代理来源采集失败，检查持久化缓存",
                    json!({"nodeId": node.id, "durationMs": requested.elapsed().as_millis()}),
                );
                warnings.push(error.to_string());
                let fallback = self.stored(node).await;
                if let Some(old) = &fallback {
                    let age = (now_ms() - old.collected_at) as f64 / 3_600_000.;
                    warnings.push(format!("使用 {age:.1} 小时前的缓存"));
                }
                let cached = fallback.is_some();
                (fallback, cached)
            }
        };
        let result = FetchResult {
            at: Instant::now(),
            snapshot: snapshot.map(Arc::new),
            warnings,
            cached,
        };
        *entry = Some(result.clone());
        result
    }

    pub async fn collect(&self) -> Result<Collection> {
        let nodes = self.repository.list(true).await?;
        Ok(self.observe_nodes(nodes).await.materialize())
    }

    pub(crate) async fn observe_nodes(&self, mut nodes: Vec<Node>) -> Observations {
        nodes.retain(|node| node.enabled);
        if nodes.len() == 1 {
            let node = nodes.pop().unwrap();
            let reply = self.observe(&node, true, SOURCE_TIMEOUT).await;
            return Observations(vec![(node, reply)]);
        }
        let replies = stream::iter(nodes)
            .map(|node| async move {
                let reply = self.observe(&node, true, SOURCE_TIMEOUT).await;
                (node, reply)
            })
            .buffered(32)
            .collect()
            .await;
        Observations(replies)
    }

    pub async fn cached_sources(&self) -> Result<Vec<Source>> {
        let mut result = vec![];
        for node in self.repository.list(true).await? {
            if let Some(snapshot) = self.stored(&node).await {
                result.extend(snapshot.bind(&node));
            }
        }
        Ok(result)
    }

    /// A cold request waits for one bounded fan-out. Later requests serve the
    /// previous snapshot while a single background refresh runs.
    pub async fn status(&self, force: bool) -> Result<Value> {
        let requested = Instant::now();
        if !force && let Some((at, value)) = self.cache.status.read().await.as_ref() {
            if at.elapsed() >= STATUS_TTL
                && let Ok(guard) = self.cache.refresh.clone().try_lock_owned()
            {
                let this = self.clone();
                tokio::spawn(async move {
                    let _guard = guard;
                    let _ = this.compute().await;
                });
            }
            return Ok(value.clone());
        }
        let _guard = self.cache.refresh.lock().await;
        if let Some((time, previous)) = self.cache.status.read().await.as_ref()
            && *time >= requested
        {
            return Ok(previous.clone());
        }
        self.compute().await
    }

    async fn compute(&self) -> Result<Value> {
        let generation = self.cache.generation.load(Ordering::Relaxed);
        let nodes = self.repository.list(false).await?;
        let mut tasks = stream::iter(nodes)
            .map(|node| async move {
                let sources = async {
                    if !node.enabled {
                        return (None, false);
                    }
                    let result = self.observe(&node, false, PROBE_TIMEOUT).await;
                    (result.snapshot, result.cached)
                };
                let (mut status, (snapshot, cached)) = tokio::join!(self.heartbeat(&node), sources);
                if let Some(raw) = &snapshot
                    && let Some(kernels) = &raw.kernels
                {
                    status["sourceCached"] = cached.into();
                    status["sourceCollectedAt"] = iso_time(raw.collected_at).into();
                    status["kernels"] = json!(kernels);
                    status["nodesCount"] =
                        json!(kernels.iter().map(|k| k.nodes_count).sum::<usize>());
                    let adoptable = kernels
                        .iter()
                        .filter(|k| k.detected && !k.monitored)
                        .map(|k| &k.kind)
                        .collect::<Vec<_>>();
                    if !adoptable.is_empty() {
                        status["adoptableKernels"] = json!(adoptable);
                    } else {
                        status.as_object_mut().unwrap().remove("adoptableKernels");
                    }
                    if status.get("error").is_none()
                        && let Some(error) = kernels.iter().find_map(|k| k.error.as_deref())
                        && status["lastError"] != error
                    {
                        self.record_error(&node, &mut status, error).await;
                    }
                }
                self.cache
                    .observations
                    .lock()
                    .await
                    .insert(node.id, status.clone());
                (status, snapshot, node.kernels)
            })
            .buffered(32);
        let mut statuses = Vec::new();
        let mut replies = Vec::new();
        while let Some((status, snapshot, kernels)) = tasks.next().await {
            statuses.push(status);
            if let Some(snapshot) = snapshot {
                replies.push((snapshot, kernels));
            }
        }
        // Status needs only a de-duplicated URL count. Borrow the raw links
        // instead of building and cloning full managed Source records.
        let mut unique = HashSet::new();
        for (snapshot, kernels) in &replies {
            for source in &snapshot.sources {
                if source.kernel != "external" && kernels.iter().any(|k| k.kind == source.kernel) {
                    unique.insert(source.url.as_str());
                }
            }
        }
        let online = statuses.iter().filter(|v| v["online"] == true).count();
        let cluster = json!({"totalNodes":statuses.len(),"onlineNodes":online,"totalProxies":unique.len(),
            "nodes":statuses,"lastUpdated":iso_now()});
        let mut slot = self.cache.status.write().await;
        if self.cache.generation.load(Ordering::Relaxed) == generation {
            *slot = Some((Instant::now(), cluster.clone()));
        }
        Ok(cluster)
    }

    async fn record_error(&self, node: &Node, status: &mut Value, message: &str) {
        let entry = json!({"lastError":message,"lastErrorAt":iso_now()});
        let _ = self
            .repository
            .0
            .write(&format!("node-last-error/{}", node.id), &entry)
            .await;
        status["lastError"] = entry["lastError"].clone();
        status["lastErrorAt"] = entry["lastErrorAt"].clone();
    }

    async fn heartbeat(&self, node: &Node) -> Value {
        let previous = self
            .cache
            .observations
            .lock()
            .await
            .get(&node.id)
            .cloned()
            .unwrap_or_default();
        let mut status = profile(node);
        for key in ["kernels", "nodesCount", "lastError", "lastErrorAt"] {
            if let Some(v) = previous.get(key) {
                status[key] = v.clone();
            }
        }
        if previous.is_null()
            && let Ok(Some(raw)) = self
                .repository
                .0
                .get(&format!("node-last-error/{}", node.id))
                .await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&raw)
                && v["lastError"].is_string()
            {
                status["lastError"] = v["lastError"].clone();
                if v["lastErrorAt"].is_string() {
                    status["lastErrorAt"] = v["lastErrorAt"].clone();
                }
            } else {
                status["lastError"] = raw.into();
            }
        }
        let started = Instant::now();
        let health = self
            .client
            .get(node, "/health", PROBE_TIMEOUT)
            .await
            .and_then(|v| {
                let data = v.get("data").cloned().unwrap_or(v);
                ensure!(
                    data.is_object() && data.get("status").is_none_or(|s| s == "healthy"),
                    "Agent 健康状态异常"
                );
                Ok(data)
            });
        match health {
            Ok(observation) => {
                status["latency"] = json!(started.elapsed().as_secs_f64().mul_add(1000., 0.));
                apply_health(&mut status, &previous, true);
                if observation["uptime"].is_number() {
                    status["uptime"] = observation["uptime"].clone();
                }
                if observation["mihomoAvailable"].is_boolean() {
                    status["mihomoAvailable"] = observation["mihomoAvailable"].clone();
                }
                for field in ["version", "mihomoVersion"] {
                    if observation[field].is_string() {
                        status[field] = observation[field].clone();
                    }
                }
                if let Some(version) = observation["version"].as_str() {
                    let mut outdated = self.cache.outdated.lock().await;
                    if version == VERSION {
                        outdated.remove(&node.id);
                    } else if outdated.insert(node.id.clone()) {
                        self.webhook.notify(
                            "agent.outdated",
                            format!(
                                "{} Agent 版本为 {version}，控制台版本为 {VERSION}",
                                node.name
                            ),
                        );
                    }
                }
                if node.agent.is_object() {
                    let mut agent = node.agent.clone();
                    agent["deployed"] = true.into();
                    agent["status"] = "running".into();
                    if observation["version"].is_string() {
                        agent["version"] = observation["version"].clone();
                    }
                    if agent != node.agent && node.agent["status"] != "deploying" {
                        let _ = self
                            .repository
                            .update(&node.id, |current| {
                                if current.agent == node.agent && current.host == node.host {
                                    current.agent = agent.clone();
                                }
                                Ok(())
                            })
                            .await;
                    }
                    status["agent"] = agent;
                }
                if previous["health"] == "offline" && status["health"] == "online" {
                    self.webhook
                        .notify("node.recovered", format!("{} 已恢复", node.name));
                }
            }
            Err(e) => {
                for key in [
                    "version",
                    "uptime",
                    "latency",
                    "mihomoAvailable",
                    "mihomoVersion",
                    "adoptableKernels",
                ] {
                    if let Some(v) = previous.get(key) {
                        status[key] = v.clone();
                    }
                }
                let error = if e.to_string() == "请求超时" {
                    e.to_string()
                } else {
                    format!("连接失败: {e}")
                };
                self.record_error(node, &mut status, &error).await;
                status["error"] = error.into();
                apply_health(&mut status, &previous, false);
                if status["health"] == "offline" && previous["health"] != "offline" {
                    self.webhook
                        .notify("node.offline", format!("{} 已离线", node.name));
                }
            }
        }
        status
    }
}

fn profile(node: &Node) -> Value {
    let kernels = KERNELS
        .map(|kind| KernelStatus::unavailable(kind, node.kernels.iter().find(|k| k.kind == kind)));
    let mut status = json!({"nodeId":node.id,"name":node.name,"host":node.host,"configuredKernels":node.kernels,
        "kernels":kernels,"location":node.location,"enabled":node.enabled,"online":false,"nodesCount":0});
    if !node.tags.is_empty() {
        status["tags"] = json!(node.tags);
    }
    if let Some(proxy) = &node.proxy {
        status["proxy"] = json!(proxy);
    }
    if !node.agent.is_null() {
        status["agent"] = node.agent.clone();
    }
    if node.ssh.is_object() {
        for (key, public) in [
            ("user", "sshUser"),
            ("hostKey", "sshHostKey"),
            ("authMethod", "sshAuthMethod"),
        ] {
            if let Some(value) = node.ssh.get(key) {
                status[public] = value.clone();
            }
        }
        status["sshPort"] = node.ssh["port"].as_u64().unwrap_or(22).into();
    }
    status
}

fn apply_health(status: &mut Value, prev: &Value, success: bool) {
    let last = prev["health"].as_str().unwrap_or("online");
    let failures = if success {
        0
    } else {
        prev["consecutiveFailures"].as_u64().unwrap_or(0) + 1
    };
    let successes = if success {
        prev["consecutiveSuccesses"].as_u64().unwrap_or(0) + 1
    } else {
        0
    };
    let health = if success {
        if successes >= 2 { "online" } else { last }
    } else if last == "offline" || failures >= 5 {
        "offline"
    } else if last == "abnormal" || failures >= 3 {
        "abnormal"
    } else {
        "fluctuating"
    };
    if success && health != "online" && prev["error"].is_string() {
        status["error"] = prev["error"].clone();
    }
    status["online"] = (health != "offline").into();
    status["health"] = health.into();
    status["consecutiveFailures"] = failures.into();
    status["consecutiveSuccesses"] = successes.into();
}
