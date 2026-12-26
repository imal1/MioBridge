use anyhow::{Result, bail};
use std::env;

pub fn linux_arch(machine: &str) -> Result<&'static str> {
    match machine.trim() {
        "aarch64" | "arm64" => Ok("arm64"),
        "x86_64" | "amd64" | "x64" => Ok("x64"),
        other => bail!("不支持的 Linux 架构: {other}"),
    }
}

pub fn repository() -> String {
    env::var("MIOBRIDGE_REPOSITORY").unwrap_or_else(|_| "imal1/MioBridge".into())
}
pub fn release_url(version: &str) -> String {
    env::var("MIOBRIDGE_RELEASE_BASE_URL")
        .unwrap_or_else(|_| {
            format!(
                "https://github.com/{}/releases/download/v{version}",
                repository()
            )
        })
        .trim_end_matches('/')
        .to_owned()
}

pub const MIHOMO_VERSION: &str = "v1.19.12";
pub struct PinnedArtifact {
    pub url: String,
    pub sha256: &'static str,
}
pub fn mihomo_artifact(machine: &str) -> Result<PinnedArtifact> {
    let (arch, sha256) = match linux_arch(machine)? {
        "x64" => (
            "amd64",
            "ab666e6e7feec707836d0858bd9955343a82e119108e6c4399269c678e5c6303",
        ),
        "arm64" => (
            "arm64",
            "fcb9e294f492eb9df9bca4e1f9c66a383f5e8eef1da7cd20ae5ac3d093fdaaf1",
        ),
        _ => unreachable!(),
    };
    Ok(PinnedArtifact {
        url: format!(
            "https://github.com/MetaCubeX/mihomo/releases/download/{MIHOMO_VERSION}/mihomo-linux-{arch}-{MIHOMO_VERSION}.gz"
        ),
        sha256,
    })
}
use anyhow::{Context, ensure};
use miobridge_protocol::process::run;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Seek, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    process::Command,
    time::{sleep, timeout},
};
pub type Progress = Arc<dyn Fn(String) + Send + Sync>;
pub fn require_linux() -> Result<&'static str> {
    ensure!(
        cfg!(target_os = "linux"),
        "Unsupported operating system: {}. MioBridge supports Linux only.",
        env::consts::OS
    );
    linux_arch(env::consts::ARCH)
}
pub fn home() -> Result<PathBuf> {
    let path = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
    ensure!(
        path.is_absolute() && path.parent().is_some(),
        "Invalid HOME"
    );
    Ok(path)
}
pub fn version_string(input: &str) -> Result<String> {
    let version = input.trim().strip_prefix('v').unwrap_or(input.trim());
    ensure!(
        !version.is_empty()
            && version.len() <= 128
            && version.as_bytes()[0].is_ascii_alphanumeric()
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "Invalid MioBridge version"
    );
    Ok(version.to_owned())
}

pub async fn probe(binary: &Path, arg: &str) -> Result<String> {
    let output = run(
        Command::new(binary).arg(arg),
        None,
        Duration::from_secs(15),
        1024 * 1024,
    )
    .await?;
    ensure!(
        output.status.success(),
        "Version validation failed: {}",
        output.stderr.trim()
    );
    Ok(format!("{}{}", output.stdout, output.stderr)
        .trim()
        .to_owned())
}

/// Download to disk while hashing. A stalled reader times out, while an active
/// stream can exceed the idle timeout without restarting from byte zero.
pub struct Download {
    pub file: NamedTempFile,
    pub sha256: String,
}
#[derive(Clone)]
pub struct Downloader {
    pub client: reqwest::Client,
    pub idle: Duration,
    pub retry: Duration,
    pub attempts: u32,
}
impl Downloader {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("miobridge-cli")
            .no_gzip()
            .no_deflate()
            .no_brotli()
            .connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()?;
        Ok(Self {
            client,
            idle: Duration::from_secs(120),
            retry: Duration::from_secs(1),
            attempts: 3,
        })
    }
    pub async fn download(
        &self,
        url: &str,
        name: &str,
        limit: u64,
        progress: &Progress,
    ) -> Result<Download> {
        ensure!(self.attempts > 0, "No download attempts configured");
        for i in 1..=self.attempts {
            match self.once(url, name, limit, progress).await {
                Ok(artifact) => return Ok(artifact),
                Err(e) if i == self.attempts => return Err(e),
                Err(e) => {
                    progress(format!(
                        "Download interrupted ({e}). Starting retry {}...",
                        i + 1
                    ));
                    sleep(self.retry * i).await;
                }
            }
        }
        unreachable!()
    }
    async fn once(
        &self,
        url: &str,
        name: &str,
        limit: u64,
        progress: &Progress,
    ) -> Result<Download> {
        let stalled = || {
            format!(
                "Download stalled: no data received for {}ms",
                self.idle.as_millis()
            )
        };
        let mut response = timeout(self.idle, self.client.get(url).send())
            .await
            .with_context(stalled)?
            .map_err(|e| e.without_url())?;
        ensure!(
            response.status().is_success(),
            "Download failed with HTTP {}",
            response.status().as_u16()
        );
        let length = response.content_length();
        ensure!(
            length.is_none_or(|n| n <= limit),
            "Download exceeds size limit"
        );
        let mut hash = Sha256::new();
        let mut file = NamedTempFile::new()?;
        let mut bytes = 0u64;
        let mut percent = None;
        let mut reported = 0;
        while let Some(chunk) = timeout(self.idle, response.chunk())
            .await
            .with_context(stalled)?
            .map_err(|e| e.without_url())?
        {
            bytes += chunk.len() as u64;
            ensure!(bytes <= limit, "Download exceeds size limit");
            hash.update(&chunk);
            file.write_all(&chunk)?;
            if name.is_empty() {
                continue;
            }
            let mb = |n: u64| n as f64 / 1048576.;
            if let Some(size) = length.filter(|s| *s > 0) {
                let current = bytes * 100 / size;
                if percent.is_none_or(|prev| current >= prev + 25 || (current == 100 && prev < 100))
                {
                    progress(format!(
                        "Downloading {name}: {current}% ({:.1}/{:.1} MB)",
                        mb(bytes),
                        mb(size)
                    ));
                    percent = Some(current);
                }
            } else if bytes - reported >= 8 * 1048576 {
                reported = bytes;
                progress(format!("Downloading {name}: {:.1} MB received", mb(bytes)));
            }
        }
        ensure!(
            bytes > 0 && length.is_none_or(|n| n == bytes),
            "Incomplete download"
        );
        file.rewind()?;
        Ok(Download {
            file,
            sha256: hex::encode(hash.finalize()),
        })
    }
}
pub fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
pub fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    #[tokio::test]
    async fn active_download_may_outlast_idle_deadline_and_first_attempt_can_stall() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/archive", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for i in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                assert!(socket.read(&mut buf).await.unwrap() > 0);
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                if i == 0 {
                    sleep(Duration::from_millis(190)).await;
                    continue;
                }
                for byte in b"stream" {
                    sleep(Duration::from_millis(45)).await;
                    socket.write_all(&[*byte]).await.unwrap();
                }
            }
        });
        let download = Downloader {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            idle: Duration::from_millis(150),
            retry: Duration::from_millis(1),
            attempts: 2,
        };
        let messages = Arc::new(std::sync::Mutex::new(vec![]));
        let capture = messages.clone();
        let progress: Progress = Arc::new(move |text| capture.lock().unwrap().push(text));
        let got = download
            .download(&url, "archive", 12, &progress)
            .await
            .unwrap();
        assert_eq!(fs::read(got.file.path()).unwrap(), b"stream");
        assert_eq!(got.sha256, miobridge_core::digest(b"stream"));
        assert!(
            messages
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains("retry 2"))
        );
        server.await.unwrap();
    }
    #[test]
    fn rejects_unsafe_names_and_unknown_architectures() {
        for version in ["v../file", "v", "..", "x\nv1", "-option"] {
            assert!(version_string(version).is_err());
        }
        assert_eq!(version_string("v2.1.6-rc.1").unwrap(), "2.1.6-rc.1");
        assert_eq!(linux_arch("aarch64").unwrap(), "arm64");
        assert!(linux_arch("mips").is_err());
    }
}
