#!/usr/bin/env bash
# Run inside scripts/systemd-e2e.Dockerfile after its systemd PID 1 is ready.
set -euo pipefail

CLI_BINARY="${1:?usage: e2e-cli-systemd.sh /path/to/miobridge}"
PREVIOUS_CLI="${2:?missing previous-version fixture binary}"
TEST_USER="${MIOBRIDGE_E2E_USER:-miobridge-e2e}"
TEST_HOME="/home/$TEST_USER"
TEST_PORT="${MIOBRIDGE_E2E_PORT:-3000}"

fail() { echo "systemd E2E: $*" >&2; exit 1; }
run_as_user() {
  local uid
  uid="$(id -u "$TEST_USER")"
  runuser -u "$TEST_USER" -- env \
    HOME="$TEST_HOME" \
    XDG_RUNTIME_DIR="/run/user/$uid" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" \
    "$@"
}
wait_for() {
  local attempts="$1"; shift
  local attempt
  for attempt in $(seq 1 "$attempts"); do
    "$@" && return 0
    sleep 1
  done
  return 1
}

test "$(uname -s)" = Linux || fail "requires Linux"
test -x "$CLI_BINARY" || fail "missing compiled CLI: $CLI_BINARY"
systemctl is-system-running --wait || test "$(systemctl is-system-running)" = degraded || fail "systemd did not start"

useradd --create-home --shell /bin/bash "$TEST_USER"
install -d -m 0755 -o "$TEST_USER" -g "$TEST_USER" "$TEST_HOME/.local/bin"
install -m 0755 -o "$TEST_USER" -g "$TEST_USER" "$CLI_BINARY" "$TEST_HOME/.local/bin/miobridge"
loginctl enable-linger "$TEST_USER"
uid="$(id -u "$TEST_USER")"
wait_for 20 test -S "/run/user/$uid/bus" || fail "user systemd bus did not appear after enable-linger"

provider_dir="$TEST_HOME/.config/miobridge/dist/dashboard"
data_dir="$TEST_HOME/.config/miobridge/www"
# Exercise the provider from the same release archive as the CLI.
install -d -m 0755 -o "$TEST_USER" -g "$TEST_USER" "$provider_dir" "$data_dir"
cp -R "$(dirname "$CLI_BINARY")/dashboard/." "$provider_dir/"
printf 'proxies: []\n' > "$data_dir/clash.yaml"
# Older installations may have copies in the data directory or static web root.
for name in subscription.txt raw.txt; do
  printf 'retired subscription\n' > "$data_dir/$name"
  cp "$data_dir/$name" "$provider_dir/artifact/$name"
done
chown -R "$TEST_USER:$TEST_USER" "$TEST_HOME/.config"

# Separate invocations model a fresh shell after logout/reconnect. Linger keeps
# the user manager and service discoverable without a root service or PID file.
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard status --json > /tmp/status-before.json
grep -q '"state":"stopped"' /tmp/status-before.json || fail "expected initially stopped user service"
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard start
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard start
wait_for 20 curl -fsS "http://127.0.0.1:$TEST_PORT/health" >/dev/null || fail "provider never became healthy"
subscription_url="$(run_as_user "$TEST_HOME/.local/bin/miobridge" subscription url)"
subscription_query="${subscription_url#*\?}"
[[ "$subscription_query" == token=* ]] || fail "new install did not protect subscription URLs"
[[ "${subscription_url%%\?*}" == */clash.yaml ]] || fail "unexpected subscription path"
base_url="http://127.0.0.1:$TEST_PORT"
status="$(curl -sS -o /dev/null -w '%{http_code}' "$base_url/clash.yaml")"
[[ "$status" == 401 ]] || fail "anonymous Clash download returned $status"
curl -fsS "$base_url/clash.yaml?$subscription_query" | cmp - "$data_dir/clash.yaml" || fail "authenticated Clash download differs from published file"
for path in /subscription.txt /raw.txt; do
  for query in '' "?$subscription_query"; do
    status="$(curl -sS -o /dev/null -w '%{http_code}' "$base_url$path$query")"
    [[ "$status" == 404 ]] || fail "retired URL $path returned $status"
  done
done
status="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$TEST_PORT/api/status")"
[[ "$status" == 401 ]] || fail "unauthenticated management API was accessible"
# Verify repeated requests to the compiled runtime accept a standard scrypt hash.
run_as_user node - "$TEST_HOME/.config/miobridge/auth.yaml" <<'NODE'
const fs = require('node:fs');
const { randomBytes, scryptSync } = require('node:crypto');
const file = process.argv[2];
const auth = JSON.parse(fs.readFileSync(file, 'utf8'));
const salt = randomBytes(32);
auth.administrator = { username: 'systemd-test', salt: salt.toString('hex'),
  scrypt_hash: scryptSync('fixture-password', salt, 32, { N: 32768, r: 8, p: 3, maxmem: 64 * 1024 * 1024 }).toString('hex') };
fs.writeFileSync(file, JSON.stringify(auth));
NODE
for attempt in 1 2; do
  curl -fsS -H 'Content-Type: application/json' --data '{"username":"systemd-test","password":"fixture-password"}' \
    "http://127.0.0.1:$TEST_PORT/api/auth/login" >/dev/null || fail "compiled CLI rejected a valid administrator password"
done
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard status --json > /tmp/status-reconnect.json
grep -q '"state":"running"' /tmp/status-reconnect.json || fail "service not discoverable after reconnect"
grep -q '"linger":true' /tmp/status-reconnect.json || fail "status did not report linger"

# Simulate a previous installer/CLI replacing the executable while its old API
# still serves requests. Exercise both recovery commands and the legacy Agent
# failure callback against the real user manager, without contacting GitHub.
live_cli="$TEST_HOME/.local/bin/miobridge"
new_version="$("$CLI_BINARY" --version)"
old_version="$("$PREVIOUS_CLI" --version)"
test "$old_version" != "$new_version" || fail "fixture versions must differ"
health_version() {
  curl -fsS "$base_url/health" | node -pe 'JSON.parse(require("node:fs").readFileSync(0, "utf8")).version'
}
main_pid() { run_as_user systemctl --user show --property=MainPID --value miobridge-dashboard.service; }
replace_cli() {
  install -m 0755 -o "$TEST_USER" -g "$TEST_USER" "$1" "$live_cli.next"
  mv -f "$live_cli.next" "$live_cli"
}
for operation in start upgrade legacy-agent-failure; do
  # Each scenario deliberately restarts the same unit twice within its rate-limit window.
  run_as_user systemctl --user reset-failed miobridge-dashboard.service
  replace_cli "$PREVIOUS_CLI"
  run_as_user systemctl --user restart miobridge-dashboard.service
  wait_for 20 curl -fsS "$base_url/health" >/dev/null
  test "$(health_version)" = "$old_version" || fail "expected an old live Dashboard"
  previous_pid="$(main_pid)"
  replace_cli "$CLI_BINARY"
  run_as_user env MIOBRIDGE_CONFIG_DIR="$TEST_HOME/unrelated" MIOBRIDGE_VERSION="$new_version" "$live_cli" upgrade
  test "$(main_pid)" = "$previous_pid" || fail "changed another installation's Dashboard"
  case "$operation" in
    start) run_as_user "$live_cli" dashboard start ;;
    upgrade) run_as_user env MIOBRIDGE_VERSION="$new_version" "$live_cli" upgrade ;;
    legacy-agent-failure)
      # This fixture has no local Agent/node registration.
      if run_as_user "$live_cli" nodes upgrade-local; then fail "expected a local Agent error"; fi ;;
  esac
  test "$(health_version)" = "$new_version" || fail "$operation left the old API running"
  current_pid="$(main_pid)"
  test "$current_pid" != "$previous_pid" || fail "$operation did not switch executables"
  run_as_user env MIOBRIDGE_VERSION="$new_version" "$live_cli" upgrade
  run_as_user "$live_cli" dashboard start
  test "$(main_pid)" = "$current_pid" || fail "restarted an up-to-date Dashboard"
done
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard stop
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard stop
run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard status --json > /tmp/status-stopped.json
grep -q '"state":"stopped"' /tmp/status-stopped.json || fail "idempotent stop failed"

# A failed provider must direct operators to its user journal. Unit-level tests
# cover the stable broken-state payload; this proves real user-systemd guidance.
rm -rf "$provider_dir/artifact"
if run_as_user "$TEST_HOME/.local/bin/miobridge" dashboard start > /tmp/provider-failure.out 2>&1; then
  fail "broken provider unexpectedly started"
fi
grep -q 'journalctl --user -u miobridge-dashboard.service' /tmp/provider-failure.out || {
  cat /tmp/provider-failure.out >&2
  fail "provider failure omitted journal guidance"
}

# Removing only provider files leaves headless CLI/config ownership intact.
rm -rf "$provider_dir"
run_as_user "$TEST_HOME/.local/bin/miobridge" status --json > /tmp/headless-after-removal.json
grep -q '"clashExists":true' /tmp/headless-after-removal.json || fail "headless status did not find clash.yaml after provider removal"
test -d "$TEST_HOME/.config/miobridge" || fail "runtime base unexpectedly removed"
echo "Linux user-systemd dashboard E2E passed"
