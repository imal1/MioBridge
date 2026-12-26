//! Durable dashboard deployments. A record is keyed by its own task ID;
//! writes are serialized per task, and remote mutations per node.
mod agent;
mod worker;
use crate::{
    id_part, merge,
    remote::{Remote, component, operation},
    subscriptions::Jobs,
};
use anyhow::{Context, Result, bail, ensure};
use miobridge_core::{StateStore, nodes::DeploymentError};
use miobridge_protocol::{iso_now, iso_time, now_ms};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use uuid::Uuid;

fn text<'a>(item: &'a Value, key: &str) -> Result<&'a str> {
    item[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("部署任务缺少必要字段: {key}"))
}
fn key(id: &str) -> Result<String> {
    Ok(format!("deployment-tasks/{}.json", id_part(id)?))
}
fn prefix(id: &str) -> Result<String> {
    Ok(format!("deployment-events/{}/", id_part(id)?))
}
fn active(item: &Value) -> bool {
    matches!(item["status"].as_str(), Some("pending" | "running"))
}

fn normalize(item: &Value) -> Result<Value> {
    let id = id_part(text(item, "taskId")?)?;
    let node = id_part(text(item, "nodeId")?)?;
    let component = component(text(item, "component")?)?;
    let operation = operation(text(item, "operation")?)?;
    let step = match text(item, "step")? {
        "preflight" => "prechecking",
        "install" => "installing",
        "configure" => "configuring",
        "verify" => "postchecking",
        other => other,
    };
    let started = item["startedAt"].as_i64().unwrap_or_else(now_ms);
    let mut out = json!({
        "taskId":id,"nodeId":node,"component":component,"operation":operation,"step":step,"status":text(item,"status")?,
        "idempotencyKey":item["idempotencyKey"].as_str().unwrap_or(id),
        "message":item["message"].as_str().unwrap_or_default(),"progress":item["progress"].as_u64().unwrap_or(0),
        "actorRole":item["actorRole"].as_str().unwrap_or("admin"),"options":options(&item["options"]),
        "startedAt":started,"createdAt":item["createdAt"].as_str().map(String::from).unwrap_or_else(||iso_time(started))
    });
    for field in [
        "finishedAt",
        "beforeVersion",
        "afterVersion",
        "retryOf",
        "errorCode",
        "diagnostics",
    ] {
        if !item[field].is_null() {
            out[field] = item[field].clone();
        }
    }
    Ok(out)
}
fn options(input: &Value) -> Value {
    json!({"preserveData":input["preserveData"]!=false,"preserveConfig":input["preserveConfig"]!=false})
}
fn failure(e: &anyhow::Error) -> Value {
    if let Some(failed) = e.downcast_ref::<DeploymentError>() {
        json!({"errorCode":failed.code,"diagnostics":failed.diagnostics})
    } else if e.to_string().contains("TASK_TIMEOUT") {
        json!({"errorCode":"TASK_TIMEOUT"})
    } else {
        json!({"errorCode":"DEPLOYMENT_FAILED"})
    }
}
type Queues = Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>;
#[derive(Clone)]
pub struct Deployments {
    pub remote: Remote,
    pub jobs: Jobs,
    startup: Arc<OnceCell<()>>,
    queues: Queues,
    #[cfg(feature = "test-support")]
    pub hold: Option<tokio::sync::watch::Receiver<String>>,
}
impl Deployments {
    pub fn new(remote: Remote, jobs: Jobs) -> Self {
        Self {
            remote,
            jobs,
            startup: Default::default(),
            queues: Default::default(),
            #[cfg(feature = "test-support")]
            hold: None,
        }
    }
    fn state(&self) -> &StateStore {
        &self.remote.core.state
    }
    fn queue(&self, node: &str) -> Arc<AsyncMutex<()>> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues.retain(|_, v| v.strong_count() > 0);
        let entry = queues.entry(node.into()).or_default();
        entry.upgrade().unwrap_or_else(|| {
            let mutex = Arc::new(AsyncMutex::new(()));
            *entry = Arc::downgrade(&mutex);
            mutex
        })
    }
    pub async fn get(&self, id: &str) -> Result<Option<Value>> {
        let Some(item) = self.state().read::<Value>(&key(id)?).await? else {
            return Ok(None);
        };
        let value = normalize(&item)?;
        ensure!(value["taskId"] == id, "部署任务记录 ID 不匹配");
        Ok(Some(value))
    }
    pub async fn require(&self, id: &str) -> Result<Value> {
        self.get(id)
            .await?
            .with_context(|| format!("部署任务 {id} 不存在"))
    }
    async fn save(&self, task: &Value) -> Result<()> {
        let state = self.state();
        let id = text(task, "taskId")?;
        let path = key(id)?;
        let events = prefix(id)?;
        let counter = state
            .keys(&events)
            .await?
            .into_iter()
            .filter_map(|key| {
                key.strip_prefix(&events)?
                    .strip_suffix(".json")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .context("任务事件计数超限")?;
        let index = format!("{counter:08}");
        let mut event = json!({"eventId":index,"timestamp":iso_now()});
        for f in [
            "taskId",
            "nodeId",
            "component",
            "step",
            "status",
            "progress",
            "message",
        ] {
            event[f] = task[f].clone();
        }
        state
            .write(&format!("{events}{index}.json"), &event)
            .await?;
        state.write(&path, task).await?;
        if task["status"] == "error" {
            self.remote.core.notifications.notify(
                "deployment.failed",
                format!(
                    "服务器 {} 的 {} 部署失败，请查看任务日志",
                    text(task, "nodeId")?,
                    text(task, "component")?
                ),
            );
        }
        Ok(())
    }
    pub async fn events(&self, id: &str, after: &str) -> Result<Vec<Value>> {
        let task = self.require(id).await?;
        let mut keys = self.state().keys(&prefix(id)?).await?;
        keys.sort();
        let mut events = vec![];
        for path in keys {
            if let Ok(Some(event)) = self.state().read::<Value>(&path).await
                && event["taskId"] == id
                && event["nodeId"] == task["nodeId"]
                && event["component"] == task["component"]
                && event["eventId"].as_str().is_some_and(|v| v > after)
            {
                events.push(event);
            }
        }
        Ok(events)
    }
    pub async fn log(&self, id: &str) -> Result<String> {
        Ok(self
            .events(id, "")
            .await?
            .iter()
            .map(|event| {
                let read = |key: &str| event[key].as_str().unwrap_or_default();
                format!(
                    "{} {} {} {}",
                    read("timestamp"),
                    read("status").to_uppercase(),
                    read("step"),
                    read("message")
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
    async fn scan(&self) -> Result<Vec<Value>> {
        let state = self.state();
        let retention = self.remote.core.config.load()?["deployment"]["task_retention_days"]
            .as_i64()
            .unwrap_or(30);
        let cutoff = now_ms().saturating_sub(retention.clamp(1, 36500) * 86_400_000);
        let mut output = vec![];
        for path in state.keys("deployment-tasks/").await? {
            let Some(id) = path
                .strip_prefix("deployment-tasks/")
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            let Ok(Some(task)) = self.get(id).await else {
                continue;
            };
            if !active(&task) && task["finishedAt"].as_i64().is_some_and(|ts| ts < cutoff) {
                state.delete(&path).await?;
                for event in state.keys(&prefix(id)?).await? {
                    state.delete(&event).await?;
                }
            } else {
                output.push(task);
            }
        }
        output.sort_by_key(|v| v["startedAt"].as_i64());
        Ok(output)
    }
    pub async fn recover(&self) -> Result<()> {
        self.startup
            .get_or_try_init(|| async {
                let _index = self.state().lock("deployment-index").await?;
                self.recover_agents().await?;
                for task in self.scan().await? {
                    let id = text(&task, "taskId")?;
                    if task["status"] == "running" {
                        // A second controller must not mark a still-running owner
                        // as interrupted, even with a shared Redis state store.
                        if let Ok(Ok(_owner)) = tokio::time::timeout(
                            std::time::Duration::from_millis(250),
                            self.state().lock(&format!("deployment-owner/{id}")),
                        )
                        .await
                        {
                            self.transition(
                                id,
                                "done",
                                "error",
                                "任务因服务重启或执行超时而中断，可使用相同参数重试",
                                100,
                                json!({"errorCode":"TASK_INTERRUPTED"}),
                            )
                            .await?;
                        }
                    } else if task["status"] == "pending" {
                        self.spawn(id, text(&task, "nodeId")?);
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await?;
        Ok(())
    }
    pub async fn list(&self, nodes: &[&str]) -> Result<Value> {
        self.recover().await?;
        let mut result = json!({});
        for item in self.scan().await? {
            if nodes.is_empty() || nodes.contains(&text(&item, "nodeId")?) {
                let id = text(&item, "taskId")?.to_owned();
                result[id] = item;
            }
        }
        Ok(result)
    }
    pub async fn start(
        &self,
        node: &str,
        kind: &str,
        action: &str,
        input: &Value,
    ) -> Result<Value> {
        id_part(node)?;
        component(kind)?;
        operation(action)?;
        ensure!(
            kind != "mihomo" || node == "local",
            "mihomo 仅用于主控本机转换，无需在子服务器安装"
        );
        self.recover().await?;
        let _index = self.state().lock("deployment-index").await?;
        self.remote.core.repository.find(node).await?;
        let request = input["idempotencyKey"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        ensure!(request.len() <= 512, "幂等键过长");
        for item in self.scan().await?.iter().filter(|v| v["nodeId"] == node) {
            if item["component"] == kind
                && item["idempotencyKey"] == request
                && item["operation"] == action
            {
                return Ok(json!({"taskId":item["taskId"]}));
            }
            if active(item) {
                if item["component"] == kind {
                    bail!(
                        "{node} 的 {kind} 已有进行中的任务 {}",
                        text(item, "taskId")?
                    );
                }
                ensure!(
                    !((kind == "agent" && action == "uninstall")
                        || (item["component"] == "agent" && item["operation"] == "uninstall")),
                    "Agent 卸载与节点 {node} 的其他部署任务互斥"
                );
            }
        }
        let id = Uuid::new_v4().to_string();
        let started = now_ms();
        let mut task = json!({"taskId":id,"idempotencyKey":request,"nodeId":node,"component":kind,"operation":action,
            "step":"queued","status":"pending","message":"任务已进入部署队列","progress":0,"actorRole":"admin",
            "options":options(&input["options"]),"startedAt":started,"createdAt":iso_time(started)});
        if let Some(previous) = input["retryOf"].as_str() {
            task["retryOf"] = id_part(previous)?.into();
        }
        self.save(&task).await?;
        self.spawn(&id, node);
        Ok(json!({"taskId":id}))
    }
    pub async fn cancel(&self, id: &str) -> Result<Value> {
        let _guard = self.state().lock(&key(id)?).await?;
        let mut task = self.require(id).await?;
        ensure!(
            task["status"] == "pending"
                || (task["status"] == "running" && task["step"] == "prechecking"),
            "任务仅能在排队或预检阶段取消"
        );
        merge(
            &mut task,
            json!({"step":"done","status":"cancelled","message":"任务已取消，未继续执行远端写入","finishedAt":now_ms()}),
        );
        self.save(&task).await?;
        Ok(task)
    }
    pub async fn retry(&self, id: &str) -> Result<Value> {
        let task = self.require(id).await?;
        ensure!(
            matches!(task["status"].as_str(), Some("error" | "cancelled")),
            "只有失败或已取消任务可以重试"
        );
        self.start(
            text(&task, "nodeId")?,
            text(&task, "component")?,
            text(&task, "operation")?,
            &json!({"options":task["options"],"retryOf":id}),
        )
        .await
    }
    async fn transition(
        &self,
        id: &str,
        step: &str,
        status: &str,
        message: &str,
        progress: u8,
        patch: Value,
    ) -> Result<bool> {
        let _guard = self.state().lock(&key(id)?).await?;
        let mut item = self.require(id).await?;
        if !active(&item) {
            return Ok(false);
        }
        merge(&mut item, patch);
        merge(
            &mut item,
            json!({"step":step,"status":status,"message":message,"progress":progress}),
        );
        if !active(&item) {
            item["finishedAt"] = now_ms().into();
        }
        self.save(&item).await?;
        Ok(true)
    }
}
