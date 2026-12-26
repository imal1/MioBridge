use crate::{
    StateStore, config::parse_document, proxy::NodeProxy, random_token, runtime::validate_key,
};
use anyhow::{Context, Result, ensure};
use miobridge_protocol::{DEFAULT_PORT, KERNELS, Kernel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

const KEY: &str = "nodes.yaml";
const BACKUP: &str = "nodes.yaml.bak";

pub fn validate_tags(value: &Value) -> Result<Vec<String>> {
    let values = value.as_array().context("节点标签必须是数组")?;
    let mut tags = vec![];
    for item in values {
        let tag = item.as_str().unwrap_or_default().trim();
        ensure!(
            (1..=48).contains(&tag.encode_utf16().count()),
            "节点标签必须是 1 到 48 个字符"
        );
        if tags.len() < 20 && !tags.iter().any(|v| v == tag) {
            tags.push(tag.to_owned());
        }
    }
    Ok(tags)
}

pub fn validate_kernels(value: &Value, allow_empty: bool) -> Result<Vec<Kernel>> {
    let values = value.as_array().context("至少选择一个内核")?;
    ensure!(allow_empty || !values.is_empty(), "至少选择一个内核");
    let mut kernels = Vec::new();
    let mut seen = HashSet::new();
    for value in values {
        let item = value.as_object().context("内核配置无效")?;
        ensure!(
            item.keys().all(|k| k == "type" || k == "configPath"),
            "内核配置包含未知字段"
        );
        let kind = value["type"].as_str().unwrap_or_default();
        ensure!(KERNELS.contains(&kind), "不支持的内核类型: {kind}");
        ensure!(seen.insert(kind), "内核类型重复: {kind}");
        let config_path = if let Some(path) = value.get("configPath") {
            let path = path.as_str().unwrap_or_default();
            ensure!(
                path.starts_with('/')
                    && path.len() > 1
                    && path
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/._@+-".contains(&c)),
                "内核配置路径无效: {kind}"
            );
            Some(path.to_owned())
        } else {
            None
        };
        kernels.push(Kernel {
            kind: kind.into(),
            config_path,
        });
    }
    kernels.sort_by_key(|k| KERNELS.iter().position(|p| p == &k.kind));
    Ok(kernels)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub secret: String,
    pub kernels: Vec<Kernel>,
    pub location: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub ssh: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub agent: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<NodeProxy>,
}

impl Node {
    pub fn parse(data: &Value) -> Result<Self> {
        ensure!(data.is_object(), "节点配置无效");
        let get = |k: &str| data[k].as_str().unwrap_or_default().to_owned();
        let (id, name, host) = (get("id"), get("name"), get("host"));
        ensure!(
            !id.is_empty() && !name.trim().is_empty() && !host.trim().is_empty(),
            "节点缺少 id、name 或 host"
        );
        validate_key(&id)?;
        ensure!(
            !id.contains('/')
                && !host.contains(['@', '/', '\\', '?', '#'])
                && !host.chars().any(char::is_whitespace),
            "节点 ID 或主机地址无效"
        );
        let proxy = NodeProxy::parse(&data["proxy"])
            .map_err(|e| anyhow::anyhow!("节点 {id} 的出口设置无效: {e}"))?;
        let port = match data.get("port").or_else(|| data["agent"].get("port")) {
            Some(v) => v
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&p| p > 0)
                .context("Agent 端口无效")?,
            None => DEFAULT_PORT,
        };
        Ok(Self {
            id,
            name,
            host,
            port,
            secret: get("secret"),
            kernels: validate_kernels(&data["kernels"], true)?,
            location: get("location"),
            enabled: data["enabled"] != false,
            tags: data
                .get("tags")
                .map(validate_tags)
                .transpose()?
                .unwrap_or_default(),
            ssh: data["ssh"].clone(),
            agent: data["agent"].clone(),
            proxy,
        })
    }

    pub fn public(&self) -> Value {
        let mut value = json!(self);
        value.as_object_mut().unwrap().remove("secret");
        if let Some(ssh) = value["ssh"].as_object_mut() {
            ssh.retain(|k, _| matches!(k.as_str(), "authMethod" | "hostKey" | "user" | "port"));
        }
        value
    }

    pub fn agent_yaml(&self) -> String {
        let quoted = |s: &str| json!(s).to_string();
        let mut content = format!(
            "node:\n  id: {}\n  name: {}\n  secret: {}\n",
            quoted(&self.id),
            quoted(&self.name),
            quoted(&self.secret)
        );
        if self.kernels.is_empty() {
            content.push_str("kernels: []\n");
        } else {
            content.push_str("kernels:\n");
            for kernel in &self.kernels {
                let path = kernel
                    .config_path
                    .clone()
                    .unwrap_or_else(|| kernel.default_path());
                content.push_str(&format!(
                    "  - type: {}\n    configPath: {}\n",
                    quoted(&kernel.kind),
                    quoted(&path)
                ));
            }
        }
        content.push_str(&format!("port: {}\n", self.port));
        content
    }

    pub fn local() -> Result<Self> {
        Self::parse(
            &json!({"id":"local","name":"本机节点","host":"127.0.0.1","secret":random_token()?,
            "kernels":[],"location":"本机","enabled":true,
            "agent":{"deployed":false,"version":"","status":"not_deployed","lastDeploy":"","port":DEFAULT_PORT}}),
        )
    }
}

type ParsedNodes = Option<(String, Vec<Node>)>;
#[derive(Clone)]
pub struct NodeRepository(pub StateStore, Arc<Mutex<ParsedNodes>>);

fn decode(raw: &str) -> Result<Vec<Node>> {
    let doc = parse_document(raw)?;
    doc["nodes"]
        .as_array()
        .context("nodes.yaml 必须包含 nodes 数组")?
        .iter()
        .map(Node::parse)
        .collect()
}

impl NodeRepository {
    pub fn new(store: StateStore) -> Self {
        Self(store, Default::default())
    }
    // Compare the actual state contents, so external edits, atomic replacements
    // with the same mtime and updates in Redis cannot be hidden by this cache.
    fn parse(&self, raw: String) -> Result<Vec<Node>> {
        let mut last = self.1.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref previous, ref nodes)) = *last
            && previous == &raw
        {
            return Ok(nodes.clone());
        }
        let nodes = decode(&raw)?;
        *last = (raw.len() <= 1024 * 1024).then(|| (raw, nodes.clone()));
        Ok(nodes)
    }
    pub async fn list(&self, enabled_only: bool) -> Result<Vec<Node>> {
        let Some(raw) = self.0.get(KEY).await? else {
            return Ok(Vec::new());
        };
        let mut nodes = match self.parse(raw) {
            Ok(nodes) => nodes,
            Err(e) => {
                let Some(backup) = self.0.get(BACKUP).await? else {
                    return Err(e);
                };
                let nodes = decode(&backup)?;
                eprintln!("nodes.yaml 损坏，已回退到备份；请检查磁盘并重新保存服务器配置");
                nodes
            }
        };
        if enabled_only {
            nodes.retain(|n| n.enabled);
        }
        Ok(nodes)
    }
    pub async fn find(&self, id: &str) -> Result<Node> {
        self.list(false)
            .await?
            .into_iter()
            .find(|n| n.id == id)
            .with_context(|| format!("节点 {id} 不存在"))
    }
    pub async fn resolve(&self, query: &str) -> Result<Node> {
        let nodes = self.list(false).await?;
        if let Some(node) = nodes.iter().find(|n| n.id == query) {
            return Ok(node.clone());
        }
        let mut matches = nodes
            .into_iter()
            .filter(|n| n.id.starts_with(query) || n.name == query);
        let node = matches
            .next()
            .with_context(|| format!("节点 {query} 不存在"))?;
        ensure!(
            matches.next().is_none(),
            "名称或 ID 前缀不唯一，请用 nodes list 查看完整 ID"
        );
        Ok(node)
    }
    async fn save_locked(&self, nodes: &[Node]) -> Result<()> {
        let mut ids = HashSet::new();
        let mut hosts = HashSet::new();
        for node in nodes {
            ensure!(
                ids.insert(&node.id) && hosts.insert(&node.host),
                "服务器已存在"
            );
        }
        let raw = serde_yaml_ng::to_string(&json!({"nodes":nodes}))?;
        decode(&raw)?;
        if let Some(previous) = self.0.get(KEY).await? {
            if previous == raw {
                return Ok(());
            }
            if decode(&previous).is_ok() {
                self.0.set(BACKUP, &previous).await?;
            }
        }
        self.0.set(KEY, &raw).await
    }
    pub async fn add(&self, node: Node) -> Result<()> {
        let _lock = self.0.lock(KEY).await?;
        let mut nodes = self.list(false).await?;
        nodes.push(node);
        self.save_locked(&nodes).await
    }
    pub async fn update(
        &self,
        id: &str,
        edit: impl FnOnce(&mut Node) -> Result<()>,
    ) -> Result<Node> {
        let _lock = self.0.lock(KEY).await?;
        let mut nodes = self.list(false).await?;
        let current = nodes
            .iter_mut()
            .find(|n| n.id == id)
            .with_context(|| format!("节点 {id} 不存在"))?;
        edit(current)?;
        ensure!(current.id == id, "不能更改节点 ID");
        *current = Node::parse(&json!(current))?;
        let changed = current.clone();
        self.save_locked(&nodes).await?;
        Ok(changed)
    }
    pub async fn remove(&self, id: &str, force: bool) -> Result<Node> {
        let _lock = self.0.lock(KEY).await?;
        let mut nodes = self.list(false).await?;
        let i = nodes
            .iter()
            .position(|n| n.id == id)
            .with_context(|| format!("节点 {id} 不存在"))?;
        ensure!(
            force || nodes[i].agent["deployed"] != true,
            "节点仍安装 Agent，请先在部署中心卸载"
        );
        let removed = nodes.remove(i);
        self.save_locked(&nodes).await?;
        Ok(removed)
    }
    pub async fn configure_local(&self, enable: bool) -> Result<Option<Node>> {
        let _lock = self.0.lock(KEY).await?;
        let mut nodes = self.list(false).await?;
        let previous = nodes
            .iter()
            .position(|n| n.id == "local")
            .map(|i| nodes.remove(i));
        let result = if enable {
            let mut local = match previous {
                Some(v) => v,
                None => Node::local()?,
            };
            local.kernels = KERNELS
                .iter()
                .map(|kind| {
                    local
                        .kernels
                        .iter()
                        .find(|k| k.kind == *kind)
                        .cloned()
                        .unwrap_or_else(|| Kernel {
                            kind: kind.to_string(),
                            config_path: None,
                        })
                })
                .collect();
            nodes.insert(0, local.clone());
            Some(local)
        } else {
            None
        };
        self.save_locked(&nodes).await?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn local_profile_is_idempotent_and_backup_retains_last_valid_registry() {
        let dir = tempfile::tempdir().unwrap();
        let repo = NodeRepository::new(StateStore::local(dir.path()));
        let first = repo.configure_local(true).await.unwrap().unwrap();
        assert_eq!(first.kernels.len(), 3);
        let updated = repo
            .update("local", |n| {
                n.kernels[0].config_path = Some("/custom.json".into());
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(updated.secret, first.secret);
        assert!(
            repo.configure_local(true)
                .await
                .unwrap()
                .unwrap()
                .agent_yaml()
                .contains("/custom.json")
        );
        repo.0.set(KEY, "broken").await.unwrap();
        let recovered = repo.find("local").await.unwrap();
        assert_eq!(recovered.secret, first.secret);
        repo.configure_local(false).await.unwrap();
        assert!(repo.list(false).await.unwrap().is_empty());
        assert!(decode(&repo.0.get(BACKUP).await.unwrap().unwrap()).is_ok());
    }

    #[test]
    fn credentials_are_not_in_public_profile() {
        let node = Node::parse(&json!({"id":"n","host":"h","name":"test","secret":"SECRET",
            "ssh":{"user":"me","password":"PASSWORD","credentialRef":"SECRET-REF","privateKey":"KEY"},
            "kernels":[],"tags":["foo","foo"," bar "]}))
        .unwrap();
        assert_eq!(node.tags, ["foo", "bar"]);
        let public = node.public();
        assert_eq!(public["ssh"], json!({"user":"me"}));
        assert!(public.get("secret").is_none());
        assert!(node.agent_yaml().contains("kernels: []"));
    }
    #[test]
    fn rejects_unsafe_kernel_paths_duplicates_and_unexpected_properties() {
        for input in [
            json!([{"type":"xray","configPath":"relative"}]),
            json!([{"type":"v2ray","configPath":"/path;bad"}]),
            json!([{"type":"clash"}]),
            json!([{"type":"xray","other":true}]),
            json!([{"type":"xray"},{"type":"xray"}]),
        ] {
            assert!(validate_kernels(&input, true).is_err());
        }
    }
    #[tokio::test]
    async fn unique_names_and_prefixes_resolve_but_ambiguous_ones_fail() {
        let d = tempfile::tempdir().unwrap();
        let repo = NodeRepository::new(StateStore::local(d.path()));
        for id in ["node-a", "node-b"] {
            repo.add(
                Node::parse(
                    &json!({"id":id,"name":"same","host":format!("{id}.example"),"kernels":[]}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        }
        assert!(repo.resolve("same").await.is_err());
        assert!(repo.resolve("node-").await.is_err());
        assert_eq!(repo.resolve("node-a").await.unwrap().host, "node-a.example");
    }
}
