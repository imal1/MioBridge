use crate::proxy::unescape;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Response, StatusCode, redirect::Policy};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout_at};
use url::Url;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const TOTAL: Duration = Duration::from_secs(10);
const PUBLIC_ONLY: &str = "订阅地址必须指向公网";

fn globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a > 0
                && a < 224
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                )
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            (first & 0xe000) == 0x2000
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff) | (0x2001, 0xdb8) | (0x2002, _) | (0x3fff, 0..=0x0fff)
                )
        }
    }
}

pub fn public_address(ip: IpAddr) -> bool {
    globally_routable(ip)
        && if_addrs::get_if_addrs().is_ok_and(|interfaces| {
            interfaces
                .iter()
                .all(|iface| iface.ip().to_canonical() != ip)
        })
}

pub fn validate_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("订阅地址无效"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "订阅地址仅支持 HTTP(S)"
    );
    let host = url
        .host_str()
        .context("订阅地址无效")?
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        ensure!(public_address(ip), PUBLIC_ONLY)
    } else {
        ensure!(
            host.contains('.')
                && !matches!(
                    host.rsplit('.').next(),
                    Some("localhost" | "internal" | "local")
                ),
            PUBLIC_ONLY
        );
    }
    Ok(url)
}

pub async fn resolve_public(host: &str) -> Result<Vec<IpAddr>> {
    let mut ips = Vec::new();
    if let Ok(ip) = host.parse::<IpAddr>() {
        ips.push(ip);
    } else {
        let addresses = tokio::net::lookup_host((host, 0))
            .await
            .map_err(|_| anyhow::anyhow!("上游域名解析失败"))?;
        for addr in addresses {
            if !ips.contains(&addr.ip()) {
                ips.push(addr.ip());
            }
        }
    }
    ensure!(
        !ips.is_empty() && ips.iter().all(|ip| public_address(*ip)),
        PUBLIC_ONLY
    );
    Ok(ips)
}

fn redirect(previous: &Url, location: &str) -> Result<Url> {
    let mut next = validate_url(
        previous
            .join(location)
            .map_err(|_| anyhow::anyhow!("订阅地址无效"))?
            .as_str(),
    )?;
    ensure!(
        previous.scheme() != "https" || next.scheme() == "https",
        "上游重定向降低了传输安全性"
    );
    if previous.origin() != next.origin() {
        let _ = next.set_username("");
        let _ = next.set_password(None);
    }
    Ok(next)
}

async fn request(url: &Url, ip: IpAddr) -> Result<Response, reqwest::Error> {
    // Pin the verified IP, preserving origin, HTTP Host and TLS server name.
    // System proxies and automatic redirects would invalidate that guarantee.
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .resolve(
            url.host_str().unwrap_or_default(),
            SocketAddr::new(ip, url.port_or_known_default().unwrap_or(443)),
        )
        .build()?;
    let mut target = url.clone();
    let _ = target.set_username("");
    let _ = target.set_password(None);
    let mut req = client
        .get(target)
        .header("Accept-Encoding", "identity")
        .header("User-Agent", "clash.meta (MioBridge)");
    if !url.username().is_empty() || url.password().is_some() {
        req = req.basic_auth(
            unescape(url.username()),
            Some(unescape(url.password().unwrap_or_default())),
        );
    }
    req.send().await
}

async fn race<T, E>(
    primary: impl Future<Output = Result<T, E>>,
    alternate: impl Future<Output = Result<T, E>>,
    stagger: Duration,
) -> Result<T, E> {
    tokio::pin!(primary, alternate);
    tokio::select! {
        result=&mut primary=>match result{Ok(v)=>return Ok(v),Err(_)=>return alternate.await},
        _=sleep(stagger)=>{}
    }
    // The first response headers win, including non-2xx status codes. Dropping
    // the other future cancels its connection attempt before either body is read.
    tokio::select! {
        result=&mut primary=>match result{Ok(v)=>Ok(v),Err(_)=>alternate.await},
        result=&mut alternate=>match result{Ok(v)=>Ok(v),Err(_)=>primary.await},
    }
}

async fn content(mut response: Response) -> Result<String> {
    ensure!(
        response.status().is_success(),
        "上游返回 HTTP {}",
        response.status().as_u16()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= MAX_BYTES as u64),
        "订阅内容超过 4 MiB"
    );
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("读取订阅内容失败"))?
    {
        ensure!(data.len() + chunk.len() <= MAX_BYTES, "订阅内容超过 4 MiB");
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).context("订阅格式无效")
}

pub async fn fetch(raw: &str) -> Result<String> {
    let deadline = Instant::now() + TOTAL;
    let mut url = validate_url(raw)?;
    for _ in 0..=3 {
        let name = url
            .host_str()
            .context("订阅地址无效")?
            .trim_matches(['[', ']']);
        let ips = timeout_at(deadline, resolve_public(name))
            .await
            .context("上游域名解析超时")??;
        let primary = ips[0];
        let alternate = ips
            .iter()
            .find(|ip| ip.is_ipv6() != primary.is_ipv6())
            .copied()
            .or_else(|| ips.get(1).copied())
            .unwrap_or(primary);
        let wait = deadline.saturating_duration_since(Instant::now()) / 2;
        let response = timeout_at(
            deadline,
            race(request(&url, primary), request(&url, alternate), wait),
        )
        .await
        .context("等待上游响应超时")?
        .map_err(|_| anyhow::anyhow!("等待上游响应失败"))?;
        if matches!(
            response.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .context("上游重定向缺少目标地址")?;
            url = redirect(&url, location)?;
        } else {
            return timeout_at(deadline, content(response))
                .await
                .context("读取订阅内容超时")?;
        }
    }
    bail!("上游重定向次数过多")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn rejects_local_mapped_private_reserved_and_non_http_urls() {
        for s in [
            "file:///bad",
            "ftp://example.org",
            "http://localhost",
            "http://127.1",
            "http://192.168.3.1",
            "http://[::1]",
            "http://[::ffff:127.0.0.1]",
            "http://169.254.169.254",
            "http://machine.local.",
            "http://service.internal",
            "https://100.64.0.1",
            "https://[2001:db8::1]",
            "http://198.18.0.1",
        ] {
            assert!(validate_url(s).is_err(), "{s}");
        }
        assert!(globally_routable("2606:4700:4700::1111".parse().unwrap()));
        assert!(globally_routable("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn redirects_are_revalidated_and_credentials_never_cross_origins() {
        let url = validate_url("https://owner:secret@feed.example/sub?q=key").unwrap();
        assert!(redirect(&url, "http://feed.example/next").is_err());
        assert!(redirect(&url, "https://[::1]/next").is_err());
        assert_eq!(
            redirect(&url, "https://user:secret@other.example/next")
                .unwrap()
                .as_str(),
            "https://other.example/next"
        );
        assert_eq!(redirect(&url, "/same").unwrap().username(), "owner");
    }

    #[tokio::test]
    async fn racing_connections_keep_a_slow_success_and_retry_early_failure() {
        let value = race(
            async {
                sleep(Duration::from_millis(20)).await;
                Ok("primary")
            },
            async { Err(()) },
            Duration::from_millis(1),
        )
        .await
        .unwrap();
        assert_eq!(value, "primary");
        let value = race(
            async { Err(()) },
            async { Ok("backup") },
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        assert_eq!(value, "backup");
        let value = race(
            std::future::pending::<Result<_, ()>>(),
            async { Ok("fallback") },
            Duration::from_millis(1),
        )
        .await
        .unwrap();
        assert_eq!(value, "fallback");
    }

    #[tokio::test]
    async fn verified_address_is_used_without_overwriting_host_or_user_agent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes[..n]).to_lowercase()
        });
        let target = Url::parse(&format!("http://owner:pass@feed.example:{port}/sub")).unwrap();
        let response = request(&target, "127.0.0.1".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(content(response).await.unwrap(), "hello");
        let headers = server.await.unwrap();
        assert!(headers.contains(&format!("host: feed.example:{port}")));
        assert!(headers.contains("authorization: basic "));
        assert!(headers.contains("user-agent: clash.meta (miobridge)"));
    }
}
