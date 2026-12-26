use super::{RESERVED, normalize_vmess, parse_uri, references, stable_json};
use crate::proxy::{NodeProxy, decode_base64, escape, protocol, unescape};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol_str::SmolStr;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::IpAddr,
    sync::{Arc, LazyLock},
};

/// Shared longer strings keep binding a large catalog inexpensive. Short
/// identifiers live inline. Only native Clash records allocate a proxy map,
/// and each observation shares a single immutable copy of the node settings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub url: SmolStr,
    pub kernel: SmolStr,
    pub node_id: SmolStr,
    #[serde(default)]
    pub location: SmolStr,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clash_proxy: Option<Box<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_name: Option<SmolStr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Arc<NodeProxy>>,
}

impl Source {
    pub fn identity(&self) -> String {
        if let Some(native) = &self.clash_proxy {
            format!("clash:{}", stable_json(native))
        } else {
            self.url.to_string()
        }
    }
    pub fn as_proxy(&self) -> Option<Value> {
        self.clash_proxy
            .as_deref()
            .cloned()
            .or_else(|| parse_uri(&self.url))
    }
    pub fn external(&self) -> bool {
        self.kernel == "external"
    }
    fn alias(&self, name: &str) -> String {
        json!([self.kernel, self.external_source_id, self.node_id, name]).to_string()
    }
    fn scheme(&self) -> String {
        self.clash_proxy
            .as_ref()
            .and_then(|v| v["type"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| protocol(&self.url))
    }
    fn base_name(&self) -> Result<String> {
        let label = if let Some(native) = &self.clash_proxy {
            native["name"].as_str().unwrap_or_default().to_owned()
        } else if let Some(payload) = self.url.strip_prefix("vmess://") {
            let vmess: Value = serde_json::from_slice(&decode_base64(payload)?)?;
            vmess["ps"].as_str().unwrap_or_default().to_owned()
        } else {
            self.url
                .split_once('#')
                .map(|(_, name)| unescape(name))
                .unwrap_or_default()
        };
        let prefix = if self
            .proxy
            .as_ref()
            .is_some_and(|p| p.display_name.is_some())
        {
            ""
        } else {
            &self.location
        };
        let name = [prefix, &label]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !name.is_empty() {
            return Ok(name);
        }
        Ok(format!(
            "{} {}",
            if self.location.is_empty() {
                "代理节点"
            } else {
                &self.location
            },
            self.scheme()
        ))
    }
    fn rename(&mut self, name: &str) -> Result<()> {
        if let Some(ref mut native) = self.clash_proxy {
            native["name"] = name.into();
            self.url = SmolStr::default();
        } else if let Some(payload) = self.url.strip_prefix("vmess://") {
            let mut vmess: Value = serde_json::from_slice(&decode_base64(payload)?)?;
            ensure!(vmess.is_object(), "VMess 配置无效");
            vmess["ps"] = name.into();
            self.url = smol_str::format_smolstr!("vmess://{}", STANDARD.encode(vmess.to_string()));
        } else {
            let base = self
                .url
                .split_once('#')
                .map_or(self.url.as_str(), |(base, _)| base);
            self.url = smol_str::format_smolstr!("{base}#{}", escape(name));
        }
        Ok(())
    }
}

fn blocked_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("localhost"))
        || host == "127"
        || host.starts_with("127.")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback() || ip.to_canonical().is_unspecified())
}
fn non_routable(uri: &str) -> bool {
    if let Some(encoded) = uri.strip_prefix("vmess://") {
        return decode_base64(encoded)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|v| v["add"].as_str().is_some_and(blocked_host));
    }
    // Simple Agent links already carry an ASCII authority. Only the host
    // matters for this check, so avoid allocating a full URL and query.
    if let Some((_, rest)) = uri.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some((_, target)) = authority.rsplit_once('@')
            && let Some((host, port)) = target.rsplit_once(':')
            && !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            && port.parse::<u16>().is_ok()
        {
            return blocked_host(host);
        }
    }
    url::Url::parse(uri).is_ok_and(|u| u.host_str().is_some_and(blocked_host))
}

fn supported(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once("://") else {
        return false;
    };
    matches!(
        scheme,
        "vless" | "vmess" | "ss" | "ssr" | "trojan" | "hysteria2" | "hy2" | "tuic" | "wireguard"
    ) && (scheme == "vmess" || url.contains('@'))
        && url.len() > 20
}

fn single_line(url: &str) -> bool {
    !url.contains(['\n', '\x1b']) && url.trim().len() == url.len()
}

/// Only simple, unmodified links can be counted without an owned candidate.
/// Anything requiring splitting, warnings or rewriting goes through extract.
pub(crate) fn directly_countable(url: &str) -> bool {
    single_line(url) && supported(url) && !non_routable(url)
}

fn prepare(mut item: Source, warnings: &mut Vec<String>) -> Option<Source> {
    if !supported(&item.url) {
        return None;
    }
    if let Some(proxy) = &item.proxy {
        item.url = proxy.apply(&item.url).into();
    }
    if non_routable(&item.url) {
        warnings.push(format!(
            "节点 {} 内核 {} 返回了不可路由的回环或监听地址，已跳过",
            item.node_id, item.kernel
        ));
        return None;
    }
    Some(item)
}
/// Consume each freshly bound source once. The raw Agent snapshots are held
/// separately, so this never memoizes profile-specific names or proxy choices.
pub fn extract(candidates: Vec<Source>, warnings: &mut Vec<String>) -> Vec<Source> {
    static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
    let mut sources = Vec::with_capacity(candidates.len());
    for mut item in candidates {
        if item.external() || item.clash_proxy.is_some() {
            sources.push(item);
            continue;
        }
        if single_line(&item.url) {
            if let Some(source) = prepare(item, warnings) {
                sources.push(source);
            }
            continue;
        }
        let raw = std::mem::take(&mut item.url);
        for line in COLOR.replace_all(&raw, "").lines().map(str::trim) {
            if let Some(source) = prepare(
                Source {
                    url: line.into(),
                    ..item.clone()
                },
                warnings,
            ) {
                sources.push(source);
            }
        }
    }
    sources
}

pub fn dedupe(sources: Vec<Source>) -> Vec<Source> {
    let mut seen = HashSet::new();
    sources
        .into_iter()
        .filter(|source| {
            let key = if let Some(native) = &source.clash_proxy {
                SmolStr::from(stable_json(&json!([
                    source.external_source_id,
                    source.node_id,
                    native
                ])))
            } else {
                source.url.clone()
            };
            seen.insert(key)
        })
        .collect()
}

fn display_names(sources: &mut [Source]) {
    let mut counts = HashMap::new();
    for src in sources {
        let Some(display) = src.proxy.as_ref().and_then(|p| p.display_name.as_deref()) else {
            continue;
        };
        let scheme = src.scheme();
        let label = match scheme.as_str() {
            "vless" => "VLESS",
            "vmess" => "VMess",
            "trojan" => "Trojan",
            "hysteria2" => "Hysteria2",
            "tuic" => "TUIC",
            "ss" => "Shadowsocks",
            "ssr" => "SSR",
            "wireguard" => "WireGuard",
            _ => &scheme,
        };
        let base = format!("{display} {label}");
        let count = counts.entry(base.clone()).or_insert(0);
        *count += 1;
        let name = if *count == 1 {
            base
        } else {
            format!("{base} {count}")
        };
        let _ = src.rename(&name);
    }
}

pub fn assign_names(sources: &mut [Source], reserved: &[String]) -> Result<Vec<String>> {
    let names = source_names(sources.iter(), reserved)?;
    for (source, name) in sources.iter_mut().zip(&names) {
        source.rename(name)?;
    }
    Ok(names)
}

pub(crate) fn source_names<'a>(
    sources: impl Iterator<Item = &'a Source>,
    reserved: &[String],
) -> Result<Vec<String>> {
    let mut used = reserved.iter().cloned().collect::<HashSet<_>>();
    let mut suffixes = HashMap::new();
    let mut names = Vec::with_capacity(sources.size_hint().0);
    for src in sources {
        let base = src.base_name().with_context(|| {
            format!(
                "节点 {} 内核 {} 的 Clash 来源命名失败",
                src.node_id, src.kernel
            )
        })?;
        let mut name = base.clone();
        let suffix = suffixes.entry(base.clone()).or_insert(2);
        while !used.insert(name.clone()) {
            name = format!("{base} {suffix}");
            *suffix += 1;
        }
        names.push(name);
    }
    Ok(names)
}

fn defaults(kind: &str) -> Value {
    match kind {
        "vmess" => {
            json!({"network":"tcp","tls":false,"skip-cert-verify":false,"alterId":0,"cipher":"auto"})
        }
        "vless" => json!({"network":"tcp","tls":false,"skip-cert-verify":false}),
        "trojan" => json!({"network":"tcp","skip-cert-verify":false}),
        "tuic" | "hysteria2" => json!({"skip-cert-verify":false}),
        _ => json!({}),
    }
}

struct Entry {
    source: Source,
    connection: Value,
    alias: String,
    key: String,
    targets: Vec<(String, usize)>,
    dependents: Vec<usize>,
    remaining: usize,
    group: usize,
}

/// Resolve references inside each upstream before deduplication. Two identical
/// dialer names from different feeds may point at different connections.
pub fn merge(
    candidates: Vec<Source>,
    warnings: &mut Vec<String>,
    reserved: &[String],
    final_names: bool,
) -> Result<Vec<Source>> {
    if !final_names && !candidates.iter().any(Source::external) {
        let mut sources = dedupe(candidates);
        display_names(&mut sources);
        return Ok(sources);
    }
    let mut entries = Vec::new();
    let mut equivalents = HashMap::new();
    for mut src in candidates {
        if src.external()
            && src.clash_proxy.is_none()
            && let Some(normalized) = normalize_vmess(&src.url)
        {
            src.url = normalized.into();
        }
        let Some(mut connection) = src.as_proxy() else {
            if src.external() {
                warnings.push(format!("节点 {} 有无法转换的代理，已跳过", src.node_id));
                continue;
            }
            anyhow::bail!(
                "纳管节点 {} 的 {} 代理无法转换为 Clash 配置，已阻止混合发布",
                src.node_id,
                src.scheme()
            );
        };
        let name = connection
            .as_object_mut()
            .context("无效的代理")?
            .remove("name")
            .unwrap_or_default();
        let alias = src.alias(name.as_str().unwrap_or_default());
        let key = stable_json(&connection);
        if src.clash_proxy.is_some() {
            let mut equivalent = defaults(connection["type"].as_str().unwrap_or(""));
            equivalent
                .as_object_mut()
                .unwrap()
                .extend(connection.as_object().unwrap().clone());
            equivalents.insert(key.clone(), key.clone());
            equivalents
                .entry(stable_json(&equivalent))
                .or_insert_with(|| key.clone());
        }
        entries.push(Entry {
            source: src,
            connection,
            alias,
            key,
            targets: vec![],
            dependents: vec![],
            remaining: 0,
            group: 0,
        });
    }
    let mut aliases: HashMap<String, Option<usize>> = HashMap::new();
    for i in 0..entries.len() {
        if entries[i].source.clash_proxy.is_none()
            && let Some(key) = equivalents.get(&entries[i].key)
        {
            entries[i].key = key.clone();
        }
        let previous = aliases.entry(entries[i].alias.clone()).or_insert(Some(i));
        if previous.is_some_and(|index| entries[index].key != entries[i].key) {
            *previous = None;
        }
    }
    let mut ready = VecDeque::new();
    for i in 0..entries.len() {
        let mut targets = vec![];
        for (field, value) in references(&entries[i].connection) {
            let name = value.as_str().context("代理引用必须为名称")?;
            match aliases.get(&entries[i].source.alias(name)) {
                Some(Some(target)) => targets.push((field.clone(), *target)),
                None if RESERVED.contains(&name) => {}
                _ => anyhow::bail!(
                    "节点 {} 的 {field} 在同一来源中缺少唯一目标",
                    entries[i].source.node_id
                ),
            }
        }
        if targets.is_empty() {
            ready.push_back(i);
        }
        for (_, target) in &targets {
            entries[*target].dependents.push(i);
        }
        entries[i].remaining = targets.len();
        entries[i].targets = targets;
    }
    let mut groups = HashMap::new();
    let mut representatives = Vec::new();
    let mut visited = 0;
    while let Some(i) = ready.pop_front() {
        visited += 1;
        let key = if entries[i].targets.is_empty() {
            entries[i].key.clone()
        } else {
            let mut normalized = entries[i].connection.clone();
            for (field, target) in &entries[i].targets {
                normalized[field] = json!(entries[*target].group);
            }
            stable_json(&normalized)
        };
        let group = *groups.entry(key).or_insert_with(|| {
            let id = representatives.len();
            representatives.push(i);
            id
        });
        let current = representatives[group];
        if entries[i].source.clash_proxy.is_some() && entries[current].source.clash_proxy.is_none()
        {
            representatives[group] = i;
        }
        entries[i].group = group;
        for dependent in std::mem::take(&mut entries[i].dependents) {
            entries[dependent].remaining -= 1;
            if entries[dependent].remaining == 0 {
                ready.push_back(dependent);
            }
        }
    }
    ensure!(visited == entries.len(), "代理引用存在循环，已阻止混合发布");
    let mut order = vec![];
    let mut positions = HashMap::new();
    for entry in &entries {
        positions.entry(entry.group).or_insert_with(|| {
            order.push(representatives[entry.group]);
            order.len() - 1
        });
    }
    let mut sources = order
        .iter()
        .map(|&i| entries[i].source.clone())
        .collect::<Vec<_>>();
    display_names(&mut sources);
    let mut reserved = reserved.to_vec();
    reserved.extend(RESERVED.map(str::to_owned));
    let names = assign_names(&mut sources, &reserved)?;
    for (position, &i) in order.iter().enumerate() {
        for (field, target) in &entries[i].targets {
            let new_name = &names[positions[&entries[*target].group]];
            sources[position]
                .clash_proxy
                .as_mut()
                .context("引用源缺少原生配置")?[field] = new_name.clone().into();
        }
    }
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn native(owner: &str, name: &str, server: &str, target: Option<&str>) -> Source {
        let mut proxy =
            json!({"name":name,"type":"trojan","server":server,"port":443,"password":"p"});
        if let Some(reference) = target {
            proxy["dialer-proxy"] = reference.into();
        }
        Source {
            kernel: "external".into(),
            node_id: owner.into(),
            clash_proxy: Some(Box::new(proxy)),
            ..Default::default()
        }
    }
    #[test]
    fn contract_orders_and_names_stay_compatible() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../test/fixtures/behavior-contract.json"))
                .unwrap();
        let data = &fixture["sourceNormalization"];
        let mut sources = dedupe(serde_json::from_value(data["orderedInput"].clone()).unwrap());
        assert_eq!(
            json!(sources.iter().map(|v| &v.node_id).collect::<Vec<_>>()),
            data["deduplicatedNodeIds"]
        );
        assert_eq!(
            json!(assign_names(&mut sources, &[]).unwrap()),
            data["clashNames"]
        );
    }
    #[test]
    fn forward_references_are_local_and_renamed_after_deduplication() {
        let input = vec![
            native("a", "via", "exit", Some("base")),
            native("b", "via", "exit", Some("base")),
            native("b", "base", "b.example", None),
            native("a", "base", "a.example", None),
        ];
        let sources = merge(input, &mut vec![], &["base".into()], true).unwrap();
        assert_eq!(sources.len(), 4);
        let proxy = |i: usize| sources[i].as_proxy().unwrap();
        assert_eq!(proxy(0)["dialer-proxy"], proxy(3)["name"]);
        assert_eq!(proxy(1)["dialer-proxy"], proxy(2)["name"]);
        assert_ne!(proxy(2)["name"], "base");
        assert_ne!(proxy(2)["name"], proxy(3)["name"]);
    }
    #[test]
    fn ambiguous_missing_and_cyclic_references_block_publication() {
        for input in [
            vec![native("a", "a", "s", Some("a"))],
            vec![
                native("a", "a", "s", Some("b")),
                native("b", "b", "s", None),
            ],
            vec![
                native("a", "a", "s", Some("b")),
                native("a", "b", "b", None),
                native("a", "b", "c", None),
            ],
        ] {
            assert!(merge(input, &mut vec![], &[], false).is_err());
        }
    }
    #[test]
    fn native_fields_win_over_uri_defaults() {
        let sources = merge(
            vec![
                Source {
                    url: "trojan://p@host:443#legacy".into(),
                    ..Default::default()
                },
                native("a", "native", "host", None),
            ],
            &mut vec![],
            &[],
            true,
        )
        .unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].clash_proxy.as_ref().unwrap()["name"], "native");
        assert!(sources[0].as_proxy().unwrap().get("network").is_none());
    }
    #[test]
    fn managed_and_multiline_sources_use_the_same_routability_rules() {
        let input = [
            "0.0.0.0",
            "127.0.0.22",
            "[::]",
            "[::1]",
            "a.LOCALHOST",
            "[::ffff:127.0.0.12]",
            "test.example",
            "192.0.2.4",
            "[2001:db8::1]",
        ];
        let raw = input
            .iter()
            .map(|host| format!("trojan://p%40ss@{host}:443?test=a%40b#ok"))
            .collect::<Vec<_>>();
        let mut first = vec![];
        let mut second = vec![];
        let singles = raw
            .iter()
            .map(|url| Source {
                url: url.as_str().into(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let multiline = vec![Source {
            url: smol_str::format_smolstr!("\x1b[36m{}\x1b[0m", raw.join("\n")),
            ..Default::default()
        }];
        let a = extract(singles, &mut first);
        let b = extract(multiline, &mut second);
        assert_eq!(first, second);
        assert_eq!(first.len(), 6);
        assert_eq!(json!(a), json!(b));
        assert_eq!(a.len(), 3);
    }
    #[test]
    fn endpoint_is_applied_before_loopback_filter() {
        let mut src = Source {
            kernel: "sing-box".into(),
            url: "trojan://pass@127.0.0.1:443#example".into(),
            ..Default::default()
        };
        assert!(extract(vec![src.clone()], &mut vec![]).is_empty());
        src.proxy = NodeProxy::parse(&json!({"server":"public.example","displayName":"Home"}))
            .unwrap()
            .map(Arc::new);
        let sources = merge(extract(vec![src], &mut vec![]), &mut vec![], &[], false).unwrap();
        assert_eq!(sources[0].as_proxy().unwrap()["name"], "Home Trojan");
        assert!(sources[0].url.contains("public.example"));
    }
}
