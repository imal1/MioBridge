# Linux CLI and dashboard operations

`miobridge` is a self-contained Linux x64/arm64 command. It uses
`@miobridge/core` headlessly; no dashboard provider is needed for `update` or
`status`.

This is separate from the Vercel-hosted production dashboard. Vercel deployment
is documented in [DEPLOYMENT.md](./DEPLOYMENT.md).

## Install and upgrade

The only server-side shell entrypoint is the bootstrap installer:

```bash
curl -fsSL https://raw.githubusercontent.com/imal1/MioBridge/main/scripts/install.sh | bash
miobridge --version
miobridge auth init
miobridge dashboard url
```

As the Dashboard service user, enter the single administrator's username and password at the `auth init` prompts. Open the Dashboard's HTTPS address in your browser and sign in. To recover access later, run `miobridge auth reset-password` as the same user and enter the username and new password. The old password and existing browser sessions expire immediately.

The installer selects `linux-x64` for `x86_64`/`amd64` and `linux-arm64` for
`aarch64`/`arm64`, downloads the versioned archive and `SHA256SUMS` from its
GitHub Release, verifies SHA-256, then atomically installs
`~/.local/bin/miobridge` and the static dashboard under
`~/.config/miobridge/dist/dashboard`, then runs
`miobridge setup --yes --local-node` to install pinned runtime dependencies,
persist this server as the local node, and install the matching user-level Agent.
Agent deployment monitors only already-installed, readable protocol kernels and
never installs sing-box, Xray, or V2Ray as a side effect.
Pass `--no-local-node` to skip the local node and Agent. It needs `curl` or
`wget`, `tar`, and `sha256sum` (or `shasum`).
It does not require Git, Node.js, Bun, or a source checkout.

For a mirror, air-gapped staging server, or non-default binary directory:

```bash
sh install.sh --version 1.0.0 \
  --base-url https://mirror.example/miobridge/v1.0.0 \
  --install-dir "$HOME/.local/bin"
```

Failed download, checksum, extraction, or final replacement restores the
previous CLI and dashboard. After bootstrap, upgrade both through the binary:

```bash
miobridge upgrade
```

### Upgrading a Dashboard behind Nginx

1. Before upgrading, back up the active Dashboard site configuration outside Nginx's include directories and retain the password file. Keep the site's legacy Basic Auth active through the upgrade.
2. Make sure the HTTPS site proxies the Dashboard, including `/api/`. In its `location /`, use the following directives with the actual Dashboard port. MioBridge accepts `X-Forwarded-Proto` and `X-Real-IP` from a loopback peer. Nginx must overwrite `X-Real-IP` with the connecting client's address so each client IP gets its own login limit. Test and reload this configuration before upgrading.

   ```nginx
   proxy_pass http://127.0.0.1:3000;
   proxy_set_header Host $http_host;
   proxy_set_header X-Forwarded-Proto $scheme;
   proxy_set_header X-Real-IP $remote_addr;
   ```

3. Run `miobridge upgrade`. For a token-only installation, run `miobridge auth init` on the server. Existing Bearer clients and `/clash.yaml` links continue to work. For clients using the retired text subscriptions, import the URL printed by `miobridge subscription url`. While Basic Auth is still active, pass its prompt, sign in with the MioBridge account and confirm `/api/status` returns 200 in that browser. An anonymous request directly to `http://127.0.0.1:3000/api/status` must return 401. If the old site serves a temporary page, point it at the Dashboard under the existing Basic Auth before checking login. Test and reload the site configuration after any change.
4. Remove `auth_basic` and `auth_basic_user_file` from the Dashboard location. If it inherits Basic Auth, use `auth_basic off;` there. Keep TLS, proxy headers and other sites' access rules. Run `nginx -t` and reload the site's Nginx instance only if the test succeeds.
5. In a fresh private window, the HTTPS address must open the MioBridge username/password form. A fresh client must receive 200 for `/` and a JSON 401 for `/api/status`, both without `WWW-Authenticate`. Sign in again and check `/api/status` for 200. To roll back, restore the saved site configuration, test and reload the same instance, then verify the anonymous HTTPS request to `/` gets 401 with `WWW-Authenticate: Basic` again.

[Repeat the cutover in an isolated Nginx instance](testing/nginx-dashboard-auth.md)

## Headless commands and retained data

```bash
miobridge status --json
miobridge update
miobridge setup                              # interactively choose the local node
miobridge setup --yes --local-node           # non-interactive local-node profile
miobridge nodes configure --no-local-node    # remove the local-node profile
```

Fresh installs configure the current server as the local node by default. Pass
`install.sh --no-local-node` to opt out, or change the role later:

```bash
miobridge nodes configure
miobridge nodes configure --local-node
miobridge nodes configure --no-local-node
```

The local node is stored in `~/.config/miobridge/nodes.yaml` as an ordinary
node profile named 本机节点 (host `127.0.0.1`). It shows up in the dashboard
node list like any other node and uses the same Agent deployment workflow;
being created by default at install time is its only difference.

Runtime config, generated outputs, backups, logs, and managed tools belong
under `~/.config/miobridge` (or `MIOBRIDGE_CONFIG_DIR`). `status --json` emits
only one JSON object. `update` and `status` work with no provider directory.

Remove only the CLI binary with:

```bash
miobridge uninstall
```

This preserves `~/.config/miobridge`, including `config.yaml`, data, generated
subscriptions, logs, and backups.

To remove the CLI and the complete MioBridge runtime directory, including
configuration, generated data, dashboard assets, and managed dependencies:

```bash
miobridge uninstall --purge
```

## Managed dependencies

`miobridge setup` reports each required tool as `configured`, `managed`,
`PATH`, or `missing`. It asks before each managed download; refusing makes no
filesystem change.

| Tool | Required | Purpose | Managed location/source |
| --- | --- | --- | --- |
| mihomo | Yes | Generate Clash output | `~/.config/miobridge/bin`; pinned MetaCubeX GitHub Release |
| sing-box | No | Optional local source extraction | Existing configured path or `PATH` |

Exact versions, URLs, and SHA-256 values are reviewed source in
[`packages/cli/src/setup/catalog.ts`](../packages/cli/src/setup/catalog.ts).
Setup redacts credentials and query secrets from errors.

Explicit protocol-kernel installation invokes the corresponding upstream 233boy
`install.sh` directly. Maintenance actions always use the installed
`/usr/local/bin/<kernel>` wrapper directly first. When the installer or wrapper
explicitly reports insufficient/root permission, MioBridge retries the same
command with elevation. Protocol kernels have no separate rootless layout.

Remote Agent deployment follows the same layering: the CLI selects the
same-version x64/arm64 compressed Agent asset, verifies `SHA256SUMS`, and installs
the binary under the SSH user's home with a `systemctl --user` service. It needs
no sudo and does not install Bun, compile source, or install a protocol kernel.

For a manual child-node bootstrap, download `install-agent.sh` from the same
GitHub Release and an `agent.yaml` from the Dashboard deployment center:

```bash
scp agent.yaml child:/tmp/miobridge-agent.yaml
curl -fsSL https://github.com/imal1/miobridge/releases/latest/download/install-agent.sh \
  -o /tmp/install-agent.sh
sh /tmp/install-agent.sh --config /tmp/miobridge-agent.yaml
```

This installer owns only `~/.local/bin/miobridge-agent`,
`~/.config/miobridge-agent/agent.yaml`, and the user systemd service. It validates
the binary and config before replacement and rolls all three files back when
restart or local health verification fails. It never installs CLI, Dashboard,
Bun, mihomo, or protocol kernels. See [DEPLOYMENT.md](./DEPLOYMENT.md) for
independent parameter and mirror examples.

## Dashboard provider and systemd user service

Release archives already include the dashboard installed by `install.sh` and
updated by `miobridge upgrade`.

Provider layout is versioned by `provider.json`. The static provider declares
its artifact root and SPA fallback. The CLI handles `/api`, `/health`, and the
`/clash.yaml` subscription. The retired `/subscription.txt` and `/raw.txt` paths
return 404 even if files from a previous release are still on disk.

For persistent Linux service mode:

```bash
miobridge dashboard start
miobridge dashboard status --json
miobridge dashboard stop
```

`start` writes `~/.config/systemd/user/miobridge-dashboard.service` and starts
it with `systemctl --user`, then waits for `/health` before reporting success;
a failed unit is reset before retry. It asks before enabling systemd linger. Linger is
required to survive logout; non-interactive sessions receive this manual command:

```bash
sudo loginctl enable-linger "$USER"
```

No root system unit or PID-file fallback exists. The CLI refuses a conflicting
dashboard port. `miobridge uninstall` disables and removes the managed user unit,
then reloads systemd so no service points at a removed CLI. Inspect failures with:

```bash
journalctl --user -u miobridge-dashboard.service -f
```

## Troubleshooting

- `checksum verification failed`: do not retry with a modified archive. Obtain
  the exact archive and `SHA256SUMS` from the same trusted release or mirror.
- `Dashboard provider is not installed`: run `miobridge upgrade`, reinstall the
  matching release; headless `status` and `update` remain available.
- `systemd user manager is unavailable`: use foreground mode or Linux with a
  running user systemd manager. Containers and non-systemd systems are outside
  daemon-mode support.
- Dashboard exits after logout: enable linger, then run
  `miobridge dashboard start` again and inspect the user journal.
- Port occupied or provider crashes: stop conflict, then use the journal command
  printed by `dashboard status`.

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
The browser signs in with `POST /api/auth/login` and a JSON body containing `username` and `password`. A successful login issues a 24-hour HttpOnly, SameSite=Strict session cookie marked Secure over HTTPS. Automation can still use `Authorization: Bearer <admin-token>` or post `{"token":"<admin-token>"}` to the same login endpoint. `miobridge auth show` prints private tokens. Rotating the administrator token invalidates browser sessions. Rotating the separate subscription token requires updating client URLs.
