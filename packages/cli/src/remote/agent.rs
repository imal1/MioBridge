use super::{Connection, Output, Remote, Target, encoded, quote, user_systemctl};
use crate::platform::{linux_arch, release_url};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use miobridge_core::nodes::{DeploymentDiagnostics, Node, valid_runtime_user};
use miobridge_protocol::{Kernel, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const UNIT: &str = "/etc/systemd/system/miobridge-agent.service";
pub const RECEIPT: &str = "/etc/miobridge-agent/miobridge-service.json";
const LEGACY: &str =
    "test -x /usr/local/bin/miobridge-agent || test -f /etc/systemd/system/miobridge-agent.service";
pub const USER_UNIT: &str = r#"[Unit]
Description=MioBridge Agent
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/miobridge-agent --config %h/.config/miobridge-agent/agent.yaml
WorkingDirectory=%h/.config/miobridge-agent
Environment=PATH=%h/.config/miobridge/bin:%h/.local/bin:/usr/local/bin:/usr/bin:/bin
Restart=always
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=default.target
"#;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub mode: String,
    pub user: String,
    pub home: String,
    pub binary_path: String,
    pub config_path: String,
    pub unit_path: String,
    #[serde(default)]
    pub managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_home: Option<String>,
}
fn valid_home(path: &str) -> bool {
    path.starts_with('/')
        && path.len() > 1
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        && !path.split('/').any(|p| p == "." || p == "..")
}
impl Runtime {
    pub fn system(user: &str, home: &str) -> Result<Self> {
        ensure!(
            valid_runtime_user(user) && valid_home(home),
            "系统服务运行用户或 home 路径无效"
        );
        Ok(Self {
            mode: "system".into(),
            user: user.into(),
            home: home.into(),
            binary_path: format!("{home}/.config/miobridge/bin/miobridge-agent"),
            config_path: format!("{home}/.config/miobridge/agent/agent.yaml"),
            unit_path: UNIT.into(),
            managed: true,
            source_user: None,
            source_home: None,
        })
    }
    fn parse(text: &str) -> Result<Self> {
        let saved: Self =
            serde_json::from_str(text).context("Agent 服务模式记录损坏，请管理员检查")?;
        let mut runtime = Self::system(&saved.user, &saved.home)?;
        ensure!(
            saved.mode == "system"
                && runtime.binary_path == saved.binary_path
                && runtime.config_path == saved.config_path
                && saved.unit_path == UNIT,
            "Agent 服务模式记录包含无效路径或用户"
        );
        match (saved.source_user, saved.source_home) {
            (None, None) => (),
            (Some(user), Some(home))
                if (valid_runtime_user(&user) || user == "root") && valid_home(&home) =>
            {
                runtime.source_user = Some(user);
                runtime.source_home = Some(home);
            }
            _ => bail!("Agent 原用户服务记录无效"),
        }
        Ok(runtime)
    }
    pub fn unit(&self, candidate: bool) -> String {
        if !self.managed {
            return USER_UNIT.into();
        }
        let suffix = if candidate { ".candidate" } else { "" };
        let label = if candidate {
            " migration candidate"
        } else {
            ""
        };
        let isolation = if candidate {
            "Environment=MIOBRIDGE_AGENT_HOST=127.0.0.1\nIPAddressDeny=any\nIPAddressAllow=localhost\n"
        } else {
            ""
        };
        format!(
            r#"[Unit]
Description=MioBridge Agent{label}
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User={user}
ExecStart={bin} --config {config}{suffix}
WorkingDirectory={home}/.config/miobridge/agent
Environment=HOME={home}
Environment=PATH={home}/.config/miobridge/bin:{home}/.local/bin:/usr/local/bin:/usr/bin:/bin
{isolation}Restart=always
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=multi-user.target
"#,
            user = self.user,
            bin = self.binary_path,
            config = self.config_path,
            home = self.home
        )
    }
    pub fn ctl(&self, args: &str) -> String {
        if self.managed {
            format!("systemctl {args}")
        } else {
            user_systemctl(args)
        }
    }
    pub async fn exec(&self, ssh: &Connection, cmd: &str) -> Result<Output> {
        if self.managed {
            ssh.root(cmd).await
        } else {
            ssh.exec(cmd).await
        }
    }
    // The SSH principal can manage systemd without having access to the
    // service user's home. Test the binary and files as the Agent itself.
    pub async fn as_agent(&self, ssh: &Connection, cmd: &str) -> Result<Output> {
        if self.managed && self.user != ssh.target.user {
            ssh.root(&format!("runuser -u {} -- {cmd}", quote(&self.user)))
                .await
        } else {
            ssh.exec(cmd).await
        }
    }
    pub async fn run(&self, ssh: &Connection, cmd: &str) -> Result<String> {
        self.exec(ssh, cmd).await?.require(&ssh.target)
    }
    fn uninstall(&self, config: bool, data: bool) -> String {
        let mut cmd = vec![
            "set -e".to_owned(),
            "systemctl disable --now miobridge-agent.service".into(),
            format!(
                "rm -f {} {} {}",
                quote(UNIT),
                quote(&self.binary_path),
                quote(RECEIPT)
            ),
        ];
        if !config {
            cmd.push(format!(
                "rm -f {} {}",
                quote(&self.config_path),
                quote(&format!("{}.candidate", self.config_path))
            ));
        }
        if !data {
            cmd.push(format!(
                "rm -rf {}",
                quote(&format!("{}/.config/miobridge/agent/data", self.home))
            ));
        }
        if let (Some(user), Some(home)) = (&self.source_user, &self.source_home) {
            let user = quote(user);
            let home = quote(home);
            cmd.push(format!(r#"runuser -u {user} -- env XDG_RUNTIME_DIR="/run/user/$(id -u {user})" systemctl --user disable --now miobridge-agent.service 2>/dev/null || true"#));
            cmd.push(format!("rm -f {home}/.local/bin/miobridge-agent {home}/.config/systemd/user/miobridge-agent.service"));
            if !config {
                cmd.push(format!("rm -rf {home}/.config/miobridge-agent"));
            }
            if !data {
                cmd.push(format!("rm -rf {home}/.local/share/miobridge-agent"));
            }
        }
        cmd.push("systemctl daemon-reload".into());
        cmd.join("\n")
    }
}

impl Connection {
    pub async fn receipt(&self) -> Result<Option<Runtime>> {
        let file = quote(RECEIPT);
        let result = self
            .exec(&format!(
                "if test -f {file}; then test -s {file} || exit 65; cat {file}; fi"
            ))
            .await?;
        ensure!(
            result.code == 0,
            "无法读取 Agent 服务模式记录，请检查文件权限"
        );
        if result.stdout.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(Runtime::parse(&result.stdout)?))
    }
    pub async fn runtime(&self) -> Result<Runtime> {
        if let Some(managed) = self.receipt().await? {
            return Ok(managed);
        }
        let (user, home) = tokio::try_join!(
            self.required("id -un"),
            self.required("printf %s \"$HOME\"")
        )?;
        let (user, home) = (user.trim(), home.trim());
        ensure!(
            !user.is_empty() && valid_home(home),
            "无法确定 Agent 运行用户和 home 路径"
        );
        Ok(Runtime {
            mode: "user".into(),
            user: user.into(),
            home: home.into(),
            binary_path: format!("{home}/.local/bin/miobridge-agent"),
            config_path: format!("{home}/.config/miobridge-agent/agent.yaml"),
            unit_path: format!("{home}/.config/systemd/user/miobridge-agent.service"),
            managed: false,
            source_user: None,
            source_home: None,
        })
    }

    pub async fn write_agent_config(&self, runtime: &Runtime, content: &str) -> Result<()> {
        let script = format!(
            r#"set -eu
config={config}
rollback="$config.rollback"
mkdir -p "$(dirname "$config")"
tmp=$(mktemp "$(dirname "$config")/.agent.yaml.tmp.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
printf %s {text} | base64 -d > "$tmp"
chmod 600 "$tmp"
{bin} --check-config "$tmp"
if [ -f "$config" ]; then cp -p "$config" "$rollback"; else rm -f "$rollback"; fi
mv "$tmp" "$config"
trap - EXIT"#,
            config = quote(&runtime.config_path),
            bin = quote(&runtime.binary_path),
            text = encoded(content)
        );
        let command = format!("bash -c {}", quote(&script));
        let result = runtime.as_agent(self, &command).await?;
        ensure!(
            result.code == 0,
            "Agent 配置校验或原子替换失败: {}",
            self.target.clean(
                &result
                    .message()
                    .replace(&STANDARD.encode(content), "[redacted]")
            )
        );
        Ok(())
    }
    pub async fn write_agent_unit(&self, runtime: &Runtime) -> Result<()> {
        let script = format!(
            r#"set -eu
target={file}
mkdir -p "$(dirname "$target")"
tmp=$(mktemp "$(dirname "$target")/.miobridge.tmp.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
printf %s {text} | base64 -d > "$tmp"
chmod 644 "$tmp"
mv -- "$tmp" "$target"
trap - EXIT"#,
            file = quote(&runtime.unit_path),
            text = encoded(&runtime.unit(false))
        );
        runtime
            .run(self, &format!("bash -c {}", quote(&script)))
            .await?;
        Ok(())
    }
    pub async fn install_agent(&self, node: &Node, runtime: &Runtime) -> Result<()> {
        let machine = self.required("uname -m").await?;
        let arch = linux_arch(&machine)?;
        let script = install_script(runtime, arch, VERSION);
        let output = runtime
            .exec(self, &format!("bash -c {}", quote(&script)))
            .await?;
        ensure!(
            output.code == 0,
            "Agent 安装或校验失败: {}",
            self.target.clean(output.message())
        );
        self.write_agent_config(runtime, &node.agent_yaml()).await?;
        if !runtime.managed {
            self.write_agent_unit(runtime).await?;
        }
        Ok(())
    }
    pub async fn start_agent(&self, runtime: &Runtime) -> Result<()> {
        if runtime.managed {
            self.admin("systemctl daemon-reload && systemctl enable miobridge-agent.service && systemctl restart miobridge-agent.service").await?;
            return Ok(());
        }
        ensure!(
            self.exec(&format!(
                "{LEGACY} || test -f /etc/miobridge-agent/agent.yaml"
            ))
            .await?
            .code
                != 0,
            "检测到旧版系统级 Agent，请先由管理员停用旧服务并删除旧 unit 后重试"
        );
        let user = quote(&runtime.user);
        let query = format!("loginctl show-user {user} --property=Linger --value");
        let linger = self.exec(&query).await?;
        if linger.code != 0 || linger.stdout.trim() != "yes" {
            self.admin(&format!("loginctl enable-linger {user}"))
                .await
                .context("Agent 持久运行配置失败")?;
            let checked = self.exec(&query).await?;
            ensure!(
                checked.code == 0 && checked.stdout.trim() == "yes",
                "Agent 持久运行配置失败，lingering 未生效"
            );
        }
        let cmd = [
            "daemon-reload",
            "enable --now miobridge-agent.service",
            "restart miobridge-agent.service",
        ]
        .map(user_systemctl)
        .join(" && ");
        self.required(&cmd).await?;
        Ok(())
    }
    pub async fn verify_local(&self) -> Result<()> {
        let cmd = format!(
            "for i in 1 2 3 4 5; do code=$(curl --max-time 5 -s -o /dev/null -w '%{{http_code}}' http://127.0.0.1:{}/health || true); [ \"$code\" = 200 ] && exit 0; sleep 2; done; exit 1",
            self.target.node.port
        );
        ensure!(self.exec(&cmd).await?.code == 0, "Agent 健康检查失败");
        Ok(())
    }
    pub async fn evidence(&self) -> Result<DeploymentDiagnostics> {
        let runtime = self.runtime().await?;
        let linger = if !runtime.managed {
            let r = self
                .exec(&format!(
                    "loginctl show-user {} --property=Linger --value",
                    quote(&runtime.user)
                ))
                .await?;
            (r.code == 0).then_some(r.stdout.trim() == "yes")
        } else {
            None
        };
        let state = self
            .exec(&runtime.ctl("is-active miobridge-agent.service"))
            .await?;
        let service_state =
            (!state.stdout.trim().is_empty()).then(|| state.stdout.trim().to_owned());
        let journal = if runtime.managed {
            self.root("journalctl -u miobridge-agent.service --no-pager -n 40 2>&1")
                .await?
        } else {
            self.exec("journalctl --user -u miobridge-agent.service --no-pager -n 40 2>&1")
                .await?
        };
        let message = self
            .target
            .clean(&format!("{}\n{}", journal.stdout, journal.stderr));
        let message = message.trim();
        let tail = message
            .chars()
            .skip(message.chars().count().saturating_sub(6000))
            .collect::<String>();
        let lower = tail.to_ascii_lowercase();
        let conflict = lower.contains("eaddrinuse")
            || lower.contains("address already in use")
            || (lower.contains("端口") && lower.contains("占用"));
        Ok(DeploymentDiagnostics {
            linger_enabled: linger,
            service_state,
            port_conflict: (!tail.is_empty()).then_some(conflict),
            journal: (!tail.is_empty()).then_some(tail),
            ..Default::default()
        })
    }
}
fn install_script(runtime: &Runtime, arch: &str, version: &str) -> String {
    let name = format!("miobridge-agent-{version}-linux-{arch}.gz");
    let base = release_url(version);
    format!(
        r#"set -eu
workdir=$(mktemp -d /tmp/miobridge-agent-install.XXXXXX)
trap 'rm -rf "$workdir"' EXIT
command -v sha256sum >/dev/null && command -v gzip >/dev/null
if command -v curl >/dev/null; then
  download() {{ curl -fsSL --retry 3 "$1" -o "$2"; }}
elif command -v wget >/dev/null; then
  download() {{ wget -qO "$2" "$1"; }}
else exit 127; fi
download {archive} "$workdir/agent.gz"
download {checksums} "$workdir/SHA256SUMS"
expected=$(awk -v name={name} '$2 == name || $2 == "*" name {{ print $1; exit }}' "$workdir/SHA256SUMS")
[ -n "$expected" ]
actual=$(sha256sum "$workdir/agent.gz" | awk '{{print $1}}')
[ "$actual" = "$expected" ]
gzip -dc "$workdir/agent.gz" > "$workdir/agent"
test "$(chmod 755 "$workdir/agent" && "$workdir/agent" --version)" = {version}
target={target}
mkdir -p "$(dirname "$target")"
tmp=$(mktemp "$(dirname "$target")/.miobridge-agent.XXXXXX")
trap 'rm -rf "$workdir"; rm -f "$tmp"' EXIT
install -m 755 "$workdir/agent" "$tmp"
mv -f "$tmp" "$target""#,
        name = quote(&name),
        archive = quote(&format!("{base}/{name}")),
        checksums = quote(&format!("{base}/SHA256SUMS")),
        version = quote(version),
        target = quote(&runtime.binary_path)
    )
}

impl Remote {
    pub async fn accept_agent(&self, target: &Target, version: &str) -> Result<Value> {
        let config = STANDARD.encode(target.node.agent_yaml());
        self.acceptance
            .verify(
                &self.core.agent,
                &target.node,
                version,
                &[&target.credential, &config],
                async {
                    let ssh = self.connect(target.clone()).await?;
                    let result = ssh.evidence().await;
                    ssh.finish(result).await
                },
            )
            .await
    }
    pub async fn agent_action(&self, node: &Node, action: &str, options: &Value) -> Result<()> {
        let _guard = self.locks.acquire(&node.id).await?;
        self.agent_action_locked(node, action, options).await
    }
    pub(crate) async fn agent_action_locked(
        &self,
        node: &Node,
        action: &str,
        options: &Value,
    ) -> Result<()> {
        ensure!(
            matches!(action, "start" | "stop" | "restart" | "uninstall"),
            "无效的 Agent 操作"
        );
        let ssh = self.open(node).await?;
        let config = options["preserveConfig"] == true;
        let data = options["preserveData"] == true;
        let result: Result<()> = async {
            if let Some(runtime) = ssh.receipt().await? {
                let cmd = if action == "uninstall" {
                    runtime.uninstall(config, data)
                } else {
                    format!("systemctl {action} miobridge-agent.service")
                };
                ssh.admin(&cmd).await?;
            } else {
                let user = ssh.exec("test -x \"$HOME/.local/bin/miobridge-agent\"").await?.code == 0;
                let legacy = !user && ssh.exec(LEGACY).await?.code == 0;
                if legacy {
                    let mut cmd = format!("systemctl {action} miobridge-agent");
                    if action == "uninstall" {
                        cmd = "set -e\nsystemctl disable --now miobridge-agent 2>/dev/null || true\nrm -f /usr/local/bin/miobridge-agent /etc/systemd/system/miobridge-agent.service".into();
                        if !config {
                            cmd.push_str("\nrm -rf /etc/miobridge-agent");
                        }
                        if !data {
                            cmd.push_str("\nrm -rf /var/lib/miobridge-agent");
                        }
                        cmd.push_str("\nsystemctl daemon-reload");
                    }
                    ssh.admin(&cmd).await?;
                } else {
                    let mut cmd = user_systemctl(&format!("{action} miobridge-agent.service"));
                    if action == "uninstall" {
                        cmd = format!("set -e\n{} 2>/dev/null || true\nrm -f \"$HOME/.local/bin/miobridge-agent\" \"$HOME/.config/systemd/user/miobridge-agent.service\"", user_systemctl("disable --now miobridge-agent.service"));
                        if !config {
                            cmd.push_str("\nrm -rf \"$HOME/.config/miobridge-agent\"");
                        }
                        if !data {
                            cmd.push_str("\nrm -rf \"$HOME/.local/share/miobridge-agent\"");
                        }
                        cmd.push_str(&format!("\n{}", user_systemctl("daemon-reload")));
                    }
                    ssh.required(&cmd).await?;
                }
            }
            Ok(())
        }
        .await;
        ssh.finish(result).await?;
        self.core
            .repository
            .update(&node.id, |current| {
                let mut agent = if action == "uninstall" || !current.agent.is_object() {
                    json!({})
                } else {
                    current.agent.clone()
                };
                agent["deployed"] = (action != "uninstall").into();
                agent["port"] = current.port.into();
                agent["version"] = current.agent["version"].as_str().unwrap_or_default().into();
                agent["lastDeploy"] = current.agent["lastDeploy"]
                    .as_str()
                    .unwrap_or_default()
                    .into();
                agent["status"] = match action {
                    "stop" => "stopped",
                    "uninstall" => "not_deployed",
                    _ => "running",
                }
                .into();
                current.agent = agent;
                Ok(())
            })
            .await?;
        self.core.aggregation.invalidate(Some(&node.id)).await;
        Ok(())
    }
    pub async fn configure(&self, node: &Node, kernels: Vec<Kernel>) -> Result<Node> {
        let _guard = self.locks.acquire(&node.id).await?;
        self.configure_locked(node, kernels).await
    }
    pub(crate) async fn configure_locked(&self, node: &Node, kernels: Vec<Kernel>) -> Result<Node> {
        ensure!(
            node.agent["deployed"] == true,
            "请先部署 Agent，再配置监控内核"
        );
        let mut next = node.clone();
        next.kernels = kernels;
        let ssh = self.open(&next).await?;
        let result = async {
            let runtime = ssh.runtime().await?;
            for kernel in &next.kernels {
                let path = kernel.config_path.clone().unwrap_or_else(|| kernel.default_path());
                ensure!(runtime.as_agent(&ssh, &format!("test -r {}", quote(&path))).await?.code == 0, "{} 监控路径不可读: {path}", kernel.kind);
            }
            let cfg = quote(&runtime.config_path);
            let backup = quote(&format!("{}.rollback", runtime.config_path));
            ssh.write_agent_config(&runtime, &next.agent_yaml()).await?;
            let activated: Result<Node> = async {
                ssh.start_agent(&runtime).await?;
                ssh.verify_local().await?;
                self.core
                    .repository
                    .update(&node.id, |current| {
                        ensure!(
                            current.host == node.host
                                && current.port == node.port
                                && current.secret == node.secret,
                            "节点连接设置在监控变更期间已更改"
                        );
                        current.kernels = next.kernels.clone();
                        if current.ssh.is_object() {
                            current.ssh["hostKey"] = ssh.target.host_key.clone().into();
                        }
                        current.agent["status"] = "running".into();
                        Ok(())
                    })
                    .await
            }
            .await;
            match activated {
                Ok(updated) => {
                    let _ = runtime.exec(&ssh, &format!("rm -f {backup}")).await;
                    self.core.aggregation.invalidate(Some(&node.id)).await;
                    Ok(updated)
                }
                Err(error) => {
                    let restart = runtime.ctl("restart miobridge-agent.service");
                    let stop = runtime.ctl("stop miobridge-agent.service");
                    let rollback = format!(
                        "if [ -f {backup} ]; then mv -f {backup} {cfg} && {restart}; else rm -f {cfg} && {stop}; fi"
                    );
                    if let Err(e) = runtime.run(&ssh, &rollback).await {
                        bail!("{error}；回滚失败：{e}");
                    }
                    Err(error)
                }
            }
        }
        .await;
        ssh.finish(result).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_receipts_are_validated_before_using_any_path() {
        let runtime = Runtime::system("service", "/home/service").unwrap();
        let saved = json!(runtime);
        assert!(Runtime::parse(&saved.to_string()).unwrap().managed);
        for (field, value) in [
            ("home", "/home/../root"),
            ("user", "root"),
            ("mode", "user"),
            ("configPath", "/tmp/cfg"),
            ("binaryPath", "/bin/bash"),
            ("unitPath", "/etc/systemd/system/other"),
            ("sourceHome", "/root"),
        ] {
            let mut corrupt = saved.clone();
            corrupt[field] = value.into();
            assert!(Runtime::parse(&corrupt.to_string()).is_err());
        }
        let mut migrated = saved;
        migrated["sourceUser"] = "root".into();
        migrated["sourceHome"] = "/root".into();
        let sys = Runtime::parse(&migrated.to_string()).unwrap();
        assert!(sys.unit(true).contains("MIOBRIDGE_AGENT_HOST=127.0.0.1"));
        assert!(!sys.unit(false).contains(".candidate"));
        let cmd = sys.uninstall(true, true);
        assert!(cmd.contains("/root"));
        assert!(!cmd.contains("rm -rf"));
        assert!(!cmd.contains("agent.yaml"));
        let cmd = sys.uninstall(false, false);
        assert!(cmd.contains("agent.yaml") && cmd.contains("agent/data"));
    }
    #[test]
    fn release_is_checksum_and_version_checked_before_atomic_replacement() {
        let runtime = Runtime::system("agent", "/srv/agent").unwrap();
        for arch in ["arm64", "x64"] {
            let cmd = install_script(&runtime, arch, "2.1.6");
            assert!(cmd.contains(&format!("miobridge-agent-2.1.6-linux-{arch}.gz")));
            assert!(cmd.find("sha256sum").unwrap() < cmd.find("gzip -dc").unwrap());
            assert!(cmd.find("--version").unwrap() < cmd.find("mv -f").unwrap());
            assert!(cmd.contains("SHA256SUMS"));
            assert!(!cmd.contains("bun "));
        }
    }
}
