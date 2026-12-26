//! Exercise the release entry point with a private home and no host services.
use anyhow::{Context, Result, ensure};
use miobridge_protocol::VERSION;
use serde_json::{Value, json};
use std::{
    fs, net::TcpListener, os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

fn agent(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_miobridge-agent"));
    cmd.kill_on_drop(true)
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
        .env("HOME", home)
        .env("PATH", home.join("bin"))
        .env("MIOBRIDGE_AGENT_HOST", "127.0.0.1")
        .current_dir(home)
        .stdin(Stdio::null());
    cmd
}

fn config(port: u16) -> String {
    format!(
        "node:\n  id: edge\n  name: Fixture\n  secret: do-not-print\nport: {port}\nkernels: []\n"
    )
}

#[tokio::test]
async fn check_config_never_opens_a_port_and_errors_do_not_print_the_secret() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path();
    let version = agent(home).arg("--version").output().await?;
    assert!(version.status.success());
    assert_eq!(String::from_utf8(version.stdout)?.trim(), VERSION);

    let socket = TcpListener::bind("127.0.0.1:0")?;
    let path = home.join("agent.yaml");
    fs::write(&path, config(socket.local_addr()?.port()))?;
    let checked = agent(home)
        .arg("--check-config")
        .arg(&path)
        .output()
        .await?;
    assert!(checked.status.success());
    let bind = agent(home).arg("--config").arg(&path).output().await?;
    assert_eq!(bind.status.code(), Some(1));
    assert!(String::from_utf8(bind.stderr)?.contains("Agent listen"));

    fs::write(&path, config(0))?;
    let invalid = agent(home)
        .arg("--check-config")
        .arg(&path)
        .output()
        .await?;
    assert_eq!(invalid.status.code(), Some(1));
    assert!(!String::from_utf8(invalid.stderr)?.contains("do-not-print"));
    let missing = agent(home).arg("--config").output().await?;
    assert_eq!(missing.status.code(), Some(2));
    Ok(())
}

#[tokio::test]
async fn real_listener_filters_private_logs_and_shuts_down_cleanly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path();
    let bin = home.join("bin");
    let logs = home.join(".local/share/miobridge-agent");
    fs::create_dir(&bin)?;
    fs::create_dir_all(&logs)?;
    let journal = bin.join("journalctl");
    fs::write(
        &journal,
        "#!/bin/sh\n[ \"$1\" = --user ] && exit 1\nprintf 'info started\\nWARN socket offline\\nerror other\\n'\n",
    )?;
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o700))?;
    fs::write(
        logs.join("agent.log"),
        "INFO ready\nerror retry failed\nERROR service restored\n",
    )?;

    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let path = home.join("standalone.yaml");
    fs::write(&path, config(port))?;
    let mut server = agent(home)
        .env("MIOBRIDGE_AGENT_CONFIG", path)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = BufReader::new(server.stdout.take().context("stdout")?).lines();
    let started = timeout(Duration::from_secs(5), output.next_line())
        .await??
        .context("Agent exited before startup")?;
    assert!(started.contains(&port.to_string()));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()?;
    for (query, source, lines) in [
        (
            "file=agent.log&level=error&q=retry%20failed",
            "agent.log",
            json!(["error retry failed"]),
        ),
        (
            "file=unknown&level=warn&q=socket",
            "journalctl",
            json!(["WARN socket offline"]),
        ),
    ] {
        let response: Value = client
            .get(format!("http://127.0.0.1:{port}/api/logs?{query}"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(response["data"]["nodeId"], "edge");
        assert_eq!(response["data"]["nodeName"], "Fixture");
        assert_eq!(response["data"]["file"], source);
        assert_eq!(response["data"]["lines"], lines);
        assert!(!response.to_string().contains("do-not-print"));
    }
    let id = server.id().context("agent is running")?;
    ensure!(
        Command::new("kill")
            .arg("-TERM")
            .arg(id.to_string())
            .status()
            .await?
            .success()
    );
    assert!(
        timeout(Duration::from_secs(4), server.wait())
            .await??
            .success()
    );
    Ok(())
}
