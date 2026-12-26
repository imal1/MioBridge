//! Validate untrusted feeds before passing a proxy to Mihomo. Upstream routing,
//! DNS, scripts, providers and top-level settings are deliberately not imported.
use crate::{
    conversion::{normalize_fingerprint, normalize_vmess, parse_uri},
    proxy::{PROTOCOLS, decode_base64, protocol, unescape, valid_domain},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, net::Ipv6Addr, sync::LazyLock};
use url::Url;

type Checked<T> = Result<T, &'static str>;
const INVALID: &str = "节点格式无效";
const UNSUPPORTED: &str = "节点参数暂不支持";
const UNKNOWN: &str = "节点协议暂不支持";
const UNSUPPORTED_CIPHER: &str = "不支持的 Shadowsocks 加密算法";
const CIPHERS: &str = "aes-128-ctr aes-192-ctr aes-256-ctr aes-128-cfb aes-192-cfb aes-256-cfb \
    aes-128-gcm aes-192-gcm aes-256-gcm aes-128-ccm aes-192-ccm aes-256-ccm \
    aes-128-gcm-siv aes-256-gcm-siv lea-128-gcm lea-192-gcm lea-256-gcm \
    chacha20 xchacha20 chacha20-ietf chacha20-ietf-poly1305 xchacha20-ietf-poly1305 \
    chacha8-ietf-poly1305 xchacha8-ietf-poly1305 rabbit128-poly1305 aegis-128l aegis-256 \
    aez-384 deoxys-ii-256-128 rc4-md5 ascon128 ascon128a none \
    2022-blake3-aes-128-gcm 2022-blake3-aes-256-gcm 2022-blake3-chacha20-poly1305 \
    2022-blake3-aes-128-ccm 2022-blake3-aes-256-ccm 2022-blake3-chacha8-poly1305";
const SPECIAL: &str = "direct reject reject-drop dns pass pass-rule block compatible rematch relay \
    exec command shell script external tailscale zerotier easytier select url-test fallback load-balance";
const PLUGINS: &str = "obfs v2ray-plugin gost-plugin shadow-tls restls jls kcptun";
static INFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?i)^(?:\[ss\]\s*)?(?:",
    r"(?:剩余流量|剩餘流量|流量剩余|流量剩餘|traffic left|traffic remaining|remaining traffic)(?:\s*[:：]\s*|\s+)\d+(?:\.\d+)?\s*(?:[kmgtp]i?)?b|",
    r"(?:套餐到期(?:时间|時間)?|订阅到期(?:时间)?|訂閱到期(?:時間)?|到期时间|到期時間|过期时间|過期時間|expire date|expiry date|expires on|expires)(?:\s*[:：]\s*|\s+)(?:\d{4}[-/]\d{1,2}[-/]\d{1,2}(?:\s+\d{1,2}:\d{2}(?::\d{2})?)?|长期有效|長期有效|永久有效|不限期|never)|",
    r"(?:距离下次重置(?:剩余|还有)?|距離下次重置(?:剩餘|還有)?)\s*(?:[:：]\s*)?\d+\s*天)$"
)).unwrap()
});
static URI_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap());
static LOCAL_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|-)(?:file|dir|command|cmd|exec|executable|socket)(?:-|$)|^(?:<<|script|planet|interface-name|routing-mark|(?:ca|cert|key|plugin|config)-path)$").unwrap()
});
static CERT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:-----BEGIN CERTIFICATE-----\r?\n[A-Za-z0-9+/=\r\n]+\n-----END CERTIFICATE-----\s*)+$",
    )
    .unwrap()
});
static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^-----BEGIN ((?:[A-Z]+ )*PRIVATE KEY)-----\r?\n[A-Za-z0-9+/=,: \r\n-]+\n-----END ((?:[A-Z]+ )*PRIVATE KEY)-----\s*$").unwrap()
});
static BASE64: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9+/]+={0,2}$").unwrap());

pub fn info_name(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| INFO.is_match(name.trim()))
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Feed {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub empty: bool,
    pub urls: Vec<String>,
    pub clash_proxies: Vec<Value>,
    pub skip_reasons: Vec<Reason>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reason {
    pub reason: String,
    pub count: usize,
}
impl Feed {
    pub fn len(&self) -> usize {
        self.urls.len() + self.clash_proxies.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn skipped(&self) -> usize {
        self.skip_reasons.iter().map(|r| r.count).sum()
    }
    fn skip(&mut self, reason: &str) {
        if let Some(old) = self.skip_reasons.iter_mut().find(|r| r.reason == reason) {
            old.count += 1
        } else {
            self.skip_reasons.push(Reason {
                reason: reason.into(),
                count: 1,
            });
        }
    }
}

fn check(condition: bool, reason: &'static str) -> Checked<()> {
    if condition { Ok(()) } else { Err(reason) }
}
fn clean(string: &str) -> bool {
    !string
        .chars()
        .any(|c| c.is_ascii_control() || c == '\u{fffd}')
}
fn text(value: &Value) -> Checked<&str> {
    value.as_str().filter(|s| clean(s)).ok_or(INVALID)
}
fn required(v: &Value) -> Checked<&str> {
    let value = text(v)?;
    check(!value.trim().is_empty(), INVALID)?;
    Ok(value)
}
fn is_in(value: &str, options: &str) -> bool {
    options.split_ascii_whitespace().any(|k| k == value)
}
fn integer(value: &Value) -> Checked<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?
                .parse()
                .ok()
        })
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or(INVALID)
}
fn host(value: &Value) -> Checked<()> {
    let name = required(value)?;
    check(
        name.trim_matches(['[', ']']).parse::<Ipv6Addr>().is_ok()
            || valid_domain(name.strip_suffix('.').unwrap_or(name)),
        INVALID,
    )
}
fn port(value: &Value) -> Checked<()> {
    check((1..=65535).contains(&integer(value)?), INVALID)
}
fn ranges(value: &Value) -> Checked<()> {
    for range in required(value)?.split(',') {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        check(
            first.len() <= 5
                && last.len() <= 5
                && first
                    .bytes()
                    .chain(last.bytes())
                    .all(|b| b.is_ascii_digit()),
            INVALID,
        )?;
        let first = first.parse::<u16>().map_err(|_| INVALID)?;
        let last = last.parse::<u16>().map_err(|_| INVALID)?;
        check(first > 0 && first <= last, INVALID)?;
    }
    Ok(())
}
fn credentials(proxy: &Value, kind: &str) -> Checked<()> {
    match kind {
        "ss" => {
            let cipher = required(&proxy["cipher"])?;
            let pass = required(&proxy["password"])?;
            check(is_in(cipher, CIPHERS), UNSUPPORTED_CIPHER)?;
            if cipher.starts_with("2022-") {
                let length = if cipher.contains("aes-128") { 16 } else { 32 };
                check(!cipher.contains("chacha") || !pass.contains(':'), INVALID)?;
                for key in pass.split(':') {
                    let bytes = STANDARD.decode(key).map_err(|_| INVALID)?;
                    check(
                        bytes.len() == length && STANDARD.encode(bytes) == key,
                        INVALID,
                    )?;
                }
            }
        }
        "vmess" => {
            required(&proxy["uuid"])?;
            if let Some(cipher) = proxy.get("cipher") {
                check(
                    is_in(
                        &required(cipher)?.to_ascii_lowercase(),
                        "auto none zero aes-128-gcm chacha20-poly1305",
                    ),
                    UNSUPPORTED,
                )?;
            }
        }
        "vless" => {
            required(&proxy["uuid"])?;
            if let Some(flow) = proxy.get("flow").filter(|v| *v != "") {
                check(
                    is_in(text(flow)?, "xtls-rprx-vision xtls-rprx-vision-udp443"),
                    UNSUPPORTED,
                )?;
            }
            if let Some(reality) = proxy.get("reality-opts") {
                check(proxy["tls"] != false && reality.is_object(), INVALID)?;
                required(&reality["public-key"])?;
                if let Some(sid) = reality.get("short-id") {
                    text(sid)?;
                }
            }
        }
        "tuic" => {
            if let Some(token) = proxy.get("token") {
                required(token)?;
            } else {
                required(&proxy["uuid"])?;
                required(&proxy["password"])?;
            }
            for (key, options) in [
                ("udp-relay-mode", "native quic"),
                (
                    "congestion-controller",
                    "cubic new_reno bbr bbr_meta_v1 bbr_meta_v2",
                ),
            ] {
                if let Some(value) = proxy.get(key) {
                    check(is_in(text(value)?, options), UNSUPPORTED)?;
                }
            }
        }
        "trojan" => {
            required(&proxy["password"])?;
        }
        "hysteria2" => {
            required(&proxy["password"])?;
            if let Some(pin) = proxy.get("fingerprint") {
                check(normalize_fingerprint(text(pin)?).is_some(), INVALID)?;
            }
            if proxy.get("obfs").is_some() || proxy.get("obfs-password").is_some() {
                check(
                    is_in(required(&proxy["obfs"])?, "salamander gecko"),
                    UNSUPPORTED,
                )?;
                required(&proxy["obfs-password"])?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn safe_options(value: &Value, kind: &str, parent: &str, depth: usize) -> Checked<()> {
    check(depth <= 64, INVALID)?;
    if let Some(items) = value.as_array() {
        for item in items {
            safe_options(item, kind, "", depth + 1)?;
        }
    }
    if let Some(map) = value.as_object() {
        for (key, v) in map {
            let option = key.to_uppercase().to_lowercase().replace('_', "-");
            check(
                key != "__proto__" && !matches!(option.as_str(), "constructor" | "prototype"),
                UNSUPPORTED,
            )?;
            if parent == "headers"
                && (v.is_string() || v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
            {
                continue;
            }
            check(
                !(LOCAL_FIELD.is_match(&option) || (option == "path" && depth == 0)),
                UNSUPPORTED,
            )?;
            match option.as_str() {
                "plugin" => check(
                    v.as_str()
                        .is_some_and(|s| s.is_empty() || is_in(s, PLUGINS)),
                    UNSUPPORTED,
                )?,
                "ca" | "cert" | "certificate" | "client-cert" if v != "" => {
                    check(v.as_str().is_some_and(|s| CERT.is_match(s)), UNSUPPORTED)?
                }
                "private-key" | "client-key" if v != "" => {
                    let key = v.as_str().ok_or(UNSUPPORTED)?;
                    if depth == 0 && matches!(kind, "wireguard" | "masque") {
                        check(BASE64.is_match(key), UNSUPPORTED)?;
                    } else {
                        check(
                            PRIVATE.captures(key).is_some_and(|c| c[1] == c[2]),
                            UNSUPPORTED,
                        )?;
                    }
                }
                _ => {}
            }
            safe_options(v, kind, &option, depth + 1)?;
        }
    }
    Ok(())
}

fn native(mut proxy: Value) -> Checked<Option<Value>> {
    check(proxy.is_object(), INVALID)?;
    if info_name(&proxy["name"]) {
        return Ok(None);
    }
    let kind = match required(&proxy["type"])? {
        "hy2" => "hysteria2",
        other => other,
    }
    .to_owned();
    check(
        kind.starts_with(|c: char| c.is_ascii_lowercase())
            && kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !is_in(&kind, SPECIAL),
        UNKNOWN,
    )?;
    safe_options(&proxy, &kind, "", 0)?;
    credentials(&proxy, &kind)?;
    if kind == "wireguard"
        && let Some(peers) = proxy["peers"].as_array().filter(|v| !v.is_empty())
    {
        for peer in peers {
            host(&peer["server"])?;
            port(&peer["port"])?;
        }
        if let Some(server) = proxy.get("server") {
            host(server)?;
        }
        if let Some(p) = proxy.get("port") {
            port(p)?;
        }
    } else {
        host(&proxy["server"])?;
        let range = match kind.as_str() {
            "hysteria" | "hysteria2" => proxy.get("ports"),
            "mieru" => proxy.get("port-range"),
            _ => None,
        }
        .filter(|v| *v != "");
        if let Some(value) = range {
            ranges(value)?;
        }
        if range.is_none() || proxy.get("port").is_some_and(|v| v != 0 && v != "0") {
            port(&proxy["port"])?;
        }
    }
    if proxy.get("name").is_none() || proxy["name"] == "" {
        proxy["name"] = format!("{kind}-{}", proxy["server"].as_str().unwrap_or("peer")).into();
    } else {
        required(&proxy["name"])?;
    }
    proxy["type"] = kind.into();
    Ok(Some(proxy))
}
fn decode(s: &str) -> Checked<String> {
    check(
        !s.is_empty() && !s.chars().any(char::is_whitespace),
        INVALID,
    )?;
    let encoded = s.replace('-', "+").replace('_', "/");
    check(BASE64.is_match(&encoded), INVALID)?;
    String::from_utf8(decode_base64(&encoded).map_err(|_| INVALID)?).map_err(|_| INVALID)
}

fn vmess(uri: &str) -> Checked<Option<String>> {
    let doc: Value = serde_json::from_str(&decode(&uri[8..])?).map_err(|_| INVALID)?;
    if info_name(&doc["ps"]) {
        return Ok(None);
    }
    for (key, v) in doc.as_object().ok_or(INVALID)? {
        match key.as_str() {
            "v" => {}
            "type" => check(v == "" || v == "none", UNSUPPORTED)?,
            "tls" => check(v == "" || v == "tls" || v == "none", UNSUPPORTED)?,
            "aid" => {
                integer(v)?;
            }
            "insecure" | "allowInsecure" | "udp" => check(
                v.is_boolean()
                    || v == 0
                    || v == 1
                    || v.as_str().is_some_and(|s| is_in(s, "0 1 true false")),
                INVALID,
            )?,
            "ps" | "add" | "id" | "scy" | "net" | "host" | "path" | "sni" | "fp" | "alpn" => {
                text(v)?;
            }
            _ => return Err(UNSUPPORTED),
        }
    }
    Ok(Some(normalize_vmess(uri).ok_or(INVALID)?))
}

fn validate_query(url: &Url, kind: &str) -> Checked<()> {
    let mut params = HashMap::new();
    for (k, v) in url.query_pairs() {
        let flag = is_in(
            &k,
            "insecure allowInsecure allow_insecure skip-cert-verify udp",
        );
        let allowed = match k.as_ref() {
            "udp" => true,
            "sni" | "alpn" | "insecure" | "allowInsecure" | "allow_insecure"
            | "skip-cert-verify" => kind != "ss",
            "type" | "host" | "path" | "serviceName" | "service_name" | "fp" => {
                matches!(kind, "vless" | "trojan")
            }
            "security" => matches!(kind, "vless" | "trojan" | "hysteria2"),
            "encryption" | "flow" | "pbk" | "sid" | "servername" | "mode" | "spx" => {
                kind == "vless"
            }
            "mport" | "pinSHA256" | "obfs" | "obfs-password" | "obfs_password" | "up"
            | "upmbps" | "down" | "downmbps" => kind == "hysteria2",
            "congestion_control" | "congestion-controller" | "udp_relay_mode" => kind == "tuic",
            _ => false,
        };
        check(allowed, UNSUPPORTED)?;
        check(clean(&v) && (!flag || is_in(&v, "0 1 true false")), INVALID)?;
        check(params.insert(k, v).is_none(), INVALID)?;
    }
    let get = |k: &str| params.get(k).map(|v| v.as_ref());
    let network = get("type").filter(|s| !s.is_empty()).unwrap_or("tcp");
    check(
        network == "ws" || (get("host").is_none() && get("path").is_none()),
        UNSUPPORTED,
    )?;
    check(
        network == "grpc" || (get("serviceName").is_none() && get("service_name").is_none()),
        UNSUPPORTED,
    )?;
    check(get("encryption").is_none_or(|v| v == "none"), UNSUPPORTED)?;
    if kind == "vless" {
        check(
            get("sni")
                .zip(get("servername"))
                .is_none_or(|(a, b)| a == b),
            INVALID,
        )?;
        check(
            get("mode").is_none_or(|mode| network == "tcp" && mode == "multi"),
            UNSUPPORTED,
        )?;
        check(
            get("spx").is_none_or(|s| s == "/" && get("security") == Some("reality")),
            UNSUPPORTED,
        )?;
    }
    if let Some(security) = get("security") {
        check(
            security == "tls" || (kind == "vless" && matches!(security, "none" | "reality")),
            UNSUPPORTED,
        )?;
    }
    check(
        get("security") == Some("reality") || (get("pbk").is_none() && get("sid").is_none()),
        UNSUPPORTED,
    )?;
    Ok(())
}

fn uri(input: &str) -> Checked<Option<String>> {
    let kind = protocol(input);
    check(PROTOCOLS.contains(&kind.as_str()), UNKNOWN)?;
    check(clean(input), INVALID)?;
    let line = if kind == "vmess" {
        let Some(normalized) = vmess(input)? else {
            return Ok(None);
        };
        normalized
    } else {
        let mut line = input.to_owned();
        if kind == "ss" && !input.split(['#', '?']).next().unwrap_or("").contains('@') {
            let body = input.strip_prefix("ss://").ok_or(INVALID)?;
            let (data, suffix) = body.split_at(body.find(['#', '?']).unwrap_or(body.len()));
            let decoded = decode(data)?;
            let (auth, host) = decoded.rsplit_once('@').ok_or(INVALID)?;
            line = format!("ss://{}@{host}{suffix}", URL_SAFE_NO_PAD.encode(auth));
        }
        let url = Url::parse(&line).map_err(|_| INVALID)?;
        if info_name(&Value::String(unescape(url.fragment().unwrap_or_default()))) {
            return Ok(None);
        }
        check(
            !url.username().is_empty() && url.port() != Some(0) && matches!(url.path(), "" | "/"),
            INVALID,
        )?;
        check(
            url.password().is_none() || matches!(kind.as_str(), "tuic" | "ss" | "hysteria2"),
            UNSUPPORTED,
        )?;
        if kind == "ss" && url.password().is_none() {
            decode(&unescape(url.username()))?;
        }
        for (index, _) in line.match_indices('%') {
            check(
                line.as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|b| b.iter().all(u8::is_ascii_hexdigit)),
                INVALID,
            )?;
        }
        validate_query(&url, &kind)?;
        line
    };
    let proxy = parse_uri(&line).ok_or(INVALID)?;
    host(&proxy["server"])?;
    port(&proxy["port"])?;
    text(&proxy["name"])?;
    if let Some(net) = proxy.get("network") {
        check(is_in(text(net)?, "tcp ws grpc"), UNSUPPORTED)?;
    }
    if let Some(alpn) = proxy.get("alpn") {
        let items = alpn.as_array().ok_or(INVALID)?;
        check(!items.is_empty(), INVALID)?;
        for item in items {
            check(!required(item)?.contains(','), INVALID)?;
        }
    }
    if let Some(ports) = proxy.get("ports") {
        ranges(ports)?;
    }
    credentials(&proxy, &kind)?;
    Ok(Some(line))
}

fn collect(input: &str, feed: &mut Feed) -> Checked<()> {
    let input = input.trim();
    let decoded;
    let content = if input
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || b"-_+/=".contains(&c))
    {
        decoded = decode(&input.split_whitespace().collect::<String>())?;
        decoded.trim()
    } else {
        input
    };
    let lines = content
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect::<Vec<_>>();
    let mut links = lines.first().is_some_and(|s| URI_START.is_match(s));
    if !links {
        let mut doc: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(content).map_err(|_| INVALID)?;
        if let Some(proxies) = doc
            .get_mut("proxies")
            .and_then(serde_yaml_ng::Value::as_sequence_mut)
        {
            if proxies.is_empty() {
                feed.empty = true;
                return Ok(());
            }
            for mut proxy in std::mem::take(proxies) {
                let result = proxy
                    .apply_merge()
                    .map_err(|_| INVALID)
                    .and_then(|_| serde_json::to_value(proxy).map_err(|_| INVALID))
                    .and_then(native);
                match result {
                    Ok(Some(value)) => feed.clash_proxies.push(value),
                    Ok(None) => {}
                    Err(reason) => feed.skip(reason),
                }
            }
        } else if doc.is_string() && lines.iter().any(|s| URI_START.is_match(s)) {
            links = true;
        } else {
            return Err(INVALID);
        }
    }
    if links {
        for line in lines {
            match uri(line) {
                Ok(Some(value)) => feed.urls.push(value),
                Ok(None) => {}
                Err(reason) => feed.skip(reason),
            }
        }
    }
    if feed.is_empty() && feed.skip_reasons.is_empty() {
        feed.skip("订阅中没有代理节点");
    }
    Ok(())
}

pub fn parse(content: &str) -> Feed {
    let mut feed = Feed::default();
    if collect(content, &mut feed).is_err() {
        feed.skip("订阅格式无效");
    }
    feed
}

pub fn paste(content: &str) -> anyhow::Result<Feed> {
    anyhow::ensure!(
        !content.trim().is_empty() && content.len() <= 1_000_000,
        "请填写最多 1 MB 的节点链接"
    );
    let lines = content
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    anyhow::ensure!(
        lines.iter().all(|s| URI_START.is_match(s)),
        "每行填写一条节点链接"
    );
    let parsed = parse(&lines.join("\n"));
    anyhow::ensure!(
        parsed.skip_reasons.is_empty() && !parsed.urls.is_empty(),
        "包含无效或不支持的节点链接"
    );
    Ok(parsed)
}
