use anyhow::{Result, ensure};
use miobridge_core::{MioBridgeCore, StateStore, nodes::Node};
use miobridge_protocol::iso_now;
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, SystemTime},
};

pub const READY_HOST: &str = "ready-node.e2e.invalid";
pub const EMPTY_HOST: &str = "empty-node.e2e.invalid";

pub async fn nodes(core: &MioBridgeCore, empty: bool) -> Result<()> {
    let store = &core.state;
    store.delete("nodes.yaml").await?;
    if !empty {
        let ready = json!({
            "id":"node-ready","name":"上海边缘节点","host":READY_HOST,"location":"CN-SHA",
            "enabled":true,"tags":["edge","ready"],"port":3001,"secret":"e2e-agent-ready",
            "ssh":{"user":"root","port":22,"authMethod":"password","hostKey":"SHA256:e2e-ready-host-key","credentialRef":"ssh-credentials/node-ready"},
            "kernels":[{"type":"sing-box","configPath":"/opt/e2e/sing-box.json"}],
            "agent":{"status":"running","deployed":true,"version":"1.0.0-e2e","lastDeploy":iso_now(),
                "serviceMode":"user","runtimeUser":"miobridge","port":3001}
        });
        let waiting = json!({
            "id":"node-empty","name":"待部署节点","host":EMPTY_HOST,"location":"E2E-LAB",
            "enabled":true,"tags":["empty"],"port":3001,"secret":"e2e-agent-empty",
            "ssh":{"user":"root","port":22,"authMethod":"password","hostKey":"SHA256:e2e-empty-host-key","credentialRef":"ssh-credentials/node-empty"},
            "kernels":[],"agent":{"deployed":false,"version":"","status":"not_deployed","lastDeploy":""}
        });
        for value in [ready, waiting] {
            let node = Node::parse(&value)?;
            store
                .set(
                    node.ssh["credentialRef"].as_str().unwrap(),
                    "fixture-password",
                )
                .await?;
            core.repository.add(node).await?;
        }
        store
            .write(
                "node-last-error/node-ready",
                &json!({"lastError":"fixture recent error","lastErrorAt":iso_now()}),
            )
            .await?;
    }
    core.aggregation.invalidate(None).await;
    Ok(())
}

pub fn artifact(core: &MioBridgeCore, flags: &Value) -> Result<()> {
    let path = core.clash_path()?;
    if flags["artifactsMissing"] == true {
        if path.exists() {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    if flags["artifactInvalid"] == "clash.yaml" {
        fs::write(&path, "proxies: [invalid\n")?;
    } else if flags["artifactsMissing"] == false || flags["artifactStale"] == "clash.yaml" {
        fs::write(
            &path,
            "proxies:\n  - name: e2e\n    type: vless\n    server: example.invalid\n    port: 443\n",
        )?;
    }
    if flags["artifactStale"] == "clash.yaml" {
        let old = SystemTime::now() - Duration::from_secs(72 * 3600);
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(old)?;
    }
    Ok(())
}

const STEPS: [(&str, u8, &str); 5] = [
    ("collect", 10, "采集本机与远端来源"),
    ("convert", 50, "生成 Clash 配置"),
    ("validate", 75, "验证 Clash 配置"),
    ("publish", 90, "发布 clash.yaml"),
    ("backup", 97, "保存订阅备份并清理保留范围"),
];

pub async fn job(
    store: &StateStore,
    status: &str,
    clash_failed: bool,
    sequence: u64,
) -> Result<()> {
    ensure!(
        matches!(
            status,
            "queued" | "running" | "succeeded" | "partial" | "failed"
        ),
        "Unknown job status"
    );
    for prefix in ["subscription-jobs/", "subscription-events/"] {
        for key in store.keys(prefix).await? {
            store.delete(&key).await?;
        }
    }
    let id = format!("subscription-{sequence}");
    let done = !matches!(status, "running" | "queued");
    let message = match status {
        "running" => "正在转换",
        "queued" => "已进入队列",
        "failed" => "订阅生成失败",
        "partial" => "部分来源失败",
        _ => "订阅生成完成",
    };
    let mut job = json!({
        "id":id,"idempotencyKey":format!("fixture-{id}"),"actorRole":"admin","status":status,
        "step":if done{"done"}else if status=="running"{"convert"}else{"collect"},
        "progress":if done{100}else if status=="running"{50}else{0},"message":message,
        "sourcesTotal":3,"sourcesSucceeded":match status{"failed"=>0,"partial"=>2,_=>3},
        "nodesGenerated":if status=="failed"{0}else{4},
        "warnings":[],"errors":[],"createdAt":iso_now()
    });
    if status != "queued" {
        job["startedAt"] = iso_now().into();
    }
    if done {
        job["finishedAt"] = iso_now().into();
    }
    if matches!(status, "succeeded" | "partial") {
        job["backupId"] = format!("backup-{id}").into();
    }
    if status == "partial" {
        job["clashGenerated"] = (!clash_failed).into();
        job["warnings"] = json!(["一个远端来源不可用"]);
        if clash_failed {
            job["errors"] = json!([
                "Clash生成失败: 配置验证失败，策略组不存在 https://feed.example/private-path?token=fixture-token"
            ]);
        }
    } else if status == "failed" {
        job["errors"] = json!(["FIXTURE_FAILURE"]);
    }
    let mut events = vec![("queued", "collect", 0, "订阅生成任务已进入队列")];
    for (step, progress, msg) in STEPS.into_iter().take(match status {
        "queued" => 0,
        "running" => 2,
        _ => 5,
    }) {
        events.push(("running", step, progress, msg));
    }
    if done {
        events.push((status, "done", 100, message));
    }
    for (index, (state, step, progress, message)) in events.into_iter().enumerate() {
        let eid = format!("{:08}", index + 1);
        store
            .write(
                &format!("subscription-events/{id}/{eid}.json"),
                &json!({
                    "eventId":eid,"jobId":id,"status":state,"step":step,"progress":progress,
                    "timestamp":iso_now(),"message":message
                }),
            )
            .await?;
    }
    store
        .write(&format!("subscription-jobs/{id}.json"), &job)
        .await
}
