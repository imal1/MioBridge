use anyhow::{Context, Result, bail, ensure};
use miobridge_protocol::{DEFAULT_PORT, KERNELS, Kernel};
use serde::Deserialize;
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

pub enum Command {
    Version,
    Check(PathBuf),
    Serve(PathBuf),
}

pub fn command(args: impl IntoIterator<Item = String>) -> Result<Command> {
    let mut args = args.into_iter();
    let mut path = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-v" if path.is_none() && args.next().is_none() => {
                return Ok(Command::Version);
            }
            "--config" | "--check-config" => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .with_context(|| format!("{arg} requires a path"))?;
                if arg == "--check-config" {
                    ensure!(
                        path.is_none() && args.next().is_none(),
                        "--check-config cannot be combined with another command"
                    );
                    return Ok(Command::Check(value.into()));
                }
                path = Some(PathBuf::from(value));
            }
            "--version" | "-v" => bail!("{arg} cannot be combined with another command"),
            _ => bail!("unknown option: {arg}"),
        }
    }
    let path = path
        .or_else(|| {
            env::var_os("MIOBRIDGE_AGENT_CONFIG")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default())
                .join(".config/miobridge-agent/agent.yaml")
        });
    Ok(Command::Serve(path))
}

#[derive(Deserialize)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub secret: String,
}

#[derive(Deserialize)]
pub struct Config {
    pub node: Identity,
    pub kernels: Vec<Kernel>,
    #[serde(default = "default_port")]
    pub port: u16,
}
fn default_port() -> u16 {
    DEFAULT_PORT
}

impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        ensure!(
            path.is_file(),
            "Agent config does not exist: {}",
            path.display()
        );
        let source = fs::read_to_string(path)?;
        Self::parse(&source)
    }

    fn parse(source: &str) -> Result<Self> {
        // Preserve the strict hierarchy accepted by the bootstrap installer.
        // Incorrectly indented configPath must never silently select /etc.
        let mut section = false;
        let mut explicit_empty = false;
        let mut properties = HashSet::new();
        for row in source.lines() {
            let text = row.trim();
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            let indent = row.len() - row.trim_start().len();
            if indent == 0 {
                let key = text.split('#').next().unwrap_or("").trim();
                section = key == "kernels:";
                explicit_empty |= key
                    .strip_prefix("kernels:")
                    .is_some_and(|v| v.trim() == "[]");
                continue;
            }
            if !section {
                continue;
            }
            if let Some(item) = text.strip_prefix('-') {
                ensure!(
                    row.starts_with("  ") && indent == 2,
                    "Kernel list item must use exactly two spaces of indentation"
                );
                ensure!(
                    item.trim_start().starts_with("type:"),
                    "Invalid kernel entry: expected \"- type:\""
                );
                properties.clear();
                properties.insert("type");
            } else {
                ensure!(
                    !properties.is_empty(),
                    "Kernel property must belong to a list item"
                );
                ensure!(
                    row.starts_with("    ") && indent == 4,
                    "Kernel property must use exactly four spaces of indentation"
                );
                let (key, _) = text
                    .split_once(':')
                    .with_context(|| format!("Malformed kernel property: \"{text}\""))?;
                let key = key.trim();
                ensure!(
                    matches!(key, "configPath" | "type"),
                    "Unknown kernel property: \"{key}\""
                );
                ensure!(
                    properties.insert(key),
                    "Duplicate kernel property: \"{key}\""
                );
            }
        }
        let mut cfg: Self = serde_yaml_ng::from_str(source).map_err(|error| {
            let message = error.to_string();
            if message.starts_with("port:") {
                anyhow::anyhow!("Invalid Agent port")
            } else if message.contains("kernels") {
                anyhow::anyhow!("Invalid kernels configuration: at least one kernel is required or use kernels: []")
            } else {
                anyhow::anyhow!("Invalid Agent configuration at {:?}", error.location())
            }
        })?;
        ensure!(
            explicit_empty || !cfg.kernels.is_empty(),
            "Invalid kernels configuration: at least one kernel is required or use kernels: []"
        );
        ensure!(!cfg.node.id.trim().is_empty(), "Agent node.id is required");
        ensure!(
            !cfg.node.name.trim().is_empty(),
            "Agent node.name is required"
        );
        ensure!(
            !cfg.node.secret.trim().is_empty(),
            "Agent node.secret is required"
        );
        ensure!(cfg.port != 0, "Invalid Agent port: \"0\"");
        let mut seen = HashSet::new();
        for (index, k) in cfg.kernels.iter_mut().enumerate() {
            ensure!(
                KERNELS.contains(&k.kind.as_str()),
                "Unsupported kernel type at index {index}: \"{}\"",
                k.kind
            );
            ensure!(
                seen.insert(k.kind.clone()),
                "Duplicate kernel type: \"{}\"",
                k.kind
            );
            if k.config_path.as_deref().unwrap_or_default().is_empty() {
                k.config_path = Some(k.default_path());
            }
            ensure!(
                k.config_path.as_ref().is_some_and(|p| !p.trim().is_empty()),
                "Kernel config path is required: \"{}\"",
                k.kind
            );
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "node:\n  id: n1\n  name: '测试 #1'\n  secret: 'abc#secret'\n";

    #[test]
    fn accepts_agent_only_and_multi_kernel_configs() {
        let agent = Config::parse(&format!("{BASE}kernels: []\n")).unwrap();
        assert_eq!(agent.node.name, "测试 #1");
        assert_eq!(agent.node.secret, "abc#secret");
        assert_eq!(agent.port, 3001);
        assert!(agent.kernels.is_empty());
        let full = Config::parse(&format!("{BASE}kernels:\n  - type: sing-box\n  - type: v2ray\n    configPath: /opt/custom.json\nport: 4030\n")).unwrap();
        assert_eq!(full.port, 4030);
        assert_eq!(
            full.kernels[0].config_path.as_deref(),
            Some("/etc/sing-box/config.json")
        );
        assert_eq!(
            full.kernels[1].config_path.as_deref(),
            Some("/opt/custom.json")
        );
        let example =
            include_str!("../agent.yaml.example").replace("secret: \"\"", "secret: \"test\"");
        assert_eq!(Config::parse(&example).unwrap().kernels.len(), 2);
    }

    #[test]
    fn rejects_bad_hierarchies_duplicates_and_ports() {
        for tail in [
            "kernels:",
            "kernels:\n  - type: clash",
            "kernels:\n  - type: xray\n  - type: xray",
            "kernels:\n - type: xray",
            "kernels:\n  - type: xray\n   configPath: /a",
            "kernels:\n    configPath: /a\n  - type: xray",
            "kernels:\n  - type: xray\n    configPat: /a",
            "kernels:\n  - type: xray\n    type: v2ray",
            "kernels:\n  - type: xray\n    configPath: /a\n    configPath: /b",
            "kernels: []\nport: 0",
            "kernels: []\nport: 65536",
            "kernels: []\nport: abc",
        ] {
            assert!(Config::parse(&format!("{BASE}{tail}")).is_err(), "{tail}");
        }
    }
    #[test]
    fn validates_identity() {
        for part in ["id: n1", "name: '测试 #1'", "secret: 'abc#secret'"] {
            assert!(Config::parse(&format!("{}kernels: []", BASE.replace(part, ""))).is_err());
        }
    }
    #[test]
    fn rejects_mixed_commands() {
        for args in [
            "--config",
            "--check-config",
            "--version --config a",
            "--config a --version",
            "--check-config x --config a",
            "--invalid",
            "--config --check-config",
        ] {
            assert!(
                command(args.split_whitespace().map(String::from)).is_err(),
                "{args}"
            );
        }
        assert!(matches!(
            command(["--check-config".into(), "tmp".into()]).unwrap(),
            Command::Check(_)
        ));
    }
}
