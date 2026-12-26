use super::Node;
use crate::{StateStore, digest, logs::redact, state::StateLock};
use anyhow::{Result, anyhow, bail, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warning,
    Fail,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub key: String,
    pub label: String,
    pub status: CheckStatus,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    pub repairable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub node_id: String,
    pub checked_at: String,
    pub service_mode: String,
    pub runtime_user: String,
    pub version: String,
    pub healthy: bool,
    pub checks: Vec<DiagnosticCheck>,
}
impl DiagnosticReport {
    pub fn repairable(&self, key: &str) -> bool {
        self.checks
            .iter()
            .any(|check| check.key == key && check.status == CheckStatus::Fail && check.repairable)
    }
    fn require_health(self, message: &str) -> Result<Self> {
        ensure!(
            self.healthy,
            "{message}：{}",
            self.checks
                .iter()
                .filter(|c| c.status == CheckStatus::Fail)
                .map(|c| format!("{}: {}", c.label, c.reason))
                .collect::<Vec<_>>()
                .join("；")
        );
        Ok(self)
    }
}

#[async_trait]
pub trait ServiceMigration: Send + Sync {
    async fn commit(&self) -> Result<()>;
    async fn rollback(&self) -> Result<()>;
}

#[async_trait]
pub trait MaintenancePort: Send + Sync {
    async fn inspect(&self, node: &Node) -> Result<DiagnosticReport>;
    async fn repair(&self, node: &Node, report: &DiagnosticReport) -> Result<()>;
    async fn begin_migration(&self, node: &Node, user: &str) -> Result<Box<dyn ServiceMigration>>;
    /// The mutation session must have closed before this signed public probe.
    async fn accept(&self, node: &Node, expected: &str) -> Result<()>;
}

#[derive(Clone)]
pub struct NodeLocks {
    state: StateStore,
    active: Arc<Mutex<HashSet<String>>>,
}
pub struct MutationGuard {
    locks: NodeLocks,
    id: String,
    _lease: Option<StateLock>,
}
impl Drop for MutationGuard {
    fn drop(&mut self) {
        self.locks
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}
impl NodeLocks {
    pub fn new(state: StateStore) -> Self {
        Self {
            state,
            active: Default::default(),
        }
    }
    pub async fn acquire(&self, id: &str) -> Result<MutationGuard> {
        ensure!(
            self.active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.into()),
            "节点正在部署或维护，请等待当前操作完成"
        );
        // Build the guard before awaiting the process-shared lock. Cancellation
        // while another process owns it must release our local reservation.
        let mut guard = MutationGuard {
            locks: self.clone(),
            id: id.into(),
            _lease: None,
        };
        guard._lease = Some(
            self.state
                .lock(&format!("node-mutation/{}", digest(id)))
                .await?,
        );
        Ok(guard)
    }
}

pub fn valid_runtime_user(name: &str) -> bool {
    let stripped = name.strip_suffix('$').unwrap_or(name);
    !name.eq_ignore_ascii_case("root")
        && stripped
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && stripped
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn clean(node: &Node, message: &str) -> String {
    redact(
        message,
        &[
            &node.secret,
            node.ssh["password"].as_str().unwrap_or_default(),
            node.ssh["privateKey"].as_str().unwrap_or_default(),
        ],
    )
}
#[derive(Clone)]
pub struct Maintenance {
    pub port: Arc<dyn MaintenancePort>,
    pub locks: NodeLocks,
}
impl Maintenance {
    pub async fn diagnose(&self, node: &Node) -> Result<DiagnosticReport> {
        let mut report = self
            .port
            .inspect(node)
            .await
            .map_err(|e| anyhow!(clean(node, &e.to_string())))?;
        report.version = clean(node, &report.version);
        for check in &mut report.checks {
            check.reason = clean(node, &check.reason);
            if let Some(text) = &mut check.suggestion {
                *text = clean(node, text);
            }
        }
        Ok(report)
    }
    pub async fn repair(&self, node: &Node) -> Result<DiagnosticReport> {
        let _guard = self.locks.acquire(&node.id).await?;
        let work = async {
            let before = self.diagnose(node).await?;
            if before
                .checks
                .iter()
                .any(|c| c.status == CheckStatus::Fail && c.repairable)
            {
                self.port.repair(node, &before).await?;
            }
            ensure!(
                !before.version.is_empty(),
                "无法确定 Agent 版本，请先安装或升级 Agent 后重新体检"
            );
            self.port.accept(node, &before.version).await?;
            self.diagnose(node)
                .await?
                .require_health("修复后的体检仍未通过")
        };
        work.await.map_err(|e| anyhow!(clean(node, &e.to_string())))
    }
    pub async fn migrate(&self, node: &Node, user: &str) -> Result<DiagnosticReport> {
        let _guard = self.locks.acquire(&node.id).await?;
        self.migrate_locked(node, user)
            .await
            .map_err(|e| anyhow!(clean(node, &e.to_string())))
    }
    async fn migrate_locked(&self, node: &Node, user: &str) -> Result<DiagnosticReport> {
        ensure!(valid_runtime_user(user), "请指定已存在的非 root 运行用户");
        let before = self.diagnose(node).await?;
        ensure!(
            before.service_mode != "system",
            "节点已经使用系统级服务，请使用体检或修复"
        );
        ensure!(
            !before.version.is_empty(),
            "无法确定 Agent 版本，请先安装或升级 Agent"
        );
        let handover = self.port.begin_migration(node, user).await?;
        let outcome: Result<DiagnosticReport> = async {
            self.port.accept(node, &before.version).await?;
            let after = self
                .diagnose(node)
                .await?
                .require_health("迁移后的系统级服务体检未通过")?;
            ensure!(
                after.service_mode == "system" && after.runtime_user == user,
                "迁移后的服务与目标用户不一致"
            );
            handover.commit().await?;
            Ok(after)
        }
        .await;
        let failed = match outcome {
            Ok(report) => return Ok(report),
            Err(e) => e,
        };
        let restored: Result<()> = async {
            handover.rollback().await?;
            if before
                .checks
                .iter()
                .any(|c| c.key == "running" && c.status == CheckStatus::Pass)
            {
                self.port.accept(node, &before.version).await?;
            }
            Ok(())
        }
        .await;
        match restored {
            Ok(()) => bail!("{failed}；已恢复迁移前的用户级服务"),
            Err(e) => bail!("{failed}；回滚失败：{e}"),
        }
    }
}
