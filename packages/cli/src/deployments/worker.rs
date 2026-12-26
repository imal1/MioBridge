use super::{Deployments, active, failure, text};
use anyhow::{Result, ensure};
use miobridge_core::logs::redact;
use miobridge_protocol::Kernel;
use serde_json::{Value, json};
use std::time::Duration;

impl Deployments {
    #[cfg(feature = "test-support")]
    async fn wait_at(&self, step: &str) -> Result<()> {
        if let Some(mut control) = self.hold.clone() {
            control.wait_for(|stage| stage != step).await?;
        }
        Ok(())
    }
    pub(super) fn spawn(&self, id: &str, node: &str) {
        let app = self.clone();
        let id = id.to_owned();
        let queue = self.queue(node);
        tokio::spawn(async move {
            let _turn = queue.lock().await;
            let _owner = match app.state().lock(&format!("deployment-owner/{id}")).await {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("无法锁定部署任务 {id}: {e}");
                    return;
                }
            };
            let Ok(Some(task)) = app.get(&id).await else {
                return;
            };
            if task["status"] != "pending" {
                return;
            }
            let seconds = app
                .remote
                .core
                .config
                .load()
                .ok()
                .and_then(|c| c["deployment"]["task_timeout_ms"].as_u64())
                .unwrap_or(1_800_000);
            let result = tokio::time::timeout(
                Duration::from_millis(seconds.clamp(1, 86_400_000)),
                app.run(&task),
            )
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "TASK_TIMEOUT: 部署任务超时，请检查服务器状态后重试"
                ))
            });
            if let Err(e) = result {
                let mut message = redact(&e.to_string(), &[]);
                if let Some(node_id) = task["nodeId"].as_str()
                    && let Ok(node) = app.remote.core.repository.find(node_id).await
                {
                    message = if let Ok(target) = app.remote.target(&node).await {
                        target.clean(&message)
                    } else {
                        redact(&message, &[&node.secret])
                    };
                    if task["component"] == "agent" && message.contains("TASK_TIMEOUT") {
                        let _ = app.interrupt_agent(node_id).await;
                    }
                }
                if let Err(err) = app
                    .transition(&id, "done", "error", &message, 100, failure(&e))
                    .await
                {
                    eprintln!("无法保存部署失败状态 {id}: {err}");
                }
            }
        });
    }
    async fn version(&self, id: &str, kind: &str) -> Result<Option<String>> {
        let doc = if kind == "agent" {
            self.remote.core.repository.find(id).await?.agent
        } else {
            self.remote
                .component_locked(id, kind, "detect", &Value::Null)
                .await?
        };
        Ok(doc["version"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from))
    }
    async fn run(&self, task: &Value) -> Result<()> {
        #[cfg(feature = "test-support")]
        self.wait_at("queued").await?;
        let id = text(task, "taskId")?;
        let node = text(task, "nodeId")?;
        let kind = text(task, "component")?;
        let action = text(task, "operation")?;
        ensure!(
            kind != "mihomo" || node == "local",
            "mihomo 仅用于主控本机转换"
        );
        let options = &task["options"];
        let _guard = self.remote.locks.acquire(node).await?;
        if !active(&self.require(id).await?) {
            return Ok(());
        }
        let mut before = json!({});
        if let Ok(Some(version)) = self.version(node, kind).await {
            before["beforeVersion"] = version.into();
        }
        if !self
            .transition(
                id,
                "prechecking",
                "running",
                "检查 SSH、架构与目标状态",
                10,
                before,
            )
            .await?
        {
            return Ok(());
        }
        self.remote.core.repository.find(node).await?;
        let uninstall = action == "uninstall";
        let (step, progress, message) = match (kind, action) {
            ("agent", "uninstall") => ("installing", 45, "停止服务并卸载 Agent".to_owned()),
            ("agent", _) => ("downloading", 30, "下载并校验 Agent 发布包".into()),
            ("mihomo", "uninstall") => ("installing", 45, "卸载 mihomo".into()),
            ("mihomo", _) => ("downloading", 35, "下载、校验并原子安装 mihomo".into()),
            (_, "uninstall") => ("installing", 45, format!("卸载 {kind}")),
            _ => {
                let verb = match action {
                    "repair" => "修复",
                    "reinstall" => "重装",
                    "upgrade" => "升级",
                    _ => "安装",
                };
                ("installing", 55, format!("使用 233boy 脚本{verb} {kind}"))
            }
        };
        // The same record lock is used by cancel. This is the final gate
        // before the first mutation; a cancelled task cannot resume writes.
        if !self
            .transition(id, step, "running", &message, progress, Value::Null)
            .await?
        {
            return Ok(());
        }
        if kind == "agent" && !uninstall {
            self.transition(
                id,
                "installing",
                "running",
                "安装并启动 Agent",
                55,
                Value::Null,
            )
            .await?;
            #[cfg(feature = "test-support")]
            self.wait_at("installing").await?;
            self.deploy_agent_locked(node).await?;
        } else {
            #[cfg(feature = "test-support")]
            self.wait_at(step).await?;
            let detected = self
                .remote
                .component_locked(node, kind, action, options)
                .await?;
            if !matches!(kind, "agent" | "mihomo") {
                let current = self.remote.core.repository.find(node).await?;
                let was_monitored = current.kernels.iter().any(|k| k.kind == kind);
                if current.agent["deployed"] == true && was_monitored == uninstall {
                    let mut kernels = current.kernels.clone();
                    let message = if uninstall {
                        kernels.retain(|k| k.kind != kind);
                        format!("从 Agent 监控中移除 {kind}")
                    } else {
                        kernels.push(Kernel {
                            kind: kind.into(),
                            config_path: Some(text(&detected, "defaultConfigPath")?.into()),
                        });
                        format!("将 {kind} 加入 Agent 监控")
                    };
                    self.transition(id, "configuring", "running", &message, 78, Value::Null)
                        .await?;
                    self.remote.configure_locked(&current, kernels).await?;
                }
            }
        }
        self.transition(
            id,
            "postchecking",
            "running",
            "验证安装结果与运行状态",
            92,
            Value::Null,
        )
        .await?;
        let mut after = json!({});
        let verified = if kind == "agent" {
            let node = self.remote.core.repository.find(node).await?;
            ensure!(node.agent["deployed"] == !uninstall, "Agent 部署后验证失败");
            node.agent
        } else {
            let doc = self
                .remote
                .component_locked(node, kind, "detect", &Value::Null)
                .await?;
            ensure!(doc["installed"] == !uninstall, "{kind} 部署后验证失败");
            doc
        };
        if !uninstall && let Some(v) = verified["version"].as_str().filter(|s| !s.is_empty()) {
            after["afterVersion"] = v.into();
        }
        self.remote.core.aggregation.invalidate(Some(node)).await;
        self.jobs.sources_changed();
        self.transition(
            id,
            "done",
            "success",
            &format!("{kind} {action} 已完成并通过验证"),
            100,
            after,
        )
        .await?;
        Ok(())
    }
    async fn interrupt_agent(&self, node: &str) -> Result<()> {
        let Some(mut record) = self.progress(node).await? else {
            return Ok(());
        };
        if !active(&record) {
            return Ok(());
        }
        self.remote
            .core
            .repository
            .update(node, |item| {
                ensure!(
                    item.agent["deploymentId"] == record["deploymentId"],
                    "部署已更替"
                );
                item.agent["status"] = "error".into();
                Ok(())
            })
            .await?;
        let key = super::agent::path(node)?;
        let _lock = self.state().lock(&key).await?;
        if self
            .progress(node)
            .await?
            .is_some_and(|p| p["deploymentId"] == record["deploymentId"])
        {
            record["status"] = "error".into();
            record["message"] = "部署超时，请检查服务器状态后重试".into();
            record["errorCode"] = "TASK_TIMEOUT".into();
            self.state().write(&key, &record).await?;
        }
        Ok(())
    }
}
