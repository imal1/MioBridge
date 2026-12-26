use super::Node;
use crate::proxy::host_literal;
use anyhow::{Context, Result, bail, ensure};
use futures_util::future::BoxFuture;
use miobridge_protocol::{
    AgentSources, KERNELS, KernelStatus, WireSource, iso_now, request_timestamp, sign,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::timeout;
use url::form_urlencoded;

const MAX_BODY: usize = 16 * 1024 * 1024;
pub type AgentTransport =
    Arc<dyn Fn(Node, String) -> BoxFuture<'static, Result<Value>> + Send + Sync>;

#[derive(Clone)]
pub struct AgentClient {
    http: reqwest::Client,
    transport: Option<AgentTransport>,
}
impl AgentClient {
    pub fn new() -> Result<Self> {
        // Keep the authenticated HTTP protocol compatible with previous Agents.
        // Reuse sockets across heartbeats, publication, diagnostics and logs.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .build()?;
        Ok(Self {
            http,
            transport: None,
        })
    }
    pub fn with_transport(transport: AgentTransport) -> Result<Self> {
        Ok(Self {
            transport: Some(transport),
            ..Self::new()?
        })
    }
    pub async fn get(&self, node: &Node, path: &str, deadline: Duration) -> Result<Value> {
        self.conditional(node, path, deadline, None)
            .await?
            .0
            .context("缺少 Agent 响应")
    }

    pub(super) async fn sources(
        &self,
        node: &Node,
        deadline: Duration,
        validator: Option<&str>,
    ) -> Result<(Option<AgentSources>, Option<String>)> {
        let (reply, tag) = self
            .conditional::<SourceReply>(node, "/api/urls", deadline, validator)
            .await?;
        Ok((reply.map(SourceReply::validate).transpose()?, tag))
    }

    async fn conditional<T: DeserializeOwned>(
        &self,
        node: &Node,
        path: &str,
        deadline: Duration,
        validator: Option<&str>,
    ) -> Result<(Option<T>, Option<String>)> {
        ensure!(
            path.starts_with('/') && !path.starts_with("//") && !path.contains('#'),
            "无效的 Agent 路径"
        );
        timeout(deadline, async {
            if let Some(transport) = &self.transport {
                let raw = transport(node.clone(), path.into()).await?;
                let data = serde_json::from_value(raw).context("Agent 返回了无效的响应")?;
                return Ok((Some(data), None));
            }
            let address = format!("http://{}:{}{path}", host_literal(&node.host), node.port);
            let mut request = self
                .http
                .get(address)
                .header("Content-Type", "application/json");
            if let Some(tag) = validator {
                request = request.header("If-None-Match", tag);
            }
            if !matches!(node.host.as_str(), "localhost" | "127.0.0.1") {
                let stamp = request_timestamp();
                let signature = sign(&node.secret, &stamp, "GET", path, b"");
                request = request
                    .header("X-Node-Id", &node.id)
                    .header("X-Timestamp", stamp)
                    .header("X-Signature", signature);
            }
            let mut response = request.send().await.map_err(|e| e.without_url())?;
            let status = response.status();
            let tag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .filter(|s| s.len() <= 128 && s.starts_with("W/\"") && s.ends_with('"'))
                .map(str::to_owned);
            if status == reqwest::StatusCode::NOT_MODIFIED {
                ensure!(
                    validator.is_some() && validator == tag.as_deref(),
                    "Agent 返回了无效的版本标记"
                );
                return Ok((None, tag));
            }
            if !status.is_success() {
                bail!(
                    "HTTP {}: {}",
                    status.as_u16(),
                    status.canonical_reason().unwrap_or("Agent error")
                )
            }
            ensure!(
                response
                    .content_length()
                    .is_none_or(|len| len <= MAX_BODY as u64),
                "Agent 响应过大"
            );
            let mut raw = Vec::with_capacity(response.content_length().unwrap_or(512) as usize);
            while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
                ensure!(raw.len() + chunk.len() <= MAX_BODY, "Agent 响应过大");
                raw.extend_from_slice(&chunk);
            }
            let value = serde_json::from_slice(&raw).map_err(|error| {
                if error.is_data() {
                    anyhow::anyhow!("Agent 返回了无效的代理来源")
                } else {
                    anyhow::anyhow!("Agent 响应不是合法的 JSON")
                }
            })?;
            Ok((Some(value), tag))
        })
        .await
        .context("请求超时")?
    }

    pub async fn logs(&self, node: &Node, file: &str, level: &str, query: &str) -> Result<Value> {
        let params = {
            let mut params = form_urlencoded::Serializer::new(String::new());
            if !file.is_empty() {
                params.append_pair("file", file);
            }
            if !level.is_empty() && level != "all" {
                params.append_pair("level", level);
            }
            if !query.is_empty() {
                params.append_pair("q", query);
            }
            params.finish()
        };
        let path = if params.is_empty() {
            "/api/logs".into()
        } else {
            format!("/api/logs?{params}")
        };
        let data = self.get(node, &path, Duration::from_secs(10)).await?;
        let data = data.get("data").unwrap_or(&data);
        Ok(
            json!({"file":data["file"].as_str().unwrap_or(if file.is_empty(){"journalctl"}else{file}),
            "files":data["files"].as_array().cloned().unwrap_or_else(||vec!["journalctl".into()]),
            "lines":data["lines"].as_array().cloned().unwrap_or_default(),
            "updatedAt":data["updatedAt"].as_str().map(str::to_owned).unwrap_or_else(iso_now),
            "nodeId":data["nodeId"].as_str().unwrap_or(&node.id),"nodeName":data["nodeName"].as_str().unwrap_or(&node.name)}),
        )
    }

    pub async fn verify(&self, node: &Node, expected: &str, deadline: Duration) -> Result<Value> {
        let response = self.get(node, "/health", deadline).await?;
        ensure!(
            response["status"] == "healthy",
            "UNHEALTHY: Agent 未返回 healthy 状态"
        );
        ensure!(
            !expected.is_empty() && response["version"] == expected,
            "VERSION_MISMATCH: 目标版本 {expected}，实际版本 {}",
            response["version"].as_str().unwrap_or("(缺失)")
        );
        Ok(json!({"version":expected,"checkedAt":iso_now()}))
    }
}

pub fn sensitive(key: &str) -> bool {
    let key = key.to_lowercase().replace(['_', '-'], "");
    [
        "password",
        "passphrase",
        "secret",
        "token",
        "credential",
        "privatekey",
        "apikey",
        "authorization",
    ]
    .iter()
    .any(|word| key.contains(word))
}

pub fn kernel_statuses(input: &Value) -> Result<Vec<KernelStatus>> {
    const INVALID: &str = "Agent 返回了无效的内核状态";
    let list = input.as_array().context(INVALID)?;
    ensure!(list.len() == KERNELS.len(), INVALID);
    let mut results = Vec::new();
    for kind in KERNELS {
        let entry = list.iter().find(|v| v["type"] == kind).context(INVALID)?;
        ensure!(
            !entry
                .as_object()
                .context(INVALID)?
                .keys()
                .any(|k| sensitive(k)),
            INVALID
        );
        for key in ["error", "version", "binaryPath"] {
            ensure!(entry.get(key).is_none_or(Value::is_string), INVALID);
        }
        // Rebuild the response from known fields. New harmless metadata
        // is ignored, authentication material must not reach the dashboard.
        results.push(serde_json::from_value(entry.clone()).context(INVALID)?);
    }
    Ok(results)
}

// The envelope may be absent on older Agents. Decode the potentially large
// links array directly, keeping dynamic JSON only for the three kernel reports.
#[derive(Deserialize)]
struct SourceReply {
    #[serde(default, deserialize_with = "present_data")]
    data: Option<SourceFields>,
    #[serde(flatten)]
    plain: SourceFields,
}

fn present_data<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<SourceFields>, D::Error> {
    // A missing "data" permits a plain reply. An explicit null is invalid.
    SourceFields::deserialize(input).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceFields {
    #[serde(default)]
    kernels: Value,
    sources: Option<Vec<WireSource>>,
    #[serde(default)]
    collected_at: Value,
}

pub fn validate_sources(input: Value) -> Result<AgentSources> {
    serde_json::from_value::<SourceReply>(input)
        .context("Agent 返回了无效的代理来源")?
        .validate()
}

impl SourceReply {
    fn validate(self) -> Result<AgentSources> {
        let data = self.data.unwrap_or(self.plain);
        let kernels = kernel_statuses(&data.kernels)?;
        let mut sources = data.sources.context("Agent 返回了无效的代理来源")?;
        let mut seen = HashSet::with_capacity(sources.len());
        let mut counts = [0; 3];
        for source in &sources {
            let position = KERNELS
                .iter()
                .position(|k| *k == source.kernel)
                .context("Agent 返回了无效的代理来源")?;
            ensure!(!source.url.is_empty(), "Agent 返回了无效的代理来源");
            ensure!(seen.insert(&source.url), "Agent 返回了重复的代理来源");
            let kernel = &kernels[position];
            ensure!(
                kernel.monitored && kernel.accessible,
                "Agent 来源引用了未监控或不可访问的内核: {}",
                source.kernel
            );
            counts[position] += 1;
        }
        for (count, kernel) in counts.into_iter().zip(&kernels) {
            ensure!(
                count == kernel.nodes_count,
                "Agent 内核 {} 的来源数量与 nodesCount 不一致",
                kernel.kind
            );
        }
        sources.sort_by_key(|s| KERNELS.iter().position(|k| *k == s.kernel));
        Ok(AgentSources {
            kernels,
            sources,
            collected_at: data.collected_at.as_str().unwrap_or_default().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn accepts_known_fields_and_rejects_duplicates_secrets_and_count_mismatches() {
        let mut kernels = KERNELS.map(|k| json!(KernelStatus::unavailable(k, None)));
        kernels[0]["monitored"] = true.into();
        kernels[0]["accessible"] = true.into();
        kernels[0]["nodesCount"] = 1.into();
        kernels[0]["future"] = "metadata".into();
        let entry = json!({"kernel":"sing-box","url":"trojan://pass@host:443"});
        let mut raw = json!({"data":{"kernels":kernels,"sources":[entry]}});
        let result = validate_sources(raw.clone()).unwrap();
        assert!(
            json!(result.kernels)
                .get(0)
                .unwrap()
                .get("future")
                .is_none()
        );
        for field in ["privateKey", "accessToken", "api-key", "passwordHint"] {
            let mut bad = raw.clone();
            bad["data"]["kernels"][0][field] = "sensitive".into();
            assert!(validate_sources(bad).is_err());
        }
        raw["data"]["sources"] = json!([entry, entry]);
        assert!(validate_sources(raw.clone()).is_err());
        raw["data"]["sources"] = json!([]);
        assert!(validate_sources(raw).is_err());
    }

    #[tokio::test]
    async fn deadline_includes_the_body_even_after_successful_headers() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut node = Node::local().unwrap();
        node.port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut conn, _) = l.accept().await.unwrap();
            let mut buf = [0; 2048];
            assert!(conn.read(&mut buf).await.unwrap() > 0);
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let err = AgentClient::new()
            .unwrap()
            .get(&node, "/health", Duration::from_millis(100))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "请求超时");
        server.abort();
    }
}
