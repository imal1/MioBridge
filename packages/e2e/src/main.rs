//! Loopback-only server for the Dashboard contract tests. The production
//! binary has no control routes, credentials or test dependencies.
mod fixture;
mod host;
mod scenario;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use fixture::Fixture;
use miobridge_core::{StateStore, auth::AuthService};
use serde_json::{Value, json};
use std::{env, fs, net::SocketAddr, sync::Arc};
use tokio::{net::TcpListener, sync::RwLock};
use tower::ServiceExt;

struct Harness {
    origin: String,
    auth: String,
    fixture: RwLock<Arc<Fixture>>,
}

impl Harness {
    async fn auth() -> Result<String> {
        let tmp = tempfile::tempdir()?;
        let store = StateStore::local(tmp.path());
        store
            .write(
                "auth.yaml",
                &json!({
                    "admin_token": "e".repeat(64),
                    "subscription_token": "f".repeat(64),
                    "subscription_required": false
                }),
            )
            .await?;
        AuthService(store.clone())
            .set_credentials("dashboard-test", "local-browser-test-password", false)
            .await?;
        store
            .get("auth.yaml")
            .await?
            .context("Missing administrator")
    }

    async fn create(origin: String) -> Result<Arc<Self>> {
        let auth = Self::auth().await?;
        let initial = Fixture::create(&origin, &auth, "baseline").await?;
        Ok(Arc::new(Self {
            origin,
            auth,
            fixture: RwLock::new(initial),
        }))
    }

    async fn control(&self, method: &Method, path: &str, data: Value) -> Result<Response> {
        let current = self.fixture.read().await.clone();
        match (method, path) {
            (&Method::POST, "/__e2e__/reset") => {
                let scenario = data["scenario"].as_str().unwrap_or("baseline");
                let fresh = Fixture::create(&self.origin, &self.auth, scenario).await?;
                let result = json!({"success":true,"dir":fresh.dashboard.core.config.paths.base});
                *self.fixture.write().await = fresh;
                Ok(Json(result).into_response())
            }
            (&Method::POST, "/__e2e__/control") => {
                current.control(data).await?;
                Ok(Json(json!({"success":true})).into_response())
            }
            (&Method::GET, "/__e2e__/state") => Ok(Json(current.snapshot().await?).into_response()),
            (&Method::POST, "/__e2e__/webhook") => {
                let status = current.webhook(data);
                Ok(StatusCode::from_u16(status)?.into_response())
            }
            _ => Ok(StatusCode::NOT_FOUND.into_response()),
        }
    }

    async fn handle(&self, req: Request) -> Result<Response> {
        let (parts, body) = req.into_parts();
        let path = parts.uri.path();
        let bytes = to_bytes(body, 1024 * 1024 + 1).await?;
        let data = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        if path.starts_with("/__e2e__/") {
            return self.control(&parts.method, path, data).await;
        }
        let current = self.fixture.read().await.clone();
        // Keep the original URI, headers and ConnectInfo for auth, proxies,
        // streaming and static content. Only explicit fault injection is local.
        if path.starts_with("/api/") {
            current.record(&parts, data);
            if let Some(response) = current.failure(parts.method.as_str(), path) {
                return Ok(response);
            }
        }
        let request = Request::from_parts(parts, Body::from(bytes));
        Ok(current.router.clone().oneshot(request).await?)
    }
}
async fn route(
    State(harness): State<Arc<Harness>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    if !addr.ip().is_loopback()
        || req
            .headers()
            .get("origin")
            .is_some_and(|origin| origin != harness.origin.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    match harness.handle(req).await {
        Ok(response) => response,
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"success":false,"error":format!("{error:#}")})),
        )
            .into_response(),
    }
}

// Invoked as the isolated Mihomo process for -v and -t. The production
// validator still writes the file and checks the subprocess exit status.
fn validate(args: &[String]) -> Result<()> {
    if args == ["-v"] {
        println!("Mihomo Meta v1.19.0-e2e");
        return Ok(());
    }
    ensure!(
        args.iter().any(|flag| flag == "-t"),
        "Unexpected invocation"
    );
    let file = args
        .windows(2)
        .find(|pair| pair[0] == "-f")
        .context("Missing configuration")?;
    let data: Value = serde_yaml_ng::from_slice(&fs::read(&file[1])?)?;
    ensure!(data["proxies"].is_array(), "Missing proxies");
    ensure!(
        data["proxy-groups"].is_array() && data["rules"].is_array(),
        "Missing template fields"
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if !args.is_empty() {
        return validate(&args);
    }
    let port = env::var("MIOBRIDGE_E2E_PORT")
        .unwrap_or_else(|_| "4173".into())
        .parse::<u16>()?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .fallback(route)
        .with_state(Harness::create(origin.clone()).await?);
    println!("{origin}");
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>{},
            _=terminate.recv()=>{},
        }
    })
    .await?;
    Ok(())
}
