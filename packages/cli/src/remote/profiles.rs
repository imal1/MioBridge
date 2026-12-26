//! Profile writes keep SSH credentials out of the node document and HTTP
//! responses. Root bootstrap passwords exist only in the transient scope.
use super::{Remote, runtime_user, ssh_port};
use crate::id_part;
use anyhow::{Context, Result, bail, ensure};
use miobridge_core::{
    nodes::{Node, validate_kernels, validate_tags},
    proxy::NodeProxy,
    random_token,
};
use miobridge_protocol::DEFAULT_PORT;
use serde_json::{Value, json};
use uuid::Uuid;

fn required<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("缺少字段: {key}"))
}
fn optional<'a>(input: &'a Value, key: &str, current: &'a str) -> Result<&'a str> {
    match input.get(key) {
        Some(v) => Ok(v
            .as_str()
            .with_context(|| format!("{key} 必须是字符串"))?
            .trim()),
        None => Ok(current),
    }
}
fn private_credential(node: &Node) -> Option<&str> {
    node.ssh["credentialRef"]
        .as_str()
        .filter(|s| s.starts_with("ssh-credentials/"))
}

impl Remote {
    pub async fn add(&self, input: &Value) -> Result<Value> {
        let host = required(input, "host")?;
        let user = required(input, "sshUser")?;
        let method = required(input, "sshAuthMethod")?;
        let private = method == "privateKey";
        let credential = input[if private {
            "sshPrivateKey"
        } else {
            "sshPassword"
        }]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("缺少 SSH 凭据")?;
        let ssh_port = ssh_port(input.get("sshPort"))?;
        let id = Uuid::new_v4().to_string();
        let credential_ref = format!("ssh-credentials/{id}");
        let mut ssh = json!({"user":user,"authMethod":if private{"privateKey"}else{"password"},"hostKey":input["sshHostKey"].as_str().unwrap_or_default()});
        if ssh_port != 22 {
            ssh["port"] = ssh_port.into();
        }
        if user != "root" {
            ssh["credentialRef"] = credential_ref.clone().into();
        }
        let kernels = validate_kernels(&input["kernels"], true)?;
        let mut data = json!({"id":id,"name":input["name"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or(host),
            "host":host,"port":DEFAULT_PORT,"secret":random_token()?,"kernels":kernels,"location":input["location"].as_str().unwrap_or_default(),
            "enabled":true,"ssh":ssh,"agent":{"deployed":false,"version":"","status":"not_deployed","lastDeploy":""},
            "proxy":input["proxy"]});
        if input["tags"].is_array() {
            data["tags"] = input["tags"].clone();
        }
        let node = Node::parse(&data)?;
        let _guard = self.locks.acquire(&id).await?;
        if user == "root" {
            self.remember(&id, credential)
        } else {
            self.core.state.set(&credential_ref, credential).await?;
        }
        if let Err(e) = self.core.repository.add(node.clone()).await {
            self.forget(&id);
            if user != "root" {
                self.core.state.delete(&credential_ref).await?;
            }
            return Err(e);
        }
        self.core.aggregation.invalidate(Some(&id)).await;
        if let Err(e) = self.enroll(&id).await {
            let mut public = node.public();
            let message = miobridge_core::logs::redact(&e.to_string(), &[credential, &node.secret]);
            public["credentialWarning"] =
                format!("SSH 密钥配置未完成，请在 30 分钟内重试：{message}").into();
            return Ok(public);
        }
        if user != "root" {
            self.core.state.delete(&credential_ref).await?;
        }
        Ok(self.core.repository.find(&id).await?.public())
    }

    pub async fn update(&self, id: &str, input: &Value) -> Result<Value> {
        id_part(id)?;
        ensure!(input.is_object(), "请求内容无效");
        let _guard = self.locks.acquire(id).await?;
        let previous = self.core.repository.find(id).await?;
        let mut next = previous.clone();
        next.name = optional(input, "name", &previous.name)?.to_owned();
        next.host = optional(input, "host", &previous.host)?.to_owned();
        next.location = optional(input, "location", &previous.location)?.to_owned();
        ensure!(
            !next.name.is_empty() && !next.host.is_empty(),
            "名称和主机不能为空"
        );
        if let Some(tags) = input.get("tags") {
            next.tags = validate_tags(tags)?;
        }
        if let Some(proxy) = input.get("proxy") {
            next.proxy = NodeProxy::parse(proxy)?;
        }
        if let Some(enabled) = input.get("enabled") {
            next.enabled = enabled.as_bool().context("enabled 必须是布尔值")?;
        }
        let local = runtime_user();
        let default_user = if id == "local" {
            &local
        } else {
            previous.ssh["user"].as_str().unwrap_or("root")
        };
        let user = optional(input, "sshUser", default_user)?;
        ensure!(!user.is_empty(), "用户名不能为空");
        ensure!(
            id != "local" || user == local,
            "本机用户名必须是 Dashboard 运行用户 {local}"
        );
        let credential = input
            .get("sshPassword")
            .filter(|v| !v.is_null())
            .or_else(|| input.get("sshPrivateKey"))
            .map(|s| {
                s.as_str()
                    .filter(|text| !text.is_empty())
                    .context("SSH 凭据无效")
            })
            .transpose()?;
        let private = id != "local"
            && input
                .get("sshAuthMethod")
                .unwrap_or(&previous.ssh["authMethod"])
                == "privateKey";
        let old_ref = previous.ssh["credentialRef"].as_str();
        let reference = format!("ssh-credentials/{id}");
        let connection_changes = credential.is_some()
            || input.get("sshUser").is_some()
            || input.get("sshAuthMethod").is_some()
            || input.get("sshPort").is_some()
            || next.host != previous.host;
        if connection_changes {
            let mut ssh = json!({"user":user,"authMethod":if private{"privateKey"}else{"password"},
                "hostKey":if previous.host==next.host{previous.ssh["hostKey"].as_str().unwrap_or("")}else{""}});
            if let Some(port) = input.get("sshPort").or_else(|| previous.ssh.get("port")) {
                ssh["port"] = ssh_port(Some(port))?.into();
            }
            if credential.is_some() {
                if user != "root" {
                    ssh["credentialRef"] = reference.clone().into();
                }
            } else if let Some(key) = old_ref
                && (user != "root" || key == "ssh/id_ed25519")
            {
                ssh["credentialRef"] = key.into();
            }
            next.ssh = ssh;
        }
        // Validate every field before replacing even a transient credential.
        Node::parse(&json!(next))?;
        let stored = credential.is_some() && user != "root";
        let old_value = if stored {
            self.core.state.get(&reference).await?
        } else {
            None
        };
        if let Some(secret) = credential
            && stored
        {
            self.core.state.set(&reference, secret).await?;
        }
        let update = self
            .core
            .repository
            .update(id, |current| {
                ensure!(
                    current.ssh == previous.ssh && current.host == previous.host,
                    "节点连接设置已更改，请刷新后重试"
                );
                next.agent = current.agent.clone();
                next.kernels = current.kernels.clone();
                *current = next;
                Ok(())
            })
            .await;
        let mut updated = match update {
            Ok(node) => node,
            Err(e) => {
                if stored {
                    if let Some(old) = old_value {
                        self.core.state.set(&reference, &old).await?
                    } else {
                        self.core.state.delete(&reference).await?;
                    }
                }
                return Err(e);
            }
        };
        self.core.aggregation.invalidate(Some(id)).await;
        if connection_changes {
            if let Some(key) = private_credential(&previous)
                && updated.ssh["credentialRef"] != key
            {
                self.core.state.delete(key).await?;
            }
            if user == "root"
                && let Some(value) = credential
            {
                self.remember(id, value);
                self.enroll(id).await?;
                updated = self.core.repository.find(id).await?;
            } else if credential.is_some() || updated.host != previous.host || user != default_user
            {
                self.forget(id);
            }
        }
        Ok(updated.public())
    }

    pub async fn delete(&self, id: &str, force: bool) -> Result<Value> {
        let _guard = self.locks.acquire(id).await?;
        let removed = self.core.repository.remove(id, force).await?;
        self.forget(id);
        self.core.aggregation.invalidate(Some(id)).await;
        if let Some(key) = private_credential(&removed) {
            self.core.state.delete(key).await?;
        }
        self.core
            .state
            .delete(&format!("node-sources/{}.json", id_part(id)?))
            .await?;
        Ok(json!({"nodeId":id,"deleted":true}))
    }

    pub async fn monitoring(&self, id: &str, change: &Value, kind: Option<&str>) -> Result<Value> {
        let _guard = self.locks.acquire(id).await?;
        let node = self.core.repository.find(id).await?;
        let kernels = match kind {
            None => validate_kernels(change, true)?,
            Some(kind) => {
                if super::kernel(kind).is_err() {
                    bail!("只有协议核心可以配置 Agent 监控")
                }
                let mut values = node
                    .kernels
                    .iter()
                    .filter(|k| k.kind != kind)
                    .map(|k| json!(k))
                    .collect::<Vec<_>>();
                if change["enabled"] != false {
                    let mut item = json!({"type":kind});
                    if let Some(path) = change["configPath"].as_str().filter(|s| !s.is_empty()) {
                        item["configPath"] = path.into();
                    }
                    values.push(item);
                }
                validate_kernels(&Value::Array(values), true)?
            }
        };
        let updated = if node.agent["deployed"] == true {
            self.configure_locked(&node, kernels).await?
        } else {
            self.core
                .repository
                .update(id, |current| {
                    current.kernels = kernels;
                    Ok(())
                })
                .await?
        };
        self.core.aggregation.invalidate(Some(id)).await;
        Ok(updated.public())
    }
}
