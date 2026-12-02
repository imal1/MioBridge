---
name: deployment-flow
description: Current deployment flow notes
metadata:
  type: project
---

# Deployment Flow

- Agent installation, upgrade and explicit repair close SSH before delayed public
  HMAC health/version acceptance. `nodes diagnose|repair|migrate-service` and the
  Dashboard expose diagnosis, repair and opt-in rollback-safe system-service
  migration. The system unit uses a specified non-root user with runtime files
  under that user's `~/.config/miobridge`; a validated service receipt selects
  subsequent upgrade, repair and uninstall behavior.
- Initialize the Dashboard administrator on the server with `miobridge auth init`.
  Before upgrading, configure same-host Nginx to overwrite `X-Real-IP` with
  `$remote_addr` on the loopback hop. Verify application login and anonymous API
  rejection through the HTTPS proxy before switching off legacy Basic Auth.
- Initialize the browser administrator with `miobridge auth init` as the Dashboard service user. On upgrades, verify application login through the existing HTTPS proxy before disabling the Dashboard site's Nginx Basic Auth. See `docs/DEPLOYMENT.md` for rollback.
- Production Dashboard is served by the installed CLI together with its
  same-origin control-plane API; a static frontend host is not authoritative.
- GitHub Actions is a CI gate only; it does not deploy and does not install or
  run Vercel CLI.
- Self-hosted Linux starts with the checksum-verifying `scripts/install.sh` and
  installs the CLI plus dashboard provider. Unless `--no-local-node` is selected,
  it also creates the local profile and bootstraps its checksum-covered user
  Agent; thereafter it uses only `miobridge` lifecycle commands.
- The CLI is the management layer; `mihomo` and the optional `sing-box` runtime
  remain separately discovered or checksum-verified managed binaries.
- Child Agent deployment selects a checksum-covered x64/arm64 binary from the
  matching MioBridge Release; child servers do not install Bun or compile source.
- Child nodes may bootstrap or repair only the Agent with the release
  `install-agent.sh`; it validates `agent.yaml`, installs under the current user's
  home with a user systemd unit, health-checks locally, and rolls
  binary/config/unit back together without sudo.
- Child deployment detects every supported kernel and monitors only the selected,
  installed, readable set. It never installs a protocol kernel during Agent
  deployment; kernel installation is a separate explicit operation.
- New nodes persist as empty-kernel drafts; a successful deployment commits the
  selected kernels. Deployment IDs prevent stale jobs from overwriting newer
  node state or progress.
- Remote Agent config and user systemd unit replacement use checked same-directory
  temporary files and atomic moves in the SSH user's home.
- SSH detection, deployment, Agent lifecycle, and kernel actions are CLI runtime
  adapters behind the dashboard API; they do not invoke a local management script.
- The persisted `local` node uses the same user-level deployment tasks and later
  UI flows as child nodes, but its command transport executes locally instead of
  requiring loopback SSH credentials.
- 233boy installation and maintenance run the upstream installer/global wrapper
  directly first, then retry the identical command with elevation only when the
  output explicitly reports insufficient/root permission. Protocol kernels keep
  one system layout; Agent and mihomo remain user-level and never request sudo.
- Self-upgrade rewrites the managed Dashboard user unit before daemon reload and
  restart, so legacy unit-template settings do not survive a binary upgrade.
- Dashboard daemon start waits for `/health`; stop, uninstall, and process
  shutdown clean up the user unit and open SSE connections before exit.

- 2026-11-08: Default onboarding preflights SSH, installs/verifies a controller SSH key, installs Agent, detects/adopts kernels and generates subscriptions. Root bootstrap secrets expire after 30 minutes. Installation starts Dashboard unless --no-start; upgrade includes local Agent; uninstall removes its service. Remote mihomo is unsupported.
