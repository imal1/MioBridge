//! The dashboard reads a summary. Subscription tasks consume an owned revision.
//! Neither interface may hide a validation error, change ordering or skip the
//! Agent just because an earlier response was reusable.
use anyhow::Result;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore, config::DEFAULT_TEMPLATE, nodes::Node,
    proxy::NodeProxy, runtime::atomic_write,
};
use miobridge_protocol::{KERNELS, KernelStatus, iso_now};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, task::JoinHandle};

const A: &str = "trojan://password@a.example:443#link";
const B: &str = "trojan://password@b.example:443#link";

#[derive(Default)]
struct Feed {
    revision: usize,
    requests: usize,
    validated: usize,
    unavailable: bool,
    urls: Vec<String>,
}

async fn urls(State(feed): State<Arc<Mutex<Feed>>>, headers: HeaderMap) -> Response {
    let mut feed = feed.lock().unwrap();
    feed.requests += 1;
    if feed.unavailable {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let tag = format!("W/\"revision-{}\"", feed.revision);
    if headers
        .get("if-none-match")
        .is_some_and(|v| v == tag.as_str())
    {
        feed.validated += 1;
        return (StatusCode::NOT_MODIFIED, [("etag", tag)]).into_response();
    }
    let mut kernels = KERNELS.map(|kind| KernelStatus::unavailable(kind, None));
    kernels[0].monitored = true;
    kernels[0].accessible = true;
    kernels[0].nodes_count = feed.urls.len();
    let links = feed
        .urls
        .iter()
        .map(|link| json!({"kernel":"sing-box","url":link}))
        .collect::<Vec<_>>();
    let body =
        json!({"success":true,"data":{"sources":links,"kernels":kernels,"collectedAt":iso_now()}});
    ([("etag", tag)], Json(body)).into_response()
}

struct Fixture {
    core: MioBridgeCore,
    feed: Arc<Mutex<Feed>>,
    server: JoinHandle<()>,
    _root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn start() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let paths = RuntimePaths::new(root.path());
        atomic_write(&paths.template, DEFAULT_TEMPLATE)?;
        let core = MioBridgeCore::new(paths, StateStore::local(root.path()))?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let feed = Arc::new(Mutex::new(Feed::default()));
        let app = Router::new()
            .route("/api/urls", get(urls))
            .with_state(feed.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Node::parse(
            &json!({"id":"local","name":"Local","host":"127.0.0.1","port":port,
            "kernels":[{"type":"sing-box"}],"enabled":true,"location":"Tokyo"}),
        )?;
        core.repository.add(node).await?;
        Ok(Self {
            core,
            feed,
            server,
            _root: root,
        })
    }
    fn replace(&self, links: &[&str]) {
        let mut feed = self.feed.lock().unwrap();
        feed.revision += 1;
        feed.urls = links.iter().map(|s| s.to_string()).collect();
    }
    async fn compare(&self, total: usize, unique: usize, warning: bool) -> Result<()> {
        let preview = serde_json::to_value(self.core.preflight_report().await?)?;
        let full = self.core.preflight().await?;
        assert_eq!(preview, serde_json::to_value(&full)?);
        assert_eq!(preview["ready"], unique > 0, "{preview}");
        assert_eq!(preview["sourcesTotal"], total);
        assert_eq!(preview["sourcesSucceeded"], total);
        assert_eq!(preview["nodesEstimated"], unique);
        assert_eq!(!full.warnings.is_empty(), warning, "{preview}");
        assert!(!preview.to_string().contains("trojan://"));
        assert!(preview.get("snapshot").is_none());
        Ok(())
    }
}
#[tokio::test]
async fn reads_revalidate_the_remote_reply_and_follow_profile_changes() -> Result<()> {
    let fixture = Fixture::start().await?;
    let core = &fixture.core;
    fixture.replace(&[A, B]);
    fixture.compare(2, 2, false).await?;
    fixture.compare(2, 2, false).await?;
    {
        let feed = fixture.feed.lock().unwrap();
        assert_eq!((feed.requests, feed.validated), (4, 3));
    }
    core.repository
        .update("local", |node| {
            node.proxy = NodeProxy::parse(&json!({"server":"shared.example"}))?;
            node.location = "Singapore".into();
            Ok(())
        })
        .await?;
    fixture.compare(2, 1, false).await?;
    let complete = core.preflight().await?;
    assert_eq!(complete.snapshot.candidates.len(), 2);
    for item in complete.snapshot.candidates {
        assert!(item.url.contains("shared.example"));
        assert_eq!(item.location, "Singapore");
    }
    core.repository
        .update("local", |node| {
            node.proxy = None;
            node.kernels.clear();
            Ok(())
        })
        .await?;
    fixture.compare(0, 0, false).await?;
    let before = fixture.feed.lock().unwrap().requests;
    core.repository
        .update("local", |node| {
            node.enabled = false;
            Ok(())
        })
        .await?;
    fixture.compare(0, 0, false).await?;
    assert_eq!(fixture.feed.lock().unwrap().requests, before);
    let cache = core.state.get("node-sources/local.json").await?.unwrap();
    assert!(
        !cache.contains("shared.example")
            && !cache.contains("Singapore")
            && !cache.contains("revision-")
    );
    Ok(())
}

#[tokio::test]
async fn changes_to_raw_urls_can_require_splitting_filtering_or_warning() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.replace(&[A, B]);
    fixture.compare(2, 2, false).await?;
    fixture.replace(&[A]);
    fixture.compare(1, 1, false).await?;
    let combined = format!("\u{1b}[33m{A}\u{1b}[0m\n {B}\n");
    fixture.replace(&[&combined]);
    fixture.compare(1, 2, false).await?;
    fixture.replace(&[A, "not an agent link"]);
    fixture.compare(2, 1, false).await?;
    fixture.replace(&[A, "trojan://private@127.0.0.1:443#loopback"]);
    fixture.compare(2, 1, true).await?;
    fixture.replace(&[]);
    fixture.compare(0, 0, false).await?;
    fixture.replace(&[A, B]);
    fixture.compare(2, 2, false).await?;
    Ok(())
}

#[tokio::test]
async fn last_good_or_duplicate_replies_cannot_silently_become_a_clean_preview() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.replace(&[A, B]);
    fixture.compare(2, 2, false).await?;
    fixture.feed.lock().unwrap().unavailable = true;
    fixture.compare(2, 2, true).await?;
    fixture.feed.lock().unwrap().unavailable = false;
    fixture.replace(&[A, A]);
    fixture.compare(2, 2, true).await?;
    fixture.replace(&[A]);
    fixture.compare(1, 1, false).await?;
    Ok(())
}

#[tokio::test]
async fn merging_two_agents_still_deduplicates_identical_urls_and_checks_templates() -> Result<()> {
    let fixture = Fixture::start().await?;
    fixture.replace(&[A, B]);
    fixture.compare(2, 2, false).await?;
    let core = &fixture.core;
    let file = core.config.paths.base.join("template.user.yaml");
    atomic_write(&file, "broken: [")?;
    assert!(core.preflight_report().await.is_err());
    assert!(core.preflight().await.is_err());
    atomic_write(&file, DEFAULT_TEMPLATE)?;
    fixture.compare(2, 2, false).await?;
    let mut second = core.repository.find("local").await?;
    second.id = "second".into();
    second.host = "localhost".into();
    second.location = "Osaka".into();
    core.repository.add(second).await?;
    fixture.compare(4, 2, false).await?;
    let snapshot = core.preflight().await?.snapshot;
    let locations: Vec<_> = snapshot
        .candidates
        .iter()
        .map(|item| item.location.as_str())
        .collect();
    assert_eq!(locations, ["Tokyo", "Tokyo", "Osaka", "Osaka"]);
    Ok(())
}
