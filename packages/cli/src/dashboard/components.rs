use super::Dashboard;
use crate::merge;
use anyhow::Result;
use miobridge_core::metrics::timestamp;
use serde_json::{Value, json};
use std::collections::HashMap;

fn install_state(task: Option<&Value>, fallback: &str) -> Value {
    let Some(task) = task else {
        return json!({"installState":fallback});
    };
    if matches!(task["status"].as_str(), Some("cancelled" | "success")) {
        return json!({"installState":fallback});
    }
    if task["status"] == "error" {
        return json!({"installState":"failed","lastTaskId":task["taskId"],"error":task["message"]});
    }
    let name = match task["operation"].as_str() {
        Some("upgrade") => "upgrading",
        Some("uninstall") => "uninstalling",
        _ => "installing",
    };
    json!({"installState":name,"lastTaskId":task["taskId"]})
}
fn copy(item: &mut Value, key: &str, v: &Value) {
    if !v.is_null() && v != "" {
        item[key] = v.clone();
    }
}

pub(super) async fn states(app: &Dashboard, nodes: &[&str], force: bool) -> Result<Value> {
    let (cluster, tasks) = tokio::try_join!(
        app.core.aggregation.status(force),
        app.deployments.list(nodes)
    )?;
    let mut latest: HashMap<(&str, &str), &Value> = HashMap::new();
    for task in tasks
        .as_object()
        .into_iter()
        .flat_map(|items| items.values())
    {
        let (Some(node), Some(component)) = (task["nodeId"].as_str(), task["component"].as_str())
        else {
            continue;
        };
        let key = (node, component);
        if latest
            .get(&key)
            .is_none_or(|t| timestamp(&task["createdAt"]) > timestamp(&t["createdAt"]))
        {
            latest.insert(key, task);
        }
    }
    let mut states = vec![];
    for node in cluster["nodes"].as_array().into_iter().flatten() {
        let Some(id) = node["nodeId"].as_str() else {
            continue;
        };
        if !nodes.is_empty() && !nodes.contains(&id) {
            continue;
        }
        let task = |component: &str| latest.get(&(id, component)).copied();
        let installed = node["agent"]["deployed"] == true;
        let online = node["online"] == true;
        let agent_state = if !installed {
            "not_applicable"
        } else if node["health"].as_str().map_or(online, |s| s == "online") {
            "running"
        } else {
            match node["agent"]["status"].as_str() {
                Some("stopped") => "stopped",
                Some("error") => "error",
                _ => "degraded",
            }
        };
        let mut agent = json!({"nodeId":id,"component":"agent","runtimeState":agent_state,"monitorState":"not_applicable"});
        merge(
            &mut agent,
            install_state(
                task("agent"),
                if installed {
                    "installed"
                } else {
                    "not_installed"
                },
            ),
        );
        copy(&mut agent, "version", &node["version"]);
        if task("agent").is_none() {
            copy(&mut agent, "lastTaskId", &node["agent"]["deploymentId"]);
        }
        states.push(agent);
        let fallback = |detected: bool| {
            if detected {
                "installed"
            } else if online {
                "not_installed"
            } else {
                "unknown"
            }
        };
        let mut mihomo = json!({"nodeId":id,"component":"mihomo","runtimeState":"not_applicable","monitorState":"not_applicable","path":"~/.config/miobridge/bin/mihomo"});
        merge(
            &mut mihomo,
            install_state(task("mihomo"), fallback(node["mihomoAvailable"] == true)),
        );
        copy(&mut mihomo, "version", &node["mihomoVersion"]);
        states.push(mihomo);
        for kernel in node["kernels"].as_array().into_iter().flatten() {
            let Some(kind) = kernel["type"].as_str() else {
                continue;
            };
            let detected = kernel["detected"] == true;
            let mut item = json!({"nodeId":id,"component":kind,"runtimeState":if kernel["accessible"]==true{"running"}else if detected{"stopped"}else{"not_applicable"},
                "monitorState":if kernel["monitored"]==true{"monitored"}else{"unmonitored"},"sources":kernel["nodesCount"]});
            merge(&mut item, install_state(task(kind), fallback(detected)));
            copy(&mut item, "version", &kernel["version"]);
            copy(&mut item, "path", &kernel["binaryPath"]);
            copy(&mut item, "configPath", &kernel["configPaths"][0]);
            copy(&mut item, "error", &kernel["error"]);
            states.push(item);
        }
    }
    Ok(json!({"states":states,"updatedAt":cluster["lastUpdated"]}))
}
