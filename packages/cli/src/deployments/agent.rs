use super::{Deployments, active, failure, merge, text};
use crate::{id_part, remote::Connection};
use anyhow::{Result, ensure};
use miobridge_core::{
    logs::redact,
    nodes::{DeploymentError, Node, validate_kernels},
};
use miobridge_protocol::{Kernel, VERSION, iso_now, now_ms};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

pub(super) fn path(node: &str) -> Result<String> {
    Ok(format!("deployment-progress/{}.json", id_part(node)?))
}
struct Run {
    app: Deployments,
    node: Node,
    record: Value,
    key: String,
}
impl Deployments {
    pub async fn progress(&self, id: &str) -> Result<Option<Value>> {
        let key = path(id)?;
        let Some(item) = self.state().read::<Value>(&key).await? else {
            return Ok(None);
        };
        if item["nodeId"] != id {
            return Ok(None);
        }
        if !active(&item)
            && item["startedAt"]
                .as_i64()
                .is_some_and(|started| started < now_ms() - 600_000)
        {
            self.state().delete(&key).await?;
            return Ok(None);
        }
        Ok(Some(item))
    }
    pub async fn all_progress(&self, ids: &[&str]) -> Result<Value> {
        let mut result = json!({});
        for file in self.state().keys("deployment-progress/").await? {
            let Some(node) = file
                .strip_prefix("deployment-progress/")
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            if (ids.is_empty() || ids.contains(&node))
                && let Some(item) = self.progress(node).await?
            {
                result[node] = item;
            }
        }
        Ok(result)
    }
    pub(super) async fn recover_agents(&self) -> Result<()> {
        let records = self.all_progress(&[]).await?;
        for (node_id, item) in records.as_object().unwrap() {
            if !active(item) {
                continue;
            }
            let Ok(Ok(_guard)) = tokio::time::timeout(
                Duration::from_millis(250),
                self.remote.locks.acquire(node_id),
            )
            .await
            else {
                continue;
            };
            let Some(mut current) = self.progress(node_id).await? else {
                continue;
            };
            if !active(&current) || current["deploymentId"] != item["deploymentId"] {
                continue;
            }
            merge(
                &mut current,
                json!({"status":"error","message":"部署因服务重启而中断，可使用相同节点重试","errorCode":"TASK_INTERRUPTED"}),
            );
            self.state().write(&path(node_id)?, &current).await?;
            if self.remote.core.repository.find(node_id).await.is_ok() {
                self.remote
                    .core
                    .repository
                    .update(node_id, |node| {
                        if node.agent["deploymentId"] == item["deploymentId"] {
                            node.agent["status"] = "error".into();
                        }
                        Ok(())
                    })
                    .await?;
            }
        }
        Ok(())
    }
    pub async fn start_agent(&self, id: &str, kernels: Option<&Value>) -> Result<Value> {
        self.recover().await?;
        let guard = self.remote.locks.acquire(id).await?;
        let run = self.begin_agent(id, kernels).await?;
        let result = json!({"deploymentId":run.record["deploymentId"]});
        tokio::spawn(async move {
            let _guard = guard;
            let _ = run.execute().await;
        });
        Ok(result)
    }
    pub(super) async fn deploy_agent_locked(&self, id: &str) -> Result<()> {
        self.begin_agent(id, None).await?.execute().await
    }
    async fn begin_agent(&self, id: &str, kernels: Option<&Value>) -> Result<Run> {
        let mut node = self.remote.core.repository.find(id).await?;
        if let Some(values) = kernels {
            let mut desired = validate_kernels(values, true)?;
            for kernel in &mut desired {
                if let Some(path) = node
                    .kernels
                    .iter()
                    .find(|k| k.kind == kernel.kind)
                    .and_then(|k| k.config_path.clone())
                {
                    kernel.config_path = Some(path);
                }
            }
            node.kernels = desired;
        }
        let deployment_id = Uuid::new_v4().to_string();
        let key = path(id)?;
        let record = json!({"nodeId":id,"deploymentId":deployment_id,"step":"connect","status":"pending",
            "message":"等待 SSH 连接","progress":0,"startedAt":now_ms()});
        self.state().write(&key, &record).await?;
        let updated = self
            .remote
            .core
            .repository
            .update(id, |current| {
                let agent = &mut current.agent;
                if !agent.is_object() {
                    *agent = json!({});
                }
                if !agent["deployed"].is_boolean() {
                    agent["deployed"] = false.into();
                }
                if !agent["version"].is_string() {
                    agent["version"] = "".into();
                }
                if !agent["lastDeploy"].is_string() {
                    agent["lastDeploy"] = "".into();
                }
                agent["port"] = current.port.into();
                agent["status"] = "deploying".into();
                agent["deploymentId"] = deployment_id.into();
                Ok(())
            })
            .await;
        if let Err(e) = updated {
            self.state().delete(&key).await?;
            return Err(e);
        }
        self.remote.core.aggregation.invalidate(None).await;
        Ok(Run {
            app: self.clone(),
            node,
            record,
            key,
        })
    }
}

impl Run {
    async fn persist(&self) -> Result<()> {
        let store = self.app.state();
        let _lock = store.lock(&self.key).await?;
        let current = store.read::<Value>(&self.key).await?;
        ensure!(
            current.is_some_and(|v| v["deploymentId"] == self.record["deploymentId"]),
            "节点当前部署 ID 已变化"
        );
        store.write(&self.key, &self.record).await
    }
    async fn emit(&mut self, step: &str, progress: u8, message: &str) -> Result<()> {
        merge(
            &mut self.record,
            json!({"status":"running","step":step,"progress":progress,"message":message}),
        );
        self.persist().await
    }
    async fn install(&mut self, ssh: &Connection) -> Result<Vec<Kernel>> {
        self.emit("connect", 15, "SSH 连接成功").await?;
        let runtime = ssh.runtime().await?;
        let mut monitored = vec![];
        for mut kernel in self.node.kernels.clone() {
            self.emit("kernel", 25, &format!("检查 {} 内核", kernel.kind))
                .await?;
            let detected = ssh.detect_kernel(&kernel.kind).await?;
            let path = kernel
                .config_path
                .clone()
                .unwrap_or_else(|| kernel.default_path());
            if detected["installed"] == true
                && runtime
                    .as_agent(ssh, &format!("test -r {}", crate::remote::quote(&path)))
                    .await?
                    .code
                    == 0
            {
                kernel.config_path = Some(path);
                monitored.push(kernel);
            }
        }
        self.emit(
            "kernel",
            50,
            &format!(
                "{} 个已安装且可读的内核将由 Agent 监控，未安装内核不会自动安装",
                monitored.len()
            ),
        )
        .await?;
        self.emit("agent", 60, "下载并安装已校验 Agent").await?;
        let mut active = self.node.clone();
        active.kernels = monitored.clone();
        ssh.install_agent(&active, &runtime).await?;
        self.emit("agent", 80, "Agent 已安装").await?;
        self.emit("start", 85, "启动 Agent 服务").await?;
        if let Err(e) = ssh.start_agent(&runtime).await {
            let evidence = tokio::time::timeout(
                self.app.remote.acceptance.diagnostic_timeout,
                ssh.evidence(),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
            return Err(DeploymentError::startup(
                e.to_string(),
                evidence,
                &[&self.node.secret, &ssh.target.credential],
            )
            .into());
        }
        self.emit("start", 92, "Agent 已启动").await?;
        self.emit(
            "verify",
            95,
            "断开部署会话，等待稳定期并验收公开健康接口与版本",
        )
        .await?;
        Ok(monitored)
    }
    async fn deploy(&mut self) -> Result<()> {
        self.emit("connect", 5, "正在建立 SSH 连接").await?;
        let ssh = self.app.remote.open(&self.node).await?;
        let mut target = ssh.target.clone();
        if self.node.ssh.is_object() {
            self.node.ssh["hostKey"] = target.host_key.clone().into();
        }
        let installed = self.install(&ssh).await;
        let monitored = ssh.finish(installed).await?;
        target.node.kernels = monitored;
        self.app.remote.accept_agent(&target, VERSION).await?;
        self.emit("verify", 98, "Agent 断线存活与版本验收通过")
            .await?;
        self.node.kernels = target.node.kernels;
        self.finish_profile(true).await?;
        merge(
            &mut self.record,
            json!({"step":"done","progress":100,"status":"success","message":format!("Agent 已部署到节点 {}",self.node.name)}),
        );
        self.persist().await
    }
    async fn finish_profile(&self, success: bool) -> Result<()> {
        let expected = text(&self.record, "deploymentId")?;
        self.app
            .remote
            .core
            .repository
            .update(&self.node.id, |current| {
                ensure!(
                    current.agent["deploymentId"] == expected
                        && current.host == self.node.host
                        && current.port == self.node.port
                        && current.secret == self.node.secret,
                    "节点已更改，跳过已过期的部署结果"
                );
                if current.ssh.is_object() && self.node.ssh["hostKey"].is_string() {
                    current.ssh["hostKey"] = self.node.ssh["hostKey"].clone();
                }
                if success {
                    current.kernels = self.node.kernels.clone();
                    current.agent["version"] = VERSION.into();
                    current.agent["deployed"] = true.into();
                }
                current.agent["lastDeploy"] = iso_now().into();
                current.agent["status"] = if success { "running" } else { "error" }.into();
                Ok(())
            })
            .await?;
        self.app
            .remote
            .core
            .aggregation
            .invalidate(Some(&self.node.id))
            .await;
        if success {
            self.app.jobs.sources_changed();
        }
        Ok(())
    }
    async fn execute(mut self) -> Result<()> {
        if let Err(e) = self.deploy().await {
            let _ = self.finish_profile(false).await;
            let message = match self.app.remote.target(&self.node).await {
                Ok(target) => target.clean(&e.to_string()),
                Err(_) => redact(&e.to_string(), &[&self.node.secret]),
            };
            merge(&mut self.record, failure(&e));
            self.record["status"] = "error".into();
            self.record["message"] = message.into();
            self.persist().await?;
            return Err(e);
        }
        Ok(())
    }
}
