use miobridge_core::{
    StateStore,
    external::{ExternalSources, Fetcher, Prober, probe::Outcome},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const LINK: &str = "trojan://pass@one.example:443#example";
const KEY: &str = "external-subscriptions/sources.json";

fn serve(state: StateStore, content: Arc<Mutex<Option<String>>>) -> ExternalSources {
    let fetch: Fetcher = Arc::new(move |url| {
        let input = content.lock().unwrap().clone();
        Box::pin(async move { input.ok_or_else(|| anyhow::anyhow!("timeout for {url}")) })
    });
    ExternalSources::with_adapters(
        state,
        fetch,
        Arc::new(|_| Box::pin(async { Outcome::Reachable })),
    )
}
fn subscription() -> Value {
    json!({"name":"Upstream","url":"https://user:secret@host.example/sub?token=secret"})
}

#[tokio::test]
async fn only_a_publication_can_establish_or_replace_offline_cache() {
    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::local(dir.path());
    let reply = Arc::new(Mutex::new(Some(LINK.to_string())));
    let open = || serve(state.clone(), reply.clone());
    let source = open().create(&subscription()).await.unwrap();
    assert_eq!(source["maskedUrl"], "https://host.example/…");
    let first = open().collect().await.unwrap();
    assert_eq!(first.sources.len(), 1);
    assert!(first.summaries[0]["lastSuccessAt"].is_null());
    *reply.lock().unwrap() = None;
    assert!(open().collect().await.unwrap().sources.is_empty());
    open()
        .begin_publish(&Default::default(), &first.reads)
        .await
        .unwrap()
        .accept(&first.reads, None, false)
        .await
        .unwrap();
    let cached = open().collect().await.unwrap();
    assert_eq!(cached.sources[0].url, LINK);
    assert_eq!(cached.summaries[0]["status"], "cached");
    assert!(!json!(cached.summaries).to_string().contains("secret"));
    assert!(!cached.errors.join(" ").contains("secret"));
    *reply.lock().unwrap() =
        Some("proxies: [{type: http, name: native, server: a.example, port: 8080}]".into());
    let native = open().collect().await.unwrap();
    assert_eq!(native.sources[0].as_proxy().unwrap()["name"], "native");
    drop(
        open()
            .begin_publish(&Default::default(), &native.reads)
            .await
            .unwrap(),
    );
    *reply.lock().unwrap() = None;
    assert_eq!(open().collect().await.unwrap().sources[0].url, LINK);
    open()
        .begin_publish(&Default::default(), &native.reads)
        .await
        .unwrap()
        .accept(&native.reads, None, false)
        .await
        .unwrap();
    let cached_native = open().collect().await.unwrap();
    assert!(cached_native.sources[0].url.is_empty());
    assert_eq!(cached_native.sources[0].as_proxy().unwrap()["type"], "http");
    let id = source["id"].as_str().unwrap();
    open()
        .update(id, &json!({"url":"https://other.example/sub"}))
        .await
        .unwrap();
    assert!(
        open()
            .begin_publish(&Default::default(), &first.reads)
            .await
            .is_err()
    );
    assert!(open().collect().await.unwrap().sources.is_empty());
}

#[tokio::test]
async fn disabled_removed_and_replaced_feeds_supersede_inflight_reads() {
    for change in [
        Some(json!({"enabled":false})),
        None,
        Some(json!({"url":"https://replacement.example/feed"})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let gate = (started.clone(), release.clone());
        let fetch: Fetcher = Arc::new(move |_| {
            let (start, finish) = gate.clone();
            Box::pin(async move {
                start.notify_one();
                finish.notified().await;
                Ok(LINK.into())
            })
        });
        let svc = ExternalSources::with_adapters(
            StateStore::local(dir.path()),
            fetch,
            Arc::new(|_| Box::pin(async { Outcome::Reachable })),
        );
        let summary = svc.create(&subscription()).await.unwrap();
        let id = summary["id"].as_str().unwrap().to_owned();
        let pending = tokio::spawn({
            let sut = svc.clone();
            let id = id.clone();
            async move { sut.refresh(&id).await }
        });
        started.notified().await;
        assert_eq!(
            svc.list().await.unwrap()[0]["refreshProgress"]["phase"],
            "fetching"
        );
        if let Some(edit) = change {
            svc.update(&id, &edit).await.unwrap();
        } else {
            svc.remove(&id).await.unwrap();
        }
        release.notify_one();
        assert!(
            pending
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("已变更")
        );
        assert!(svc.catalog().await.unwrap().sources.is_empty());
        assert!(
            svc.list()
                .await
                .unwrap()
                .iter()
                .all(|s| s.get("refreshProgress").is_none())
        );
    }
}

#[tokio::test]
async fn partial_refresh_does_not_destroy_catalog_and_successful_refresh_rebinds_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::local(dir.path());
    let reply = Arc::new(Mutex::new(Some(LINK.into())));
    let svc = serve(state.clone(), reply.clone());
    let src = svc.create(&subscription()).await.unwrap();
    let id = src["id"].as_str().unwrap();
    let first = svc.refresh(id).await.unwrap().unwrap();
    let line = first["lines"][0]["id"].clone();
    assert_eq!(first["lines"][0]["health"], "reachable");
    let snapshot = svc.collect().await.unwrap();
    svc.begin_publish(&Default::default(), &snapshot.reads)
        .await
        .unwrap()
        .accept(&snapshot.reads, None, false)
        .await
        .unwrap();
    let accepted = state.read::<Value>(KEY).await.unwrap().unwrap()[0]["acceptedAt"].clone();
    *reply.lock().unwrap() = Some(format!("{LINK}\nnot-a-link"));
    let partial = svc.refresh(id).await.unwrap().unwrap();
    assert_eq!(partial["source"]["status"], "failed");
    assert_eq!(partial["lines"][0]["id"], line);
    *reply.lock().unwrap() = Some(LINK.replace("pass", "updated"));
    let next = svc.refresh(id).await.unwrap().unwrap();
    assert_eq!(next["lines"][0]["id"], line);
    assert!(
        svc.begin_publish(&Default::default(), &snapshot.reads)
            .await
            .is_err()
    );
    *reply.lock().unwrap() = None;
    assert_eq!(
        svc.collect().await.unwrap().sources[0].url,
        LINK.replace("pass", "updated")
    );
    assert_eq!(
        state.read::<Value>(KEY).await.unwrap().unwrap()[0]["acceptedAt"],
        accepted
    );
    svc.remove(id).await.unwrap();
    assert!(
        svc.catalog()
            .await
            .unwrap()
            .removed
            .contains(line.as_str().unwrap())
    );
    let stored = state.get(KEY).await.unwrap().unwrap();
    assert!(!stored.contains("secret"));
    assert!(!stored.contains("one.example"));
}

#[tokio::test]
async fn paste_validates_all_lines_and_refresh_reports_bounded_progress() {
    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::local(dir.path());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gate = (started.clone(), release.clone());
    let probe: Prober = Arc::new(move |proxy| {
        let (begin, end) = gate.clone();
        Box::pin(async move {
            if proxy["server"] == "one.example" {
                begin.notify_one();
                end.notified().await;
                Outcome::Reachable
            } else {
                Outcome::Untested("unsupported-config")
            }
        })
    });
    let svc =
        ExternalSources::with_adapters(state, Arc::new(|_| panic!("unexpected URL fetch")), probe);
    assert!(
        svc.create(&json!({"name":"Bad","kind":"paste","content":format!("{LINK}\ninvalid")}))
            .await
            .is_err()
    );
    let src = svc
        .create(&json!({"name":"Pasted","kind":"paste","content":format!("{LINK}\n{}",LINK.replace("one.","two."))}))
        .await
        .unwrap();
    assert_eq!(src["nodeCount"], 2);
    let id = src["id"].as_str().unwrap().to_owned();
    let task = tokio::spawn({
        let svc = svc.clone();
        async move { svc.refresh(&id).await }
    });
    started.notified().await;
    let list = svc.list().await.unwrap();
    assert_eq!(list[0]["refreshProgress"]["phase"], "probing");
    assert_eq!(list[0]["refreshProgress"]["total"], 2);
    assert!(!list[0].to_string().contains("pass"));
    release.notify_one();
    let refreshed = task.await.unwrap().unwrap().unwrap();
    assert_eq!(
        refreshed["lines"][1]["untestedReason"],
        "unsupported-config"
    );
    assert!(refreshed["lines"][1]["checkedAt"].is_null());
    assert!(
        svc.list().await.unwrap()[0]
            .get("refreshProgress")
            .is_none()
    );
}
