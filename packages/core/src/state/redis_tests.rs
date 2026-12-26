//! The REST adapter is exercised over HTTP, including the exact wire types
//! for NX, TTL, null and integer responses, without inheriting operator secrets.
use super::*;
use crate::auth::AuthService;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use std::collections::{BTreeMap, VecDeque};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Default)]
struct Backend {
    records: BTreeMap<String, String>,
    calls: Vec<Value>,
    failures: VecDeque<(StatusCode, Value)>,
    before_compare: Option<String>,
}
type Shared = Arc<Mutex<Backend>>;

fn eval(command: &Value, backend: &mut Backend) -> Value {
    let action = command[1].as_str().unwrap();
    assert_eq!(command[2], 1);
    let key = command[3].as_str().unwrap();
    let expected = command[4].as_str().unwrap();
    if action.contains("'SET'")
        && let Some(unseen) = backend.before_compare.take()
    {
        backend.records.insert(key.to_owned(), unseen);
    }
    if backend.records.get(key).map(String::as_str) != Some(expected) {
        return 0.into();
    }
    if action.contains("'del'") {
        backend.records.remove(key);
    } else if action.contains("'SET'") {
        backend
            .records
            .insert(key.into(), command[5].as_str().unwrap().into());
    } else {
        assert!(action.contains("'expire'") && action.contains("30"));
    }
    1.into()
}

async fn endpoint(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Json(command): Json<Value>,
) -> Response {
    if headers.get("authorization").and_then(|s| s.to_str().ok()) != Some("Bearer fixture-token") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut state = shared.lock().unwrap();
    state.calls.push(command.clone());
    if let Some((code, value)) = state.failures.pop_front() {
        return (code, Json(value)).into_response();
    }
    let key = command[1].as_str().unwrap();
    let result = match command[0].as_str().unwrap() {
        "GET" => json!(state.records.get(key)),
        "SET" => {
            if command[3] == "NX" && state.records.contains_key(key) {
                Value::Null
            } else {
                state
                    .records
                    .insert(key.into(), command[2].as_str().unwrap().into());
                "OK".into()
            }
        }
        "KEYS" => json!(state.records.keys().rev().collect::<Vec<_>>()),
        "DEL" => json!(u8::from(state.records.remove(key).is_some())),
        "EVAL" => eval(&command, &mut state),
        other => panic!("unexpected REST command: {other}"),
    };
    Json(json!({"result":result})).into_response()
}

struct Server {
    store: StateStore,
    backend: Shared,
    listener: JoinHandle<()>,
    _data: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.listener.abort();
    }
}
impl Server {
    async fn start() -> Self {
        let data = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/redis", listener.local_addr().unwrap());
        let backend = Shared::default();
        let router = Router::new()
            .route("/redis", post(endpoint))
            .with_state(backend.clone());
        let listener = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let store = StateStore {
            root: Arc::new(data.path().to_path_buf()),
            redis: Some(Arc::new(Redis {
                url,
                token: "fixture-token".into(),
                http: reqwest::Client::builder().no_proxy().build().unwrap(),
                releases: Mutex::default(),
            })),
        };
        Self {
            store,
            backend,
            listener,
            _data: data,
        }
    }

    fn record(&self, key: &str) -> Option<String> {
        self.backend.lock().unwrap().records.get(key).cloned()
    }

    fn put(&self, key: &str, value: &str) {
        self.backend
            .lock()
            .unwrap()
            .records
            .insert(key.to_owned(), value.to_owned());
    }

    fn calls(&self) -> Vec<Value> {
        self.backend.lock().unwrap().calls.clone()
    }

    fn failure(&self, status: StatusCode, value: Value) {
        self.backend
            .lock()
            .unwrap()
            .failures
            .push_back((status, value));
    }
}

#[tokio::test]
async fn redis_keys_roundtrip_as_opaque_strings_and_typed_state_without_local_copies() {
    let server = Server::start().await;
    let store = &server.store;
    assert!(store.is_remote());
    assert_eq!(store.get("sources/one").await.unwrap(), None);
    store
        .set_ttl("sources/one", "a\n中文", Some(60))
        .await
        .unwrap();
    store.set_ttl("sources/two", "", Some(0)).await.unwrap();
    assert_eq!(
        server.calls()[1],
        json!(["SET", "miobridge:sources/one", "a\n中文", "EX", 60])
    );
    assert_eq!(
        server.calls()[2],
        json!(["SET", "miobridge:sources/two", ""])
    );
    assert_eq!(
        store.get("sources/one").await.unwrap().as_deref(),
        Some("a\n中文")
    );
    assert_eq!(store.get("sources/two").await.unwrap().as_deref(), Some(""));
    assert!(store.read::<Value>("sources/one").await.is_err());
    let item = json!({"revision":42,"sources":[{"url":"trojan://example.test:443"}]});
    store.write("snapshot.json", &item).await.unwrap();
    assert_eq!(
        store.read::<Value>("snapshot.json").await.unwrap(),
        Some(item)
    );
    store.delete("sources/one").await.unwrap();
    store.delete("sources/one").await.unwrap();
    assert_eq!(store.get("sources/one").await.unwrap(), None);
    assert_eq!(fs::read_dir(store.root()).unwrap().count(), 0);
}

#[tokio::test]
async fn key_listing_escapes_patterns_and_rejects_unrelated_or_unsafe_entries() {
    let server = Server::start().await;
    for key in [
        "miobridge:job/[?]*two",
        "miobridge:job/[?]*one",
        "miobridge:job/[?]*/../outside",
        "miobridge:job/other",
        "miobridge:another",
        "foreign:job/[?]*three",
    ] {
        server.put(key, "1");
    }
    assert_eq!(
        server.store.keys("job/[?]*").await.unwrap(),
        vec!["job/[?]*one", "job/[?]*two"]
    );
    assert_eq!(
        server.calls(),
        vec![json!(["KEYS", r"miobridge:job/\[\?\]\**"])]
    );
    let store = &server.store;
    for invalid in [
        "../job",
        "/secret",
        "job//sub",
        "job/./sub",
        "job/../sub",
        "job\0sub",
        "job\\sub",
    ] {
        assert!(store.get(invalid).await.is_err());
        assert!(store.delete(invalid).await.is_err());
        assert!(store.set(invalid, "value").await.is_err());
        assert!(store.compare_and_set(invalid, None, "value").await.is_err());
        assert!(store.lock(invalid).await.is_err());
        assert!(store.keys(invalid).await.is_err());
    }
    assert_eq!(server.calls().len(), 1);
}

#[tokio::test]
async fn remote_contention_allows_one_creator_and_one_winner_for_each_revision() {
    let server = Server::start().await;
    let mut previous = None;
    for revision in 0..3 {
        let mut attempts = Vec::new();
        let store = &server.store;
        for writer in 0..8 {
            let handle = store.clone();
            let expected: Option<String> = previous.clone();
            let candidate = format!("revision-{revision}-writer-{writer}");
            attempts.push(tokio::spawn(async move {
                let accepted = handle
                    .compare_and_set("shared", expected.as_deref(), &candidate)
                    .await
                    .unwrap();
                accepted.then_some(candidate)
            }));
        }
        let mut winners = vec![];
        for handle in attempts {
            if let Some(value) = handle.await.unwrap() {
                winners.push(value);
            }
        }
        assert_eq!(winners.len(), 1);
        previous = winners.pop();
        assert_eq!(store.get("shared").await.unwrap(), previous);
    }
    assert_eq!(
        server.calls().iter().filter(|cmd| cmd[3] == "NX").count(),
        8
    );
}

#[tokio::test]
async fn concurrent_subscription_rotation_preserves_the_other_clients_admin_rotation() {
    let server = Server::start().await;
    let auth = AuthService(server.store.clone());
    let old = auth.ensure(Some(true)).await.unwrap();
    let mut incoming = serde_json::to_value(&old).unwrap();
    incoming["admin_token"] = "c".repeat(64).into();
    server.backend.lock().unwrap().before_compare = Some(incoming.to_string());
    let updated = auth.rotate(true).await.unwrap();
    assert_eq!(updated.admin_token, "c".repeat(64));
    assert_ne!(updated.subscription_token, old.subscription_token);
    let persisted = auth.ensure(None).await.unwrap();
    assert_eq!(persisted.subscription_token, updated.subscription_token);
    assert!(persisted.subscription_required);
    assert_eq!(
        server.calls().iter().filter(|cmd| cmd[0] == "EVAL").count(),
        2
    );
}

#[tokio::test]
async fn dropping_old_guard_cannot_delete_a_lease_that_has_changed_owner() {
    let server = Server::start().await;
    let store = &server.store;
    let key = "miobridge:lock:publication";
    let guard = store.lock("publication").await.unwrap();
    let owner = server.record(key).unwrap();
    assert!(Uuid::parse_str(&owner).is_ok());
    assert_eq!(
        server.calls()[0],
        json!(["SET", key, owner, "NX", "EX", 30])
    );
    server.put(key, "next-owner");
    drop(guard);
    store.flush_releases().await;
    assert_eq!(server.record(key).as_deref(), Some("next-owner"));
    assert_eq!(
        server.calls().last(),
        Some(&json!(["EVAL", RELEASE, 1, key, owner]))
    );
}

#[tokio::test]
async fn contenders_wait_for_a_live_lease_and_cli_shutdown_drains_release_requests() {
    let server = Server::start().await;
    let store = &server.store;
    let guard = store.lock("subscriptions").await.unwrap();
    let key = "miobridge:lock:subscriptions";
    let first = server.record(key).unwrap();
    let contender = store.clone();
    let waiting = tokio::spawn(async move { contender.lock("subscriptions").await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.calls().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!waiting.is_finished());
    let other = store.lock("nodes.yaml").await.unwrap();
    assert!(server.record("miobridge:lock:nodes.yaml").is_some());
    drop((guard, other));
    store.flush_releases().await;
    let acquired = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(server.record(key).as_deref(), Some(first.as_str()));
    assert_eq!(server.record("miobridge:lock:nodes.yaml"), None);
    drop(acquired);
    store.flush_releases().await;
    assert_eq!(server.record(key), None);
    assert!(
        store
            .redis
            .as_ref()
            .unwrap()
            .releases
            .lock()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn renewal_checks_ownership_and_stops_after_expiration() {
    let server = Server::start().await;
    let store = &server.store;
    let key = "miobridge:lock:jobs";
    let guard = store.lock("jobs").await.unwrap();
    let owner = server.record(key).unwrap();
    tokio::time::pause();
    tokio::task::yield_now().await;
    for attempt in 1..=2 {
        if attempt == 2 {
            server.put(key, "another-process");
        }
        tokio::time::advance(Duration::from_millis(10_010)).await;
        let until = Instant::now() + Duration::from_secs(2);
        while server.calls().len() <= attempt {
            assert!(Instant::now() < until, "renewal request missing");
            tokio::task::yield_now().await;
        }
        assert_eq!(
            server.calls()[attempt],
            json!(["EVAL", RENEW, 1, key, owner])
        );
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
    tokio::time::advance(Duration::from_secs(40)).await;
    tokio::time::resume();
    assert!(guard.remote.as_ref().unwrap().3.is_finished());
    drop(guard);
    store.flush_releases().await;
    assert_eq!(server.calls().len(), 4);
    assert_eq!(server.record(key).as_deref(), Some("another-process"));
}

#[tokio::test]
async fn malformed_remote_results_never_look_like_absent_or_successfully_written_state() {
    let server = Server::start().await;
    for (code, body, reason) in [
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"result":null}),
            "503",
        ),
        (
            StatusCode::OK,
            json!({"error":"rate limited"}),
            "rate limited",
        ),
        (StatusCode::OK, json!({}), "result"),
        (StatusCode::OK, json!({"result":false}), "GET"),
    ] {
        server.failure(code, body);
        let message = server.store.get("auth.yaml").await.unwrap_err().to_string();
        assert!(message.contains(reason));
        assert!(!message.contains("fixture-token"));
    }
    server.failure(StatusCode::OK, json!({"result":null}));
    assert!(server.store.set("nodes.yaml", "[]").await.is_err());
    server.failure(StatusCode::OK, json!({"result":"not an array"}));
    assert!(server.store.keys("jobs/").await.is_err());
    assert_eq!(server.record("miobridge:nodes.yaml"), None);
}
