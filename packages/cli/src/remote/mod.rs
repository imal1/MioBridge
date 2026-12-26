//! SSH and local adapters for deployment, repair and migration.
//! Normal status, logs and collection use the shared signed HTTP client.
mod transport;
pub use transport::{Connection, LinuxTransport, Output, Session, Transport};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge_core::{
    MioBridgeCore,
    logs::redact,
    nodes::{Acceptance, Node, NodeLocks},
    runtime::{atomic_write, private_dir, read_optional},
};
use miobridge_protocol::DEFAULT_PORT;
use russh::keys::{Algorithm, PrivateKey, decode_secret_key, ssh_key::LineEnding};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
pub fn encoded(value: &str) -> String {
    quote(&STANDARD.encode(value))
}
pub fn user_systemctl(args: &str) -> String {
    format!(
        "XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}\" systemctl --user {}",
        args
    )
}
pub fn runtime_user() -> String {
    // SAFETY: geteuid has no arguments or preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return "root".into();
    }
    std::env::var("USER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "miobridge".into())
}
pub fn ssh_port(input: Option<&Value>) -> Result<u16> {
    match input {
        None => Ok(22),
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .or_else(|| v.as_str()?.parse().ok())
            .filter(|&p| p > 0)
            .context("SSH 端口无效"),
    }
}
pub fn validate_key(key: &str) -> Result<()> {
    ensure!(key.len() <= 64 * 1024, "SSH 私钥不能超过 64 KiB");
    ensure!(key.contains("PRIVATE KEY-----"), "无效的 SSH 私钥");
    let upper = key.to_uppercase();
    ensure!(
        !upper.contains("ENCRYPTED PRIVATE KEY")
            && !upper.contains("4,ENCRYPTED")
            && !upper.contains("DEK-INFO:"),
        "暂不支持带口令的 SSH 私钥"
    );
    Ok(())
}

#[derive(Clone)]
pub struct Target {
    pub node: Node,
    pub local: bool,
    pub user: String,
    pub port: u16,
    pub private_key: bool,
    pub credential: String,
    pub host_key: String,
}
impl Target {
    pub fn clean(&self, msg: &str) -> String {
        redact(
            msg,
            &[
                &self.node.secret,
                &self.credential,
                &STANDARD.encode(self.node.agent_yaml()),
            ],
        )
    }
    pub fn from_input(ssh: &Value) -> Result<Self> {
        ensure!(ssh.is_object(), "请求内容无效");
        let read = |key: &str| ssh[key].as_str().unwrap_or_default().trim().to_owned();
        let host = read("host");
        let user = read("user");
        let method = read("authMethod");
        ensure!(
            !host.is_empty()
                && !user.is_empty()
                && matches!(method.as_str(), "password" | "privateKey"),
            "SSH 连接信息不完整"
        );
        let private_key = method == "privateKey";
        let credential = ssh[method.as_str()]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("SSH 凭据不完整")?
            .to_owned();
        if private_key {
            validate_key(&credential)?;
        }
        let node = Node::parse(
            &json!({"id":"kernel-detection","name":"kernel-detection","host":host,"port":DEFAULT_PORT,"kernels":[]}),
        )?;
        Ok(Self {
            local: false,
            node,
            user,
            port: ssh_port(ssh.get("port"))?,
            private_key,
            credential,
            host_key: read("hostKey"),
        })
    }
}

type Credentials = Arc<Mutex<HashMap<String, (Instant, String)>>>;
#[derive(Clone)]
pub struct Remote {
    pub core: Arc<MioBridgeCore>,
    pub locks: NodeLocks,
    pub acceptance: Acceptance,
    pub transport: Arc<dyn Transport>,
    temporary: Credentials,
}
impl Remote {
    pub fn new(core: Arc<MioBridgeCore>) -> Self {
        Self {
            locks: NodeLocks::new(core.state.clone()),
            core,
            transport: Arc::new(LinuxTransport),
            temporary: Default::default(),
            acceptance: Default::default(),
        }
    }
    pub fn remember(&self, id: &str, credential: &str) {
        let mut all = self.temporary.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|_, (until, _)| *until > Instant::now());
        all.insert(
            id.to_owned(),
            (
                Instant::now() + Duration::from_secs(1800),
                credential.to_owned(),
            ),
        );
    }
    pub fn forget(&self, id: &str) {
        self.temporary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }
    fn temporary(&self, id: &str) -> Option<String> {
        let mut all = self.temporary.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|_, (until, _)| *until > Instant::now());
        all.get(id).map(|(_, v)| v.clone())
    }
    pub async fn target(&self, node: &Node) -> Result<Target> {
        let local = node.id == "local";
        ensure!(local || node.ssh.is_object(), "节点未配置 SSH 连接信息");
        let credential = match self.temporary(&node.id) {
            Some(value) => value,
            None => match node.ssh["credentialRef"].as_str().filter(|s| !s.is_empty()) {
                Some(key) => {
                    if key == "ssh/id_ed25519" {
                        read_optional(&self.core.config.paths.managed(key)?)?
                            .or(self.core.state.get(key).await?)
                            .unwrap_or_default()
                    } else {
                        self.core.state.get(key).await?.unwrap_or_default()
                    }
                }
                None => String::new(),
            },
        };
        ensure!(local || !credential.is_empty(), "节点 SSH 凭据不存在");
        let private_key = !local && node.ssh["authMethod"] == "privateKey";
        if private_key {
            validate_key(&credential)?;
        }
        Ok(Target {
            local,
            node: node.clone(),
            user: if local {
                runtime_user()
            } else {
                node.ssh["user"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("SSH 用户不存在")?
                    .to_owned()
            },
            port: if local {
                0
            } else {
                ssh_port(node.ssh.get("port"))?
            },
            private_key,
            credential,
            host_key: node.ssh["hostKey"].as_str().unwrap_or_default().into(),
        })
    }
    pub async fn resolve(&self, body: &Value) -> Result<Target> {
        if let Some(id) = body["nodeId"].as_str() {
            return self.target(&self.core.repository.find(id).await?).await;
        }
        Target::from_input(&body["ssh"])
    }
    pub async fn connect(&self, mut target: Target) -> Result<Connection> {
        let doc = self.core.config.load()?;
        let duration = |key: &str, default| {
            Duration::from_millis(
                doc["deployment"][key]
                    .as_u64()
                    .unwrap_or(default)
                    .clamp(1, 86_400_000),
            )
        };
        let session = self
            .transport
            .connect(
                &mut target,
                duration("ssh_timeout_ms", 15_000),
                duration("task_timeout_ms", 1_800_000),
            )
            .await
            .map_err(|e| anyhow::anyhow!(target.clean(&e.to_string())))?;
        Ok(Connection { target, session })
    }
    pub async fn open(&self, node: &Node) -> Result<Connection> {
        self.connect(self.target(node).await?).await
    }
    async fn controller_key(&self) -> Result<(String, String)> {
        let _guard = self.core.state.lock("ssh-key-generation").await?;
        let dir = self.core.config.paths.base.join("ssh");
        private_dir(&dir)?;
        let file = dir.join("id_ed25519");
        let (private, key) = if let Some(text) = read_optional(&file)? {
            let key = decode_secret_key(&text, None).context("无法读取主控 SSH 密钥")?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            (text, key)
        } else {
            let mut key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
            key.set_comment("miobridge-controller");
            let private = key.to_openssh(LineEnding::LF)?.to_string();
            atomic_write(&file, &private)?;
            (private, key)
        };
        let public = key.public_key().to_openssh()?;
        let pub_path = file.with_extension("pub");
        if read_optional(&pub_path)?.as_deref().map(str::trim) != Some(&public) {
            atomic_write(&pub_path, format!("{public}\n"))?;
        }
        Ok((private, public))
    }
    pub async fn enroll(&self, id: &str) -> Result<()> {
        let node = self.core.repository.find(id).await?;
        if node.id == "local" {
            return Ok(());
        }
        let (private, public) = self.controller_key().await?;
        let session = self.open(&node).await?;
        let mut pinned = session.target.clone();
        let key = quote(&public);
        let cmd = format!(
            r#"umask 077; mkdir -p "$HOME/.ssh" && chmod 700 "$HOME/.ssh" && touch "$HOME/.ssh/authorized_keys" && chmod 600 "$HOME/.ssh/authorized_keys" && (grep -qxF {key} "$HOME/.ssh/authorized_keys" || printf '\n%s\n' {key} >> "$HOME/.ssh/authorized_keys")"#
        );
        let installed = session.exec(&cmd).await;
        if session.finish(installed).await?.code != 0 {
            bail!("无法安装主控 SSH 公钥，请检查 .ssh 权限")
        }
        pinned.private_key = true;
        pinned.credential = private;
        let fingerprint = pinned.host_key.clone();
        self.connect(pinned).await?.close().await?;
        self.core
            .repository
            .update(id, |current| {
                ensure!(
                    current.host == node.host && current.ssh == node.ssh,
                    "SSH 设置在密钥验证期间已更改"
                );
                current.ssh["authMethod"] = "privateKey".into();
                current.ssh["credentialRef"] = "ssh/id_ed25519".into();
                current.ssh["hostKey"] = fingerprint.into();
                Ok(())
            })
            .await?;
        self.forget(id);
        Ok(())
    }
}

mod agent;

mod maintenance;

mod components;
pub use components::{component, kernel, operation};

mod preflight;

mod profiles;
