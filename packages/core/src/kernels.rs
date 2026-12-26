//! Local, optional kernel tools. External executables never inherit the cwd as
//! a search path. All mihomo state and temporary YAML belong to the runtime.
use crate::{
    Config,
    config::parse_document,
    conversion::{PLACEHOLDER, RESERVED, Source, parse_uri, references, sources::source_names},
    proxy::{escape, host_literal},
    runtime::{executable, private_dir},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge_protocol::{iso_now, process::run};
use regex::Regex;
use serde::{
    Serialize, Serializer,
    ser::{Error as _, SerializeSeq},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::process::Command;

const HELP: Duration = Duration::from_secs(5);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
pub const MARKER: &str = "x-miobridge-lines";
pub const POLICY: &str = "x-miobridge-policy";

#[derive(Clone)]
pub struct Template {
    pub data: Value,
    pub original: String,
}

// Plain managed subscriptions have no cross-proxy references. Resolve the
// group members first, then keep just one decoded proxy at a time. The raw
// URLs remain untouched for history, diffs and offline recovery.
struct ManagedProxies<'a> {
    sources: &'a [Source],
    names: &'a [String],
}
impl Serialize for ManagedProxies<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.sources.len()))?;
        for (source, name) in self.sources.iter().zip(self.names) {
            let mut proxy = source
                .as_proxy()
                .filter(Value::is_object)
                .ok_or_else(|| S::Error::custom("无法转换代理节点"))?;
            proxy["name"] = name.as_str().into();
            sequence.serialize_element(&proxy)?;
        }
        sequence.end()
    }
}

impl Template {
    pub fn parse(source: String) -> Result<Self> {
        let data = parse_document(&source).context("Mihomo 模板 YAML 无效")?;
        Ok(Self {
            data,
            original: source,
        })
    }

    pub fn load(config: &Config, temporary: bool) -> Result<Self> {
        let path = config.template_path();
        let template = Self::read(&path)?;
        if temporary && template.data.get(MARKER).is_some() && path.ends_with("template.user.yaml")
        {
            return Self::read(&config.default_template_path());
        }
        Ok(template)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let source = fs::read_to_string(path).with_context(|| {
            format!(
                "Mihomo YAML 模板不存在: {}；请重新安装 MioBridge 或创建该文件",
                path.display()
            )
        })?;
        let value = Self::parse(source)?;
        ensure!(
            value.data.get("proxies").is_none(),
            "Mihomo 模板字段 proxies 由 MioBridge 动态管理，请从模板中删除"
        );
        ensure!(
            value.data["proxy-groups"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
            "Mihomo 模板 proxy-groups 必须是非空数组"
        );
        ensure!(
            value.data["rules"].as_array().is_some_and(|a| !a.is_empty()
                && a.iter()
                    .all(|r| r.as_str().is_some_and(|s| !s.trim().is_empty()))),
            "Mihomo 模板 rules 必须是非空字符串数组"
        );
        Ok(value)
    }

    pub fn group_names(&self) -> Vec<String> {
        self.data["proxy-groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["name"].as_str().map(String::from))
            .collect()
    }

    pub fn yaml(&self) -> Result<String> {
        self.render(Vec::new(), &self.data)
    }

    fn render(&self, mut out: Vec<u8>, data: &impl Serialize) -> Result<String> {
        // Keep full-line operator comments, including those on the shipped
        // GeoData rules. Never copy fragments of values or inline credentials.
        for line in self.original.lines().filter(|l| l.starts_with('#')) {
            writeln!(out, "{line}")?;
        }
        serde_yaml_ng::to_writer(&mut out, data)?;
        Ok(String::from_utf8(out)?)
    }

    pub(crate) fn generate_managed(self, sources: &[Source]) -> Result<String> {
        let mut reserved = self.group_names();
        reserved.extend(RESERVED.map(String::from));
        let names = source_names(sources.iter(), &reserved)?;
        self.generate_named(
            &names,
            ManagedProxies {
                sources,
                names: &names,
            },
        )
    }

    pub fn generate(self, mut proxies: Vec<Value>) -> Result<String> {
        let names = unique_names(&mut proxies)?;
        self.generate_named(&names, proxies)
    }

    fn generate_named(mut self, names: &[String], proxies: impl Serialize) -> Result<String> {
        let edited = self.data.get(MARKER).is_some();
        ensure!(edited || !names.is_empty(), "未找到有效的代理节点");
        let mut placeholders = 0;
        let groups = self.data["proxy-groups"]
            .as_array_mut()
            .context("Mihomo 模板 proxy-groups 必须是数组")?;
        for group in groups {
            ensure!(
                group.is_object(),
                "Mihomo 模板 proxy-groups 的每一项必须是对象"
            );
            let members = group["proxies"]
                .as_array_mut()
                .context("Mihomo 模板中每个策略组的 proxies 必须是数组")?;
            let previous = std::mem::take(members);
            for member in previous {
                if member == PLACEHOLDER {
                    placeholders += 1;
                    members.extend(names.iter().cloned().map(Value::String));
                } else {
                    members.push(member);
                }
            }
            if edited
                && members.is_empty()
                && group.get("use").is_none()
                && ![
                    "include-all",
                    "include-all-proxies",
                    "include-all-providers",
                ]
                .iter()
                .any(|key| group[*key] == true)
            {
                group["include-all-proxies"] = true.into();
                group["filter"] = "a^".into();
            }
        }
        ensure!(
            edited || placeholders > 0,
            "Mihomo 模板至少需要一个 {PLACEHOLDER} 节点占位符"
        );
        let map = self
            .data
            .as_object_mut()
            .context("Mihomo 模板根节点必须是对象")?;
        map.remove(MARKER);
        map.remove(POLICY);
        map.remove("proxies");
        #[derive(Serialize)]
        struct Document<'a, P> {
            #[serde(flatten)]
            template: &'a Value,
            proxies: P,
        }
        let header = format!(
            "# Clash 配置文件\n# 由 miobridge 生成，mihomo 可用时自动验证\n# 生成时间: {}\n# 节点数量: {}\n\n",
            iso_now(),
            names.len()
        );
        self.render(
            header.into_bytes(),
            &Document {
                template: &self.data,
                proxies,
            },
        )
    }
}

fn unique_names(proxies: &mut [Value]) -> Result<Vec<String>> {
    let referenced: HashSet<_> = proxies
        .iter()
        .flat_map(references)
        .filter_map(|(_, v)| v.as_str().map(String::from))
        .collect();
    let mut used = HashSet::new();
    let mut next = HashMap::new();
    let mut names = Vec::with_capacity(proxies.len());
    for proxy in proxies {
        let base = proxy["name"].as_str().context("代理名称无效")?.to_owned();
        let mut name = base.clone();
        if used.contains(&name) {
            ensure!(!referenced.contains(&name), "代理引用指向了重名节点");
            let index = next.entry(base.clone()).or_insert(2);
            loop {
                name = format!("{base} {index}");
                *index += 1;
                if !used.contains(&name) && !referenced.contains(&name) {
                    break;
                }
            }
            proxy["name"] = name.clone().into();
        }
        used.insert(name.clone());
        names.push(name);
    }
    Ok(names)
}

#[derive(Clone)]
pub struct Mihomo {
    pub config: Config,
    pub candidates: Vec<PathBuf>,
}

impl Mihomo {
    pub fn new(config: Config) -> Result<Self> {
        let doc = config.load()?;
        let mut candidates = vec![];
        for v in [
            env::var("MIOBRIDGE_MIHOMO_PATH").ok().as_deref(),
            doc["binaries"]["mihomo_path"].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            if !v.trim().is_empty() {
                let path = PathBuf::from(v.trim());
                candidates.push(if path.ends_with("mihomo") {
                    path
                } else {
                    path.join("mihomo")
                });
            }
        }
        candidates.extend(config.paths.binary_candidates("mihomo")?);
        Ok(Self { config, candidates })
    }
    pub fn executable(&self) -> Option<PathBuf> {
        self.candidates.iter().find(|p| executable(p)).cloned()
    }
    fn command(&self) -> Result<(Command, PathBuf)> {
        let mut cmd = Command::new(self.executable().context("mihomo 不可用")?);
        let dir = self.config.paths.managed("mihomo")?;
        private_dir(&dir)?;
        cmd.current_dir(&dir);
        for key in ["HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"] {
            cmd.env(key, &dir);
        }
        Ok((cmd, dir))
    }
    pub async fn version(&self) -> Result<String> {
        static VERSION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bv?\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?\b").unwrap());
        let (mut cmd, _) = self.command()?;
        let text = run(cmd.arg("-v"), None, HELP, 65536).await?.success()?;
        Ok(VERSION
            .find(&text)
            .map(|v| v.as_str())
            .or_else(|| {
                text.split_whitespace()
                    .find(|s| !matches!(s.to_ascii_lowercase().as_str(), "mihomo" | "meta"))
            })
            .unwrap_or("unknown")
            .to_string())
    }
    pub async fn validate(&self, yaml: &str) -> Result<bool> {
        if self.executable().is_none() {
            ensure!(
                !self.candidates.iter().any(|p| p.is_file()),
                "配置验证失败: mihomo 无执行权限"
            );
            return Ok(false);
        }
        let (mut cmd, dir) = self.command()?;
        // The short-lived config check loads the complete GeoSite database.
        // Keep its Go heap small without overriding an operator's own budget.
        if env::var_os("GOMEMLIMIT").is_none() {
            cmd.env("GOMEMLIMIT", "64MiB");
        }
        let mut file = tempfile::Builder::new()
            .prefix("temp-config-")
            .suffix(".yaml")
            .tempfile_in(&dir)?;
        file.write_all(yaml.as_bytes())?;
        file.flush()?;
        run(
            cmd.arg("-d").arg(&dir).args(["-t", "-f"]).arg(file.path()),
            None,
            Duration::from_secs(120),
            OUTPUT_LIMIT,
        )
        .await?
        .success()
        .context("配置验证失败")?;
        Ok(true)
    }
    pub async fn convert(&self, content: &str) -> Result<String> {
        let lines = content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        let mut proxies = vec![];
        let mut rejected = 0;
        let mut schemes = vec![];
        let mut seen = HashSet::new();
        for line in lines {
            if let Some(proxy) = parse_uri(line) {
                proxies.push(proxy)
            } else {
                rejected += 1;
                // Count every rejected line, but list each scheme just once.
                // A malformed prefix can contain credentials or a whole URL.
                let scheme = line
                    .split_once("://")
                    .map(|(name, _)| name)
                    .filter(|name| {
                        name.starts_with(|c: char| c.is_ascii_alphabetic())
                            && name.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
                            })
                    })
                    .unwrap_or("unknown");
                if seen.insert(scheme) {
                    schemes.push(scheme);
                }
            }
        }
        ensure!(
            rejected == 0,
            "有 {}/{} 个代理节点无法转换（协议: {}）",
            rejected,
            proxies.len() + rejected,
            schemes.join(", ")
        );
        let text = Template::load(&self.config, true)?.generate(proxies)?;
        self.validate(&text).await?;
        Ok(text)
    }
}

pub async fn sing_box_program(config: &Config) -> Result<Option<PathBuf>> {
    let value = config.load()?;
    let mut candidates = config.paths.binary_candidates("sing-box")?;
    if let Some(path) = value["binaries"]["sing_box_path"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        candidates.insert(0, path.into());
    }
    for path in candidates.into_iter().filter(|p| executable(p)) {
        if let Ok(output) = run(Command::new(&path).arg("help"), None, HELP, 256 * 1024).await
            && output.status.success()
            && (output.stdout.contains("url [name]") || output.stderr.contains("url [name]"))
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub async fn sing_box_urls(config: &Config) -> Result<Vec<String>> {
    let Some(path) = sing_box_program(config).await? else {
        return Ok(vec![]);
    };
    let value = config.load()?;
    let defaults = json!(["vless-reality", "hysteria2", "trojan", "tuic", "vmess"]);
    let configs = value["protocols"]["sing_box_configs"]
        .as_array()
        .unwrap_or_else(|| defaults.as_array().unwrap());
    let timeout = Duration::from_millis(
        value["network"]["request_timeout"]
            .as_u64()
            .unwrap_or(30_000),
    );
    let mut out = vec![];
    for param in configs.iter().filter_map(Value::as_str) {
        if let Ok(result) = run(
            Command::new(&path).args(["url", param]),
            None,
            timeout,
            OUTPUT_LIMIT,
        )
        .await
            && result.status.success()
            && !result.stdout.trim().is_empty()
        {
            out.push(result.stdout.trim().to_owned());
        }
    }
    Ok(out)
}

/// Xray and V2Ray use the same outbound document for these protocols.
pub fn outbound_urls(document: &Value) -> Vec<String> {
    document["outbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(outbound_url)
        .collect()
}
fn outbound_url(out: &Value) -> Option<String> {
    let kind = out["protocol"].as_str()?;
    let name = out["tag"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(kind);
    let tag = escape(name);
    let next = &out["settings"]["vnext"][0];
    let user = &next["users"][0];
    let stream = &out["streamSettings"];
    let tls = &stream["tlsSettings"];
    let reality = &stream["realitySettings"];
    let net = stream["network"].as_str().unwrap_or("tcp");
    let security = stream["security"].as_str().unwrap_or("none");
    let path = stream["wsSettings"]["path"].as_str();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    match kind {
        "vless" | "vmess" => {
            let host = next["address"].as_str()?;
            let port = next["port"].as_u64()?;
            let id = user["id"].as_str().unwrap_or("");
            if kind == "vmess" {
                let payload = json!({"v":"2","ps":name,"add":host,"port":port.to_string(),"id":id,"aid":user["alterId"].as_u64().unwrap_or_default().to_string(),"scy":user["security"].as_str().unwrap_or("auto"),"net":net,"type":"none","host":"","path":path.unwrap_or("/"),"tls":if security=="tls" {"tls"}else{""}});
                return Some(format!("vmess://{}", STANDARD.encode(payload.to_string())));
            }
            query.append_pair("type", net).append_pair(
                "sni",
                tls["serverName"]
                    .as_str()
                    .or_else(|| reality["serverName"].as_str())
                    .unwrap_or(host),
            );
            if security != "none" {
                query.append_pair("security", security);
            }
            if let Some(flow) = user["flow"].as_str() {
                query.append_pair("flow", flow);
            }
            if net == "ws"
                && let Some(path) = path
            {
                query.append_pair("path", path);
            }
            if security == "reality" {
                query
                    .append_pair("pbk", reality["publicKey"].as_str().unwrap_or(""))
                    .append_pair("sid", reality["shortId"].as_str().unwrap_or(""));
            }
            Some(format!(
                "vless://{}@{}:{port}?{}#{tag}",
                escape(id),
                host_literal(host),
                query.finish()
            ))
        }
        "trojan" | "shadowsocks" | "ss" => {
            let server = &out["settings"]["servers"][0];
            let host = server["address"].as_str()?;
            let port = server["port"].as_u64()?;
            let password = server["password"].as_str().unwrap_or("");
            if kind != "trojan" {
                let method = server["method"].as_str().unwrap_or("aes-256-gcm");
                return Some(format!(
                    "ss://{}@{}:{port}#{tag}",
                    STANDARD.encode(format!("{method}:{password}")),
                    host_literal(host)
                ));
            }
            query
                .append_pair("sni", tls["serverName"].as_str().unwrap_or(host))
                .append_pair("security", "tls");
            if net != "tcp" {
                query.append_pair("type", net);
            }
            Some(format!(
                "trojan://{}@{}:{port}?{}#{tag}",
                escape(password),
                host_literal(host),
                query.finish()
            ))
        }
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::sources::assign_names;

    #[test]
    fn managed_stream_matches_resolved_proxies_without_rewriting_history() -> Result<()> {
        let template = Template::parse(
            "proxy-groups:\n- {name: Group, type: select, proxies: [__MIOBRIDGE_NODES__]}\nrules: [\"MATCH,Group\"]".into(),
        )?;
        let vmess = json!({"ps":"Group","add":"vm.example","port":443,"id":"test","net":"ws","path":"/test"});
        let mut sources: Vec<_> = [
            "trojan://pass@first.example:443#DIRECT".to_owned(),
            "vless://id@second.example:443#Group".to_owned(),
            format!("vmess://{}", STANDARD.encode(vmess.to_string())),
            "hy2://pass@proxy.example:8443#%E6%B5%8B%E8%AF%95%20%23%201".to_owned(),
            "tuic://id:p@last.example:443?udp_relay_mode=native".to_owned(),
            "ss://aes-256-gcm:s@ss.example:443#Group".to_owned(),
        ]
        .into_iter()
        .map(|url| Source {
            url: url.into(),
            ..Default::default()
        })
        .collect();
        sources[3].location = "SG".into();
        let result = parse_document(&template.clone().generate_managed(&sources)?)?;
        assert_eq!(sources[0].url, "trojan://pass@first.example:443#DIRECT");
        let mut reserved = template.group_names();
        reserved.extend(RESERVED.map(String::from));
        let labels = assign_names(&mut sources, &reserved)?;
        assert_eq!(result["proxy-groups"][0]["proxies"], json!(labels));
        let proxies = sources
            .iter()
            .map(|source| source.as_proxy().unwrap())
            .collect();
        let expected = parse_document(&template.clone().generate(proxies)?)?;
        assert_eq!(result, expected);
        sources[2].url = "bad://secret@invalid.example".into();
        let error = template.generate_managed(&sources).unwrap_err().to_string();
        assert!(error.contains("无法转换") && !error.contains("secret"));
        Ok(())
    }
}
