//! Subscription-side endpoint settings. They must never change Agent or SSH addresses.
use anyhow::{Context, Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{IpAddr, Ipv6Addr};

pub const PROTOCOLS: [&str; 6] = ["vless", "vmess", "trojan", "hysteria2", "tuic", "ss"];
pub const INSECURE_KEYS: [&str; 4] = [
    "insecure",
    "allowinsecure",
    "allow_insecure",
    "skip-cert-verify",
];
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'!')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*');
pub fn escape(value: &str) -> String {
    utf8_percent_encode(value, URI_COMPONENT).to_string()
}
pub fn unescape(value: &str) -> String {
    percent_decode_str(value).decode_utf8_lossy().into_owned()
}
pub fn decode_base64(encoded: &str) -> Result<Vec<u8>> {
    let compact = encoded.split_whitespace().collect::<String>();
    for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(&compact) {
            return Ok(bytes);
        }
    }
    anyhow::bail!("无效的 Base64")
}

pub fn protocol(uri: &str) -> String {
    let scheme = uri
        .split_once("://")
        .map_or("", |(s, _)| s)
        .to_ascii_lowercase();
    if scheme == "hy2" {
        "hysteria2".to_owned()
    } else {
        scheme
    }
}

pub fn valid_domain(s: &str) -> bool {
    (1..=253).contains(&s.len())
        && s.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}
pub fn host_literal(host: &str) -> String {
    if host.parse::<Ipv6Addr>().is_ok() {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeProxy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sni: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_verify: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocols: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

impl NodeProxy {
    pub fn parse(input: &Value) -> Result<Option<Self>> {
        if input.is_null() {
            return Ok(None);
        }
        let fields = input.as_object().context("节点出口设置无效")?;
        for key in fields.keys() {
            ensure!(
                matches!(
                    key.as_str(),
                    "server" | "sni" | "certVerify" | "protocols" | "displayName"
                ),
                "节点出口设置包含未知字段: {key}"
            );
        }
        let string = |key: &str| -> Result<Option<String>> {
            if input[key].is_null() {
                return Ok(None);
            }
            let value = input[key]
                .as_str()
                .with_context(|| format!("节点出口设置 {key} 必须是字符串"))?
                .trim();
            Ok((!value.is_empty()).then(|| value.to_owned()))
        };
        let mut proxy = Self {
            server: string("server")?,
            sni: string("sni")?,
            cert_verify: string("certVerify")?,
            display_name: string("displayName")?,
            protocols: None,
        };
        if let Some(server) = &mut proxy.server {
            if let Some(stripped) = server.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                *server = stripped.into();
            }
            ensure!(
                valid_domain(server) || server.parse::<IpAddr>().is_ok(),
                "连接域名必须是有效的域名或 IP 地址"
            );
        }
        if let Some(sni) = &proxy.sni {
            ensure!(
                valid_domain(sni) && sni.parse::<IpAddr>().is_err(),
                "TLS SNI 必须是有效的域名"
            );
        }
        if let Some(verify) = &proxy.cert_verify {
            ensure!(
                matches!(verify.as_str(), "strict" | "insecure"),
                "证书校验策略只能是 strict 或 insecure"
            );
        }
        if let Some(name) = &proxy.display_name {
            ensure!(
                name.encode_utf16().count() <= 64 && !name.bytes().any(|b| b.is_ascii_control()),
                "订阅显示名称必须是 1 到 64 个可见字符"
            );
        }
        if !input["protocols"].is_null() {
            let items = input["protocols"]
                .as_array()
                .context("节点出口设置 protocols 必须是数组")?;
            let mut selected = Vec::new();
            for item in items {
                let proto = match item.as_str() {
                    Some("hy2") => "hysteria2",
                    Some(p) if PROTOCOLS.contains(&p) => p,
                    _ => anyhow::bail!("不支持的出口协议: {item}"),
                };
                selected.push(proto);
            }
            if !selected.is_empty() {
                proxy.protocols = Some(
                    PROTOCOLS
                        .iter()
                        .filter(|p| selected.contains(p))
                        .map(|s| s.to_string())
                        .collect(),
                );
            }
        }
        Ok((proxy != Self::default()).then_some(proxy))
    }

    pub fn apply(&self, link: &str) -> String {
        let kind = protocol(link);
        if (self.server.is_none() && self.sni.is_none() && self.cert_verify.is_none())
            || !PROTOCOLS.contains(&kind.as_str())
            || self
                .protocols
                .as_ref()
                .is_some_and(|ps| !ps.contains(&kind))
        {
            return link.to_owned();
        }
        if kind == "vmess" {
            return self.vmess(link).unwrap_or_else(|| link.to_owned());
        }
        self.rewrite(link, &kind).unwrap_or_else(|| link.to_owned())
    }

    fn vmess(&self, uri: &str) -> Option<String> {
        let mut doc: Value = serde_json::from_slice(&decode_base64(uri.get(8..)?).ok()?).ok()?;
        if !doc.is_object() {
            return None;
        }
        let old = doc.clone();
        if let Some(server) = &self.server {
            doc["add"] = server.clone().into();
        }
        if doc["tls"] == "tls" {
            if let Some(sni) = &self.sni {
                doc["sni"] = sni.clone().into();
            }
            if let Some(mode) = &self.cert_verify {
                let flag = if mode == "insecure" { "1" } else { "0" };
                doc["insecure"] = flag.into();
                doc["allowInsecure"] = flag.into();
            }
        }
        (old != doc).then(|| format!("vmess://{}", STANDARD.encode(doc.to_string())))
    }

    fn rewrite(&self, uri: &str, kind: &str) -> Option<String> {
        // Split by byte offsets to preserve untouched credentials, query escapes
        // and duplicate keys. URL reserialization would normalize these fields.
        let start = uri.find("://")? + 3;
        let (body, fragment) =
            uri[start..].split_at(uri[start..].find('#').unwrap_or(uri.len() - start));
        let (location, query) = body.split_once('?').unwrap_or((body, ""));
        let (authority, path) = location.split_at(location.find('/').unwrap_or(location.len()));
        let (user, host_port) = authority.rsplit_once('@')?;
        let split = if host_port.starts_with('[') {
            host_port.find(']')? + 1
        } else {
            host_port.rfind(':').unwrap_or(host_port.len())
        };
        let (previous, port) = host_port.split_at(split);
        let host = self
            .server
            .as_deref()
            .map(host_literal)
            .unwrap_or_else(|| previous.to_owned());
        let mut parts = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let key = |pair: &str| unescape(pair.split('=').next().unwrap_or("")).to_ascii_lowercase();
        let security = parts
            .iter()
            .find(|p| key(p) == "security")
            .and_then(|p| p.split_once('='))
            .map(|(_, s)| unescape(s).to_ascii_lowercase())
            .unwrap_or_default();
        let tls = match kind {
            "hysteria2" | "tuic" => true,
            "trojan" => !matches!(security.as_str(), "none" | "reality"),
            "vless" => matches!(security.as_str(), "tls" | "xtls"),
            _ => false,
        };
        if tls && let Some(sni) = &self.sni {
            let new = format!("sni={}", escape(sni));
            let mut replaced = false;
            parts.retain_mut(|p| match key(p).as_str() {
                "sni" if !replaced => {
                    *p = new.clone();
                    replaced = true;
                    true
                }
                "sni" | "peer" => false,
                _ => true,
            });
            if !replaced {
                parts.push(new);
            }
        }
        if tls && let Some(mode) = &self.cert_verify {
            parts.retain(|p| !INSECURE_KEYS.contains(&key(p).as_str()));
            if mode == "insecure" {
                if kind == "tuic" {
                    parts.push("allow_insecure=1".into());
                } else if kind != "hysteria2" {
                    parts.push("allowInsecure=1".into());
                }
                parts.push("insecure=1".into());
            }
        }
        let params = if parts.is_empty() {
            "".to_owned()
        } else {
            format!("?{}", parts.join("&"))
        };
        let new = format!(
            "{}{user}@{host}{port}{path}{params}{fragment}",
            &uri[..start]
        );
        if body.ends_with('?') && new == format!("{}{fragment}", &uri[..start + body.len() - 1]) {
            return None;
        }
        Some(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn endpoints_are_normalized_and_strictly_validated() {
        let proxy = NodeProxy::parse(
            &json!({"server":" [::1] ","sni":"example.com","protocols":["ss","hy2","ss","vmess"]}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(proxy.server.as_deref(), Some("::1"));
        assert_eq!(proxy.protocols.unwrap(), ["vmess", "hysteria2", "ss"]);
        assert_eq!(
            NodeProxy::parse(&json!({"sni":" ","protocols":[]})).unwrap(),
            None
        );
        for bad in [
            json!({"server":"a/b"}),
            json!({"sni":"127.0.0.1"}),
            json!({"sni":"*.test"}),
            json!({"unknown":true}),
            json!({"protocols":["wireguard"]}),
            json!({"displayName":"a\nb"}),
            json!({"certVerify":"maybe"}),
            json!({"server":true}),
        ] {
            assert!(NodeProxy::parse(&bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn only_certificate_tls_is_rewritten() {
        let p = NodeProxy::parse(
            &json!({"server":"2001:db8::1","sni":"new.example","certVerify":"strict"}),
        )
        .unwrap()
        .unwrap();
        let uri = "trojan://p%3Ass@a:443?security=tls&peer=old&sni=old&Path=%2f&allowInsecure=1&insecure=1&allow_insecure=1&skip-cert-verify=true#test";
        assert_eq!(
            p.apply(uri),
            "trojan://p%3Ass@[2001:db8::1]:443?security=tls&sni=new.example&Path=%2f#test"
        );
        let uri = "vless://id@a:443?security=reality&sni=old&pbk=key&insecure=1#test";
        assert_eq!(p.apply(uri), uri.replace("@a:", "@[2001:db8::1]:"));
        assert_eq!(p.apply("ss://eA@a:80#x"), "ss://eA@[2001:db8::1]:80#x");
    }
    #[test]
    fn explicit_scope_supports_aliases_and_vmess() {
        let p = NodeProxy::parse(
            &json!({"server":"new.example","certVerify":"insecure","protocols":["vmess","hy2"]}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(p.apply("trojan://pass@a:443"), "trojan://pass@a:443");
        assert_eq!(
            p.apply("hy2://pass@a:443"),
            "hy2://pass@new.example:443?insecure=1"
        );
        let src = json!({"add":"a","tls":"tls","ps":"label","id":"id"});
        let vmess = p.apply(&format!("vmess://{}", STANDARD.encode(src.to_string())));
        let data: Value = serde_json::from_slice(&decode_base64(&vmess[8..]).unwrap()).unwrap();
        assert_eq!(data["add"], "new.example");
        assert_eq!(data["allowInsecure"], "1");
        assert_eq!(data["ps"], "label");
        assert_eq!(p.apply("vmess://!"), "vmess://!");
    }
}
