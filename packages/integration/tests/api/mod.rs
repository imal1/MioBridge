use crate::support::Site;
use anyhow::{Context, Result, ensure};
use miobridge_core::runtime::atomic_write;
use miobridge_protocol::{VERSION, iso_now, now_ms};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn seed(site: &Site) -> Result<String> {
    let store = &site.core.state;
    let now = iso_now();
    store
        .write(
            "deployment-tasks/known.json",
            &json!({
                "taskId":"known","nodeId":"missing","component":"xray","operation":"install",
                "status":"success","step":"done","message":"OK","progress":100,
                "startedAt":now_ms(),"finishedAt":now_ms(),"createdAt":now
            }),
        )
        .await?;
    store
        .write(
            "deployment-events/known/00000001.json",
            &json!({
                "taskId":"known","eventId":"00000001","status":"success",
                "step":"done","progress":100,"message":"OK","timestamp":now
            }),
        )
        .await?;
    store
        .write(
            "subscription-jobs/known.json",
            &json!({
                "id":"known","status":"succeeded","step":"done","progress":100,"message":"complete",
                "createdAt":now,"finishedAt":now,"nodesGenerated":1,"errors":[],"warnings":[]
            }),
        )
        .await?;
    let source = site
        .core
        .external
        .create(&json!({
            "name":"local text","kind":"paste","content":"trojan://foo@proxy.example:443#one"
        }))
        .await?;
    atomic_write(&site.core.clash_path()?, "proxies: []\n")?;
    Ok(source["id"].as_str().context("source id")?.into())
}

fn concrete(path: &str, source: &str) -> String {
    let id = if path.starts_with("/api/subscription-sources/") {
        source
    } else {
        "known"
    };
    path.replace("{id}", id)
        .replace("{name}", "clash.yaml")
        .replace("{component}", "xray")
        .replace("{action}", "restart")
}

#[tokio::test]
async fn documented_operations_dispatch_and_error_envelopes_are_correlated() -> Result<()> {
    let site = Site::new(&["trojan://fixture@managed.example.test:443#managed"]).await?;
    let source = seed(&site).await?;
    let doc = site.get("/api/openapi.json").await?;
    let paths = doc["paths"].as_object().context("OpenAPI paths")?;
    ensure!(paths.len() >= 62);
    let mut count = 0;
    for (pattern, verbs) in paths {
        for verb in verbs.as_object().context("verbs")?.keys() {
            let method = Method::from_bytes(verb.to_uppercase().as_bytes())?;
            let url = concrete(pattern, &source);
            // The real upgrade check is covered by the CLI subprocess test
            // with MIOBRIDGE_VERSION set. Never query GitHub from a test.
            if url == "/api/main-upgrade/check" {
                continue;
            }
            let request_id = format!("contract-{count}");
            let mut request = site
                .client
                .request(method.clone(), site.url(&url))
                .bearer_auth(&site.admin)
                .header("x-request-id", &request_id);
            if method != Method::GET && method != Method::DELETE {
                request = request.json(&json!({}));
            }
            let response = request.send().await?;
            let status = response.status();
            let headers = response.headers();
            assert_eq!(headers["x-request-id"], request_id);
            let content_type = headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            if method == Method::GET && url == "/api/update" {
                assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
                assert_eq!(headers["allow"], "POST");
            } else {
                ensure!(
                    !matches!(
                        status,
                        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_FOUND
                    ),
                    "{method} {url} unexpectedly returned {status}"
                );
            }
            let text = response.text().await?;
            ensure!(
                !content_type.contains("text/html"),
                "SPA captured {method} {url}"
            );
            if content_type.contains("json") {
                let value: Value = serde_json::from_str(&text)?;
                if url == "/health" {
                    assert_eq!(value["status"], "healthy");
                    assert_eq!(value["version"], VERSION);
                    assert!(value["memory"]["rss"].is_number());
                } else {
                    assert!(value["success"].is_boolean(), "{method} {url} {text}");
                    if let Some(id) = value.get("requestId") {
                        assert_eq!(id, &request_id);
                    }
                    if value["error"].is_object() {
                        assert!(value["error"]["code"].is_string(), "{method} {url}");
                        assert!(value["error"]["message"].is_string(), "{method} {url}");
                        assert!(value["error"]["retryable"].is_boolean(), "{method} {url}");
                    }
                }
            } else if url.ends_with("/logs") {
                assert!(content_type.contains("text/plain"), "{method} {url}");
            } else {
                assert!(
                    content_type.contains("yaml"),
                    "{method} {url} {content_type}"
                );
            }
            count += 1;
        }
    }
    assert!(count >= 72);
    Ok(())
}

#[tokio::test]
async fn retired_endpoints_cannot_be_revived_by_legacy_files_or_spa() -> Result<()> {
    let site = Site::new(&[]).await?;
    for name in ["raw.txt", "subscription.txt"] {
        atomic_write(&site.core.config.paths.data.join(name), "old value")?;
        atomic_write(
            &site
                .core
                .config
                .paths
                .dist
                .join("dashboard/artifact")
                .join(name),
            "static shadow",
        )?;
    }
    let status = site.get("/api/status").await?;
    assert_eq!(status["data"]["clashExists"], false);
    assert!(status["data"].get("nodesCount").is_none());
    let metrics = site.get("/api/metrics").await?;
    assert_eq!(
        metrics["data"]["snapshot"]["artifacts"],
        json!({"clash":{"exists":false}})
    );
    assert_eq!(metrics["data"]["snapshot"]["proxies"], 0);
    for path in [
        "/raw.txt",
        "/subscription.txt",
        "/api/file/raw",
        "/api/file/subscription",
        "/clash.yaml",
        "/api/file/clash",
        "/reserved",
        "/api/no-such-route",
    ] {
        for method in [Method::GET, Method::HEAD] {
            let response = site.request(method.clone(), path, None).await?;
            assert_eq!(response.status(), 404, "{method} {path}");
            assert!(!response.text().await?.contains("static shadow"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn method_body_and_request_id_contracts_are_independent() -> Result<()> {
    let site = Site::new(&[]).await?;
    let route = site.url("/api/config/validate");
    for (bytes, status, code) in [
        (b"{]".to_vec(), 400, "INVALID_JSON"),
        (vec![0; 1_048_577], 413, "PAYLOAD_TOO_LARGE"),
    ] {
        let response = site
            .client
            .post(&route)
            .bearer_auth(&site.admin)
            .header("content-type", "application/json; charset=utf-8")
            .header("x-request-id", "validation")
            .body(bytes)
            .send()
            .await?;
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["x-request-id"], "validation");
        let body = response.json::<Value>().await?;
        assert_eq!(body["success"], false);
        assert_eq!(body["requestId"], "validation");
        assert_eq!(body["error"]["code"], code);
    }
    let response = site
        .client
        .post(&route)
        .bearer_auth(&site.admin)
        .header("content-type", "application/json")
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    let id = response.headers()["x-request-id"].to_str()?.to_owned();
    assert!(!id.is_empty());
    assert_eq!(response.json::<Value>().await?["requestId"], id);
    let response = site.request(Method::DELETE, "/api/metrics", None).await?;
    assert_eq!(response.status(), 405);
    assert_eq!(response.headers()["allow"], "GET");
    Ok(())
}
