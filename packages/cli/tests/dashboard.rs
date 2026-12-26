//! Real HTTP, isolated state, no remote network dependencies.
use anyhow::Result;
use miobridge::dashboard::{Dashboard, provider::Provider};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore, config::DEFAULT_TEMPLATE, runtime::atomic_write,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};

struct Server {
    root: tempfile::TempDir,
    url: String,
    client: Client,
    admin: String,
    token: String,
    core: Arc<MioBridgeCore>,
    worker: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
impl Server {
    async fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let paths = RuntimePaths::new(root.path());
        atomic_write(&paths.template, DEFAULT_TEMPLATE)?;
        let provider = paths.dist.join("dashboard");
        let web = provider.join("artifact");
        let meta = provider.join("provider.json");
        atomic_write(
            &meta,
            json!({"schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact","reservedPaths":["/reserved"]}).to_string(),
        )?;
        atomic_write(
            &web.join("index.html"),
            "<head><link href=\"/favicon.svg\" /><script src='/assets/app-abcdef12.js'></script></head><a href='/assets/not-a-script'>Home</a>",
        )?;
        atomic_write(&web.join("assets/app-abcdef12.js"), "window.test=true")?;
        for name in ["clash.yaml", "raw.txt", "subscription.txt", "reserved"] {
            atomic_write(&web.join(name), "never served")?;
        }
        let mut core = MioBridgeCore::new(paths, StateStore::local(root.path()))?;
        core.mihomo.candidates.clear();
        let core = Arc::new(core);
        let auth = core.auth.ensure(Some(true)).await?;
        let app = Dashboard::new(core.clone(), Provider::load(&meta)?);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let worker = tokio::spawn(async move {
            axum::serve(
                listener,
                app.router()
                    .into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()?;
        Ok(Self {
            root,
            core,
            url,
            client,
            admin: auth.admin_token,
            token: auth.subscription_token,
            worker,
        })
    }
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.url)
    }
    fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(self.url(path)).bearer_auth(&self.admin)
    }
    fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(self.url(path)).bearer_auth(&self.admin)
    }
}
#[tokio::test]
async fn login_origin_session_and_revocation() -> Result<()> {
    let server = Server::new().await?;
    let login = || {
        server
            .client
            .post(server.url("/api/auth/login"))
            .json(&json!({"token":server.admin}))
    };
    let anonymous = server.client.get(server.url("/api/status")).send().await?;
    assert_eq!(anonymous.status(), 401);
    assert_eq!(
        anonymous.json::<Value>().await?,
        json!({"success":false,"error":{"code":"UNAUTHORIZED","message":"请先登录","retryable":false}})
    );
    assert_eq!(
        login()
            .header("Origin", "https://evil.example")
            .send()
            .await?
            .status(),
        403
    );
    let result = login()
        .header("x-forwarded-prefix", "/bridge/ui/")
        .header("x-forwarded-proto", "https")
        .send()
        .await?;
    assert_eq!(result.status(), 200);
    let cookie = result.headers()["set-cookie"].to_str()?;
    assert!(
        cookie.contains("Path=/bridge/ui; HttpOnly; SameSite=Strict")
            && cookie.ends_with("; Secure")
    );
    let token = cookie.split(';').next().unwrap();
    let session = || {
        server
            .client
            .get(server.url("/api/auth/session"))
            .header("cookie", token)
    };
    let current = session().send().await?.json::<Value>().await?;
    assert_eq!(current["subscriptionToken"], server.token);
    assert!(current["expiresAt"].is_i64());
    let logout = server
        .client
        .post(server.url("/api/auth/logout"))
        .header("x-forwarded-prefix", "/bridge/ui")
        .header("cookie", token)
        .send()
        .await?;
    assert_eq!(logout.headers().get_all("set-cookie").iter().count(), 2);
    assert_eq!(session().send().await?.status(), 401);
    assert_eq!(server.get("/api/status").send().await?.status(), 200);
    for index in 0..11 {
        let reply = server
            .client
            .post(server.url("/api/auth/login"))
            .json(&json!({"token":"incorrect"}))
            .send()
            .await?;
        assert_eq!(reply.status().as_u16(), if index == 10 { 429 } else { 401 });
    }
    Ok(())
}

#[tokio::test]
async fn reserved_paths_never_fall_through_to_dashboard_files() -> Result<()> {
    let s = Server::new().await?;
    let web = s.root.path().join("dist/dashboard/artifact");
    std::os::unix::fs::symlink(s.root.path().join("auth.yaml"), web.join("escape"))?;
    for path in [
        "/raw.txt",
        "/subscription.txt",
        "/Raw.txt",
        "/raw.txt/",
        "/reserved",
        "/api/unknown",
        "/clash%2eyaml",
        "/%61pi/status",
    ] {
        let reply = s.get(path).send().await?;
        assert_eq!(reply.status(), 404, "{path}");
        assert!(!reply.text().await?.contains("never served"));
    }
    assert_eq!(s.get("/escape").send().await?.status(), 403);
    let page = s
        .client
        .get(s.url("/nodes"))
        .header("X-Forwarded-Prefix", "/dashboard/")
        .send()
        .await?;
    assert_eq!(page.status(), 200);
    assert!(
        page.headers()["cache-control"]
            .to_str()?
            .contains("no-store")
    );
    let html = page.text().await?;
    assert!(html.contains("name=\"miobridge-base\" content=\"/dashboard\""));
    assert!(
        html.contains("src='/dashboard/assets/")
            && html.contains("href=\"/dashboard/favicon.svg\"")
    );
    assert!(html.contains("href='/assets/not-a-script'"));
    let page = s
        .get("/")
        .header("X-Forwarded-Prefix", "/../oops")
        .send()
        .await?
        .text()
        .await?;
    assert!(!page.contains("miobridge-base"));
    let asset = s.get("/assets/app-abcdef12.js").send().await?;
    assert!(
        asset.headers()["cache-control"]
            .to_str()?
            .contains("immutable")
    );
    assert_eq!(
        s.client
            .get(s.url("/health"))
            .send()
            .await?
            .json::<Value>()
            .await?["status"],
        "healthy"
    );
    Ok(())
}

#[tokio::test]
async fn content_limits_config_validation_and_history() -> Result<()> {
    let s = Server::new().await?;
    let invalid = s
        .post("/api/config/validate")
        .header("content-type", "application/json")
        .header("x-request-id", "local-check")
        .body("{")
        .send()
        .await?;
    assert_eq!(invalid.status(), 400);
    assert_eq!(invalid.headers()["x-request-id"], "local-check");
    assert_eq!(
        invalid.json::<Value>().await?["error"]["code"],
        "INVALID_JSON"
    );
    let huge = s
        .post("/api/config/validate")
        .body(vec![b'A'; 1024 * 1024 + 1])
        .send()
        .await?;
    assert_eq!(huge.status(), 413);
    let method = s.post("/api/config/schema").send().await?;
    assert_eq!(method.status(), 405);
    assert_eq!(method.headers()["allow"], "GET");
    let check = s
        .post("/api/config/validate")
        .json(&json!({"app":{"port":0}}))
        .send()
        .await?;
    assert_eq!(check.status(), 422);
    assert_eq!(check.json::<Value>().await?["data"]["valid"], false);
    let patch = |v: Value| {
        s.client
            .patch(s.url("/api/config"))
            .bearer_auth(&s.admin)
            .json(&v)
    };
    let change = patch(json!({"path":"app.port","value":5177}))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(change["data"]["restartRequired"], true);
    assert_eq!(change["data"]["applied"], true);
    let bad =
        patch(json!({"changes":[{"path":"app.port","value":5181},{"path":"unknown","value":1}]}))
            .send()
            .await?;
    assert_eq!(bad.status(), 400);
    assert_eq!(
        s.get("/api/config/effective")
            .send()
            .await?
            .json::<Value>()
            .await?["data"]["config"]["app"]["port"],
        5177
    );
    let report = s
        .post("/api/config/import/preview")
        .json(&json!({"source":"app:\n  port: 5252\n"}))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(
        report["data"]["differences"][0],
        json!({"path":"app.port","before":5177,"after":5252})
    );
    let configs = s.get("/api/configs").send().await?;
    assert_eq!(configs.headers()["deprecation"], "true");
    for path in [
        "/api/metrics",
        "/api/cluster/components",
        "/api/diagnostics",
        "/api/notifications/history",
        "/api/config/schema",
        "/api/subscription-policy",
        "/api/template",
    ] {
        let result = s.get(path).send().await?.json::<Value>().await?;
        assert_eq!(result["success"], true, "{path} {result}");
        assert_eq!(result["role"], "admin");
    }
    Ok(())
}

#[tokio::test]
async fn subscription_job_replay_and_protected_download() -> Result<()> {
    let s = Server::new().await?;
    let created = s
        .post("/api/subscription-sources")
        .json(&json!({"kind":"paste","content":"trojan://test-pass@remote.example:443#private","name":"fixture"}))
        .send()
        .await?;
    assert_eq!(created.status(), 201);
    let report = s
        .post("/api/subscription-jobs/preflight")
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert!(report["data"].get("snapshot").is_none());
    let job = s
        .post("/api/subscription-jobs")
        .header("idempotency-key", "test-one")
        .send()
        .await?
        .json::<Value>()
        .await?;
    let id = job["data"]["jobId"].as_str().unwrap();
    let events = format!("/api/subscription-jobs/{id}/events");
    let sse = s
        .get(&events)
        .header("accept", "text/event-stream")
        .header("last-event-id", "00000001")
        .send()
        .await?
        .text()
        .await?;
    assert!(!sse.contains("id: 00000001"));
    assert!(
        sse.contains("event: progress") && sse.contains("\"progress\":100"),
        "{sse}"
    );
    let history = s.get(&events).send().await?.json::<Value>().await?;
    assert_eq!(history["data"]["events"][0]["eventId"], "00000001");
    let log = s
        .get(&format!("/api/logs?source=subscription&taskId={id}"))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert!(log["data"]["lines"].as_array().unwrap().len() >= 2);
    assert!(!log.to_string().contains("test-pass"));
    atomic_write(&s.core.clash_path()?, "proxies: []")?;
    assert_eq!(
        s.client.get(s.url("/clash.yaml")).send().await?.status(),
        401
    );
    let url = s.url(&format!("/clash.yaml?token={}&download=1", s.token));
    let reply = s.client.get(&url).send().await?;
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["cache-control"], "private, no-store");
    assert_eq!(reply.headers()["profile-update-interval"], "6");
    assert_eq!(
        reply.headers()["content-disposition"],
        "attachment; filename=\"MioBridge.yaml\""
    );
    assert_eq!(reply.text().await?, "proxies: []");
    assert_eq!(s.client.head(&url).send().await?.text().await?, "");
    let logged = s
        .get("/api/logs?level=warn")
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(logged["data"]["source"], "control");
    assert!(fs::read_dir(s.root.path().join("log"))?.next().is_some());
    Ok(())
}
#[tokio::test]
async fn node_edits_are_field_scoped_and_only_manual_export_contains_the_agent_secret() -> Result<()>
{
    use miobridge_core::nodes::Node;
    let s = Server::new().await?;
    let original = Node::parse(
        &json!({"name":"example","id":"node-a","host":"example.test","port":3001,
        "secret":"agent-secret","location":"JP","enabled":false,"kernels":[],
        "ssh":{"user":"alice","authMethod":"password","hostKey":"pinned","credentialRef":"ssh-credentials/node-a"}}),
    )?;
    s.core
        .state
        .set("ssh-credentials/node-a", "test-password")
        .await?;
    s.core.repository.add(original).await?;
    let path = s.url("/api/cluster/nodes/node-a");
    let patch = |body: Value| {
        s.client
            .patch(&path)
            .bearer_auth(&s.admin)
            .json(&body)
            .send()
    };
    let response: Value = patch(
        json!({"name":"updated","location":"HK","tags":["a","a","b"],
        "proxy":{"server":"edge.example","sni":"origin.example","certVerify":"strict"}}),
    )
    .await?
    .json()
    .await?;
    assert_eq!(response["data"]["name"], "updated", "{response}");
    assert_eq!(response["data"]["tags"], json!(["a", "b"]));
    for credential in ["secret", "credentialRef", "test-password"] {
        assert!(!response.to_string().contains(credential));
    }
    let persisted = s.core.repository.find("node-a").await?;
    assert_eq!(persisted.host, "example.test");
    assert_eq!(persisted.ssh["hostKey"], "pinned");
    assert_eq!(persisted.ssh["credentialRef"], "ssh-credentials/node-a");
    let invalid = patch(json!({"sshPort":0,"sshPassword":"next","proxy":null})).await?;
    assert_eq!(invalid.status(), 400);
    assert_eq!(
        s.core.state.get("ssh-credentials/node-a").await?.as_deref(),
        Some("test-password")
    );
    assert!(s.core.repository.find("node-a").await?.proxy.is_some());
    let clear: Value = patch(json!({"proxy":null})).await?.json().await?;
    assert!(clear["data"].get("proxy").is_none());
    let monitored: Value = s
        .client
        .put(s.url("/api/cluster/components/xray/monitoring"))
        .bearer_auth(&s.admin)
        .json(&json!({"nodeId":"node-a","enabled":true,"configPath":"/etc/xray/custom.json"}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(monitored["data"]["kernels"][0]["type"], "xray");
    assert!(!monitored.to_string().contains("agent-secret"));
    let bad = s.get("/api/deployments/agent/manual-config").send().await?;
    assert_eq!(bad.status(), 400);
    let problem: Value = bad.json().await?;
    assert_eq!(problem["error"]["field"], "nodeId");
    assert_eq!(problem["error"]["code"], "INVALID_FIELD");
    assert_eq!(problem["error"]["message"], "缺少 nodeId");
    let export = "/api/deployments/agent/manual-config?nodeId=node-a";
    assert_eq!(s.client.get(s.url(export)).send().await?.status(), 401);
    let manual = s.get(export).send().await?;
    assert_eq!(manual.headers()["cache-control"], "private, no-store");
    assert!(
        manual.headers()["content-disposition"]
            .to_str()?
            .contains("miobridge-agent-node-a.yaml")
    );
    let config = manual.text().await?;
    assert!(config.contains("agent-secret") && config.contains("/etc/xray/custom.json"));
    assert!(!config.contains("test-password"));
    assert_eq!(
        s.client
            .delete(path)
            .bearer_auth(&s.admin)
            .send()
            .await?
            .status(),
        200
    );
    assert!(s.core.state.get("ssh-credentials/node-a").await?.is_none());
    Ok(())
}
#[tokio::test]
async fn authenticated_deployment_api_supports_logs_sse_and_legacy_filters() -> Result<()> {
    let s = Server::new().await?;
    let record = json!({"taskId":"task-a","nodeId":"node-a","component":"agent","operation":"install",
        "step":"done","status":"success","message":"accepted","startedAt":miobridge_protocol::now_ms(),"progress":100});
    s.core
        .state
        .write("deployment-tasks/task-a.json", &record)
        .await?;
    for event_id in ["00000001", "00000002"] {
        let mut event = record.clone();
        event["eventId"] = event_id.into();
        event["timestamp"] = "2026-01-01T00:00:00Z".into();
        s.core
            .state
            .write(&format!("deployment-events/task-a/{event_id}.json"), &event)
            .await?;
    }
    let tasks: Value = s
        .get("/api/deployments?nodes=node-a")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(tasks["data"]["deployments"]["task-a"]["status"], "success");
    let empty: Value = s
        .get("/api/cluster/deployments?nodes=node-b")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(empty["data"]["deployments"], json!({}));
    let events = s
        .get("/api/deployments/task-a/events")
        .header("accept", "text/event-stream")
        .header("Last-Event-ID", "00000001")
        .send()
        .await?;
    assert!(
        events.headers()["content-type"]
            .to_str()?
            .contains("event-stream")
    );
    let replay = events.text().await?;
    assert!(replay.contains("id: 00000002\nevent: progress") && !replay.contains("00000001"));
    let log = s
        .get("/api/deployments/task-a/logs")
        .send()
        .await?
        .text()
        .await?;
    assert_eq!(log.matches("SUCCESS done accepted").count(), 2);
    assert_eq!(
        s.get("/api/deployments/unknown").send().await?.status(),
        404
    );
    let invalid: Value = s
        .post("/api/cluster/nodes/example/migrate-service")
        .json(&json!({"runtimeUser":"root"}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(invalid["error"]["field"], "runtimeUser");
    let conflict = s
        .post("/api/cluster/components/mihomo/start")
        .json(&json!({"nodeId":"local"}))
        .send()
        .await?;
    assert_eq!(conflict.status(), 409);
    Ok(())
}
#[tokio::test]
async fn invalid_legacy_requests_preserve_status_and_never_start_remote_work() -> Result<()> {
    let server = Server::new().await?;
    assert_eq!(server.get("/api/auth/login").send().await?.status(), 404);
    let reply = server.get("/api/cluster/nodes").send().await?;
    assert_eq!(reply.status(), 405);
    assert!(reply.headers()["allow"].to_str()?.contains("POST"));
    let body = reply.json::<Value>().await?;
    assert_eq!(body["error"]["code"], "METHOD_NOT_ALLOWED");
    assert!(body["error"].get("hint").is_none());
    for (path, code, expected) in [
        ("deploy", 400, "缺少 nodeId"),
        ("agent/start", 400, "缺少 nodeId"),
        ("agent/update", 400, "缺少 nodeId"),
        ("kernel/install", 400, "缺少 nodeId 或 kernelType"),
        ("kernel/action", 400, "缺少 nodeId、kernelType 或 action"),
        ("kernel/uninstall", 500, "不支持的内核类型: undefined"),
    ] {
        let reply = server
            .post(&format!("/api/cluster/{path}"))
            .json(&json!({}))
            .send()
            .await?;
        assert_eq!(reply.status(), code, "{path}");
        assert_eq!(reply.json::<Value>().await?["error"], expected);
    }
    let reply = server
        .post("/api/deployments/preflight")
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(reply.status(), 400);
    assert_eq!(
        reply.json::<Value>().await?["error"]["message"],
        "请求内容无效"
    );
    assert!(server.core.repository.list(false).await?.is_empty());
    assert!(!server.core.clash_path()?.exists());
    Ok(())
}
