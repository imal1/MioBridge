use anyhow::Result;
use miobridge::subscriptions::{Jobs, clean_diagnostic, finished};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore, config::DEFAULT_TEMPLATE, runtime::atomic_write,
};
use miobridge_protocol::{iso_now, now_ms};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

fn jobs(dir: &tempfile::TempDir) -> Result<(Arc<MioBridgeCore>, Jobs)> {
    let paths = RuntimePaths::new(dir.path());
    atomic_write(&paths.template, DEFAULT_TEMPLATE)?;
    let mut core = MioBridgeCore::new(paths, StateStore::local(dir.path()))?;
    core.mihomo.candidates.clear();
    let core = Arc::new(core);
    Ok((core.clone(), Jobs::new(core)))
}
async fn wait_for(service: &Jobs, id: &str) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let job = service.get(id).await?.unwrap();
            if finished(&job) {
                return Ok(job);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}
#[tokio::test]
async fn idempotent_preflight_events_and_resume() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (core, service) = jobs(&dir)?;
    core.external.create(&json!({"name":"one","kind":"paste","content":"trojan://private-password@one.example:443#Server"})).await?;
    let (one, two) = tokio::try_join!(
        service.start(Some("stable-id"), true),
        service.start(Some("stable-id"), true)
    )?;
    assert_eq!(one, two);
    assert_eq!(service.list().await?.len(), 1);
    let id = one["jobId"].as_str().unwrap();
    let job = wait_for(&service, id).await?;
    assert_eq!(job["status"], "partial", "{job}");
    assert_eq!(job["progress"], 100);
    assert!(!job.to_string().contains("private-password"));
    let events = service.events(id, "").await?;
    assert_eq!(events.last().unwrap()["status"], job["status"]);
    assert_eq!(service.events(id, "00000001").await?, events[1..]);
    assert!(service.preview("raw.txt").is_err());
    assert!(
        service.preview("clash.yaml")?["content"]
            .as_str()
            .unwrap()
            .contains("proxies:")
    );
    assert_eq!(service.artifacts(None).await?[0]["valid"], true);
    Ok(())
}
#[tokio::test]
async fn restart_recovery_and_rejected_preflights_are_durable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (core, service) = jobs(&dir)?;
    for state in ["running", "queued"] {
        core.state
            .write(
                &format!("subscription-jobs/{state}.json"),
                &json!({"id":state,"status":state,"createdAt":iso_now(),"warnings":[],"errors":[]}),
            )
            .await?;
    }
    service.recover().await?;
    let old = wait_for(&service, "running").await?;
    assert_eq!(old["errors"], json!(["TASK_INTERRUPTED"]));
    let resumed = wait_for(&service, "queued").await?;
    assert_eq!(resumed["status"], "failed");
    assert!(
        core.state
            .get("subscription-retries/queued.json")
            .await?
            .is_some()
    );
    for _ in 0..2 {
        assert!(service.start(Some("empty"), false).await.is_err());
    }
    assert_eq!(service.list().await?.len(), 3);
    assert!(
        service
            .list()
            .await?
            .iter()
            .any(|v| v["preflightRejected"] == true)
    );
    assert!(service.get("../auth").await.is_err());
    let clean = clean_diagnostic(
        "https://user:pass@private.example/sub?query=hidden auth=ok authorization: bearer dangerous, token=abc",
    );
    for value in ["private.example", "dangerous", "abc"] {
        assert!(!clean.contains(value));
    }
    Ok(())
}
#[tokio::test]
async fn policy_migration_and_scheduled_slot_deduplication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (core, service) = jobs(&dir)?;
    core.state
        .write(
            "subscription-policy.json",
            &json!({"cron":"* * * * *","enabled":true,"retryDelaysMinutes":[]}),
        )
        .await?;
    assert!(service.policy().await?["nextRun"].is_string());
    assert!(core.state.get("subscription-policy.json").await?.is_none());
    assert!(
        core.state
            .get("subscription-policy.json.migrated")
            .await?
            .is_some()
    );
    let slot = now_ms();
    service.tick(slot).await?;
    service.tick(slot).await?;
    let list = service.list().await?;
    assert_eq!(list.len(), 1);
    wait_for(&service, list[0]["id"].as_str().unwrap()).await?;
    assert!(core.state.keys("subscription-retries/").await?.is_empty());
    for invalid in [
        json!({"cron":"wrong"}),
        json!({"backupRetention":0}),
        json!({"nodeDropPercent":101}),
        json!({"retryDelaysMinutes":[-1]}),
    ] {
        assert!(service.update_policy(&invalid).await.is_err());
    }
    Ok(())
}
