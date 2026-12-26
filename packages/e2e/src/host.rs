//! Deterministic replacements at the Agent and SSH boundaries. A test request
//! can never resolve a user-supplied hostname or execute a host command.
use crate::scenario::{EMPTY_HOST, READY_HOST};
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge::remote::{Output, Session, Target, Transport};
use miobridge_core::nodes::Node;
use miobridge_protocol::{KERNELS, VERSION, iso_now};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Machine {
    installed: HashSet<String>,
    running: bool,
    linger: bool,
    agent_version: String,
    system_user: Option<String>,
}

#[derive(Clone)]
pub struct Hosts {
    machines: Arc<Mutex<HashMap<String, Machine>>>,
    flags: Arc<Mutex<Value>>,
}

impl Hosts {
    pub fn new(flags: Arc<Mutex<Value>>) -> Self {
        let machines = HashMap::from([
            (
                READY_HOST.into(),
                Machine {
                    installed: HashSet::from(["sing-box".into(), "xray".into()]),
                    running: true,
                    linger: true,
                    agent_version: "1.0.0-e2e".into(),
                    system_user: None,
                },
            ),
            (EMPTY_HOST.into(), Machine::default()),
        ]);
        Self {
            machines: Arc::new(Mutex::new(machines)),
            flags,
        }
    }
    pub fn linger(&self, enabled: bool) {
        if let Some(host) = self.machines.lock().unwrap().get_mut(READY_HOST) {
            host.linger = enabled;
        }
    }
    pub fn agent(&self, node: &Node, path: &str) -> Result<Value> {
        let machines = self.machines.lock().unwrap();
        // The unprovisioned fixture has an empty source catalog. It
        // still fails the independent heartbeat until an Agent is installed.
        let catalog = path == "/api/urls" && node.host == EMPTY_HOST && node.kernels.is_empty();
        if path == "/health" && self.flags.lock().unwrap()["maintenanceAcceptanceFailure"] == true {
            bail!("公开健康接口不可达");
        }
        let Some(machine) = machines.get(&node.host).filter(|m| m.running || catalog) else {
            bail!("Agent is offline")
        };
        let mut sources = vec![];
        let mut kernels = vec![];
        for kind in KERNELS {
            let detected = machine.installed.contains(kind);
            let configured = node.kernels.iter().find(|k| k.kind == kind);
            let monitored = configured.is_some();
            let active = detected && monitored;
            let count = match (kind, active) {
                ("sing-box", true) => 3,
                (_, true) => 1,
                _ => 0,
            };
            let mut entry = json!({"type":kind,"detected":detected,"monitored":monitored,
                "accessible":active,"nodesCount":count,"configPaths":[]});
            if detected {
                entry["version"] = version(kind).into();
                let file = configured
                    .and_then(|k| k.config_path.clone())
                    .unwrap_or_else(|| format!("/etc/{kind}/config.json"));
                entry["configPaths"] = json!([file]);
            }
            for i in 0..count {
                let url = format!(
                    "trojan://fixture@{}-{kind}-{i}.example.test:443#route-{i}",
                    node.id
                );
                sources.push(json!({"kernel":kind,"url":url}));
            }
            kernels.push(entry);
        }
        match path.split('?').next().unwrap_or_default() {
            "/health" | "/api/health" => Ok(
                json!({"status":"healthy","uptime":7200,"version":machine.agent_version,
                "mihomoAvailable":true,"mihomoVersion":"v1.19.0-e2e"}),
            ),
            "/api/status" | "/api/urls" => {
                Ok(json!({"sources":sources,"kernels":kernels,"collectedAt":iso_now()}))
            }
            "/api/logs" => Ok(
                json!({"nodeId":node.id,"nodeName":node.name,"file":"journalctl","files":["journalctl"],
                "lines":[json!({"level":"info","timestamp":iso_now(),"component":"agent","message":"fixture agent ready"}).to_string()],"updatedAt":iso_now()}),
            ),
            _ => bail!("Unknown test Agent path {path}"),
        }
    }
}
fn version(kind: &str) -> &'static str {
    match kind {
        "sing-box" => "1.12.0-e2e",
        "xray" => "25.1-e2e",
        _ => "5.2.0-e2e",
    }
}

struct Connection {
    hosts: Hosts,
    host: String,
}

#[async_trait]
impl Transport for Hosts {
    async fn network(&self, _: &Target) -> [(bool, String); 2] {
        let available = self.flags.lock().unwrap()["nodePreflightFailure"] != "ssh";
        [
            (true, "127.0.0.1".into()),
            (
                available,
                if available {
                    "SSH 可达"
                } else {
                    "SSH 连接失败"
                }
                .into(),
            ),
        ]
    }
    async fn connect(
        &self,
        target: &mut Target,
        _: Duration,
        _: Duration,
    ) -> Result<Box<dyn Session>> {
        ensure!(
            self.flags.lock().unwrap()["nodePreflightFailure"] != "ssh",
            "SSH 连接失败（E2E fixture）"
        );
        if target.host_key.is_empty() {
            target.host_key = match target.node.host.as_str() {
                READY_HOST => "SHA256:e2e-ready-host-key",
                EMPTY_HOST => "SHA256:e2e-empty-host-key",
                _ => "SHA256:e2e-test-host-key",
            }
            .into();
        }
        Ok(Box::new(Connection {
            hosts: self.clone(),
            host: target.node.host.clone(),
        }))
    }
}
fn ok(output: &str) -> Result<Output> {
    Ok(Output {
        stdout: output.into(),
        ..Default::default()
    })
}
fn err(message: &str) -> Result<Output> {
    Ok(Output {
        code: 1,
        stderr: message.into(),
        ..Default::default()
    })
}
#[async_trait]
impl Session for Connection {
    async fn close(self: Box<Self>) -> Result<()> {
        Ok(())
    }
    async fn run(&self, cmd: &str, _: Option<&str>) -> Result<Output> {
        let fail = self.hosts.flags.lock().unwrap()["deploymentOutcome"] == "error";
        let mut machines = self.hosts.machines.lock().unwrap();
        let machine = machines.entry(self.host.clone()).or_default();
        match cmd {
            "uname -m" => return ok("x86_64"),
            "uname -s" => return ok("Linux"),
            "id -un" => return ok("miobridge"),
            "id -u" => return ok("0"),
            "printf %s \"$HOME\"" => return ok("/home/miobridge"),
            "command -v curl || command -v wget" => return ok("/usr/bin/curl"),
            _ => {}
        }
        if cmd.starts_with("df -Pk ") {
            return ok("4194304");
        }
        if cmd.starts_with("test -x /usr/local/bin/miobridge-agent") {
            return err("");
        }
        if cmd.starts_with("test -x \"$HOME/.local/bin/miobridge-agent\"") {
            return if machine.agent_version.is_empty() {
                err("")
            } else {
                ok("")
            };
        }
        if cmd.starts_with("if test -f") && cmd.contains("miobridge-service.json") {
            let Some(user) = &machine.system_user else {
                return ok("");
            };
            return ok(
                &json!({"mode":"system","user":user,"home":format!("/home/{user}"),"managed":true,
                "sourceUser":"miobridge","sourceHome":"/home/miobridge",
                "binaryPath":format!("/home/{user}/.config/miobridge/bin/miobridge-agent"),
                "configPath":format!("/home/{user}/.config/miobridge/agent/agent.yaml"),
                "unitPath":"/etc/systemd/system/miobridge-agent.service"})
                .to_string(),
            );
        }
        if cmd.starts_with("getent passwd") {
            let user = cmd
                .split_whitespace()
                .nth(2)
                .unwrap_or("agent")
                .trim_matches('\'');
            return ok(&format!("{user}:x:1002:1002::/home/{user}:/bin/bash"));
        }
        if cmd.contains("loginctl show-user") {
            return ok(if machine.linger { "yes" } else { "no" });
        }
        if cmd.contains("loginctl enable-linger") {
            machine.linger = true;
            return ok("");
        }
        if cmd.contains("show miobridge-agent.service") {
            return ok(&format!(
                "UnitFileState=enabled\nActiveState={}\nNRestarts=0\nLoadState=loaded",
                if machine.running {
                    "active"
                } else {
                    "inactive"
                }
            ));
        }
        if cmd.contains("port=0") {
            return ok("49152");
        }
        if cmd.contains("原端口仍被其他进程占用") {
            let line = cmd
                .lines()
                .find(|line| line.contains("miobridge-service.json"))
                .unwrap();
            let token = line.split_whitespace().nth(2).unwrap().trim_matches('\'');
            let receipt: Value = serde_json::from_slice(&STANDARD.decode(token)?)?;
            machine.system_user = receipt["user"].as_str().map(str::to_owned);
            machine.running = true;
            return ok("");
        }
        if cmd.starts_with("for attempt") || cmd.contains("/health") {
            return ok(&json!({"status":"healthy","version":machine.agent_version}).to_string());
        }
        if cmd.contains("url [name]") {
            let kind = KERNELS.into_iter().find(|kind| cmd.contains(kind)).unwrap();
            return if machine.installed.contains(kind) {
                ok(version(kind))
            } else {
                err("missing")
            };
        }
        if cmd.contains("install.sh") {
            if fail {
                return err("运行时安装失败（E2E fixture）");
            }
            if let Some(kind) = KERNELS
                .into_iter()
                .find(|kind| cmd.contains(&format!("miobridge-{kind}-install")))
            {
                machine.installed.insert(kind.into());
            }
        }
        if cmd.contains("uninstall") {
            for kind in KERNELS {
                if cmd.contains(kind) {
                    machine.installed.remove(kind);
                }
            }
        }
        if cmd.contains("sha256sum") && cmd.contains("miobridge-agent") {
            if fail {
                return err("Agent 安装失败（E2E fixture）");
            }
            machine.agent_version = VERSION.into();
        }
        if cmd.contains("is-active") {
            return ok(if machine.running {
                "active"
            } else {
                "inactive"
            });
        }
        if cmd.contains("systemctl") && cmd.contains("miobridge-agent") {
            if cmd.contains("stop ") || cmd.contains("disable --now") {
                machine.running = false;
            }
            if cmd.contains("start ") || cmd.contains("enable --now") {
                machine.running = true;
            }
        }
        if cmd.contains("--version") {
            return ok(&machine.agent_version);
        }
        ok("")
    }
}
