use super::{Dashboard, HttpRequest, json_response, with_header};
use anyhow::Result;
use axum::{
    http::{HeaderValue, StatusCode, header::SET_COOKIE},
    response::{IntoResponse, Response},
};
use miobridge_core::auth::{COOKIE, expires_at};
use miobridge_protocol::now_ms;
use serde_json::json;
use std::{collections::HashMap, net::IpAddr, sync::Mutex};
use tokio::sync::Semaphore;

pub(super) struct Logins {
    failures: Mutex<HashMap<IpAddr, (i64, u8)>>,
    permits: Semaphore,
}
impl Default for Logins {
    fn default() -> Self {
        Self {
            failures: Default::default(),
            permits: Semaphore::new(4),
        }
    }
}
impl Logins {
    fn admit(&self, peer: IpAddr) -> bool {
        let now = now_ms();
        let mut ledger = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if ledger.len() >= 1000 {
            ledger.retain(|_, (until, _)| *until > now);
            if ledger.len() >= 1000 && !ledger.contains_key(&peer) {
                return false;
            }
        }
        let record = ledger.entry(peer).or_default();
        if record.0 <= now {
            *record = (now + 60_000, 0);
        }
        if record.1 >= 10 {
            return false;
        }
        record.1 += 1;
        true
    }
}

pub(super) async fn authorize(app: &Dashboard, req: &HttpRequest) -> Result<Option<Response>> {
    if !req.path.starts_with("/api/") && req.path != "/clash.yaml" {
        return Ok(None);
    }
    let secure = req.is_proxy() && req.header("x-forwarded-proto") == "https";
    let scheme = if secure { "https" } else { "http" };
    let suffix = if secure { "; Secure" } else { "" };
    let prefix = req.prefix();
    let path = if prefix.is_empty() { "/" } else { prefix };
    if req.path.starts_with("/api/")
        && !matches!(req.method.as_str(), "GET" | "OPTIONS")
        && !req.header("origin").is_empty()
        && req.header("origin") != format!("{scheme}://{}", req.header("host"))
    {
        return Ok(Some(json_response(
            403,
            &json!({"success":false,"error":"跨站请求被拒绝"}),
        )));
    }
    let auth = app.core.auth.ensure(None).await?;
    if req.path == "/clash.yaml" {
        return Ok((!auth.subscription_authorized(req.q("token")))
            .then(|| (StatusCode::UNAUTHORIZED, "Unauthorized").into_response()));
    }
    if req.path == "/api/auth/login" && req.method == "POST" {
        let key = if req.is_proxy() {
            req.header("x-real-ip")
                .parse::<IpAddr>()
                .unwrap_or(req.peer)
        } else {
            req.peer
        };
        let busy = || {
            Some(with_header(
                json_response(429, &json!({"success":false,"error":"请稍后重试"})),
                "retry-after",
                "60",
            ))
        };
        let Ok(_permit) = app.logins.permits.try_acquire() else {
            return Ok(busy());
        };
        if !app.logins.admit(key) {
            return Ok(busy());
        }
        let body = &req.body;
        let session = if let (Some(name), Some(password)) =
            (body["username"].as_str(), body["password"].as_str())
        {
            auth.login_password(name, password).await?
        } else if let Some(token) = body["token"].as_str() {
            auth.login(token)?
        } else {
            None
        };
        let Some(session) = session else {
            return Ok(Some(json_response(
                401,
                &json!({"success":false,"error":"登录凭据无效"}),
            )));
        };
        app.logins
            .failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        let cookie = format!(
            "{COOKIE}={session}; Path={path}; HttpOnly; SameSite=Strict; Max-Age=86400{suffix}"
        );
        return Ok(Some(with_header(
            json_response(200, &json!({"success":true})),
            "set-cookie",
            &cookie,
        )));
    }
    let cookie = req.header("cookie");
    if !auth.authorized(cookie, req.header("authorization")) {
        return Ok(Some(json_response(
            401,
            &json!({"success":false,"error":{"code":"UNAUTHORIZED","message":"请先登录","retryable":false}}),
        )));
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/auth/session") => {
            let config = app.core.config.load()?;
            let mut response = json!({"success":true,"subscriptionRequired":auth.subscription_required,"subscriptionToken":auth.subscription_token,
                "publicBaseUrl":config["app"]["public_base_url"].as_str().unwrap_or("")});
            if let Some(expires) = expires_at(cookie) {
                response["expiresAt"] = expires.into();
            }
            Ok(Some(json_response(200, &response)))
        }
        ("POST", "/api/auth/subscription") => {
            app.core.auth.enable_subscriptions().await?;
            Ok(Some(json_response(200, &json!({"success":true}))))
        }
        ("POST", "/api/auth/logout") => {
            app.core.auth.logout(cookie).await?;
            let mut response = json_response(200, &json!({"success":true}));
            for cookie_path in [prefix, "/"].into_iter().filter(|s| !s.is_empty()) {
                let clear = format!(
                    "{COOKIE}=; Path={cookie_path}; HttpOnly; SameSite=Strict; Max-Age=0{suffix}"
                );
                response
                    .headers_mut()
                    .append(SET_COOKIE, HeaderValue::from_str(&clear)?);
            }
            Ok(Some(response))
        }
        _ => Ok(None),
    }
}
