use anyhow::{Context, Result};
use miobridge_core::{
    Config, MioBridgeCore, RuntimePaths, StateStore,
    artifacts::Progress,
    config::parse_document,
    conversion::Source,
    external::{ExternalSources, probe::Outcome},
    kernels::{Mihomo, Template},
    nodes::AgentClient,
    runtime::{atomic_write, atomic_write_mode},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};

const SYSTEM: &str = "# 用户自定义规则\ndns: {enable: true}\nproxy-groups:\n  - {name: Routes, type: select, proxies: [__MIOBRIDGE_NODES__]}\nrules: [\"MATCH,Routes\"]\n";
const FEED: &str = "trojan://one@first.example:443#Shared\ntrojan://two@second.example:443#Shared";
struct Fixture {
    core: MioBridgeCore,
    reply: Arc<Mutex<String>>,
    id: String,
    _dir: tempfile::TempDir,
}
impl Fixture {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path());
        atomic_write(&paths.template, SYSTEM)?;
        let state = StateStore::local(dir.path());
        let reply = Arc::new(Mutex::new(FEED.to_owned()));
        let source = reply.clone();
        let external = ExternalSources::with_adapters(
            state.clone(),
            Arc::new(move |_| {
                let copy = source.lock().unwrap().clone();
                Box::pin(async move { Ok(copy) })
            }),
            Arc::new(|v| {
                Box::pin(async move {
                    if v["server"] == "first.example" {
                        Outcome::Reachable
                    } else {
                        Outcome::Unreachable
                    }
                })
            }),
        );
        let id = external
            .create(&json!({"name":"Feed","url":"https://feed.example/sub?token=private-access"}))
            .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mihomo = Mihomo {
            candidates: vec![paths.bin.join("mihomo")],
            config: Config::new(paths),
        };
        let core = MioBridgeCore::with_services(state, AgentClient::new()?, external, mihomo);
        Ok(Self {
            core,
            reply,
            id,
            _dir: dir,
        })
    }
    fn published(&self) -> Result<Value> {
        parse_document(&fs::read_to_string(self.core.clash_path()?)?)
    }
    async fn refresh(&self, content: &str) -> Result<()> {
        *self.reply.lock().unwrap() = content.to_owned();
        self.core
            .refresh_external(&self.id)
            .await?
            .context("source missing")?;
        Ok(())
    }
}

#[tokio::test]
async fn preview_and_save_do_not_expose_credentials_or_modify_unmanaged_fields() -> Result<()> {
    let f = Fixture::new().await?;
    let core = &f.core;
    let path = core.config.paths.base.join("template.user.yaml");
    let managed = Source {
        node_id: "local".into(),
        kernel: "sing-box".into(),
        url: "trojan://private-password@proxy.example:443#Pin".into(),
        ..Default::default()
    };
    let editor = core.editor();
    let view = editor
        .edit(std::slice::from_ref(&managed), None, false)
        .await?;
    assert_eq!(view["origin"], "default");
    assert_eq!(view["lines"][0]["name"], "Pin");
    assert!(!path.exists());
    atomic_write(
        &path,
        SYSTEM.replace("dns: {enable: true}", "secret: keep-only-on-server"),
    )?;
    let mut input = view["draft"].clone();
    input["rules"] = json!(["DOMAIN,example.org,DIRECT"]);
    let preview = editor
        .edit(std::slice::from_ref(&managed), Some(input.clone()), false)
        .await?;
    assert!(!preview.to_string().contains("private-password"));
    assert!(!preview.to_string().contains("keep-only-on-server"));
    assert!(!fs::read_to_string(&path)?.contains("DOMAIN,example.org"));
    editor.edit(&[managed], Some(input), true).await?;
    let doc = parse_document(&fs::read_to_string(&path)?)?;
    assert_eq!(doc["secret"], "keep-only-on-server");
    assert_eq!(
        doc["rules"],
        json!(["DOMAIN,example.org,DIRECT", "MATCH,Routes"])
    );
    assert_eq!(fs::read_to_string(&core.config.paths.template)?, SYSTEM);
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[tokio::test]
async fn selection_renames_dormancy_and_intentional_empty_publish() -> Result<()> {
    let f = Fixture::new().await?;
    let core = &f.core;
    let first = core.preflight().await?;
    assert_eq!(first.nodes_estimated, 2);
    let response = json!(first).to_string();
    assert!(!response.contains("private-access") && !response.contains("trojan://"));
    f.refresh(FEED).await?;
    assert_eq!(core.preflight().await?.nodes_estimated, 1);
    core.update_subscription(None, None).await?;
    assert_eq!(f.published()?["proxies"][0]["server"], "first.example");
    let view = core.edit_template(None, false).await?;
    let kept = &view["lines"][1];
    let mut draft = view["draft"].clone();
    draft["groups"] =
        json!([{"name":"Pinned","type":"select","enabled":true,"members":[kept["id"]]}]);
    draft["fallback"] = "Pinned".into();
    draft["overrides"][kept["id"].as_str().unwrap()] = true.into();
    draft["overrides"][view["lines"][0]["id"].as_str().unwrap()] = false.into();
    core.edit_template(Some(draft), true).await?;
    core.update_subscription(None, None).await?;
    let doc = f.published()?;
    assert_eq!(doc["proxies"][0]["password"], "two");
    assert_eq!(doc["proxy-groups"][0]["proxies"][0], kept["name"]);
    assert!(doc.get("x-miobridge-lines").is_none());
    let temporary = parse_document(
        &core
            .mihomo
            .convert("trojan://other@third.example:443#Third")
            .await?,
    )?;
    assert_eq!(temporary["proxy-groups"][0]["proxies"], json!(["Third"]));
    f.refresh("trojan://rotated@second.example:443#Renamed")
        .await?;
    assert_eq!(
        core.edit_template(None, false).await?["lines"][0]["id"],
        kept["id"]
    );
    core.update_subscription(None, None).await?;
    assert_eq!(
        f.published()?["proxy-groups"][0]["proxies"],
        json!(["Renamed"])
    );
    core.update_external(&f.id, &json!({"enabled":false}))
        .await?;
    let dormant = core.edit_template(None, false).await?;
    core.edit_template(Some(dormant["draft"].clone()), true)
        .await?;
    core.update_external(&f.id, &json!({"enabled":true}))
        .await?;
    assert_eq!(
        core.edit_template(None, false).await?["draft"]["groups"][0]["members"][0],
        kept["id"]
    );
    f.refresh("proxies: []").await?;
    let user = core.config.paths.base.join("template.user.yaml");
    assert!(!fs::read_to_string(&user)?.contains(kept["id"].as_str().unwrap()));
    let empty = core.preflight().await?;
    assert!(empty.ready);
    assert_eq!(empty.nodes_estimated, 0);
    core.update_subscription(Some(empty.snapshot), None).await?;
    let output = f.published()?;
    let group = &output["proxy-groups"][0];
    assert_eq!(group["proxies"], json!([]));
    assert_eq!(group["include-all-proxies"], true);
    assert_eq!(group["filter"], "a^");
    assert!(!fs::read_to_string(&user)?.contains("include-all-proxies"));
    Ok(())
}

#[tokio::test]
async fn rejection_or_revision_race_keeps_last_good_file_and_metadata() -> Result<()> {
    let f = Fixture::new().await?;
    let core = &f.core;
    let steps = Arc::new(Mutex::new(vec![]));
    let history = steps.clone();
    let reporter: Progress = Arc::new(move |step| {
        history.lock().unwrap().push(step);
        Box::pin(async { Ok(()) })
    });
    let result = core.update_subscription(None, Some(reporter)).await?;
    assert_eq!(
        *steps.lock().unwrap(),
        ["collect", "convert", "validate", "publish", "backup"]
    );
    let path = core.clash_path()?;
    let original = fs::read_to_string(&path)?;
    assert!(original.contains("# 用户自定义规则"));
    assert_eq!(
        original,
        fs::read_to_string(result["backupCreated"].as_str().unwrap())?
    );
    let meta = core.state.get("artifact-state/sources.json").await?;
    let bin = core.config.paths.bin.join("mihomo");
    atomic_write_mode(
        &bin,
        "#!/bin/sh\n[ \"$1\" = -v ] && exit 0\necho sensitive-error >&2\nexit 1\n",
        0o700,
    )?;
    *f.reply.lock().unwrap() = "trojan://changed@third.example:443#Changed".to_owned();
    let error = core
        .update_subscription(None, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("保留现有产物") && !error.contains("sensitive-error"));
    assert_eq!(fs::read_to_string(&path)?, original);
    fs::remove_file(bin)?;
    let id = f.id.clone();
    let external = core.external.clone();
    let change: Progress = Arc::new(move |step| {
        let (external, id) = (external.clone(), id.clone());
        Box::pin(async move {
            if step == "publish" {
                external
                    .update(&id, &json!({"url":"https://new.example/sub"}))
                    .await?;
            }
            Ok(())
        })
    });
    assert!(core.update_subscription(None, Some(change)).await.is_err());
    assert_eq!(fs::read_to_string(&path)?, original);
    assert_eq!(core.state.get("artifact-state/sources.json").await?, meta);
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn duplicate_names_must_not_steal_the_target_of_a_dialer() -> Result<()> {
    let template = Template::parse(SYSTEM.to_owned())?;
    let a = json!({"name":"Hop","type":"socks5","server":"one.example","port":1080});
    let b = json!({"name":"Hop","type":"socks5","server":"two.example","port":1080});
    let c = json!({"name":"Hop 2","type":"socks5","server":"target.example","port":1080});
    let d = json!({"name":"Exit","type":"socks5","server":"exit.example","port":1080,"dialer-proxy":"Hop 2"});
    let output = parse_document(
        &template
            .clone()
            .generate(vec![a.clone(), b.clone(), c, d])?,
    )?;
    assert_eq!(output["proxies"][1]["name"], "Hop 3");
    assert!(
        template
            .generate(vec![a, b, json!({"name":"Exit","dialer-proxy":"Hop"})])
            .is_err()
    );
    Ok(())
}
#[tokio::test]
async fn status_and_rolling_history_use_only_current_clash_file() -> Result<()> {
    use miobridge_protocol::{iso_time, now_ms};
    let f = Fixture::new().await?;
    let core = &f.core;
    assert_eq!(core.status().await?["clashExists"], false);
    core.update_subscription(None, None).await?;
    let sample = core.metrics().await?;
    assert_eq!(sample["proxies"], 2);
    assert_eq!(sample["artifacts"]["clash"]["exists"], true);
    let now = now_ms();
    let hour = 3600000;
    let old = now.div_euclid(hour) * hour - 24 * 10 * hour;
    let day = &iso_time(old)[..10];
    let mut lines = "not-json\n".to_string();
    for (n, number) in [0, 1, 2].iter().enumerate() {
        lines.push_str(&format!("{}\n",json!({"timestamp":iso_time(old+*number*1000),"proxies":n,"artifacts":{"clash":{"exists":true},"raw":{"exists":true}}})));
    }
    core.state
        .set(&format!("metrics/{day}.jsonl"), &lines)
        .await?;
    core.state.set("metrics/2020-01-01.jsonl", &lines).await?;
    core.record_metric(&sample).await?;
    let history = core.metric_history(0).await?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["proxies"], 2);
    assert!(history[0]["artifacts"].get("raw").is_none());
    assert!(core.state.get("metrics/2020-01-01.jsonl").await?.is_none());
    atomic_write(&core.clash_path()?, "proxies: [\n")?;
    assert!(core.status().await?.get("nodesCount").is_none());
    Ok(())
}
