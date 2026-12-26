//! An ephemeral, loopback-only SSH peer exercises the same transport as node
//! management. It recognizes test messages and never executes shell commands.
#![cfg(unix)]
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge::remote::{Connection, LinuxTransport, Remote, Target, Transport};
use miobridge_core::{MioBridgeCore, RuntimePaths, StateStore, nodes::Node};
use russh::{
    Channel, ChannelId, Sig,
    keys::{Algorithm, PrivateKey, ssh_key::LineEnding},
    server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

const LOGIN: &str = "fixture-account";
const PASSWORD: &str = "fixture-temporary-password";
const CONNECT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Request {
    command: String,
    input: Vec<u8>,
}

#[derive(Default)]
struct Transcript {
    passwords: usize,
    keys: usize,
    requests: Vec<Request>,
    signals: Vec<Sig>,
    authorized: Option<String>,
    fail_authorization: bool,
    limited_host: bool,
}

struct Peer {
    transcript: Arc<Mutex<Transcript>>,
    open: HashMap<ChannelId, Request>,
}

fn response(log: &mut Transcript, request: &Request) -> (u32, String, String) {
    let command = request.command.as_str();
    let ok = |value: &str| (0, value.to_owned(), String::new());
    let error = |value: &str| (1, String::new(), value.to_owned());
    match command {
        "uname -s" => ok(if log.limited_host {
            "Darwin\n"
        } else {
            "Linux\n"
        }),
        "uname -m" => ok(if log.limited_host {
            "other\n"
        } else {
            "aarch64\n"
        }),
        "command -v curl || command -v wget" => {
            if log.limited_host {
                (1, PASSWORD.into(), String::new())
            } else {
                ok("/usr/bin/curl\n")
            }
        }
        "command -v systemctl" => ok("/bin/systemctl\n"),
        cmd if cmd.contains("systemctl --user show-environment") => {
            if log.limited_host {
                error("no user session")
            } else {
                ok("user mode\n")
            }
        }
        cmd if cmd.starts_with("df -Pk /") => ok(if log.limited_host {
            "204799\n"
        } else {
            "204800\n"
        }),
        "stdout-and-stderr" => (17, "standard output\n".into(), "诊断信息\n".into()),
        "print-secret" => error(&format!("failed using {PASSWORD}")),
        "requires-admin" => error("Permission denied"),
        "non-permission-error" => error("File not found"),
        cmd if cmd.starts_with("sudo -S -p '' bash -lc ") => {
            if request.input == format!("{PASSWORD}\n").as_bytes() {
                ok("elevated\n")
            } else {
                error("no input")
            }
        }
        cmd if cmd.starts_with("sudo -n bash -lc ") && request.input.is_empty() => {
            ok("key login\n")
        }
        cmd if cmd.starts_with("umask 077;") && cmd.contains("authorized_keys") => {
            let key = cmd
                .split("ssh-ed25519 ")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .unwrap();
            log.authorized = Some(key.to_owned());
            ok("")
        }
        _ => error("unrecognized fixture operation"),
    }
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let mut log = self.transcript.lock().unwrap();
        log.passwords += 1;
        Ok(if user == LOGIN && password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let mut log = self.transcript.lock().unwrap();
        log.keys += 1;
        let supplied = STANDARD.encode(key.public_key.to_bytes().unwrap());
        Ok(
            if user == LOGIN
                && !log.fail_authorization
                && log.authorized.as_ref() == Some(&supplied)
            {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.open.insert(channel.id(), Request::default());
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8(data.to_vec()).unwrap();
        if command == "denied" {
            session.channel_failure(channel)?;
        } else {
            session.channel_success(channel)?;
        }
        self.open.get_mut(&channel).unwrap().command = command;
        Ok(())
    }
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.open
            .get_mut(&channel)
            .unwrap()
            .input
            .extend_from_slice(data);
        Ok(())
    }
    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let request = self.open.remove(&channel).unwrap();
        let mut log = self.transcript.lock().unwrap();
        if request.command == "wait" {
            log.requests.push(request);
            return Ok(());
        }
        let (code, stdout, stderr) = response(&mut log, &request);
        log.requests.push(request);
        if !stdout.is_empty() {
            session.data(channel, stdout.into_bytes())?;
        }
        if !stderr.is_empty() {
            session.extended_data(channel, 1, stderr.into_bytes())?;
        }
        session.exit_status_request(channel, code)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
    async fn signal(
        &mut self,
        _channel: ChannelId,
        signal: Sig,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.transcript.lock().unwrap().signals.push(signal);
        Ok(())
    }
}

struct Lab {
    port: u16,
    host_key: String,
    pin: String,
    transcript: Arc<Mutex<Transcript>>,
    server: JoinHandle<()>,
    remote: Remote,
    _tmp: tempfile::TempDir,
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Lab {
    async fn start() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let core =
            MioBridgeCore::new(RuntimePaths::new(tmp.path()), StateStore::local(tmp.path()))?;
        let remote = Remote::new(Arc::new(core));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
        let hash = Sha256::digest(key.public_key().to_bytes()?);
        let pin = format!("SHA256:{}", STANDARD.encode(hash).trim_end_matches('='));
        let host_key = hex::encode(hash);
        let mut config = server::Config::default();
        config.keys = vec![key];
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        config.inactivity_timeout = Some(Duration::from_secs(5));
        let config = Arc::new(config);
        let transcript = Arc::<Mutex<Transcript>>::default();
        let log = transcript.clone();
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let state = Peer {
                    transcript: log.clone(),
                    open: HashMap::new(),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    let _ = socket.set_nodelay(true);
                    // TCP-only preflight closes without sending any SSH banner.
                    if let Ok(peer) = server::run_stream(config, socket, state).await {
                        let _ = peer.await;
                    }
                });
            }
        });
        Ok(Self {
            port,
            host_key,
            pin,
            transcript,
            server,
            remote,
            _tmp: tmp,
        })
    }

    fn ssh(&self) -> Value {
        json!({"host":"127.0.0.1","port":self.port,"user":LOGIN,"authMethod":"password","password":PASSWORD})
    }
    fn target(&self) -> Result<Target> {
        Target::from_input(&self.ssh())
    }
    async fn connect(&self) -> Result<Connection> {
        self.remote.connect(self.target()?).await
    }
    async fn register(&self) -> Result<Node> {
        let node = Node::parse(&json!({
            "id":"fixture","name":"Fixture","host":"127.0.0.1","secret":"agent-key","kernels":[],
            "ssh":{"port":self.port,"user":LOGIN,"authMethod":"password","hostKey":self.host_key}
        }))?;
        self.remote.core.repository.add(node.clone()).await?;
        self.remote.remember(&node.id, PASSWORD);
        Ok(node)
    }
}

#[tokio::test]
async fn first_login_captures_fingerprint_and_a_mismatch_aborts_before_authentication() -> Result<()>
{
    let lab = Lab::start().await?;
    let session = lab.connect().await.context("initial connection")?;
    assert_eq!(session.target.host_key, lab.host_key);
    session.close().await.context("session close")?;
    for accepted in [&lab.pin, &lab.host_key] {
        let mut target = lab.target()?;
        target.host_key = accepted.to_string();
        lab.remote.connect(target).await?.close().await?;
    }
    let mut changed = lab.target()?;
    changed.host_key = "ff".repeat(32);
    let error = lab
        .remote
        .connect(changed)
        .await
        .err()
        .context("accepted an unexpected key")?;
    assert!(error.to_string().contains("主机指纹"));
    assert!(!error.to_string().contains(PASSWORD));
    assert_eq!(lab.transcript.lock().unwrap().passwords, 3);
    Ok(())
}

#[tokio::test]
async fn independent_channels_retain_status_streams_and_password_stdin() -> Result<()> {
    let lab = Lab::start().await?;
    let session = lab.connect().await.context("initial connection")?;
    let (first, second, third) = tokio::try_join!(
        session.required("uname -s"),
        session.exec("stdout-and-stderr"),
        session.admin("arg 'with spaces'")
    )?;
    assert_eq!(first, "Linux\n");
    assert_eq!(second.code, 17);
    assert_eq!(second.stdout, "standard output\n");
    assert_eq!(second.stderr, "诊断信息\n");
    assert_eq!(third, "elevated\n");
    let elevated = session.fallback("requires-admin").await?;
    assert_eq!(elevated.stdout, "elevated\n");
    assert_eq!(session.fallback("non-permission-error").await?.code, 1);
    let error = session
        .required("print-secret")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("[redacted]") && !error.contains(PASSWORD));
    session.close().await.context("session close")?;
    let log = lab.transcript.lock().unwrap();
    assert_eq!(log.passwords, 1);
    assert_eq!(log.requests.len(), 7);
    let privileged: Vec<_> = log
        .requests
        .iter()
        .filter(|entry| !entry.input.is_empty())
        .collect();
    assert_eq!(privileged.len(), 2);
    assert!(
        privileged
            .iter()
            .all(|entry| entry.command.starts_with("sudo -S"))
    );
    assert!(
        log.requests
            .iter()
            .all(|entry| !entry.command.contains(PASSWORD))
    );
    Ok(())
}
#[tokio::test]
async fn deployment_preflight_runs_parallel_checks_over_one_connection() -> Result<()> {
    let lab = Lab::start().await?;
    for (index, kind) in ["agent", "mihomo", "xray"].iter().enumerate() {
        lab.transcript.lock().unwrap().requests.clear();
        let report = lab
            .remote
            .preflight(&json!({"component":kind,"ssh":lab.ssh()}))
            .await?;
        assert_eq!(report["hostKey"], lab.host_key);
        assert_eq!(report["architecture"], "aarch64");
        let checks = report["checks"].as_array().unwrap();
        let keys: Vec<_> = checks.iter().map(|x| x["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            [
                "dns",
                "tcp",
                "ssh",
                "system",
                "architecture",
                "disk",
                "systemd",
                "download",
                "privilege"
            ]
        );
        assert!(checks.iter().all(|item| item["ok"] == true), "{report}");
        assert_eq!(checks[5]["detail"], "200 MiB 可用");
        let log = lab.transcript.lock().unwrap();
        assert_eq!(log.passwords, index + 1);
        let checks: Vec<_> = log
            .requests
            .iter()
            .filter(|c| c.command.contains("systemctl"))
            .collect();
        match *kind {
            "agent" => assert!(checks[0].command.contains("--user show-environment")),
            "mihomo" => assert!(checks.is_empty()),
            _ => assert_eq!(checks[0].command, "command -v systemctl"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn preflight_reports_host_incompatibilities_without_echoing_credentials() -> Result<()> {
    let lab = Lab::start().await?;
    lab.transcript.lock().unwrap().limited_host = true;
    let report = lab.remote.preflight(&json!({"ssh":lab.ssh()})).await?;
    let failed: Vec<_> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["ok"] == false)
        .map(|item| item["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        failed,
        ["system", "architecture", "disk", "systemd", "download"]
    );
    assert!(!report.to_string().contains(PASSWORD));
    Ok(())
}

#[tokio::test]
async fn failed_tcp_preflight_skips_authentication_and_remote_host_checks() -> Result<()> {
    let lab = Lab::start().await?;
    let mut ssh = lab.ssh();
    let closed = TcpListener::bind("127.0.0.1:0").await?;
    ssh["port"] = closed.local_addr()?.port().into();
    drop(closed);
    let report = lab.remote.preflight(&json!({"ssh":ssh})).await?;
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks[0]["ok"], true);
    assert_eq!(checks[1]["ok"], false);
    assert!(
        checks[2..]
            .iter()
            .all(|item| item["detail"] == "网络预检未通过，未执行")
    );
    assert_eq!(lab.transcript.lock().unwrap().passwords, 0);
    Ok(())
}

#[tokio::test]
async fn new_controller_key_is_persisted_only_after_a_second_authenticated_session() -> Result<()> {
    let lab = Lab::start().await?;
    let node = lab.register().await?;
    lab.remote.enroll(&node.id).await?;
    let current = lab.remote.core.repository.find(&node.id).await?;
    assert_eq!(current.ssh["hostKey"], lab.host_key);
    assert_eq!(current.ssh["authMethod"], "privateKey");
    assert_eq!(current.ssh["credentialRef"], "ssh/id_ed25519");
    assert!(current.public()["ssh"].get("credentialRef").is_none());
    let root = lab.remote.core.state.root();
    let path = root.join("ssh/id_ed25519");
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let secret = fs::read_to_string(&path)?;
    assert!(secret.contains("BEGIN OPENSSH PRIVATE KEY"));
    let profile = fs::read_to_string(root.join("nodes.yaml"))?;
    assert!(!profile.contains(PASSWORD) && !profile.contains("PRIVATE KEY"));
    let target = lab.remote.target(&current).await?;
    assert!(target.private_key);
    assert_eq!(target.credential, secret);
    let session = lab.remote.open(&current).await?;
    assert_eq!(session.admin("command").await?, "key login\n");
    session.close().await?;
    // Reusing this key must not silently rotate the controller identity.
    lab.remote.enroll(&node.id).await?;
    assert_eq!(fs::read_to_string(path)?, secret);
    let log = lab.transcript.lock().unwrap();
    assert_eq!(log.passwords, 1);
    assert_eq!(log.keys, 4);
    assert!(
        log.requests
            .iter()
            .all(|r| r.input.is_empty() && !r.command.contains("PRIVATE KEY"))
    );
    Ok(())
}

#[tokio::test]
async fn rejected_controller_key_leaves_the_previous_credential_available_for_retry() -> Result<()>
{
    let lab = Lab::start().await?;
    lab.transcript.lock().unwrap().fail_authorization = true;
    let node = lab.register().await?;
    let error = lab.remote.enroll(&node.id).await.unwrap_err();
    assert!(error.to_string().contains("SSH 认证失败"));
    let after = lab.remote.core.repository.find(&node.id).await?;
    assert_eq!(after.ssh, node.ssh);
    assert_eq!(lab.remote.target(&after).await?.credential, PASSWORD);
    lab.transcript.lock().unwrap().fail_authorization = false;
    lab.remote.enroll(&node.id).await?;
    let recovered = lab.remote.core.repository.find(&node.id).await?;
    assert_eq!(recovered.ssh["authMethod"], "privateKey");
    assert_eq!(lab.transcript.lock().unwrap().passwords, 2);
    Ok(())
}

#[tokio::test]
async fn node_creation_enrolls_then_removes_the_per_node_credential() -> Result<()> {
    let lab = Lab::start().await?;
    let record = lab
        .remote
        .add(&json!({"host":"127.0.0.1","name":"East","kernels":[],
        "sshUser":LOGIN,"sshPort":lab.port,"sshPassword":PASSWORD,"sshAuthMethod":"password",
        "sshHostKey":lab.pin}))
        .await?;
    assert!(record.get("credentialWarning").is_none(), "{record}");
    assert!(!record.to_string().contains(PASSWORD));
    assert_eq!(record["ssh"]["authMethod"], "privateKey");
    assert_eq!(record["ssh"]["hostKey"], lab.host_key);
    assert!(
        lab.remote
            .core
            .state
            .keys("ssh-credentials/")
            .await?
            .is_empty()
    );
    let stored = lab
        .remote
        .core
        .repository
        .find(record["id"].as_str().unwrap())
        .await?;
    assert_eq!(stored.ssh["credentialRef"], "ssh/id_ed25519");
    Ok(())
}
#[tokio::test]
async fn remote_deadline_interrupts_the_channel_and_prevents_later_work() -> Result<()> {
    let lab = Lab::start().await?;
    let mut target = lab.target()?;
    let session = LinuxTransport
        .connect(&mut target, CONNECT, Duration::from_millis(250))
        .await?;
    let failure = timeout(CONNECT, session.run("wait", None))
        .await?
        .unwrap_err();
    assert!(failure.to_string().contains("TASK_TIMEOUT"));
    let next = session.run("uname -s", None).await.unwrap_err();
    assert!(next.to_string().contains("TASK_TIMEOUT"));
    timeout(CONNECT, async {
        while lab.transcript.lock().unwrap().signals.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    session.close().await?;
    let log = lab.transcript.lock().unwrap();
    assert_eq!(log.requests.len(), 1);
    assert_eq!(log.requests[0].command, "wait");
    assert!(matches!(log.signals.as_slice(), [Sig::TERM]));
    Ok(())
}

#[tokio::test]
async fn connection_timeout_and_rejected_exec_are_distinct_from_command_exit_status() -> Result<()>
{
    let lab = Lab::start().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut target = lab.target()?;
    target.port = listener.local_addr()?.port();
    let failure = LinuxTransport
        .connect(&mut target, Duration::from_millis(150), CONNECT)
        .await
        .err()
        .context("connected to a peer without SSH")?;
    assert!(failure.to_string().contains("SSH 连接超时"));
    let session = lab.connect().await?;
    let error = session.exec("denied").await.unwrap_err().to_string();
    assert!(error.contains("SSH 拒绝执行命令"));
    let result = session.exec("stdout-and-stderr").await?;
    assert_eq!(result.code, 17);
    session.close().await?;
    Ok(())
}

#[tokio::test]
async fn direct_private_key_authentication_keeps_private_material_off_the_wire_command_log()
-> Result<()> {
    let lab = Lab::start().await?;
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
    let encoded = key.to_openssh(LineEnding::LF)?.to_string();
    lab.transcript.lock().unwrap().authorized = Some(STANDARD.encode(key.public_key().to_bytes()?));
    let mut settings = lab.ssh();
    settings.as_object_mut().unwrap().remove("password");
    settings["authMethod"] = "privateKey".into();
    settings["privateKey"] = encoded.clone().into();
    let session = lab.remote.connect(Target::from_input(&settings)?).await?;
    assert_eq!(session.admin("operation").await?, "key login\n");
    session.close().await?;
    let log = lab.transcript.lock().unwrap();
    assert_eq!(log.keys, 1);
    assert_eq!(log.passwords, 0);
    assert_eq!(log.requests.len(), 1);
    assert!(log.requests[0].input.is_empty());
    assert_eq!(log.requests[0].command, "sudo -n bash -lc 'operation'");
    Ok(())
}
