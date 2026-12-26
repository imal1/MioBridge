//! Run the actual binary from an unrelated working directory, without developer
//! configuration, remote hosts, or a running service manager.
use miobridge_core::{config::parse_yaml, runtime::atomic_write};
use miobridge_protocol::VERSION;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
};
use tempfile::{TempDir, tempdir};

struct Cli {
    root: TempDir,
    config: PathBuf,
}
impl Cli {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let config = root.path().join("runtime");
        fs::create_dir(&config).unwrap();
        fs::create_dir(root.path().join("cwd")).unwrap();
        Self { root, config }
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_miobridge"));
        command
            .env_clear()
            // Keep LLVM's per-process instrumentation outside the simulated cwd.
            .envs(std::env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
            .current_dir(self.root.path().join("cwd"))
            .env("HOME", self.root.path())
            .env("LANG", "en_US.UTF-8")
            .env("PATH", self.root.path().join("test-tools"))
            .env("MIOBRIDGE_CONFIG_DIR", &self.config)
            .stdin(Stdio::null())
            .args(args);
        command
    }
    fn run(&self, args: &[&str], code: i32) -> String {
        let out = self.cmd(args).output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?} {stdout} {stderr}");
        if code == 0 {
            assert!(stderr.is_empty(), "{stderr}");
        }
        if !stdout.is_empty() {
            stdout.trim_end().into()
        } else {
            stderr.trim_end().into()
        }
    }
    fn json(&self, args: &[&str], code: i32) -> Value {
        let out = self.run(args, code);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("Invalid JSON: {e} {out}"))
    }
    fn yaml(&self, path: &str) -> Value {
        parse_yaml(&fs::read_to_string(self.config.join(path)).unwrap()).unwrap()
    }
}

#[test]
fn global_flags_do_not_load_config_and_syntax_errors_have_a_distinct_exit_code() {
    let cli = Cli::new();
    fs::write(cli.config.join("config.yaml"), "invalid: [").unwrap();
    assert_eq!(cli.run(&["--version"], 0), VERSION);
    assert_eq!(cli.run(&["version"], 0), VERSION);
    let help = cli.run(&[], 0);
    for command in [
        "setup",
        "nodes proxy",
        "dashboard",
        "upgrade",
        "uninstall",
        "doctor",
        "update",
        "config",
        "metrics",
        "logs",
        "auth",
        "subscription url",
    ] {
        assert!(help.contains(command), "{command}");
    }
    let chinese = cli
        .cmd(&["-h"])
        .env("LC_MESSAGES", "zh_CN.UTF-8")
        .output()
        .unwrap();
    assert!(String::from_utf8(chinese.stdout).unwrap().contains("用法"));
    assert!(
        cli.run(&["nodes", "migrate-service", "foo", "--user", "root"], 2)
            .contains("--help")
    );
    assert!(
        cli.run(&["config", "path"], 0)
            .ends_with("runtime/config.yaml")
    );
    assert_eq!(
        cli.json(&["config", "validate", "--json"], 1)["valid"],
        false
    );
    fs::write(
        cli.root.path().join("cwd/other.yml"),
        "app:\n  port: 4100\n",
    )
    .unwrap();
    assert_eq!(
        cli.json(&["config", "validate", "--file", "other.yml", "--json"], 0)["valid"],
        true
    );
}
#[test]
fn headless_status_metrics_and_config_stay_in_the_injected_runtime() {
    let cli = Cli::new();
    let status = cli.json(&["status", "--json"], 0);
    assert_eq!(status["version"], VERSION);
    assert_eq!(status["clashExists"], false);
    assert_eq!(status["enabledServers"], 0);
    assert_eq!(
        cli.json(&["metrics", "--json"], 0)["artifacts"]["clash"]["exists"],
        false
    );
    assert_eq!(cli.json(&["nodes", "list", "--json"], 0), json!([]));
    assert!(
        cli.run(&["config", "set", "app.port", "4321"], 0)
            .contains("Dashboard")
    );
    assert_eq!(
        cli.json(&["config", "show", "--json"], 0)["app"]["port"],
        4321
    );
    assert_eq!(cli.json(&["config", "get", "app.port", "--json"], 0), 4321);
    assert_eq!(cli.run(&["dashboard", "url"], 0), "http://127.0.0.1:4321");
    assert!(cli.run(&["subscription", "url", "--qr"], 0).contains("██"));
    cli.run(&["config", "set", "app.port", "99999"], 1);
    assert_eq!(cli.yaml("config.yaml")["app"]["port"], 4321);
    assert_eq!(
        fs::read_dir(cli.root.path().join("cwd")).unwrap().count(),
        0
    );
}
#[test]
fn endpoint_edits_preserve_management_host_and_never_print_the_agent_secret() {
    let cli = Cli::new();
    let path = cli.config.join("nodes.yaml");
    atomic_write(
        &path,
        r#"nodes:
  - id: ht-one
    name: HT 节点
    host: 198.51.100.9
    port: 3001
    secret: agent-secret
    kernels: [{type: sing-box}]
    location: 香港
    enabled: true
"#,
    )
    .unwrap();
    let saved = cli.json(
        &[
            "nodes",
            "proxy",
            "ht",
            "--server",
            "ht.example.com",
            "--sni",
            "ht.example.com",
            "--cert-verify",
            "strict",
            "--protocols",
            "hy2,trojan",
            "--name",
            "HT",
            "--json",
        ],
        0,
    );
    assert_eq!(
        saved,
        json!({"id":"ht-one","name":"HT 节点","host":"198.51.100.9","proxy":{
        "server":"ht.example.com","sni":"ht.example.com","certVerify":"strict","protocols":["trojan","hysteria2"],"displayName":"HT"}})
    );
    let node = &cli.yaml("nodes.yaml")["nodes"][0];
    assert_eq!(node["secret"], "agent-secret");
    assert_eq!(node["host"], "198.51.100.9");
    assert_eq!(node["proxy"], saved["proxy"]);
    let edit = cli.run(&["nodes", "proxy", "HT 节点", "--name", ""], 0);
    assert!(
        edit.contains("Server: ht.example.com")
            && edit.contains("Display name: (location + kernel node name)")
    );
    assert!(!edit.contains("agent-secret"));
    let prior = fs::read(&path).unwrap();
    assert_eq!(
        cli.json(
            &["nodes", "proxy", "ht", "--server", "bad host", "--json"],
            1
        )["success"],
        false
    );
    assert_eq!(fs::read(&path).unwrap(), prior);
    assert!(
        cli.run(&["nodes", "proxy", "nope", "--clear"], 1)
            .contains("节点 nope 不存在")
    );
    assert!(cli.json(&["nodes", "proxy", "ht", "--clear", "--json"], 0)["proxy"].is_null());
    assert!(cli.yaml("nodes.yaml")["nodes"][0].get("proxy").is_none());
}
#[test]
fn configuring_local_twice_preserves_the_secret_and_export_is_private() {
    let cli = Cli::new();
    cli.run(&["nodes", "configure", "--local-node"], 0);
    let doc = cli.yaml("nodes.yaml");
    let secret = &doc["nodes"][0]["secret"];
    assert!(secret.as_str().is_some_and(|s| s.len() >= 32));
    cli.run(&["nodes", "configure", "--local-node"], 0);
    cli.run(&["nodes", "agent-config", "--output", "agent.yaml"], 0);
    let output = cli.root.path().join("cwd/agent.yaml");
    assert_eq!(
        fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let config = parse_yaml(&fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(config["node"]["id"], "local");
    assert_eq!(config["node"]["secret"], *secret);
    assert!(config["kernels"].is_array());
    cli.run(&["nodes", "configure", "--no-local-node"], 0);
    assert_eq!(cli.yaml("nodes.yaml")["nodes"], json!([]));
}
#[test]
fn credential_prompt_requires_a_tty_and_rotations_are_scoped() {
    let cli = Cli::new();
    assert!(
        cli.run(&["auth", "init"], 1)
            .contains("interactive terminal")
    );
    cli.run(&["auth", "show"], 0);
    let initial = cli.yaml("auth.yaml");
    cli.run(&["auth", "rotate", "--subscription"], 0);
    let second = cli.yaml("auth.yaml");
    assert_eq!(initial["admin_token"], second["admin_token"]);
    assert_ne!(initial["subscription_token"], second["subscription_token"]);
    cli.run(&["auth", "rotate"], 0);
    let last = cli.yaml("auth.yaml");
    assert_ne!(last["admin_token"], second["admin_token"]);
    assert_eq!(last["subscription_token"], second["subscription_token"]);
}
#[test]
fn simultaneous_writers_preserve_unrelated_config_and_token_edits() {
    let cli = Cli::new();
    cli.run(&["auth", "show"], 0);
    let before = cli.yaml("auth.yaml");
    let children = [
        &["config", "set", "app.port", "3421"][..],
        &["config", "set", "app.timezone", "Asia/Shanghai"],
        &["auth", "rotate"],
        &["auth", "rotate", "--subscription"],
    ]
    .iter()
    .map(|args| cli.cmd(args).stdout(Stdio::null()).spawn().unwrap())
    .collect::<Vec<_>>();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let config = cli.yaml("config.yaml");
    assert_eq!(config["app"]["port"], 3421);
    assert_eq!(config["app"]["timezone"], "Asia/Shanghai");
    let after = cli.yaml("auth.yaml");
    assert_ne!(before["admin_token"], after["admin_token"]);
    assert_ne!(before["subscription_token"], after["subscription_token"]);
}
#[test]
fn log_filters_return_only_the_requested_tail() {
    let cli = Cli::new();
    atomic_write(
        &cli.config.join("log/control.log"),
        "INFO start\nERROR first\nERROR last\nINFO done\n",
    )
    .unwrap();
    assert_eq!(
        cli.run(&["logs", "--level", "error", "--lines", "1"], 0),
        "ERROR last"
    );
    cli.run(&["logs", "--lines", "-5"], 2);
}
#[tokio::test]
async fn real_dashboard_update_check_uses_a_pinned_release_and_recovers_an_interrupted_worker()
-> anyhow::Result<()> {
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    let cli = Cli::new();
    let web = cli.config.join("dist/dashboard");
    atomic_write(
        &web.join("provider.json"),
        json!({
            "schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact"
        })
        .to_string(),
    )?;
    atomic_write(&web.join("artifact/index.html"), "<main>MioBridge</main>")?;
    let admin = "a".repeat(64);
    atomic_write(
        &cli.config.join("auth.yaml"),
        json!({
            "admin_token":admin,"subscription_token":"b".repeat(64),"subscription_required":true
        })
        .to_string(),
    )?;
    let receipt = cli.config.join("jobs/main-upgrade.json");
    atomic_write(
        &receipt,
        json!({
            "id":"lost","targetVersion":"100.0.0","state":"running","pid":1_000_000_000,
            "message":"checking","log":["checking"]
        })
        .to_string(),
    )?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let mut cmd = cli.cmd(&["dashboard", "foreground"]);
    cmd.env("MIOBRIDGE_VERSION", "100.0.0")
        .env("MIOBRIDGE_DASHBOARD_HOST", "127.0.0.1")
        .env("MIOBRIDGE_DASHBOARD_PORT", port.to_string());
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()?;
    let url = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()?;
    timeout(Duration::from_secs(10), async {
        loop {
            if http
                .get(format!("{url}/health"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                break;
            }
            assert!(child.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?;
    let endpoint = format!("{url}/api/main-upgrade");
    assert_eq!(
        http.get(format!("{endpoint}/check")).send().await?.status(),
        401
    );
    let result = http
        .get(format!("{endpoint}/check"))
        .bearer_auth(&admin)
        .send()
        .await?;
    assert_eq!(result.status(), 200);
    assert_eq!(result.headers()["cache-control"], "no-store");
    assert_eq!(
        result.json::<Value>().await?["data"]["targetVersion"],
        "100.0.0"
    );
    let status = http
        .get(&endpoint)
        .bearer_auth(&admin)
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(status["data"]["task"]["state"], "failed", "{status}");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&receipt)?)?["state"],
        "failed"
    );
    let before = fs::read(&receipt)?;
    let refused = http
        .post(&endpoint)
        .bearer_auth(&admin)
        .json(&json!({"targetVersion":"99.0.0"}))
        .send()
        .await?;
    assert_eq!(refused.status(), 400);
    assert_eq!(fs::read(&receipt)?, before);
    let pid = child.id().unwrap();
    // SAFETY: this live, unreaped child was created above and belongs to the test.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await??
            .success()
    );
    Ok(())
}
impl Cli {
    fn program(&self, path: &str, script: &str) {
        let file = self.root.path().join(path);
        atomic_write(&file, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn doctor_is_read_only_and_suggests_repairs_without_systemd_or_firewall_tools() {
    let cli = Cli::new();
    let output = cli.run(&["doctor"], 0);
    for message in [
        "miobridge dashboard start",
        "loginctl enable-linger",
        "~/.local/bin",
        "miobridge setup --yes",
        "template.user.yaml",
        "安装 Agent",
        "ss 不可用",
        "未检测到 ufw/firewalld",
        "主控 3000",
    ] {
        assert!(output.contains(message), "{message}: {output}");
    }
    assert!(!output.contains("公网地址自检"));
    assert!(!cli.config.join("auth.yaml").exists());
    assert!(!cli.config.join("nodes.yaml").exists());
    assert!(!cli.root.path().join(".config/systemd").exists());
}

#[tokio::test]
async fn doctor_probes_the_configured_subpath_and_shows_local_diagnostics() {
    use axum::{Router, routing::get};
    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = service.local_addr().unwrap();
    let app = Router::new().route(
        "/proxy/health",
        get(|| async { axum::http::StatusCode::NO_CONTENT }),
    );
    let server = tokio::spawn(async move { axum::serve(service, app).await.unwrap() });
    let cli = Cli::new();
    cli.program(
        "test-tools/ss",
        r#"test "$1" = -ltn && echo "0.0.0.0:4800""#,
    );
    cli.program(
        "test-tools/firewall-cmd",
        r#"test "$1" = --list-ports && echo "4800/tcp""#,
    );
    cli.program("runtime/bin/mihomo", "exit 0");
    cli.program(".local/bin/miobridge-agent", "exit 0");
    atomic_write(&cli.config.join("template.yaml"), "proxies: []\n").unwrap();
    atomic_write(
        &cli.config.join("config.yaml"),
        format!("app:\n  port: 4800\n  public_base_url: http://{address}/proxy/\n"),
    )
    .unwrap();
    let output = tokio::task::spawn_blocking(move || cli.run(&["doctor"], 0))
        .await
        .unwrap();
    server.abort();
    for message in [
        "0.0.0.0:4800",
        "4800/tcp",
        "✓ 本机 Agent",
        "✓ 模板",
        "✓ mihomo",
        "✓ 公网地址自检 HTTP 204",
        "主控 4800",
    ] {
        assert!(output.contains(message), "{message}: {output}");
    }
}

#[test]
fn doctor_reports_denied_firewall_access_without_disclosing_command_stderr() {
    let cli = Cli::new();
    cli.program("test-tools/ufw", "echo 'private error' >&2\nexit 1");
    let out = cli.run(&["doctor"], 0);
    assert!(out.contains("请以有权限的用户运行 ufw status"));
    assert!(!out.contains("private error"));
}

#[test]
fn human_status_and_metrics_use_the_same_publication_and_protect_admin_credentials() {
    let cli = Cli::new();
    // A fresh installation creates auth state before persisting config.yaml.
    cli.run(&["auth", "show"], 0);
    let public = "https://example.test/panel";
    atomic_write(
        &cli.config.join("config.yaml"),
        format!("app:\n  public_base_url: {public}/\n"),
    )
    .unwrap();
    atomic_write(
        &cli.config.join("www/clash.yaml"),
        "proxies:\n  - {name: node1, password: private-password}\n  - {name: node2}\n",
    )
    .unwrap();
    let last = json!({
        "status":"success","durationMs":22,"timestamp":"2026-01-01T00:00:00.000Z",
        "detail":"private-message"
    });
    atomic_write(
        &cli.config.join("artifact-state/last-update.json"),
        last.to_string(),
    )
    .unwrap();
    let url = cli.run(&["subscription", "url"], 0);
    let credentials = cli.yaml("auth.yaml");
    let token = credentials["subscription_token"].as_str().unwrap();
    let admin = credentials["admin_token"].as_str().unwrap();
    assert_eq!(url, format!("{public}/clash.yaml?token={token}"));
    let status = cli.run(&["status"], 0);
    let metrics = cli.run(&["metrics"], 0);
    for expected in [
        "Clash config: yes",
        "Nodes: 2",
        "Last update:",
        "Servers online: 0/0",
        "Last generation: success",
        &url,
    ] {
        assert!(status.contains(expected), "{expected}: {status}");
    }
    for expected in [
        "Clash: yes",
        "s old)",
        "Proxies: 2",
        "Last generation: success at 2026-01-01T00:00:00.000Z (22ms)",
    ] {
        assert!(metrics.contains(expected), "{expected}: {metrics}");
    }
    let data = cli.json(&["status", "--json"], 0);
    assert_eq!(data["subscriptionUrl"], url);
    assert_eq!(data["lastGeneration"]["durationMs"], 22);
    assert!(data["lastGeneration"].get("detail").is_none());
    assert!(!metrics.contains(token));
    for sensitive in [admin, "private-password", "private-message"] {
        assert!(!status.contains(sensitive));
        assert!(!metrics.contains(sensitive));
    }
}

#[test]
fn node_reports_distinguish_an_empty_registry_from_a_configured_local_endpoint() {
    let cli = Cli::new();
    assert!(cli.run(&["nodes", "list"], 0).contains("尚未添加服务器"));
    cli.run(&["nodes", "configure", "--local-node"], 0);
    let local = cli.yaml("nodes.yaml");
    let secret = local["nodes"][0]["secret"].as_str().unwrap();
    let original = cli.run(&["nodes", "proxy", "local"], 0);
    assert!(original.contains("Server: (kernel-reported)"));
    assert!(original.contains("Protocols: all"));
    assert!(!original.contains("Saved."));
    let updated = cli.run(
        &[
            "nodes",
            "proxy",
            "local",
            "--server",
            "edge.example",
            "--sni",
            "front.example",
            "--cert-verify",
            "strict",
            "--protocols",
            "trojan,hysteria2",
            "--name",
            "Edge",
        ],
        0,
    );
    for text in [
        "Server: edge.example",
        "SNI: front.example",
        "Certificate verification: strict",
        "Protocols: trojan, hysteria2",
        "Display name: Edge",
        "miobridge update",
    ] {
        assert!(updated.contains(text), "{text}: {updated}");
    }
    assert!(!original.contains(secret));
    assert!(!updated.contains(secret));
}
#[test]
fn a_legacy_install_retains_its_existing_subscription_address() {
    let cli = Cli::new();
    atomic_write(&cli.config.join("config.yaml"), "app:\n  port: 4242\n").unwrap();
    let expected = "http://127.0.0.1:4242/clash.yaml";
    assert_eq!(cli.run(&["subscription", "url"], 0), expected);
    assert_eq!(cli.yaml("auth.yaml")["subscription_required"], false);
    assert_eq!(
        cli.json(&["status", "--json"], 0)["subscriptionUrl"],
        expected
    );
}
