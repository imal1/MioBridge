use crate::support::Site;
use anyhow::Result;
use miobridge_core::runtime::atomic_write;
use miobridge_protocol::iso_now;
use reqwest::Method;
use serde_json::{Value, json};
use std::fs;

const GOOD: &str = "proxies:\n  - name: edge\n    type: trojan\n    server: edge.example.net\n    password: xxx\n    port: 443\n";

#[tokio::test]
async fn clash_status_distinguishes_missing_empty_invalid_and_valid() -> Result<()> {
    let site = Site::new(&[]).await?;
    let path = site.core.clash_path()?;
    for (content, count) in [
        ("proxies: []\n", Some(0)),
        ("proxies: [", None),
        ("rules: []\n", None),
        (GOOD, Some(1)),
    ] {
        atomic_write(&path, content)?;
        let status = site.get("/api/status").await?["data"].clone();
        assert_eq!(status["clashExists"], true);
        assert_eq!(status.get("nodesCount").and_then(Value::as_u64), count);
        assert_eq!(status["clashSize"], content.len());
        assert!(status["clashLastUpdated"].is_string());
        for key in [
            "rawExists",
            "rawSize",
            "rawLastUpdated",
            "subscriptionExists",
            "subscriptionSize",
            "subscriptionLastUpdated",
        ] {
            assert!(status.get(key).is_none());
        }
        let result = site.get("/api/metrics").await?;
        let snapshot = &result["data"]["snapshot"];
        assert_eq!(snapshot["proxies"], count.unwrap_or_default());
        let artifacts = &snapshot["artifacts"];
        assert_eq!(artifacts.as_object().unwrap().len(), 1);
        assert_eq!(artifacts["clash"]["exists"], true);
        assert_eq!(artifacts["clash"]["size"], content.len());
        assert!(artifacts["clash"]["ageSeconds"].is_number());
    }
    Ok(())
}

#[tokio::test]
async fn failed_conversion_preserves_public_and_authenticated_downloads() -> Result<()> {
    let site = Site::new(&["trojan://pass@edge.example.net:443#edge"]).await?;
    let generated = site.publish().await?;
    assert_eq!(generated["data"]["nodesCount"], 1);
    assert_eq!(generated["data"]["clashGenerated"], true);
    let path = site.core.clash_path()?;
    let content = fs::read(&path)?;
    assert!(String::from_utf8_lossy(&content).contains("edge.example.net"));
    assert_eq!(fs::read_dir(path.parent().unwrap())?.count(), 1);
    atomic_write(&site.core.config.paths.template, "proxy-groups: [invalid")?;
    let failed = site
        .request(Method::POST, "/api/update", Some(&json!({})))
        .await?;
    assert_eq!(failed.status(), 500);
    assert_eq!(failed.json::<Value>().await?["success"], false);
    for uri in ["/clash.yaml", "/api/file/clash"] {
        let reply = site.request(Method::GET, uri, None).await?;
        assert_eq!(reply.status(), 200);
        assert!(reply.headers()["content-type"].to_str()?.contains("yaml"));
        assert_eq!(reply.bytes().await?.as_ref(), &content);
    }
    assert_eq!(fs::read(path)?, content);
    Ok(())
}

#[tokio::test]
async fn subscription_rotation_does_not_revoke_dashboard_or_open_old_paths() -> Result<()> {
    let site = Site::new(&[]).await?;
    atomic_write(&site.core.clash_path()?, GOOD)?;
    let public = site.url("/clash.yaml");
    assert_eq!(site.client.get(&public).send().await?.status(), 200);
    site.core.auth.enable_subscriptions().await?;
    assert_eq!(site.client.get(&public).send().await?.status(), 401);
    let old = format!("{public}?token={}", site.token);
    assert_eq!(site.client.get(&old).send().await?.text().await?, GOOD);
    let auth = site.core.auth.rotate(true).await?;
    assert_ne!(auth.subscription_token, site.token);
    assert_eq!(site.client.get(old).send().await?.status(), 401);
    let download = site
        .client
        .get(format!("{public}?token={}", auth.subscription_token))
        .send()
        .await?;
    assert_eq!(download.headers()["cache-control"], "private, no-store");
    assert_eq!(download.headers()["profile-update-interval"], "6");
    assert_eq!(download.text().await?, GOOD);
    assert_eq!(
        site.request(Method::GET, "/api/file/clash", None)
            .await?
            .text()
            .await?,
        GOOD
    );
    let wrong = site
        .client
        .get(site.url("/api/status"))
        .bearer_auth(&auth.subscription_token)
        .send()
        .await?;
    assert_eq!(wrong.status(), 401);
    for uri in ["/subscription.txt", "/raw.txt"] {
        let url = site.url(&format!("{uri}?token={}", auth.subscription_token));
        assert_eq!(site.client.get(url).send().await?.status(), 404);
    }
    Ok(())
}

#[tokio::test]
async fn historical_metrics_are_readable_without_republishing_legacy_artifacts() -> Result<()> {
    let site = Site::new(&[]).await?;
    let now = iso_now();
    let sample = json!({
        "timestamp":now,"version":"previous","uptime":10,"enabledNodes":1,"onlineNodes":1,
        "sources":3,"proxies":3,"mihomoAvailable":true,"artifacts":{
            "raw":{"exists":true,"size":40},"subscription":{"exists":true,"size":55},"clash":{"exists":true,"size":80}
        }
    });
    let key = format!("metrics/{}.jsonl", &now[..10]);
    let raw = format!("{{bad line\\n\n{sample}\n");
    site.core.state.set(&key, &raw).await?;
    let metrics = site.get("/api/metrics").await?;
    let historical = metrics["data"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["version"] == "previous")
        .unwrap();
    assert_eq!(historical["timestamp"], now);
    assert_eq!(historical["proxies"], 3);
    assert_eq!(
        historical["artifacts"],
        json!({"clash":sample["artifacts"]["clash"]})
    );
    assert_eq!(site.core.state.get(&key).await?.unwrap(), raw);
    Ok(())
}
