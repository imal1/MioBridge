use anyhow::{Context, Result, ensure};
use miobridge_core::{config::DEFAULT_TEMPLATE, nodes::Node, random_token, runtime::atomic_write};
use miobridge_protocol::VERSION;
use serde_json::json;
use std::{
    fs::DirBuilder,
    net::{IpAddr, SocketAddr},
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
};

/// The benchmark sends disposable credentials over isolated HTTP links.
/// Resolve only explicit numeric lab addresses, never operator DNS names.
pub fn private_endpoint(value: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = value.parse().context("numeric IP and port required")?;
    let allowed = match addr.ip().to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_documentation() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    ensure!(
        allowed && addr.port() != 0,
        "use isolated private test endpoints only"
    );
    Ok(addr)
}

pub struct Fixture {
    pub control: SocketAddr,
    pub agent: SocketAddr,
    pub agent_file: PathBuf,
    pub node_id: String,
    pub signing_key: String,
    pub admin_token: String,
    pub count: usize,
}

impl Fixture {
    fn validate(&self) -> Result<()> {
        private_endpoint(&self.control.to_string())?;
        private_endpoint(&self.agent.to_string())?;
        ensure!(
            !self.agent.ip().to_canonical().is_loopback(),
            "Agent must run on a second host"
        );
        ensure!(
            self.control.ip().to_canonical() != self.agent.ip().to_canonical(),
            "test endpoints must be distinct"
        );
        ensure!(
            (1..=4096).contains(&self.count),
            "BENCH_SOURCES must be between 1 and 4096"
        );
        ensure!(
            self.admin_token.len() == 64
                && self
                    .admin_token
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')),
            "BENCH_ADMIN_TOKEN must consist of 64 lowercase hexadecimal digits"
        );
        ensure!(
            !self.node_id.is_empty()
                && self.node_id != "local"
                && self.node_id.len() <= 100
                && self
                    .node_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "BENCH_NODE_ID must be a non-local identifier"
        );
        ensure!(
            !self.signing_key.trim().is_empty()
                && self.signing_key.len() <= 256
                && self
                    .signing_key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "use a disposable alphanumeric BENCH_AGENT_SECRET"
        );
        ensure!(
            self.agent_file.is_absolute()
                && self
                    .agent_file
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
                && self.agent_file.file_name().is_some()
                && self
                    .agent_file
                    .to_str()
                    .is_some_and(|v| !v.contains(['\n', '\r', '\0'])),
            "BENCH_KERNEL_FILE must be an absolute path on the Agent host"
        );
        Ok(())
    }

    /// Create a fresh pair of trees. Copy only the Agent tree to the peer.
    /// Nothing in this function starts a service or changes an existing home.
    pub fn write(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let node = Node::parse(&json!({
            "id":self.node_id,
            "name":"fixture",
            "host":self.agent.ip().to_string(),
            "port":self.agent.port(),
            "secret":self.signing_key,
            "kernels":[{"type":"sing-box","configPath":self.agent_file}],
            "agent":{"port":self.agent.port(),"deployed":true,"version":VERSION,"status":"running"}
        }))?;
        let users = (0..self.count)
            .map(|n| json!({"password":format!("local-bench-{n}")}))
            .collect::<Vec<_>>();
        let kernel = json!({"inbounds":[{
            "type":"trojan","tag":"example","listen_port":443,
            "tls":{"enabled":true},"users":users
        }]});
        let authorization = json!({
            "admin_token":self.admin_token,
            "subscription_token":random_token()?,
            "subscription_required":true
        });
        let manifest = json!({
            "schemaVersion":2,
            "dashboardVersion":VERSION,
            "artifactRoot":"artifact",
            "spaFallback":true,
            "reservedPaths":["/api","/health","/subscription.txt","/clash.yaml","/raw.txt"]
        });
        DirBuilder::new()
            .mode(0o700)
            .create(root)
            .context("provide a new, unused benchmark directory")?;
        let peer = root.join("agent");
        let control = root.join("control");
        atomic_write(&peer.join("kernel.json"), kernel.to_string())?;
        atomic_write(&peer.join("agent.yaml"), node.agent_yaml())?;
        atomic_write(
            &control.join("nodes.yaml"),
            json!({"nodes":[node]}).to_string(),
        )?;
        atomic_write(&control.join("auth.yaml"), authorization.to_string())?;
        atomic_write(
            &control.join("config.yaml"),
            format!("app:\n  port: {}\n", self.control.port()),
        )?;
        atomic_write(&control.join("template.yaml"), DEFAULT_TEMPLATE)?;
        // These tests use API routes. Supply a valid provider without requiring
        // a browser build or measuring transfer of unrelated dashboard assets.
        let dist = control.join("dist/dashboard");
        atomic_write(&dist.join("provider.json"), manifest.to_string())?;
        atomic_write(
            &dist.join("artifact/index.html"),
            "<!doctype html><title>Isolated API fixture</title>",
        )?;
        Ok(())
    }
}
