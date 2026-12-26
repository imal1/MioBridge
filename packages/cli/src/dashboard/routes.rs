use super::{Dashboard, HttpRequest, json_response, legacy, legacy_error, legacy_ok, with_header};
use crate::subscriptions::finished;
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use miobridge_protocol::{Health, VERSION, iso_now};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};

const API: &str = include_str!("../../resources/openapi.json");
pub(super) fn methods(path: &str) -> Vec<String> {
    let extra = match path {
        "/api/status"
        | "/api/diagnose/mihomo"
        | "/api/test/protocols"
        | "/api/openapi.json"
        | "/api/cluster/health"
        | "/api/auth/session" => vec!["GET"],
        "/api/convert" | "/api/cluster/update" | "/api/cluster/nodes/preflight" => vec!["POST"],
        "/api/cluster/nodes" => vec!["PUT", "POST", "PATCH", "DELETE"],
        _ => vec![],
    };
    if !extra.is_empty() {
        return extra.into_iter().map(String::from).collect();
    }
    if !path.starts_with("/api/") && !matches!(path, "/health" | "/clash.yaml") {
        return vec![];
    }
    let doc: Value = serde_json::from_str(API).expect("bundled OpenAPI");
    let pieces: Vec<_> = path.split('/').collect();
    for (pattern, methods) in doc["paths"].as_object().into_iter().flatten() {
        let expected = pattern.split('/');
        if expected.clone().count() == pieces.len()
            && expected
                .zip(&pieces)
                .all(|(a, b)| a.starts_with('{') || a == *b)
        {
            return methods
                .as_object()
                .into_iter()
                .flatten()
                .map(|(m, _)| m.to_uppercase())
                .collect();
        }
    }
    vec![]
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("缺少字段: {key}"))
}
pub(super) fn param(s: &str) -> Result<String> {
    let result = percent_decode_str(s).decode_utf8()?.into_owned();
    crate::id_part(&result)?;
    Ok(result)
}

async fn clash(app: &Dashboard, req: &HttpRequest, public: bool) -> Result<Response> {
    let path = app.core.clash_path()?;
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(_) => return Ok((StatusCode::NOT_FOUND, "Not Found").into_response()),
    };
    let name = if public {
        "MioBridge.yaml"
    } else {
        "clash.yaml"
    };
    let mode = if req.query.iter().any(|(key, _)| key == "download")
        && !matches!(req.q("download"), "0" | "false")
    {
        "attachment"
    } else {
        "inline"
    };
    let mut response = Response::builder()
        .header("Content-Type", "text/yaml; charset=utf-8")
        .header("Content-Length", file.metadata().await?.len())
        .header(
            "Content-Disposition",
            format!("{mode}; filename=\"{name}\""),
        );
    if public {
        response = response.header("profile-update-interval", "6");
    }
    Ok(response.body(Body::from_stream(
        tokio_util::io::ReaderStream::with_capacity(file, 32768),
    ))?)
}

pub(super) async fn route(app: &Arc<Dashboard>, req: &HttpRequest) -> Result<Option<Response>> {
    let core = &app.core;
    let jobs = &app.jobs;
    let body = &req.body;
    let method = req.method.as_str();
    let path = req.path.as_str();
    let response = match (method, path) {
        ("GET", "/health") => json_response(200, &Health::healthy(core.started)),
        ("GET", "/clash.yaml") => clash(app, req, true).await?,
        ("GET", "/api/file/clash") => clash(app, req, false).await?,
        ("GET", "/api/main-upgrade" | "/api/main-upgrade/check") => {
            let upgrade = crate::upgrade::Upgrade::new(core.clone())?;
            let data = if path.ends_with("/check") {
                json!({"targetVersion":upgrade.check().await?})
            } else {
                upgrade.get().await?
            };
            with_header(req.ok(data), "cache-control", "no-store")
        }
        ("POST", "/api/main-upgrade") => {
            let upgrade = crate::upgrade::Upgrade::new(core.clone())?;
            req.reply(202, upgrade.start(field(body, "targetVersion")?).await?)
        }
        ("GET", "/api/status") => match core.status().await {
            Ok(v) => legacy_ok(v),
            Err(e) => legacy_error(500, e),
        },
        ("GET", "/api/update") => {
            with_header(legacy_error(405, "Use POST /api/update"), "allow", "POST")
        }
        ("POST", "/api/update" | "/api/cluster/update") => {
            match core.update_subscription(None, None).await {
                Ok(v) => legacy(200, json!({"data":v,"message":"订阅更新成功"})),
                Err(e) => legacy_error(500, e),
            }
        }
        ("GET", "/api/cluster/status" | "/api/cluster/health") => {
            let mut cluster = core.aggregation.status(false).await?;
            if path.ends_with("health") && !req.q("node").is_empty() {
                legacy_ok(
                    cluster["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|n| n["nodeId"] == req.q("node")),
                )
            } else {
                for node in cluster["nodes"].as_array_mut().into_iter().flatten() {
                    if node["nodeId"] == "local" {
                        node["sshUser"] = crate::remote::runtime_user().into();
                        node["sshAuthMethod"] = "password".into();
                    }
                }
                legacy_ok(cluster)
            }
        }
        ("POST", "/api/convert") => {
            if let Some(content) = body["content"].as_str().filter(|s| !s.is_empty()) {
                match core.mihomo.convert(content).await {
                    Ok(clash) => legacy_ok(json!({"clashConfig":clash})),
                    Err(e) => legacy_error(500, format!("转换失败: {e}")),
                }
            } else {
                legacy_error(400, "请提供有效的订阅内容")
            }
        }
        ("GET", "/api/diagnose/mihomo") => match core.mihomo.version().await {
            Ok(version) => legacy_ok(
                json!({"available":true,"version":{"version":version,"build_time":iso_now(),"commit":"unknown"}}),
            ),
            Err(_) => legacy_ok(json!({"available":false})),
        },
        ("GET", "/api/test/protocols") => legacy_ok(
            json!({"protocols":["vless","vmess","trojan","hysteria2","tuic","shadowsocks"]}),
        ),
        ("GET", "/api/openapi.json") => {
            let mut spec: Value = serde_json::from_str(API)?;
            spec["info"]["version"] = VERSION.into();
            spec["servers"] = json!([{"url":format!("http://{}",req.header("host"))}]);
            json_response(200, &spec)
        }
        ("GET", "/api/cluster/components") => {
            let nodes = req
                .q("nodes")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            req.ok(super::components::states(app, &nodes, false).await?)
        }
        ("GET", "/api/subscription-jobs") => req.ok(json!({"jobs":jobs.list().await?})),
        ("POST", "/api/subscription-jobs/preflight") => req.ok(core.preflight_report().await?),
        ("POST", "/api/subscription-jobs") => req.reply(
            202,
            jobs.start(Some(req.header("idempotency-key")), body["force"] == true)
                .await?,
        ),
        ("GET", "/api/artifacts") => req.ok(json!({"artifacts":jobs.artifacts(None).await?})),
        ("POST", "/api/artifacts/validate") => {
            req.ok(json!({"artifacts":jobs.artifacts(body["name"].as_str()).await?}))
        }
        ("GET", "/api/subscription-policy") => req.ok(jobs.policy().await?),
        ("PUT", "/api/subscription-policy") => req.ok(jobs.update_policy(body).await?),
        ("GET", "/api/template") => req.ok(core.edit_template(None, false).await?),
        ("POST", "/api/template/preview") => {
            req.ok(core.edit_template(Some(body.clone()), false).await?)
        }
        ("PUT", "/api/template") => req.ok(core.edit_template(Some(body.clone()), true).await?),
        ("GET", "/api/subscription-sources") => {
            req.ok(json!({"sources":core.external.list().await?}))
        }
        ("POST", "/api/subscription-sources") => {
            validate_source(body)?;
            req.reply(201, json!({"source":core.external.create(body).await?}))
        }
        _ => {
            let Some(api) = path.strip_prefix("/api/") else {
                return Ok(None);
            };
            let pieces = api.split('/').collect::<Vec<_>>();
            let missing = || req.failure(404, "SOURCE_NOT_FOUND", "订阅来源不存在");
            match (method, pieces.as_slice()) {
                ("GET", ["subscription-jobs", id]) => match jobs.get(&param(id)?).await? {
                    Some(job) => req.ok(job),
                    None => req.failure(404, "JOB_NOT_FOUND", "订阅任务不存在"),
                },
                ("POST", ["subscription-jobs", id, "retry"]) => {
                    req.reply(202, jobs.retry(&param(id)?).await?)
                }
                ("GET", ["subscription-jobs", id, "events"]) => {
                    let id = param(id)?;
                    if req.header("accept").contains("text/event-stream") {
                        let jobs = jobs.clone();
                        stream_events(req.header("last-event-id"), move |after| {
                            let (jobs, id) = (jobs.clone(), id.clone());
                            async move {
                                let job = jobs.get(&id).await?.context("订阅任务不存在")?;
                                Ok((jobs.events(&id, &after).await?, finished(&job)))
                            }
                        })?
                    } else {
                        req.ok(json!({"events":jobs.events(&id,req.q("after")).await?}))
                    }
                }
                ("GET", ["artifacts", name, "preview"]) => req.ok(jobs.preview(&param(name)?)?),
                ("GET", ["subscription-sources", id, "lines"]) => {
                    match core.external.lines(&param(id)?).await? {
                        Some(lines) => req.ok(json!({"lines":lines})),
                        None => missing(),
                    }
                }
                ("POST", ["subscription-sources", id, "refresh"]) => {
                    match core.refresh_external(&param(id)?).await? {
                        Some(result) => req.ok(result),
                        None => missing(),
                    }
                }
                ("PATCH", ["subscription-sources", id]) => {
                    validate_source(body)?;
                    match core.update_external(&param(id)?, body).await? {
                        Some(source) => req.ok(json!({"source":source})),
                        None => missing(),
                    }
                }
                ("DELETE", ["subscription-sources", id]) => {
                    let id = param(id)?;
                    if core.delete_external(&id).await? {
                        req.ok(json!({"id":id}))
                    } else {
                        missing()
                    }
                }
                _ => {
                    if matches!(
                        pieces.first(),
                        Some(&("cluster" | "deployments" | "onboarding"))
                    ) {
                        return Box::pin(super::cluster::route(app, req, &pieces)).await;
                    }
                    if let Some(response) = super::settings::route(app, req).await? {
                        return Ok(Some(response));
                    }
                    return super::reports::route(app, req).await;
                }
            }
        }
    };
    Ok(Some(response))
}
fn validate_source(input: &Value) -> Result<()> {
    ensure!(
        input.as_object().is_some_and(|obj| obj
            .keys()
            .all(|k| matches!(k.as_str(), "name" | "url" | "kind" | "content" | "enabled"))),
        "请求包含不支持的订阅来源字段"
    );
    Ok(())
}

pub(super) fn stream_events<F, Fut>(after: &str, poll: F) -> Result<Response>
where
    F: Fn(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(Vec<Value>, bool)>> + Send + 'static,
{
    let stream = futures_util::stream::unfold(
        (poll, after.to_owned(), false),
        |(poll, mut cursor, done)| async move {
            if done {
                return None;
            }
            loop {
                let (events,terminal)=match poll(cursor.clone()).await{
                Ok(v)=>v,
                Err(_)=>return Some((Ok::<_,Infallible>("event: error\ndata: {\"success\":false,\"error\":{\"code\":\"TASK_EVENTS_FAILED\",\"message\":\"读取事件失败\",\"retryable\":true}}\n\n".to_owned()),(poll,cursor,true)))
            };
                let mut text = String::new();
                for event in events {
                    let Some(id) = event["eventId"]
                        .as_str()
                        .filter(|s| !s.contains(['\r', '\n']))
                    else {
                        continue;
                    };
                    cursor = id.to_owned();
                    text.push_str(&format!("id: {id}\nevent: progress\ndata: {event}\n\n"));
                }
                if !text.is_empty() {
                    return Some((Ok(text), (poll, cursor, terminal)));
                }
                if terminal {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        },
    );
    Ok(Response::builder()
        .header("content-type", "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache, no-transform")
        .header("connection", "keep-alive")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))?)
}
