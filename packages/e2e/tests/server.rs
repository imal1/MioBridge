//! Exercise the real loopback test server without launching a browser. Each
//! subprocess and every child tool uses a separate temporary HOME.
use anyhow::{Context, Result, ensure};
use miobridge_protocol::VERSION;
use reqwest::{Client, Method, Response};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::{sleep, timeout},
};

struct Server {
    _child: Child,
    _home: TempDir,
    origin: String,
    http: Client,
}
impl Server {
    async fn start() -> Result<Self> {
        let home = tempfile::tempdir()?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_miobridge-e2e"))
            .env_clear()
            // Keep LLVM's per-process instrumentation outside the simulated cwd.
            .envs(std::env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("MIOBRIDGE_E2E_PORT", "0")
            .env("MIOBRIDGE_CONFIG_DIR", home.path().join("outside"))
            .current_dir(home.path())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let origin = timeout(Duration::from_secs(20), lines.next_line())
            .await??
            .context("test server did not start")?;
        ensure!(origin.starts_with("http://127.0.0.1:"));
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            _child: child,
            _home: home,
            origin,
            http,
        })
    }
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }
    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Response> {
        let mut req = self
            .http
            .request(method, self.url(path))
            .bearer_auth("e".repeat(64));
        if let Some(body) = body {
            req = req.json(&body);
        }
        Ok(req.send().await?)
    }
    async fn json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let response = self.request(method, path, body).await?;
        let status = response.status();
        let data = response.json::<Value>().await?;
        ensure!(status.is_success(), "{path} returned {status} {data}");
        Ok(data)
    }
    async fn post(&self, path: &str, data: Value) -> Result<Value> {
        self.json(Method::POST, path, Some(data)).await
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.json(Method::GET, path, None).await
    }
    async fn reset(&self, name: &str) -> Result<Value> {
        self.post("/__e2e__/reset", json!({"scenario":name})).await
    }
    async fn control(&self, flags: Value) -> Result<()> {
        self.post("/__e2e__/control", flags).await?;
        Ok(())
    }
    async fn snapshot(&self) -> Result<Value> {
        self.get("/__e2e__/state").await
    }
    async fn until(&self, key: &str, field: &str, id: &str, states: &[&str]) -> Result<Value> {
        timeout(Duration::from_secs(12), async {
            loop {
                let data = self.snapshot().await?;
                if let Some(job) = data[key]
                    .as_array()
                    .context("task list")?
                    .iter()
                    .find(|v| v[field] == id)
                    && states
                        .iter()
                        .any(|state| job["status"] == *state || job["step"] == *state)
                {
                    return Ok(job.clone());
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await?
    }
    async fn publish(&self) -> Result<Value> {
        let response = self.post("/api/subscription-jobs", json!({})).await?;
        let id = response["data"]["jobId"].as_str().context("jobId")?;
        self.until(
            "subscriptionJobs",
            "id",
            id,
            &["succeeded", "partial", "failed"],
        )
        .await
    }
    async fn deploy(&self, node: &str, kind: &str, operation: &str) -> Result<String> {
        let response = self
            .post(
                "/api/deployments",
                json!({"nodeId":node,"component":kind,"operation":operation}),
            )
            .await?;
        Ok(response["data"]["taskId"]
            .as_str()
            .context("taskId")?
            .to_string())
    }
    async fn task(&self, id: &str, states: &[&str]) -> Result<Value> {
        self.until("deploymentTasks", "taskId", id, states).await
    }
}

#[tokio::test]
async fn password_cookie_isolation_and_scenario_reset() -> Result<()> {
    let server = Server::start().await?;
    let http = &server.http;
    let status = server.url("/api/status");
    assert_eq!(http.get(&status).send().await?.status(), 401);
    let response = http
        .post(server.url("/api/auth/login"))
        .json(&json!({
            "username":"dashboard-test","password":"local-browser-test-password"
        }))
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    let cookie = response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    let active = http.get(&status).header("cookie", cookie).send().await?;
    assert_eq!(active.status(), 200);
    let reset = server.reset("empty").await?;
    let dir = Path::new(reset["dir"].as_str().unwrap());
    assert!(dir.join("auth.yaml").exists());
    assert!(!server._home.path().join("outside").exists());
    let empty = server.snapshot().await?;
    assert_eq!(empty["nodes"], json!([]));
    assert_eq!(empty["subscriptionJobs"], json!([]));
    assert_eq!(
        http.get(server.url("/clash.yaml")).send().await?.status(),
        404
    );
    let forged = http
        .post(server.url("/__e2e__/reset"))
        .header("Origin", "https://forbidden.invalid")
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(forged.status(), 403);
    server.reset("baseline").await?;
    assert!(!dir.exists());
    assert_eq!(
        server.snapshot().await?["nodes"].as_array().unwrap().len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn attempts_are_recorded_and_webhooks_cannot_leave_loopback() -> Result<()> {
    let server = Server::start().await?;
    let blocked = json!({"changes":[{"path":"notifications.webhook.url","value":"https://blocked.e2e.invalid/hook"}]});
    server
        .json(Method::PATCH, "/api/config", Some(blocked))
        .await?;
    let reply = server
        .request(Method::POST, "/api/notifications/test", None)
        .await?;
    assert_eq!(reply.status(), 502);
    let body = reply.json::<Value>().await?;
    assert_eq!(body["data"]["attempts"], 4);
    assert_eq!(server.snapshot().await?["webhooks"], json!([]));
    server.post("/api/config/restore", json!({})).await?;
    server.control(json!({"webhookStatus":500})).await?;
    assert_eq!(
        server
            .request(Method::POST, "/api/notifications/test", None)
            .await?
            .status(),
        502
    );
    server.control(json!({"webhookStatus":204})).await?;
    assert_eq!(
        server.post("/api/notifications/test", json!({})).await?["data"]["ok"],
        true
    );
    assert_eq!(
        server.snapshot().await?["webhooks"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    let history = server.get("/api/notifications/history").await?;
    assert_eq!(history["data"]["records"].as_array().unwrap().len(), 3);
    assert!(!history.to_string().contains("blocked.e2e.invalid"));
    server.control(json!({"legacySecrets":true})).await?;
    let export = server
        .request(Method::GET, "/api/config/export", None)
        .await?
        .text()
        .await?;
    assert!(export.contains("<redacted>") && !export.contains("e2e-password"));
    Ok(())
}

#[tokio::test]
async fn real_publication_replays_progress_and_counts_all_sources() -> Result<()> {
    let server = Server::start().await?;
    let published = server.publish().await?;
    assert_eq!(published["status"], "succeeded", "{published}");
    assert_eq!(published["nodesGenerated"], 4);
    assert_eq!(published["sourcesSucceeded"], 4);
    let path = format!(
        "/api/subscription-jobs/{}/events",
        published["id"].as_str().unwrap()
    );
    let response = server
        .http
        .get(server.url(&path))
        .bearer_auth("e".repeat(64))
        .header("accept", "text/event-stream")
        .header("last-event-id", "00000001")
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    let text = response.text().await?;
    let events = text
        .lines()
        .filter_map(|s| s.strip_prefix("data:"))
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let steps: Vec<_> = events
        .iter()
        .map(|event| event["step"].as_str().unwrap())
        .collect();
    assert_eq!(
        steps,
        [
            "collect", "convert", "validate", "publish", "backup", "backup", "done"
        ]
    );
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event["eventId"], format!("{:08}", index + 2));
        assert_eq!(event["jobId"], published["id"]);
    }
    let clash = server
        .request(Method::GET, "/clash.yaml", None)
        .await?
        .text()
        .await?;
    assert_eq!(
        serde_yaml_ng::from_str::<Value>(&clash)?["proxies"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    server
        .control(json!({"artifactStale":"clash.yaml","subscriptionJobStatus":"partial","clashGenerationFailed":true}))
        .await?;
    let snapshot = server.snapshot().await?;
    assert_eq!(snapshot["artifacts"][0]["freshness"], "stale");
    assert_eq!(snapshot["subscriptionJobs"][0]["clashGenerated"], false);
    Ok(())
}

#[tokio::test]
async fn deployment_pause_cancel_and_upgrade_exercise_the_real_queue() -> Result<()> {
    let server = Server::start().await?;
    server.control(json!({"deploymentHoldAt":"queued"})).await?;
    let id = server.deploy("node-empty", "xray", "install").await?;
    assert_eq!(server.task(&id, &["queued"]).await?["status"], "pending");
    server
        .post(&format!("/api/deployments/{id}/cancel"), json!({}))
        .await?;
    server
        .control(json!({"deploymentHoldAt":"installing"}))
        .await?;
    let next = server.deploy("node-ready", "agent", "upgrade").await?;
    server.task(&next, &["installing"]).await?;
    assert_eq!(
        server.task(&id, &["cancelled"]).await?["status"],
        "cancelled"
    );
    server.control(json!({"deploymentHoldAt":null})).await?;
    let task = server.task(&next, &["success", "error"]).await?;
    assert_eq!(task["status"], "success", "{task}");
    assert_eq!(task["beforeVersion"], "1.0.0-e2e");
    assert_eq!(task["afterVersion"], VERSION);
    server.control(json!({"deploymentOutcome":"error"})).await?;
    let failed = server.deploy("node-empty", "v2ray", "install").await?;
    let task = server.task(&failed, &["success", "error"]).await?;
    assert_eq!(task["errorCode"], "DEPLOYMENT_FAILED", "{task}");
    server
        .control(json!({"deploymentOutcome":"success"}))
        .await?;
    let retried = server
        .post(&format!("/api/deployments/{failed}/retry"), json!({}))
        .await?;
    let retried = server
        .task(
            retried["data"]["taskId"].as_str().unwrap(),
            &["success", "error"],
        )
        .await?;
    assert_eq!(retried["status"], "success", "{retried}");
    assert_eq!(retried["retryOf"], failed);
    assert_eq!(
        server.snapshot().await?["nodes"].as_array().unwrap().len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn diagnostics_repair_migration_and_service_controls() -> Result<()> {
    let server = Server::start().await?;
    let path = "/api/cluster/nodes/node-ready";
    server
        .control(json!({"maintenanceLingerDisabled":true}))
        .await?;
    let diagnosis = server
        .post(&format!("{path}/diagnostics"), json!({}))
        .await?;
    assert!(
        diagnosis["data"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["key"] == "linger" && c["repairable"] == true)
    );
    let report = server.post(&format!("{path}/repair"), json!({})).await?;
    assert_eq!(report["data"]["healthy"], true, "{report}");
    let migrated = server
        .post(
            &format!("{path}/migrate-service"),
            json!({"runtimeUser":"agent-runner"}),
        )
        .await?;
    assert_eq!(migrated["data"]["serviceMode"], "system", "{migrated}");
    assert_eq!(
        server.snapshot().await?["nodes"][0]["agent"]["runtimeUser"],
        "agent-runner"
    );
    for operation in ["stop", "start", "restart"] {
        let reply = server
            .post(
                &format!("/api/cluster/agent/{operation}"),
                json!({"nodeId":"node-ready"}),
            )
            .await?;
        assert_eq!(reply["success"], true);
    }
    Ok(())
}

#[tokio::test]
async fn template_and_external_scenarios_have_isolated_real_publications() -> Result<()> {
    let server = Server::start().await?;
    for scenario in ["external", "template"] {
        let reset = server.reset(scenario).await?;
        let dir = Path::new(reset["dir"].as_str().unwrap());
        assert!(!dir.join("www/clash.yaml").exists());
        let source = server
            .post("/api/subscription-sources", json!({"name":"主来源","url":"https://primary.example.test/subscription?token=never-sent"}))
            .await?;
        let id = source["data"]["source"]["id"].as_str().unwrap();
        let refreshed = server
            .post(
                &format!("/api/subscription-sources/{id}/refresh"),
                json!({}),
            )
            .await?;
        assert!(!refreshed.to_string().contains("never-sent"));
        assert_eq!(server.snapshot().await?["refreshes"], 1);
        let template = server.get("/api/template").await?;
        assert!(!template.to_string().contains("first-test-password"));
        assert!(!dir.join("template.user.yaml").exists());
        assert_eq!(server.snapshot().await?["refreshes"], 1);
        let job = server.publish().await?;
        assert_eq!(job["status"], "succeeded", "{job}");
        let output = fs::read_to_string(dir.join("www/clash.yaml"))?;
        if scenario == "external" {
            assert!(
                output.contains("local.example.test") && output.contains("primary.example.test")
            );
            server.control(json!({"primary":null})).await?;
            let job = server.publish().await?;
            assert_eq!(job["status"], "partial", "{job}");
            assert!(
                fs::read_to_string(dir.join("www/clash.yaml"))?.contains("primary.example.test")
            );
            server
                .control(json!({"primary":"trojan://fixture@recovered.example.test:443#recovered"}))
                .await?;
            // A new line id must enter the catalog before automatic selection.
            // Without an explicit refresh the previous selection stays pinned.
            let pinned = server.publish().await?;
            assert_eq!(pinned["status"], "partial");
            assert!(
                !fs::read_to_string(dir.join("www/clash.yaml"))?.contains("recovered.example.test")
            );
            server
                .post(
                    &format!("/api/subscription-sources/{id}/refresh"),
                    json!({}),
                )
                .await?;
            let recovered = server.publish().await?;
            assert_eq!(recovered["status"], "succeeded", "{recovered}");
            assert!(
                fs::read_to_string(dir.join("www/clash.yaml"))?.contains("recovered.example.test")
            );
        } else {
            assert!(output.contains("one.example.test") && !output.contains("local.example.test"));
        }
    }
    Ok(())
}
