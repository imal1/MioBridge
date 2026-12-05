# MioBridge

[Quick start (中文)](docs/QUICKSTART.zh-CN.md) · [Self-hosting](docs/DEPLOYMENT.md) · [FAQ (中文)](docs/FAQ.zh-CN.md)

Dashboard APIs require an administrator session or Bearer token (`miobridge auth show`). New installs protect subscriptions with a separate token (`miobridge subscription url --qr`); `/health` stays public. Legacy installs prompt before enabling subscription protection.

[简体中文](./README.zh-CN.md)

> A distributed subscription converter and control plane powered by mihomo.
> MioBridge aggregates sing-box, Xray, and V2Ray node sources into
> one Clash/mihomo subscription with a SPA dashboard, remote Agent support,
> and a single-binary Linux CLI.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/imal1/MioBridge/main/scripts/install.sh | bash
```

The bootstrap installs the verified Linux CLI, static dashboard, and pinned
runtime dependencies. By default it registers this server as the local node and
installs the matching user-level Agent. The Agent monitors only protocol kernels
that are already installed and readable; deploying it never installs sing-box,
Xray, or V2Ray. Pass `--no-local-node` to skip the local node and Agent. It does
not clone or build the source tree. Runtime files live under
`~/.config/miobridge/`.

On the server, run `miobridge auth init` and enter the administrator username and password at the prompts. Open the Dashboard over HTTPS and sign in with that account. For an existing token-only installation, run `miobridge upgrade` first. Keep any Nginx Basic Auth in place until you have signed in and opened a protected page. [Upgrade and proxy cutover](docs/CLI.md#upgrading-a-dashboard-behind-nginx)

Click the MioBridge version at the bottom of the desktop sidebar or in the mobile header to check for an update. Confirm the target version to upgrade, then reopen the same dialog to see progress, logs, and the version running after restart.

## Dashboard 模板与外部线路

在 Dashboard 的「管理 → 外部订阅源」添加上游 URL 或粘贴一批节点链接，在对应卡片点击「更新」。要发布本站订阅，在「订阅」页点击「生成订阅」。刷新只更新该来源的线路清单与检测状态。主控通过每条可检测的线路访问固定测试地址，预期 HTTP 204；无法执行检测时显示「未检测」。同名线路可分别勾选。上游仅轮换密码或 UUID 时保留已有选择，确认删除的线路从清单和组成员中移除。上游只返回部分可解析内容时，页面显示原因，并保留上次有效清单。

「管理 → 订阅模板」读取已有的受管服务器采集快照和外部源清单。按来源或单条勾选线路，从已选线路中设置策略组成员，再选择规则包和目标。规则包的「查看内容」显示具体规则。单条例外优先，兜底规则最后匹配。实测连通的外部线路默认勾选，手动选择会跨刷新保留；点击「恢复自动」可重新跟随检测结果。重置策略组会用系统预置覆盖当前全部组，保存后生效。空组会原样保留；mihomo 客户端可显示内核自带的占位项 `COMPATIBLE`。

打开页面和「校验并预览」均只读。点击「保存模板」时，主控以服务器最新的 `template.user.yaml` 为底稿；文件缺失或 YAML 无效时才使用系统模板。页面只维护节点、策略组和规则，保留 DNS 等其他字段及其缺省状态。「保存并更新订阅」保存后立即创建生成任务；生成失败时客户端仍可使用上一份成功发布的订阅。

外部源抓取限时 10 秒。失败时只复用最近成功发布且在 72 小时内的该源线路。

## CLI

```bash
miobridge update              # refresh subscription
miobridge status --json       # print service status
miobridge dashboard start     # serve dashboard + API on :3000
miobridge dashboard stop      # stop the dashboard server
miobridge dashboard status    # check if dashboard is running
miobridge upgrade             # install the latest verified CLI release
miobridge --help              # list all commands
```

The `dashboard` command starts a single process that serves the static Vite
SPA and API routes. It needs no Node.js runtime or separate web server.

## Uninstall

```bash
miobridge dashboard stop
miobridge uninstall           # preserve config, data, logs, and backups
miobridge uninstall --purge   # also remove config, data, and managed dependencies
```

## Development

```bash
git clone https://github.com/imal1/MioBridge.git
cd MioBridge
bun install

# Terminal 1: dashboard (Vite dev server, port 5173)
bun run dev

# Terminal 2 from the repository root: CLI server (port 3000)
bun run core:build
bun packages/cli/src/main.ts dashboard foreground

# Tests
bun run core:test
bun run cli:test
bun run --cwd packages/frontend test
bun run --cwd agent test
```

## Stack

| Layer | Tech |
| --- | --- |
| CLI | Bun-compiled single binary |
| Core | `@miobridge/core` (headless config, state, conversion, artifacts) |
| Dashboard | Vite React SPA, React Router, Botanical Garden tokens |
| Conversion | mihomo |
| Agent | Bun-compiled remote node service |
| Config | YAML under `~/.config/miobridge/` |

## Public Endpoints

| Endpoint | Purpose |
| --- | --- |
| `/` | SPA dashboard |
| `/health` | health check |
| `/api/status` | service status |
| `POST /api/update` | authenticated subscription refresh; GET returns 405 |
| `/api/convert` | convert supplied subscription content |
| `/clash.yaml` | Clash/mihomo subscription |

## Project Layout

```text
packages/cli/                CLI binary, dashboard server, HTTP and SSH adapters
packages/core/               headless config, state, conversion, artifacts
packages/frontend/            Vite React SPA (static bundle consumed by CLI)
agent/                       remote node Agent
scripts/                     installer, release packaging, and E2E helpers
docs/                        deployment and operations documentation
```

`MioBridgeCore` is the headless composition facade. The CLI server wraps it
with thin HTTP adapters and serves the static Vite bundle from `packages/frontend/dist/`.
The dashboard is a browser-only SPA that talks to the CLI over typed HTTP
clients. The CLI binary owns the API and static-file server.

## Multi-kernel Agents

The node detail's **Agent** tab offers repeatable diagnostics, explicit repair,
and optional migration to a system service. The CLI exposes the same operations:

```bash
miobridge nodes diagnose <node-id> --json
miobridge nodes repair <node-id>
miobridge nodes migrate-service <node-id> --user <existing-non-root-user>
```

Diagnostics distinguish SSH access, Linger, service enablement/running state,
restart count, version and public health. Repair closes SSH and independently
verifies health/version after a stabilization period. System-service migration
requires root or sudo, validates a candidate on a temporary loopback port before
handover, and rolls back failed acceptance. Runtime files belong under the chosen
user's `~/.config/miobridge/`; subsequent operations detect the service mode.
Older Agents without loopback candidate support must be upgraded first. Existing
nodes are never migrated automatically.

Heartbeats show fluctuating, abnormal and offline after 1, 3 and 5 consecutive
failures. Two consecutive successes restore online status while preserving the
last failure reason and time.

Adding a server runs SSH preflight and confirms the host fingerprint. The default flow installs
Agent, detects existing protocol kernels, adopts them and generates the subscription. If none
are found, choose a kernel to install or finish later. Disable the automatic flow to save only
the server record. Editing a record does not reinstall components.

Protocol-kernel lifecycle operations delegate to the upstream 233boy
management scripts (`233boy/sing-box`, `233boy/Xray`, and `233boy/v2ray`).
MioBridge detects the management wrapper at `/usr/local/bin/<kernel>` and uses
the script-managed configuration under `/etc/<kernel>`; a bare upstream core
binary is not treated as a compatible source provider because it has no
`url [name]` command. First installation always invokes the corresponding
upstream `install.sh` directly, while maintenance always calls the global
wrapper directly first. If the upstream installer or wrapper explicitly reports
that root permission is required, MioBridge retries the same command with
elevation; there is no separate rootless kernel layout.

The CLI selects a same-version x64/arm64 Agent Release asset for the child,
verifies it against `SHA256SUMS`, and installs it under the SSH user's home with
a `systemctl --user` service. This requires no sudo, Git, Bun, or source build.

The Agent config uses an ordered `kernels` list, so one child can publish
structured sources from several runtimes:

```yaml
kernels:
  - type: xray
    configPath: /etc/xray/config.json
  - type: v2ray
    configPath: /etc/v2ray/config.json
```

Detection, monitoring, and health are separate states. Detection means an
executable was found; monitoring means the kernel was selected in the Agent
config; health means its configuration files were readable and its sources
could be extracted. The dashboard reports these states, configuration paths,
errors, and proxy counts independently for every supported kernel.

By default, the Clash subscription prefixes managed proxy names with the child
node's `location`. If names collide, MioBridge appends a numeric suffix and
uses the final names in the local template's policy groups.

### External subscription sources

Open **管理 → 外部订阅源** (Manage → External sources), add an upstream HTTP(S) URL, then click **更新订阅** (Update subscription) on that page or on the Subscription home page. MioBridge accepts plain node links, Base64 subscriptions and the `proxies` list in Clash YAML. Both manual and scheduled generation collect enabled sources. The source list shows the last successful refresh, node count and whether generation reused cached nodes.

On **订阅** (Subscription), copy the `/clash.yaml` URL into your Clash/mihomo client. If your client used `/raw.txt` or `/subscription.txt` before the upgrade, replace that URL with the one shown here. After disabling or deleting an upstream, generate again to remove nodes unique to that source from `clash.yaml`.

### Subscription endpoint: domain, SNI, and certificate verification

The 233boy management scripts export share links by public IP and always add
skip-verification parameters. After installing a real domain certificate on the
kernel, open **Overview → 订阅出口** in the node detail and set the node's
connection domain, TLS SNI, certificate verification policy, and subscription
display name. The settings are stored in the main node's
`~/.config/miobridge/nodes.yaml` and applied to `clash.yaml` on every subscription update, so neither an update nor a
dashboard restart restores the old values. Nothing on the child node, in the
233boy scripts, or in generated artifacts needs to be edited.

```yaml
nodes:
  - id: ht
    host: 203.0.113.7            # Agent management address; never changed by these settings
    proxy:
      server: ht.example.com     # address clients connect to
      sni: ht.example.com        # TLS server name
      certVerify: strict         # strict → skip-cert-verify: false; insecure → self-signed
      protocols: [trojan, hysteria2]   # optional; defaults to every protocol of the node
      displayName: HT            # exported as "HT Trojan", "HT Hysteria2"
```

Every field is an explicit choice and an empty field keeps the kernel-reported
value: MioBridge never treats a configured `server_name` as proof that the
certificate is trusted. `sni` and `certVerify` apply only to certificate-based
TLS protocols (Trojan, Hysteria2, TUIC, VLESS/VMess over TLS); Reality and
plaintext protocols are left alone, and ports, passwords, and all other
parameters keep their original values. The display name is written to both the
Clash proxies and the template policy-group references. The API is the `proxy`
field of `PATCH /api/cluster/nodes/{id}`; send `null` to clear it.

On a server without a browser, use the CLI for the same settings. It edits field
by field: only the options you pass change, an empty value (or
`--cert-verify inherit`, `--protocols all`) clears one field, and `--clear`
removes everything. Without options it prints the current settings next to the
Agent management address, which it never changes.

```bash
miobridge nodes proxy ht --server ht.example.com --sni ht.example.com \
  --cert-verify strict --protocols trojan,hysteria2 --name HT
miobridge nodes proxy ht --json     # show the current settings
miobridge update --json             # regenerate clash.yaml
```

## Network & Reverse Proxy

When exposing the Dashboard behind Nginx, use a pure reverse proxy and let MioBridge serve both the static SPA and API routes directly:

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

Do not serve the frontend artifact directory directly with `root`/`alias`, do not enable `proxy_cache`, and do not add separate location rules that intercept or override cache headers for `.html`, `.js`, or `.css` assets. MioBridge already sends strict no-cache headers (`Cache-Control: no-cache, no-store, must-revalidate`, `Pragma: no-cache`, `Expires: 0`, `X-Accel-Expires: 0`) for HTML and immutable cache headers for content-hashed Vite bundles.

To mount the Dashboard under a subpath (for example `/miobridge/`), strip the prefix with a trailing slash on `proxy_pass` and pass `X-Forwarded-Prefix`:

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

When `X-Forwarded-Prefix` comes from a trusted local loopback proxy, MioBridge automatically injects `<meta name="miobridge-base">`, rewrites HTML asset/favicon URLs, resolves lazy chunks and frontend API/SSE routes under that prefix, and scopes the session cookie to `Path=/miobridge`.

## Operations

```bash
curl -fsS http://localhost:3000/health
miobridge status --json
```

For troubleshooting, see [TROUBLESHOOTING.md](./TROUBLESHOOTING.md).

## License

MIT
