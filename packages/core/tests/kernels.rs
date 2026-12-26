//! Compatibility checks for installed kernel wrappers and operator templates.
#![cfg(unix)]

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge_core::{
    Config, RuntimePaths,
    config::{DEFAULT_TEMPLATE, parse_document},
    conversion::{PLACEHOLDER, parse_uri},
    kernels::{MARKER, Mihomo, POLICY, Template, outbound_urls, sing_box_program, sing_box_urls},
    runtime::{atomic_write, atomic_write_mode},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
};

const TEMPLATE: &str = r#"# 用户自定义规则
mode: rule
dns:
  enable: true
proxy-groups:
  - name: Routes
    type: select
    proxies:
      - DIRECT
      - __MIOBRIDGE_NODES__
rules:
  - MATCH,Routes
"#;

struct Installed {
    _dir: tempfile::TempDir,
    config: Config,
}
impl Installed {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut paths = RuntimePaths::new(dir.path().join("runtime with spaces"));
        paths.repository_bin = Some(dir.path().join("checkout/bin"));
        atomic_write(&paths.template, TEMPLATE)?;
        Ok(Self {
            config: Config::new(paths),
            _dir: dir,
        })
    }

    fn binary(&self, name: &str, source: &str) -> Result<PathBuf> {
        let file = self.config.paths.bin.join(name);
        atomic_write_mode(&file, format!("#!/bin/sh\nset -eu\n{source}\n"), 0o755)?;
        Ok(file)
    }

    fn mihomo(&self) -> Mihomo {
        Mihomo {
            config: self.config.clone(),
            candidates: vec![self.config.paths.bin.join("mihomo")],
        }
    }
}

#[test]
fn runtime_paths_prioritize_managed_binaries_and_skip_arbitrary_working_directories() -> Result<()>
{
    let fixture = Installed::new()?;
    let paths = &fixture.config.paths;
    for tool in ["mihomo", "sing-box"] {
        let candidates = paths.binary_candidates(tool)?;
        assert_eq!(candidates[0], paths.bin.join(tool));
        assert_eq!(
            candidates[1],
            paths.repository_bin.as_ref().unwrap().join(tool)
        );
        assert!(candidates.iter().all(|p| p.is_absolute()));
        assert!(candidates.iter().all(|p| p.file_name().unwrap() == tool));
    }
    for name in [".", "..", "/tmp/mihomo", "a/b", "..\\tool", ""] {
        assert!(paths.binary_candidates(name).is_err());
    }
    let path = paths.base.join("custom/mihomo");
    atomic_write_mode(&path, "#!/bin/sh\nexit 0\n", 0o755)?;
    for value in [path.clone(), path.parent().unwrap().to_owned()] {
        atomic_write(
            &paths.config,
            json!({"binaries":{"mihomo_path":value}}).to_string(),
        )?;
        let adapter = Mihomo::new(fixture.config.clone())?;
        assert!(adapter.candidates.contains(&path));
        assert!(
            adapter.candidates.iter().position(|p| p == &path)
                < adapter
                    .candidates
                    .iter()
                    .position(|p| p == &paths.bin.join("mihomo"))
        );
    }
    Ok(())
}

#[tokio::test]
async fn sing_box_requires_url_capability_and_passes_every_config_as_one_argument() -> Result<()> {
    let fixture = Installed::new()?;
    let config = &fixture.config;
    let checkout = config
        .paths
        .repository_bin
        .as_ref()
        .unwrap()
        .join("sing-box");
    atomic_write_mode(&checkout, "#!/bin/sh\necho 'url [name]' >&2", 0o755)?;
    let path = fixture.binary("sing-box", "echo 'sing-box core help'")?;
    assert_eq!(sing_box_program(config).await?, Some(checkout));
    let script = r#"
case "$1" in
  help) printf 'commands: url [name]\n' ;;
  url)
    [ "$#" -eq 2 ]
    case "$2" in
      fail) exit 2 ;;
      empty) printf '\t \n' ;;
      *) printf '  trojan://p@test.example:443#%s  \n' "$2" ;;
    esac ;;
  *) exit 1 ;;
esac
"#;
    fixture.binary("sing-box", script)?;
    assert_eq!(sing_box_program(config).await?, Some(path));
    let defaults = sing_box_urls(config).await?;
    let names: Vec<_> = defaults
        .iter()
        .map(|s| s.split_once('#').unwrap().1)
        .collect();
    assert_eq!(
        names,
        ["vless-reality", "hysteria2", "trojan", "tuic", "vmess"]
    );
    let doc = json!({"protocols":{"sing_box_configs":["first one","fail","empty","quoted '\"; argument","end"]}});
    atomic_write(&config.paths.config, doc.to_string())?;
    assert_eq!(
        sing_box_urls(config).await?,
        [
            "trojan://p@test.example:443#first one",
            "trojan://p@test.example:443#quoted '\"; argument",
            "trojan://p@test.example:443#end",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn mihomo_checker_isolated_working_directory_and_temporary_file_survive_spaces() -> Result<()>
{
    let fixture = Installed::new()?;
    fixture.binary(
        "mihomo",
        r#"
[ "$XDG_CACHE_HOME" = "$HOME" ]
[ "$XDG_CONFIG_HOME" = "$HOME" ]
[ "$XDG_DATA_HOME" = "$HOME" ]
[ "$(cd "$HOME" && pwd -P)" = "$(pwd -P)" ]
case "$1" in
  -v) printf 'Mihomo Meta v1.19.12 linux arm64\n' ;;
  -d)
    [ "$#" -eq 5 ] && [ "$2" = "$HOME" ] && [ "$3" = -t ] && [ "$4" = -f ]
    [ -s "$5" ]
    printf '%s' "$GOMEMLIMIT" > "$HOME/budget"
    printf '%s' "$5" > "$HOME/last_path"
    cat "$5" > "$HOME/last_content"
    if grep -q broken "$5"; then echo 'invalid rules' >&2; exit 2; fi ;;
  *) exit 9 ;;
esac
"#,
    )?;
    let adapter = fixture.mihomo();
    assert_eq!(adapter.version().await?, "v1.19.12");
    let root = fixture.config.paths.managed("mihomo")?;
    for text in [TEMPLATE, "broken"] {
        let result = adapter.validate(text).await;
        if text == "broken" {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("配置验证失败") && error.contains("invalid rules"));
        } else {
            assert!(result?);
        }
        assert_eq!(
            fs::read_to_string(root.join("budget"))?,
            std::env::var("GOMEMLIMIT").unwrap_or_else(|_| "64MiB".into())
        );
        let path = PathBuf::from(fs::read_to_string(root.join("last_path"))?);
        assert_eq!(path.parent(), Some(root.as_path()));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("temp-config-")
        );
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(root.join("last_content"))?, text);
    }
    assert_eq!(
        fs::read_to_string(&fixture.config.paths.template)?,
        TEMPLATE
    );
    Ok(())
}

#[tokio::test]
async fn missing_optional_checker_is_different_from_an_unusable_installed_file() -> Result<()> {
    let fixture = Installed::new()?;
    let adapter = fixture.mihomo();
    assert!(!adapter.validate(TEMPLATE).await?);
    assert!(adapter.version().await.is_err());
    atomic_write_mode(&adapter.candidates[0], "no execute permission", 0o600)?;
    assert!(
        adapter
            .validate(TEMPLATE)
            .await
            .unwrap_err()
            .to_string()
            .contains("无执行权限")
    );
    fixture.binary("mihomo", "printf 'Mihomo Meta development\\n'")?;
    assert_eq!(adapter.version().await?, "development");
    Ok(())
}

#[tokio::test]
async fn conversion_rejects_an_incomplete_merge_and_keeps_credentials_out_of_errors() -> Result<()>
{
    let fixture = Installed::new()?;
    let adapter = fixture.mihomo();
    let valid = "trojan://password@edge.example:443#One";
    for bad in [
        "not-a-link",
        "unknown://secret@invalid.example:80",
        "vmess://bad-encoding",
    ] {
        let error = adapter
            .convert(&format!("{valid}\n{bad}\n"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("1/2"), "{error}");
        assert!(
            !error.contains("password")
                && !error.contains("secret")
                && !error.contains("invalid.example")
        );
    }
    let error = adapter
        .convert(&format!(
            "{valid}\nvmess://bad\nnot-a-link\nvmess://bad\nabc@secret://bad\nno+support://bad"
        ))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "有 5/6 个代理节点无法转换（协议: vmess, unknown, no+support）"
    );
    assert!(adapter.convert("   \n\n").await.is_err());
    let result = adapter
        .convert(&format!("{valid}\n\ntrojan://other@second.example:443#One"))
        .await?;
    let parsed = parse_document(&result)?;
    assert_eq!(parsed["proxies"][0]["password"], "password");
    assert_eq!(parsed["proxies"][1]["name"], "One 2");
    assert_eq!(
        parsed["proxy-groups"][0]["proxies"],
        json!(["DIRECT", "One", "One 2"])
    );
    assert_eq!(parsed["rules"], json!(["MATCH,Routes"]));
    assert!(result.contains("# 用户自定义规则"));
    Ok(())
}
#[test]
fn custom_template_rules_and_native_objects_are_preserved_between_independent_conversions()
-> Result<()> {
    let fixture = Installed::new()?;
    let prepared = Template::load(&fixture.config, false)?;
    fs::remove_file(&fixture.config.paths.template)?;
    assert!(Template::load(&fixture.config, false).is_err());
    let wireguard = json!({"name":"Tunnel","type":"wireguard","peers":[
        {"allowed-ips":["::/0","0.0.0.0/0"],"endpoint":"edge.example:51820"}
    ]});
    let route = json!({"name":"Tunnel","type":"direct"});
    let first = prepared
        .clone()
        .generate(vec![wireguard.clone(), route.clone()])?;
    let parsed = parse_document(&first)?;
    assert_eq!(parsed["proxies"][0], wireguard);
    assert_eq!(
        parsed["proxies"][1],
        json!({"name":"Tunnel 2","type":"direct"})
    );
    assert_eq!(
        parsed["proxy-groups"][0]["proxies"],
        json!(["DIRECT", "Tunnel", "Tunnel 2"])
    );
    assert_eq!(parsed["dns"]["enable"], true);
    assert_eq!(route["name"], "Tunnel");
    let second = prepared.generate(vec![json!({"name":"Next","type":"direct"})])?;
    assert!(!second.contains("Tunnel"));
    assert_eq!(
        parse_document(&second)?["proxy-groups"][0]["proxies"],
        json!(["DIRECT", "Next"])
    );
    Ok(())
}

#[test]
fn duplicate_suffixes_cannot_take_over_a_referenced_hop() -> Result<()> {
    let template = Template::parse(TEMPLATE.to_owned())?;
    let first = json!({"name":"Hop","type":"socks5","server":"one.example","port":1080});
    let second = json!({"name":"Hop","type":"socks5","server":"two.example","port":1080});
    let target = json!({"name":"Hop 2","type":"socks5","server":"target.example","port":1080});
    for key in ["dialer-proxy", "underlying-proxy", "dialer_proxy"] {
        let mut via = json!({"name":"Exit","type":"socks5","server":"last.example","port":1080});
        via[key] = "Hop 2".into();
        let result = template.clone().generate(vec![
            first.clone(),
            second.clone(),
            target.clone(),
            via.clone(),
        ])?;
        let parsed = parse_document(&result)?;
        assert_eq!(parsed["proxies"][1]["name"], "Hop 3");
        assert_eq!(parsed["proxies"][2], target);
        assert_eq!(parsed["proxies"][3], via);
        via[key] = "Hop".into();
        let error = template
            .clone()
            .generate(vec![first.clone(), second.clone(), via])
            .unwrap_err();
        assert!(error.to_string().contains("重名"));
    }
    Ok(())
}

#[test]
fn template_validation_detects_hard_coded_proxies_missing_rules_and_unusable_members() -> Result<()>
{
    let fixture = Installed::new()?;
    let path = &fixture.config.paths.template;
    for source in [
        format!("proxies: []\n{TEMPLATE}"),
        TEMPLATE.replace("proxy-groups:", "groups:"),
        TEMPLATE.replace("rules:\n  - MATCH,Routes", "rules: []"),
        TEMPLATE.replace("MATCH,Routes", "42"),
        "not valid: [".to_owned(),
    ] {
        atomic_write(path, &source)?;
        assert!(
            Template::read(path).is_err(),
            "accepted invalid source {source}"
        );
    }
    for source in [
        TEMPLATE.replace(PLACEHOLDER, "DIRECT"),
        TEMPLATE.replace("proxies:", "members:"),
        "proxy-groups: [Routes]\nrules: [DIRECT]".to_owned(),
    ] {
        let template = Template::parse(source)?;
        assert!(
            template
                .generate(vec![json!({"name":"Test","type":"direct"})])
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn temporary_conversions_do_not_apply_managed_subscription_filters() -> Result<()> {
    let fixture = Installed::new()?;
    let file = fixture.config.paths.base.join("template.user.yaml");
    let operator = TEMPLATE.replace("Routes", "Operator");
    atomic_write(&file, &operator)?;
    assert_eq!(
        Template::load(&fixture.config, true)?.group_names(),
        ["Operator"]
    );
    let managed = format!("{MARKER}: []\n{POLICY}: {{}}\n{operator}");
    atomic_write(&file, managed)?;
    let published = Template::load(&fixture.config, false)?;
    assert_eq!(published.group_names(), ["Operator"]);
    assert_eq!(
        Template::load(&fixture.config, true)?.group_names(),
        ["Routes"]
    );
    let empty = published.generate(vec![])?;
    let parsed = parse_document(&empty)?;
    assert_eq!(parsed["proxies"], json!([]));
    assert_eq!(parsed["proxy-groups"][0]["proxies"], json!(["DIRECT"]));
    assert!(parsed.get(MARKER).is_none() && parsed.get(POLICY).is_none());
    Ok(())
}

fn check_group<'a>(
    name: &'a str,
    graph: &HashMap<&'a str, Vec<&'a str>>,
    active: &mut HashSet<&'a str>,
    done: &mut HashSet<&'a str>,
) {
    if done.contains(name) {
        return;
    }
    let Some(children) = graph.get(name) else {
        return;
    };
    assert!(active.insert(name), "cyclic group {name}");
    for child in children {
        check_group(child, graph, active, done);
    }
    active.remove(name);
    done.insert(name);
}

#[test]
fn full_installed_template_retains_every_rule_and_expands_all_groups_without_cycles() -> Result<()>
{
    let prepared = Template::parse(DEFAULT_TEMPLATE.to_owned())?;
    let expected = prepared.data.clone();
    let proxies: Vec<_> = (0..64)
        .map(|index| {
            json!({"name":format!("Node {index}"),"type":"trojan",
        "server":"edge.example","port":443,"password":index.to_string()})
        })
        .collect();
    let generated = prepared.generate(proxies.clone())?;
    let actual = parse_document(&generated)?;
    for key in [
        "rules",
        "dns",
        "sniffer",
        "geox-url",
        "geodata-mode",
        "geo-update-interval",
    ] {
        assert_eq!(actual[key], expected[key], "changed {key}");
    }
    assert_eq!(actual["proxies"].as_array(), Some(&proxies));
    let groups = actual["proxy-groups"].as_array().unwrap();
    let originals = expected["proxy-groups"].as_array().unwrap();
    assert_eq!(groups.len(), originals.len());
    let mut graph = HashMap::new();
    let mut expanded = 0;
    for (group, original) in groups.iter().zip(originals) {
        let mut expected_members = Vec::new();
        for value in original["proxies"].as_array().unwrap() {
            if value == PLACEHOLDER {
                expanded += 1;
                expected_members.extend(proxies.iter().map(|p| p["name"].clone()));
            } else {
                expected_members.push(value.clone());
            }
        }
        assert_eq!(group["proxies"].as_array(), Some(&expected_members));
        let children = group["proxies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap())
            .collect();
        let name = group["name"].as_str().unwrap();
        assert!(graph.insert(name, children).is_none());
    }
    assert!(expanded > 0);
    let mut done = HashSet::new();
    for name in graph.keys() {
        check_group(name, &graph, &mut HashSet::new(), &mut done);
    }
    assert_eq!(done.len(), groups.len());
    Ok(())
}

#[test]
fn xray_and_v2ray_outbounds_roundtrip_encoded_fields_networks_and_ipv6() -> Result<()> {
    let document = json!({"outbounds":[
        {"protocol":"freedom","tag":"direct"},
        {"protocol":"vmess","tag":"网络 1","settings":{"vnext":[{
            "address":"edge.example","port":443,"users":[{"id":"uuid","alterId":7,"security":"auto"}]
        }]},"streamSettings":{"network":"ws","security":"tls","wsSettings":{"path":"/line 1"}}},
        {"protocol":"vless","tag":"via reality","settings":{"vnext":[{
            "address":"2001:db8::44","port":8443,"users":[{"id":"id","flow":"xtls-rprx-vision"}]
        }]},"streamSettings":{"security":"reality","network":"tcp","realitySettings":{
            "publicKey":"key","shortId":"ff","serverName":"sni.example"}}},
        {"protocol":"trojan","tag":"private","settings":{"servers":[{
            "address":"2001:db8::1","port":443,"password":"a#b@c/%"
        }]},"streamSettings":{"network":"grpc","tlsSettings":{"serverName":"tls.example"}}},
        {"protocol":"shadowsocks","settings":{"servers":[{
            "address":"edge.example","method":"aes-256-gcm","password":"p+ss","port":2345
        }]}},
        {"protocol":"vmess"},{"protocol":"trojan","settings":{}},{"tag":"missing"}
    ]});
    let links = outbound_urls(&document);
    assert_eq!(links.len(), 4);
    let payload: Value =
        serde_json::from_slice(&STANDARD.decode(links[0].strip_prefix("vmess://").unwrap())?)?;
    assert_eq!(payload["net"], "ws");
    assert_eq!(payload["ps"], "网络 1");
    assert_eq!(payload["aid"], "7");
    assert_eq!(payload["path"], "/line 1");
    let parsed: Vec<_> = links.iter().map(|s| parse_uri(s).unwrap()).collect();
    assert_eq!(parsed[0]["ws-opts"]["path"], "/line 1");
    assert_eq!(parsed[1]["server"], "2001:db8::44");
    assert_eq!(parsed[1]["flow"], "xtls-rprx-vision");
    assert_eq!(parsed[1]["reality-opts"]["public-key"], "key");
    assert_eq!(parsed[1]["reality-opts"]["short-id"], "ff");
    assert_eq!(parsed[2]["password"], "a#b@c/%");
    assert_eq!(parsed[2]["sni"], "tls.example");
    assert_eq!(parsed[3]["cipher"], "aes-256-gcm");
    assert_eq!(parsed[3]["password"], "p+ss");
    Ok(())
}
