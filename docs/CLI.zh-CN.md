# Linux CLI 与仪表盘运维

`miobridge` 是独立 Linux x64/arm64 命令。`update` 和 `status` 直接使用
`@miobridge/core`，不需要仪表盘 provider。

它与 Vercel 托管的生产仪表盘分离；Vercel 部署见
[DEPLOYMENT.md](./DEPLOYMENT.md)。

## 安装与升级

服务器端唯一的 shell 入口是首次引导安装器：

```bash
curl -fsSL https://raw.githubusercontent.com/imal1/MioBridge/main/scripts/install.sh | bash
miobridge --version
miobridge auth init
miobridge dashboard url
```

使用运行 Dashboard 的系统用户执行 `auth init`，按提示输入管理员用户名和密码，然后通过 HTTPS 打开控制台登录。如需恢复访问，在同一系统用户下运行 `miobridge auth reset-password`，输入用户名和新密码。旧密码和已有浏览器会话随即失效。

安装器把 `x86_64`/`amd64` 映射到 `linux-x64`，把 `aarch64`/`arm64` 映射到
`linux-arm64`；从同一 GitHub Release 下载版本化压缩包和 `SHA256SUMS`，校验
SHA-256 后原子安装 `~/.local/bin/miobridge` 与
`~/.config/miobridge/dist/dashboard` 下的静态仪表盘，再执行
`miobridge setup --yes --local-node` 安装固定版本的运行依赖、保存本机节点档案，
并安装同版本的用户态 Agent。Agent 只监听已经安装且配置可读的协议内核，部署
Agent 不会顺带安装 sing-box、Xray 或 V2Ray。传入 `--no-local-node` 可跳过本机
节点与 Agent。需要 `curl` 或 `wget`、
`tar` 以及 `sha256sum`（或 `shasum`）；不需要 Git、Node.js、Bun 或源码仓库。

镜像、隔离网络或非默认安装目录：

```bash
sh install.sh --version 1.0.0 \
  --base-url https://mirror.example/miobridge/v1.0.0 \
  --install-dir "$HOME/.local/bin"
```

下载、校验、解压或最终替换失败时，会恢复上一版 CLI 与仪表盘。首次安装后
直接通过二进制同时升级两者：

```bash
miobridge upgrade
```

只有令牌的旧安装升级后运行 `miobridge auth init`。已有 Bearer 客户端和 `/clash.yaml` 订阅链接可以继续使用。使用旧文本订阅的客户端需要重新导入 `miobridge subscription url` 打印的地址。仍有 Nginx Basic Auth 的站点先保留旧认证，验证应用登录、管理接口和 HTTPS，再切换站点配置。[切换与回退步骤](DEPLOYMENT.md#从旧-nginx-basic-auth-升级)

## 无头命令与保留数据

```bash
miobridge status --json
miobridge update
miobridge setup                              # 交互式选择本机节点
miobridge setup --yes --local-node           # 非交互式保存本机节点档案
miobridge nodes configure --no-local-node    # 移除本机节点档案
```

首次安装默认把当前服务器配置为本机节点。可以在安装时使用
`install.sh --no-local-node` 跳过，也可以随时重新配置：

```bash
miobridge nodes configure                 # 交互选择
miobridge nodes configure --local-node    # 启用本机节点
miobridge nodes configure --no-local-node # 仅保留子节点
```

启用后会在 `~/.config/miobridge/nodes.yaml` 写入一个名为「本机节点」的普通节点
档案（host 为 `127.0.0.1`）。它和手动添加的节点完全一样：出现在 Dashboard 节点
列表中，走相同的 Agent 部署与监控流程；唯一的区别是安装时默认创建。

运行时配置、生成产物、备份、日志和托管工具位于
`~/.config/miobridge`（或 `MIOBRIDGE_CONFIG_DIR`）。`status --json` 只输出一个
JSON 对象。即使 provider 目录不存在，`update` 和 `status` 仍可运行。

仅删除 CLI 二进制：

```bash
miobridge uninstall
```

此操作保留 `~/.config/miobridge`，包括 `config.yaml`、数据、订阅产物、日志与
备份。

如需同时删除 CLI 和整个 MioBridge 运行目录（配置、生成数据、仪表盘及托管依赖）：

```bash
miobridge uninstall --purge
```

## 托管依赖

`miobridge setup` 会将每个工具标记为 `configured`、`managed`、`PATH` 或
`missing`。每次托管下载前都会询问；拒绝不会写入文件。

| 工具 | 必需 | 用途 | 托管位置/来源 |
| --- | --- | --- | --- |
| mihomo | 是 | 生成 Clash 输出 | `~/.config/miobridge/bin`；固定 MetaCubeX GitHub Release |
| sing-box | 否 | 可选本地来源提取 | 已配置路径或 `PATH` |

准确版本、URL 与 SHA-256 在受审查源码
[`packages/cli/src/setup/catalog.ts`](../packages/cli/src/setup/catalog.ts) 中。
Setup 错误会隐藏凭据和查询参数中的密钥。

明确触发协议内核安装时，MioBridge 始终直接执行对应的 233boy 上游
`install.sh`；维护操作始终直接调用已经安装的 `/usr/local/bin/<内核>` wrapper。
上游安装器或 wrapper 明确报告权限不足或需要 root 时，MioBridge 会对同一命令
自动提权重试；协议内核不提供另一套 rootless 安装布局。

远端 Agent 也遵循同一分层：CLI 选择同版本的 x64/arm64 压缩 Agent 制品，
校验 `SHA256SUMS` 后安装到 SSH 用户目录并由 `systemctl --user` 管理。该流程
不需要 sudo，不安装 Bun、不编译源码，也不安装任何协议内核。

子节点也可以从部署中心下载 `agent.yaml`，再使用同一个 Release 内的独立安装器：

```bash
scp agent.yaml child:/tmp/miobridge-agent.yaml
curl -fsSL https://github.com/imal1/miobridge/releases/latest/download/install-agent.sh \
  -o /tmp/install-agent.sh
sh /tmp/install-agent.sh --config /tmp/miobridge-agent.yaml
```

该脚本只管理 `~/.local/bin/miobridge-agent`、
`~/.config/miobridge-agent/agent.yaml` 和用户级 systemd unit。它会依次校验 checksum、
执行 `--version`、执行 `--check-config`、原子替换文件、重启服务并检查本机
`/health`；启动或健康检查失败会恢复原二进制、配置与 unit。它不安装主 CLI、
Dashboard、Bun、mihomo 或任何协议核心。镜像与独立参数模式见
[DEPLOYMENT.md](./DEPLOYMENT.md)。

## Dashboard provider 与 systemd 用户服务

Release 压缩包已包含仪表盘，由 `install.sh` 安装、`miobridge upgrade`
更新。

版本化 `provider.json` 声明静态产物目录与 SPA fallback。CLI 处理 `/api`、`/health` 和订阅地址 `/clash.yaml`。即使磁盘上仍有旧文件，`/subscription.txt` 和 `/raw.txt` 也返回 404。

持久 Linux 服务模式：

```bash
miobridge dashboard start
miobridge dashboard status --json
miobridge dashboard stop
```

`start` 会写入 `~/.config/systemd/user/miobridge-dashboard.service`，再通过
`systemctl --user` 启动，并等待 `/health` 可用后才报告成功；失败状态会先
`reset-failed` 再重试。它会先询问是否启用 systemd linger；要在登出后继续运行
必须启用。非交互会话会提示手动执行：

```bash
sudo loginctl enable-linger "$USER"
```

没有 root system unit 或 PID 文件回退。CLI 会拒绝被占用的仪表盘端口。
`miobridge uninstall` 会停用并删除该 user unit，再执行 `daemon-reload`，不会
遗留指向已删除 CLI 的服务。排查日志：

```bash
journalctl --user -u miobridge-dashboard.service -f
```

## 故障排查

- `checksum verification failed`：不要使用被修改的压缩包重试；从同一可信
  Release 或镜像取得匹配的压缩包与 `SHA256SUMS`。
- `Dashboard provider is not installed`：运行 `miobridge upgrade`、重新安装对应
  release；无头 `status` 和 `update` 不受影响。
- `systemd user manager is unavailable`：改用 foreground，或使用带可用 user
  systemd manager 的 Linux。容器和非 systemd 系统不支持 daemon 模式。
- 登出后仪表盘退出：启用 linger，重新执行 `miobridge dashboard start`，再查看
  user journal。
- 端口占用或 provider 崩溃：先处理冲突，再使用 `dashboard status` 输出的 journal
  命令。

## Administration and distribution / 管理与分发

```sh
miobridge nodes list --json
miobridge dashboard restart
miobridge dashboard url
miobridge auth show
miobridge auth rotate
miobridge auth rotate --subscription
miobridge subscription url --qr
miobridge doctor
```

`nodes diagnose` and `nodes repair` accept a full ID, a unique ID prefix or a unique server name.
`LANG=zh_CN.UTF-8 miobridge --help` displays Chinese help; `LC_ALL` takes precedence.
浏览器向 `POST /api/auth/login` 提交包含 `username` 和 `password` 的 JSON。登录后会话有效期为 24 小时，Cookie 带 HttpOnly、SameSite=Strict，在 HTTPS 下带 Secure。自动化仍可用 `Authorization: Bearer <管理员令牌>`，或向同一登录端点提交 `{"token":"<管理员令牌>"}`。`miobridge auth show` 的输出含私密令牌。轮换管理员令牌会使已有浏览器会话失效，轮换订阅令牌后需更新客户端地址。
