use super::parser::{Feed, info_name};
use crate::{
    conversion::{Source, parse_uri, stable_json},
    digest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub id: String,
    pub proxy: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub health: String,
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untested_reason: Option<String>,
}

#[derive(Copy, Clone)]
enum Match {
    Exact,
    WithoutCredentials,
    WithoutEndpoint,
}

fn key(proxy: &Value, mode: Match) -> String {
    let mut fields = proxy.clone();
    let Some(object) = fields.as_object_mut() else {
        return String::new();
    };
    let name = object.remove("name");
    match mode {
        Match::WithoutCredentials => {
            object.remove("password");
            object.remove("uuid");
        }
        Match::WithoutEndpoint => {
            object.remove("server");
            object.remove("port");
            return stable_json(&json!([name, fields]));
        }
        Match::Exact => {}
    }
    stable_json(&fields)
}

pub fn legacy_key(proxy: &Value) -> String {
    digest(key(proxy, Match::Exact))
}

impl Line {
    pub fn new(proxy: Value, url: Option<String>) -> Self {
        Self {
            id: String::new(),
            proxy,
            url,
            health: "untested".into(),
            checked_at: None,
            untested_reason: Some("not-run".into()),
        }
    }
    pub fn summary(&self, owner: &str, name: &str) -> Value {
        let mut result = json!({"id":self.id,"name":self.proxy["name"],"protocol":self.proxy["type"],
            "health":self.health,"checkedAt":self.checked_at,"sourceId":owner,"sourceName":name});
        if self.health == "untested"
            && let Some(reason) = &self.untested_reason
        {
            result["untestedReason"] = reason.clone().into();
        }
        result
    }
    pub fn source(&self, owner: &str, revision: &str) -> Source {
        Source {
            line_id: (!self.id.is_empty()).then(|| self.id.clone()),
            external_source_id: Some(owner.into()),
            node_id: format!("external:{revision}").into(),
            kernel: "external".into(),
            url: self.url.as_deref().unwrap_or_default().into(),
            clash_proxy: self.url.is_none().then(|| Box::new(self.proxy.clone())),
            ..Default::default()
        }
    }
}

pub fn candidates(feed: &Feed) -> Vec<Line> {
    feed.urls
        .iter()
        .filter_map(|url| parse_uri(url).map(|proxy| Line::new(proxy, Some(url.clone()))))
        .chain(
            feed.clash_proxies
                .iter()
                .cloned()
                .map(|p| Line::new(p, None)),
        )
        .filter(|line| !info_name(&line.proxy["name"]))
        .collect()
}

fn groups<'a>(
    lines: impl Iterator<Item = &'a Line>,
    mode: Match,
) -> HashMap<String, Vec<&'a Line>> {
    let mut map = HashMap::new();
    for line in lines {
        map.entry(key(&line.proxy, mode))
            .or_insert_with(Vec::new)
            .push(line);
    }
    map
}

/// Exact matches consume their previous ID first. Only a unique remaining
/// credential rotation or endpoint move may inherit a user's selection.
pub fn identify(current: &mut [Line], previous: &[Line]) {
    if previous.is_empty() {
        return;
    }
    let old = previous
        .iter()
        .map(|l| (key(&l.proxy, Match::Exact), l))
        .collect::<HashMap<_, _>>();
    let mut unique = HashMap::new();
    let mut used = HashSet::new();
    let mut matched = HashMap::new();
    for line in current.iter() {
        let identity = key(&line.proxy, Match::Exact);
        if let Some(prev) = old.get(&identity) {
            used.insert(&prev.id);
            matched.insert(identity.clone(), prev.id.clone());
        }
        unique.entry(identity).or_insert(line);
    }
    let retired = groups(
        previous.iter().filter(|l| !used.contains(&l.id)),
        Match::WithoutCredentials,
    );
    let added = groups(
        unique
            .iter()
            .filter(|(k, _)| !matched.contains_key(*k))
            .map(|(_, v)| *v),
        Match::WithoutCredentials,
    );
    for (identity, lines) in added {
        if lines.len() == 1
            && let Some([prev]) = retired.get(&identity).map(Vec::as_slice)
        {
            used.insert(&prev.id);
            matched.insert(key(&lines[0].proxy, Match::Exact), prev.id.clone());
        }
    }
    let old_endpoints = groups(previous.iter(), Match::WithoutEndpoint);
    for (identity, lines) in groups(unique.values().copied(), Match::WithoutEndpoint) {
        if lines.len() == 1
            && let Some([prev]) = old_endpoints.get(&identity).map(Vec::as_slice)
            && !used.contains(&prev.id)
            && lines[0].proxy["name"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        {
            matched
                .entry(key(&lines[0].proxy, Match::Exact))
                .or_insert_with(|| prev.id.clone());
        }
    }
    for line in current {
        if let Some(id) = matched.get(&key(&line.proxy, Match::Exact)) {
            line.id = id.clone();
        }
    }
}

pub fn reconcile(feed: &Feed, previous: &[Line]) -> Vec<Line> {
    let mut next = candidates(feed);
    let mut seen = HashSet::new();
    next.retain(|l| seen.insert(key(&l.proxy, Match::Exact)));
    identify(&mut next, previous);
    for item in &mut next {
        if item.id.is_empty() {
            item.id = Uuid::new_v4().to_string();
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed(items: &[(&str, &str, &str)]) -> Feed {
        Feed{clash_proxies:items.iter().map(|(name,server,password)|
            json!({"name":name,"server":server,"type":"trojan","port":443,"password":password})).collect(),..Default::default()}
    }
    #[test]
    fn exact_matches_are_consumed_before_credential_changes() {
        let before = reconcile(&feed(&[("a", "h", "1"), ("b", "h", "2")]), &[]);
        let after = reconcile(&feed(&[("new", "h", "3"), ("renamed", "h", "1")]), &before);
        assert_eq!(after[0].id, before[1].id);
        assert_eq!(after[1].id, before[0].id);
        let ambiguous = reconcile(&feed(&[("a", "h", "3"), ("b", "h", "4")]), &before);
        assert!(
            ambiguous
                .iter()
                .all(|l| before.iter().all(|prev| prev.id != l.id))
        );
    }
    #[test]
    fn endpoint_move_requires_unique_name_and_unchanged_credentials() {
        let before = reconcile(&feed(&[("a", "one", "1"), ("b", "one", "2")]), &[]);
        let after = reconcile(&feed(&[("a", "two", "1"), ("b", "two", "3")]), &before);
        assert_eq!(before[0].id, after[0].id);
        assert_ne!(before[1].id, after[1].id);
    }
}
