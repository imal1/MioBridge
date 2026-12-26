//! Exercise the production HTTP adapter against a loopback receiver. The
//! history is public to administrators, so it must contain metadata only.
use anyhow::Result;
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    routing::post,
};
use miobridge_core::{
    Config, RuntimePaths, StateStore, notifications::Webhook, runtime::atomic_write,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Default)]
struct Receiver {
    bodies: Vec<Value>,
    responses: VecDeque<StatusCode>,
    redirects: usize,
}
type Shared = Arc<Mutex<Receiver>>;

async fn receive(
    State(state): State<Shared>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let mut data = state.lock().unwrap();
    data.bodies.push(body);
    let status = data.responses.pop_front().unwrap_or(StatusCode::OK);
    (
        status,
        [(header::LOCATION, "/redirected")],
        "sensitive reply",
    )
}
async fn redirected(State(state): State<Shared>) {
    state.lock().unwrap().redirects += 1;
}

struct Fixture {
    _dir: TempDir,
    service: Webhook,
    endpoint: String,
    state: Shared,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new(responses: &[StatusCode]) -> Result<Self> {
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/hook?access_token=private", socket.local_addr()?);
        let state = Arc::new(Mutex::new(Receiver {
            responses: responses.iter().copied().collect(),
            ..Default::default()
        }));
        let app = Router::new()
            .route("/hook", post(receive))
            .route("/redirected", post(redirected).get(redirected))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let dir = tempfile::tempdir()?;
        let paths = RuntimePaths::new(dir.path());
        let service = Webhook::new(
            Config::new(paths),
            StateStore::local(dir.path().join("data")),
        );
        Ok(Self {
            _dir: dir,
            service,
            endpoint,
            state,
            server,
        })
    }
    fn configure(&self, enabled: bool, template: &str, url: &str) -> Result<()> {
        let doc = json!({"notifications":{"webhook":{
            "enabled": enabled, "url": url, "template": template,
            "events": ["node.offline"], "target": "-1000123"
        }}});
        atomic_write(
            &self.service.config.paths.config,
            serde_yaml_ng::to_string(&doc)?,
        )
    }
    async fn deliver(&self, template: &str) -> Result<(Value, Value)> {
        self.configure(true, template, &self.endpoint)?;
        let record = self
            .service
            .send("node.offline", "secret content")
            .await?
            .unwrap();
        let key = format!("notifications/{}.json", record["id"].as_str().unwrap());
        let persisted = self.service.state.read::<Value>(&key).await?.unwrap();
        assert_eq!(persisted, record);
        for private in [
            "secret content",
            "access_token",
            "private",
            "sensitive reply",
            "-1000123",
        ] {
            assert!(!persisted.to_string().contains(private));
        }
        let payload = self.state.lock().unwrap().bodies.last().unwrap().clone();
        Ok((record, payload))
    }
}

#[tokio::test]
async fn provider_formats_and_history_have_separate_contracts() -> Result<()> {
    let fixture = Fixture::new(&[]).await?;
    let text = "[MioBridge] node.offline: secret content";
    for (template, expected) in [
        ("telegram", json!({"chat_id":"-1000123", "text": text})),
        ("bark", json!({"title":"MioBridge", "body": text})),
        ("wechat", json!({"msgtype":"text","text":{"content": text}})),
    ] {
        let (record, payload) = fixture.deliver(template).await?;
        assert_eq!(record["ok"], true);
        assert_eq!(record["attempts"], 1);
        assert_eq!(payload, expected);
    }
    let (record, payload) = fixture.deliver("generic").await?;
    assert_eq!(
        payload,
        json!({
            "event":"node.offline","message":"secret content","timestamp":record["timestamp"]
        })
    );
    assert_eq!(fixture.service.state.keys("notifications/").await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn event_filters_disable_network_and_history_but_allow_explicit_test() -> Result<()> {
    let fixture = Fixture::new(&[]).await?;
    let service = &fixture.service;
    assert!(service.send("test", "msg").await?.is_none());
    fixture.configure(false, "generic", &fixture.endpoint)?;
    assert!(service.send("test", "msg").await?.is_none());
    fixture.configure(true, "generic", &fixture.endpoint)?;
    assert!(service.send("node.recovered", "msg").await?.is_none());
    assert!(service.state.keys("notifications/").await?.is_empty());
    assert!(fixture.state.lock().unwrap().bodies.is_empty());
    let record = service.send("test", "msg").await?.unwrap();
    assert_eq!(record["ok"], true);
    fixture.configure(true, "generic", "file:///tmp/invalid")?;
    assert!(service.send("test", "msg").await.is_err());
    assert_eq!(fixture.state.lock().unwrap().bodies.len(), 1);
    Ok(())
}

#[tokio::test]
async fn redirect_is_not_followed_and_retries_use_the_original_payload() -> Result<()> {
    let fixture = Fixture::new(&[StatusCode::TEMPORARY_REDIRECT, StatusCode::NO_CONTENT]).await?;
    let (record, _) = fixture.deliver("generic").await?;
    assert_eq!(record["ok"], true);
    assert_eq!(record["attempts"], 2);
    assert_eq!(record["statusCode"], 204);
    let data = fixture.state.lock().unwrap();
    assert_eq!(data.redirects, 0);
    assert_eq!(data.bodies.len(), 2);
    assert_eq!(data.bodies[0], data.bodies[1]);
    Ok(())
}

#[tokio::test]
async fn final_failure_is_saved_once_and_prunes_the_oldest_records() -> Result<()> {
    let fixture = Fixture::new(&[StatusCode::SERVICE_UNAVAILABLE; 4]).await?;
    let state = &fixture.service.state;
    for n in 0..101 {
        state
            .write(&format!("notifications/000-{n:03}.json"), &json!({"n":n}))
            .await?;
    }
    let (record, _) = fixture.deliver("generic").await?;
    assert_eq!(record["ok"], false);
    assert_eq!(record["attempts"], 4);
    assert_eq!(record["statusCode"], 503);
    assert_eq!(fixture.state.lock().unwrap().bodies.len(), 4);
    let keys = state.keys("notifications/").await?;
    assert_eq!(keys.len(), 100);
    assert!(!keys.iter().any(|k| k.ends_with("000-001.json")));
    assert!(keys.iter().any(|k| k.ends_with("000-002.json")));
    Ok(())
}
