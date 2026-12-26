//! Run the real release and bootstrap entry points inside temporary homes.
//! Every command that could touch a service, network or system path is a local
//! stand-in. The real compressors, checksums, tar reader and shell still run.
#![cfg(unix)]

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

const RELEASE: &str = "1.2.3-rc.2";
const CLI_STUB: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FIXTURE/cli.log"
case "$1 ${2:-}" in
  'setup --yes') [ -z "$FAIL_SETUP" ] ;;
  'dashboard url') echo http://127.0.0.1:3000 ;;
  'nodes agent-config')
    [ "$3" = --output ]
    cp "$FIXTURE/agent.yaml" "$4" ;;
  'upgrade ') [ "$MIOBRIDGE_VERSION" = "$EXPECTED_RELEASE" ] ;;
esac
"#;
const AGENT_STUB: &str = r#"#!/bin/sh
set -eu
case "$1" in
  --version) echo "$REPORTED_AGENT_VERSION" ;;
  --check-config)
    [ -n "$2" ] && [ -s "$2" ] || exit 1
    cp "$2" "$FIXTURE/checked.yaml"
    [ -z "$FAIL_CHECK" ] ;;
  *) exit 42 ;;
esac
"#;
const CLIENT: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FIXTURE/requests.log"
case "$1" in
  -fsSL)
    [ "$4" = https://api.github.com/repos/imal1/miobridge/releases/latest ] || exit 10
    printf '{"tag_name":"v%s"}\n' "$EXPECTED_RELEASE" ;;
  -fsS)
    [ "$2" = "http://127.0.0.1:$EXPECTED_PORT/health" ] && [ -z "$FAIL_HEALTH" ] ;;
  -fL)
    [ "$4" = -o ] || exit 11
    case "$6" in
      https://github.com/imal1/miobridge/releases/download/v"$EXPECTED_RELEASE"/*|https://artifacts.test/*)
        cp "$FIXTURE/dist/$(basename "$6")" "$5" ;;
      *) exit 12 ;;
    esac ;;
  *) exit 13 ;;
esac
"#;
const SYSTEMCTL: &str = r#"#!/bin/sh
set -eu
[ "$1" = --user ] || exit 1
shift
echo "$*" >> "$FIXTURE/systemd.log"
case "$1" in
  show-environment) [ -z "$NO_SESSION" ] ;;
  is-active) [ -f "$FIXTURE/active" ] ;;
  restart)
    if [ -n "$FAIL_RESTART" ] && [ ! -f "$FIXTURE/failed" ]; then
      touch "$FIXTURE/failed"
      exit 1
    fi
    touch "$FIXTURE/active" ;;
  stop) rm -f "$FIXTURE/active" ;;
  enable|daemon-reload|disable) ;;
  *) exit 14 ;;
esac
"#;
const LOGINCTL: &str = r#"#!/bin/sh
set -eu
echo "$*" >> "$FIXTURE/login.log"
case "$1" in
  show-user) if [ -f "$FIXTURE/linger" ]; then echo yes; else echo no; fi ;;
  --no-ask-password)
    [ "$2" = "enable-linger" ] && [ -z "$DENY_LINGER" ] || exit 1
    touch "$FIXTURE/linger" ;;
  *) exit 15 ;;
esac
"#;
const CONFIG: &str =
    "node:\n  id: remote\n  name: Remote\n  secret: fixture\nkernels: []\nport: 3159\n";
const CLI: &str = "home/.local/bin/miobridge";
const CLI_DATA: &str = "home/.config/miobridge";
const AGENT: &str = "home/.local/bin/miobridge-agent";
const AGENT_DATA: &str = "home/.config/miobridge-agent/agent.yaml";
const UNIT: &str = "home/.config/systemd/user/miobridge-agent.service";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn run(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).output().unwrap()
}

fn success(command: &mut Command) -> String {
    let output = run(command);
    assert!(
        output.status.success(),
        "{command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(command: &mut Command, message: &str) -> Output {
    let output = run(command);
    assert!(!output.status.success(), "succeeded: {command:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(message),
        "expected {message:?}, received {stderr:?}"
    );
    output
}

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        for dir in ["home", "bin", "tmp", "assets/artifact"] {
            fs::create_dir_all(fixture.path(dir)).unwrap();
        }
        fixture.write("assets/provider.json", r#"{"kind":"static"}"#);
        fixture.write("assets/artifact/index.html", "<main>Dashboard</main>");
        fixture.write("assets/artifact/index.js", "document.title = 'MioBridge'");
        fixture.write("agent.yaml", CONFIG);
        for arch in ["x64", "arm64"] {
            fixture.write(&format!("cli-{arch}"), &format!("{CLI_STUB}# {arch}\n"));
            fixture.write(&format!("agent-{arch}"), &format!("{AGENT_STUB}# {arch}\n"));
        }
        // The installer treats uid 0 differently. Pretend to run as an unprivileged
        // account even in a root CI container and fail any unexpected system link.
        for (name, stub) in [
            (
                "id",
                "#!/bin/sh\ncase $1 in -u) echo 1234;; -un) echo mio;; *) exit 1;; esac\n",
            ),
            (
                "uname",
                "#!/bin/sh\ncase $1 in -s) echo Linux;; -m) echo \"$FIXTURE_ARCH\";; *) exit 1;; esac\n",
            ),
            ("curl", CLIENT),
            ("systemctl", SYSTEMCTL),
            ("loginctl", LOGINCTL),
            ("ln", "#!/bin/sh\nexit 90\n"),
            ("wget", "#!/bin/sh\nexit 91\n"),
            ("sudo", "#!/bin/sh\nexit 92\n"),
            ("sleep", "#!/bin/sh\nexit 0\n"),
        ] {
            fixture.executable(name, stub);
        }
        fixture
    }

    fn packaged() -> Self {
        let fixture = Self::new();
        success(&mut fixture.package());
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.path(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn executable(&self, name: &str, script: &str) {
        let file = format!("bin/{name}");
        self.write(&file, script);
        fs::set_permissions(self.path(&file), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn mode(&self, file: &str) -> u32 {
        fs::metadata(self.path(file)).unwrap().permissions().mode() & 0o777
    }

    fn command(&self, shell: &str, script: &Path) -> Command {
        let mut command = Command::new(shell);
        command
            .arg(script)
            .current_dir(self.0.path())
            .env_clear()
            .env("LC_ALL", "C")
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/local/bin",
                    self.path("bin").display()
                ),
            )
            .env("FIXTURE", self.0.path())
            .env("FIXTURE_ARCH", "x86_64")
            .env("EXPECTED_RELEASE", RELEASE)
            .env("EXPECTED_PORT", "3159")
            .env("REPORTED_AGENT_VERSION", RELEASE);
        for unset in [
            "NO_SESSION",
            "DENY_LINGER",
            "FAIL_HEALTH",
            "FAIL_RESTART",
            "FAIL_SETUP",
            "FAIL_CHECK",
        ] {
            command.env(unset, "");
        }
        command
    }

    fn package(&self) -> Command {
        let mut command = self.command("bash", &workspace().join("scripts/package-cli-release.sh"));
        command
            .env("MIOBRIDGE_RELEASE_DIR", self.path("dist"))
            .env("MIOBRIDGE_RELEASE_VERSION", RELEASE)
            .env("MIOBRIDGE_DASHBOARD_PROVIDER_DIR", self.path("assets"))
            .env("MIOBRIDGE_BUN_CMD", self.path("not-a-runtime"))
            .env("MIOBRIDGE_CARGO_CMD", self.path("no-compiler-expected"));
        for arch in ["x64", "arm64"] {
            let suffix = arch.to_ascii_uppercase();
            command.env(
                format!("MIOBRIDGE_BINARY_{suffix}"),
                self.path(&format!("cli-{arch}")),
            );
            command.env(
                format!("MIOBRIDGE_AGENT_BINARY_{suffix}"),
                self.path(&format!("agent-{arch}")),
            );
        }
        command
    }

    fn installer(&self, agent: bool) -> Command {
        let path = if agent {
            "dist/install-agent.sh"
        } else {
            "dist/install.sh"
        };
        self.command("sh", &self.path(path))
    }

    fn with_config(&self) -> Command {
        let mut command = self.installer(true);
        command.args(["--config", "agent.yaml"]);
        command
    }

    fn assert_clean(&self) {
        assert_eq!(fs::read_dir(self.path("tmp")).unwrap().count(), 0);
        for dir in [
            "home/.local/bin",
            "home/.config/miobridge-agent",
            "home/.config/systemd/user",
            "home/.config/miobridge/dist",
        ] {
            if let Ok(items) = fs::read_dir(self.path(dir)) {
                for entry in items {
                    let name = entry.unwrap().file_name();
                    let text = name.to_string_lossy();
                    assert!(
                        !text.contains(".new.") && !text.contains(".old."),
                        "stale stage: {text}"
                    );
                }
            }
        }
    }
}
#[test]
fn package_is_complete_and_each_architecture_has_the_right_executables() {
    let fixture = Fixture::packaged();
    let mut expected = BTreeSet::from(["install.sh".to_owned(), "install-agent.sh".to_owned()]);
    for arch in ["x64", "arm64"] {
        let name = format!("miobridge-{RELEASE}-linux-{arch}.tar.gz");
        let bytes = fs::read(fixture.path(&format!("dist/{name}"))).unwrap();
        let mut archive = tar::Archive::new(GzDecoder::new(bytes.as_slice()));
        let mut content = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            if entry.header().entry_type().is_dir() {
                continue;
            }
            assert!(entry.header().entry_type().is_file());
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            if path == "miobridge" {
                assert_eq!(entry.header().mode().unwrap() & 0o777, 0o755);
            }
            let mut file = String::new();
            entry.read_to_string(&mut file).unwrap();
            assert!(content.insert(path, file).is_none());
        }
        assert_eq!(content["VERSION"].trim(), RELEASE);
        assert_eq!(content["miobridge"], fixture.read(&format!("cli-{arch}")));
        assert_eq!(
            content["template.yaml"],
            include_str!("../../core/resources/template.yaml")
        );
        for asset in ["provider.json", "artifact/index.html", "artifact/index.js"] {
            assert_eq!(
                content[&format!("dashboard/{asset}")],
                fixture.read(&format!("assets/{asset}"))
            );
        }
        assert_eq!(content.len(), 6);
        expected.insert(name);
        let agent_name = format!("miobridge-agent-{RELEASE}-linux-{arch}.gz");
        let bytes = fs::read(fixture.path(&format!("dist/{agent_name}"))).unwrap();
        let mut binary = String::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_string(&mut binary)
            .unwrap();
        assert_eq!(binary, fixture.read(&format!("agent-{arch}")));
        expected.insert(agent_name);
    }
    for installer in ["install.sh", "install-agent.sh"] {
        assert_eq!(fixture.mode(&format!("dist/{installer}")), 0o755);
        assert_eq!(
            fixture.read(&format!("dist/{installer}")),
            fs::read_to_string(workspace().join("scripts").join(installer)).unwrap()
        );
    }
    for line in fixture.read("dist/SHA256SUMS").lines() {
        let (digest, name) = line.split_once("  ").unwrap();
        assert!(
            expected.remove(name),
            "duplicate or unexpected asset {name}"
        );
        let contents = fs::read(fixture.path(&format!("dist/{name}"))).unwrap();
        assert_eq!(digest, hex::encode(Sha256::digest(contents)));
    }
    assert!(expected.is_empty());
    fixture.assert_clean();
}

#[test]
fn release_builds_only_missing_targets_with_a_pinned_version_and_lockfile() {
    let fixture = Fixture::new();
    fixture.executable(
        "cargo-builder",
        r#"#!/bin/sh
set -eu
echo "$MIOBRIDGE_BUILD_VERSION $*" >> "$FIXTURE/build.log"
target=
output=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --target) shift; target=$1 ;;
    --target-dir) shift; output=$1 ;;
    -p)
      shift
      dir=$output/$target/release
      mkdir -p "$dir"
      case "$target" in x86_64-*) arch=x64;; aarch64-*) arch=arm64;; *) exit 2;; esac
      case "$1" in miobridge) cp "$FIXTURE/cli-$arch" "$dir/$1";;
        miobridge-agent) cp "$FIXTURE/agent-$arch" "$dir/$1";;
        *) exit 3;; esac ;;
  esac
  shift
done
"#,
    );
    success(
        fixture
            .package()
            .env("MIOBRIDGE_CARGO_CMD", fixture.path("bin/cargo-builder"))
            .env("CARGO_TARGET_DIR", "isolated")
            .env_remove("MIOBRIDGE_BINARY_X64")
            .env_remove("MIOBRIDGE_BINARY_ARM64")
            .env_remove("MIOBRIDGE_AGENT_BINARY_ARM64"),
    );
    let log = fixture.read("build.log");
    let builds: Vec<_> = log.lines().collect();
    assert_eq!(builds.len(), 2);
    for invocation in &builds {
        assert!(invocation.starts_with(&format!(
            "{RELEASE} build --locked --release --manifest-path "
        )));
        assert!(invocation.contains("Cargo.toml --target-dir "));
        assert!(invocation.contains("/isolated --target "));
    }
    assert!(builds[0].ends_with("x86_64-unknown-linux-musl --bins -p miobridge"));
    assert!(
        builds[1].ends_with("aarch64-unknown-linux-musl --bins -p miobridge -p miobridge-agent")
    );
    fixture.assert_clean();
}

#[test]
fn rejects_bad_release_inputs_before_removing_an_existing_distribution() {
    let fixture = Fixture::packaged();
    let before = fixture.read("dist/SHA256SUMS");
    for version in ["1", "v1.2.3", "../1.2.3", "1.2.3/arch", "1.2.3 x"] {
        let output = failure(
            fixture.package().env("MIOBRIDGE_RELEASE_VERSION", version),
            "usage:",
        );
        assert_eq!(output.status.code(), Some(2));
    }
    for (key, message) in [
        ("MIOBRIDGE_AGENT_INSTALLER", "Agent installer not found"),
        ("MIOBRIDGE_CLI_INSTALLER", "CLI installer not found"),
        (
            "MIOBRIDGE_DASHBOARD_PROVIDER_DIR",
            "invalid dashboard provider",
        ),
    ] {
        failure(
            fixture.package().env(key, fixture.path("not-found")),
            message,
        );
    }
    failure(
        fixture.package().env_remove("MIOBRIDGE_BINARY_X64"),
        "required command not found",
    );
    assert_eq!(before, fixture.read("dist/SHA256SUMS"));
    fixture.assert_clean();
}

#[test]
fn bootstrap_installs_the_dashboard_and_template_without_requiring_a_language_runtime() {
    let fixture = Fixture::packaged();
    let result = success(
        fixture
            .installer(false)
            .env("FIXTURE_ARCH", "aarch64")
            .args([
                "--version",
                RELEASE,
                "--base-url",
                "https://artifacts.test",
                "--skip-setup",
            ]),
    );
    assert!(result.contains("MioBridge CLI 1.2.3-rc.2 installed at"));
    assert_eq!(fixture.mode(CLI), 0o755);
    assert_eq!(fixture.read(CLI), fixture.read("cli-arm64"));
    assert_eq!(
        fixture
            .read("home/.local/bin/.miobridge-cli-version")
            .trim(),
        RELEASE
    );
    assert_eq!(
        fixture.read(&format!("{CLI_DATA}/dist/dashboard/artifact/index.html")),
        fixture.read("assets/artifact/index.html")
    );
    assert_eq!(
        fixture.read(&format!("{CLI_DATA}/template.yaml")),
        include_str!("../../core/resources/template.yaml")
    );
    assert_eq!(fixture.read("cli.log"), "dashboard url\n");
    assert!(!fixture.path(AGENT).exists());
    assert!(!fixture.path("systemd.log").exists());
    assert!(!fixture.read("requests.log").contains("/releases/latest"));
    fixture.assert_clean();
}

#[test]
fn reinstall_preserves_user_files_and_reconciles_existing_dashboard_before_setup() {
    let fixture = Fixture::packaged();
    let contents = [
        ("config.yaml", "dashboard:\n  port: 4550\n"),
        ("template.yaml", "# existing\n"),
        ("template.user.yaml", "# custom\n"),
        ("data/clash.yaml", "proxies: []\n"),
    ];
    for (path, content) in contents {
        fixture.write(&format!("{CLI_DATA}/{path}"), content);
    }
    fixture.write(CLI, "old executable");
    fixture.write(
        &format!("{CLI_DATA}/dist/dashboard/retired.asset"),
        "deprecated",
    );
    success(fixture.installer(false).arg("--no-local-node"));
    assert_eq!(
        fixture.read("cli.log"),
        "upgrade\nsetup --yes --no-local-node\ndashboard start\ndashboard url\n"
    );
    for (path, content) in contents {
        assert_eq!(fixture.read(&format!("{CLI_DATA}/{path}")), content);
    }
    assert_eq!(
        fixture.read(&format!("{CLI_DATA}/template.yaml.new")),
        include_str!("../../core/resources/template.yaml")
    );
    assert!(
        !fixture
            .path(&format!("{CLI_DATA}/dist/dashboard/retired.asset"))
            .exists()
    );
    assert_eq!(fixture.read(CLI), fixture.read("cli-x64"));
    assert!(!fixture.path(AGENT).exists());
    fixture.assert_clean();
}

#[test]
fn setup_failure_keeps_installed_release_and_never_starts_incomplete_services() {
    let fixture = Fixture::packaged();
    for existing in [false, true] {
        fixture.write("cli.log", "");
        let output = failure(
            fixture.installer(false).env("FAIL_SETUP", "1"),
            "runtime dependency setup failed",
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("setup --yes --local-node"));
        assert_eq!(fixture.read(CLI), fixture.read("cli-x64"));
        let prefix = if existing { "upgrade\n" } else { "" };
        assert_eq!(
            fixture.read("cli.log"),
            format!("{prefix}setup --yes --local-node\n")
        );
        assert!(!fixture.path(AGENT).exists());
        fixture.assert_clean();
    }
}

#[test]
fn a_modified_release_cannot_replace_an_installed_cli_or_agent() {
    let fixture = Fixture::packaged();
    fixture.write(CLI, "trusted cli");
    fixture.write(AGENT, "trusted agent");
    for (agent, filename) in [
        (false, format!("miobridge-{RELEASE}-linux-x64.tar.gz")),
        (true, format!("miobridge-agent-{RELEASE}-linux-x64.gz")),
    ] {
        fixture.write(&format!("dist/{filename}"), "damaged download");
        failure(
            &mut fixture.installer(agent),
            "checksum verification failed",
        );
    }
    fixture.write("dist/SHA256SUMS", "");
    for agent in [false, true] {
        failure(&mut fixture.installer(agent), "checksum entry missing");
    }
    assert_eq!(fixture.read(CLI), "trusted cli");
    assert_eq!(fixture.read(AGENT), "trusted agent");
    assert!(!fixture.path("cli.log").exists());
    assert!(!fixture.path("checked.yaml").exists());
    fixture.assert_clean();
}
#[test]
fn local_node_bootstrap_uses_the_verified_installer_and_skips_start_when_requested() {
    let fixture = Fixture::packaged();
    let output = success(fixture.installer(false).arg("--no-start"));
    assert!(output.contains("Installing the local-node Agent"));
    let log = fixture.read("cli.log");
    assert!(log.starts_with("setup --yes --local-node\nnodes agent-config --output "));
    assert!(!log.contains("dashboard start") && !log.contains("update\n"));
    assert_eq!(fixture.read(AGENT_DATA), CONFIG);
    assert_eq!(fixture.mode(AGENT_DATA), 0o600);
    assert!(
        fixture
            .read("requests.log")
            .contains(&format!("v{RELEASE}/install-agent.sh"))
    );
    fixture.assert_clean();

    fixture.write(
        "dist/install-agent.sh",
        "#!/bin/sh\ntouch \"$FIXTURE/unverified\"\n",
    );
    failure(
        fixture.installer(false).arg("--no-start"),
        "checksum verification failed for install-agent.sh",
    );
    assert!(!fixture.path("unverified").exists());
    assert_eq!(fixture.read(AGENT_DATA), CONFIG);
    fixture.assert_clean();
}

#[test]
fn agent_installer_uses_the_user_service_and_preserves_existing_configuration_on_repair() {
    let fixture = Fixture::packaged();
    let output = success(fixture.with_config().env("FIXTURE_ARCH", "arm64"));
    assert!(output.contains("user systemd service: miobridge-agent (active)"));
    assert_eq!(fixture.read(AGENT), fixture.read("agent-arm64"));
    assert_eq!(fixture.read(AGENT_DATA), CONFIG);
    assert_eq!(fixture.read("checked.yaml"), CONFIG);
    assert_eq!(fixture.mode(AGENT), 0o755);
    assert_eq!(fixture.mode(AGENT_DATA), 0o600);
    assert_eq!(fixture.mode(UNIT), 0o644);
    let unit = fixture.read(UNIT);
    assert!(unit.contains(&format!(
        "ExecStart={} --config {}",
        fixture.path(AGENT).display(),
        fixture.path(AGENT_DATA).display()
    )));
    assert!(unit.contains("WantedBy=default.target"));
    assert!(!unit.contains("secret:"));
    assert!(!fixture.path(CLI).exists());
    assert!(!fixture.path(CLI_DATA).exists());
    let requests = fixture.read("requests.log");
    assert!(requests.contains("/releases/latest"));
    assert!(requests.contains(&format!("miobridge-agent-{RELEASE}-linux-arm64.gz")));
    assert!(requests.contains("http://127.0.0.1:3159/health"));
    assert!(
        fixture
            .read("systemd.log")
            .contains("daemon-reload\nenable miobridge-agent\nrestart miobridge-agent\n")
    );
    assert!(
        fixture
            .read("login.log")
            .contains("--no-ask-password enable-linger mio")
    );

    fixture.write(AGENT_DATA, &CONFIG.replace("Remote", "Custom"));
    success(
        fixture
            .installer(true)
            .env("FIXTURE_ARCH", "arm64")
            .env("REPORTED_AGENT_VERSION", format!("v{RELEASE}")),
    );
    assert_eq!(fixture.read(AGENT_DATA), CONFIG.replace("Remote", "Custom"));
    assert_eq!(fixture.read(UNIT), unit);
    assert_eq!(
        fixture.read("login.log").matches("enable-linger").count(),
        1
    );
    fixture.assert_clean();
}

#[test]
fn independent_agent_config_quotes_secrets_and_accepts_optional_kernel_paths() {
    let fixture = Fixture::packaged();
    let name = "edge: \"华东\"";
    let secret = "one-\"two\"\\three";
    fixture.write("node.secret", &format!("{secret}\n"));
    for with_kernel in [false, true] {
        let mut command = fixture.installer(true);
        command
            .args([
                "--node-id",
                "edge",
                "--node-name",
                name,
                "--secret-file",
                "node.secret",
                "--port",
                "4444",
            ])
            .env("EXPECTED_PORT", "4444");
        if with_kernel {
            command.args([
                "--kernel",
                "sing-box:/etc/sing-box/config.json",
                "--kernel",
                "xray:/data/xray config.json",
            ]);
        }
        let stdout = success(&mut command);
        let raw = fixture.read(AGENT_DATA);
        let actual: serde_json::Value = serde_yaml_ng::from_str(&raw).unwrap();
        assert_eq!(actual["node"]["secret"], secret);
        assert_eq!(actual["node"]["name"], name);
        assert_eq!(actual["node"]["id"], "edge");
        assert_eq!(actual["port"], 4444);
        assert_eq!(fixture.read("checked.yaml"), raw);
        assert!(!stdout.contains(secret));
        assert!(!fixture.read("requests.log").contains(secret));
        if with_kernel {
            assert_eq!(
                actual["kernels"],
                serde_json::json!([
                    {"type":"sing-box","configPath":"/etc/sing-box/config.json"},
                    {"type":"xray","configPath":"/data/xray config.json"}
                ])
            );
        } else {
            assert_eq!(actual["kernels"], serde_json::json!([]));
        }
        fixture.assert_clean();
    }
}

#[test]
fn invalid_agent_parameters_and_environment_fail_without_creating_a_service() {
    let fixture = Fixture::packaged();
    failure(
        fixture.installer(true).args(["--secret", "sensitive"]),
        "use --secret-file",
    );
    failure(
        fixture.installer(true).env("NO_SESSION", "yes"),
        "user systemd is unavailable",
    );
    failure(
        fixture.installer(true).env("DENY_LINGER", "yes"),
        "sudo loginctl enable-linger mio",
    );
    failure(
        fixture.installer(true).env("FIXTURE_ARCH", "i686"),
        "unsupported Linux architecture",
    );
    assert!(!fixture.path("requests.log").exists());
    failure(
        &mut fixture.installer(true),
        "first Agent installation requires",
    );
    failure(
        fixture.with_config().args(["--port", "3001"]),
        "cannot be combined",
    );
    failure(
        fixture.with_config().env("REPORTED_AGENT_VERSION", "0.0.1"),
        "Agent version mismatch",
    );
    failure(
        fixture.installer(true).args(["--port", "65536"]),
        "invalid Agent port",
    );
    failure(
        fixture.installer(true).args(["--node-id", "edge"]),
        "required together",
    );
    fixture.write("key", "a\nb\n");
    failure(
        fixture.installer(true).args([
            "--node-id",
            "edge",
            "--node-name",
            "Edge",
            "--secret-file",
            "key",
        ]),
        "secret file must contain exactly one line",
    );
    let output = run(fixture.with_config().env("FAIL_CHECK", "yes"));
    assert!(!output.status.success());
    assert!(!fixture.path(AGENT).exists() && !fixture.path(AGENT_DATA).exists());
    assert!(!fixture.path(UNIT).exists());
    assert!(!fixture.read("systemd.log").contains("daemon-reload"));
    fixture.assert_clean();
}

#[test]
fn agent_rolls_back_all_files_and_previous_service_on_activation_or_health_failure() {
    let fixture = Fixture::packaged();
    fixture.write(AGENT, "old agent");
    fixture.write(AGENT_DATA, "old config");
    fixture.write(UNIT, "old service");
    fixture.write("active", "");
    for (key, reason) in [
        ("FAIL_RESTART", "systemd activation failed"),
        ("FAIL_HEALTH", "health check failed"),
    ] {
        fixture.write("systemd.log", "");
        let output = failure(fixture.with_config().env(key, "yes"), reason);
        assert!(String::from_utf8_lossy(&output.stderr).contains("previous files restored"));
        for (name, value) in [
            (AGENT, "old agent"),
            (AGENT_DATA, "old config"),
            (UNIT, "old service"),
        ] {
            assert_eq!(fixture.read(name), value);
        }
        assert!(fixture.path("active").is_file());
        assert!(
            fixture
                .read("systemd.log")
                .ends_with("stop miobridge-agent\ndaemon-reload\nrestart miobridge-agent\n")
        );
        fixture.assert_clean();
    }
}

#[test]
fn failed_first_start_disables_the_new_unit_and_does_not_leave_a_partial_installation() {
    let fixture = Fixture::packaged();
    failure(
        fixture.with_config().env("FAIL_RESTART", "yes"),
        "previous files restored",
    );
    assert!(
        fixture
            .read("systemd.log")
            .ends_with("daemon-reload\ndisable miobridge-agent\n")
    );
    assert!(!fixture.path("active").exists());
    assert!(!fixture.path(AGENT).exists());
    assert!(!fixture.path(AGENT_DATA).exists());
    assert!(!fixture.path(UNIT).exists());
    fixture.assert_clean();
}
