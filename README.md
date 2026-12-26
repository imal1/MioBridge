# MioBridge

MioBridge 把自有服务器和外部订阅源的代理节点汇总成一份 Clash/mihomo 订阅。主控用 Linux CLI 提供控制台、API 和订阅地址。项目中的主控、本机节点、子节点和 Agent 共用[领域术语表](GLOSSARY.md)。

## 安装并导入第一份订阅

1. 在 Linux x64 或 arm64 主控上运行安装器。它校验发布文件，安装 CLI 和静态控制台，默认将主机登记为本机节点并安装 Agent。只汇总远端来源时，可给安装器加 `--no-local-node`。

   ```sh
   curl -fsSL https://github.com/imal1/MioBridge/releases/latest/download/install.sh -o install.sh
   sh install.sh
   miobridge auth init
   miobridge dashboard url
   ```

2. 用运行控制台的系统用户初始化管理员账号后，通过 HTTPS 登录。首次部署参见下方[网络与反向代理](#网络与反向代理)。主控配置位于 `~/.config/miobridge/config.yaml`。[配置示例](config.yaml.example)
3. 在「管理 → 外部订阅源」添加上游 HTTP(S) 地址，支持 Clash YAML、明文节点链接及 Base64 订阅。要采集自己的服务器，在「管理 → 服务器」添加主机并确认 SSH 指纹，随后按向导部署 Agent、检测协议内核。
4. 在控制台顶栏点击「生成订阅」，在任务历史查看来源数和生成结果。停用或删除来源后，再次生成即可移除该来源独有的节点。
5. 设置客户端可访问的 HTTPS 地址，在「订阅」页复制链接、扫码，或在主控执行以下命令。新安装的链接包含独立的订阅令牌。

   ```sh
   miobridge config set app.public_base_url https://subscriptions.example.com
   miobridge subscription url --qr
   ```

## 网络与反向代理

控制台默认使用 3000/tcp。子节点的 Agent 默认监听 3001/tcp，仅需允许主控访问。日常检查使用 Agent HTTP 和 HMAC；部署、诊断使用 SSH。代理客户端还需能访问各协议内核的监听端口。

反向代理统一将控制台页面、`/api/`、`/clash.yaml` 和 `/health` 转发给同机 `127.0.0.1:3000`，为 SSE 关闭缓冲并保留长连接，**不要**用 Nginx `root`/`alias` 直接托管前端目录，也不要开启 `proxy_cache` 或单独拦截 `.html`/`.js`/`.css` 后缀，这样每次 `miobridge upgrade` 升级后前端会立即生效，无需重载 Nginx。`/health` 公开，管理 API 由管理员会话或 Bearer 令牌保护。旧站点如果直接托管静态目录或订阅数据目录，须撤下静态映射，让请求经过控制台并清除代理及 CDN 缓存。

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_buffering off;
    proxy_cache off;
    proxy_read_timeout 1h;
}
```

如需将控制台挂载到子路径（例如 `/miobridge/`），请在 `proxy_pass` 末尾加 `/` 剥离前缀，并转发 `X-Forwarded-Prefix`：

```nginx
location = /miobridge {
    return 301 /miobridge/;
}

location /miobridge/ {
    proxy_pass http://127.0.0.1:3000/;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-Prefix /miobridge;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_buffering off;
    proxy_cache off;
    proxy_read_timeout 1h;
}
```

当 `X-Forwarded-Prefix` 来自受信任的本机回环反代时，MioBridge 会自动向 HTML 注入 `<meta name="miobridge-base">`，重写静态资源与图标路径，使前端路由、懒加载 chunk、API/SSE 请求与订阅地址自动适配该子路径，并将登录会话 Cookie 隔离在 `Path=/miobridge`。

### 从旧 Nginx Basic Auth 升级

1. 备份当前 Dashboard 站点文件到 Nginx 加载目录之外，保留密码文件。升级期间保持旧 Basic Auth 生效。
2. 确认 HTTPS 站点把页面与 `/api/` 转发给同机 Dashboard。若旧站点返回临时页面，在旧认证保护下改为反向代理。使用回环地址连接后端，并在代理位置设置以下请求头。Nginx 用连接来源地址覆盖 `X-Real-IP`，Dashboard 仅从受信回环连接读取这个地址，按客户端 IP 限制登录尝试。修改后执行 `nginx -t`，成功后再重载该实例。

   ```nginx
   proxy_set_header Host $http_host;
   proxy_set_header X-Forwarded-Proto $scheme;
   proxy_set_header X-Real-IP $remote_addr;
   ```

3. 执行 `miobridge upgrade`。仅配置了令牌的安装需要以 Dashboard 系统用户执行 `miobridge auth init`。通过旧 Basic Auth 后，用新账号登录，在同一浏览器打开 `/api/status` 并确认返回 200。直连后端的匿名 `curl -i http://127.0.0.1:3000/api/status` 应返回 JSON 401。
4. 只移除 Dashboard 代理位置的 `auth_basic` 和 `auth_basic_user_file`。若继承了上层规则，在该位置设置 `auth_basic off;`。保留 TLS、反向代理和其他站点认证。运行 `nginx -t`，通过后重载。
5. 在新的无痕窗口打开站点，应直接看到 MioBridge 登录表单。匿名访问 `/` 返回 200，访问 `/api/status` 返回 JSON 401，两者均无 `WWW-Authenticate`。登录后管理接口返回 200。
6. 如需回退，恢复本站备份配置，执行 `nginx -t`，通过后重载该实例。用新的匿名请求确认首页返回 401，响应包含 `WWW-Authenticate: Basic`。

在隔离主机重演切换时，完整的 Nginx 配置、HTTPS 请求和回退检查见[登录迁移实测](docs/testing/nginx-dashboard-auth.md)。

## 来源、模板与发布

主控保留上游 Clash 节点的原生连接参数，使用本站模板的策略组和分流规则。自定义模板放在 `~/.config/miobridge/template.user.yaml`。已有模板在升级时保留，新官方模板写入 `template.yaml.new` 供比对。2.0 起仅发布 `/clash.yaml`，旧的 `/raw.txt` 和 `/subscription.txt` 返回 404。使用旧地址的客户端需重新导入。[单一 Clash 订阅决策](docs/adr/0001-publish-one-clash-subscription.md)

在 Dashboard 的「管理 → 外部订阅源」添加上游 URL 或粘贴一批节点链接，在对应来源卡片点击「刷新线路」。刷新只更新该来源的线路清单与检测状态。主控通过每条可检测的线路访问固定测试地址，预期 HTTP 204；无法执行检测时显示「未检测」。同名线路可分别勾选。上游仅轮换密码或 UUID 时保留已有选择；仅更换连接地址或端口时，名称、凭据和其他参数可唯一对应的线路也保留选择，确认删除的线路从清单和组成员中移除。上游只返回部分可解析内容时，页面显示原因，并保留上次有效清单。

「管理 → 订阅模板」读取已有的受管服务器采集快照和外部源清单。按来源或单条勾选线路，从已选线路中设置策略组成员，再选择规则包和目标。规则包的「查看内容」显示具体规则。单条例外优先，兜底规则最后匹配。实测连通的外部线路默认勾选，手动选择会跨刷新保留；点击「恢复自动」可重新跟随检测结果。重置策略组会用系统预置覆盖当前全部组，保存后生效。空组会原样保留；mihomo 客户端可显示内核自带的占位项 `COMPATIBLE`。

打开页面和「校验并预览」均只读。点击「保存模板」时，主控以服务器最新的 `template.user.yaml` 为底稿；文件缺失或 YAML 无效时才使用系统模板。页面只维护节点、策略组和规则，保留 DNS 等其他字段及其缺省状态。点击顶栏「生成订阅」会先保存本次会话的模板修改，再创建生成任务；生成失败时客户端仍可使用上一份成功发布的订阅。

外部源抓取限时 10 秒。失败时只复用最近成功发布且在 72 小时内的该源线路。服务器离线时，主控默认最多复用 72 小时内的成功来源。任务显示「部分成功」时，查看来源告警和缓存时间。已选线路缺失或节点数量突降时，任务显示警告并发布实际匹配的线路，包括零条匹配的结果。定时刷新按 `app.timezone` 解释五段 Cron，任务和 Webhook 投递结果可在控制台查看。

手动与定时任务共用预检。纯托管来源按完整链接去重，混合外部源时按连接参数合并，重名按序号消歧。默认数量突降提示阈值为 30%；主动停用或删除服务器会从比较基线中排除。预检和转换失败可从任务详情查看脱敏错误。

主控与 Agent 可以分批升级。新版之间会复用连接，在来源未变时用签名条件请求确认，旧版 Agent 仍可返回完整来源。主控校验订阅时默认只给临时运行的 `mihomo -t` 设置 `GOMEMLIMIT=64MiB`。这是软限制，加载规则库时实际内存可能更高。主控环境中已设置的 `GOMEMLIMIT` 优先。

## 子节点与 Agent

Agent 监控已安装且配置可读的 sing-box、Xray、V2Ray。协议内核由部署中心单独安装或维护。节点详情分别显示内核检测、监控配置和采集健康状态。手动部署时，从部署中心下载该节点的 `agent.yaml` 并复制到子节点，再在子节点执行安装器。[Agent 配置示例](agent/agent.yaml.example)

```sh
curl -fsSL https://github.com/imal1/MioBridge/releases/latest/download/install-agent.sh -o install-agent.sh
sh install-agent.sh --config /tmp/miobridge-agent.yaml
```

安装器校验对应版本的 Agent，安装用户级 systemd 服务并执行健康检查。独立镜像、指定版本与离线部署参数见 `sh install-agent.sh --help`。部署完成后可在主控诊断、修复或显式迁移服务。

```sh
miobridge nodes list
miobridge nodes diagnose <node-id> --json
miobridge nodes repair <node-id>
miobridge nodes migrate-service <node-id> --user <existing-non-root-user>
```

要调整导出的连接域名、SNI、证书校验或显示名称，在节点详情打开「概览 → 订阅出口」，或在主控执行以下命令。设置随下次生成生效，Agent 管理地址继续由节点档案决定。

```sh
miobridge nodes proxy ht --server ht.example.com --sni ht.example.com \
  --cert-verify strict --protocols trojan,hysteria2 --name HT
miobridge update
```

Agent 心跳首次失败显示「波动」，连续 3 次和 5 次失败分别显示「异常」和「离线」，连续两次成功后恢复。部署验收会先断开 SSH，再用公开 Agent 地址验证 HMAC 健康状态和版本。服务迁移需 root 或 sudo，先在回环端口验证候选服务；验收失败时回滚。

出口的 SNI 必须是主机名。证书校验策略只作用于基于证书的 TLS 协议；未设置的字段沿用内核值。用 `miobridge nodes proxy <id> --clear` 清除整组设置。

## 运维与恢复

| 要做什么 | 命令或操作 |
| --- | --- |
| 检查控制台和订阅 | `miobridge doctor`、`miobridge dashboard status`、`miobridge status --json` |
| 启停控制台 | `miobridge dashboard start`、`miobridge dashboard stop`。无用户级 systemd 的环境可用 `miobridge dashboard foreground` |
| 恢复管理员访问 | 以运行控制台的系统用户执行 `miobridge auth reset-password` |
| 轮换令牌 | 管理员令牌用 `miobridge auth rotate`，订阅令牌用 `miobridge auth rotate --subscription`。轮换后分别重新登录或导入新地址 |
| 只作为主控运行 | `miobridge nodes configure --no-local-node`，恢复本机节点用 `--local-node` |
| 查看失败原因 | `miobridge logs --lines 100`，或从控制台任务打开对应日志。SSH 登出后服务停止时检查该用户的 systemd Linger |
| 升级主控 | 点击桌面侧栏底部或移动端顶栏的 MioBridge 版本号，检查更新并确认目标版本。升级进度、日志和重启结果可在同一弹框查看。v2.1.4 及更早版本没有网页升级接口，首次升级使用 `miobridge upgrade`。仅有令牌的旧安装还需执行 `miobridge auth init` |
| 备份与迁移 | 停止控制台，备份整个 `~/.config/miobridge` 并保留权限。另备份 Agent 运行用户的 `~/.config/miobridge-agent`。在目标机恢复后更新公网地址并运行 `miobridge doctor` |
| 恢复损坏的服务器档案 | 日志若显示已回退到 `nodes.yaml.bak`，停止服务，备份损坏文件，恢复该副本后再启动 |
| 卸载 | `miobridge uninstall` 保留配置、数据和备份。`miobridge uninstall --purge` 同时删除运行目录 |

主控升级会自动重启由当前用户 systemd 托管的 Dashboard，并检查 `/health` 返回的运行版本。即使本机 Agent 升级失败，Dashboard 仍会切换到新版。再次执行 `miobridge upgrade` 时，已安装新版但仍运行旧版的受管服务会自动恢复；直接以前台或其他进程管理器启动的实例由其启动方管理。

后台服务由用户级 systemd 管理。如果登出 SSH 后服务停止，执行 `sudo loginctl enable-linger "$USER"` 并重启控制台。用 `journalctl --user -u miobridge-dashboard.service -f` 读服务日志。旧版 1.4.0 初始化的账号若始终报密码错误，先升级，再按上表重置密码。

安装时可用 `--version`、`--base-url` 和 `--install-dir` 指定版本、镜像与目录，`--no-start` 跳过自动启动。校验失败时，从同一发行版取得归档和 `SHA256SUMS`。配置的二进制路径优先，其后依次查找运行目录的 `bin/`、仓库 `bin/` 和 PATH。隔离运行使用 `MIOBRIDGE_CONFIG_DIR`。[主控安装器](scripts/install.sh) · [运行依赖版本](packages/cli/src/platform.rs)

浏览器管理会话有效期为 24 小时。自动化调用管理 API 使用管理员 Bearer 令牌。查询接口契约可读取 `/api/openapi.json`；立即刷新使用 `POST /api/update`。运行 `miobridge config show` 查看配置；修改字段后按 `miobridge config set` 的提示重启控制台。Webhook 支持 generic、Telegram、Bark、企业微信，测试发送后的结果可在投递历史查看。

### 常见故障

| 现象 | 首先检查 |
| --- | --- |
| 控制台无法访问或找不到 provider | 运行 `miobridge dashboard status`，检查监听端口及用户服务日志。静态资源缺失时从匹配版本升级或重装 |
| 客户端订阅返回 401 | 用 `miobridge subscription url` 取得当前完整地址。订阅可以下载但代理无法连接时，另查协议端口、连接域名和证书 |
| Agent 在线却没有代理节点 | 在节点详情分别检查已安装、已监控、配置可读三种状态。233boy 管理的内核还需能通过其 `url [name]` 命令导出节点 |
| 配置已保存但效果未变 | 用 `miobridge config get <field-path>` 核对配置值；需要重启时执行 `miobridge dashboard restart`。模板优先读取 `template.user.yaml`；订阅出口设置在重新生成后生效 |
| 手动更新失败但还能下载 | 在任务历史核对最近成功时间、失败原因与来源差异；上次成功的文件会继续服务 |

## 开发与协作

主控 CLI、Core、Agent 和 HTTP 测试服务使用 Rust 1.89 或更高版本。Vite 控制台和 Playwright 测试使用 TypeScript。Linux 发行包由同一 CLI 托管控制台和 API，主控和子节点均无需安装编译器或 JavaScript 运行时。Vercel 仅用于静态预览。见[后端技术选型](docs/adr/0005-rust-backend.md)。

从仓库根目录启动本地开发环境。先用项目指定的 Bun 版本构建控制台，再在独立临时目录初始化开发账号和 API。

```sh
bun install --frozen-lockfile
bun run build
export MIOBRIDGE_CONFIG_DIR="$(mktemp -d)"
bash scripts/package-dashboard-provider.sh "$MIOBRIDGE_CONFIG_DIR/dist/dashboard"
cp packages/core/resources/template.yaml "$MIOBRIDGE_CONFIG_DIR/template.yaml"
cargo run --locked -p miobridge -- auth init
MIOBRIDGE_DASHBOARD_HOST=127.0.0.1 cargo run --locked -p miobridge -- dashboard foreground
```

另开一个终端运行 `bun run dev`。Vite 的 5173 端口把 API 请求转发到本机 3000 端口。开发环境需要转换或测速时，在临时目录的 `bin/` 下提供对应的 mihomo 等内核。后台测试、发布构建与[双主机性能复测](docs/benchmark.md)相互独立。

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
bun run typecheck
bun run --cwd packages/frontend test
```

按改动范围运行工作区检查。前端单元测试和浏览器测试使用 Node.js 22，与 CI 保持一致。浏览器端测使用隔离的 Playwright 环境，运行后在 `packages/e2e/.artifacts/summary.md` 查看摘要。[工作区命令](package.json) · [CI 和发布流程](.github/workflows/)

工程工作从 [Matt 工作流入口](CLAUDE.md#agent-skills) 开始。查阅里程碑、后续候选和暂缓方向，见[路线图与工单](docs/agents/issue-tracker.md#路线图与工单)。需求、规格与实现工单进入 GitHub Issues，项目用语和架构决定按入口中的约定维护。发布前对齐工作区版本与 CLI、Agent 的内置版本，从通过 CI 的合并提交打标签。制品包括 Linux x64/arm64 的 CLI 与 Agent、独立 Agent 安装器和校验清单。[发布步骤](.claude/commands/miobridge-release.md)

版本说明随 [GitHub Releases](https://github.com/imal1/MioBridge/releases) 发布。

### 验收与历史依据

| 变更触及 | 核对内容与依据 |
| --- | --- |
| 登录与导航 | 旧 Basic Auth 切换前后验证匿名 API、登录后返回原页面、回退后的认证挑战。[登录用例](packages/e2e/tests/dashboard/password-auth.spec.ts) · [桌面与手机改版对照](docs/images/issue-56/) |
| 来源与发布 | 覆盖离线缓存、禁用与删除、已选线路缺失和数量突降时继续发布和失败后保留原文件。[Core 回归](packages/core/tests/publication.rs) · [外部源用户流程](packages/e2e/tests/dashboard/external-sources.spec.ts) |
| 部署和业务闭环 | 用隔离服务串起添加服务器、部署、生成、导入和任务日志；SSH、Agent 和 systemd 由测试替身接管。[端到端主流程](packages/e2e/tests/dashboard/full-sop-journey.spec.ts) · [部署用例](packages/e2e/tests/dashboard/nodes-deploy.spec.ts) |
| 控制台数据与交互 | 读写遵循共享查询规则。复验桌面日志、任务键盘操作和移动端导航，包括弹框关闭后的焦点恢复。[数据层决策](docs/adr/0003-share-dashboard-queries.md) · [组件验收截图](docs/images/issue-58/) |
| 静态托管和发布 | 控制台与 API 同源，发布前检查无头 CLI、静态资源、安装回滚及用户级 systemd。[运行时决策](docs/adr/0002-serve-dashboard-from-cli.md) · [发行测试](packages/cli/tests/release.rs) |

`bun run e2e:smoke` 检查服务边界，`bun run e2e:sop` 验证串行业务流程，`bun run e2e` 运行全套。单独执行浏览器用例前先运行 `bun run e2e:prepare` 更新构建产物。排查失败时先看 JSON 报告，再查看对应 trace。[测试工作流](.agents/skills/miobridge-testing-workflow/SKILL.md)

本项目采用 [MIT 许可证](LICENSE)。内置 AI Elements 组件使用其[随附许可证](packages/frontend/src/components/ai-elements/LICENSE)。
