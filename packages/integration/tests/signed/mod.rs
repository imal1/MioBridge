use crate::support::{Agent, Site};
use anyhow::Result;
use miobridge_core::{nodes::AgentClient, proxy::NodeProxy};
use miobridge_protocol::{VERSION, request_timestamp, sign};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{fs, time::Duration};

const DEADLINE: Duration = Duration::from_secs(4);

#[tokio::test]
async fn control_and_agent_interoperate_across_http_with_no_auth_bypass() -> Result<()> {
    let site = Site::new(&[]).await?;
    let host = Agent::start(site.root.path(), "random-agent-key").await?;
    let client = &site.core.agent;
    for path in [
        "/health",
        "/api/health",
        "/api/status",
        "/api/urls",
        "/api/logs",
    ] {
        let url = format!("{}{path}", host.base);
        let denied = site.client.get(url).send().await?;
        assert_eq!(denied.status(), 401, "{path}");
    }
    let health = client.verify(&host.node, VERSION, DEADLINE).await?;
    assert_eq!(health["version"], VERSION);
    let status = client.get(&host.node, "/api/status", DEADLINE).await?;
    assert_eq!(status["data"]["nodesCount"], 3, "{status}");
    let result = client.get(&host.node, "/api/urls", DEADLINE).await?;
    assert_eq!(result["data"]["kernels"].as_array().unwrap().len(), 3);
    let mut wrong = host.node.clone();
    wrong.secret = "different".into();
    assert!(
        client
            .verify(&wrong, VERSION, DEADLINE)
            .await
            .unwrap_err()
            .to_string()
            .contains("401")
    );
    // X-Node-Id is the caller id in older deployments. Authentication
    // still requires the configured secret and the original request target.
    wrong.secret = host.node.secret.clone();
    wrong.id = "control-plane".into();
    client.verify(&wrong, VERSION, DEADLINE).await?;
    assert!(
        client
            .verify(&host.node, "0.0.0", DEADLINE)
            .await
            .unwrap_err()
            .to_string()
            .contains("VERSION_MISMATCH")
    );
    Ok(())
}

#[tokio::test]
async fn unchanged_catalog_requires_a_new_signature_and_changes_replace_the_validator() -> Result<()>
{
    let site = Site::new(&[]).await?;
    let host = Agent::start(site.root.path(), "secret").await?;
    let request = |stamp: &str| {
        let path = "/api/urls";
        site.client
            .get(format!("{}{path}", host.base))
            .header("X-Node-Id", &host.node.id)
            .header("X-Timestamp", stamp)
            .header(
                "X-Signature",
                sign(&host.node.secret, stamp, "GET", path, b""),
            )
    };
    let first = request(&request_timestamp()).send().await?;
    let tag = first.headers()["etag"].to_str()?.to_string();
    let content = first.json::<Value>().await?;
    assert_eq!(content["data"]["sources"].as_array().unwrap().len(), 3);
    let stamp = request_timestamp();
    let second = request(&stamp).header("if-none-match", &tag).send().await?;
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(second.headers()["etag"], tag);
    assert!(second.bytes().await?.is_empty());
    let replay = request(&stamp).header("if-none-match", &tag).send().await?;
    assert_eq!(replay.status(), 401);
    Agent::write(&site.root.path().join("sing-box.json"), "changed", 5)?;
    let third = request(&request_timestamp())
        .header("if-none-match", &tag)
        .send()
        .await?;
    assert_eq!(third.status(), 200);
    assert_ne!(third.headers()["etag"], tag);
    assert_eq!(
        third.json::<Value>().await?["data"]["sources"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    Ok(())
}

#[tokio::test]
async fn preflight_does_not_reuse_profiles_or_replace_last_good_on_loss() -> Result<()> {
    let site = Site::new(&[]).await?;
    let host = Agent::start(site.root.path(), "signed").await?;
    let repo = &site.core.repository;
    repo.add(host.node.clone()).await?;
    let first = site.publish().await?;
    assert_eq!(first["data"]["nodesCount"], 3);
    let file = site.core.clash_path()?;
    let original = fs::read_to_string(&file)?;
    assert!(original.contains("edge.example.net") && original.contains("东京"));
    let raw = site
        .core
        .state
        .get("node-sources/edge.json")
        .await?
        .unwrap();
    assert!(!raw.contains("edge.example.net") && !raw.contains("东京"));
    repo.update("edge", |node| {
        node.location = "大阪".into();
        node.proxy = NodeProxy::parse(&json!({"server":"alternate.example.org"}))?;
        Ok(())
    })
    .await?;
    site.publish().await?;
    let changed = fs::read_to_string(&file)?;
    assert!(changed.contains("alternate.example.org") && changed.contains("大阪"));
    assert!(!changed.contains("edge.example.net") && !changed.contains("东京"));
    assert_eq!(
        site.core
            .state
            .get("node-sources/edge.json")
            .await?
            .unwrap(),
        raw
    );
    host.server.abort();
    let preflight = site.core.preflight().await?;
    assert!(preflight.ready && !preflight.warnings.is_empty());
    assert_eq!(preflight.nodes_estimated, 3);
    repo.update("edge", |node| {
        node.secret = "replacement".into();
        Ok(())
    })
    .await?;
    let preflight = site.core.preflight().await?;
    assert!(!preflight.ready);
    assert!(site.core.update_subscription(None, None).await.is_err());
    assert_eq!(fs::read_to_string(file)?, changed);
    Ok(())
}

#[tokio::test]
async fn concurrent_clients_share_the_clock_and_fresh_reads_follow_config_changes() -> Result<()> {
    let site = Site::new(&[]).await?;
    let agent = Agent::start(site.root.path(), "credentials").await?;
    let client = AgentClient::new()?;
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..32 {
        let client = if index % 2 == 0 {
            client.clone()
        } else {
            site.core.agent.clone()
        };
        let node = agent.node.clone();
        tasks.spawn(async move { client.get(&node, "/api/urls", DEADLINE).await });
    }
    while let Some(reply) = tasks.join_next().await {
        let data = reply??;
        assert_eq!(data["data"]["sources"].as_array().unwrap().len(), 3);
    }
    let target = site.root.path().join("sing-box.json");
    let first = site
        .core
        .aggregation
        .collect_node(&agent.node, true, DEADLINE)
        .await;
    assert_eq!(first.sources.len(), 3);
    fs::write(&target, b"unreadable")?;
    let fallback = site
        .core
        .aggregation
        .collect_node(&agent.node, true, DEADLINE)
        .await;
    assert_eq!(fallback.sources.len(), 3);
    assert!(fallback.cached && !fallback.errors.is_empty());
    Agent::write(&target, "second", 2)?;
    let fresh = site
        .core
        .aggregation
        .collect_node(&agent.node, true, DEADLINE)
        .await;
    assert_eq!(fresh.sources.len(), 2);
    assert!(!fresh.cached && fresh.errors.is_empty());
    Ok(())
}
#[tokio::test]
async fn large_catalog_negotiates_gzip_and_shares_one_validator_with_identity() -> Result<()> {
    let site = Site::new(&[]).await?;
    let host = Agent::start(site.root.path(), "private").await?;
    let client = reqwest::Client::builder().no_proxy().no_gzip().build()?;
    let signed = |encoding: &str| {
        let path = "/api/urls";
        let stamp = request_timestamp();
        client
            .get(format!("{}{path}", host.base))
            .header("accept-encoding", encoding)
            .header("X-Node-Id", &host.node.id)
            .header("X-Timestamp", &stamp)
            .header(
                "X-Signature",
                sign(&host.node.secret, &stamp, "GET", path, b""),
            )
    };
    let small = signed("gzip").send().await?;
    assert!(!small.headers().contains_key("content-encoding"));
    assert_eq!(
        small.json::<Value>().await?["data"]["sources"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    Agent::write(&site.root.path().join("sing-box.json"), "many", 512)?;
    let direct = signed("gzip;q=0").send().await?;
    assert!(!direct.headers().contains_key("content-encoding"));
    let etag = direct.headers()["etag"].clone();
    let identity = direct.bytes().await?;
    let original: Value = serde_json::from_slice(&identity)?;
    assert_eq!(original["data"]["sources"].as_array().unwrap().len(), 512);

    let zipped = signed("deflate, gzip").send().await?;
    assert_eq!(zipped.headers()["etag"], etag);
    assert_eq!(zipped.headers()["vary"], "Accept-Encoding");
    assert_eq!(zipped.headers()["content-encoding"], "gzip");
    assert!(zipped.bytes().await?.len() < identity.len() / 2);
    let cached = signed("gzip").header("If-None-Match", &etag).send().await?;
    assert_eq!(cached.status(), 304);
    assert!(!cached.headers().contains_key("content-encoding"));
    assert!(cached.bytes().await?.is_empty());
    // A second connection runs the actual controller HTTP decoder.
    let result = site
        .core
        .agent
        .get(&host.node, "/api/urls", DEADLINE)
        .await?;
    assert_eq!(result["data"], original["data"]);
    assert!(result["timestamp"].is_string());
    Ok(())
}
#[tokio::test]
async fn component_states_match_the_latest_valid_task_for_each_node_and_component() -> Result<()> {
    let site = Site::new(&[]).await?;
    let host = Agent::start(site.root.path(), "component-secret").await?;
    site.core.repository.add(host.node.clone()).await?;
    // Complete initial recovery first, then observe work submitted while
    // the server is up. Older task files only recorded startedAt.
    site.get("/api/deployments").await?;
    let now = miobridge_protocol::now_ms();
    for (id, node, component, operation, status, offset) in [
        ("old", "edge", "agent", "install", "error", -30),
        ("current", "edge", "agent", "upgrade", "running", -5),
        ("elsewhere", "other", "agent", "install", "success", 0),
        ("download", "edge", "mihomo", "install", "error", -10),
        ("box", "edge", "sing-box", "uninstall", "pending", 0),
        ("aborted", "edge", "v2ray", "install", "cancelled", -4),
        ("invalid", "edge", "agent", "upgrade", "error", 0),
    ] {
        let mut record = json!({"taskId":id,"nodeId":node,"component":component,"operation":operation,
            "step":"install","status":status,"message":"download failed","startedAt":now + offset});
        if id == "old" {
            record["createdAt"] = miobridge_protocol::iso_time(now + offset).into();
        }
        if id == "invalid" {
            record["taskId"] = "another-task".into();
        }
        site.core
            .state
            .write(&format!("deployment-tasks/{id}.json"), &record)
            .await?;
    }
    let response = site.get("/api/cluster/components?nodes=edge").await?;
    assert!(!response.to_string().contains("component-secret"));
    let items = response["data"]["states"].as_array().unwrap();
    assert!(items.iter().all(|s| s["nodeId"] == "edge"));
    let component = |name: &str| items.iter().find(|s| s["component"] == name).unwrap();
    assert_eq!(component("agent")["runtimeState"], "running");
    assert_eq!(component("agent")["lastTaskId"], "current");
    assert_eq!(component("agent")["installState"], "upgrading");
    assert_eq!(component("mihomo")["installState"], "failed");
    assert_eq!(component("mihomo")["error"], "download failed");
    assert_eq!(component("sing-box")["installState"], "uninstalling");
    assert_eq!(component("sing-box")["monitorState"], "monitored");
    assert_eq!(component("sing-box")["sources"], 3);
    assert!(component("v2ray").get("lastTaskId").is_none());
    assert_eq!(
        site.get("/api/cluster/components?nodes=other").await?["data"]["states"],
        json!([])
    );
    Ok(())
}
