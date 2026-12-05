# Changelog

本文档记录 MioBridge 的重要变更。版本号遵循语义化版本规范。

## [2.1.5] — 2026-12-05

- 点击控制台侧栏或移动端顶栏的 MioBridge 版本号即可检查更新，确认目标版本后升级主控及已部署的本机 Agent。
- 升级进度和任务日志可在刷新后继续查看。控制台重连后核对实际运行版本，并提示需要手动重启或本机 Agent 升级失败的情况。
- 使用旧版控制台的管理员可先运行 `miobridge upgrade` 安装本版，后续升级即可从网页发起。

## [2.1.4] — 2026-12-05

- 外部订阅源读取遇到临时连接故障或长时间等不到响应头时，会在原有 10 秒期限内重试一次。超时信息会标明是域名解析、等待响应还是读取正文。
- 外部源更新时展示当前阶段、线路检测进度和未检测原因。读取失败时说明保留了哪次清单。
- 流量余额、套餐到期和重置提示不再出现在新解析的线路清单中。名称中含类似文字的真实线路仍可使用。
- 移除 Dashboard 通用设置页，原 `/config` 书签会跳转到管理首页。订阅页提供设置公网地址的 CLI 命令。
- 发布包补齐 Dashboard 图标，根路径和反代子路径均可加载。

## [2.1.3] — 2026-12-03

- 新增原生子路径反向代理（`X-Forwarded-Prefix` / Base Path）支持：来自本机回环反代的请求自动校验并应用前缀，向 HTML 注入 `<meta name="miobridge-base">`、重写 `/assets/` 与 `/favicon.svg` 路径并输出 `Vary: X-Forwarded-Prefix`，同时将登录会话 Cookie 限定在对应 `Path`（登出时同时清理子路径与根路径 Cookie）。
- 前端统一接入 `getBasePath()` / `withBasePath()` 适配 React Router、API 客户端、SSE、健康检查、订阅地址、配置导出与 API 文档 URL 生成，并通过 Vite `renderBuiltUrl` 让懒加载 chunk 使用相对 `import.meta.url` 解析，兼容任意子路径和深层 SPA 路由。
- 在 `README.md` 与 `README.zh-CN.md` 补充子路径 Nginx 反向代理推荐配置。

## [2.1.2] — 2026-12-03

- 加固 Dashboard 静态托管防缓存策略：HTML 响应始终输出 `Cache-Control: no-cache, no-store, must-revalidate`、`Pragma: no-cache`、`Expires: 0` 与 `X-Accel-Expires: 0`，避免父目录名包含哈希时误判为不可变缓存；同时准确识别 Vite `assets/` 下 8 位 base64url 内容哈希资源并返回 `immutable` 缓存头。
- 在部署与 README 文档补充推荐的 Nginx 纯反向代理配置与防缓存说明。

## [2.1.1] — 2026-12-03

- 在外部订阅源卡片点击「更新」可刷新该源的线路和连通性。在「订阅」页点击「生成订阅」可发布本站订阅并查看任务进度和生成结果。

## [2.1.0] — 2026-12-03

- Dashboard 新增订阅模板编辑页，可勾选线路、维护策略组、查看规则包内容并设置优先规则。预览后可单独保存，也可立即发布。
- 外部源支持保存粘贴的节点链接。主控可逐条检测线路，管理员的手动选择会保留。上游轮换密码或 UUID 后沿用原线路的选择和组归属。
- 上游部分解析失败时保留上一次有效清单。生成失败时继续提供上次成功发布的订阅。
- Dashboard 的任务、弹窗、键盘焦点和移动端操作已统一。

## [2.0.0] — 2026-12-02

- **升级提示**：订阅只发布 `/clash.yaml`。使用 `/raw.txt` 或 `/subscription.txt` 的客户端请改用订阅首页的 Clash 地址。明文和 Base64 节点列表仍可作为上游输入。
- 保留上游 Clash 节点的原生连接参数，与托管节点去重后按本地模板发布。生成失败时继续提供上一次成功的配置。
- 订阅首页和外部订阅源页面支持一键更新。默认模板新增独立的 Google / Gemini 分组。

## [1.4.1] — 2026-12-02

- 使用 Bun 1.4.5 构建 Linux CLI，修复正确的管理员密码可能被拒绝的问题。如果账号在 1.4.0 下初始化且升级后仍无法登录，请运行 `miobridge auth reset-password` 重新设置密码。

## [1.4.0] — 2026-12-02

- 管理员可用账号密码登录，通过 CLI 初始化和重置密码。重置会撤销已有浏览器会话。
- 支持保存多个外部订阅源，在手动和定时生成时与自有节点合并。支持明文 URI、Base64 和 Clash YAML，并提供失败诊断及缓存回退。
- 控制台新增「订阅」首页和「管理」入口，更新了服务器详情、任务、配置和日志页的桌面与手机交互。
- 更新 Gemini 和 Antigravity 的 AI 服务分流规则。

## [1.3.0] — 2026-11-14

1.3.0-beta.1 的内容随本版正式发布。

### Added

- 管理员登录、独立订阅令牌、二维码与客户端导入、首次引导和自动添加服务器流程。
- 离线来源缓存、订阅数量突降拦截与差异预览、真实任务进度、Webhook 事件通知。
- SSH 专用密钥、原子状态写入与跨进程锁、日志/指标保留及 CLI 管理命令和中文帮助。
- 节点新增持久的「订阅出口」设置（`nodes.yaml` 的 `proxy`、
  `PATCH /api/cluster/nodes/{id}`、节点详情概览）：连接域名、TLS SNI、证书校验
  策略（严格 / 跳过 / 沿用内核）、生效协议范围和订阅显示名称。连接域名与 Agent
  管理地址相互独立；各字段留空即沿用内核上报值，不会因内核配置了
  `server_name` 而推断证书可信。
- CLI 新增 `miobridge nodes proxy <id>`：在没有浏览器的服务器上查看、逐字段修改
  或清除节点的订阅出口设置（`--server`、`--sni`、`--cert-verify`、`--protocols`、
  `--name`、`--clear`、`--json`），与 Dashboard 写入同一份 `nodes.yaml`。

### Changed

- 统一订阅策略配置，Agent 异步采集并缓存结果，完善本机 Agent 生命周期和用户模板保护。
- 更新自托管部署、快速上手、FAQ 和排错文档；完整实施说明见
  [优化方案实施与验收](docs/OPTIMIZATION-IMPLEMENTATION.zh-CN.md)。

### Fixed

- 内核已配置正式域名证书时，订阅不再只能导出 233boy 脚本给出的公网 IP 和
  `skip-cert-verify: true`：出口设置在每次订阅更新时应用到 `raw.txt`、
  `subscription.txt` 与 `clash.yaml`，订阅更新和 Dashboard 重启后保持不变，端口、
  密码与其余协议参数原样保留（#48）。
- 订阅出口的 TLS SNI 不再接受 IP 字面量（如 `203.0.113.7`）；此前它会被当作
  由数字标签组成的域名通过校验。
- 订阅显示名称可持久配置；重命名同时作用于 Clash 节点和模板策略组引用。此前
  导出名称只取地域标签与内核节点名，修改节点名称不会改变导出结果。
- 在 macOS 上用 `scripts/package-cli-release.sh` 交叉编译 Linux CLI 不再因
  `Could not resolve: "../build/Release/cpufeatures.node"` 失败：`ssh2` 的可选原生
  加速 `cpu-features` 在编译时标记为 external，所有构建机产出的 CLI 都使用
  `ssh2` 内置的回退实现（#51）。

## [1.2.23] — 2026-09-24

### Added

- 节点详情提供逐项体检、显式一键修复和可选的系统级 Agent 服务迁移；CLI 对应
  `nodes diagnose`、`nodes repair` 和 `nodes migrate-service --user`。迁移以非特权
  用户运行，先验证候选服务，切换失败自动恢复原用户级服务。

### Fixed

- Agent 安装、升级和修复必须断开 SSH、等待稳定期，再通过公开 HMAC 健康接口
  验证健康与目标版本；部署中间步骤成功不再提前结束整项任务。
- 心跳连续失败 1/3/5 次分别显示波动、异常、离线，连续成功 2 次后恢复；短暂
  波动保留最后有效数据，恢复后保留最近异常原因与时间供排查。
- 仪表盘健康检查失败后会自动重试并恢复，避免短暂连接失败永久显示静态预览；
  静态 HTML 响应不再被当作健康后端。

## [1.2.22] — 2026-09-22

### Fixed

- 远端 Agent 部署和独立安装现在会启用并验证 systemd lingering，避免用户退出
  SSH 后服务随用户会话结束。
- 集群心跳改用轻量 `/health` 探测，代理来源解析超时不再把健康 Agent 判为离线；
  HMAC 时间戳单调递增，重放防护也只拒绝完全相同的已认证请求，消除并发探测
  偶发 `HTTP 401` 导致的心跳中断。
- 失联但仍保留 Agent 元数据的节点可以在二次确认后强制删除控制面档案；节点恢复
  在线后，旧错误会明确标记为历史错误。

## [1.2.21] — 2026-07-27

### Fixed

- `miobridge upgrade` 现在会随 release 一起安装/刷新 `~/.config/miobridge/template.yaml`。
  此前该模板只有 `scripts/install.sh` 会落盘，凡是用 `upgrade` 升级上来的机器都缺模板，
  订阅生成一直停留在「部分成功」且 `clash.yaml` 不再更新。
- 控制台的复制按钮在以 http:// 访问局域网主机名时不再无响应：非安全上下文中
  `navigator.clipboard` 不存在，现统一走 `copyText()` 并降级到 `execCommand` 兜底，
  失败时给出明确提示。

## [1.2.19] — 2026-07-26

### Changed

- 控制台重设计：界面从 11 页收敛到 6 页，`/deploy` `/agents` `/runtimes`
  `/outputs` `/subscription-status` `/actions` 全部改为重定向，原页面成为节点
  详情面板的标签页。
- CLI dashboard HTTP 服务迁移到 Fastify（统一路由、请求体解析与错误信封）；
  `SshDeploymentService` 拆分为 `ssh/` 下的多个模块。
- 控制台补齐屏幕适配：超大屏（≥1440px）内容列在侧栏右侧居中而非左贴，
  超小屏（手机）多列栅格折叠为单列、节点详情面板堆到列表下方，桌面表现不变。

### Fixed

- Windows 上 dashboard 对所有路径回 403：`staticServer` 路径归一化只剥了 `/`，
  `normalize('/nodes')` 得到的 `\nodes` 会 resolve 到根目录之外，现已修正。
- 方法不匹配时不再误报 404：命中路径但方法不支持改回 405 + `Allow` 头。

### Accessibility

- 订阅、日志、转换等表单补齐 `aria-label`；订阅策略加载完成前禁用输入，避免
  在 policy 为 null 时把整条输入丢弃。

## [1.2.18] — 2026-07-22

### Changed

- 检测到新装内核后经运行时重新探测直接采用，去掉确认弹窗。

## [1.2.17] — 2026-07-22

### Fixed

- 生成的 Clash 配置现可真正通过 mihomo 校验。

## [1.2.16] — 2026-07-22

### Added

- 健康检查在发现可用内核时重新提示采用。

### Fixed

- 生成 Clash 配置不再要求本机已安装 mihomo。

## [1.2.15] — 2026-07-22

### Changed

- 集群状态改为 stale-while-revalidate 返回，并在检测到内核时自动采用。

## [1.2.14] — 2026-07-22

### Fixed

- 缓存集群状态扇出请求，消除请求卡顿。

## [1.2.13] — 2026-07-22

### Changed

- 前端数据层迁移到 TanStack Query：新增读/写查询钩子、`Skeleton` 与
  `QueryBoundary`，页面隐藏时暂停轮询，减少冗余请求。

## [1.2.12] — 2026-07-21

### Changed

- Clash 默认生成配置改用 GeoData/GEOSITE 分流：启用 `geodata-mode` 与
  MetaCubeX/meta-rules-dat 的 `geox-url`（支持自动更新），规则由手写
  DOMAIN-SUFFIX 表迁移为 `GEOSITE` 类目（`category-ai-!cn`、`google`、
  `cloudflare`、`github`、`docker`、流媒体、`category-social-media-!cn`、
  `category-cryptocurrency`、`category-porn`、`category-scholar-!cn`、
  `category-dev` 等）。内网/本机保留 IP-CIDR 直连，保证冷启动可 bootstrap
  下载 geodata。
- 新增 `🤖 AI 服务` 策略组：AI 流量（Gemini/AI Studio 精确入口与
  `category-ai-!cn`）独立出口，便于钉到干净节点。
- 健康检查地址统一为 `http://cp.cloudflare.com/generate_204`；`url-test`
  增加 `tolerance`/`lazy`，`fallback`/`load-balance` 增加 `lazy`，
  `load-balance` 改用 `round-robin`。
- `MATCH` 兜底指向 `🐟 漏网之鱼`（默认代理，可一键切直连）；`category-dev`
  置于 Apple 直连规则之后，避免其内含的 `apple.com` 覆盖 Apple 直连。

## [1.2.11] — 2026-07-21

### Added

- 扩充 Clash 默认生成配置中的 AI 分流规则（统一走「♻️ 自动选择」），新增
  Anthropic、OpenAI、Gemini、GitHub Copilot、AI 编辑器（Cursor/Windsurf/
  Codeium）及主流模型/推理/托管/图音视频生成服务商。

### Changed

- 收窄原先过宽的域名后缀（`googleapis.com`、`gstatic.com`、`cloudflare.com`、
  `githubusercontent.com`、`vercel.com`、Google 登录域等）为精确 AI 主机，
  避免劫持无关流量。

## [1.2.10] — 2026-07-20

### Fixed

- 本机 Agent 向 233boy `url [name]` 传递配置文件名而非绝对路径，确保从每个
  配置采集到的都是实际可访问的公网 URL，不会回退为 `127.0.0.1`。
- 订阅发布拒绝回环与未指定监听地址，避免无效节点进入 `raw.txt`、Base64 订阅
  或 Clash 配置。

## [1.2.9] — 2026-07-20

### Fixed

- 本机协议核心提权按 Dashboard 进程的实际 UID 判断，不再把档案用户名 `root`
  误认为进程已经具有 root 权限。
- 本机档案统一显示并校验 Dashboard 实际运行用户，确保密码对应 sudo 认证用户。

## [1.2.8] — 2026-07-20

### Changed

- 本机节点档案支持用户名和密码，本机协议核心权限不足时使用该密码提权。
- root 密码和私钥仅在内存中保留到下一次部署任务结束；普通用户凭据仍默认持久化。
- 从节点新增、编辑、搜索和档案卡片中移除业务标签。

## [1.2.7] — 2026-07-20

### Changed

- 233boy 协议内核保持唯一的系统级安装布局：命令先直接执行，首次安装或维护命令
  明确报告权限不足时，MioBridge 自动提权重试，不引入 rootless 安装模式或额外状态。
- Dashboard 用户级 unit 移除 `PrivateTmp`，避免用户命名空间把宿主 root 文件显示为
  UID 65534，从而阻断必要的系统安装提权。

## [1.2.4] — 2026-07-19

### Fixed

- 233boy 协议内核操作改为 direct-only：首次安装始终直接执行对应官方
  `install.sh`，维护始终直接执行 `/usr/local/bin/{sing-box,xray,v2ray}`，
  MioBridge 不再生成或尝试任何 sudo/提权回退；上游脚本自身的权限错误会原样返回。
- `miobridge upgrade` 会重新写入托管的 Dashboard 用户级 systemd unit，再执行
  daemon-reload 与重启，自动清除 v1.2.2 遗留的 `NoNewPrivileges` 等旧模板配置。
- Release assets 继续同时发布并校验 `install.sh` 与 `install-agent.sh`。

## [1.2.3] — 2026-07-19

### Fixed

- Agent 部署与协议内核安装解耦：部署 Agent 只监控已安装且配置可读的内核，
  不再因预选 sing-box、Xray 或 V2Ray 而自动安装它们。
- Agent 与 mihomo 改为用户目录和用户级 systemd 生命周期，安装、升级、启停与
  卸载不再要求 sudo；手动 `install-agent.sh` 也默认以当前用户运行。
- 233boy 内核 wrapper 的维护命令优先直接执行；只有输出明确表示权限不足时才
  尝试 sudo 回退，避免受 `NoNewPrivileges` 限制的 Dashboard 无故提权失败。
- Release assets 同时发布并校验 `install.sh` 与 `install-agent.sh`。

## [1.2.2] — 2026-07-19

### Fixed

- 选择本机节点安装时，默认安装同版本、校验过的 Agent，并将 sing-box、Xray、
  V2Ray 三种内核写入本机监控配置；旧的 sing-box-only 本机档案会自动补齐。
- 本机节点不再从节点、部署、Agent、运行时、订阅、日志与总览流程中被过滤；
  部署任务通过本机命令传输执行，不再要求回环 SSH 凭据。
- Agent 按内核、按配置文件独立提取 233boy `url` 来源，单个损坏配置不再丢弃
  同节点的其他内核；多子节点、多内核来源会整体进入三项正式订阅产物。
- Clash 转换保留 VLESS Reality/flow、WebSocket/gRPC、SNI 与 VMess 传输字段；
  默认规则补齐 LAN/IPv6/CN GEOIP 与 `no-resolve`，移除 Apple `17/8` 强制直连。

## [1.2.1] — 2026-07-19

### Added

- 本机节点默认配置：首次安装时把当前服务器创建为名为「本机节点」的普通子节点
  档案（`install.sh` 默认开启，`--no-local-node` 跳过）；`miobridge setup`
  支持 `--local-node`/`--no-local-node`，新增 `miobridge nodes configure`
  可随时启用或移除。它与手动添加的节点行为完全一致，出现在 Dashboard 节点
  列表并走相同的 Agent 部署与监控流程。

### Changed

- 移除全局流程条导航（WorkflowRail）：模块串联改由各页面内带上下文的深链
  完成（节点卡片直达部署、订阅来源就绪度按缺项给出维护入口、生成成功后浮现
  产物与状态入口等），全局导航由侧边栏承担。

## [1.2.0] — 2026-07-19

对应路线图 v1.2「在线配置管理」里程碑；同批工作也完成了 v1.6 的全部验收，
以及 v1.5、v1.8 的大部分内容（v1.1 按计划推迟，版本号跳过）。

### Added

- 在线配置管理：Schema 化字段草稿与差异预览、保存前完整校验、单次原子写入、
  需重启字段的明确标记；配置导入（只预览差异）、脱敏导出、`/api/config/restore`
  一键恢复 last-good。
- 动态 OpenAPI 3.1 文档（`/api/openapi.json`）与 API 文档页；统一的成功/错误
  envelope、请求校验、`X-Request-ID` 关联与写接口幂等键。
- `/api/metrics` 指标端点：24h/7d/30d 窗口、历史快照与部署/来源/订阅/产物摘要；
  总览页指标趋势卡片。
- Webhook 通知：测试投递、非 2xx 失败可见、持久化投递历史。
- 四来源日志页：按级别、时间与关键字过滤，请求失败保留上一次成功结果。
- 订阅任务：SSE 实时进度（支持 `Last-Event-ID` 断线续传）、历史恢复、按原输入
  重试、部分成功的来源统计与警告。
- 145 条 Playwright E2E 用例作为 CI 门禁，覆盖壳层、节点、部署、订阅、配置、
  可观测与 API 边界。

### Fixed

- 关闭 E2E 套件记录在案的全部 21 项产品缺口，含跨进程保留「最近错误」、
  内核检测如实上报已验证的二进制路径。
- 编辑私钥认证节点且不更换凭据时，不再被静默翻转为密码认证。
- 内核状态/检测响应出现良性未知字段时不再整体失效；凭据形状的字段仍硬拒。
- 总览页：切换指标窗口时丢弃过期响应，避免图表与按钮高亮不一致；刷新失败
  给出可见错误并在恢复后清除。
- HTTP adapter 对超大请求体排空后按规范返回 413 envelope，不再截断连接。

### Changed

- 版本号统一以 `CLI_VERSION` 为唯一来源：OpenAPI info、Agent 发布件解析与
  组合层默认值不再各自硬编码。

## [1.0.0] — 2026-07-15

### Added

- 自包含 Linux CLI，提供 `setup`、`update`、`status`、`dashboard`、`upgrade` 和 `uninstall` 命令。
- Linux x64/arm64 发布产物、SHA-256 校验、原子安装和原子自升级。
- CLI 托管的 Vite dashboard 与 `/subscription.txt`、`/clash.yaml`、`/raw.txt`、`/health` 兼容地址。
- 用户级 systemd dashboard 生命周期，以及独立登录后的服务重连支持。
- `mihomo` 必需内核的固定版本、固定摘要安装；`sing-box` 保持可选发现。
- 主节点订阅生成与远程 Agent 节点聚合。
- 与 CLI 同版本发布的 Linux x64/arm64 Agent 二进制及远端摘要校验安装。

### Changed

- 自托管运行时改为 CLI-first 分层：`miobridge` 负责管理，外部内核作为独立二进制运行。
- 子节点 Agent 改为下载预编译 Release 制品，不再安装 Bun 或现场编译源码。
- `scripts/install.sh` 成为唯一 bootstrap Shell；安装后不再依赖管理脚本树或源码目录。
- 前端统一为 Vite SPA，并由 CLI 的单进程 HTTP 服务托管。

### Removed

- 旧 Subconverter 发布线及其部署约定。
- `manage.sh` 和安装后的 Shell 生命周期入口。
