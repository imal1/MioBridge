use anyhow::{Result, ensure};
use axum::{Extension, Router, extract::ConnectInfo};
use miobridge::dashboard::{Dashboard, provider::Provider};
use miobridge_core::{
    MioBridgeCore, RuntimePaths, StateStore, config::DEFAULT_TEMPLATE, nodes::Node,
    runtime::atomic_write,
};
use miobridge_protocol::VERSION;
use reqwest::{Client, Method, Response};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

pub struct Site {
    pub root: TempDir,
    pub core: Arc<MioBridgeCore>,
    pub client: Client,
    pub base: String,
    pub admin: String,
    pub token: String,
    worker: JoinHandle<()>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Site {
    pub async fn new(local: &[&str]) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let paths = RuntimePaths::new(root.path());
        let provider = paths.dist.join("dashboard/provider.json");
        let web = paths.dist.join("dashboard/artifact");
        atomic_write(
            &provider,
            json!({
                "schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact",
                "reservedPaths":["/reserved"],"spaFallback":true
            })
            .to_string(),
        )?;
        atomic_write(
            &web.join("index.html"),
            "<head></head><main>Dashboard fallback</main>",
        )?;
        atomic_write(&web.join("assets/control.js"), "window.verified=true;")?;
        atomic_write(&paths.template, DEFAULT_TEMPLATE)?;
        atomic_write(&paths.config, "subscription:\n  enabled: false\n")?;
        let mut core = MioBridgeCore::new(paths, StateStore::local(root.path()))?;
        core.mihomo.candidates.clear();
        core.fixture_urls = Some(local.iter().copied().map(String::from).collect());
        core.ensure_directories()?;
        let auth = core.auth.ensure(Some(false)).await?;
        let core = Arc::new(core);
        let app = Dashboard::new(core.clone(), Provider::load(&provider)?);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let worker = tokio::spawn(async move {
            axum::serve(
                listener,
                app.router()
                    .into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            root,
            core,
            client,
            base,
            admin: auth.admin_token,
            token: auth.subscription_token,
            worker,
        })
    }
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response> {
        let mut req = self
            .client
            .request(method, self.url(path))
            .bearer_auth(&self.admin);
        if let Some(data) = body {
            req = req.json(data);
        }
        Ok(req.send().await?)
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        let response = self.request(Method::GET, path, None).await?;
        let status = response.status();
        let value = response.json().await?;
        ensure!(status.is_success(), "{path} returned {status} {value}");
        Ok(value)
    }
    pub async fn publish(&self) -> Result<Value> {
        let response = self
            .request(Method::POST, "/api/update", Some(&json!({})))
            .await?;
        let status = response.status();
        let value = response.json().await?;
        ensure!(status.is_success(), "{status} {value}");
        Ok(value)
    }
}

/// The IP inside ConnectInfo is the only substitute. Both HTTP stacks run on
/// real loopback sockets. Using a non-loopback peer forces the Agent to verify
/// every signature and to reject requests without authentication.
pub struct Agent {
    pub node: Node,
    pub base: String,
    pub server: JoinHandle<()>,
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Agent {
    pub async fn start(root: &Path, secret: &str) -> Result<Self> {
        let listener = TcpListener::bind("[::1]:0").await?;
        let port = listener.local_addr()?.port();
        let file = root.join("sing-box.json");
        Self::write(&file, "alpha", 3)?;
        let node = Node::parse(&json!({
            "id":"edge","name":"Guest","host":"::1","secret":secret,"location":"东京","port":port,
            "proxy":{"server":"edge.example.net","certVerify":"strict","sni":"sni.example.net"},
            "agent":{"status":"running","deployed":true,"version":VERSION,"port":port},
            "kernels":[{"type":"sing-box","configPath":file}]
        }))?;
        let path = root.join("agent.yaml");
        atomic_write(&path, node.agent_yaml())?;
        let config = miobridge_agent::config::Config::read(&path)?;
        let router: Router = miobridge_agent::router(config).layer(Extension(ConnectInfo(
            "192.0.2.54:3112".parse::<SocketAddr>()?,
        )));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Ok(Self {
            node,
            base: format!("http://[::1]:{port}"),
            server,
        })
    }
    pub fn write(path: &Path, tag: &str, users: usize) -> Result<()> {
        let users: Vec<_> = (0..users)
            .map(|i| json!({"password":format!("{tag}-pass-{i}")}))
            .collect();
        atomic_write(path,json!({"inbounds":[{"type":"trojan","tag":tag,"listen_port":443,"users":users,"tls":{"enabled":true}}]}).to_string())
    }
}
