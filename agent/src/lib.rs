pub mod config;
mod links;
mod logs;
mod response;
mod sources;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, uri::Authority},
    response::{IntoResponse, Response},
};
use config::Config;
use miobridge_protocol::{Health, ReplayGuard, VERSION, iso_now, now_ms};
use serde::Serialize;
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Instant,
};

struct App {
    config: Config,
    started: Instant,
    collector: sources::Collector,
    replays: Mutex<ReplayGuard>,
}

fn header<'a>(req: &'a Request, key: &str) -> &'a str {
    req.headers()
        .get(key)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

fn authorize(app: &App, ip: IpAddr, req: &Request) -> Result<()> {
    if ip == Ipv4Addr::LOCALHOST || ip == Ipv6Addr::LOCALHOST {
        return Ok(());
    }
    let id = header(req, "x-node-id");
    let stamp = header(req, "x-timestamp");
    let signature = header(req, "x-signature");
    anyhow::ensure!(
        !id.is_empty() && !stamp.is_empty() && !signature.is_empty(),
        "缺少 HMAC 认证头"
    );
    let url = req
        .uri()
        .path_and_query()
        .map(|v| v.as_str())
        .unwrap_or("/");
    app.replays
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .verify(
            &app.config.node.secret,
            stamp,
            req.method().as_str(),
            url,
            signature,
            now_ms(),
        )
}

#[derive(Serialize)]
struct Envelope<T> {
    success: bool,
    data: T,
    timestamp: String,
}
fn ok<T: Serialize>(data: T) -> Response {
    Json(Envelope {
        success: true,
        data,
        timestamp: iso_now(),
    })
    .into_response()
}

async fn dispatch(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    let path = req.uri().path();
    let health = matches!(path, "/health" | "/api/health");
    if !health && !matches!(path, "/api/status" | "/api/urls" | "/api/logs") {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"Not Found"}))).into_response();
    }
    if let Err(error) = authorize(&app, peer.ip(), &req) {
        let mut body = json!({"error":format!("认证失败: {error}"),"timestamp":iso_now()});
        if health {
            body["status"] = "unhealthy".into()
        } else {
            body["success"] = false.into()
        }
        return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    }
    if !matches!(req.method().as_str(), "GET" | "HEAD") {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if health {
        return Json(Health::healthy(app.started)).into_response();
    }
    if path == "/api/logs" {
        return ok(logs::read(&app.config.node, req.uri().query().unwrap_or_default()).await);
    }
    let authority = header(&req, "host").parse::<Authority>().ok();
    let host = authority.as_ref().map(Authority::host).unwrap_or("");
    if host.contains(['@', '#', '?', '/', '\\']) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let data = app.collector.collect(&app.config, host).await;
    if path == "/api/urls" {
        let mut response = if header(&req, "if-none-match") == data.etag {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            response::catalog(&data, req.headers()).await
        };
        response.headers_mut().insert(
            "vary",
            axum::http::HeaderValue::from_static("Accept-Encoding"),
        );
        response
            .headers_mut()
            .insert("etag", data.etag.parse().expect("hex ETag"));
        response
            .headers_mut()
            .insert("cache-control", "private, no-cache".parse().unwrap());
        return response;
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Status<'a> {
        kernels: &'a [miobridge_protocol::KernelStatus],
        nodes_count: usize,
        uptime: f64,
        version: &'static str,
    }
    ok(Status {
        kernels: &data.kernels,
        nodes_count: data.nodes_count,
        uptime: app.started.elapsed().as_secs_f64(),
        version: VERSION,
    })
}

/// Every listener has its own replay window, kernel observations and source cache.
pub fn router(config: Config) -> Router {
    Router::new().fallback(dispatch).with_state(Arc::new(App {
        config,
        started: Instant::now(),
        collector: Default::default(),
        replays: Default::default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use serde_json::Value;
    fn app() -> Arc<App> {
        Arc::new(App {
            config: Config {
                node: config::Identity {
                    id: "n".into(),
                    secret: "secret".into(),
                    name: "test".into(),
                },
                kernels: vec![],
                port: 3001,
            },
            started: Instant::now(),
            collector: Default::default(),
            replays: Default::default(),
        })
    }
    #[tokio::test]
    async fn conditional_get_still_authenticates_and_checks_a_fresh_signature() {
        let state = app();
        let peer = ConnectInfo("192.0.2.9:12".parse().unwrap());
        let path = "/api/urls";
        let signed = |stamp: i64| {
            let stamp = stamp.to_string();
            Request::builder()
                .uri(path)
                .header("X-Node-Id", "n")
                .header("X-Timestamp", &stamp)
                .header(
                    "X-Signature",
                    miobridge_protocol::sign("secret", &stamp, "GET", path, b""),
                )
        };
        let now = now_ms();
        let first = dispatch(
            State(state.clone()),
            peer,
            signed(now).body(Body::empty()).unwrap(),
        )
        .await;
        let tag = first.headers()["etag"].clone();
        assert_eq!(first.status(), 200);
        for (offset, expected) in [(0, 401), (1, 304), (1, 401)] {
            let req = signed(now + offset)
                .header("If-None-Match", &tag)
                .body(Body::empty())
                .unwrap();
            let reply = dispatch(State(state.clone()), peer, req).await;
            assert_eq!(reply.status(), expected);
            if expected == 304 {
                assert_eq!(reply.headers()["etag"], tag);
                assert!(to_bytes(reply.into_body(), 1).await.unwrap().is_empty());
            }
        }
        let req = signed(now + 2)
            .header("If-None-Match", "old")
            .body(Body::empty())
            .unwrap();
        assert_eq!(dispatch(State(state), peer, req).await.status(), 200);
    }
    #[tokio::test]
    async fn signed_remote_requests_are_checked_and_replays_rejected() {
        let state = app();
        let remote = ConnectInfo("192.0.2.10:50".parse::<SocketAddr>().unwrap());
        let stamp = now_ms().to_string();
        let get = |path: &'static str| {
            Request::builder()
                .uri(path)
                .header("X-Node-Id", "n")
                .header("X-Timestamp", &stamp)
                .header(
                    "X-Signature",
                    miobridge_protocol::sign("secret", &stamp, "GET", path, b""),
                )
                .body(Body::empty())
                .unwrap()
        };
        let unsigned = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            dispatch(State(state.clone()), remote, unsigned)
                .await
                .status(),
            401
        );
        for (path, status) in [
            ("/health", 200),
            ("/api/status", 200),
            ("/health", 401),
            ("/api/urls", 200),
        ] {
            let r = dispatch(State(state.clone()), remote, get(path)).await;
            assert_eq!(r.status(), status);
            let json: Value =
                serde_json::from_slice(&to_bytes(r.into_body(), 65536).await.unwrap()).unwrap();
            assert!(!json.to_string().contains("secret"));
            if path == "/api/urls" {
                assert_eq!(json["data"]["kernels"].as_array().unwrap().len(), 3);
                assert!(json["data"]["sources"].as_array().unwrap().is_empty());
            }
        }
    }
}
