use anyhow::Result;
use miobridge::dashboard::provider::Provider;
use miobridge_core::{
    RuntimePaths, StateStore, auth::AuthService, config::DEFAULT_TEMPLATE, nodes::NodeRepository,
};
use miobridge_integration::{
    fixture::{Fixture, private_endpoint},
    report::{Run, compare, compare_files},
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn inputs(root: &Path) -> Fixture {
    Fixture {
        control: "127.0.0.1:3000".parse().unwrap(),
        agent: "192.0.2.2:3001".parse().unwrap(),
        agent_file: root.join("agent/kernel.json"),
        admin_token: "a".repeat(64),
        node_id: "test".into(),
        signing_key: "private-test-signing-key".to_owned(),
        count: 16,
    }
}

#[tokio::test]
async fn fixture_is_readable_by_the_real_agent_and_control_plane() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("benchmark");
    let options = inputs(&root);
    options.write(&root)?;
    let agent = miobridge_agent::config::Config::read(&root.join("agent/agent.yaml"))?;
    let kernel: Value = serde_json::from_slice(&fs::read(&options.agent_file)?)?;
    assert_eq!(kernel["inbounds"][0]["users"].as_array().unwrap().len(), 16);
    assert_eq!(
        agent.kernels[0].config_path.as_deref(),
        options.agent_file.to_str()
    );
    let paths = RuntimePaths::new(root.join("control"));
    let state = StateStore::local(&paths.base);
    let nodes = NodeRepository::new(state.clone()).list(true).await?;
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].host, "192.0.2.2");
    assert_eq!(nodes[0].port, agent.port);
    assert_eq!(nodes[0].id, agent.node.id);
    assert_eq!(nodes[0].secret, agent.node.secret);
    let auth = AuthService(state).ensure(None).await?;
    assert!(auth.authorized("", &format!("Bearer {}", options.admin_token)));
    assert!(auth.subscription_required);
    assert_ne!(auth.subscription_token, auth.admin_token);
    assert_eq!(fs::read_to_string(&paths.template)?, DEFAULT_TEMPLATE);
    Provider::load(&paths.dist.join("dashboard/provider.json"))?;
    assert_eq!(fs::metadata(&root)?.permissions().mode() & 0o777, 0o700);
    for file in [
        "control/auth.yaml",
        "control/nodes.yaml",
        "agent/kernel.json",
        "agent/agent.yaml",
    ] {
        assert_eq!(
            fs::metadata(root.join(file))?.permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(!root.join("agent/auth.yaml").exists());
    assert!(!fs::read_to_string(root.join("agent/agent.yaml"))?.contains(&auth.admin_token));
    assert!(options.write(&root).is_err());
    let after = AuthService(StateStore::local(paths.base))
        .ensure(None)
        .await?;
    assert_eq!(auth.subscription_token, after.subscription_token);
    Ok(())
}

#[test]
fn refuses_non_lab_hosts_or_invalid_workloads_before_creating_any_files() -> Result<()> {
    for invalid in [
        "api.example:80",
        "8.8.8.8:443",
        "127.0.0.1:0",
        "[2001:4860::1]:80",
        "0.0.0.0:3001",
    ] {
        assert!(private_endpoint(invalid).is_err());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("unused");
    for case in [
        "loopback",
        "same-host",
        "key",
        "local",
        "path",
        "count",
        "token",
    ] {
        let mut input = inputs(&root);
        match case {
            "loopback" => input.agent = "127.0.0.1:3001".parse()?,
            "same-host" => input.control = "192.0.2.2:3000".parse()?,
            "key" => input.signing_key.clear(),
            "local" => input.node_id = "local".into(),
            "path" => input.agent_file = "relative.json".into(),
            "count" => input.count = 0,
            "token" => input.admin_token = "test".into(),
            _ => unreachable!(),
        }
        assert!(input.write(&root).is_err(), "{case}");
        assert!(!root.exists());
    }
    Ok(())
}

fn example(scale: u64) -> Value {
    let memory = json!({"control":4096*scale,"agent":2048*scale,"combined":6144*scale});
    let times = json!({"min":scale,"p50":scale*2,"p95":scale*3,"p99":scale*5,"max":scale*11});
    json!({
        "unit":"us","samples":500,"warmup":50,"sources":16,
        "SignedHealth":times,"SignedStatus":times,"SignedUrls":times,
        "ClusterStatus":times,"SubscriptionPreflight":times,
        "SignedRevalidation":times,"TcpRoundTrip":times,
        "rssWarmBytes":memory,"rssLoadBytes":memory,"rssPreflightBytes":memory
    })
}
fn run(scale: u64) -> Run {
    serde_json::from_value(example(scale)).unwrap()
}

#[test]
fn uses_medians_across_runs_and_does_not_discard_slow_samples() -> Result<()> {
    let pairs = [(run(100), run(10)), (run(99), run(160)), (run(150), run(9))];
    let summary = compare(&pairs)?;
    let health = &summary
        .latency
        .iter()
        .find(|v| v.name == "SignedHealth.p50")
        .unwrap();
    assert_eq!(health.before, 200.);
    assert_eq!(health.after, 20.);
    assert_eq!(health.ratio, 0.1);
    assert!(summary.memory_passed && summary.signed_latency_passed);
    let even = compare(&[(run(100), run(25)), (run(200), run(5))])?;
    assert_eq!(even.latency[0].before, 300.);
    assert_eq!(even.latency[0].after, 30.);
    assert!(even.signed_latency_passed);
    Ok(())
}

#[test]
fn a_smaller_peer_cannot_hide_an_over_budget_process() -> Result<()> {
    for (stage, key) in [
        ("rssWarmBytes", "warm"),
        ("rssLoadBytes", "load"),
        ("rssPreflightBytes", "preflight"),
    ] {
        for (peer, control, agent) in [("control", 42_000, 8_000), ("agent", 24_000, 26_000)] {
            let mut candidate = example(1);
            candidate[stage] = json!({
                "control": control, "agent": agent, "combined": control + agent
            });
            let result = compare(&[(run(100), serde_json::from_value(candidate)?)])?;
            let offenders: Vec<_> = result
                .memory
                .iter()
                .filter(|sample| sample.within_target == Some(false))
                .map(|sample| sample.name.as_str())
                .collect();
            assert_eq!(offenders, [format!("{key}.{peer}")]);
            assert!(!result.memory_passed);
            assert!(result.signed_latency_passed);
        }
    }
    Ok(())
}

#[test]
fn faster_cached_routes_cannot_hide_a_failed_inter_host_target() -> Result<()> {
    let mut candidate = example(1);
    candidate["SignedUrls"] = example(90)["SignedUrls"].clone();
    let summary = compare(&[(run(100), serde_json::from_value(candidate)?)])?;
    assert!(summary.memory_passed);
    assert!(!summary.signed_latency_passed);
    let cached = summary
        .latency
        .iter()
        .find(|v| v.name == "ClusterStatus.p50")
        .unwrap();
    assert_eq!(cached.within_target, None);
    assert!(cached.ratio < summary.target_fraction);
    let mut slow_tail = example(1);
    slow_tail["SignedStatus"]["p95"] = 400.into();
    slow_tail["SignedStatus"]["p99"] = 500.into();
    slow_tail["SignedStatus"]["max"] = 900.into();
    let summary = compare(&[(run(100), serde_json::from_value(slow_tail)?)])?;
    assert!(!summary.signed_latency_passed);
    Ok(())
}

#[test]
fn rejects_mixed_benchmarks_impossible_percentiles_and_inconsistent_rss_totals() -> Result<()> {
    assert!(compare(&[]).is_err());
    for path in [
        "unit", "sources", "warmup", "samples", "foo-p95", "memory", "optional",
    ] {
        let mut value = example(1);
        match path {
            "unit" => value[path] = "ms".into(),
            "foo-p95" => value["SignedUrls"]["p95"] = 1000.into(),
            "memory" => value["rssWarmBytes"]["agent"] = 1.into(),
            "optional" => value["TcpRoundTrip"] = Value::Null,
            _ => value[path] = 2.into(),
        }
        let candidate = serde_json::from_value(value)?;
        assert!(compare(&[(run(10), candidate)]).is_err(), "{path}");
    }
    Ok(())
}

#[test]
fn command_prints_a_complete_comparison_before_returning_the_gate_status() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let files: Vec<_> = (0..6)
        .map(|i| dir.path().join(format!("run-{i}.json")))
        .collect();
    for (index, path) in files.iter().enumerate() {
        fs::write(
            path,
            example(if index % 2 == 0 { 100 } else { 10 }).to_string(),
        )?;
    }
    assert!(compare_files(&files[..3]).is_err());
    assert!(compare_files(&[&files[0], &files[0]]).is_err());
    let command = || {
        Command::new(env!("CARGO_BIN_EXE_miobridge-bench"))
            .arg("check")
            .args(&files)
            .output()
    };
    let pass = command()?;
    assert!(pass.status.success());
    let report: Value = serde_json::from_slice(&pass.stdout)?;
    assert_eq!(report["pairs"], 3);
    assert_eq!(report["memoryPassed"], true);
    for path in files.iter().skip(1).step_by(2) {
        fs::write(path, example(50).to_string())?;
    }
    let failure = command()?;
    assert!(!failure.status.success());
    let report: Value = serde_json::from_slice(&failure.stdout)?;
    assert_eq!(report["signedLatencyPassed"], false);
    assert_eq!(report["memoryPassed"], false);
    Ok(())
}
