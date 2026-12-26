use super::Outcome;
use anyhow::{Context, Result};
use miobridge::{dashboard::daemon::Daemon, platform::home, remote::runtime_user};
use miobridge_core::MioBridgeCore;
use miobridge_protocol::process::run;
use std::{env, time::Duration};
use tokio::process::Command;

async fn inspect(program: &str, args: &[&str]) -> Result<String> {
    let out = run(
        Command::new(program).args(args),
        None,
        Duration::from_secs(8),
        1024 * 1024,
    )
    .await?;
    out.success()
}
async fn firewall() -> String {
    for (name, action) in [("ufw", "status"), ("firewall-cmd", "--list-ports")] {
        let has = env::var_os("PATH")
            .is_some_and(|path| env::split_paths(&path).any(|dir| dir.join(name).is_file()));
        if has {
            return inspect(name, &[action]).await.unwrap_or_else(|_| {
                format!("无法读取防火墙规则，请以有权限的用户运行 {name} {action}")
            });
        }
    }
    "未检测到 ufw/firewalld".into()
}
async fn public_health(base: &str) -> Result<String> {
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?
        .get(format!("{base}/health"))
        .send()
        .await
        .context("公网地址不可达")?;
    Ok(format!(
        "{} 公网地址自检 HTTP {}",
        mark(response.status().is_success()),
        response.status().as_u16()
    ))
}
fn mark(ok: bool) -> &'static str {
    if ok { "✓" } else { "✗" }
}
pub(super) async fn diagnose(core: &MioBridgeCore) -> Result<Outcome> {
    let service = Daemon::new(&core.config)?;
    let home = home()?;
    let has_path = env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|dir| dir == home.join(".local/bin")));
    let (state, ports, firewall) =
        tokio::join!(service.status(), inspect("ss", &["-ltn"]), firewall());
    let mut checks = vec![
        format!(
            "{} 控制台 {}，修复命令 miobridge dashboard start",
            mark(state.state == "running"),
            state.state
        ),
        format!(
            "{} Linger，修复命令 loginctl enable-linger {}",
            mark(state.linger),
            runtime_user()
        ),
        format!(
            "{} PATH，请检查 ~/.local/bin 或使用 CLI 完整路径",
            if has_path { "✓" } else { "!" }
        ),
    ];
    for (label, path, fix) in [
        (
            "mihomo",
            core.config.paths.bin.join("mihomo"),
            "miobridge setup --yes",
        ),
        (
            "模板",
            core.config.template_path(),
            "重新运行安装器或配置 template.user.yaml",
        ),
        (
            "本机 Agent",
            home.join(".local/bin/miobridge-agent"),
            "控制台 → 服务器 → 本机 → 安装 Agent",
        ),
    ] {
        checks.push(if path.exists() {
            format!("✓ {label}")
        } else {
            format!("✗ {label}，修复方式 {fix}")
        });
    }
    checks.push(format!(
        "监听端口\n{}",
        ports.unwrap_or_else(|_| "ss 不可用".into()).trim()
    ));
    checks.push(format!(
        "防火墙\n{}\n请按需检查主控 {} 和子服务器 Agent 端口的防火墙与云安全组规则",
        firewall.trim(),
        service.address.port
    ));
    if core.config.load()?["app"]["public_base_url"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
    {
        checks.push(
            public_health(&service.address.public)
                .await
                .unwrap_or_else(|_| {
                    "✗ 公网地址不可达，请检查 public_base_url、端口和防火墙".into()
                }),
        );
    }
    Ok(Outcome::ok(checks.join("\n")))
}
