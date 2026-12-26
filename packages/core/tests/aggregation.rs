use miobridge_core::{
    Config, RuntimePaths, StateStore,
    nodes::{AgentClient, AgentTransport, Aggregation, Node, NodeRepository},
    notifications::Webhook,
    proxy::NodeProxy,
};
use miobridge_protocol::{KERNELS, KernelStatus, now_ms};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

fn fixture(dir: &tempfile::TempDir, transport: AgentTransport) -> Aggregation {
    let state = StateStore::local(dir.path());
    let config = Config::new(RuntimePaths::new(dir.path()));
    Aggregation::new(
        NodeRepository::new(state.clone()),
        AgentClient::with_transport(transport).unwrap(),
        Webhook::new(config, state),
    )
}
fn node() -> Node {
    Node::parse(&json!({"id":"one","name":"before","location":"HK","host":"node.example","kernels":[{"type":"xray"}],
        "secret":"test","ssh":{"user":"user","authMethod":"password","credentialRef":"secret-ref","password":"pass"},
        "agent":{"deployed":false,"version":"","status":"not_deployed"},
        "proxy":{"server":"old.example","certVerify":"insecure"}})).unwrap()
}
fn urls() -> Value {
    let mut kernels = KERNELS.map(|kind| KernelStatus::unavailable(kind, None));
    kernels[0].detected = true;
    kernels[1].detected = true;
    kernels[1].monitored = true;
    kernels[1].accessible = true;
    kernels[1].nodes_count = 1;
    json!({"data":{"kernels":kernels,"sources":[{"kernel":"xray","url":"trojan://pass@site.example:443"}]}})
}
const TIMEOUT: Duration = Duration::from_secs(2);

#[tokio::test]
async fn inflight_memory_and_offline_snapshots_bind_the_callers_profile() {
    let dir = tempfile::tempdir().unwrap();
    let started = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = (started.clone(), resume.clone(), calls.clone());
    let svc = fixture(
        &dir,
        Arc::new(move |_, path| {
            assert_eq!(path, "/api/urls");
            let (start, end, counter) = gate.clone();
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                start.notify_one();
                end.notified().await;
                Ok(urls())
            })
        }),
    );
    let first = node();
    svc.repository.add(first.clone()).await.unwrap();
    let task = tokio::spawn({
        let svc = svc.clone();
        async move { svc.collect_node(&first, true, TIMEOUT).await }
    });
    started.notified().await;
    let second = svc
        .repository
        .update("one", |node| {
            node.name = "after".into();
            node.location = "SG".into();
            node.proxy = NodeProxy::parse(&json!({"server":"new.example","certVerify":"strict"}))?;
            Ok(())
        })
        .await
        .unwrap();
    let pending = svc.collect_node(&second, true, TIMEOUT);
    let (current, ()) = tokio::join!(pending, async {
        tokio::task::yield_now().await;
        resume.notify_one();
    });
    let before = task.await.unwrap();
    assert_eq!(before.sources[0].location, "HK");
    assert_eq!(current.sources[0].location, "SG");
    assert_eq!(
        current.sources[0].proxy.as_ref().unwrap().server.as_deref(),
        Some("new.example")
    );
    let mut third = second.clone();
    third.proxy = None;
    assert!(
        svc.collect_node(&third, false, TIMEOUT).await.sources[0]
            .proxy
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let raw = svc
        .repository
        .0
        .get("node-sources/one.json")
        .await
        .unwrap()
        .unwrap();
    assert!(!raw.contains("old.example") && !raw.contains("new.example"));
    let offline = fixture(
        &dir,
        Arc::new(|_, _| Box::pin(async { anyhow::bail!("offline") })),
    );
    let cached = offline.collect().await.unwrap();
    assert_eq!(cached.sources[0].node_name.as_deref(), Some("after"));
    assert_eq!(
        cached.sources[0]
            .proxy
            .as_ref()
            .unwrap()
            .cert_verify
            .as_deref(),
        Some("strict")
    );
    assert!(cached.errors.iter().any(|s| s.contains("使用")));
    assert_eq!(offline.cached_sources().await.unwrap()[0].location, "SG");
    let mut stale: Value = serde_json::from_str(&raw).unwrap();
    stale["collectedAt"] = json!(now_ms() - 73 * 3600 * 1000);
    svc.repository
        .0
        .write("node-sources/one.json", &stale)
        .await
        .unwrap();
    assert!(offline.collect().await.unwrap().sources.is_empty());
    assert!(offline.cached_sources().await.unwrap().is_empty());
}

#[tokio::test]
async fn heartbeat_escalation_interrupted_recovery_and_history_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let failed = Arc::new(AtomicBool::new(false));
    let control = failed.clone();
    let transport: AgentTransport = Arc::new(move |_, path| {
        let fail = control.load(Ordering::SeqCst);
        Box::pin(async move {
            match path.as_str() {
                "/api/urls" => Ok(urls()),
                "/health" if fail => anyhow::bail!("refused"),
                "/health" => Ok(json!({"status":"healthy","version":"2.1.6","uptime":60})),
                _ => panic!("unexpected path"),
            }
        })
    });
    let svc = fixture(&dir, transport.clone());
    svc.repository.add(node()).await.unwrap();
    let observed = svc.status(false).await.unwrap();
    assert_eq!(observed["totalProxies"], 1);
    assert_eq!(
        observed["nodes"][0]["adoptableKernels"],
        json!(["sing-box"])
    );
    assert_eq!(observed["nodes"][0]["version"], "2.1.6");
    assert_eq!(
        svc.repository.find("one").await.unwrap().agent["status"],
        "running"
    );
    assert!(!observed.to_string().contains("secret-ref"));
    failed.store(true, Ordering::SeqCst);
    for health in [
        "fluctuating",
        "fluctuating",
        "abnormal",
        "abnormal",
        "offline",
    ] {
        let record = &svc.status(true).await.unwrap()["nodes"][0];
        assert_eq!(record["health"], health);
        assert_eq!(record["online"], health != "offline");
        assert_eq!(record["uptime"], 60);
    }
    failed.store(false, Ordering::SeqCst);
    assert_eq!(
        svc.status(true).await.unwrap()["nodes"][0]["health"],
        "offline"
    );
    failed.store(true, Ordering::SeqCst);
    assert_eq!(
        svc.status(true).await.unwrap()["nodes"][0]["health"],
        "offline"
    );
    failed.store(false, Ordering::SeqCst);
    assert_eq!(
        svc.status(true).await.unwrap()["nodes"][0]["health"],
        "offline"
    );
    let recovered = svc.status(true).await.unwrap();
    assert_eq!(recovered["nodes"][0]["health"], "online");
    assert!(recovered["nodes"][0].get("error").is_none());
    let restarted = fixture(&dir, transport).status(false).await.unwrap();
    assert_eq!(restarted["nodes"][0]["lastError"], "连接失败: refused");
    assert_eq!(
        restarted["nodes"][0]["lastErrorAt"],
        recovered["nodes"][0]["lastErrorAt"]
    );
}

#[tokio::test]
async fn cold_status_requests_coalesce_and_health_is_independent_of_collection_failure() {
    let d = tempfile::tempdir().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    let service = fixture(
        &d,
        Arc::new(move |_, path| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if path == "/health" {
                    Ok(json!({"status":"healthy","version":"2.1.6"}))
                } else {
                    anyhow::bail!("unavailable")
                }
            })
        }),
    );
    service.repository.add(node()).await.unwrap();
    let (a, b, c) = tokio::join!(
        service.status(false),
        service.status(false),
        service.status(false)
    );
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(a, c.unwrap());
    assert_eq!(a["onlineNodes"], 1);
    assert_eq!(a["totalProxies"], 0);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert_eq!(service.status(false).await.unwrap(), a);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn unchanged_sources_rebind_profiles_and_invalid_validators_do_not_bypass_checks() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::local(dir.path());
    let svc = Aggregation::new(
        NodeRepository::new(state.clone()),
        AgentClient::new().unwrap(),
        Webhook::new(Config::new(RuntimePaths::new(dir.path())), state),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut profile = node();
    profile.host = "127.0.0.1".into();
    profile.port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for (index, (expected, status, tag)) in [
            (false, "200 OK", "W/\"old\""),
            (false, "200 OK", "W/\"one\""),
            (true, "304 Not Modified", "W/\"one\""),
            (true, "304 Not Modified", "W/\"invalid\""),
            (false, "200 OK", ""),
            (false, "304 Not Modified", "W/\"one\""),
        ]
        .into_iter()
        .enumerate()
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = vec![];
            let mut chunk = [0; 2048];
            while !bytes.ends_with(b"\r\n\r\n") {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&chunk[..n]);
            }
            let headers = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
            assert_eq!(headers.contains("if-none-match: w/\"one\""), expected);
            let body = if status.starts_with("200") {
                let mut reply = urls();
                if index == 0 {
                    reply["data"]["collectedAt"] =
                        miobridge_protocol::iso_time(now_ms() - 420_000).into();
                }
                reply.to_string()
            } else {
                String::new()
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nETag: {tag}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let old = svc.collect_node(&profile, true, TIMEOUT).await;
    assert!(old.errors.is_empty());
    let a = svc.collect_node(&profile, true, TIMEOUT).await;
    assert!(a.errors.is_empty());
    assert!(a.collected_at > old.collected_at);
    profile.name = "updated".into();
    profile.location = "JP".into();
    profile.proxy = None;
    let b = svc.collect_node(&profile, true, TIMEOUT).await;
    assert!(!b.cached && b.errors.is_empty());
    assert_eq!(b.sources[0].node_name.as_deref(), Some("updated"));
    assert_eq!(b.sources[0].location, "JP");
    assert!(b.sources[0].proxy.is_none());
    for invalid in [true, false, true] {
        let next = svc.collect_node(&profile, true, TIMEOUT).await;
        assert_eq!(next.cached, invalid);
        assert_eq!(next.errors.is_empty(), !invalid);
    }
    server.await.unwrap();
    let logs = std::fs::read_dir(RuntimePaths::new(dir.path()).logs)
        .unwrap()
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect::<String>();
    assert_eq!(logs.matches("服务器代理来源采集完成").count(), 3);
    assert_eq!(logs.matches("服务器代理来源采集失败").count(), 2);
    assert!(!logs.contains("trojan://"));
}
#[test]
fn source_decoder_accepts_bare_and_wrapped_replies_but_rejects_null_and_unknown_fields() {
    use miobridge_core::nodes::validate_sources;
    let wrapped = urls();
    let bare = wrapped["data"].clone();
    let a = validate_sources(wrapped.clone()).unwrap();
    let b = validate_sources(bare.clone()).unwrap();
    assert_eq!(a.sources, b.sources);
    assert_eq!(a.kernels, b.kernels);
    let mut invalid = bare;
    invalid["data"] = Value::Null;
    assert!(validate_sources(invalid).is_err());
    let mut invalid = wrapped;
    invalid["data"]["sources"][0]["proxy"] = json!({"server":"other.example"});
    assert!(validate_sources(invalid).is_err());
}

#[tokio::test]
async fn legacy_snapshots_ignore_saved_profiles_and_filter_before_counting_unique_urls()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let service = fixture(
        &dir,
        Arc::new(|_, _| Box::pin(async { anyhow::bail!("offline") })),
    );
    for id in ["one", "two"] {
        let mut current = node();
        current.id = id.into();
        current.name = format!("new {id}");
        current.host = format!("{id}.example");
        current.location = "current".into();
        current.proxy = None;
        service.repository.add(current).await?;
        let old = json!({
            "errors": [], "agentVersion": "2.1.6", "collectedAt":now_ms(),
            "sources":[
                {"kernel":"xray","nodeId":id,"url":"trojan://p@shared.example:443",
                 "nodeName":"saved","location":"old","proxy":{"server":"outdated.example"}},
                {"kernel":"xray","nodeId":id,"url":format!("trojan://p@{id}.example:443")},
                {"kernel":"sing-box","nodeId":id,"url":"trojan://p@unmonitored.example:443"},
                {"kernel":"external","nodeId":id,"url":"trojan://p@external.example:443"}
            ]
        });
        service
            .repository
            .0
            .write(&format!("node-sources/{id}.json"), &old)
            .await?;
    }
    let report = service.status(true).await?;
    assert_eq!(report["totalNodes"], 2);
    assert_eq!(report["onlineNodes"], 2);
    assert_eq!(report["nodes"][0]["health"], "fluctuating");
    assert_eq!(report["totalProxies"], 3);
    for attempt in 2..=5 {
        let report = service.status(true).await?;
        assert_eq!(report["onlineNodes"], if attempt < 5 { 2 } else { 0 });
        assert_eq!(report["totalProxies"], 3);
    }
    let sources = service.cached_sources().await?;
    assert_eq!(sources.len(), 4);
    for source in sources {
        assert_eq!(source.location, "current");
        assert_eq!(source.node_name.unwrap(), format!("new {}", source.node_id));
        assert!(source.proxy.is_none());
        assert_eq!(source.kernel, "xray");
    }
    Ok(())
}
