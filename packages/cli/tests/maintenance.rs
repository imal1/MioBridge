//! The Linux maintenance adapter is driven through its real SSH command
//! boundary. No commands are run against the developer's machine.
use anyhow::{Result, bail};
use async_trait::async_trait;
use miobridge::remote::{Output, Remote, Session, Target, Transport};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore,
    nodes::{AgentClient, CheckStatus, Node},
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct State {
    system: bool,
    live: usize,
    events: Vec<String>,
    fail: &'static str,
    drift: bool,
    linger: bool,
    active: bool,
    enabled: bool,
}
#[derive(Clone, Default)]
struct Mock(Arc<Mutex<State>>);
fn success(text: &str) -> Result<Output> {
    Ok(Output {
        stdout: text.into(),
        ..Default::default()
    })
}
fn failed(text: &str) -> Result<Output> {
    Ok(Output {
        code: 1,
        stderr: text.into(),
        ..Default::default()
    })
}

#[async_trait]
impl Transport for Mock {
    async fn connect(
        &self,
        target: &mut Target,
        _: Duration,
        _: Duration,
    ) -> Result<Box<dyn Session>> {
        let mut state = self.0.lock().unwrap();
        if state.fail == "ssh" {
            bail!("connection refused agent-secret");
        }
        target.user = "root".into();
        state.live += 1;
        Ok(Box::new(self.clone()))
    }
}
#[async_trait]
impl Session for Mock {
    async fn close(self: Box<Self>) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.events.push("disconnect".into());
        state.live -= 1;
        Ok(())
    }
    async fn run(&self, cmd: &str, _: Option<&str>) -> Result<Output> {
        let mut s = self.0.lock().unwrap();
        if cmd == "id -un" {
            return success("alice");
        }
        if cmd == "printf %s \"$HOME\"" {
            return success("/home/alice");
        }
        if cmd == "id -u" {
            return if s.fail == "privilege" {
                failed("sudo denied")
            } else {
                success("0")
            };
        }
        if cmd.starts_with("getent passwd") {
            return success("agent:x:1002:1002::/home/agent:/bin/bash");
        }
        if cmd.starts_with("test ! -e") {
            return if s.fail == "existing" {
                failed("existing unit")
            } else {
                success("")
            };
        }
        if cmd.starts_with("if test -f") && cmd.contains("miobridge-service.json") {
            if !s.system {
                return success("");
            }
            return success(
                &json!({"mode":"system","user":"agent","home":"/home/agent","managed":true,
                "sourceUser":"alice","sourceHome":"/home/alice",
                "binaryPath":"/home/agent/.config/miobridge/bin/miobridge-agent",
                "configPath":"/home/agent/.config/miobridge/agent/agent.yaml",
                "unitPath":"/etc/systemd/system/miobridge-agent.service"})
                .to_string(),
            );
        }
        if cmd.contains("loginctl show-user") {
            return success(if s.linger { "yes" } else { "no" });
        }
        if cmd.contains("loginctl enable-linger") {
            if s.fail == "repair" {
                return failed("denied agent-secret");
            }
            s.linger = true;
            s.events.push("linger".into());
            return success("");
        }
        if cmd.contains("show miobridge-agent.service") {
            return success(&format!(
                "UnitFileState={}\nActiveState={}\nNRestarts=0\nLoadState=loaded",
                if s.system || s.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                if s.system || s.active {
                    "active"
                } else {
                    "inactive"
                }
            ));
        }
        if s.system && (cmd.contains("--version") || cmd.contains("--check-config")) {
            assert!(cmd.starts_with("runuser -u 'agent' -- "), "{cmd}");
            assert!(cmd.contains("/home/agent/.config/miobridge/"));
            s.events.push("checked-as-agent".into());
        }
        if s.system && cmd.contains("test -r ") {
            assert!(cmd.starts_with("runuser -u 'agent' -- test -r "), "{cmd}");
            return if cmd.contains("ssh-only.json") {
                failed("permission denied")
            } else {
                success("")
            };
        }
        if cmd.contains("--version") {
            return success("1.2.12");
        }
        if cmd.contains("cmp -s") {
            return if s.drift {
                failed("drift")
            } else {
                success("")
            };
        }
        if cmd.contains(".agent.yaml.tmp.XXXXXX") {
            assert!(cmd.find("--check-config").unwrap() < cmd.find("mv ").unwrap());
            s.drift = false;
            s.events.push("replace-config".into());
            return success("");
        }
        if cmd.contains("port=0") {
            assert!(cmd.contains("/home/agent/.config/miobridge/agent/agent.yaml"));
            s.events.push("candidate".into());
            return success("49152");
        }
        if cmd.starts_with("for attempt") {
            let restored = cmd.contains(":3001/health");
            s.events.push(
                if restored {
                    "restored-health"
                } else {
                    "candidate-health"
                }
                .into(),
            );
            return success(&json!({"status":"healthy","version":if !restored&&s.fail=="version"{"0.0.0"}else{"1.2.12"}}).to_string());
        }
        if cmd.contains("未绑定回环地址") {
            s.events.push("check-loopback".into());
            return if s.fail == "public" {
                failed("public bind")
            } else {
                success("")
            };
        }
        if cmd.contains("原端口仍被其他进程占用") {
            if s.fail == "conflict" {
                return failed("port conflict");
            }
            s.system = true;
            s.events.push("system-start".into());
            return success("");
        }
        if cmd.contains("系统级 Agent 未停止") {
            s.events.push("rollback".into());
            if s.fail == "rollback" {
                return failed("system service could not stop");
            }
            s.system = false;
            return success("");
        }
        if cmd.contains("systemctl --user ") {
            for action in ["enable", "disable", "stop", "start", "restart"] {
                if cmd.contains(&format!("--user {action} miobridge-agent.service")) {
                    match action {
                        "enable" => s.enabled = true,
                        "disable" => s.enabled = false,
                        "stop" => s.active = false,
                        _ => s.active = true,
                    }
                    s.events.push(format!("old-{action}"));
                }
            }
        }
        success("")
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    node: Node,
    remote: Remote,
    mock: Mock,
}
impl Fixture {
    async fn new(fail: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut core =
            MioBridgeCore::new(RuntimePaths::new(dir.path()), StateStore::local(dir.path()))
                .unwrap();
        let mut node = Node::local().unwrap();
        node.secret = "agent-secret".into();
        node.agent = json!({"deployed":true,"version":"1.2.12","status":"running","lastDeploy":""});
        core.repository.add(node.clone()).await.unwrap();
        let mock = Mock(Arc::new(Mutex::new(State {
            active: true,
            enabled: true,
            linger: true,
            fail,
            ..Default::default()
        })));
        let status = mock.clone();
        core.agent = AgentClient::with_transport(Arc::new(move |_, path| {
            let state = status.clone();
            Box::pin(async move {
                assert_eq!(path, "/health");
                let mut state = state.0.lock().unwrap();
                assert_eq!(
                    state.live, 0,
                    "independent public acceptance requires SSH logout"
                );
                if state.system {
                    assert!(!state.active);
                    state.events.push("accepted".into());
                    if matches!(state.fail, "accept" | "rollback") {
                        bail!("lost public health agent-secret")
                    }
                } else {
                    state.events.push("public".into());
                }
                Ok(json!({"status":"healthy","version":"1.2.12"}))
            })
        }))
        .unwrap();
        let mut remote = Remote::new(Arc::new(core));
        remote.transport = Arc::new(mock.clone());
        remote.acceptance.stabilization = Duration::ZERO;
        Self {
            _dir: dir,
            node,
            remote,
            mock,
        }
    }
}
#[tokio::test]
async fn healthy_status_or_ssh_failure_is_independent_of_http() {
    for fail in ["", "ssh"] {
        let f = Fixture::new(fail).await;
        let report = f.remote.maintenance().diagnose(&f.node).await.unwrap();
        assert_eq!(report.healthy, fail.is_empty());
        assert_eq!(report.checks.last().unwrap().status, CheckStatus::Pass);
        assert!(!json!(report).to_string().contains("agent-secret"));
        if fail.is_empty() {
            assert_eq!(
                report
                    .checks
                    .iter()
                    .map(|c| c.key.as_str())
                    .collect::<Vec<_>>(),
                [
                    "ssh", "linger", "unit", "enabled", "running", "restarts", "version", "config",
                    "health"
                ]
            );
        }
    }
}
#[tokio::test]
async fn only_reported_defects_are_repaired_and_checked_again() {
    for fail in ["", "repair"] {
        let f = Fixture::new(fail).await;
        {
            let mut s = f.mock.0.lock().unwrap();
            s.linger = false;
            s.drift = true;
            s.active = false;
            s.enabled = false;
        }
        let result = f.remote.maintenance().repair(&f.node).await;
        if fail == "repair" {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("denied [redacted]")
            );
        } else {
            assert!(result.unwrap().healthy);
            let s = f.mock.0.lock().unwrap();
            assert!(s.active && s.enabled && s.linger && !s.drift);
            assert!(s.events.iter().any(|e| e == "replace-config"));
        }
    }
}
#[tokio::test]
async fn switch_over_observes_candidate_and_signed_acceptance_before_disabling_the_old_unit() {
    let f = Fixture::new("").await;
    let report = f
        .remote
        .maintenance()
        .migrate(&f.node, "agent")
        .await
        .unwrap();
    assert_eq!(report.service_mode, "system");
    let current = f.remote.core.repository.find("local").await.unwrap();
    assert_eq!(current.agent["runtimeUser"], "agent");
    let s = f.mock.0.lock().unwrap();
    let at = |key: &str| s.events.iter().position(|v| v == key).unwrap();
    assert!(at("candidate-health") < at("check-loopback"));
    assert!(at("check-loopback") < at("old-stop"));
    assert!(at("old-stop") < at("system-start"));
    assert!(at("system-start") < at("accepted"));
    assert!(at("accepted") < at("old-disable"));
    assert!(s.events.iter().filter(|s| *s == "checked-as-agent").count() >= 2);
    assert!(!s.enabled && s.system && s.live == 0);
}

#[tokio::test]
async fn migrated_monitoring_observes_the_service_users_file_permissions() -> Result<()> {
    let f = Fixture::new("").await;
    f.remote.maintenance().migrate(&f.node, "agent").await?;
    let change =
        |name: &str| json!({"enabled":true,"configPath":format!("/etc/sing-box/{name}.json")});
    f.remote
        .monitoring("local", &change("agent-only"), Some("sing-box"))
        .await?;
    let rejected = f
        .remote
        .monitoring("local", &change("ssh-only"), Some("sing-box"))
        .await
        .unwrap_err();
    assert!(rejected.to_string().contains("监控路径不可读"));
    let current = f.remote.core.repository.find("local").await?;
    assert_eq!(
        current.kernels[0].config_path.as_deref(),
        Some("/etc/sing-box/agent-only.json")
    );
    let s = f.mock.0.lock().unwrap();
    assert_eq!(
        s.events.iter().filter(|v| *v == "replace-config").count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn failed_preflight_does_not_touch_services_and_handover_failures_restore_them() {
    for fail in [
        "privilege",
        "existing",
        "public",
        "version",
        "conflict",
        "accept",
        "rollback",
    ] {
        let f = Fixture::new(fail).await;
        f.mock.0.lock().unwrap().enabled = false;
        let error = f
            .remote
            .maintenance()
            .migrate(&f.node, "agent")
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("agent-secret"));
        let s = f.mock.0.lock().unwrap();
        let seen = |key: &str| s.events.iter().any(|e| e == key);
        match fail {
            "privilege" | "existing" => {
                assert!(!seen("candidate") && !seen("rollback") && !seen("old-stop"))
            }
            "rollback" => assert!(error.contains("回滚失败") && s.system && !seen("old-start")),
            _ => {
                assert!(
                    s.active && !s.enabled && !s.system,
                    "{fail}, {:?}",
                    s.events
                );
                assert!(seen("rollback") && seen("restored-health"));
            }
        }
        assert_eq!(s.live, 0);
    }
}
