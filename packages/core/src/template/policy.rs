use crate::{
    conversion::{PLACEHOLDER, RESERVED},
    digest,
    kernels::POLICY,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    net::IpAddr,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Group {
    pub name: String,
    #[serde(rename = "type")]
    pub mode: String,
    pub enabled: bool,
    pub members: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pack {
    pub id: String,
    pub name: String,
    pub target: String,
    pub rules: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Choice {
    pub id: String,
    pub target: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_groups: Option<bool>,
    pub overrides: BTreeMap<String, bool>,
    pub groups: Vec<Group>,
    pub rules: Vec<String>,
    pub packs: Vec<Choice>,
    pub fallback: String,
}
fn text(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(['\r', '\n', '\0'])
}
struct Rule<'a> {
    fields: Vec<&'a str>,
    index: usize,
}
impl<'a> Rule<'a> {
    fn parse(input: &'a str) -> Result<Self> {
        let fields: Vec<_> = input.split(',').map(str::trim).collect();
        let mut index = fields.len() - 1;
        while index > 1 && matches!(fields[index], "src" | "no-resolve") {
            index -= 1;
        }
        let mode = fields[0];
        ensure!(
            mode.starts_with(|c: char| c.is_ascii_uppercase())
                && mode
                    .bytes()
                    .all(|c| c == b'-' || c.is_ascii_uppercase() || c.is_ascii_digit())
                && text(fields[index])
                && if mode == "MATCH" {
                    fields.len() == 2
                } else {
                    index >= 2 && fields[1..index].iter().all(|s| !s.is_empty())
                },
            "规则格式无效，请检查类型、匹配值和目标"
        );
        Ok(Self { fields, index })
    }
    fn target(&self) -> &'a str {
        self.fields[self.index]
    }
    fn retarget(mut self, target: &'a str) -> String {
        self.fields[self.index] = target;
        self.fields.join(",")
    }
    fn validate(&self, targets: &HashSet<&str>) -> Result<()> {
        let kind = self.fields[0];
        ensure!(kind != "MATCH", "请在兜底规则中设置 MATCH");
        ensure!(
            targets.contains(self.target()),
            "规则目标不存在或未启用：{}",
            self.target()
        );
        if matches!(kind, "IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR") {
            let (address, bits) = self.fields[1]
                .split_once('/')
                .context("规则中的 CIDR 地址无效")?;
            let address: IpAddr = address.parse().context("规则中的 CIDR 地址无效")?;
            ensure!(
                bits.bytes().all(|b| b.is_ascii_digit())
                    && bits
                        .parse::<u8>()
                        .is_ok_and(|n| n <= if address.is_ipv4() { 32 } else { 128 }),
                "规则中的 CIDR 地址无效"
            );
        }
        Ok(())
    }
}

fn scenario(rule: &str, target: &str) -> &'static str {
    if target.contains("Gemini") {
        "Google 与 Gemini"
    } else if target.contains("AI") {
        "AI 服务"
    } else if target == "REJECT" {
        "广告拦截"
    } else if rule.starts_with("GEOIP,") {
        "地区 IP 分流"
    } else if rule.starts_with("IP-CIDR") || rule.contains(",local,") {
        "本地网络"
    } else if rule.starts_with("GEOSITE,private,") {
        "私有域名"
    } else if rule.starts_with("GEOSITE,category-dev,") {
        "开发服务"
    } else if rule.starts_with("GEOSITE,apple,") {
        "Apple 服务"
    } else if target == "DIRECT" {
        "直连服务"
    } else {
        "代理服务"
    }
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| text(s))
}
fn groups(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten().filter(|g| g.is_object())
}
pub fn build_packs(defaults: &Value) -> Result<Vec<Pack>> {
    let mut result: Vec<Pack> = vec![];
    for raw in strings(&defaults["rules"]) {
        let parsed = Rule::parse(raw)?;
        if parsed.fields[0] == "MATCH" {
            continue;
        }
        let target = parsed.target();
        let name = scenario(raw, target);
        // Only consecutive rules form a pack. The original order determines
        // the outcome of overlapping GEOSITE and GEOIP rules.
        if result
            .last()
            .is_none_or(|p| p.name != name || p.target != target)
        {
            result.push(Pack {
                id: digest(raw)[..16].to_owned(),
                name: name.to_owned(),
                target: target.to_owned(),
                rules: vec![],
            });
        }
        result.last_mut().unwrap().rules.push(raw.to_owned());
    }
    Ok(result)
}
pub fn decode(
    document: &Value,
    ids: &HashMap<String, String>,
    packs: &[Pack],
    overrides: BTreeMap<String, bool>,
) -> Result<Draft> {
    let enabled: HashSet<_> = groups(&document["proxy-groups"])
        .filter_map(|g| g["name"].as_str())
        .collect();
    let disabled = groups(&document[POLICY]["disabled"])
        .filter(|g| !enabled.contains(g["name"].as_str().unwrap_or("")));
    let decoded = groups(&document["proxy-groups"])
        .chain(disabled)
        .map(|raw| {
            let name = raw["name"].as_str().unwrap_or_default();
            let members = strings(&raw["proxies"])
                .map(|s| {
                    if s == PLACEHOLDER {
                        "*".to_owned()
                    } else if enabled.contains(s) || RESERVED.contains(&s) {
                        s.to_owned()
                    } else {
                        ids.get(s).cloned().unwrap_or_else(|| s.to_owned())
                    }
                })
                .collect();
            Group {
                name: name.to_owned(),
                mode: raw["type"].as_str().unwrap_or("select").to_owned(),
                enabled: enabled.contains(name),
                members,
            }
        })
        .collect();
    let mut rules: Vec<_> = strings(&document["rules"]).map(String::from).collect();
    let fallback = if rules.last().is_some_and(|s| s.starts_with("MATCH,")) {
        Rule::parse(&rules.pop().unwrap())?.target().to_owned()
    } else {
        "DIRECT".to_owned()
    };
    let mut selected: Vec<Choice> = vec![];
    // Recognize only an exact suffix. Hand edits on the server win.
    while let Some(last) = rules.last() {
        let target = Rule::parse(last)?.target().to_owned();
        let Some(pack) = packs.iter().find(|p| {
            !p.rules.is_empty()
                && p.rules.len() <= rules.len()
                && !selected.iter().any(|s| s.id == p.id)
                && p.rules
                    .iter()
                    .zip(&rules[rules.len() - p.rules.len()..])
                    .all(|(r, actual)| {
                        Rule::parse(r).is_ok_and(|rule| rule.retarget(&target) == *actual)
                    })
        }) else {
            break;
        };
        rules.truncate(rules.len() - pack.rules.len());
        selected.push(Choice {
            id: pack.id.clone(),
            target,
        });
    }
    selected.reverse();
    Ok(Draft {
        reset_groups: None,
        groups: decoded,
        rules,
        packs: selected,
        overrides,
        fallback,
    })
}

/// Use a queue instead of recursive DFS so a long user-supplied chain is safe.
fn check_cycles(groups: &[Value]) -> Result<()> {
    let indexes: HashMap<_, _> = groups
        .iter()
        .enumerate()
        .filter_map(|(i, g)| Some((g["name"].as_str()?, i)))
        .collect();
    let mut dependents = vec![vec![]; groups.len()];
    let mut incoming = vec![0; groups.len()];
    for (i, g) in groups.iter().enumerate() {
        for m in strings(&g["proxies"]) {
            if let Some(&other) = indexes.get(m) {
                dependents[other].push(i);
                incoming[i] += 1;
            }
        }
    }
    let mut ready: VecDeque<_> = (0..groups.len()).filter(|&i| incoming[i] == 0).collect();
    while let Some(i) = ready.pop_front() {
        for &other in &dependents[i] {
            incoming[other] -= 1;
            if incoming[other] == 0 {
                ready.push_back(other)
            }
        }
    }
    if let Some(i) = incoming.iter().position(|n| *n > 0) {
        anyhow::bail!(
            "策略组成员存在循环引用：{}",
            groups[i]["name"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

pub fn compile(
    draft: &Draft,
    lines: &BTreeMap<String, String>,
    latest: &Value,
    packs: &[Pack],
    defaults: &Value,
) -> Result<Value> {
    let base = if draft.reset_groups == Some(true) {
        defaults
    } else {
        latest
    };
    let previous: HashMap<_, _> = groups(&base["proxy-groups"])
        .chain(groups(&base[POLICY]["disabled"]))
        .filter_map(|g| Some((g["name"].as_str()?, g)))
        .collect();
    let mut reserved: HashSet<&str> = RESERVED
        .into_iter()
        .chain(["*", PLACEHOLDER])
        .chain(lines.keys().chain(lines.values()).map(String::as_str))
        .collect();
    let mut targets: HashSet<&str> = RESERVED.into_iter().collect();
    for group in &draft.groups {
        ensure!(
            text(&group.name)
                && !group.name.contains(',')
                && reserved.insert(&group.name)
                && text(&group.mode)
                && group.members.iter().all(|s| text(s)),
            "策略组名称、工作方式或成员无效；名称必须唯一"
        );
        ensure!(
            matches!(
                group.mode.as_str(),
                "select" | "url-test" | "fallback" | "load-balance" | "relay"
            ) || previous
                .get(group.name.as_str())
                .is_some_and(|p| p["type"] == group.mode),
            "不支持的策略组工作方式"
        );
        if group.enabled {
            targets.insert(&group.name);
        }
    }
    let mut enabled = vec![];
    let mut disabled = vec![];
    for group in &draft.groups {
        let mut seen = HashSet::new();
        let mut members = vec![];
        for member in &group.members {
            if !seen.insert(member) {
                continue;
            }
            let value = if member == "*" {
                PLACEHOLDER
            } else if let Some(name) = lines.get(member) {
                name
            } else {
                ensure!(
                    !group.enabled || targets.contains(member.as_str()),
                    "策略组成员不存在或未启用：{member}"
                );
                member
            };
            members.push(value);
        }
        let mut raw = previous
            .get(group.name.as_str())
            .copied()
            .cloned()
            .unwrap_or_else(|| json!({}));
        raw["name"] = json!(group.name);
        raw["type"] = json!(group.mode);
        raw["proxies"] = json!(members);
        if matches!(
            group.mode.as_str(),
            "url-test" | "fallback" | "load-balance"
        ) {
            if raw["url"].is_null() {
                raw["url"] = "http://cp.cloudflare.com/generate_204".into();
            }
            if raw["interval"].is_null() {
                raw["interval"] = 300.into();
            }
        }
        if group.enabled {
            enabled.push(raw)
        } else {
            disabled.push(raw)
        }
    }
    check_cycles(&enabled)?;
    ensure!(
        text(&draft.fallback) && targets.contains(draft.fallback.as_str()),
        "兜底规则目标不存在或未启用"
    );
    let mut rules = draft.rules.clone();
    for rule in &rules {
        ensure!(text(rule), "规则不能为空");
        Rule::parse(rule)?.validate(&targets)?;
    }
    let mut seen = HashSet::new();
    for choice in &draft.packs {
        let pack = packs
            .iter()
            .find(|p| p.id == choice.id)
            .context("规则包或目标无效")?;
        ensure!(
            seen.insert(&pack.id) && targets.contains(choice.target.as_str()),
            "规则包或目标无效"
        );
        for raw in &pack.rules {
            rules.push(Rule::parse(raw)?.retarget(&choice.target));
        }
    }
    rules.push(format!("MATCH,{}", draft.fallback));
    Ok(json!({"proxy-groups":enabled,"rules":rules,(POLICY):{"disabled":disabled}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_TEMPLATE, parse_document};
    #[test]
    fn rule_order_and_hidden_group_parameters_roundtrip() -> Result<()> {
        let defaults = parse_document(DEFAULT_TEMPLATE)?;
        let packs = build_packs(&defaults)?;
        let mut draft = decode(&defaults, &HashMap::new(), &packs, BTreeMap::new())?;
        assert!(draft.rules.is_empty());
        assert!(draft.packs.len() > 2);
        let mut custom = defaults.clone();
        let g = custom["proxy-groups"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|g| g["type"] == "url-test")
            .unwrap();
        g["interval"] = 1234.into();
        for reset in [false, true] {
            draft.reset_groups = Some(reset);
            let result = compile(&draft, &BTreeMap::new(), &custom, &packs, &defaults)?;
            assert_eq!(result["rules"], defaults["rules"]);
            assert_eq!(
                result["proxy-groups"],
                if reset { &defaults } else { &custom }["proxy-groups"]
            );
        }
        draft.rules = vec!["DOMAIN,example.org,REJECT".into()];
        draft.packs.truncate(1);
        draft.packs[0].target = "DIRECT".into();
        let result = compile(&draft, &BTreeMap::new(), &custom, &packs, &defaults)?;
        assert_eq!(result["rules"][0], draft.rules[0]);
        assert_eq!(
            decode(&result, &HashMap::new(), &packs, BTreeMap::new())?.packs,
            draft.packs
        );
        Ok(())
    }
    #[test]
    fn disabled_groups_cycles_and_cidr() -> Result<()> {
        let doc = json!({"proxy-groups":[{"name":"主组","type":"select","proxies":["东京"],"icon":"star"}],"rules":["MATCH,主组"]});
        let names = BTreeMap::from([("a".into(), "东京".into())]);
        let mut draft = decode(
            &doc,
            &HashMap::from([("东京".into(), "a".into())]),
            &[],
            BTreeMap::new(),
        )?;
        assert_eq!(draft.groups[0].members, ["a"]);
        draft.groups[0].members.clear();
        draft.groups.push(Group {
            name: "备用".into(),
            mode: "select".into(),
            enabled: false,
            members: vec![],
        });
        let apply = |d: &Draft| compile(d, &names, &doc, &[], &doc);
        let saved = apply(&draft)?;
        assert_eq!(saved["proxy-groups"][0]["icon"], "star");
        assert_eq!(
            decode(&saved, &HashMap::new(), &[], BTreeMap::new())?.groups,
            draft.groups
        );
        draft.groups[0].members = vec!["主组".into()];
        assert!(apply(&draft).unwrap_err().to_string().contains("循环"));
        draft.groups[0].members.clear();
        for invalid in [
            "IP-CIDR,192.0.2.2/33,DIRECT,no-resolve",
            "IP-CIDR6,::1/129,DIRECT",
            "MATCH,主组",
            "DOMAIN,,DIRECT",
            "DOMAIN,foo,备用",
        ] {
            draft.rules = vec![invalid.into()];
            assert!(apply(&draft).is_err());
        }
        draft.rules = vec!["IP-CIDR,192.0.2.0/24,DIRECT,no-resolve".into()];
        apply(&draft)?;
        draft.fallback = "备用".into();
        assert!(apply(&draft).is_err());
        Ok(())
    }
}
