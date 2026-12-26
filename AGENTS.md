# AGENTS.md

Keep this file small. It is loaded often.

## Project

MioBridge is a Rust subscription converter with a TypeScript Vite dashboard in
`packages/frontend/`. The self-hosted runtime is the Linux CLI in `packages/cli/`.
`packages/core/` owns framework-independent behavior.

Follow the [Matt workflow](CLAUDE.md#agent-skills) for terminology, ADRs, specs, and issue triage. Operators use the [project manual](README.md).

## Architecture Rules

- Framework-independent backend logic lives in `packages/core`; expose it through
  explicit `miobridge_core` exports and the `MioBridgeCore` facade. Keep the
  `@miobridge/core` package type-only for the dashboard. `packages/protocol`
  owns wire types and request signing shared with the standalone Agent.
- `packages/cli` is the Linux composition root and owns setup, subscription,
  status, dashboard lifecycle, upgrade, and uninstall commands.
- `agent` is distributed as checksum-covered Linux x64/arm64 release binaries;
  child servers never install Bun or compile Agent source.
- Server operations after bootstrap must be exposed through the `miobridge`
  binary, not new management shell scripts. `scripts/install-agent.sh` is the
  one child-node Agent bootstrap exception.
- Runtime config/data/logs/backups live under `~/.config/miobridge`, independent
  of cwd. Config is `~/.config/miobridge/config.yaml`.
- External binaries are `mihomo` and optionally `sing-box`; prefer
  `~/.config/miobridge/bin/`, then repo `bin/`, then PATH.
- The main node publishes one subscription at `/clash.yaml`. Keep `/health` public
  and return 404 for retired `/raw.txt` and `/subscription.txt` paths on upgrades.
- External sources accept plain node links, Base64 subscriptions, and Clash YAML.
  Child nodes only run the Agent/kernel and expose source URLs.
- Normal remote Agent checks use public `http://<host>:<agentPort>` plus HMAC.
  SSH is for deployment/diagnosis only.

## Commands

```bash
bun install
bun run dev                 # packages/frontend Vite dev server
bun run build               # Vite dashboard build
bun run lint                # oxlint packages/frontend/src
bun run typecheck           # frontend TypeScript check
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo build --release --locked -p miobridge -p miobridge-agent
bun run e2e:typecheck
bun run e2e                # isolated Playwright Dashboard suite
bun run --cwd packages/frontend test
bun run cli:release         # Linux musl targets and frontend build
```

Do not run root `npx tsc --noEmit`; use the frontend, CLI, and core workspace commands.

## Deployment Notes

- `scripts/install.sh` is the sole server bootstrap shell and installs a verified
  release CLI to `~/.local/bin/miobridge` plus its static dashboard provider.
- `scripts/install-agent.sh` bootstraps only the release Agent binary, config,
  and systemd unit on a child node; it never installs CLI, Bun, or kernels.
- After bootstrap, lifecycle operations use `miobridge` commands only.
- Release archives, Agent binaries, and checksums are produced by
  `scripts/package-cli-release.sh`.

## UI

Use the existing Botanical Garden design tokens from
`packages/frontend/src/styles/globals.css`. Avoid hard-coded colors and Tailwind gray
palette classes in components; prefer CSS variables and existing UI patterns.

## Regression contracts

- Cache raw Agent sources. Apply the current node's region and proxy settings when collecting the result, including in-flight, memory and offline cache hits. The CLI and browser fixtures share the node proxy validator.
- Persist config and state with atomic writes and process-safe locks. Preserve last-good nodes and the published subscription when collection or conversion fails. Replacing or disabling an upstream invalidates in-flight work for its previous revision.
- Keep deployment jobs scoped to the node, component and deployment ID. A retried job reuses the node record. Treat service receipts as the authority for repair or migration, and retain the SSH credential reference separately from the node profile.
- Keep cluster management writes with their owning workflow. Restore task progress after refresh and expose failures through the task log. Route frontend requests through the shared API client.
- Run browser tests on loopback with isolated state and reports. Exercise real CLI HTTP routes with deterministic substitutes for remote operations. Run Dashboard E2E when explicitly requested.
- Use Cargo's locked Linux musl targets for release binaries. Only legacy Bun baselines need `--external cpu-features` when hand-compiling the CLI.
