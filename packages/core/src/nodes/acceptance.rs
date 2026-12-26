//! Public, signed Agent acceptance. Callers close the mutation connection before
//! invoking this check. Reconnecting for diagnostics is limited to failures.
use super::{AgentClient, Node};
use crate::logs::redact;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, future::Future, time::Duration};
use tokio::time::{sleep, timeout};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentDiagnostics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linger_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port_conflict: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic_error: Option<String>,
}

#[derive(Debug)]
pub struct DeploymentError {
    pub code: &'static str,
    pub diagnostics: DeploymentDiagnostics,
    reason: &'static str,
}
impl fmt::Display for DeploymentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {}",
            self.reason,
            self.diagnostics.health_error.as_deref().unwrap_or_default()
        )?;
        if let Some(log) = &self.diagnostics.journal {
            write!(f, "\n{log}")?;
        }
        Ok(())
    }
}
impl std::error::Error for DeploymentError {}

impl DeploymentError {
    pub fn startup(
        error: String,
        mut diagnostics: DeploymentDiagnostics,
        sensitive: &[&str],
    ) -> Self {
        let lower = error.to_lowercase();
        if lower.contains("eaddrinuse") || lower.contains("address already in use") {
            diagnostics.port_conflict = Some(true);
        }
        if lower.contains("linger") || lower.contains("持久运行") {
            diagnostics.linger_enabled = Some(false);
        }
        let mut failure = Self::new(error, diagnostics, sensitive);
        if failure.code == "HEALTH_UNREACHABLE" {
            failure.code = "SERVICE_NOT_STARTED";
            failure.reason = "Agent 服务启动失败";
        }
        failure
    }
    fn new(error: String, mut diagnostics: DeploymentDiagnostics, sensitive: &[&str]) -> Self {
        let (code, reason) = if error.starts_with("UNHEALTHY:") {
            ("UNHEALTHY", "Agent 健康状态异常，请检查服务日志")
        } else if error.starts_with("VERSION_MISMATCH:") {
            (
                "VERSION_MISMATCH",
                "Agent 版本不符，请检查运行中的二进制和服务路径",
            )
        } else if diagnostics.port_conflict == Some(true) {
            (
                "PORT_CONFLICT",
                "Agent 端口冲突，请释放监听端口或修改 Agent 端口",
            )
        } else if diagnostics.linger_enabled == Some(false) {
            (
                "LINGER_DISABLED",
                "Linger 未启用，请启用运行用户的持久服务后重试",
            )
        } else if diagnostics
            .service_state
            .as_ref()
            .is_some_and(|s| !s.is_empty() && s != "active")
        {
            (
                "SERVICE_NOT_STARTED",
                "Agent 服务未启动或已退出，请检查服务日志并修复启动错误",
            )
        } else if error == "请求超时" {
            (
                "HEALTH_TIMEOUT",
                "公开健康接口超时，请检查防火墙、监听端口和网络连通性",
            )
        } else {
            (
                "HEALTH_UNREACHABLE",
                "断开 SSH 后公开健康接口不可达，请检查服务状态和网络连通性",
            )
        };
        diagnostics.health_error = Some(error);
        for text in [
            &mut diagnostics.service_state,
            &mut diagnostics.journal,
            &mut diagnostics.health_error,
            &mut diagnostics.diagnostic_error,
        ]
        .into_iter()
        .flatten()
        {
            *text = redact(text, sensitive);
        }
        Self {
            code,
            reason,
            diagnostics,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Acceptance {
    pub stabilization: Duration,
    pub health_timeout: Duration,
    pub diagnostic_timeout: Duration,
}
impl Default for Acceptance {
    fn default() -> Self {
        Self {
            stabilization: Duration::from_secs(2),
            health_timeout: Duration::from_secs(10),
            diagnostic_timeout: Duration::from_secs(5),
        }
    }
}
impl Acceptance {
    pub async fn verify(
        &self,
        client: &AgentClient,
        node: &Node,
        expected: &str,
        secrets: &[&str],
        diagnose: impl Future<Output = Result<DeploymentDiagnostics>>,
    ) -> Result<Value> {
        if !self.stabilization.is_zero() {
            sleep(self.stabilization).await;
        }
        let failed = match client.verify(node, expected, self.health_timeout).await {
            Ok(health) => return Ok(health),
            Err(e) => e.to_string(),
        };
        let diagnostics = match timeout(self.diagnostic_timeout, diagnose).await {
            Ok(Ok(observed)) => observed,
            Ok(Err(e)) => DeploymentDiagnostics {
                diagnostic_error: Some(e.to_string()),
                ..Default::default()
            },
            Err(_) => DeploymentDiagnostics {
                diagnostic_error: Some("SSH 诊断超时".into()),
                ..Default::default()
            },
        };
        let mut sensitive = secrets.to_vec();
        sensitive.push(&node.secret);
        if let Some(pass) = node.ssh["password"].as_str() {
            sensitive.push(pass);
        }
        Err(DeploymentError::new(failed, diagnostics, &sensitive).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    fn deadline() -> Acceptance {
        Acceptance {
            stabilization: Duration::ZERO,
            health_timeout: Duration::from_millis(50),
            diagnostic_timeout: Duration::from_millis(10),
        }
    }
    #[tokio::test]
    async fn bounded_diagnostics_cannot_hide_timeouts_and_version_errors() {
        let mut node = Node::local().unwrap();
        node.secret = "secret-value".into();
        for (reply, code) in [
            (None, "HEALTH_TIMEOUT"),
            (
                Some(json!({"status":"healthy","version":"v1"})),
                "VERSION_MISMATCH",
            ),
            (Some(Value::Null), "UNHEALTHY"),
            (Some(json!({"status":"bad"})), "UNHEALTHY"),
        ] {
            let client = AgentClient::with_transport(Arc::new(move |_, path| {
                assert_eq!(path, "/health");
                let value = reply.clone();
                Box::pin(async move {
                    match value {
                        Some(v) => Ok(v),
                        None => std::future::pending().await,
                    }
                })
            }))
            .unwrap();
            let err = deadline()
                .verify(&client, &node, "v2", &[], std::future::pending())
                .await
                .unwrap_err();
            let structured = err.downcast_ref::<DeploymentError>().unwrap();
            assert_eq!(structured.code, code);
            assert_eq!(
                structured.diagnostics.diagnostic_error.as_deref(),
                Some("SSH 诊断超时")
            );
        }
    }
    #[tokio::test]
    async fn successful_acceptance_does_not_open_a_diagnostic_connection() {
        let client = AgentClient::with_transport(Arc::new(|_, _| {
            Box::pin(async { Ok(json!({"status":"healthy","version":"v2"})) })
        }))
        .unwrap();
        let result = deadline()
            .verify(&client, &Node::local().unwrap(), "v2", &[], async {
                panic!("must not run")
            })
            .await
            .unwrap();
        assert_eq!(result["version"], "v2");
    }
    #[test]
    fn deployment_evidence_is_prioritized_and_secrets_are_removed() {
        for (conflict, linger, state, code) in [
            (true, false, "failed", "PORT_CONFLICT"),
            (false, false, "inactive", "LINGER_DISABLED"),
            (false, true, "failed", "SERVICE_NOT_STARTED"),
            (false, true, "active", "HEALTH_UNREACHABLE"),
        ] {
            let diagnostics = DeploymentDiagnostics {
                port_conflict: Some(conflict),
                linger_enabled: Some(linger),
                service_state: Some(state.into()),
                journal: Some("exit ssh-pass agent-key password=12345".into()),
                ..Default::default()
            };
            let err = DeploymentError::new(
                "ECONNREFUSED".into(),
                diagnostics,
                &["ssh-pass", "agent-key"],
            );
            assert_eq!(err.code, code);
            assert_eq!(
                err.diagnostics.journal.as_deref(),
                Some("exit [redacted] [redacted] password=[redacted]")
            );
        }
    }
}
