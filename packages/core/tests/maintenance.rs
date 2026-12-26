use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use miobridge_core::{
    StateStore,
    nodes::{DiagnosticReport, Maintenance, MaintenancePort, Node, NodeLocks, ServiceMigration},
};
use serde_json::json;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Machine {
    events: Arc<Mutex<Vec<String>>>,
    broken: bool,
    fail_repair: bool,
    fail_accept: bool,
    fail_restore: bool,
}
impl Machine {
    fn log(&self, name: &str) {
        self.events.lock().unwrap().push(name.to_owned());
    }
    fn history(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
    fn service(&self, dir: &tempfile::TempDir) -> Maintenance {
        Maintenance {
            locks: NodeLocks::new(StateStore::local(dir.path())),
            port: Arc::new(self.clone()),
        }
    }
}
#[async_trait]
impl ServiceMigration for Machine {
    async fn commit(&self) -> Result<()> {
        self.log("commit");
        Ok(())
    }
    async fn rollback(&self) -> Result<()> {
        self.log("rollback");
        ensure!(!self.fail_restore, "restore failed");
        Ok(())
    }
}
#[async_trait]
impl MaintenancePort for Machine {
    async fn inspect(&self, node: &Node) -> Result<DiagnosticReport> {
        self.log("inspect");
        let events = self.history();
        let migrated = events.iter().any(|e| e == "begin");
        let broken = self.broken && !events.iter().any(|e| e == "repair");
        Ok(serde_json::from_value(json!({
            "nodeId":node.id,"checkedAt":"2026-01-01T00:00:00Z","version":"1.2.12",
            "serviceMode":if migrated{"system"}else{"user"},"runtimeUser":if migrated{"agent"}else{"alice"},
            "healthy":!broken,
            "checks":[{"key":"running","label":"Agent 服务","status":if broken{"fail"}else{"pass"},
                "reason":format!("state {}",node.secret),"repairable":broken}]
        }))?)
    }
    async fn repair(&self, node: &Node, report: &DiagnosticReport) -> Result<()> {
        self.log("repair");
        assert!(report.repairable("running"));
        if self.fail_repair {
            bail!("permission denied {}", node.secret)
        }
        Ok(())
    }
    async fn begin_migration(&self, _: &Node, user: &str) -> Result<Box<dyn ServiceMigration>> {
        assert_eq!(user, "agent");
        self.log("begin");
        Ok(Box::new(self.clone()))
    }
    async fn accept(&self, _: &Node, expected: &str) -> Result<()> {
        assert_eq!(expected, "1.2.12");
        self.log("accept");
        if self.fail_accept && !self.history().iter().any(|s| s == "rollback") {
            bail!("public health failed")
        }
        Ok(())
    }
}
#[tokio::test]
async fn diagnostics_are_read_only_and_repair_requires_a_second_independent_check() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::local().unwrap();
    let machine = Machine {
        broken: true,
        ..Default::default()
    };
    let svc = machine.service(&dir);
    let report = svc.diagnose(&node).await.unwrap();
    assert!(!report.healthy);
    assert!(!report.checks[0].reason.contains(&node.secret));
    assert_eq!(machine.history(), ["inspect"]);
    assert!(svc.repair(&node).await.unwrap().healthy);
    assert_eq!(
        machine.history(),
        ["inspect", "inspect", "repair", "accept", "inspect"]
    );
    let fail = Machine {
        broken: true,
        fail_repair: true,
        ..Default::default()
    };
    let error = fail
        .service(&dir)
        .repair(&node)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "permission denied [redacted]");
    assert_eq!(fail.history(), ["inspect", "repair"]);
    let lost = Machine {
        fail_accept: true,
        ..Default::default()
    };
    assert!(lost.service(&dir).repair(&node).await.is_err());
    assert_eq!(lost.history(), ["inspect", "accept"]);
}
#[tokio::test]
async fn old_service_remains_available_until_acceptance_and_commit() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::local().unwrap();
    let machine = Machine::default();
    let svc = machine.service(&dir);
    for user in ["root", "ROOT", "-u", "a;rm", "../bad", ""] {
        assert!(svc.migrate(&node, user).await.is_err());
    }
    assert!(machine.history().is_empty());
    let guard = svc.locks.acquire(&node.id).await.unwrap();
    assert!(svc.repair(&node).await.is_err());
    assert!(svc.locks.acquire("another").await.is_ok());
    drop(guard);
    let report = svc.migrate(&node, "agent").await.unwrap();
    assert_eq!(report.service_mode, "system");
    assert_eq!(
        machine.history(),
        ["inspect", "begin", "accept", "inspect", "commit"]
    );
}
#[tokio::test]
async fn rollback_rechecks_original_service_or_reports_both_failures() {
    let dir = tempfile::tempdir().unwrap();
    for fail_restore in [false, true] {
        let machine = Machine {
            fail_accept: true,
            fail_restore,
            ..Default::default()
        };
        let error = machine
            .service(&dir)
            .migrate(&Node::local().unwrap(), "agent")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("public health failed"));
        if fail_restore {
            assert!(error.contains("回滚失败：restore failed"));
            assert_eq!(
                machine.history(),
                ["inspect", "begin", "accept", "rollback"]
            );
        } else {
            assert!(error.contains("已恢复"));
            assert_eq!(
                machine.history(),
                ["inspect", "begin", "accept", "rollback", "accept"]
            );
        }
    }
}
