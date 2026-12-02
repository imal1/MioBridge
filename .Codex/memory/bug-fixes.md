## 外部源大量跳过 VLESS 与 Hysteria2

Clash 导入兼容 VLESS 导出器附加的默认 `alterId: 0`、`cipher: auto`。URI 导入兼容 TCP Reality 链接的重复 SNI 字段和默认路径。Hysteria2 的 `ports` 与 `mport` 双向映射，保留主端口与跳跃端口范围。

## 外部订阅的协议识别与 Hysteria2 证书指纹

抓取外部源时发送 Clash Meta 客户端标识，让按客户端选择格式的上游返回对应订阅。Hysteria2 分享链接的 `pinSHA256` 与 Mihomo 的 `fingerprint` 双向转换，原始链接、Base64 和 Clash 产物都保留证书固定校验。

## 首页显示 Clash 更新失败原因（#56）

首页按所选格式判断最近一次更新结果。Clash 转换失败时保留旧文件的成功时间，原因链接打开对应任务的脱敏错误和警告。手动生成在预检失败时也会留下任务和终态事件。

## Dashboard 登录限流与同机 Nginx

Nginx 用 `$remote_addr` 覆盖 `X-Real-IP`。登录限流仅从受信回环连接接受单个有效 IP，其余请求按套接字对端地址计数。

## Dashboard 嵌套路由的 API 地址

共享 ky 客户端以 `/` 为前缀。直接打开 `/nodes/:nodeId` 或 `/manage/jobs` 时，浏览器仍向站点根路径的 `/api` 请求数据。

## Dashboard deep links and proxy login (#54, #56)

- Anchor browser API requests to `/` so that `/nodes/:id` and `/manage/jobs` load the same API as the homepage.
- When the HTTPS site proxies over loopback HTTP, use the proxy's overwritten `X-Forwarded-Proto` for the login Origin check and Secure cookie flag. The direct port still requires authentication.

## 2026-11-08 · Optimization regressions

Offline sources persist up to 72 hours; publication drop checks preserve previous artifacts, including legacy files without metadata. Atomic state writes and nodes.yaml.bak prevent truncated configuration; mkdir locks serialize CLI/dashboard mutations. Retry text stays editable, schedule toggle saves without overwriting other drafts, and failed onboarding retries Agent installation without duplicating the server. Dashboard download tests establish actual session cookies. See docs/OPTIMIZATION-IMPLEMENTATION.zh-CN.md for validation.

---
name: bug-fixes
description: Compact bug fixes and operational lessons for MioBridge
metadata:
  type: project
---

# Bug Fixes

- 2026-11-13: Cross-compiling the Linux CLI on macOS failed on
  `cpu-features/build/Release/cpufeatures.node` (#51). `ssh2` requires that
  optional native addon inside a try/catch, but the addon's own entry requires
  the `.node` file unguarded, so Bun fails at bundle time wherever the host did
  not compile it. `package-cli-release.sh` now passes `--external cpu-features`;
  a compiled binary without it completes an SSH handshake and exec normally.
- 2026-11-12: Source collection results are reused three ways (in-flight
  request per node, 5-minute memory cache, persisted offline snapshot). They
  must hold only raw Agent sources; `location` and `proxy` are bound when
  `collectSources` returns, from the node profile the caller just read. Baking
  profile data into a shared result let a preflight that joined an older
  in-flight request publish the previous domain and `insecure` policy.
- 2026-11-12: `proxy.sni` accepted IP literals because all-numeric labels pass
  the hostname pattern; it now rejects anything `isIP` recognises. The E2E
  harness had its own weaker copy of the proxy validation — it now calls
  `validateNodeProxy` directly so fixture and server cannot drift.
- 2026-11-12: Subscriptions no longer depend on the 233boy `url` export for
  the client endpoint (#48). Per-node `proxy` settings (server, sni, certVerify,
  protocols, displayName) are applied on the main node while generating all
  three artifacts; no field is inferred, so an unset policy keeps the
  kernel-reported insecure flags. Exported names never used the node `name`
  (only `location` + kernel fragment), which is why renaming it had no effect.
- 2026-09-24: Agent deployment success requires closed SSH plus delayed public
  HMAC health/version acceptance; intermediate step success is not completion.
  Heartbeat failure thresholds are 1/3/5 with two successes required to recover;
  retain the last good snapshot and timestamped diagnostic history.
- 2026-09-22: Remote Agent deployment now enables and verifies systemd lingering,
  heartbeats use lightweight `/health`, and HMAC replay protection distinguishes
  exact replays from legitimate same-millisecond requests. Unreachable nodes with
  stale Agent metadata can be explicitly force-deleted from the Dashboard.
- 2026-07-26: The Mihomo YAML template enables IPv6 domain sniffing so pure-IP
  Claude TLS/QUIC traffic can recover its hostname before `GEOIP,CN`; explicit
  AI rules precede early `private`/`cn` geosite direct rules, which themselves
  precede broad overseas categories to avoid proxying overlapping CN domains.
- 2026-07-20: Per-config 233boy Agent collection passes config basenames to
  `url [name]`, preserving public endpoints for the loopback-managed local node;
  artifact publication also rejects loopback and unspecified proxy addresses.
- 2026-07-20: Local privilege fallback decides whether it is already root from
  the Dashboard process UID, not the profile username. The local profile exposes
  and accepts only the actual Dashboard runtime user so its password matches sudo.
- 2026-07-20: Local protocol-kernel privilege fallback accepts the local profile's
  username/password. Non-root credentials may be persisted; root credentials are
  held only for the next deployment task and cleared when it finishes.
- 2026-07-20: 233boy kernels keep one system installation layout: direct script
  execution retries with elevation only after an explicit permission/root error.
  The Dashboard unit omits `PrivateTmp` so host root ownership is not remapped to
  overflow UID 65534 when the controlled elevation path is required.
- 2026-07-20: Agent release installer writes unquoted systemd directive values;
  quoted `WorkingDirectory=` values are interpreted literally and prevent service
  activation, so the installer correctly rolls back instead of leaving an Agent down.
- 2026-07-20: Subscription aggregation expands every managed node, kernel,
  config file, and configured client (including structured Hysteria2/TUIC/
  Shadowsocks fallbacks and `hy2://`), and repairs empty legacy local-Agent
  kernel lists before export. Clash conversion rejects partial node loss, allows
  enough time for first-run validation, and emits the full DNS/group template
  without replacing the existing routing rules.
- 2026-07-19: Protocol-kernel install and maintenance are direct-only: upstream
  233boy installers and global wrappers run without MioBridge-generated sudo or
  privilege retries. Upgrade also rewrites the managed Dashboard user unit so
  legacy `NoNewPrivileges` template state cannot survive a binary upgrade.
- 2026-07-19: Agent deployment no longer installs selected missing protocol
  kernels. Agent and mihomo use user paths and user systemd without sudo; 233boy
  wrappers run directly and elevate only after an explicit permission failure.
- 2026-07-19: Local-node installation now bootstraps a verified Agent, reconciles
  its observed state, and keeps it in deployment/Agent/runtime/subscription flows.
  Multi-kernel collection uses each 233boy `url` command with per-config isolation;
  Clash conversion preserves transport/Reality fields and uses safe LAN/CN rules.
- 2026-07-16: Anchor the runtime `logs/` ignore rule and restore the Core log
  service it had hidden, including stable tail/filter and abortable follow.
- 2026-07-15: Protocol-kernel deployment delegates installation and lifecycle
  actions to the 233boy sing-box/Xray/V2Ray scripts. Detection requires their
  `/usr/local/bin/<kernel>` wrapper and `url [name]` command, so bare official
  cores are no longer mistaken for node-source providers. Reinstall preserves
  both aggregate and profile configs and restores them if installation fails.
- 2026-07-16: Dashboard daemon start waits for `/health`, resets a failed user
  unit before restart, and CLI uninstall removes/reloads the managed unit.
- 2026-07-16: Dashboard shutdown destroys open SSE responses and sockets so
  upgrade, stop, and restart cannot hang on long-lived streams.
- 2026-07-16: Dashboard `/health` reports the Core build version rather than
  an upgrade override environment variable.
- 2026-07-16: Saving monitored kernels now validates paths/config, atomically
  replaces the remote Agent config, verifies restart health, and rolls back on
  failure before updating control-plane state; empty kernels use a valid array.
- 2026-07-14: Managed dependencies and self-upgrade archives use `node:zlib`;
  release CLIs no longer depend on the unavailable `DecompressionStream` global.
- 2026-07-14: CLI artifact downloads retry transient network and timeout failures
  with bounded per-attempt timeouts before setup or upgrade fails.
- 2026-07-14: `uninstall --purge` removes the CLI and complete runtime directory;
  plain `uninstall` remains the safe configuration-preserving default.
- 2026-07-14: The one-line installer resolves and verifies a release without
  relying on its source path, then atomically installs both the CLI and dashboard;
  piped execution never looks for `/home/<user>/manage.sh`.
- 2026-07-14: Dashboard HTTP routes, SSH kernel detection, Agent deployment, and
  lifecycle actions run inside the compiled CLI instead of a browser framework
  runtime or shell management tree.
- 2026-07-14: Node kernel updates use a real `PUT /api/cluster/nodes` handler,
  cluster updates use POST consistently, and Agent action routes call their
  matching operation rather than silently succeeding.
- 2026-07-14: Core reads and writes YAML directly, so production no longer needs
  an external YAML command-line tool.
- 2026-07-14: The dashboard health indicator renders safely outside its optional
  provider context, and navigation uses stable browser URLs.
- 2026-07-12: Runtime paths and state are independent of cwd and remain under
  `~/.config/miobridge`; configured binaries are resolved independently.
