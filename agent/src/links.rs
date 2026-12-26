//! Export only client connection parameters. In particular, never copy a server's
//! Reality private key or a whole inbound into a response.
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;

const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'!')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*');
fn encode(s: &str) -> String {
    utf8_percent_encode(s, ESCAPE).to_string()
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn first<'a>(values: &[&'a str]) -> &'a str {
    values.iter().copied().find(|v| !v.is_empty()).unwrap_or("")
}
fn name(tag: &str, index: usize, count: usize) -> String {
    if count > 1 {
        format!("{tag}-{}", index + 1)
    } else {
        tag.to_owned()
    }
}
fn add(query: &mut Serializer<'_, String>, key: &str, value: &str) {
    if !value.is_empty() {
        query.append_pair(key, value);
    }
}
fn port(v: &Value) -> Option<u16> {
    let p = if let Some(s) = v.as_str() {
        s.parse().ok()?
    } else {
        u16::try_from(v.as_u64()?).ok()?
    };
    (p > 0).then_some(p)
}

fn shadowsocks(method: &str, password: &str, host: &str, port: u16, label: &str) -> String {
    let credentials = URL_SAFE_NO_PAD.encode(format!("{method}:{password}"));
    format!("ss://{credentials}@{host}:{port}#{}", encode(label))
}

fn sing_box(inbound: &Value, host: &str, public_key: &str, out: &mut Vec<String>) {
    let kind = text(&inbound["type"]);
    let tag = first(&[text(&inbound["tag"]), kind]);
    let Some(port) = port(&inbound["listen_port"]) else {
        return;
    };
    let users = array(&inbound["users"]);
    let tls = &inbound["tls"];
    let reality = &tls["reality"];
    let sni = first(&[text(&tls["server_name"]), host]);
    if kind == "shadowsocks" {
        let method = text(&inbound["method"]);
        if method.is_empty() {
            return;
        }
        let credentials = std::iter::once(inbound)
            .chain(users.iter())
            .map(|u| text(&u["password"]))
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        for (i, pass) in credentials.iter().enumerate() {
            out.push(shadowsocks(
                method,
                pass,
                host,
                port,
                &name(tag, i, credentials.len()),
            ));
        }
        return;
    }
    for (i, user) in users.iter().enumerate() {
        let mut query = Serializer::new(String::new());
        let id = text(&user["uuid"]);
        let password = text(&user["password"]);
        let auth = match kind {
            "vless" if !id.is_empty() => {
                query.append_pair("type", "tcp");
                if tls["enabled"] == true {
                    query.append_pair(
                        "security",
                        if reality["enabled"] == true {
                            "reality"
                        } else {
                            "tls"
                        },
                    );
                    query.append_pair(
                        "sni",
                        first(&[
                            text(&tls["server_name"]),
                            text(&reality["handshake"]["server"]),
                            host,
                        ]),
                    );
                }
                add(&mut query, "flow", text(&user["flow"]));
                add(&mut query, "pbk", public_key);
                add(&mut query, "sid", text(&reality["short_id"][0]));
                encode(id)
            }
            "trojan" if !password.is_empty() => {
                if tls["enabled"] == true {
                    query.append_pair("security", "tls").append_pair("sni", sni);
                }
                encode(password)
            }
            "hysteria2" if !password.is_empty() => {
                query.append_pair("sni", sni);
                if tls["insecure"] == true {
                    query.append_pair("insecure", "1");
                }
                add(&mut query, "obfs", text(&inbound["obfs"]["type"]));
                add(
                    &mut query,
                    "obfs-password",
                    text(&inbound["obfs"]["password"]),
                );
                encode(password)
            }
            "tuic" if !password.is_empty() && !id.is_empty() => {
                query.append_pair("sni", sni);
                if tls["insecure"] == true {
                    query.append_pair("allow_insecure", "1");
                }
                format!("{}:{}", encode(id), encode(password))
            }
            _ => continue,
        };
        out.push(format!(
            "{kind}://{auth}@{host}:{port}?{}#{}",
            query.finish(),
            encode(&name(tag, i, users.len()))
        ));
    }
}

fn xray(inbound: &Value, host: &str, out: &mut Vec<String>) {
    let kind = text(&inbound["protocol"]);
    let tag = first(&[text(&inbound["tag"]), kind]);
    let Some(port) = port(&inbound["port"]) else {
        return;
    };
    let settings = &inbound["settings"];
    if kind == "shadowsocks" {
        let (method, pass) = (text(&settings["method"]), text(&settings["password"]));
        if !method.is_empty() && !pass.is_empty() {
            out.push(shadowsocks(method, pass, host, port, tag));
        }
        return;
    }
    let clients = array(&settings["clients"]);
    let stream = &inbound["streamSettings"];
    let network = first(&[text(&stream["network"]), "tcp"]);
    let security = text(&stream["security"]);
    let reality = &stream["realitySettings"];
    let tls_name = text(&stream["tlsSettings"]["serverName"]);
    let ws = &stream["wsSettings"];
    for (i, client) in clients.iter().enumerate() {
        let label = name(tag, i, clients.len());
        let id = text(&client["id"]);
        let pass = text(&client["password"]);
        let mut query = Serializer::new(String::new());
        let auth = match kind {
            "vless" if !id.is_empty() => {
                query.append_pair("type", network);
                if security != "none" {
                    add(&mut query, "security", security);
                }
                query.append_pair(
                    "sni",
                    first(&[tls_name, text(&reality["serverName"]), host]),
                );
                add(&mut query, "flow", text(&client["flow"]));
                add(&mut query, "pbk", text(&reality["publicKey"]));
                add(&mut query, "sid", text(&reality["shortId"]));
                id
            }
            "vmess" if !id.is_empty() => {
                let aid = match &client["alterId"] {
                    Value::String(s) => s.clone(),
                    other => other.as_u64().unwrap_or(0).to_string(),
                };
                let body = json!({"v":"2","ps":label,"add":host,"port":port.to_string(),
                    "id":id,"aid":aid,"scy":first(&[text(&client["security"]),"auto"]),
                    "net":network,"type":"none","host":text(&ws["headers"]["Host"]),
                    "path":first(&[text(&ws["path"]),"/"]),"tls":if security=="tls" {"tls"} else {""}});
                out.push(format!("vmess://{}", STANDARD.encode(body.to_string())));
                continue;
            }
            "trojan" if !pass.is_empty() => {
                query.append_pair(
                    "security",
                    if security == "reality" {
                        "reality"
                    } else {
                        "tls"
                    },
                );
                query.append_pair("sni", first(&[tls_name, host]));
                pass
            }
            _ => continue,
        };
        add(&mut query, "path", text(&ws["path"]));
        out.push(format!(
            "{kind}://{}@{host}:{port}?{}#{}",
            encode(auth),
            query.finish(),
            encode(&label)
        ));
    }
}

pub fn export(kind: &str, document: &Value, host: &str) -> Vec<String> {
    let mut out = Vec::new();
    if host.is_empty() {
        return out;
    }
    let public_key = array(&document["outbounds"])
        .iter()
        .find_map(|item| text(&item["tag"]).strip_prefix("public_key_"))
        .unwrap_or_default();
    for inbound in array(&document["inbounds"]) {
        if kind == "sing-box" {
            sing_box(inbound, host, public_key, &mut out)
        } else {
            xray(inbound, host, &mut out)
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sing_box_credentials_and_reality_are_exported_without_private_material() {
        let doc = json!({"inbounds":[
            {"type":"vless","listen_port":443,"tag":"my vless","users":[{"uuid":"a","flow":"xtls-rprx-vision"},{"uuid":"b"}],
             "tls":{"enabled":true,"reality":{"enabled":true,"private_key":"private","short_id":["cc"],"handshake":{"server":"sni.net"}}}},
            {"type":"trojan","listen_port":8000,"users":[{"password":"p:#@"}],"tls":{"enabled":true,"server_name":"public.net"}},
            {"type":"hysteria2","listen_port":444,"users":[{"password":"pwd"}],"tls":{"insecure":true},"obfs":{"type":"salamander","password":"a b"}},
            {"type":"tuic","listen_port":445,"users":[{"password":"pass","uuid":"u"}]},
            {"type":"shadowsocks","method":"aes-128-gcm","listen_port":8080,"password":"pass","users":[{"password":"a"}]}
        ],"outbounds":[{"tag":"public_key_key"}]});
        let links = export("sing-box", &doc, "example.net");
        assert_eq!(links.len(), 7);
        assert_eq!(
            links[0],
            "vless://a@example.net:443?type=tcp&security=reality&sni=sni.net&flow=xtls-rprx-vision&pbk=key&sid=cc#my%20vless-1"
        );
        assert!(!links.join("").contains("private"));
        assert_eq!(
            links[2],
            "trojan://p%3A%23%40@example.net:8000?security=tls&sni=public.net#trojan"
        );
        assert!(links[3].contains("insecure=1&obfs=salamander&obfs-password=a+b"));
        assert!(links[4].starts_with("tuic://u:pass@"));
        assert!(links[6].ends_with("#shadowsocks-2"));
    }
    #[test]
    fn xray_and_v2ray_preserve_ws_path_and_vmess_fields() {
        let doc = json!({"inbounds":[
            {"protocol":"vless","port":443,"settings":{"clients":[{"id":"uuid"}]},
             "streamSettings":{"network":"ws","security":"tls","wsSettings":{"path":"/hello"},"tlsSettings":{"serverName":"example.net"}}},
            {"protocol":"vmess","port":444,"settings":{"clients":[{"id":"alice","alterId":7},{"id":"bob"}]}},
            {"protocol":"trojan","port":445,"settings":{"clients":[{"password":"p"}]}},
            {"protocol":"shadowsocks","port":446,"settings":{"method":"m","password":"x"}}]});
        let links = export("xray", &doc, "server.net");
        assert_eq!(links, export("v2ray", &doc, "server.net"));
        assert_eq!(links.len(), 5);
        assert_eq!(
            links[0],
            "vless://uuid@server.net:443?type=ws&security=tls&sni=example.net&path=%2Fhello#vless"
        );
        let vmess: Value =
            serde_json::from_slice(&STANDARD.decode(&links[1][8..]).unwrap()).unwrap();
        assert_eq!(vmess["ps"], "vmess-1");
        assert_eq!(vmess["aid"], "7");
        assert!(links[3].starts_with("trojan://p@"));
        assert!(links[4].starts_with("ss://"));
        assert!(export("xray", &doc, "").is_empty());
    }
}
