//! Wire types shared by the standalone Agent and the control plane.
use anyhow::{Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicI64, Ordering},
    time::Instant,
};

pub const VERSION: &str = match option_env!("MIOBRIDGE_BUILD_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
pub const KERNELS: [&str; 3] = ["sing-box", "xray", "v2ray"];
pub const DEFAULT_PORT: u16 = 3001;
pub const WINDOW_MS: i64 = 30_000;

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}
pub fn iso_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn iso_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Kernel {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
}

impl Kernel {
    pub fn default_path(&self) -> String {
        format!("/etc/{}/config.json", self.kind)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KernelStatus {
    #[serde(rename = "type")]
    pub kind: String,
    pub detected: bool,
    pub monitored: bool,
    pub accessible: bool,
    pub nodes_count: usize,
    pub config_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
impl KernelStatus {
    pub fn unavailable(kind: &str, config: Option<&Kernel>) -> Self {
        Self {
            kind: kind.to_owned(),
            detected: false,
            monitored: config.is_some(),
            accessible: false,
            nodes_count: 0,
            config_paths: config
                .and_then(|k| k.config_path.clone())
                .into_iter()
                .collect(),
            binary_path: None,
            version: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WireSource {
    pub kernel: String,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSources {
    pub kernels: Vec<KernelStatus>,
    pub sources: Vec<WireSource>,
    #[serde(default)]
    pub collected_at: String,
}

fn mac(secret: &str, timestamp: &str, method: &str, path: &str, body: &[u8]) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    for field in [timestamp, method, path] {
        mac.update(field.as_bytes());
        mac.update(b"\n");
    }
    mac.update(body);
    mac
}

pub fn sign(secret: &str, timestamp: &str, method: &str, path: &str, body: &[u8]) -> String {
    hex::encode(
        mac(secret, timestamp, method, path, body)
            .finalize()
            .into_bytes(),
    )
}

/// The signed timestamp doubles as a nonce with 2.x Agents. All HTTP
/// connections in the process use one clock, including diagnostic probes.
pub fn request_timestamp() -> String {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = now_ms();
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let timestamp = now.max(prev + 1);
        match LAST.compare_exchange_weak(prev, timestamp, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return timestamp.to_string(),
            Err(latest) => prev = latest,
        }
    }
}

#[derive(Default)]
pub struct ReplayGuard {
    requests: HashMap<[u8; 32], i64>,
    last_cleanup: i64,
}

impl ReplayGuard {
    /// Check the original path AND query. Only a successfully authenticated request
    /// can occupy a replay slot. Never evict a live entry to make room for another.
    pub fn verify(
        &mut self,
        secret: &str,
        timestamp: &str,
        method: &str,
        path: &str,
        signature: &str,
        now: i64,
    ) -> Result<()> {
        let ts = timestamp
            .parse::<i64>()
            .ok()
            .filter(|ts| ts.abs_diff(now) <= WINDOW_MS as u64)
            .ok_or_else(|| anyhow::anyhow!("时间戳超出窗口 (30s)"))?;
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(signature, &mut bytes).map_err(|_| anyhow::anyhow!("签名格式错误"))?;
        mac(secret, timestamp, method, path, b"")
            .verify_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("签名不匹配"))?;
        if self.last_cleanup.abs_diff(now) >= 1000 || self.requests.len() >= 65_536 {
            self.requests.retain(|_, expires| *expires >= now);
            self.last_cleanup = now;
        }
        if self.requests.contains_key(&bytes) {
            bail!("重放请求");
        }
        ensure!(self.requests.len() < 65_536, "请求过多");
        self.requests.insert(bytes, ts + WINDOW_MS);
        Ok(())
    }
}

/// Compatibility with the Agent health response. Query resident bytes on Linux,
/// without creating a helper process or scanning the entire address space.
#[derive(Serialize)]
pub struct Memory {
    pub rss: u64,
}

impl Memory {
    pub fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            let pages = std::fs::read_to_string("/proc/self/statm")
                .ok()
                .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
                .unwrap_or(0);
            // SAFETY: sysconf takes a constant key and writes no caller memory.
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            Self {
                rss: pages * page_size.max(0) as u64,
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
            let size = size_of::<libc::proc_taskinfo>() as i32;
            // SAFETY: the OS is given exactly the size of the supplied task info buffer.
            let rss = unsafe {
                if libc::proc_pidinfo(
                    libc::getpid(),
                    libc::PROC_PIDTASKINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    size,
                ) == size
                {
                    info.assume_init().pti_resident_size
                } else {
                    0
                }
            };
            Self { rss }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Self { rss: 0 }
    }
}

#[derive(Serialize)]
pub struct Health {
    pub status: &'static str,
    pub timestamp: String,
    pub uptime: f64,
    pub memory: Memory,
    pub version: &'static str,
}
impl Health {
    pub fn healthy(start: Instant) -> Self {
        Self {
            status: "healthy",
            timestamp: iso_now(),
            uptime: start.elapsed().as_secs_f64(),
            memory: Memory::current(),
            version: VERSION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signatures_cover_query_and_allow_different_paths_per_millisecond() {
        let mut guard = ReplayGuard::default();
        let timestamp = "1720305000000";
        let now = timestamp.parse().unwrap();
        let sig = sign("test", timestamp, "GET", "/api/logs?q=a%20b", b"");
        assert!(
            guard
                .verify("test", timestamp, "GET", "/api/logs?q=a+b", &sig, now)
                .is_err()
        );
        guard
            .verify("test", timestamp, "GET", "/api/logs?q=a%20b", &sig, now)
            .unwrap();
        assert!(
            guard
                .verify(
                    "test",
                    timestamp,
                    "GET",
                    "/api/logs?q=a%20b",
                    &sig,
                    now + 29_999
                )
                .is_err()
        );
        let other = sign("test", timestamp, "GET", "/health", b"");
        guard
            .verify("test", timestamp, "GET", "/health", &other, now)
            .unwrap();
        assert!(
            ReplayGuard::default()
                .verify("test", timestamp, "GET", "/health", &other, now + 30_001)
                .is_err()
        );
    }
    #[test]
    fn compatibility_clock_is_strictly_increasing() {
        let mut last = String::new();
        for _ in 0..100 {
            let next = request_timestamp();
            assert!(next > last);
            last = next;
        }
    }
}

pub mod process;
