//! Probe a single direct outbound with an isolated, short-lived Mihomo process.
use super::fetch::resolve_public;
use crate::runtime::atomic_write;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};

const TARGET: &str = "https://cp.cloudflare.com/generate_204";
const ALIAS: &str = "miobridge-probe";
const PROTOCOLS: &str = "vless vmess trojan ss ssr hysteria2 tuic http socks5 wireguard";
const ALLOWED: &str = "name type server port username password uuid token cipher alterId alter-id flow network tls udp tfo \
    servername sni skip-cert-verify alpn client-fingerprint fingerprint encryption packet-encoding xudp packet-addr \
    ws-opts grpc-opts reality-opts http-opts h2-opts smux udp-over-tcp udp-relay-mode congestion-controller \
    disable-sni reduce-rtt up down ports hop-interval obfs obfs-password protocol protocol-param obfs-param \
    ip ipv6 private-key public-key pre-shared-key reserved mtu";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Reachable,
    Unreachable,
    Untested(&'static str),
}

async fn pinned(mut proxy: Value) -> Result<Value, Outcome> {
    let kind = proxy["type"].as_str().unwrap_or_default().to_owned();
    let port = proxy["port"]
        .as_u64()
        .or_else(|| proxy["port"].as_str()?.parse().ok());
    if !PROTOCOLS.split_ascii_whitespace().any(|v| v == kind)
        || !proxy.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| ALLOWED.split_ascii_whitespace().any(|v| v == k))
        })
        || !port.is_some_and(|p| (1..=65535).contains(&p))
        || !proxy["server"].is_string()
        || proxy
            .get("network")
            .is_some_and(|n| !matches!(n.as_str(), Some("tcp" | "ws" | "grpc" | "http" | "h2")))
    {
        return Err(Outcome::Untested("unsupported-config"));
    }
    let host = proxy["server"]
        .as_str()
        .unwrap()
        .trim_matches(['[', ']'])
        .to_owned();
    if host.parse::<IpAddr>().is_err()
        && (!host.contains('.') || !crate::proxy::valid_domain(&host))
    {
        return Err(Outcome::Untested("restricted-address"));
    }
    let addresses = resolve_public(&host).await.map_err(|e| {
        if e.to_string().contains("公网") {
            Outcome::Untested("restricted-address")
        } else {
            Outcome::Unreachable
        }
    })?;
    let ip = addresses[0].to_string();
    proxy["name"] = ALIAS.into();
    proxy["server"] = ip.clone().into();
    if ip != host {
        if matches!(kind.as_str(), "vmess" | "vless") {
            if proxy["servername"].is_null() {
                proxy["servername"] = host.clone().into();
            }
        } else if (proxy["tls"] == true || matches!(kind.as_str(), "trojan" | "hysteria2" | "tuic"))
            && proxy["sni"].is_null()
        {
            proxy["sni"] = host.clone().into();
        }
        if proxy["network"] == "ws" {
            let opts = &mut proxy["ws-opts"];
            if !opts.is_null() && !opts.is_object() {
                return Err(Outcome::Untested("unsupported-config"));
            }
            let headers = &mut opts["headers"];
            if !headers.is_null() && !headers.is_object() {
                return Err(Outcome::Untested("unsupported-config"));
            }
            if !headers
                .as_object()
                .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("host")))
            {
                headers["Host"] = host.into();
            }
        }
    }
    Ok(proxy)
}

async fn api(client: &reqwest::Client, path: &str) -> Result<(u16, Vec<u8>)> {
    let mut response = client.get(format!("http://localhost{path}")).send().await?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(data.len() + chunk.len() <= 65536, "检测响应过大");
        data.extend_from_slice(&chunk);
    }
    Ok((response.status().as_u16(), data))
}

async fn run(binary: &Path, proxy: Value) -> Result<Outcome> {
    let dir = tempfile::Builder::new().prefix("mio-probe-").tempdir()?;
    let root = dir.path();
    let socket = root.join("c");
    let config = root.join("probe.json");
    atomic_write(
        &config,
        serde_json::to_vec(&json!({"external-controller-unix":socket,"allow-lan":false,
        "log-level":"silent","proxies":[proxy],"rules":["MATCH,REJECT"]}))?,
    )?;
    let client = reqwest::Client::builder()
        .unix_socket(socket)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut child = Command::new(binary)
        .arg("-d")
        .arg(root)
        .arg("-f")
        .arg(config)
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let result = async {
        let start = Instant::now();
        loop {
            if let Ok((200, _)) = api(&client, "/version").await {
                break;
            }
            ensure!(
                child.try_wait()?.is_none() && start.elapsed() < Duration::from_millis(3500),
                "检测内核未启动"
            );
            sleep(Duration::from_millis(40)).await;
        }
        let path = format!("/proxies/{ALIAS}");
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("url", TARGET)
            .append_pair("timeout", "5000")
            .append_pair("expected", "204")
            .finish();
        let (status, _) = api(&client, &format!("{path}/delay?{params}")).await?;
        if matches!(status, 503 | 504) {
            return Ok(Outcome::Unreachable);
        }
        ensure!(status == 200, "连通性检测失败");
        // A positive delay can accompany a non-204 response. The per-URL
        // record carries the actual expected-status check.
        let (status, body) = api(&client, &path).await?;
        ensure!(status == 200, "无法读取连通性检测结果");
        let detail: Value = serde_json::from_slice(&body)?;
        let alive = detail["extra"][TARGET]["alive"]
            .as_bool()
            .context("缺少连通性检测结果")?;
        Ok(if alive {
            Outcome::Reachable
        } else {
            Outcome::Unreachable
        })
    }
    .await;
    let _ = child.kill().await;
    result
}

pub async fn probe(binary: Option<PathBuf>, proxy: Value) -> Outcome {
    let Some(binary) = binary else {
        return Outcome::Untested("missing-kernel");
    };
    let started = Instant::now();
    let proxy = match timeout(Duration::from_secs(3), pinned(proxy)).await {
        Ok(Ok(v)) => v,
        Ok(Err(outcome)) => return outcome,
        Err(_) => return Outcome::Untested("dns-timeout"),
    };
    let remaining = Duration::from_secs(12).saturating_sub(started.elapsed());
    match timeout(remaining, run(&binary, proxy)).await {
        Ok(Ok(outcome)) => outcome,
        _ => Outcome::Untested("probe-unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn never_runs_chains_plugins_or_local_targets() {
        let base = json!({"type":"trojan","server":"127.0.0.1","port":443,"password":"p"});
        assert_eq!(
            pinned(base.clone()).await,
            Err(Outcome::Untested("restricted-address"))
        );
        let mut chained = base.clone();
        chained["dialer-proxy"] = "another".into();
        assert_eq!(
            pinned(chained).await,
            Err(Outcome::Untested("unsupported-config"))
        );
        let mut plugin = base.clone();
        plugin["plugin"] = "v2ray-plugin".into();
        assert_eq!(
            pinned(plugin).await,
            Err(Outcome::Untested("unsupported-config"))
        );
        assert_eq!(probe(None, base).await, Outcome::Untested("missing-kernel"));
    }
}
