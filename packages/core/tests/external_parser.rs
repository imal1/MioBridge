use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use miobridge_core::external::parser::{parse, paste};
use serde_json::json;
const LINK: &str = "vless://user@proxy.example:443?type=ws&security=tls&path=%2Fstream&host=ws.example&sni=tls.example#Proxy";

#[test]
fn plain_base64_and_urlsafe_feeds_keep_original_urls() {
    for input in [
        LINK.to_string(),
        STANDARD.encode(LINK),
        URL_SAFE_NO_PAD.encode(LINK),
    ] {
        let feed = parse(&input);
        assert_eq!(feed.urls, [LINK]);
        assert_eq!(feed.skipped(), 0);
    }
    let feed = parse(&format!(
        "{LINK}\nunsupported://a@h:80\n{}\nvmess://?",
        LINK.replace("type=ws", "type=xhttp")
    ));
    assert_eq!(feed.urls, [LINK]);
    assert_eq!(feed.skipped(), 3);
    assert_eq!(feed.skip_reasons.len(), 3);
    assert!(paste(&format!("{LINK}\nbad")).is_err());
    assert!(paste(LINK).is_ok());
}

#[test]
fn strips_upstream_policy_but_preserves_native_connection_fields() {
    let nodes = json!([
        {"name":"duplicate","type":"ss","server":"a.example","port":1080,"cipher":"aes-128-gcm","password":"abc:pass",
            "plugin":"v2ray-plugin","plugin-opts":{"mode":"websocket","path":"/ws","tls":true}},
        {"name":"duplicate","type":"anytls","server":"b.example","port":8443,"password":"p","idle-session-timeout":30},
        {"name":"Future","type":"future-remote","server":"c.example","port":3000,"options":{"nested":[true,null,{"k":"v"}]}},
        {"name":"WebSocket","type":"vmess","server":"d.example","port":443,"uuid":"u","network":"ws",
            "ws-opts":{"path":"/t","headers":{"Host":"a.example","X-Config-File":"remote-header"}}}
    ]);
    let feed = parse(&json!({"proxies":nodes,"rules":["MATCH,REJECT"],"proxy-groups":[],"dns":{"token":"secret"}}).to_string());
    assert_eq!(json!(feed.clash_proxies), nodes);
    assert_eq!(feed.skipped(), 0);
    assert!(!json!(feed).to_string().contains("secret"));
}

#[test]
fn unsafe_plugin_file_and_command_options_are_isolated_per_line() {
    let good = json!({"name":"Remote","type":"socks5","server":"host.example","port":1080});
    let blocked = [
        json!({"type":"direct"}),
        json!({"type":"exec"}),
        json!({"server":""}),
        json!({"port":65536}),
        json!({"name":1}),
        json!({"command":"secret"}),
        json!({"ca-file":"secret"}),
        json!({"Private_Key":"secret"}),
        json!({"plugin":"/local/plugin"}),
        json!({"plugin-opts":{"Certificate":"secret"}}),
        json!({"interface-name":"lo"}),
        json!({"nested":{"socket":"secret"}}),
    ];
    let mut nodes = vec![good.clone()];
    for fields in &blocked {
        let mut node = good.clone();
        node.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        nodes.push(node);
    }
    let feed = parse(&json!({"proxies":nodes}).to_string());
    assert_eq!(feed.clash_proxies, [good]);
    assert_eq!(feed.skipped(), blocked.len());
    assert!(!json!(feed).to_string().contains("secret"));
}

#[test]
fn aliases_peers_port_hopping_and_account_labels() {
    let feed = parse(
        "defaults: &connection {server: h.example, ports: '2000-3000'}\nproxies:\n  - {<<: *connection, name: HY, type: hysteria2, password: pass}\n  - name: WG\n    type: wireguard\n    ip: 10.0.0.2\n    private-key: aGVsbG8=\n    peers: [{server: w.example, port: 443, public-key: cGVlcg==}]\n",
    );
    assert_eq!(feed.skipped(), 0);
    assert_eq!(feed.clash_proxies[0]["ports"], "2000-3000");
    assert_eq!(feed.clash_proxies[1]["peers"][0]["server"], "w.example");
    let feed = parse(&format!(
        "{LINK}\ntrojan://p@a:443#剩余流量：1.5GB\ntrojan://p@a:443#到期时间：永久有效\ntrojan://p@a:443#剩余流量专线"
    ));
    assert_eq!(feed.len(), 2);
    assert_eq!(feed.skipped(), 0);
    assert!(parse("proxies: []").empty);
}
#[test]
fn legacy_ss_and_cipher_validation() {
    let old = format!(
        "ss://{}#legacy",
        STANDARD.encode("aes-256-gcm:p@host.example:443")
    );
    let feed = parse(&old);
    assert!(feed.urls[0].ends_with("@host.example:443#legacy"));
    let invalid = format!("ss://{}@h:443", URL_SAFE_NO_PAD.encode("not-available:key"));
    assert_eq!(
        parse(&invalid).skip_reasons[0].reason,
        "不支持的 Shadowsocks 加密算法"
    );
    for bad in [
        "hy2://p@h:443?mport=2-1",
        "trojan://p@h:443?insecure=true&insecure=false",
        "vless://u@h:443?security=tls&pbk=key",
        "tuic://id:pass@host:443?udp_relay_mode=invalid",
        "ss://bad%zz@h:443",
        "vmess://not-json",
    ] {
        assert_eq!(parse(bad).skipped(), 1, "{bad}");
    }
}
