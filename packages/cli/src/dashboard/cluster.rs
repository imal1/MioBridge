use super::{
    Dashboard, HttpRequest, legacy, legacy_error, legacy_ok,
    routes::{field, param, stream_events},
    with_header,
};
use crate::remote;
use anyhow::{Context, Result, ensure};
use axum::response::{IntoResponse, Response};
use miobridge_core::nodes::valid_runtime_user;
use serde_json::{Value, json};
use std::sync::Arc;

fn node_ids(req: &HttpRequest) -> Vec<&str> {
    req.q("nodes")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}
fn attachment(name: &str, data: String) -> Response {
    let safe = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let response = (
        [
            ("content-type", "application/yaml; charset=utf-8"),
            ("cache-control", "private, no-store"),
        ],
        data,
    )
        .into_response();
    with_header(
        response,
        "content-disposition",
        &format!("attachment; filename=\"miobridge-agent-{safe}.yaml\""),
    )
}

pub(super) async fn route(
    app: &Arc<Dashboard>,
    req: &HttpRequest,
    pieces: &[&str],
) -> Result<Option<Response>> {
    let service = &app.deployments;
    let remote = &service.remote;
    let body = &req.body;
    let method = req.method.as_str();
    let response = match (method, pieces) {
        ("POST", ["onboarding", "local"]) => {
            let _guard = remote.locks.acquire("local").await?;
            let node = app
                .core
                .repository
                .configure_local(true)
                .await?
                .context("无法准备本机节点")?;
            app.core.aggregation.invalidate(Some("local")).await;
            app.jobs.sources_changed();
            req.ok(node.public())
        }
        ("POST", ["deployments", "preflight"]) => req.ok(remote.preflight(body).await?),
        ("POST", ["deployments"]) => {
            let input =
                json!({"idempotencyKey":req.header("idempotency-key"),"options":body["options"]});
            req.reply(
                202,
                service
                    .start(
                        field(body, "nodeId")?,
                        field(body, "component")?,
                        field(body, "operation")?,
                        &input,
                    )
                    .await?,
            )
        }
        ("GET", ["deployments"]) => {
            req.ok(json!({"deployments":service.list(&node_ids(req)).await?}))
        }
        ("GET", ["deployments", "agent", "manual-config"]) => {
            let id = req.q("nodeId");
            if id.is_empty() {
                return Ok(Some(req.problem(
                    400,
                    "INVALID_FIELD",
                    "缺少 nodeId",
                    false,
                    Some("nodeId"),
                )));
            }
            attachment(id, app.core.repository.find(id).await?.agent_yaml())
        }
        ("GET", ["deployments", id]) => match service.get(&param(id)?).await? {
            Some(task) => req.ok(task),
            None => req.failure(404, "TASK_NOT_FOUND", "部署任务不存在"),
        },
        ("POST", ["deployments", id, "cancel"]) => req.ok(service.cancel(&param(id)?).await?),
        ("POST", ["deployments", id, "retry"]) => req.reply(202, service.retry(&param(id)?).await?),
        ("GET", ["deployments", id, "logs"]) => service.log(&param(id)?).await?.into_response(),
        ("GET", ["deployments", id, "events"]) => {
            let id = param(id)?;
            if req.header("accept").contains("text/event-stream") {
                let service = service.clone();
                stream_events(req.header("last-event-id"), move |after| {
                    let (service, id) = (service.clone(), id.clone());
                    async move {
                        let task = service.require(&id).await?;
                        let done = matches!(
                            task["status"].as_str(),
                            Some("success" | "error" | "cancelled")
                        );
                        Ok((service.events(&id, &after).await?, done))
                    }
                })?
            } else {
                req.ok(json!({"events":service.events(&id,req.q("after")).await?}))
            }
        }
        ("POST", ["cluster", "components", "detect"]) => {
            let id = field(body, "nodeId")?;
            remote.detect(&json!({"nodeId":id})).await?;
            req.ok(super::components::states(app, &[id], true).await?)
        }
        ("POST", ["cluster", "components", kind, action]) => {
            let id = field(body, "nodeId")?;
            ensure!(
                matches!(*action, "start" | "stop" | "restart"),
                "不支持的维护操作: {action}"
            );
            if *kind == "mihomo" {
                req.failure(
                    409,
                    "OPERATION_FAILED",
                    "mihomo 为 CLI 模式，运行维护不适用",
                )
            } else {
                let result = remote
                    .component_action(id, kind, action, &Value::Null)
                    .await?;
                if *kind == "agent" {
                    app.jobs.sources_changed();
                }
                req.ok(result)
            }
        }
        ("PUT", ["cluster", "components", kind, "monitoring"]) => {
            let result = remote
                .monitoring(field(body, "nodeId")?, body, Some(kind))
                .await?;
            app.jobs.sources_changed();
            req.ok(result)
        }
        ("PATCH", ["cluster", "nodes", id]) => {
            let updated = remote.update(&param(id)?, body).await?;
            app.jobs.sources_changed();
            req.ok(updated)
        }
        ("DELETE", ["cluster", "nodes", id]) => {
            let result = remote.delete(&param(id)?, body["force"] == true).await?;
            app.jobs.sources_changed();
            req.ok(result)
        }
        ("POST", ["cluster", "nodes", id, "preflight"]) => {
            req.ok(remote.preflight(&json!({"nodeId":param(id)?})).await?)
        }
        (
            "POST",
            [
                "cluster",
                "nodes",
                id,
                action @ ("diagnostics" | "repair" | "migrate-service"),
            ],
        ) => {
            let id = param(id)?;
            if *action == "migrate-service" && !valid_runtime_user(field(body, "runtimeUser")?) {
                return Ok(Some(req.problem(
                    400,
                    "INVALID_FIELD",
                    "请指定非 root 的 Linux 运行用户",
                    false,
                    Some("runtimeUser"),
                )));
            }
            let node = app.core.repository.find(&id).await?;
            let service = remote.maintenance();
            if *action == "diagnostics" {
                req.ok(service.diagnose(&node).await?)
            } else {
                // Finish handover or rollback even if a browser tab is closed.
                let user = body["runtimeUser"].as_str().unwrap_or_default().to_owned();
                let repair = *action == "repair";
                let host = remote.clone();
                let report = tokio::spawn(async move {
                    let result = if repair {
                        service.repair(&node).await
                    } else {
                        service.migrate(&node, &user).await
                    };
                    host.forget(&node.id);
                    host.core.aggregation.invalidate(Some(&node.id)).await;
                    result
                })
                .await??;
                req.ok(report)
            }
        }
        _ => return Box::pin(legacy_route(app, req, pieces)).await,
    };
    Ok(Some(response))
}
async fn legacy_route(
    app: &Arc<Dashboard>,
    req: &HttpRequest,
    pieces: &[&str],
) -> Result<Option<Response>> {
    let body = &req.body;
    let service = &app.deployments;
    let remote = &service.remote;
    let id = || field(body, "nodeId").context("缺少 nodeId");
    let mut status = 400;
    let result: Result<Option<Response>> = async {
        let response = match (req.method.as_str(), pieces) {
            ("POST", ["cluster", "nodes"]) => {
                status = 500;
                let node = remote.add(body).await?;
                app.jobs.sources_changed();
                legacy(201, json!({"data":node,"message":"节点已添加"}))
            }
            ("POST", ["cluster", "nodes", "preflight"]) => legacy_ok(remote.preflight(body).await?),
            (verb @ ("PUT" | "PATCH" | "DELETE"), ["cluster", "nodes"]) => {
                let result = match verb {
                    "PUT" => remote.monitoring(id()?, &body["kernels"], None).await?,
                    "PATCH" => remote.update(id()?, body).await?,
                    _ => remote.delete(id()?, body["force"] == true).await?,
                };
                app.jobs.sources_changed();
                legacy_ok(result)
            }
            (
                "POST",
                [
                    "cluster",
                    "agent",
                    action @ ("start" | "restart" | "stop" | "uninstall" | "update"),
                ],
            ) => {
                let node = id()?;
                status = 500;
                let label = match *action {
                    "start" => "启动",
                    "stop" => "停止",
                    "restart" => "重启",
                    "uninstall" => "卸载",
                    _ => "更新",
                };
                if *action == "update" {
                    app.core.update_subscription(None, None).await?;
                } else {
                    remote
                        .component_action(node, "agent", action, &Value::Null)
                        .await?;
                    app.jobs.sources_changed();
                }
                legacy(
                    200,
                    json!({"message":format!("节点 {node} Agent {label}任务已提交")}),
                )
            }
            ("POST", ["cluster", "deploy"]) => {
                let node = id()?;
                status = 500;
                let data = service.start_agent(node, body.get("kernels")).await?;
                legacy(202, json!({ "data": data, "message": "部署已启动" }))
            }
            ("GET", ["cluster", "deploy", "progress"]) => {
                let id = req.q("node");
                if id.is_empty() {
                    legacy_ok(Value::Null)
                } else {
                    legacy_ok(service.progress(id).await?)
                }
            }
            ("GET", ["cluster", "deploy", "status"]) => {
                let deployments = service.all_progress(&node_ids(req)).await?;
                legacy_ok(json!({ "deployments": deployments }))
            }
            ("POST", ["cluster", "kernel", "detect"]) => legacy_ok(remote.detect(body).await?),
            (
                "POST",
                [
                    "cluster",
                    "kernel",
                    op @ ("install" | "uninstall" | "action"),
                ],
            ) => {
                if *op == "install" {
                    ensure!(
                        id().is_ok() && field(body, "kernelType").is_ok(),
                        "缺少 nodeId 或 kernelType"
                    );
                } else if *op == "action" {
                    ensure!(
                        id().is_ok()
                            && field(body, "kernelType").is_ok()
                            && field(body, "action").is_ok(),
                        "缺少 nodeId、kernelType 或 action"
                    );
                }
                // Legacy uninstall reported missing or unknown kernels as an
                // operation error. Validate before attempting any connection.
                status = 500;
                let kernel = remote::kernel(body["kernelType"].as_str().unwrap_or("undefined"))?;
                let id = id()?;
                let action = if *op == "action" {
                    let action = field(body, "action")?;
                    ensure!(
                        matches!(action, "start" | "stop" | "restart"),
                        "不支持的核心维护操作"
                    );
                    action
                } else {
                    op
                };
                legacy_ok(
                    remote
                        .component_action(id, kernel, action, &Value::Null)
                        .await?,
                )
            }
            ("POST", ["cluster", "deployments"]) => {
                let ids = body["nodeIds"]
                    .as_array()
                    .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
                    .context("缺少有效的 nodeIds、component 或 operation")?;
                let component = field(body, "component")?;
                let operation = field(body, "operation")?;
                let mut tasks = vec![];
                for node in ids {
                    let id = node.as_str().context("缺少有效的 nodeId")?;
                    tasks.push(
                        service
                            .start(id, component, operation, &Value::Null)
                            .await?,
                    );
                }
                legacy(
                    202,
                    json!({"data":{"tasks":tasks},"message":"部署任务已进入队列"}),
                )
            }
            ("GET", ["cluster", "deployments"]) => {
                legacy_ok(json!({"deployments":service.list(&node_ids(req)).await?}))
            }
            _ => return Ok(None),
        };
        Ok(Some(response))
    }
    .await;
    match result {
        Err(e) => Ok(Some(legacy_error(status, e))),
        ok => ok,
    }
}
