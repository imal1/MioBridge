mod doctor;
mod nodes;
mod output;
pub mod parse;

use anyhow::{Result, ensure};
use miobridge::{
    dashboard::{
        self,
        daemon::{Address, Daemon},
    },
    setup,
};
use miobridge_core::{Config, MioBridgeCore, RuntimePaths, config};
use miobridge_protocol::VERSION;
use parse::{Arguments, Command};
use serde::Serialize;
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal},
    path::Path,
    sync::Arc,
    time::Duration,
};

pub struct Outcome {
    pub message: String,
    pub success: bool,
}
impl Outcome {
    fn new(message: impl Into<String>, success: bool) -> Self {
        Self {
            message: message.into(),
            success,
        }
    }
    fn ok(message: impl Into<String>) -> Self {
        Self::new(message, true)
    }
    fn json(data: impl Serialize) -> Result<Self> {
        Ok(Self::ok(serde_json::to_string(&data)?))
    }
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
pub fn localize(en: &'static str, zh: &'static str) -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| env::var(key).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let bytes = locale.as_bytes();
    if bytes.len() >= 3
        && bytes[..2].eq_ignore_ascii_case(b"zh")
        && matches!(bytes[2], b'_' | b'-' | b'.')
    {
        zh
    } else {
        en
    }
}

async fn credentials(core: &MioBridgeCore, reset: bool) -> Result<Outcome> {
    ensure!(
        io::stdin().is_terminal(),
        "{}",
        localize(
            "Run this command in an interactive terminal.",
            "请在交互式终端运行此命令。"
        )
    );
    let username = rpassword::prompt_password(localize(
        "Username (input hidden): ",
        "用户名（输入隐藏）：",
    ))?;
    let password = rpassword::prompt_password(localize("Password: ", "密码："))?;
    let confirmation = rpassword::prompt_password(localize("Confirm password: ", "确认密码："))?;
    ensure!(
        password == confirmation,
        "{}",
        localize("Passwords do not match.", "两次输入的密码不一致。")
    );
    core.auth
        .set_credentials(&username, &password, reset)
        .await?;
    Ok(Outcome::ok(if reset {
        localize(
            "Administrator credentials reset. Sign in again on all browsers.",
            "管理员凭据已重置，请在所有浏览器中重新登录。",
        )
    } else {
        localize("Administrator login initialized.", "管理员登录已初始化。")
    }))
}

async fn dashboard(core: Arc<MioBridgeCore>, action: &str, json: bool) -> Result<Outcome> {
    let daemon = Daemon::new(&core.config)?;
    let base = &daemon.address.public;
    let mut status = match action {
        "url" => return Ok(Outcome::ok(base)),
        "restart" => {
            daemon.restart(None).await?;
            return Ok(Outcome::ok(format!("控制台已重启: {base}")));
        }
        "foreground" => {
            dashboard::foreground(core, &daemon.address.host, daemon.address.port).await?;
            return Ok(Outcome::ok(""));
        }
        "start" => daemon.start().await?,
        "stop" => daemon.stop().await?,
        _ => daemon.status().await,
    };
    status.message.push_str(&format!(
        "\n控制台: {base}\n初始化管理员账号: miobridge auth init"
    ));
    let text = if json {
        serde_json::to_string(&status)?
    } else {
        status.display()
    };
    Ok(Outcome::new(text, status.success()))
}
fn show(data: Value, json: bool) -> Result<Outcome> {
    if json {
        return Outcome::json(data);
    }
    let text = match data {
        Value::String(s) => s,
        Value::Bool(_) | Value::Number(_) => data.to_string(),
        _ => serde_yaml_ng::to_string(&data)?.trim_end().to_owned(),
    };
    Ok(Outcome::ok(text))
}
fn validate(config: &Config, file: Option<&str>, json: bool) -> Result<Outcome> {
    let result = match file {
        Some(path) => config::validate_source(&fs::read_to_string(path)?),
        None if !config.paths.config.exists() => config::validate(&serde_json::json!({})),
        None => config::validate_source(&config.source()?),
    };
    let text = if json {
        serde_json::to_string(&result)?
    } else if result.valid {
        "配置有效".into()
    } else {
        format!(
            "配置无效:\n{}",
            result
                .issues
                .iter()
                .map(|i| format!("- {}: {}", i.path, i.message))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    Ok(Outcome::new(text, result.valid))
}

async fn logs(core: &MioBridgeCore, lines: usize, level: &str, follow: bool) -> Result<Outcome> {
    let mut tail = core.log_tail(lines, level)?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        for entry in tail.poll()?.entries {
            println!("{}", entry.content);
        }
        if !follow {
            break;
        }
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break,
            _=term.recv()=>break,
            _=tokio::time::sleep(Duration::from_millis(500))=>{}
        }
    }
    Ok(Outcome::ok(""))
}

pub async fn execute(Arguments { command, json }: Arguments<'_>) -> Result<Outcome> {
    use Command::*;
    let config = || RuntimePaths::discover().map(Config::new);
    let command = match command {
        Help => {
            let text = localize(
                include_str!("../../resources/help.en.txt"),
                include_str!("../../resources/help.zh.txt"),
            );
            return Ok(Outcome::ok(text.trim_end().replace("@VERSION@", VERSION)));
        }
        Version => return Ok(Outcome::ok(VERSION)),
        ConfigPath => return Ok(Outcome::ok(config()?.paths.config.display().to_string())),
        ConfigShow => return show(config()?.load()?, json),
        ConfigGet(path) => {
            let value = config()?.read_field(path)?;
            ensure!(!value.is_null(), "配置字段不存在: {path}");
            return show(value, json);
        }
        ConfigSet(path, value) => {
            let result = config()?.set(&[(path.to_owned(), value)]).await?;
            let effect = if result["restartRequired"] == true {
                "，需要重启 Dashboard 生效"
            } else {
                "并生效"
            };
            return Ok(Outcome::ok(format!("{path} 已保存{effect}")));
        }
        ConfigValidate(file) => return validate(&config()?, file, json),
        other => other,
    };
    let core = Arc::new(MioBridgeCore::discover()?);
    let state = core.state.clone();
    let result = execute_core(core, command, json).await;
    state.flush_releases().await;
    result
}

async fn execute_core(
    core: Arc<MioBridgeCore>,
    command: Command<'_>,
    json: bool,
) -> Result<Outcome> {
    use Command::*;
    match command {
        Doctor => doctor::diagnose(&core).await,
        Credentials { reset } => credentials(&core, reset).await,
        Auth {
            rotate,
            subscription,
        } => {
            let auth = if rotate {
                core.auth.rotate(subscription).await?
            } else {
                core.auth.ensure(None).await?
            };
            let base = Address::from_config(&core.config)?.public;
            Ok(Outcome::ok(format!(
                "控制台: {base}\n管理员令牌: {}\n订阅: {base}/clash.yaml?token={}",
                auth.admin_token, auth.subscription_token
            )))
        }
        SubscriptionUrl { qr } => output::subscription(&core, qr).await,
        Setup { yes, local } => {
            let deps = setup::dependencies(&core, yes).await?;
            let node = setup::configure(&core, local, yes).await?;
            Ok(Outcome::ok(format!("{deps}\n{node}")))
        }
        Configure(enabled) => Ok(Outcome::ok(setup::configure(&core, enabled, false).await?)),
        AgentConfig(path) => {
            setup::export_agent(&core, Path::new(path)).await?;
            Ok(Outcome::ok(format!(
                "Agent configuration written to {path}"
            )))
        }
        List => nodes::list(&core, json).await,
        Proxy { id, clear, changes } => nodes::proxy(&core, id, clear, changes, json).await,
        Inspect { action, id, user } => nodes::inspect(core, id, action, user, json).await,
        UpgradeLocal => nodes::upgrade_local(core).await,
        Upgrade => Ok(Outcome::ok(
            miobridge::upgrade::Upgrade::new(core)?.run().await?,
        )),
        Uninstall { purge } => Ok(Outcome::ok(
            miobridge::upgrade::Upgrade::new(core)?
                .uninstall(purge)
                .await?,
        )),
        Dashboard(action) => dashboard(core, action, json).await,
        Status => output::status(&core, json).await,
        Metrics => output::metrics(&core, json).await,
        Update => output::update(&core, json).await,
        Logs {
            lines,
            level,
            follow,
        } => logs(&core, lines, level, follow).await,
        Help | Version | ConfigPath | ConfigShow | ConfigGet(_) | ConfigSet(..)
        | ConfigValidate(_) => unreachable!(),
    }
}
