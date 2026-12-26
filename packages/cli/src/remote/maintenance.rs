use super::{
    Connection, Remote,
    agent::{RECEIPT, Runtime, UNIT},
    encoded, quote, user_systemctl,
};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use miobridge_core::nodes::{
    CheckStatus, DiagnosticCheck, DiagnosticReport, Maintenance, MaintenancePort, Node,
    ServiceMigration, valid_runtime_user,
};
use miobridge_protocol::iso_now;
use serde_json::Value;
use std::{sync::Arc, time::Duration};

fn check(
    key: &str,
    label: &str,
    ok: bool,
    reason: &str,
    suggestion: &str,
    repairable: bool,
) -> DiagnosticCheck {
    DiagnosticCheck {
        key: key.into(),
        label: label.into(),
        status: if ok {
            CheckStatus::Pass
        } else if key == "restarts" {
            CheckStatus::Warning
        } else {
            CheckStatus::Fail
        },
        reason: reason.into(),
        suggestion: (!ok).then(|| suggestion.into()),
        repairable: !ok && repairable,
    }
}
fn property<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|s| s.split_once('='))
        .find_map(|(k, v)| (k == key).then(|| v.trim()))
}

impl Remote {
    pub fn maintenance(&self) -> Maintenance {
        Maintenance {
            port: Arc::new(self.clone()),
            locks: self.locks.clone(),
        }
    }
}
impl Connection {
    async fn inspect_runtime(&self, report: &mut DiagnosticReport) -> Result<()> {
        let runtime = self.runtime().await?;
        report.service_mode = runtime.mode.clone();
        report.runtime_user = runtime.user.clone();
        let checks = &mut report.checks;
        checks.push(check(
            "ssh",
            if self.target.local {
                "本机执行"
            } else {
                "SSH 连接"
            },
            true,
            "连接正常",
            "",
            false,
        ));
        let linger = if runtime.managed {
            true
        } else {
            let result = self
                .exec(&format!(
                    "loginctl show-user {} --property=Linger --value",
                    quote(&runtime.user)
                ))
                .await?;
            result.code == 0 && result.stdout.trim() == "yes"
        };
        checks.push(check(
            "linger",
            "Linger",
            linger,
            if runtime.managed {
                "系统级服务独立于登录会话，无需 Linger"
            } else if linger {
                "已启用"
            } else {
                "用户服务将在退出登录后失去持久运行保障"
            },
            &format!("启用用户 {} 的 Linger", runtime.user),
            true,
        ));
        let state = self.exec(&runtime.ctl("show miobridge-agent.service --property=UnitFileState,ActiveState,NRestarts,LoadState")).await?;
        let loaded = property(&state.stdout, "LoadState").unwrap_or_else(|| {
            if state.stderr.trim().is_empty() {
                "服务未加载"
            } else {
                state.stderr.trim()
            }
        });
        let enabled = property(&state.stdout, "UnitFileState").unwrap_or("未启用");
        let running = property(&state.stdout, "ActiveState").unwrap_or("状态未知");
        let restarts = property(&state.stdout, "NRestarts").and_then(|v| v.parse::<u64>().ok());
        checks.push(check(
            "unit",
            "服务配置",
            loaded == "loaded",
            loaded,
            "重新生成 Agent unit 并重新加载 systemd",
            true,
        ));
        checks.push(check(
            "enabled",
            "开机启动",
            enabled == "enabled",
            enabled,
            "启用 Agent 服务",
            true,
        ));
        checks.push(check(
            "running",
            "Agent 服务",
            running == "active",
            running,
            "启动 Agent，并检查启动错误",
            true,
        ));
        checks.push(check(
            "restarts",
            "重启次数",
            restarts == Some(0),
            &restarts.map_or_else(|| "无法读取重启次数".to_owned(), |n| format!("{n} 次")),
            "检查 Agent 日志和资源限制，查明反复重启原因",
            false,
        ));
        let bin = quote(&runtime.binary_path);
        let result = runtime.as_agent(self, &format!("{bin} --version")).await?;
        let version = if result.code == 0 {
            result.stdout.trim()
        } else {
            ""
        };
        let found = !version.is_empty();
        report.version = self.target.clean(version);
        checks.push(check(
            "version",
            "Agent 版本",
            found,
            if found {
                version
            } else if result.stderr.trim().is_empty() {
                "Agent 二进制不存在或无法执行"
            } else {
                result.stderr.trim()
            },
            "安装或升级 Agent 后重试",
            false,
        ));
        let config = quote(&runtime.config_path);
        let script = format!(
            "{bin} --check-config {config} >/dev/null && cmp -s {config} <(printf %s {} | base64 -d)",
            encoded(&self.target.node.agent_yaml())
        );
        let valid = runtime
            .as_agent(self, &format!("bash -c {}", quote(&script)))
            .await?
            .code
            == 0;
        checks.push(check(
            "config",
            "Agent 配置",
            valid,
            if valid {
                "配置有效且与节点档案一致"
            } else {
                "配置无效、权限异常或与节点档案不一致"
            },
            "按当前节点档案恢复配置并重新启动",
            found,
        ));
        Ok(())
    }
    async fn repair_runtime(&self, report: &DiagnosticReport) -> Result<()> {
        let runtime = self.runtime().await?;
        if !runtime.managed && report.repairable("linger") {
            self.admin(&format!("loginctl enable-linger {}", quote(&runtime.user)))
                .await?;
        }
        if report.repairable("unit") {
            self.write_agent_unit(&runtime).await?;
            runtime.run(self, &runtime.ctl("daemon-reload")).await?;
        }
        if report.repairable("config") {
            self.write_agent_config(&runtime, &self.target.node.agent_yaml())
                .await?;
        }
        if report.repairable("enabled") || report.repairable("unit") {
            runtime
                .run(self, &runtime.ctl("enable miobridge-agent.service"))
                .await?;
        }
        if ["unit", "config", "version-match"]
            .iter()
            .any(|k| report.repairable(k))
        {
            runtime
                .run(self, &runtime.ctl("restart miobridge-agent.service"))
                .await?;
        } else if report.repairable("running") {
            runtime
                .run(self, &runtime.ctl("start miobridge-agent.service"))
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl MaintenancePort for Remote {
    async fn inspect(&self, node: &Node) -> Result<DiagnosticReport> {
        let mut report = DiagnosticReport {
            node_id: node.id.clone(),
            checked_at: iso_now(),
            service_mode: node.agent["serviceMode"].as_str().unwrap_or("user").into(),
            runtime_user: node.agent["runtimeUser"]
                .as_str()
                .or_else(|| node.ssh["user"].as_str())
                .unwrap_or_default()
                .into(),
            version: String::new(),
            healthy: false,
            checks: Vec::new(),
        };
        let observed: Result<()> = async {
            let ssh = self.open(node).await?;
            let outcome = ssh.inspect_runtime(&mut report).await;
            for item in &mut report.checks {
                item.reason = ssh.target.clean(&item.reason);
            }
            let outcome = outcome.map_err(|e| anyhow::anyhow!(ssh.target.clean(&e.to_string())));
            ssh.finish(outcome).await
        }
        .await;
        if let Err(e) = observed {
            let (key, label) = if report.checks.is_empty() {
                (
                    "ssh",
                    if node.id == "local" {
                        "本机执行"
                    } else {
                        "SSH 连接"
                    },
                )
            } else {
                ("diagnostics", "诊断命令")
            };
            report.checks.push(check(
                key,
                label,
                false,
                &e.to_string(),
                "检查节点 SSH 主机、端口、凭据、主机指纹和用户权限",
                false,
            ));
        }
        let health = self
            .core
            .agent
            .get(node, "/health", Duration::from_secs(10))
            .await;
        match health {
            Ok(value) => {
                let ok = value["status"] == "healthy";
                report.checks.push(check(
                    "health",
                    "公开健康接口",
                    ok,
                    if ok {
                        "公开 HTTP + HMAC 健康检查通过"
                    } else {
                        "健康接口未返回 healthy"
                    },
                    "检查 Agent、端口、防火墙和公开地址",
                    false,
                ));
                if ok && !report.version.is_empty() && value["version"] != report.version {
                    report.checks.push(check(
                        "version-match",
                        "运行版本一致性",
                        false,
                        &format!(
                            "二进制版本 {} 与公开接口版本 {} 不同",
                            report.version,
                            value["version"].as_str().unwrap_or("未知")
                        ),
                        "重启 Agent 使新二进制生效",
                        true,
                    ));
                }
            }
            Err(e) => report.checks.push(check(
                "health",
                "公开健康接口",
                false,
                &e.to_string(),
                "检查 Agent、端口、防火墙和公开地址。SSH 连接与 Agent 健康是独立检查",
                false,
            )),
        }
        report.healthy = !report.checks.iter().any(|c| c.status == CheckStatus::Fail);
        report.checked_at = iso_now();
        Ok(report)
    }
    async fn repair(&self, node: &Node, report: &DiagnosticReport) -> Result<()> {
        let ssh = self.open(node).await?;
        let outcome = ssh.repair_runtime(report).await;
        ssh.finish(outcome).await
    }
    async fn accept(&self, node: &Node, expected: &str) -> Result<()> {
        self.accept_agent(&self.target(node).await?, expected)
            .await?;
        Ok(())
    }
    async fn begin_migration(&self, node: &Node, user: &str) -> Result<Box<dyn ServiceMigration>> {
        ensure!(valid_runtime_user(user), "请指定已存在的非 root 运行用户");
        let ssh = self.open(node).await?;
        let setup = Migration::prepare(self, &ssh, user).await;
        let plan = match setup {
            Ok(plan) => plan,
            Err(e) => return ssh.finish(Err(e)).await,
        };
        let result = plan.stage(&ssh).await;
        if let Err(error) = ssh.finish(result).await {
            let details = plan.diagnostics().await;
            if let Err(restore) = plan.rollback().await {
                bail!("{error}\n{details}；回滚失败：{restore}");
            }
            bail!("{error}\n{details}");
        }
        Ok(Box::new(plan))
    }
}

const CANDIDATE: &str = "/run/systemd/system/miobridge-agent-candidate.service";
struct Migration {
    remote: Remote,
    node: Node,
    runtime: Runtime,
    original: Runtime,
    version: String,
    enabled: bool,
    active: bool,
}

fn probe(port: u16) -> String {
    format!(
        "for attempt in $(seq 1 20); do if curl --max-time 2 -fsS http://127.0.0.1:{port}/health; then exit 0; fi; sleep 0.25; done; exit 1"
    )
}
fn validate_health(response: &str, version: &str) -> Result<()> {
    let data: Value = serde_json::from_str(response).context("Agent 服务健康响应无效")?;
    ensure!(
        data["status"] == "healthy" && data["version"] == version,
        "Agent 服务健康状态或版本验收失败"
    );
    Ok(())
}
impl Migration {
    async fn prepare(remote: &Remote, ssh: &Connection, user: &str) -> Result<Self> {
        let original = ssh.runtime().await?;
        ensure!(!original.managed, "节点已经使用系统级服务");
        let privilege = ssh.root("id -u").await?;
        ensure!(
            privilege.code == 0 && privilege.stdout.trim() == "0",
            "迁移需要 root 或可用的 sudo 提权。{}",
            ssh.target.clean(&privilege.stderr)
        );
        let entry = ssh.admin(&format!("getent passwd {}", quote(user))).await?;
        let fields = entry.trim().split(':').collect::<Vec<_>>();
        ensure!(
            fields.first() == Some(&user)
                && fields
                    .get(2)
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_some_and(|uid| uid > 0),
            "运行用户不存在或属于 UID 0，请先创建非特权用户"
        );
        let mut runtime =
            Runtime::system(user, fields.get(5).context("无效的运行用户 home 路径")?)?;
        runtime.source_user = Some(original.user.clone());
        runtime.source_home = Some(original.home.clone());
        ssh.admin(&format!(
            "test ! -e {UNIT} && test ! -e {RECEIPT} && test ! -e {} && test ! -e {} && test ! -e {} && test ! -e {CANDIDATE} && command -v ss >/dev/null && command -v curl >/dev/null && command -v runuser >/dev/null",
            quote(&runtime.config_path),
            quote(&format!("{}.candidate", runtime.config_path)),
            quote(&runtime.binary_path)
        ))
        .await?;
        ssh.admin("if systemctl cat miobridge-agent.service >/dev/null 2>&1; then echo '已存在系统级 Agent 服务，迁移未修改服务' >&2; exit 1; fi").await?;
        let state = ssh
            .required(&user_systemctl(
                "show miobridge-agent.service --property=UnitFileState,ActiveState",
            ))
            .await?;
        let version = ssh
            .required(&format!("{} --version", quote(&original.binary_path)))
            .await?
            .trim()
            .to_owned();
        ensure!(!version.is_empty(), "Agent 二进制版本缺失，请先升级 Agent");
        Ok(Self {
            remote: remote.clone(),
            node: ssh.target.node.clone(),
            runtime,
            original,
            version,
            enabled: property(&state, "UnitFileState") == Some("enabled"),
            active: property(&state, "ActiveState") == Some("active"),
        })
    }
    async fn stage(&self, ssh: &Connection) -> Result<()> {
        let rt = &self.runtime;
        let script = format!(
            r#"set -eu
mkdir -p /etc/miobridge-agent /run/systemd/system
runuser -u {user} -- mkdir -p {home}/.config/miobridge/bin {home}/.config/miobridge/agent
install -m 755 {previous_bin} {bin}
install -m 600 -o {user} {previous_config} {config}
port=0
for candidate in $(seq 49152 49252); do
  if [ "$candidate" != {port} ] && [ -z "$(ss -ltnH "sport = :$candidate")" ]; then port=$candidate; break; fi
done
[ "$port" -ne 0 ] || {{ echo "候选端口冲突：没有可用临时端口" >&2; exit 1; }}
umask 077
sed "s/^port:.*/port: $port/" {config} > {config}.candidate
grep -qx "port: $port" {config}.candidate
chown {user} {config}.candidate
chmod 600 {config}.candidate
printf %s {unit} | base64 -d > {CANDIDATE}
chmod 644 {CANDIDATE}
systemctl daemon-reload
systemctl start miobridge-agent-candidate.service
printf %s "$port""#,
            user = quote(&rt.user),
            home = quote(&rt.home),
            previous_bin = quote(&self.original.binary_path),
            bin = quote(&rt.binary_path),
            config = quote(&rt.config_path),
            previous_config = quote(&self.original.config_path),
            port = self.node.port,
            unit = encoded(&rt.unit(true))
        );
        let port = ssh
            .admin(&script)
            .await?
            .trim()
            .parse::<u16>()
            .context("候选服务未返回有效临时端口")?;
        ensure!(
            (49152..=49252).contains(&port) && port != self.node.port,
            "候选服务未返回有效临时端口"
        );
        validate_health(&ssh.admin(&probe(port)).await?, &self.version)?;
        ssh.admin(&format!(r#"ss -ltnH 'sport = :{port}' | awk '$4 == "127.0.0.1:{port}" {{ found=1 }} END {{ exit !found }}' || {{ echo '候选 Agent 未绑定回环地址，请先升级 Agent 后重试迁移' >&2; exit 1; }}"#))
            .await?;
        ssh.admin("systemctl stop miobridge-agent-candidate.service")
            .await?;
        ssh.required(&user_systemctl("stop miobridge-agent.service"))
            .await?;
        ssh.admin(&format!(
            r#"set -eu
[ -z "$(ss -ltnH 'sport = :{port}')" ] || {{ echo 'Agent 端口冲突：原端口仍被其他进程占用' >&2; exit 1; }}
printf %s {unit} | base64 -d > {UNIT}
printf %s {receipt} | base64 -d > {RECEIPT}
chmod 644 {UNIT} {RECEIPT}
systemctl daemon-reload
systemctl enable miobridge-agent.service
systemctl start miobridge-agent.service"#,
            port = self.node.port,
            unit = encoded(&rt.unit(false)),
            receipt = encoded(&serde_json::to_string(&rt)?)
        ))
        .await?;
        Ok(())
    }
    async fn diagnostics(&self) -> String {
        let result: Result<String> = async {
            let ssh = self.remote.open(&self.node).await?;
            let logs = ssh.admin("journalctl -u miobridge-agent-candidate.service -u miobridge-agent.service --no-pager -n 30").await;
            let logs = logs.map(|s| ssh.target.clean(&s));
            ssh.finish(logs).await
        }
        .await;
        let text = result.unwrap_or_else(|e| format!("日志读取失败：{e}"));
        text.chars()
            .skip(text.chars().count().saturating_sub(4000))
            .collect()
    }
}
#[async_trait]
impl ServiceMigration for Migration {
    async fn commit(&self) -> Result<()> {
        let ssh = self.remote.open(&self.node).await?;
        let result = async {
            ssh.required(&user_systemctl("disable miobridge-agent.service"))
                .await?;
            ssh.admin(&format!(
                "rm -f {CANDIDATE} {} && systemctl daemon-reload",
                quote(&format!("{}.candidate", self.runtime.config_path))
            ))
            .await?;
            Ok(())
        }
        .await;
        ssh.finish(result).await?;
        self.remote
            .core
            .repository
            .update(&self.node.id, |node| {
                ensure!(
                    node.host == self.node.host && node.port == self.node.port,
                    "节点在迁移期间已变更"
                );
                node.agent["deployed"] = true.into();
                node.agent["status"] = "running".into();
                node.agent["version"] = self.version.clone().into();
                node.agent["serviceMode"] = "system".into();
                node.agent["runtimeUser"] = self.runtime.user.clone().into();
                if node.agent.get("lastDeploy").is_none() {
                    node.agent["lastDeploy"] = "".into();
                }
                Ok(())
            })
            .await?;
        self.remote
            .core
            .aggregation
            .invalidate(Some(&self.node.id))
            .await;
        Ok(())
    }
    async fn rollback(&self) -> Result<()> {
        let ssh = self.remote.open(&self.node).await?;
        let result = async {
            let cmd = format!(
                r#"set -e
if test -f {UNIT}; then
  systemctl stop miobridge-agent.service
  if systemctl is-active --quiet miobridge-agent.service; then echo "系统级 Agent 未停止，保留迁移文件以便诊断" >&2; exit 1; fi
  systemctl disable miobridge-agent.service
fi
if test -f {CANDIDATE}; then
  systemctl stop miobridge-agent-candidate.service
  if systemctl is-active --quiet miobridge-agent-candidate.service; then echo "候选 Agent 未停止，保留迁移文件以便诊断" >&2; exit 1; fi
fi
rm -f {UNIT} {RECEIPT} {CANDIDATE}
systemctl daemon-reload
rm -f {config} {config}.candidate {binary}"#,
                config = quote(&self.runtime.config_path),
                binary = quote(&self.runtime.binary_path)
            );
            ssh.admin(&cmd).await?;
            let restore = if self.enabled { "enable" } else { "disable" };
            let operation = if self.active { "start" } else { "stop" };
            ssh.required(&format!("{} && {}", user_systemctl(&format!("{restore} miobridge-agent.service")), user_systemctl(&format!("{operation} miobridge-agent.service")))).await?;
            if self.active {
                let check = user_systemctl("is-active --quiet miobridge-agent.service");
                ssh.required(&check).await?;
                validate_health(&ssh.required(&probe(self.node.port)).await?, &self.version)?;
                ssh.required(&check).await?;
            }
            Ok(())
        }
        .await;
        ssh.finish(result).await
    }
}
