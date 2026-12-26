#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="${MIOBRIDGE_RELEASE_VERSION:-${1:-}}"
OUTPUT_DIR="${MIOBRIDGE_RELEASE_DIR:-$ROOT_DIR/dist/cli-release}"
BUN_CMD="${MIOBRIDGE_BUN_CMD:-bun}"
CARGO_CMD="${MIOBRIDGE_CARGO_CMD:-cargo}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
[[ "$TARGET_DIR" = /* ]] || TARGET_DIR="$PWD/$TARGET_DIR"
DASHBOARD_PROVIDER_DIR="${MIOBRIDGE_DASHBOARD_PROVIDER_DIR:-}"
GENERATED_DASHBOARD_ROOT=""
AGENT_INSTALLER="${MIOBRIDGE_AGENT_INSTALLER:-$ROOT_DIR/scripts/install-agent.sh}"
CLI_INSTALLER="${MIOBRIDGE_CLI_INSTALLER:-$ROOT_DIR/scripts/install.sh}"

cleanup() {
  [[ -z "$GENERATED_DASHBOARD_ROOT" ]] || rm -rf "$GENERATED_DASHBOARD_ROOT"
}
trap cleanup EXIT

if [[ -z "$VERSION" ]]; then
  VERSION="$(awk -F'"' '/^version = "/ {print $2; exit}' "$ROOT_DIR/Cargo.toml")"
fi
if [[ -z "$VERSION" || ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
  echo "usage: $0 <version> (or set MIOBRIDGE_RELEASE_VERSION)" >&2
  exit 2
fi

need() { command -v "$1" >/dev/null 2>&1 || { echo "required command not found: $1" >&2; exit 1; }; }
need tar
if command -v sha256sum >/dev/null 2>&1; then
  checksum=(sha256sum)
else
  need shasum
  checksum=(shasum -a 256)
fi
need gzip
if [[ -f "$AGENT_INSTALLER" ]]; then
  sh -n "$AGENT_INSTALLER"
else
  echo "Agent installer not found: $AGENT_INSTALLER" >&2
  exit 1
fi
[[ -f "$CLI_INSTALLER" ]] || { echo "CLI installer not found: $CLI_INSTALLER" >&2; exit 1; }
sh -n "$CLI_INSTALLER"

build_native() {
  local target="$1" cli="$2" agent="$3"
  local packages=()
  [[ -n "$cli" ]] || packages+=(-p miobridge)
  [[ -n "$agent" ]] || packages+=(-p miobridge-agent)
  if (( ${#packages[@]} > 0 )); then
    need "$CARGO_CMD"
    MIOBRIDGE_BUILD_VERSION="$VERSION" "$CARGO_CMD" build \
      --locked --release --manifest-path "$ROOT_DIR/Cargo.toml" --target-dir "$TARGET_DIR" \
      --target "$target" --bins "${packages[@]}"
  fi
}

build_dashboard() {
  if [[ -n "$DASHBOARD_PROVIDER_DIR" ]]; then
    [[ -f "$DASHBOARD_PROVIDER_DIR/provider.json" && -f "$DASHBOARD_PROVIDER_DIR/artifact/index.html" ]] \
      || { echo "invalid dashboard provider: $DASHBOARD_PROVIDER_DIR" >&2; exit 1; }
    return
  fi
  "$BUN_CMD" run --cwd "$ROOT_DIR/packages/frontend" build
  GENERATED_DASHBOARD_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/miobridge-dashboard.XXXXXX")"
  MIOBRIDGE_DASHBOARD_VERSION="$VERSION" bash "$ROOT_DIR/scripts/package-dashboard-provider.sh" "$GENERATED_DASHBOARD_ROOT/provider"
  DASHBOARD_PROVIDER_DIR="$GENERATED_DASHBOARD_ROOT/provider"
}

X64=x86_64-unknown-linux-musl
ARM64=aarch64-unknown-linux-musl
if [[ -z "$DASHBOARD_PROVIDER_DIR" ]]; then need "$BUN_CMD"; fi
build_dashboard
build_native "$X64" "${MIOBRIDGE_BINARY_X64:-}" "${MIOBRIDGE_AGENT_BINARY_X64:-}"
build_native "$ARM64" "${MIOBRIDGE_BINARY_ARM64:-}" "${MIOBRIDGE_AGENT_BINARY_ARM64:-}"

mkdir -p "$OUTPUT_DIR"
rm -f \
  "$OUTPUT_DIR"/miobridge-"$VERSION"-linux-*.tar.gz \
  "$OUTPUT_DIR"/miobridge-agent-"$VERSION"-linux-*.gz \
  "$OUTPUT_DIR/install.sh" \
  "$OUTPUT_DIR/install-agent.sh" \
  "$OUTPUT_DIR/SHA256SUMS"

build_one() {
  local arch="$1" target="$2" override="$3"
  local stage archive binary
  stage="$(mktemp -d "${TMPDIR:-/tmp}/miobridge-release.XXXXXX")"
  archive="miobridge-$VERSION-linux-$arch.tar.gz"
  binary="$stage/miobridge"
  trap 'rm -rf "$stage"' RETURN

  cp "${override:-$TARGET_DIR/$target/release/miobridge}" "$binary"
  chmod 0755 "$binary"
  printf '%s\n' "$VERSION" > "$stage/VERSION"
  cp -R "$DASHBOARD_PROVIDER_DIR" "$stage/dashboard"
  cp "$ROOT_DIR/packages/core/resources/template.yaml" "$stage/template.yaml"
  # Normalize inputs so repeated packaging produces stable archives on GNU tar.
  find "$stage/dashboard" -exec touch -t 197001010000 {} + 2>/dev/null || true
  touch -t 197001010000 "$binary" "$stage/VERSION" "$stage/template.yaml" 2>/dev/null || true
  if tar --version 2>/dev/null | grep -q 'GNU tar'; then
    tar --sort=name --mtime='UTC 1970-01-01' --owner=0 --group=0 --numeric-owner -czf "$OUTPUT_DIR/$archive" -C "$stage" VERSION dashboard miobridge template.yaml
  else
    COPYFILE_DISABLE=1 tar -czf "$OUTPUT_DIR/$archive" -C "$stage" VERSION dashboard miobridge template.yaml
  fi
  rm -rf "$stage"
  trap - RETURN
}

build_one x64 "$X64" "${MIOBRIDGE_BINARY_X64:-}"
build_one arm64 "$ARM64" "${MIOBRIDGE_BINARY_ARM64:-}"

build_agent() {
  local arch="$1" target="$2" override="$3"
  local binary artifact
  binary="$(mktemp "${TMPDIR:-/tmp}/miobridge-agent.XXXXXX")"
  artifact="$OUTPUT_DIR/miobridge-agent-$VERSION-linux-$arch.gz"
  trap 'rm -f "$binary"' RETURN
  cp "${override:-$TARGET_DIR/$target/release/miobridge-agent}" "$binary"
  chmod 0755 "$binary"
  gzip -n -c "$binary" > "$artifact"
  rm -f "$binary"
  trap - RETURN
}

build_agent x64 "$X64" "${MIOBRIDGE_AGENT_BINARY_X64:-}"
build_agent arm64 "$ARM64" "${MIOBRIDGE_AGENT_BINARY_ARM64:-}"

cp "$CLI_INSTALLER" "$OUTPUT_DIR/install.sh"
chmod 0755 "$OUTPUT_DIR/install.sh"

if [[ -f "$AGENT_INSTALLER" ]]; then
  cp "$AGENT_INSTALLER" "$OUTPUT_DIR/install-agent.sh"
  chmod 0755 "$OUTPUT_DIR/install-agent.sh"
fi

(
  cd "$OUTPUT_DIR"
  checksum_files=(
    miobridge-"$VERSION"-linux-*.tar.gz
    miobridge-agent-"$VERSION"-linux-*.gz
  )
  checksum_files+=(install.sh)
  [[ ! -f install-agent.sh ]] || checksum_files+=(install-agent.sh)
  LC_ALL=C "${checksum[@]}" "${checksum_files[@]}" > SHA256SUMS
)
echo "CLI release $VERSION written to $OUTPUT_DIR"
