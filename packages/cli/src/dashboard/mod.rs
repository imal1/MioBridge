mod cluster;
pub mod provider;
mod routes;
mod session;
use crate::{deployments::Deployments, merge, remote::Remote, subscriptions::Jobs};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    serve::ListenerExt,
};
use miobridge_core::MioBridgeCore;
use miobridge_protocol::{iso_now, now_ms};
use provider::{Provider, normalize_prefix};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;
use uuid::Uuid;

const BODY_LIMIT: usize = 1024 * 1024;
pub struct Dashboard {
    pub core: Arc<MioBridgeCore>,
    pub jobs: Jobs,
    pub deployments: Deployments,
    pub provider: Provider,
    logins: session::Logins,
}

impl Dashboard {
    pub fn new(core: Arc<MioBridgeCore>, provider: Provider) -> Arc<Self> {
        Self::with_remote(Remote::new(core), provider)
    }
    pub fn with_remote(remote: Remote, provider: Provider) -> Arc<Self> {
        let core = remote.core.clone();
        let jobs = Jobs::new(core.clone());
        let deployments = Deployments::new(remote, jobs.clone());
        Arc::new(Self {
            jobs,
            deployments,
            core,
            provider,
            logins: session::Logins::default(),
        })
    }
    pub fn router(self: Arc<Self>) -> Router {
        Router::new().fallback(handle).with_state(self)
    }
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        self.core.auth.ensure(None).await?;
        self.jobs.recover().await?;
        self.deployments.recover().await?;
        let jobs = self.jobs.clone();
        let scheduler = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let _ = jobs.tick(now_ms()).await;
            }
        });
        let core = self.core.clone();
        let sampler = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(300));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if let Ok(metrics) = core.metrics().await {
                    let _ = core.record_metric(&metrics).await;
                }
            }
        });
        let result = axum::serve(
            listener.tap_io(|socket| {
                let _ = socket.set_nodelay(true);
            }),
            self.router()
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .await;
        sampler.abort();
        scheduler.abort();
        Ok(result?)
    }
}
pub async fn foreground(core: Arc<MioBridgeCore>, host: &str, port: u16) -> Result<()> {
    anyhow::ensure!(port > 0, "Invalid dashboard port: {port}");
    let provider = Provider::load(&core.config.paths.dist.join("dashboard/provider.json"))?;
    let listener = TcpListener::bind((host, port))
        .await
        .with_context(|| format!("无法监听 {host}:{port}"))?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    eprintln!("MioBridge dashboard http://{host}:{port}/health");
    Dashboard::new(core, provider)
        .serve(listener, async move {
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{},_=hup.recv()=>{}}
        })
        .await
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a, T> {
    success: bool,
    data: T,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
}
struct HttpRequest {
    id: String,
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    peer: IpAddr,
    body: Value,
}
impl HttpRequest {
    fn header(&self, key: &str) -> &str {
        self.headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
    fn q(&self, key: &str) -> &str {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|p| p.1.as_str())
            .unwrap_or_default()
    }
    fn is_proxy(&self) -> bool {
        self.peer.to_canonical() == IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            || self.peer == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
    }
    fn prefix(&self) -> &str {
        if self.is_proxy() {
            normalize_prefix(self.header("x-forwarded-prefix"))
        } else {
            ""
        }
    }
    fn reply(&self, code: u16, data: impl Serialize) -> Response {
        json_response(
            code,
            &Envelope {
                success: true,
                data,
                timestamp: iso_now(),
                request_id: Some(&self.id),
                role: Some("admin"),
            },
        )
    }
    fn ok(&self, data: impl Serialize) -> Response {
        self.reply(200, data)
    }
    fn failure(&self, status: u16, code: &str, message: &str) -> Response {
        self.problem(status, code, message, false, None)
    }
    fn problem(
        &self,
        status: u16,
        code: &str,
        message: &str,
        retryable: bool,
        field: Option<&str>,
    ) -> Response {
        let hint = if message.contains("SSH") || message.contains("凭据") {
            "在服务器详情中编辑 SSH 凭据后重新预检"
        } else if message.contains("3001") || message.contains("Agent") && message.contains("健康")
        {
            "检查 Agent 服务，并放行 3001/tcp 和云安全组"
        } else if retryable {
            "检查日志后重试"
        } else {
            "检查请求字段和当前配置"
        };
        let mut error = json!({"code":code,"message":message,"retryable":retryable});
        if status != 405 {
            error["hint"] = hint.into();
        }
        if let Some(name) = field {
            error["field"] = name.into();
        }
        json_response(
            status,
            &json!({"success":false,"error":error,"timestamp":iso_now(),"requestId":self.id,"role":"admin"}),
        )
    }
}

fn json_response(code: u16, value: &impl Serialize) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [("content-type", "application/json; charset=utf-8")],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response(),
    }
}
fn with_header(mut response: Response, key: &'static str, value: &str) -> Response {
    if let Ok(header) = HeaderValue::from_str(value) {
        response.headers_mut().insert(key, header);
    }
    response
}
fn legacy(status: u16, data: Value) -> Response {
    let mut value = json!({"success":status<400,"timestamp":iso_now()});
    merge(&mut value, data);
    json_response(status, &value)
}
fn legacy_ok(data: impl Serialize) -> Response {
    json_response(
        200,
        &Envelope {
            success: true,
            data,
            timestamp: iso_now(),
            request_id: None,
            role: None,
        },
    )
}
fn legacy_error(status: u16, message: impl ToString) -> Response {
    legacy(status, json!({"error":message.to_string()}))
}

async fn handle(
    State(app): State<Arc<Dashboard>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let id = parts
        .headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let raw_path = parts.uri.path();
    let path = if raw_path.contains("//") || raw_path.ends_with('/') {
        format!(
            "/{}",
            raw_path
                .split('/')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        )
    } else {
        raw_path.to_owned()
    };
    let head = parts.method == "HEAD";
    let mut req = HttpRequest {
        id,
        method: if head {
            "GET".into()
        } else {
            parts.method.to_string()
        },
        path,
        query: url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect(),
        headers: parts.headers,
        peer: peer.ip(),
        body: Value::Null,
    };
    let result = process(&app, &mut req, body).await;
    let mut response = match result {
        Ok(response) => response,
        Err(e) => {
            let text = e.to_string();
            if let Some(field) = text.strip_prefix("缺少字段: ") {
                req.problem(400, "INVALID_FIELD", &text, false, Some(field))
            } else {
                req.failure(400, "REQUEST_FAILED", &text)
            }
        }
    };
    if req.path.starts_with("/api/auth/") || req.path.starts_with("/api/main-upgrade") {
        response = with_header(response, "cache-control", "no-store");
    }
    if req.path == "/clash.yaml" {
        response = with_header(response, "cache-control", "private, no-store");
    }
    if req.path.starts_with("/api/yaml/")
        || req.path == "/api/configs"
        || req.path.starts_with("/api/cluster/deploy")
    {
        response = with_header(response, "deprecation", "true");
    }
    if head {
        *response.body_mut() = Body::empty();
    }
    with_header(response, "x-request-id", &req.id)
}
async fn process(app: &Arc<Dashboard>, req: &mut HttpRequest, body: Body) -> Result<Response> {
    let Ok(data) = to_bytes(body, BODY_LIMIT).await else {
        return Ok(req.failure(413, "PAYLOAD_TOO_LARGE", "请求体超过 1 MiB 限制"));
    };
    if !data.is_empty() {
        req.body = if req
            .header("content-type")
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            match serde_json::from_slice(&data) {
                Ok(v) => v,
                Err(_) => return Ok(req.failure(400, "INVALID_JSON", "请求体不是合法的 JSON")),
            }
        } else {
            String::from_utf8_lossy(&data).into_owned().into()
        };
    }
    if let Some(response) = session::authorize(app, req).await? {
        return Ok(response);
    }
    if let Some(response) = routes::route(app, req).await? {
        return Ok(response);
    }
    if req.method == "GET"
        && let Some(response) = app.provider.serve(&req.path, req.prefix()).await?
    {
        return Ok(response);
    }
    let allowed = routes::methods(&req.path);
    if !allowed.is_empty() {
        let message = format!("{} 不被支持；允许 {}", req.method, allowed.join("、"));
        return Ok(with_header(
            req.failure(405, "METHOD_NOT_ALLOWED", &message),
            "allow",
            &allowed.join(", "),
        ));
    }
    Ok((StatusCode::NOT_FOUND, "Not Found").into_response())
}

mod settings;

mod components;
mod reports;

pub mod daemon;
