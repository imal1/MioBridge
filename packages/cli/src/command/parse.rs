//! The CLI distinguishes bad arguments (exit 2) from failed operations (1).
//! Parsing never opens the live config or touches an Agent.
use anyhow::{Context, Result, bail, ensure};
use miobridge_core::{config::parse_yaml, nodes::valid_runtime_user};
use serde_json::{Map, Value, json};

#[derive(Debug, PartialEq)]
pub enum Command<'a> {
    Help,
    Version,
    Doctor,
    Setup {
        yes: bool,
        local: Option<bool>,
    },
    Configure(Option<bool>),
    AgentConfig(&'a str),
    List,
    UpgradeLocal,
    Inspect {
        action: &'a str,
        id: &'a str,
        user: Option<&'a str>,
    },
    Proxy {
        id: &'a str,
        clear: bool,
        changes: Map<String, Value>,
    },
    Dashboard(&'a str),
    Credentials {
        reset: bool,
    },
    Auth {
        rotate: bool,
        subscription: bool,
    },
    SubscriptionUrl {
        qr: bool,
    },
    Upgrade,
    Uninstall {
        purge: bool,
    },
    Status,
    Metrics,
    Update,
    ConfigPath,
    ConfigShow,
    ConfigGet(&'a str),
    ConfigSet(&'a str, Value),
    ConfigValidate(Option<&'a str>),
    Logs {
        lines: usize,
        level: &'a str,
        follow: bool,
    },
}

#[derive(Debug)]
pub struct Arguments<'a> {
    pub command: Command<'a>,
    pub json: bool,
}
impl Arguments<'_> {
    pub fn structured_error(&self) -> bool {
        self.json
            && matches!(
                self.command,
                Command::Inspect { .. } | Command::Proxy { .. }
            )
    }
}

fn local(args: &[&str], setup: bool) -> Result<(bool, Option<bool>)> {
    let mut enabled = None;
    let mut yes = false;
    for &arg in args {
        match arg {
            "--yes" | "-y" if setup => yes = true,
            "--local-node" | "--no-local-node" => {
                let choice = arg == "--local-node";
                ensure!(
                    enabled.is_none_or(|old| old == choice),
                    "Choose only one of --local-node or --no-local-node"
                );
                enabled = Some(choice);
            }
            _ => bail!("Unexpected argument: {arg}"),
        }
    }
    Ok((yes, enabled))
}
fn value<'a>(option: &str, input: Option<&'a str>) -> Result<&'a str> {
    input
        .filter(|s| !s.starts_with("--"))
        .with_context(|| format!("{option} requires a value"))
}

fn proxy<'a>(id: &'a str, options: &[&str], json: &mut bool) -> Result<Command<'a>> {
    let mut clear = false;
    let mut changes = Map::new();
    let mut args = options.iter().copied();
    while let Some(option) = args.next() {
        let field = match option {
            "--json" if !*json => {
                *json = true;
                continue;
            }
            "--clear" if !clear => {
                clear = true;
                continue;
            }
            "--server" => "server",
            "--sni" => "sni",
            "--cert-verify" => "certVerify",
            "--protocols" => "protocols",
            "--name" => "displayName",
            _ => bail!("Unexpected argument: {option}"),
        };
        ensure!(
            !changes.contains_key(field),
            "{option} was given more than once"
        );
        let raw = value(option, args.next())?.trim();
        let next = match (field, raw) {
            (_, "") | ("certVerify", "inherit") | ("protocols", "all") => Value::Null,
            ("certVerify", p) if !matches!(p, "strict" | "insecure") => {
                bail!("--cert-verify must be strict, insecure or inherit")
            }
            ("protocols", list) => json!(
                list.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            ),
            _ => raw.into(),
        };
        changes.insert(field.into(), next);
    }
    ensure!(
        !clear || changes.is_empty(),
        "--clear cannot be combined with other subscription endpoint options"
    );
    Ok(Command::Proxy { id, clear, changes })
}

pub fn parse<'a>(args: &[&'a str]) -> Result<Arguments<'a>> {
    use Command::*;
    let mut json = false;
    let command = match args {
        [] | ["help" | "-h" | "--help"] => Help,
        ["version" | "-v" | "--version"] => Version,
        ["doctor"] => Doctor,
        ["auth", action @ ("init" | "reset-password")] => Credentials {
            reset: *action == "reset-password",
        },
        ["auth", action @ ("show" | "rotate"), rest @ ..]
            if matches!(rest, [] | ["--subscription"]) =>
        {
            Auth {
                rotate: *action == "rotate",
                subscription: !rest.is_empty(),
            }
        }
        ["subscription", "url", rest @ ..] if matches!(rest, [] | ["--qr"]) => SubscriptionUrl {
            qr: !rest.is_empty(),
        },
        ["setup", rest @ ..] => {
            let (yes, local) = local(rest, true)?;
            Setup { yes, local }
        }
        ["nodes", "configure", rest @ ..] => Configure(local(rest, false)?.1),
        ["nodes", "agent-config", "--output", path]
            if !path.is_empty() && !path.starts_with("--") =>
        {
            AgentConfig(path)
        }
        ["nodes", "agent-config", ..] => {
            bail!("Usage: miobridge nodes agent-config --output <agent.yaml>")
        }
        ["nodes", "upgrade-local"] => UpgradeLocal,
        ["nodes", "list", rest @ ..] if matches!(rest, [] | ["--json"]) => {
            json = !rest.is_empty();
            List
        }
        ["nodes", "proxy", id, options @ ..] if !id.is_empty() && !id.starts_with("--") => {
            proxy(id, options, &mut json)?
        }
        ["nodes", "proxy", ..] => bail!(
            "Usage: miobridge nodes proxy <id> [--server <domain>] [--sni <domain>] [--cert-verify strict|insecure|inherit] [--protocols <list>|all] [--name <display-name>] [--clear] [--json]"
        ),
        [
            "nodes",
            action @ ("diagnose" | "repair" | "migrate-service"),
            tail @ ..,
        ] => {
            let migrate = *action == "migrate-service";
            let mut options = tail.iter().copied();
            let id = options
                .next()
                .filter(|id| !id.is_empty() && !id.starts_with("--"))
                .with_context(|| {
                    format!(
                        "Usage: miobridge nodes {action} <id>{} [--json]",
                        if migrate { " --user <nonroot>" } else { "" }
                    )
                })?;
            let mut user = None;
            while let Some(option) = options.next() {
                match option {
                    "--json" if !json => json = true,
                    "--user" if migrate && user.is_none() => {
                        user = Some(value(option, options.next())?)
                    }
                    _ => bail!("Unexpected argument: {option}"),
                }
            }
            ensure!(
                !migrate || user.is_some_and(valid_runtime_user),
                "--user must name an existing non-root runtime user"
            );
            Inspect { action, id, user }
        }
        [
            "dashboard",
            action @ ("foreground" | "start" | "stop" | "restart" | "url" | "status"),
        ] => Dashboard(action),
        ["dashboard", "status", "--json"] => {
            json = true;
            Dashboard("status")
        }
        ["upgrade"] => Upgrade,
        ["uninstall", rest @ ..] if matches!(rest, [] | ["--purge"]) => Uninstall {
            purge: !rest.is_empty(),
        },
        [kind @ ("status" | "metrics" | "update"), rest @ ..]
            if matches!(rest, [] | ["--json"]) =>
        {
            json = !rest.is_empty();
            match *kind {
                "status" => Status,
                "metrics" => Metrics,
                _ => Update,
            }
        }
        ["config", "path"] => ConfigPath,
        ["config", "show", rest @ ..] if matches!(rest, [] | ["--json"]) => {
            json = !rest.is_empty();
            ConfigShow
        }
        ["config", "get", path, rest @ ..]
            if !path.starts_with("--") && matches!(rest, [] | ["--json"]) =>
        {
            json = !rest.is_empty();
            ConfigGet(path)
        }
        ["config", "set", path, raw] if !path.starts_with("--") => {
            ConfigSet(path, parse_yaml(raw)?)
        }
        ["config", "validate", rest @ ..] => {
            let mut file = None;
            let mut options = rest.iter().copied();
            while let Some(option) = options.next() {
                match option {
                    "--json" if !json => json = true,
                    "--file" if file.is_none() => file = Some(value(option, options.next())?),
                    _ => bail!("Unexpected argument: {option}"),
                }
            }
            ConfigValidate(file)
        }
        ["logs", rest @ ..] => {
            let mut options = rest.iter().copied();
            let mut lines = 200;
            let mut level = "";
            let mut follow = false;
            while let Some(option) = options.next() {
                match option {
                    "--follow" => follow = true,
                    "--level" => level = value(option, options.next())?,
                    "--lines" => {
                        lines = value(option, options.next())?
                            .parse::<usize>()
                            .ok()
                            .filter(|n| (1..=10000).contains(n))
                            .context("--lines must be an integer from 1 to 10000")?
                    }
                    _ => bail!("Unexpected argument: {option}"),
                }
            }
            Logs {
                lines,
                level,
                follow,
            }
        }
        [kind @ ("config" | "nodes" | "dashboard" | "auth" | "subscription")] => {
            bail!("Missing {kind} action")
        }
        [
            kind @ ("config" | "nodes" | "dashboard" | "auth" | "subscription"),
            action,
            ..,
        ] => bail!("Unknown {kind} action: {action}"),
        [
            "status" | "metrics" | "update" | "doctor" | "upgrade" | "uninstall" | "help" | "-h"
            | "--help" | "version" | "-v" | "--version",
            arg,
            ..,
        ] => bail!("Unexpected argument: {arg}"),
        [first, ..] => bail!("Unknown command: {first}"),
    };
    Ok(Arguments { command, json })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_flags_never_reach_the_runtime() {
        for args in [
            &["upgrade", "--purge"][..],
            &["dashboard", "start", "--json"],
            &["config", "set", "x", "["],
            &["setup", "--no-local-node", "--local-node"],
            &["nodes", "agent-config", "--output"],
            &["nodes", "repair", "--json"],
            &["nodes", "migrate-service", "node", "--user", "root"],
            &["nodes", "proxy", "id", "--server", "domain", "--clear"],
            &["nodes", "proxy", "id", "--sni", "a", "--sni", "b"],
            &["nodes", "proxy", "id", "--protocols", "--json"],
            &["nodes", "proxy", "id", "--cert-verify", "yes"],
            &["logs", "--lines", "10001"],
            &["logs", "--lines", "-1"],
            &["metrics", "--json", "--json"],
            &["auth", "reset-password", "--password", "secret"],
            &["uninstall", "--yes"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
    #[test]
    fn flags_and_empty_fields_preserve_cli_meaning() {
        assert_eq!(
            parse(&["setup", "-y", "--no-local-node"]).unwrap().command,
            Command::Setup {
                yes: true,
                local: Some(false)
            }
        );
        let opts = parse(&[
            "nodes",
            "proxy",
            "foo",
            "--json",
            "--name",
            "",
            "--cert-verify",
            "inherit",
            "--protocols",
            "ss, trojan",
        ])
        .unwrap();
        assert!(opts.structured_error());
        let Command::Proxy { changes, .. } = opts.command else {
            panic!()
        };
        assert_eq!(
            Value::Object(changes),
            json!({"displayName":null,"certVerify":null,"protocols":["ss","trojan"]})
        );
        assert_eq!(
            parse(&["config", "set", "app.port", "3000"])
                .unwrap()
                .command,
            Command::ConfigSet("app.port", json!(3000))
        );
        assert_eq!(
            parse(&["config", "validate", "--json", "--file", "local.yml"])
                .unwrap()
                .command,
            Command::ConfigValidate(Some("local.yml"))
        );
    }
}
