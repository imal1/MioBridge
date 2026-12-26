//! The editor exposes a credential-free view. Publication resolves stable
//! line IDs against the same catalog and only then expands the selected proxies.
pub mod policy;
use crate::{
    Config, StateStore,
    conversion::{PLACEHOLDER, RESERVED, Source, references, sources::merge, stable_json},
    digest,
    external::{Catalog, ExternalSources},
    kernels::{MARKER, Mihomo, POLICY, Template},
    runtime::{atomic_write, read_optional},
};
use anyhow::{Context, Result, ensure};
use policy::{Draft, Pack};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: String,
    name: String,
    protocol: String,
    owner_id: String,
    owner_name: String,
    kind: &'static str,
    health: String,
    checked_at: Value,
    selected: bool,
    default_selected: bool,
}
struct Entry {
    source: Source,
    line: Line,
}
#[derive(Default)]
struct Metadata {
    overrides: BTreeMap<String, bool>,
    names: BTreeMap<String, String>,
}
impl Metadata {
    fn read(doc: &Value) -> Self {
        let overrides = doc[MARKER]["overrides"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, v)| Some((id.clone(), v.as_bool()?)))
            .collect();
        let names = doc[MARKER]["names"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, v)| Some((id.clone(), v.as_str()?.to_owned())))
            .collect();
        Self { overrides, names }
    }
    fn ids(&self, entries: &[Entry]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|e| (e.line.name.clone(), e.line.id.clone()))
            .chain(
                self.names
                    .iter()
                    .map(|(id, name)| (name.clone(), id.clone())),
            )
            .collect()
    }
}
fn managed_key(source: &Source, mut proxy: Value, with_credentials: bool) -> Result<String> {
    let obj = proxy.as_object_mut().context("代理节点不是映射")?;
    obj.remove("name");
    if !with_credentials {
        obj.remove("uuid");
        obj.remove("password");
    }
    Ok(format!(
        "server:{}",
        digest(stable_json(&json!([source.node_id, source.kernel, proxy])))
    ))
}

fn tag_managed(candidates: &[Source], strict: bool) -> Result<Vec<Source>> {
    let mut tagged = vec![];
    let mut variants: HashMap<String, HashSet<String>> = HashMap::new();
    for src in candidates {
        if src.external() {
            if src.line_id.is_some() {
                tagged.push((src.clone(), None));
            }
            continue;
        }
        let Some(proxy) = src.as_proxy() else {
            ensure!(!strict, "纳管服务器含有无法转换的代理线路");
            continue;
        };
        let id = managed_key(src, proxy.clone(), false)?;
        let full = managed_key(src, proxy, true)?;
        variants.entry(id.clone()).or_default().insert(full.clone());
        let mut src = src.clone();
        src.line_id = Some(id);
        tagged.push((src, Some(full)));
    }
    // A single account keeps its identity across password rotation. Include
    // credentials only when distinct accounts share the exact same endpoint.
    Ok(tagged
        .into_iter()
        .map(|(mut source, full)| {
            if full.is_some()
                && source
                    .line_id
                    .as_ref()
                    .and_then(|id| variants.get(id))
                    .is_some_and(|v| v.len() > 1)
            {
                source.line_id = full;
            }
            source
        })
        .collect())
}

fn catalog(
    candidates: &[Source],
    snapshot: &Catalog,
    mut groups: Vec<String>,
    meta: &Metadata,
    strict: bool,
) -> Result<Vec<Entry>> {
    let rows: HashMap<_, _> = snapshot
        .rows
        .iter()
        .filter_map(|r| Some((r["id"].as_str()?, r)))
        .collect();
    let mut tagged = tag_managed(candidates, strict)?;
    tagged
        .retain(|s| !s.external() || s.line_id.as_deref().is_some_and(|id| rows.contains_key(id)));
    let present: HashSet<_> = tagged.iter().filter_map(|s| s.line_id.as_deref()).collect();
    groups.extend(
        meta.names
            .iter()
            .filter(|(id, _)| !present.contains(id.as_str()) && !snapshot.removed.contains(*id))
            .map(|(_, name)| name.clone()),
    );
    let sources =
        merge(tagged, &mut vec![], &groups, true).context("线路含有无效或不唯一的上游引用")?;
    let mut result = Vec::with_capacity(sources.len());
    for source in sources {
        let Some(id) = source.line_id.clone() else {
            continue;
        };
        let Some(proxy) = source.as_proxy() else {
            continue;
        };
        let row = rows.get(id.as_str()).copied().unwrap_or(&Value::Null);
        let default_selected = row.is_null() || row["health"] == "reachable";
        let owner_name = row["sourceName"]
            .as_str()
            .or(source.node_name.as_deref())
            .unwrap_or(if source.node_id == "local" {
                "本机"
            } else {
                &source.node_id
            });
        let line = Line {
            id,
            name: proxy["name"].as_str().unwrap_or_default().to_owned(),
            protocol: proxy["type"].as_str().unwrap_or_default().to_owned(),
            owner_id: row["sourceId"]
                .as_str()
                .unwrap_or(&source.node_id)
                .to_owned(),
            owner_name: owner_name.to_owned(),
            kind: if row.is_null() { "server" } else { "external" },
            health: row["health"].as_str().unwrap_or("untested").to_owned(),
            checked_at: row["checkedAt"].clone(),
            selected: default_selected,
            default_selected,
        };
        result.push(Entry { source, line });
    }
    Ok(result)
}

fn safe_label(name: &str, proxy: Option<&Value>) -> String {
    let lower = name.to_lowercase();
    let leaks = proxy.and_then(Value::as_object).is_some_and(|map| {
        map.iter().any(|(key, value)| {
            (crate::nodes::sensitive(key)
                || key.eq_ignore_ascii_case("uuid")
                || key.eq_ignore_ascii_case("client-key"))
                && value
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && name.contains(s))
        })
    });
    if leaks
        || name.contains(['@', '\r', '\n', '\0'])
        || [
            "://",
            "-----begin",
            "password",
            "token",
            "authorization",
            "secret",
            "uuid",
            "private-key",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        "名称已隐藏".into()
    } else {
        name.to_owned()
    }
}
fn missing_warning(
    candidates: &[Source],
    snapshot: &Catalog,
    document: &Template,
    matched: usize,
) -> Result<Option<String>> {
    let meta = Metadata::read(&document.data);
    let seen: HashSet<_> = tag_managed(candidates, false)?
        .into_iter()
        .filter_map(|s| s.line_id)
        .collect();
    let mut missing = vec![];
    for (id, name) in &meta.names {
        if id.starts_with("server:") && meta.overrides.get(id) != Some(&false) && !seen.contains(id)
        {
            missing.push(safe_label(name, None));
        }
    }
    if snapshot.rows.iter().any(|r| {
        r["id"].as_str().is_some_and(|id| {
            !seen.contains(id)
                && meta
                    .overrides
                    .get(id)
                    .copied()
                    .unwrap_or(r["health"] == "reachable")
        })
    }) {
        let all: Vec<_> = candidates
            .iter()
            .filter(|s| !s.external())
            .chain(&snapshot.sources)
            .cloned()
            .collect();
        for entry in catalog(&all, snapshot, document.group_names(), &meta, false)? {
            let l = entry.line;
            if l.kind == "external"
                && !seen.contains(&l.id)
                && meta
                    .overrides
                    .get(&l.id)
                    .copied()
                    .unwrap_or(l.default_selected)
            {
                missing.push(safe_label(&l.name, entry.source.as_proxy().as_ref()));
            }
        }
    }
    Ok((!missing.is_empty()).then(|| {
        format!(
            "模板已选 {} 条线路，本次匹配 {matched} 条，缺失线路：{}",
            matched + missing.len(),
            missing.join("、")
        )
    }))
}

struct Applied {
    draft: Draft,
    visible: Value,
    saved: Value,
}

fn apply(
    mut draft: Draft,
    entries: &mut [Entry],
    removed: &HashSet<String>,
    latest: &Value,
    packs: &[Pack],
    defaults: &Value,
    strict: bool,
) -> Result<Applied> {
    let meta = Metadata::read(latest);
    let available: HashSet<_> = entries.iter().map(|e| e.line.id.clone()).collect();
    for id in draft.overrides.keys() {
        ensure!(
            available.contains(id) || meta.names.contains_key(id) || removed.contains(id),
            "所选线路不存在，请刷新清单"
        );
    }
    draft.overrides.retain(|id, _| !removed.contains(id));
    for entry in entries.iter_mut() {
        entry.line.selected = draft
            .overrides
            .get(&entry.line.id)
            .copied()
            .unwrap_or(entry.line.default_selected);
    }
    let selected: BTreeMap<_, _> = entries
        .iter()
        .filter(|e| e.line.selected)
        .map(|e| (e.line.id.clone(), e.line.name.clone()))
        .collect();
    if strict {
        let names: HashSet<_> = RESERVED
            .into_iter()
            .chain(selected.values().map(String::as_str))
            .collect();
        for proxy in entries
            .iter()
            .filter(|e| e.line.selected)
            .filter_map(|e| e.source.clash_proxy.as_ref())
        {
            ensure!(
                references(proxy).all(|(_, v)| v.as_str().is_some_and(|name| names.contains(name))),
                "已选择的线路依赖未勾选的代理，请一并勾选"
            );
        }
    }
    let excluded = |id: &String| removed.contains(id) || draft.overrides.get(id) == Some(&false);
    for group in &mut draft.groups {
        group.members.retain(|id| !excluded(id));
    }
    let mut dormant: BTreeMap<_, _> = entries
        .iter()
        .filter(|e| !e.line.selected && !excluded(&e.line.id))
        .map(|e| (e.line.id.clone(), e.line.name.clone()))
        .collect();
    dormant.extend(
        meta.names
            .into_iter()
            .filter(|(id, _)| !available.contains(id) && !excluded(id)),
    );
    let mut view = draft.clone();
    for group in &mut view.groups {
        group.members.retain(|id| !dormant.contains_key(id));
    }
    let visible = policy::compile(&view, &selected, latest, packs, defaults)?;
    let saved = if dormant.is_empty() {
        visible.clone()
    } else {
        dormant.extend(selected);
        policy::compile(&draft, &dormant, latest, packs, defaults)?
    };
    Ok(Applied {
        draft,
        visible,
        saved,
    })
}

fn replace_policy(document: &mut Value, policy: &Value) -> Result<()> {
    let map = document.as_object_mut().context("模板必须是映射")?;
    map.remove("proxies");
    map.extend(policy.as_object().context("策略组格式无效")?.clone());
    Ok(())
}
fn preview(entries: &[Entry], policy: &Value) -> Result<String> {
    let proxies: Vec<_> = entries
        .iter()
        .filter(|e| e.line.selected)
        .map(|e| json!({"name":e.line.name,"type":e.line.protocol}))
        .collect();
    let groups: Vec<_> = policy["proxy-groups"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| {
            let mut names = vec![];
            for item in g["proxies"].as_array().into_iter().flatten() {
                if item == PLACEHOLDER {
                    names.extend(proxies.iter().map(|p| &p["name"]));
                } else {
                    names.push(item);
                }
            }
            json!({"name":g["name"],"type":g["type"],"proxies":names})
        })
        .collect();
    Ok(serde_yaml_ng::to_string(
        &json!({"proxies":proxies,"proxy-groups":groups,"rules":policy["rules"]}),
    )?)
}
pub struct PublicationPlan {
    pub document: Template,
    pub sources: Vec<Source>,
    pub known: usize,
    pub warning: Option<String>,
    pub removed: HashSet<String>,
    pub legacy: bool,
}
#[derive(Clone)]
pub struct Editor {
    pub config: Config,
    pub state: StateStore,
    pub external: ExternalSources,
    pub mihomo: Mihomo,
}

impl Editor {
    fn system(&self) -> Result<Template> {
        Template::read(&self.config.default_template_path())
    }
    fn user(&self) -> Result<Option<Template>> {
        read_optional(&self.config.paths.base.join("template.user.yaml"))?
            .map(Template::parse)
            .transpose()
    }
    fn write(&self, doc: &Template, previous: Option<&str>) -> Result<bool> {
        let path = self.config.paths.base.join("template.user.yaml");
        let yaml = doc.yaml()?;
        if read_optional(&path)?.as_deref() != previous {
            return Ok(false);
        }
        atomic_write(&path, yaml)?;
        Ok(true)
    }

    pub async fn edit(
        &self,
        managed: &[Source],
        input: Option<Value>,
        save: bool,
    ) -> Result<Value> {
        ensure!(!save || input.is_some(), "模板需要线路选择、策略组和规则");
        let requested: Option<Draft> = input
            .map(serde_json::from_value)
            .transpose()
            .context("模板需要线路选择、策略组和规则")?;
        let system = self.system()?;
        let packs = policy::build_packs(&system.data)?;
        let _guard = if save {
            Some(self.state.lock("subscription-publication").await?)
        } else {
            None
        };
        for _ in 0..3 {
            let user = self.user()?;
            let snapshot = self.external.catalog().await?;
            let mut latest = user.as_ref().unwrap_or(&system).clone();
            let mut meta = Metadata::read(&latest.data);
            let reserved = requested.as_ref().map_or_else(
                || latest.group_names(),
                |d| {
                    d.groups
                        .iter()
                        .filter(|g| g.enabled)
                        .map(|g| g.name.clone())
                        .collect()
                },
            );
            let candidates: Vec<_> = managed.iter().chain(&snapshot.sources).cloned().collect();
            let mut entries =
                catalog(&candidates, &snapshot, reserved, &meta, requested.is_some())?;
            let ids = meta.ids(&entries);
            let draft = match &requested {
                Some(d) => d.clone(),
                None => policy::decode(&latest.data, &ids, &packs, meta.overrides.clone())?,
            };
            let mut applied = apply(
                draft,
                &mut entries,
                &snapshot.removed,
                &latest.data,
                &packs,
                &system.data,
                requested.is_some(),
            )?;
            if requested.is_some() {
                replace_policy(&mut latest.data, &applied.visible)?;
                meta.names.retain(|id, _| !snapshot.removed.contains(id));
                meta.names.extend(
                    entries
                        .iter()
                        .map(|e| (e.line.id.clone(), e.line.name.clone())),
                );
                latest.data[MARKER] =
                    json!({"overrides":applied.draft.overrides,"names":meta.names});
                let proxies = entries
                    .iter()
                    .filter(|e| e.line.selected)
                    .filter_map(|e| e.source.as_proxy())
                    .collect();
                let rendered = latest.clone().generate(proxies)?;
                self.mihomo.validate(&rendered).await.map_err(|_| {
                    anyhow::anyhow!("模板未通过 mihomo 校验，请检查线路、策略组和规则")
                })?;
                if save {
                    replace_policy(&mut latest.data, &applied.saved)?;
                    // The operator may edit unrelated keys while the kernel
                    // validates. Rebase the draft on those changes before save.
                    if !self.write(&latest, user.as_ref().map(|t| t.original.as_str()))? {
                        continue;
                    }
                    applied.draft.reset_groups = None;
                }
            }
            let presets = policy::decode(&system.data, &ids, &packs, BTreeMap::new())?.groups;
            return Ok(
                json!({"origin":if user.is_some()||save{"user"}else{"default"},"lines":entries.iter().map(|e|&e.line).collect::<Vec<_>>(),
                "draft":applied.draft,"presets":presets,"rulePacks":packs,"preview":preview(&entries,&applied.visible)?}),
            );
        }
        anyhow::bail!("服务器模板正被其他操作持续修改，请重新保存")
    }

    /// A saved editor policy or a changed external catalog can alter the
    /// visible links. In either case, build the normal publication plan.
    pub(crate) async fn unfiltered(&self) -> Result<bool> {
        if self
            .config
            .paths
            .base
            .join("template.user.yaml")
            .try_exists()?
        {
            return Ok(false);
        }
        let catalog = self.external.catalog().await?;
        Ok(catalog.refreshed.is_empty() && catalog.removed.is_empty())
    }

    pub async fn publication(&self, candidates: &[Source]) -> Result<Option<PublicationPlan>> {
        let user = self.user()?;
        let snapshot = self.external.catalog().await?;
        let legacy = user.as_ref().is_none_or(|d| !d.data[MARKER].is_object());
        if legacy && snapshot.refreshed.is_empty() && snapshot.removed.is_empty() {
            return Ok(None);
        }
        let mut document = match user {
            Some(doc) => doc,
            None => self.system()?,
        };
        let sources = if legacy {
            let reachable: HashSet<_> = snapshot
                .rows
                .iter()
                .filter(|r| r["health"] == "reachable")
                .filter_map(|r| r["id"].as_str())
                .collect();
            let filtered = candidates
                .iter()
                .filter(|s| {
                    s.external_source_id
                        .as_ref()
                        .is_none_or(|id| !snapshot.refreshed.contains(id))
                        || s.line_id
                            .as_deref()
                            .is_some_and(|id| reachable.contains(id))
                })
                .cloned()
                .collect();
            let sources = merge(filtered, &mut vec![], &document.group_names(), true)?;
            if sources.is_empty() {
                document.data[MARKER] = json!({});
            }
            sources
        } else {
            let system = self.system()?;
            let packs = policy::build_packs(&system.data)?;
            let meta = Metadata::read(&document.data);
            let mut entries = catalog(candidates, &snapshot, document.group_names(), &meta, true)?;
            let draft =
                policy::decode(&document.data, &meta.ids(&entries), &packs, meta.overrides)?;
            let present: HashSet<_> = entries.iter().map(|e| &e.line.id).collect();
            let mut unavailable = snapshot.removed.clone();
            unavailable.extend(meta.names.into_keys().filter(|id| !present.contains(id)));
            let applied = apply(
                draft,
                &mut entries,
                &unavailable,
                &document.data,
                &packs,
                &system.data,
                true,
            )?;
            replace_policy(&mut document.data, &applied.visible)?;
            entries
                .into_iter()
                .filter(|e| e.line.selected)
                .map(|e| e.source)
                .collect()
        };
        let warning = missing_warning(candidates, &snapshot, &document, sources.len())?;
        Ok(Some(PublicationPlan {
            document,
            sources,
            known: candidates.len(),
            removed: snapshot.removed,
            warning,
            legacy,
        }))
    }

    pub async fn prune_removed(&self) -> Result<()> {
        let removed = self.external.catalog().await?.removed;
        if removed.is_empty() {
            return Ok(());
        }
        let _guard = self.state.lock("subscription-publication").await?;
        for _ in 0..3 {
            let Some(mut doc) = self.user()? else {
                return Ok(());
            };
            if !doc.data[MARKER].is_object() {
                return Ok(());
            }
            let mut meta = Metadata::read(&doc.data);
            let mut names = HashSet::new();
            let mut dirty = false;
            for id in &removed {
                if let Some(old) = meta.names.remove(id) {
                    names.insert(old);
                    dirty = true;
                }
                if meta.overrides.remove(id).is_some() {
                    dirty = true;
                }
            }
            if !dirty {
                return Ok(());
            }
            let prune = |groups: &mut Value| {
                for group in groups.as_array_mut().into_iter().flatten() {
                    if let Some(list) = group.get_mut("proxies").and_then(Value::as_array_mut) {
                        list.retain(|m| {
                            m.as_str()
                                .is_none_or(|s| !names.contains(s) && !removed.contains(s))
                        });
                    }
                }
            };
            prune(&mut doc.data["proxy-groups"]);
            if let Some(disabled) = doc.data.get_mut(POLICY).and_then(|v| v.get_mut("disabled")) {
                prune(disabled);
            }
            doc.data[MARKER] = json!({"names":meta.names,"overrides":meta.overrides});
            if self.write(&doc, Some(&doc.original))? {
                return Ok(());
            }
        }
        anyhow::bail!("服务器模板正被其他操作持续修改，请重新刷新来源")
    }
}
