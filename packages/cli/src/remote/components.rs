use super::{Connection, Remote, quote};
use crate::platform::{MIHOMO_VERSION, mihomo_artifact};
use anyhow::{Result, bail, ensure};
use miobridge_protocol::KERNELS;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

const MIHOMO: &str = "$HOME/.config/miobridge/bin/mihomo";
pub fn component(input: &str) -> Result<&str> {
    ensure!(
        matches!(input, "agent" | "mihomo") || KERNELS.contains(&input),
        "不支持的部署内容: {input}"
    );
    Ok(input)
}
pub fn operation(input: &str) -> Result<&str> {
    ensure!(
        matches!(
            input,
            "install" | "upgrade" | "repair" | "reinstall" | "uninstall"
        ),
        "不支持的部署操作: {input}"
    );
    Ok(input)
}
pub fn kernel(kind: &str) -> Result<&str> {
    ensure!(KERNELS.contains(&kind), "不支持的内核类型: {kind}");
    Ok(kind)
}
fn wrapper(kind: &str) -> Result<String> {
    Ok(quote(&format!("/usr/local/bin/{}", kernel(kind)?)))
}
fn install_command(kind: &str) -> Result<String> {
    let repo = match kind {
        "xray" => "233boy/Xray/main",
        "v2ray" => "233boy/v2ray/master",
        "sing-box" => "233boy/sing-box/main",
        _ => bail!("不支持的内核类型: {kind}"),
    };
    Ok(format!(
        r#"set -e
workdir=$(mktemp -d /tmp/miobridge-{kind}-install.XXXXXX)
trap 'rm -rf "$workdir"' EXIT
url='https://raw.githubusercontent.com/{repo}/install.sh'
if command -v curl >/dev/null 2>&1; then
  curl -fsSL --retry 3 "$url" -o "$workdir/install.sh"
elif command -v wget >/dev/null 2>&1; then
  wget -qO "$workdir/install.sh" "$url"
else echo "缺少 curl 或 wget" >&2; exit 127; fi
test -s "$workdir/install.sh"
bash "$workdir/install.sh""#
    ))
}
fn kernel_command(kind: &str, action: &str, preserve_config: bool) -> Result<String> {
    let cmd = wrapper(kind)?;
    let uninstall = format!("printf 'y\\n1\\n' | {cmd} uninstall");
    match action {
        "install" => install_command(kind),
        "start" | "stop" | "restart" => Ok(format!("{cmd} {action}")),
        "upgrade" => Ok(format!("set -e\n{cmd} update core\n{cmd} update.sh")),
        "repair" => Ok(format!(
            "set -e\n{cmd} fix-all\n{cmd} restart\nsystemctl is-active --quiet {}",
            quote(kind)
        )),
        "reinstall" | "uninstall" => {
            let install = if action == "reinstall" {
                format!("\n({})", install_command(kind)?)
            } else {
                String::new()
            };
            if !preserve_config {
                return Ok(format!("set -e\n{uninstall}{install}"));
            }
            let restart = if action == "reinstall" {
                format!("{cmd} restart")
            } else {
                String::new()
            };
            Ok(format!(
                r#"set -e
backup=$(mktemp -d /tmp/miobridge-{kind}-config.XXXXXX)
restore_config() {{
  mkdir -p /etc/{kind}
  if [ -f "$backup/config.json" ]; then cp -a "$backup/config.json" /etc/{kind}/config.json; fi
  if [ -d "$backup/conf" ]; then rm -rf /etc/{kind}/conf; cp -a "$backup/conf" /etc/{kind}/conf; fi
}}
finish() {{
  status=$?
  if [ "$status" -ne 0 ]; then restore_config || exit "$status"; fi
  rm -rf "$backup"
  exit "$status"
}}
if [ -f /etc/{kind}/config.json ]; then cp -a /etc/{kind}/config.json "$backup/config.json"; fi
if [ -d /etc/{kind}/conf ]; then cp -a /etc/{kind}/conf "$backup/conf"; fi
trap finish EXIT
{uninstall}{install}
restore_config
{restart}
trap - EXIT
rm -rf "$backup""#
            ))
        }
        _ => bail!("不支持的核心维护操作: {action}"),
    }
}
fn mihomo_script(machine: &str) -> Result<String> {
    let artifact = mihomo_artifact(machine)?;
    let script = format!(
        r#"set -eu
workdir=$(mktemp -d /tmp/miobridge-mihomo-install.XXXXXX)
trap 'rm -rf "$workdir"' EXIT
command -v sha256sum >/dev/null && command -v gzip >/dev/null
if command -v curl >/dev/null; then
  curl -fsSL --retry 3 "$URL" -o "$workdir/mihomo.gz"
elif command -v wget >/dev/null; then
  wget -qO "$workdir/mihomo.gz" "$URL"
else exit 127; fi
printf "%s  %s\n" "$SHA256" "$workdir/mihomo.gz" | sha256sum -c -
gzip -dc "$workdir/mihomo.gz" > "$workdir/mihomo"
chmod 755 "$workdir/mihomo"
"$workdir/mihomo" -v | grep -F {version} >/dev/null
mkdir -p "$HOME/.config/miobridge/bin"
tmp=$(mktemp "$HOME/.config/miobridge/bin/.mihomo.XXXXXX")
trap 'rm -rf "$workdir"; rm -f "$tmp"' EXIT
install -m 755 "$workdir/mihomo" "$tmp"
mv -f "$tmp" "{MIHOMO}""#,
        version = quote(MIHOMO_VERSION.trim_start_matches('v'))
    );
    Ok(format!(
        "URL={} SHA256={} bash -c {}",
        quote(&artifact.url),
        quote(artifact.sha256),
        quote(&script)
    ))
}

impl Connection {
    pub async fn detect_kernel(&self, kind: &str) -> Result<Value> {
        static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
        let cmd = wrapper(kind)?;
        let probe = format!(
            "test -x {cmd} && {cmd} help 2>&1 | grep -F 'url [name]' >/dev/null && {cmd} version 2>&1"
        );
        let mut result = json!({"type":kind,"installed":false,"defaultConfigPath":format!("/etc/{kind}/config.json")});
        match self.exec(&probe).await {
            Ok(out) => {
                let text = if out.stdout.trim().is_empty() {
                    &out.stderr
                } else {
                    &out.stdout
                };
                let text = COLOR.replace_all(text, "");
                if out.code == 0 {
                    result["installed"] = true.into();
                    result["binaryPath"] = format!("/usr/local/bin/{kind}").into();
                    if let Some(version) = text.trim().lines().next() {
                        result["version"] = self.target.clean(version).into();
                    }
                } else {
                    result["error"] = if text.trim().is_empty() {
                        format!("未找到兼容的 233boy {kind} 管理脚本: /usr/local/bin/{kind}")
                    } else {
                        self.target.clean(text.trim())
                    }
                    .into();
                }
            }
            Err(e) => result["error"] = self.target.clean(&e.to_string()).into(),
        }
        Ok(result)
    }
    pub async fn detect_mihomo(&self) -> Value {
        let probe = r#"for candidate in "$HOME/.config/miobridge/bin/mihomo" "$HOME/.local/bin/mihomo" /usr/local/bin/mihomo; do if [ -x "$candidate" ]; then printf "%s\n" "$candidate"; "$candidate" -v 2>&1; exit $?; fi; done; exit 127"#;
        let mut result = json!({"installed":false,"path":MIHOMO});
        match self.exec(probe).await {
            Ok(out) if out.code == 0 => {
                let mut lines = out.stdout.lines().map(str::trim).filter(|s| !s.is_empty());
                result["installed"] = true.into();
                result["path"] = lines.next().unwrap_or(MIHOMO).into();
                if let Some(v) = lines.next() {
                    result["version"] = self.target.clean(v).into();
                }
            }
            Ok(out) if !out.message().is_empty() => {
                result["error"] = self.target.clean(out.message()).into()
            }
            Err(e) => result["error"] = self.target.clean(&e.to_string()).into(),
            _ => (),
        }
        result
    }
    async fn mihomo(&self, action: &str) -> Result<Value> {
        match action {
            "uninstall" => {
                let before = self.detect_mihomo().await;
                if before["installed"] == true && before["path"] == "/usr/local/bin/mihomo" {
                    self.admin("rm -f /usr/local/bin/mihomo").await?;
                } else {
                    self.required(&format!("rm -f \"{MIHOMO}\" \"$HOME/.local/bin/mihomo\""))
                        .await?;
                }
            }
            "detect" => (),
            "install" | "reinstall" | "upgrade" | "repair" => {
                let arch = self.required("uname -m").await?;
                self.required(&mihomo_script(&arch)?).await?;
            }
            _ => bail!("不支持的 mihomo 操作: {action}"),
        }
        Ok(self.detect_mihomo().await)
    }
    async fn kernel(&self, kind: &str, action: &str, options: &Value) -> Result<Value> {
        if action == "detect" {
            return self.detect_kernel(kind).await;
        }
        if matches!(action, "install" | "upgrade" | "repair")
            && self.detect_kernel(kind).await?["installed"] != true
        {
            let installed = self.fallback(&install_command(kind)?).await?;
            if installed.code != 0
                && ![
                    "installed",
                    "success",
                    "生成配置文件",
                    "链接 (URL)",
                    "使用协议",
                ]
                .iter()
                .any(|marker| installed.stdout.contains(marker))
            {
                installed.require(&self.target)?;
            }
            ensure!(
                self.detect_kernel(kind).await?["installed"] == true,
                "{kind} 安装后检测失败"
            );
        }
        if action != "install" {
            let cmd = kernel_command(kind, action, options["preserveConfig"] == true)?;
            self.fallback(&cmd).await?.require(&self.target)?;
        }
        if matches!(action, "start" | "stop" | "restart") {
            return Ok(
                json!({"nodeId":self.target.node.id,"kernelType":kind,"status":if action=="stop"{"stopped"}else{"running"}}),
            );
        }
        self.detect_kernel(kind).await
    }
}

impl Remote {
    pub async fn detect(&self, body: &Value) -> Result<Value> {
        let target = self.resolve(body).await?;
        let ssh = self.connect(target).await?;
        let all =
            futures_util::future::try_join_all(KERNELS.map(|kind| ssh.detect_kernel(kind))).await;
        Ok(json!(ssh.finish(all).await?))
    }
    pub async fn component_action(
        &self,
        id: &str,
        kind: &str,
        action: &str,
        options: &Value,
    ) -> Result<Value> {
        let _guard = if action != "detect" {
            Some(self.locks.acquire(id).await?)
        } else {
            None
        };
        self.component_locked(id, kind, action, options).await
    }
    pub(crate) async fn component_locked(
        &self,
        id: &str,
        kind: &str,
        action: &str,
        options: &Value,
    ) -> Result<Value> {
        component(kind)?;
        let node = self.core.repository.find(id).await?;
        if kind == "agent" {
            self.agent_action_locked(&node, action, options).await?;
            return Ok(
                json!({"nodeId":id,"status":self.core.repository.find(id).await?.agent["status"]}),
            );
        }
        let ssh = self.open(&node).await?;
        let result = if kind == "mihomo" {
            ssh.mihomo(action).await
        } else {
            ssh.kernel(kind, action, options).await
        };
        let verified = ssh.finish(result).await?;
        if action != "detect" {
            self.core.aggregation.invalidate(Some(id)).await;
        }
        Ok(verified)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validated_commands_cover_each_kernel_and_preserve_configs_when_requested() {
        for kind in KERNELS {
            let raw = kernel_command(kind, "install", true).unwrap();
            assert!(raw.contains("raw.githubusercontent.com/233boy"));
            assert!(raw.contains(if kind == "v2ray" {
                "/master/install.sh"
            } else {
                "/main/install.sh"
            }));
            for op in ["uninstall", "reinstall"] {
                let cmd = kernel_command(kind, op, true).unwrap();
                assert!(
                    cmd.contains("trap finish EXIT")
                        && cmd.contains("config.json")
                        && cmd.contains("/conf")
                );
                assert_eq!(cmd.contains(" restart"), op == "reinstall");
                assert!(
                    !kernel_command(kind, op, false)
                        .unwrap()
                        .contains("restore_config")
                );
            }
            for op in [
                "install",
                "upgrade",
                "repair",
                "uninstall",
                "reinstall",
                "start",
                "stop",
                "restart",
            ] {
                let cmd = kernel_command(kind, op, true).unwrap();
                assert!(
                    std::process::Command::new("bash")
                        .args(["-n", "-c", &cmd])
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
        assert!(kernel_command("xray;echo", "stop", false).is_err());
        assert!(kernel_command("xray", "custom", false).is_err());
    }
    #[test]
    fn mihomo_is_version_pinned_for_cross_host_installation() {
        for architecture in ["aarch64", "x86_64"] {
            let cmd = mihomo_script(architecture).unwrap();
            assert!(cmd.contains(MIHOMO_VERSION) && cmd.contains("sha256sum -c"));
            assert!(cmd.contains("mv -f"));
        }
        assert!(mihomo_script("i686").is_err());
    }
}
