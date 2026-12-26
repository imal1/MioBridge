//! Collection and publication are separate so the dashboard can show a
//! preflight without persisting or promoting unvalidated subscription content.
use crate::{
    MioBridgeCore,
    conversion::{
        Source,
        sources::{extract, merge, source_names},
    },
    external::ExternalRead,
    kernels::{Template, sing_box_urls},
    runtime::{atomic_write, private_dir, read_optional},
    template::PublicationPlan,
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::future::BoxFuture;
use miobridge_protocol::iso_now;
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Instant};

pub const CLASH: &str = "clash.yaml";
const SOURCES: &str = "artifact-state/sources.json";
const MIXED_ERROR: &str = "外部订阅更新时 Clash 配置转换或校验失败，已保留现有产物";

#[derive(Default, Clone)]
pub struct Snapshot {
    pub candidates: Vec<Source>,
    pub reads: Vec<ExternalRead>,
    pub external: Vec<Value>,
    pub errors: Vec<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preflight {
    pub ready: bool,
    pub sources_total: usize,
    pub sources_succeeded: usize,
    pub nodes_estimated: usize,
    pub warnings: Vec<String>,
    pub blocking_errors: Vec<String>,
    pub external_sources: Vec<Value>,
    // Raw URLs, credentials and publication revisions never cross the API.
    #[serde(skip)]
    pub snapshot: Snapshot,
}
pub type Progress = Arc<dyn Fn(&'static str) -> BoxFuture<'static, Result<()>> + Send + Sync>;
async fn report(progress: &Option<Progress>, step: &'static str) -> Result<()> {
    if let Some(handler) = progress {
        handler(step).await?;
    }
    Ok(())
}
fn intentional(plan: Option<&PublicationPlan>, reads: &[ExternalRead], errors: &[String]) -> bool {
    plan.is_some_and(|p| {
        p.known > 0
            || reads.iter().any(|r| r.fresh_urls.is_some())
            || (errors.is_empty() && !p.removed.is_empty())
    })
}
fn identity(src: &Source) -> String {
    src.line_id.clone().unwrap_or_else(|| src.identity())
}
fn names<'a>(sources: impl Iterator<Item = &'a Source> + Clone, final_names: bool) -> Vec<String> {
    if !final_names && let Ok(names) = source_names(sources.clone(), &[]) {
        return names;
    }
    sources
        .map(|s| {
            s.as_proxy()
                .and_then(|p| p["name"].as_str().map(String::from))
                .unwrap_or_else(|| "代理节点".to_owned())
        })
        .collect()
}
fn diff(previous: &[Source], current: &[Source], previous_mixed: bool, mixed: bool) -> Value {
    let before: HashSet<_> = previous.iter().map(identity).collect();
    let after: HashSet<_> = current.iter().map(identity).collect();
    json!({"added":names(current.iter().filter(|s|!before.contains(&identity(s))),mixed),
        "removed":names(previous.iter().filter(|s|!after.contains(&identity(s))),previous_mixed)})
}
impl MioBridgeCore {
    pub fn clash_path(&self) -> Result<PathBuf> {
        Ok(self.config.directory("data_dir")?.join(CLASH))
    }
    pub fn ensure_directories(&self) -> Result<()> {
        for key in ["data_dir", "log_dir", "backup_dir"] {
            private_dir(&self.config.directory(key)?)?;
        }
        Ok(())
    }
    async fn local_sources(&self, registered: bool) -> Result<Vec<Source>> {
        if registered {
            return Ok(vec![]);
        }
        #[cfg(feature = "test-support")]
        let urls = match &self.fixture_urls {
            Some(urls) => urls.clone(),
            None => sing_box_urls(&self.config).await?,
        };
        #[cfg(not(feature = "test-support"))]
        let urls = sing_box_urls(&self.config).await?;
        Ok(urls
            .into_iter()
            .map(|url| Source {
                url: url.into(),
                kernel: "sing-box".into(),
                node_id: "local".into(),
                location: "本机".into(),
                ..Default::default()
            })
            .collect())
    }
    pub async fn template_sources(&self) -> Result<Vec<Source>> {
        let registered = self
            .repository
            .list(false)
            .await?
            .iter()
            .any(|n| n.id == "local");
        let (local, remote) = tokio::join!(
            self.local_sources(registered),
            self.aggregation.cached_sources()
        );
        let mut items = local.unwrap_or_default();
        items.extend(remote?);
        Ok(extract(items, &mut vec![]))
    }
    pub async fn preflight(&self) -> Result<Preflight> {
        self.inspect_sources(true).await
    }

    /// Read-only API consumers cannot use this result to start a publication.
    /// Publishing always requests a full, revision-bound Snapshot above.
    pub async fn preflight_report(&self) -> Result<impl Serialize> {
        self.inspect_sources(false).await
    }

    async fn inspect_sources(&self, need_snapshot: bool) -> Result<Preflight> {
        // Independent hosts and upstream subscriptions may be collected in
        // parallel. Keep the stable local, cluster, external ordering after join.
        let managed = async {
            let nodes = match self.repository.list(false).await {
                Ok(nodes) => nodes,
                Err(e) => return (Err(anyhow::anyhow!("{e}")), Err(e)),
            };
            let registered = nodes.iter().any(|n| n.id == "local");
            let (cluster, local) = tokio::join!(biased;
                self.aggregation.observe_nodes(nodes),
                self.local_sources(registered)
            );
            (local, Ok(cluster))
        };
        let ((local, cluster), external) = tokio::join!(biased; managed, self.external.collect());
        let external = external?;
        let mut warnings = vec![];
        let mut managed = match local {
            Ok(items) => items,
            Err(e) => {
                warnings.push(format!("本机来源收集失败: {e}"));
                vec![]
            }
        };
        match cluster {
            Ok(observations) => {
                if !need_snapshot
                    && managed.is_empty()
                    && warnings.is_empty()
                    && external.summaries.is_empty()
                    && let Some(total) = observations.direct_count()
                    && self.editor().unfiltered().await?
                {
                    return Ok(Preflight {
                        ready: true,
                        sources_total: total,
                        sources_succeeded: total,
                        nodes_estimated: total,
                        warnings,
                        blocking_errors: vec![],
                        external_sources: vec![],
                        snapshot: Snapshot::default(),
                    });
                }
                let collected = observations.materialize();
                if managed.is_empty() {
                    managed = collected.sources;
                } else {
                    managed.extend(collected.sources);
                }
                warnings.extend(collected.errors.into_iter().map(|e| format!("节点: {e}")));
            }
            Err(e) => warnings.push(format!("节点来源收集失败: {e}")),
        }
        let managed_count = managed.len();
        let mut candidates = extract(managed, &mut warnings);
        candidates.extend(external.sources);
        warnings.extend(external.errors);
        let plan = self.editor().publication(&candidates).await?;
        let mut blocking_errors = vec![];
        let count = if let Some(view) = &plan {
            view.sources.len()
        } else if !candidates
            .iter()
            .any(|s| s.external() || s.clash_proxy.is_some())
        {
            // A managed-only merge deduplicates raw links before naming them.
            // Preflight needs only the cardinality, never the generated names.
            candidates
                .iter()
                .map(|s| s.url.as_str())
                .collect::<HashSet<_>>()
                .len()
        } else {
            match merge(candidates.clone(), &mut warnings, &[], false) {
                Ok(s) => s.len(),
                Err(e) => {
                    blocking_errors.push(e.to_string());
                    0
                }
            }
        };
        if count == 0 && !intentional(plan.as_ref(), &external.reads, &warnings) {
            blocking_errors.push("零个可读代理来源".into());
        }
        let enabled = external.summaries.iter().filter(|s| s["enabled"] == true);
        let sources_total = managed_count + enabled.clone().count();
        let sources_succeeded =
            managed_count + enabled.filter(|s| s["status"] == "success").count();
        let snapshot = Snapshot {
            candidates,
            reads: external.reads,
            external: external.summaries.clone(),
            errors: warnings.clone(),
        };
        if let Some(note) = plan.and_then(|p| p.warning) {
            warnings.push(note);
        }
        Ok(Preflight {
            ready: blocking_errors.is_empty(),
            sources_total,
            sources_succeeded,
            nodes_estimated: count,
            warnings,
            blocking_errors,
            external_sources: external.summaries,
            snapshot,
        })
    }

    async fn previous_sources(&self) -> Result<Vec<Source>> {
        if let Some(mut previous) = self.state.read::<Vec<Source>>(SOURCES).await? {
            self.external.restore_ids(&mut previous).await?;
            return Ok(previous);
        }
        // An upgrade can have a published file predating the metadata store.
        // The legacy file is only a comparison input and is never served.
        let old =
            read_optional(&self.config.directory("data_dir")?.join("raw.txt"))?.unwrap_or_default();
        Ok(old
            .lines()
            .filter(|s| {
                matches!(
                    s.split_once("://").map(|v| v.0),
                    Some(
                        "vless"
                            | "vmess"
                            | "ss"
                            | "ssr"
                            | "trojan"
                            | "hysteria2"
                            | "hy2"
                            | "tuic"
                            | "wireguard"
                    )
                )
            })
            .map(|url| Source {
                url: url.into(),
                kernel: "sing-box".into(),
                node_id: "__legacy__".into(),
                ..Default::default()
            })
            .collect())
    }

    pub async fn update_subscription(
        &self,
        snapshot: Option<Snapshot>,
        progress: Option<Progress>,
    ) -> Result<Value> {
        let _publish = self.state.lock("subscription-publication").await?;
        let started = Instant::now();
        self.log("info", "开始生成订阅", Value::Null);
        report(&progress, "collect").await?;
        let mut snapshot = match snapshot {
            Some(v) => v,
            None => self.preflight().await?.snapshot,
        };
        let mut warnings = snapshot.errors;
        let mut seen = HashSet::new();
        warnings.retain(|s| seen.insert(s.clone()));
        let active = self.external.active().await?;
        let owners: HashSet<_> = active.iter().map(|r| r.id.as_str()).collect();
        let versions: HashSet<_> = active
            .iter()
            .map(|r| format!("external:{}", r.revision))
            .collect();
        let legacy: HashSet<_> = active
            .iter()
            .map(|r| {
                format!(
                    "external:{}",
                    r.legacy_revision.as_ref().unwrap_or(&r.revision)
                )
            })
            .collect();
        snapshot.reads.retain(|r| owners.contains(r.id.as_str()));
        ensure!(
            snapshot
                .reads
                .iter()
                .all(|r| versions.contains(&format!("external:{}", r.revision))),
            "订阅来源已变更，请重新生成"
        );
        snapshot
            .candidates
            .retain(|s| !s.external() || versions.contains(s.node_id.as_str()));
        let candidates = snapshot.candidates;
        let external: HashSet<_> = candidates
            .iter()
            .filter(|s| s.external())
            .map(|s| s.node_id.to_string())
            .collect();
        let mixed = !external.is_empty();
        let plan = self.editor().publication(&candidates).await?;
        let empty_ok = intentional(plan.as_ref(), &snapshot.reads, &warnings);
        let use_catalog = plan.is_some();
        let catalog_defaults = plan.as_ref().is_some_and(|p| p.legacy);
        let (template, sources, removed) = if let Some(view) = plan {
            if let Some(note) = view.warning {
                warnings.push(note);
            }
            (view.document, view.sources, view.removed)
        } else {
            let template = Template::load(&self.config, false).map_err(|e| {
                if mixed {
                    anyhow::anyhow!(MIXED_ERROR)
                } else {
                    e
                }
            })?;
            let sources = merge(candidates, &mut warnings, &template.group_names(), false)?;
            (template, sources, HashSet::new())
        };
        let mut previous = self.previous_sources().await?;
        let previously_mixed = previous.iter().any(Source::external);
        let nodes = self.repository.list(false).await?;
        let mut enabled: HashSet<_> = nodes
            .iter()
            .filter(|n| n.enabled)
            .map(|n| n.id.as_str())
            .collect();
        if !nodes.iter().any(|n| n.id == "local") {
            enabled.insert("local");
        }
        previous.retain(|s| {
            if s.line_id.as_ref().is_some_and(|id| removed.contains(id)) {
                return false;
            }
            if s.external() {
                s.external_source_id.as_ref().map_or_else(
                    || legacy.contains(s.node_id.as_str()),
                    |id| owners.contains(id.as_str()),
                )
            } else {
                s.node_id == "__legacy__" || enabled.contains(s.node_id.as_str())
            }
        });
        let changes = diff(&previous, &sources, previously_mixed, mixed);
        let previous_count = previous.len();
        drop(previous);
        if sources.is_empty() && !empty_ok {
            bail!(
                "没有找到有效的代理URL。来源错误: {}",
                if warnings.is_empty() {
                    "无可用节点源".into()
                } else {
                    warnings.join("; ")
                }
            );
        }
        let drop = self.config.load()?["subscription"]["node_drop_percent"]
            .as_u64()
            .unwrap_or(30)
            .min(100);
        if sources.len() * 100 < previous_count * (100 - drop as usize) {
            warnings.push(format!(
                "代理节点从 {} 降至 {}，超过 {drop}% 突降阈值",
                previous_count,
                sources.len()
            ));
        }
        self.ensure_directories()?;
        report(&progress, "convert").await?;
        let converted = async {
            let content = if !use_catalog && !mixed {
                template.generate_managed(&sources)?
            } else {
                let proxies = sources
                    .iter()
                    .map(|s| s.as_proxy().context("无法转换代理节点"))
                    .collect::<Result<Vec<_>>>()?;
                template.generate(proxies)?
            };
            if !self.mihomo.validate(&content).await? {
                warnings.push("mihomo 不可用：已生成 Clash 配置但跳过校验".into());
            }
            Ok::<String, anyhow::Error>(content)
        }
        .await;
        let content = if mixed || previously_mixed {
            converted.map_err(|_| anyhow::anyhow!(MIXED_ERROR))?
        } else {
            converted?
        };
        report(&progress, "validate").await?;
        report(&progress, "publish").await?;
        let path = self.clash_path()?;
        if mixed || !snapshot.reads.is_empty() {
            // Re-check identities under the same lock used by feed edits.
            // Promote only a validated, successfully renamed subscription.
            let guard = self
                .external
                .begin_publish(&external, &snapshot.reads)
                .await?;
            let selected = use_catalog.then(|| {
                sources
                    .iter()
                    .filter_map(|s| s.line_id.clone())
                    .collect::<HashSet<_>>()
            });
            atomic_write(&path, &content)?;
            guard
                .accept(&snapshot.reads, selected.as_ref(), catalog_defaults)
                .await?;
        } else {
            atomic_write(&path, &content)?;
        }
        self.state.write(SOURCES, &sources).await?;
        report(&progress, "backup").await?;
        let timestamp = iso_now();
        let backup = self
            .config
            .directory("backup_dir")?
            .join(format!("clash_{}.yaml", timestamp[..19].replace(':', "-")));
        atomic_write(&backup, &content)?;
        for summary in &mut snapshot.external {
            if let Some(read) = snapshot
                .reads
                .iter()
                .find(|r| summary["id"] == r.id && r.fresh_urls.is_some())
            {
                summary["lastSuccessAt"] = json!(read.attempted_at);
            }
        }
        let ms = started.elapsed().as_millis() as u64;
        let count = sources.len();
        let mut result = json!({"success":true,"message":format!("订阅更新成功，共 {count} 个节点"),"timestamp":timestamp,
            "nodesCount":count,"clashGenerated":true,"backupCreated":backup,"durationMs":ms,"diff":changes,"externalSources":snapshot.external});
        if !warnings.is_empty() {
            result["warnings"] = json!(warnings);
        }
        let last_update = json!({
            "status": "success",
            "timestamp": timestamp,
            "durationMs": ms,
            "nodesCount": count
        });
        let _ = self
            .state
            .write("artifact-state/last-update.json", &last_update)
            .await;
        self.log(
            "info",
            "订阅生成完成",
            json!({"nodesCount":count,"durationMs":ms}),
        );
        for warning in &warnings {
            self.log("warn", warning, Value::Null);
        }
        Ok(result)
    }
}
