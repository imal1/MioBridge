use super::{Outcome, string};
use anyhow::{Context, Result, bail};
use miobridge::{
    dashboard::daemon::Daemon, deployments::Deployments, remote::Remote, subscriptions::Jobs,
};
use miobridge_core::{
    MioBridgeCore,
    nodes::{CheckStatus, Node},
    proxy::NodeProxy,
};
use miobridge_protocol::VERSION;
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

pub(super) async fn list(core: &MioBridgeCore, json: bool) -> Result<Outcome> {
    let status = core.aggregation.status(false).await?;
    let nodes = status["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|node| {
            let version = node["version"].as_str().or_else(|| node["agent"]["version"].as_str()).unwrap_or_default();
            json!({"id":node["nodeId"],"name":node["name"],"host":node["host"],"online":node["online"],"version":version})
        })
        .collect::<Vec<_>>();
    if json {
        return Outcome::json(nodes);
    }
    if nodes.is_empty() {
        return Ok(Outcome::ok("尚未添加服务器"));
    }
    Ok(Outcome::ok(
        nodes
            .iter()
            .map(|node| {
                format!(
                    "{}\t{}\t{}\t{}\t{}",
                    string(&node["id"]),
                    string(&node["name"]),
                    string(&node["host"]),
                    if node["online"] == true {
                        "在线"
                    } else {
                        "离线"
                    },
                    string(&node["version"])
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

pub(super) async fn inspect(
    core: Arc<MioBridgeCore>,
    id: &str,
    action: &str,
    user: Option<&str>,
    json: bool,
) -> Result<Outcome> {
    let node = core.repository.resolve(id).await?;
    let maintenance = Remote::new(core).maintenance();
    let report = match action {
        "migrate-service" => {
            maintenance
                .migrate(&node, user.context("缺少运行用户")?)
                .await?
        }
        "repair" => maintenance.repair(&node).await?,
        _ => maintenance.diagnose(&node).await?,
    };
    let message = if json {
        serde_json::to_string(&report)?
    } else {
        let mut lines = vec![
            format!(
                "Node: {} — {}",
                report.node_id,
                if report.healthy {
                    "healthy"
                } else {
                    "needs attention"
                }
            ),
            format!(
                "Service: {} · Runtime user: {} · Agent: {}",
                report.service_mode,
                report.runtime_user,
                if report.version.is_empty() {
                    "unknown"
                } else {
                    &report.version
                }
            ),
            format!("Checked: {}", report.checked_at),
        ];
        for check in report.checks {
            let status = match check.status {
                CheckStatus::Pass => "pass",
                CheckStatus::Warning => "warning",
                CheckStatus::Fail => "fail",
            };
            lines.push(format!("[{status}] {}: {}", check.label, check.reason));
            if let Some(note) = check.suggestion {
                lines.push(format!("  Suggestion: {note}"));
            }
        }
        lines.join("\n")
    };
    Ok(Outcome::new(message, report.healthy))
}

fn display(node: &Node, changed: bool) -> String {
    let proxy = node.proxy.as_ref().cloned().unwrap_or_default();
    let inherited = "(kernel-reported)";
    let protocols = proxy
        .protocols
        .as_deref()
        .map(|p| p.join(", "))
        .unwrap_or_else(|| "all".into());
    let name = proxy
        .display_name
        .as_deref()
        .unwrap_or("(location + kernel node name)");
    let saved = if changed {
        "\nSaved. Run \"miobridge update\" to regenerate clash.yaml."
    } else {
        ""
    };
    format!(
        "Node: {} ({})\nAgent address: {}\nServer: {}\nSNI: {}\nCertificate verification: {}\nProtocols: {protocols}\nDisplay name: {name}{saved}",
        node.id,
        node.name,
        node.host,
        proxy.server.as_deref().unwrap_or(inherited),
        proxy.sni.as_deref().unwrap_or(inherited),
        proxy.cert_verify.as_deref().unwrap_or(inherited)
    )
}
pub(super) async fn proxy(
    core: &MioBridgeCore,
    id: &str,
    clear: bool,
    changes: Map<String, Value>,
    json: bool,
) -> Result<Outcome> {
    let current = core.repository.resolve(id).await?;
    let changed = clear || !changes.is_empty();
    let node = if !changed {
        current
    } else {
        core.repository
            .update(&current.id, |node| {
                if clear {
                    node.proxy = None;
                    return Ok(());
                }
                let mut next =
                    serde_json::to_value(node.proxy.as_ref().cloned().unwrap_or_default())?;
                let object = next.as_object_mut().context("节点出口设置无效")?;
                for (key, value) in changes {
                    if value.is_null() {
                        object.remove(&key);
                    } else {
                        object.insert(key, value);
                    }
                }
                node.proxy = NodeProxy::parse(&next)?;
                Ok(())
            })
            .await?
    };
    if json {
        return Outcome::json(
            json!({"id":node.id,"name":node.name,"host":node.host,"proxy":node.proxy}),
        );
    }
    Ok(Outcome::ok(display(&node, changed)))
}

pub(super) async fn upgrade_local(core: Arc<MioBridgeCore>) -> Result<Outcome> {
    let jobs = Deployments::new(Remote::new(core.clone()), Jobs::new(core.clone()));
    let result = async {
        let launch = jobs
            .start("local", "agent", "upgrade", &Value::Null)
            .await?;
        let id = launch["taskId"]
            .as_str()
            .context("缺少本机 Agent 升级任务 ID")?;
        loop {
            let task = jobs.require(id).await?;
            match task["status"].as_str() {
                Some("success") => return Ok(Outcome::ok("本机 Agent 已升级并通过健康验收")),
                Some("error" | "cancelled") => bail!(
                    "{}",
                    task["message"].as_str().unwrap_or("本机 Agent 升级失败")
                ),
                _ => sleep(Duration::from_millis(500)).await,
            }
        }
    };
    let result = timeout(Duration::from_secs(1800), result)
        .await
        .context("本机 Agent 升级超时，请检查任务日志")
        .and_then(|r| r);
    // An older CLI calls this subcommand before handing over the Dashboard.
    if result.is_err()
        && let Ok(daemon) = Daemon::new(&core.config)
        && let Err(e) = daemon.reconcile(VERSION).await
    {
        eprintln!("{e}");
    }
    result
}
