use super::{Remote, Target, component, user_systemctl};
use anyhow::Result;
use miobridge_protocol::KERNELS;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    net::{TcpStream, lookup_host},
    time::timeout,
};

pub(super) async fn network(target: &Target) -> [(bool, String); 2] {
    if target.local {
        return [(true, "本机直接执行".into()), (true, "无需 SSH".into())];
    }
    let host = target.node.host.trim_matches(['[', ']']);
    let deadline = Duration::from_secs(5);
    let lookup = timeout(deadline, lookup_host((host, target.port))).await;
    let skipped = |msg: String| [(false, msg), (false, "未执行：DNS 失败".into())];
    let address = match lookup {
        Ok(Ok(mut iter)) => match iter.next() {
            Some(address) => address,
            None => return skipped("解析结果为空".into()),
        },
        Ok(Err(e)) => return skipped(e.to_string()),
        Err(_) => return skipped("解析超时".into()),
    };
    let dns = if host == address.ip().to_string() {
        format!("{host}（IP 地址）")
    } else {
        format!("{host} → {}", address.ip())
    };
    let tcp = match timeout(deadline, TcpStream::connect(address)).await {
        Ok(Ok(_)) => (true, format!("{address} 可达")),
        Ok(Err(e)) => (false, e.to_string()),
        Err(_) => (false, format!("连接 {address} 超时")),
    };
    [(true, dns), tcp]
}

fn check(key: &str, label: &str, ok: bool, detail: &str) -> Value {
    json!({"key":key,"label":label,"ok":ok,"detail":detail})
}
impl Remote {
    pub async fn preflight(&self, body: &Value) -> Result<Value> {
        let kind = component(body["component"].as_str().unwrap_or("agent"))?;
        let target = self.resolve(body).await?;
        let [(dns, dns_msg), (tcp, tcp_msg)] = self.transport.network(&target).await;
        let mut checks = vec![
            check("dns", "DNS 解析", dns, &dns_msg),
            check("tcp", "TCP 连接", tcp, &tcp_msg),
        ];
        if !dns || !tcp {
            for (key, label) in [
                ("ssh", "SSH 认证"),
                ("system", "Linux 系统"),
                ("architecture", "CPU 架构"),
                ("disk", "磁盘空间"),
                ("systemd", "systemd"),
                ("download", "下载工具"),
                ("privilege", "管理员权限"),
            ] {
                checks.push(check(key, label, false, "网络预检未通过，未执行"));
            }
            return Ok(json!({"hostKey":target.host_key,"architecture":"","checks":checks}));
        }
        let ssh = self.connect(target).await?;
        let result = async {
            // Independent checks share a single authenticated connection.
            // Their result order is stable even when channels finish out of order.
            let systemd = async {
                match kind {
                    "agent" => ssh.exec(&user_systemctl("show-environment")).await,
                    "mihomo" => Ok(super::Output::default()),
                    _ => ssh.exec("command -v systemctl").await,
                }
            };
            let (os, arch, disk, systemd, download) = tokio::try_join!(
                ssh.exec("uname -s"),
                ssh.exec("uname -m"),
                ssh.exec("df -Pk / | awk 'NR==2 {print $4}'"),
                systemd,
                ssh.exec("command -v curl || command -v wget")
            )?;
            let machine = arch.stdout.trim();
            let free = disk.stdout.trim().parse::<u64>().ok();
            let local = ssh.target.local;
            checks.push(check(
                "ssh",
                if local { "本机执行" } else { "SSH 认证" },
                true,
                if local {
                    "直接调用本机命令"
                } else {
                    "连接与认证成功"
                },
            ));
            checks.push(check(
                "system",
                "Linux 系统",
                os.code == 0 && os.stdout.trim() == "Linux",
                &ssh.target.clean(os.message()),
            ));
            checks.push(check(
                "architecture",
                "CPU 架构",
                arch.code == 0 && matches!(machine, "x86_64" | "amd64" | "aarch64" | "arm64"),
                &ssh.target.clean(arch.message()),
            ));
            let space = free
                .map(|n| format!("{:.0} MiB 可用", n as f64 / 1024.))
                .unwrap_or_else(|| "无法读取".into());
            checks.push(check(
                "disk",
                "磁盘空间",
                disk.code == 0 && free.is_some_and(|n| n >= 200 * 1024),
                &space,
            ));
            let manager = match kind {
                "mihomo" => "mihomo 用户态安装不需要 systemd",
                "agent" if systemd.code == 0 => "systemctl --user 可用",
                _ if systemd.message().is_empty() => "未找到",
                _ => systemd.message(),
            };
            checks.push(check(
                "systemd",
                if kind == "agent" {
                    "用户级 systemd"
                } else {
                    "systemd"
                },
                systemd.code == 0,
                &ssh.target.clean(manager),
            ));
            let tool = match download.stdout.trim() {
                "" => "未找到 curl/wget".into(),
                path => ssh.target.clean(path),
            };
            checks.push(check("download", "下载工具", download.code == 0, &tool));
            let policy = if KERNELS.contains(&kind) {
                "优先直接执行 233boy 脚本，仅在明确权限不足时自动提权"
            } else {
                "此组件使用用户态部署，无需 sudo"
            };
            checks.push(check("privilege", "执行权限", true, policy));
            Ok(json!({
                "hostKey": ssh.target.host_key,
                "architecture": ssh.target.clean(machine),
                "checks": checks
            }))
        }
        .await;
        ssh.finish(result).await
    }
}
