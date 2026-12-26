use crate::proxy::{decode_base64, protocol, unescape};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::HashMap;
use url::Url;

pub fn normalize_fingerprint(value: &str) -> Option<String> {
    let hex = value.replace(':', "").to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

pub fn normalize_vmess(uri: &str) -> Option<String> {
    let mut body: Value =
        serde_json::from_slice(&decode_base64(uri.strip_prefix("vmess://")?).ok()?).ok()?;
    if !body.is_object() {
        return None;
    }
    if body.get("insecure").is_some() || body.get("allowInsecure").is_some() {
        return Some(uri.to_owned());
    }
    body["insecure"] = "0".into();
    Some(format!("vmess://{}", STANDARD.encode(body.to_string())))
}

fn flag(value: &Value) -> bool {
    value == true || value == 1 || value == "true" || value == "1"
}
fn str_or<'a>(v: &'a Value, default: &'a str) -> &'a str {
    v.as_str().filter(|s| !s.is_empty()).unwrap_or(default)
}
fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn stream(proxy: &mut Value, network: &str, path: &str, host: &str, grpc: &str) {
    if network == "ws" {
        proxy["ws-opts"] = json!({"path":if path.is_empty(){"/"}else{path}});
        if !host.is_empty() {
            proxy["ws-opts"]["headers"] = json!({"Host":host});
        }
    }
    if network == "grpc" {
        proxy["grpc-opts"] = json!({"grpc-service-name":grpc});
    }
}

fn vmess(payload: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(&decode_base64(payload).ok()?).ok()?;
    let server = v["add"].as_str()?;
    let port = number(&v["port"])?;
    let network = str_or(&v["net"], "tcp");
    let name = format!("vmess-{server}");
    // Managed legacy VMess shares omitted the verification policy; external
    // shares are explicitly normalized to strict verification before parsing.
    let skip = v
        .get("insecure")
        .or_else(|| v.get("allowInsecure"))
        .is_none_or(|v| v == "" || flag(v));
    let mut proxy = json!({"name":str_or(&v["ps"],&name),"type":"vmess","server":server,"port":port,
        "uuid":v["id"].as_str()?,"alterId":number(&v["aid"]).unwrap_or(0),"cipher":str_or(&v["scy"],"auto"),
        "network":network,"tls":v["tls"]=="tls","skip-cert-verify":skip});
    for (input, out) in [("sni", "servername"), ("fp", "client-fingerprint")] {
        if let Some(s) = v[input].as_str().filter(|s| !s.is_empty()) {
            proxy[out] = s.into();
        }
    }
    if let Some(alpn) = v["alpn"].as_str().filter(|s| !s.is_empty()) {
        proxy["alpn"] = json!(alpn.split(',').collect::<Vec<_>>());
    }
    if let Some(udp) = v.get("udp") {
        proxy["udp"] = flag(udp).into();
    }
    let path = str_or(&v["path"], "");
    stream(&mut proxy, network, path, str_or(&v["host"], ""), path);
    Some(proxy)
}

pub fn parse_uri(uri: &str) -> Option<Value> {
    if let Some(payload) = uri.strip_prefix("vmess://") {
        return vmess(payload);
    }
    let kind = protocol(uri);
    if !matches!(
        kind.as_str(),
        "vless" | "trojan" | "hysteria2" | "tuic" | "ss"
    ) {
        return None;
    }
    let url = Url::parse(uri).ok()?;
    let server = url.host_str()?.trim_matches(['[', ']']);
    let name = url
        .fragment()
        .filter(|s| !s.is_empty())
        .map(unescape)
        .unwrap_or_else(|| format!("{kind}-{}", url.host_str().unwrap_or_default()));
    let mut proxy = json!({"name":name,"type":kind,"server":server,"port":url.port().filter(|n|*n>0).unwrap_or(443)});
    let mut params = HashMap::new();
    let mut pins = 0;
    for (key, value) in url.query_pairs() {
        if key == "pinSHA256" {
            pins += 1;
        }
        params.entry(key).or_insert(value);
    }
    let get = |key: &str| params.get(key).map(|v| v.as_ref()).unwrap_or("");
    let first = |keys: &[&str]| {
        keys.iter()
            .map(|k| get(k))
            .find(|v| !v.is_empty())
            .unwrap_or("")
    };
    let boolean = |key: &str| matches!(get(key), "1" | "true");
    let insecure = [
        "insecure",
        "allowInsecure",
        "allow_insecure",
        "skip-cert-verify",
    ]
    .iter()
    .any(|k| boolean(k));
    let network = if get("type").is_empty() {
        "tcp"
    } else {
        get("type")
    };
    let user = unescape(url.username());
    let password = url.password().map(unescape).unwrap_or_default();
    match kind.as_str() {
        "vless" => {
            proxy["uuid"] = user.into();
            proxy["network"] = network.into();
            proxy["tls"] = matches!(get("security"), "tls" | "reality").into();
            proxy["skip-cert-verify"] = insecure.into();
            if !get("flow").is_empty() {
                proxy["flow"] = get("flow").into();
            }
            if get("security") == "reality" {
                proxy["client-fingerprint"] = if get("fp").is_empty() {
                    "chrome"
                } else {
                    get("fp")
                }
                .into();
                proxy["reality-opts"] = json!({"public-key":get("pbk"),"short-id":get("sid")});
            }
        }
        "tuic" => {
            proxy["uuid"] = user.into();
            proxy["password"] = password.into();
            proxy["skip-cert-verify"] = insecure.into();
            let relay = get("udp_relay_mode");
            if !relay.is_empty() {
                proxy["udp-relay-mode"] = relay.into();
            }
            let congestion = first(&["congestion_control", "congestion-controller"]);
            if !congestion.is_empty() {
                proxy["congestion-controller"] = congestion.into();
            }
        }
        "ss" => {
            let credentials = if !password.is_empty() {
                format!("{user}:{password}")
            } else {
                String::from_utf8(decode_base64(&user).ok()?).ok()?
            };
            let (cipher, secret) = credentials.split_once(':')?;
            if cipher.is_empty() {
                return None;
            }
            proxy["cipher"] = cipher.into();
            proxy["password"] = secret.into();
        }
        "hysteria2" | "trojan" => {
            proxy["password"] = if kind == "hysteria2" && !password.is_empty() {
                format!("{user}:{password}")
            } else {
                user
            }
            .into();
            if kind == "trojan" {
                proxy["network"] = network.into();
            }
            proxy["skip-cert-verify"] = insecure.into();
        }
        _ => return None,
    }
    if params.contains_key("udp") {
        proxy["udp"] = boolean("udp").into();
    }
    if !get("fp").is_empty() && matches!(kind.as_str(), "trojan" | "vless") {
        proxy["client-fingerprint"] = get("fp").into();
    }
    let sni = if kind == "vless" && !params.contains_key("sni") {
        get("servername")
    } else {
        get("sni")
    };
    if !sni.is_empty() {
        proxy[if kind == "vless" { "servername" } else { "sni" }] = sni.into();
    }
    if !get("alpn").is_empty() {
        proxy["alpn"] = json!(
            get("alpn")
                .split(',')
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
        );
    }
    if kind == "hysteria2" {
        if params.contains_key("mport") {
            proxy["ports"] = get("mport").into();
        }
        if pins > 1 {
            return None;
        }
        if pins == 1 {
            proxy["fingerprint"] =
                normalize_fingerprint(&get("pinSHA256").replace('-', ""))?.into();
        }
        for (key, value) in [
            ("obfs", get("obfs")),
            ("obfs-password", first(&["obfs-password", "obfs_password"])),
            ("up", first(&["up", "upmbps"])),
            ("down", first(&["down", "downmbps"])),
        ] {
            if !value.is_empty() {
                proxy[key] = value.into();
            }
        }
    }
    stream(
        &mut proxy,
        network,
        get("path"),
        get("host"),
        first(&["serviceName", "service_name"]),
    );
    Some(proxy)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_streams_and_reality_without_dropping_fields() {
        let v = parse_uri("vless://user@[2001:db8::5]:8443?type=grpc&security=reality&pbk=pub&sid=ab&sni=domain&service_name=svc&flow=xtls-rprx-vision#example%20name").unwrap();
        assert_eq!(v["server"], "2001:db8::5");
        assert_eq!(v["name"], "example name");
        assert_eq!(v["tls"], true);
        assert_eq!(
            v["reality-opts"],
            json!({"public-key":"pub","short-id":"ab"})
        );
        assert_eq!(v["grpc-opts"]["grpc-service-name"], "svc");
        assert_eq!(v["client-fingerprint"], "chrome");
        let ws = parse_uri("trojan://s%23p@host:443?type=ws&path=%2Fapi&host=example.net&udp=true&alpn=h2,http%2F1.1").unwrap();
        assert_eq!(ws["password"], "s#p");
        assert_eq!(ws["alpn"], json!(["h2", "http/1.1"]));
        assert_eq!(
            ws["ws-opts"],
            json!({"path":"/api","headers":{"Host":"example.net"}})
        );
        assert_eq!(ws["udp"], true);
    }
    #[test]
    fn vmess_verification_compatibility_is_limited_to_managed_links() {
        let raw = json!({"ps":"test","add":"host","id":"id","port":"443","tls":"tls","net":"ws","host":"front"});
        let link = format!("vmess://{}", STANDARD.encode(raw.to_string()));
        let managed = parse_uri(&link).unwrap();
        assert_eq!(managed["skip-cert-verify"], true);
        assert_eq!(managed["ws-opts"]["headers"]["Host"], "front");
        assert_eq!(
            parse_uri(&normalize_vmess(&link).unwrap()).unwrap()["skip-cert-verify"],
            false
        );
        assert!(parse_uri("vmess://!").is_none());
    }
    #[test]
    fn preserves_tuic_hysteria_and_ss_credentials() {
        let tuic = parse_uri("tuic://id:p%40ss@a:8443?allow_insecure=true&udp_relay_mode=native&congestion_control=bbr").unwrap();
        assert_eq!(tuic["password"], "p@ss");
        assert_eq!(tuic["skip-cert-verify"], true);
        assert_eq!(tuic["congestion-controller"], "bbr");
        let hy = parse_uri(&format!(
            "hy2://a:b@host:444?pinSHA256={}&mport=444-448&up=10&obfs_password=p",
            "AB-".repeat(32)
        ))
        .unwrap();
        assert_eq!(hy["fingerprint"], "ab".repeat(32));
        assert_eq!(hy["password"], "a:b");
        assert_eq!(hy["ports"], "444-448");
        assert!(parse_uri("hy2://pass@host:444?pinSHA256=bad").is_none());
        let ss = parse_uri(&format!(
            "ss://{}@h:443#x",
            STANDARD.encode("aes-128-gcm:a:b")
        ))
        .unwrap();
        assert_eq!(ss["cipher"], "aes-128-gcm");
        assert_eq!(ss["password"], "a:b");
    }
}
