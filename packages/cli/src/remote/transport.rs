use super::{Target, quote};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge_protocol::process::run;
use regex::Regex;
use russh::{
    ChannelMsg, Disconnect, Sig, client,
    keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key},
};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, LazyLock, OnceLock},
    time::{Duration, Instant},
};
use tokio::{process::Command, time::timeout};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const TASK_TIMEOUT: &str = "TASK_TIMEOUT: 部署超时，请检查服务器状态后重试";
#[derive(Debug, Default)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}
impl Output {
    pub fn message(&self) -> &str {
        if self.stderr.trim().is_empty() {
            self.stdout.trim()
        } else {
            self.stderr.trim()
        }
    }
    pub fn require(self, target: &Target) -> Result<String> {
        if self.code != 0 {
            let detail = self.message();
            bail!(
                "{}",
                if detail.is_empty() {
                    format!("目标主机执行失败 (exit {})", self.code)
                } else {
                    target.clean(detail)
                }
            )
        }
        Ok(self.stdout)
    }
}

#[async_trait]
pub trait Session: Send + Sync {
    async fn run(&self, command: &str, input: Option<&str>) -> Result<Output>;
    async fn close(self: Box<Self>) -> Result<()>;
}
#[async_trait]
pub trait Transport: Send + Sync {
    async fn network(&self, target: &Target) -> [(bool, String); 2] {
        super::preflight::network(target).await
    }
    async fn connect(
        &self,
        target: &mut Target,
        connect_timeout: Duration,
        task_timeout: Duration,
    ) -> Result<Box<dyn Session>>;
}

pub struct Connection {
    pub target: Target,
    pub session: Box<dyn Session>,
}
impl Connection {
    pub async fn exec(&self, command: &str) -> Result<Output> {
        self.session.run(command, None).await
    }
    pub async fn root(&self, command: &str) -> Result<Output> {
        if self.target.user == "root" {
            return self.exec(command).await;
        }
        if !self.target.private_key && !self.target.credential.is_empty() {
            let elevated = format!("sudo -S -p '' bash -lc {}", quote(command));
            let input = format!("{}\n", self.target.credential);
            return self.session.run(&elevated, Some(&input)).await;
        }
        self.exec(&format!("sudo -n bash -lc {}", quote(command)))
            .await
    }
    pub async fn fallback(&self, command: &str) -> Result<Output> {
        static PERMISSION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)permission denied|operation not permitted|must (?:be run|run) as root|requires? root|(?:当前)?非.*root.*用户|需要.*(?:root|管理员)|请.*root").unwrap()
        });
        let direct = self.exec(command).await?;
        if direct.code != 0
            && self.target.user != "root"
            && (PERMISSION.is_match(&direct.stderr) || PERMISSION.is_match(&direct.stdout))
        {
            self.root(command).await
        } else {
            Ok(direct)
        }
    }
    pub async fn required(&self, command: &str) -> Result<String> {
        self.exec(command).await?.require(&self.target)
    }
    pub async fn admin(&self, command: &str) -> Result<String> {
        self.root(command).await?.require(&self.target)
    }
    pub async fn close(self) -> Result<()> {
        timeout(Duration::from_secs(5), self.session.close())
            .await
            .context("SSH 会话关闭超时，无法进行断线验收")?
    }
    pub async fn finish<T>(self, result: Result<T>) -> Result<T> {
        let closed = self.close().await;
        let value = result?;
        closed?;
        Ok(value)
    }
}

struct Local {
    deadline: Instant,
}
#[async_trait]
impl Session for Local {
    async fn run(&self, command: &str, input: Option<&str>) -> Result<Output> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .context(TASK_TIMEOUT)?;
        let out = run(
            Command::new("/bin/bash").args(["-lc", command]),
            input.map(str::as_bytes),
            remaining,
            OUTPUT_LIMIT,
        )
        .await?;
        Ok(Output {
            code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
    async fn close(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}

struct HostVerifier {
    expected: String,
    observed: Arc<OnceLock<String>>,
}
fn matches_host(expected: &str, key: &[u8]) -> Option<String> {
    let hash = Sha256::digest(key);
    let fingerprint = hex::encode(hash);
    let base64 = STANDARD.encode(hash);
    let matched = expected.is_empty()
        || expected.eq_ignore_ascii_case(&fingerprint)
        || expected
            .strip_prefix("SHA256:")
            .unwrap_or(expected)
            .trim_end_matches('=')
            == base64.trim_end_matches('=');
    matched.then_some(fingerprint)
}
impl client::Handler for HostVerifier {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let Ok(blob) = key.public_key().to_bytes() else {
            return Ok(false);
        };
        let Some(hash) = matches_host(&self.expected, &blob) else {
            return Ok(false);
        };
        let first = self.observed.get_or_init(|| hash.clone());
        Ok(first == &hash)
    }
}

struct Ssh {
    handle: client::Handle<HostVerifier>,
    deadline: Instant,
}
impl Ssh {
    async fn open(target: &mut Target, task: Duration) -> Result<Self> {
        let observed = Arc::new(OnceLock::new());
        let verifier = HostVerifier {
            expected: target.host_key.clone(),
            observed: observed.clone(),
        };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        config.nodelay = true;
        let host = target.node.host.trim_matches(['[', ']']);
        let mut handle = client::connect(Arc::new(config), (host, target.port), verifier)
            .await
            .map_err(|e| anyhow::anyhow!("SSH 连接失败，请检查主机指纹和网络: {e}"))?;
        target.host_key = observed.get().context("SSH 未验证主机指纹")?.clone();
        let auth = if target.private_key {
            let secret = decode_secret_key(&target.credential, None)
                .map_err(|_| anyhow::anyhow!("无效的 SSH 私钥，暂不支持带口令的 SSH 私钥"))?;
            let key = PrivateKeyWithHashAlg::new(
                Arc::new(secret),
                handle.best_supported_rsa_hash().await?.flatten(),
            );
            handle.authenticate_publickey(&target.user, key).await?
        } else {
            handle
                .authenticate_password(&target.user, &target.credential)
                .await?
        };
        ensure!(auth.success(), "SSH 认证失败，请检查用户名和凭据");
        Ok(Self {
            handle,
            deadline: Instant::now() + task,
        })
    }
}

#[async_trait]
impl Session for Ssh {
    async fn run(&self, command: &str, input: Option<&str>) -> Result<Output> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .context(TASK_TIMEOUT)?;
        let mut channel = timeout(remaining, self.handle.channel_open_session())
            .await
            .context(TASK_TIMEOUT)??;
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .context(TASK_TIMEOUT)?;
        let result = timeout(remaining, async {
            channel.exec(true, command).await?;
            if let Some(data) = input {
                channel.data(data.as_bytes()).await?;
            }
            channel.eof().await?;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut code = -1;
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                    ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => code = exit_status as i32,
                    ChannelMsg::Failure => bail!("SSH 拒绝执行命令"),
                    _ => {}
                }
                ensure!(
                    stdout.len() + stderr.len() <= OUTPUT_LIMIT,
                    "SSH 命令输出超过上限"
                );
            }
            Ok(Output {
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
                code,
            })
        })
        .await;
        if let Ok(value) = result {
            return value;
        }
        let _ = timeout(Duration::from_secs(1), async {
            let _ = channel.signal(Sig::TERM).await;
            let _ = channel.close().await;
        })
        .await;
        bail!(TASK_TIMEOUT)
    }
    async fn close(self: Box<Self>) -> Result<()> {
        self.handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await?;
        // A local DISCONNECT terminates the russh event loop without a
        // reciprocal packet. Wait for the socket to close, but accept that
        // specific termination only after our own disconnect was queued.
        match self.handle.await {
            Ok(()) | Err(russh::Error::Disconnect) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

pub struct LinuxTransport;
#[async_trait]
impl Transport for LinuxTransport {
    async fn connect(
        &self,
        target: &mut Target,
        connect_timeout: Duration,
        task: Duration,
    ) -> Result<Box<dyn Session>> {
        if target.local {
            return Ok(Box::new(Local {
                deadline: Instant::now() + task,
            }));
        }
        let session = timeout(connect_timeout, Ssh::open(target, task))
            .await
            .context("SSH 连接超时")??;
        Ok(Box::new(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sha256_legacy_hex_and_openssh_pins_both_reject_rotation() {
        let key = b"fixture";
        let hash = Sha256::digest(key);
        for pin in [
            hex::encode(hash),
            STANDARD.encode(hash),
            format!("SHA256:{}", STANDARD.encode(hash).trim_end_matches('=')),
        ] {
            assert!(matches_host(&pin, key).is_some());
            assert!(matches_host(&pin, b"different").is_none());
        }
        assert_eq!(matches_host("", key).unwrap(), hex::encode(hash));
    }
}
