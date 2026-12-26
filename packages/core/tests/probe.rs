//! Exercise the temporary controller through its real Unix socket. The stand-in
//! only binds that socket and never opens a connection to a public address.
#![cfg(unix)]
use miobridge_core::external::probe::{Outcome, probe};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
};
use url::Url;

const ENDPOINT: &str = "https://cp.cloudflare.com/generate_204";

struct Fixture {
    root: tempfile::TempDir,
    program: PathBuf,
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}
impl Fixture {
    fn new(case: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("mihomo");
        let binary = env::current_exe().unwrap();
        let script = format!(
            r#"#!/bin/sh
set -eu
test "$1" = -d
test "$2" = "$HOME"
test "$3" = -f
test "$4" = "$HOME/probe.json"
export TEST_SCENARIO={case}
export TEST_OUTPUT={}
exec {} --exact probe_uses_only_a_private_controller_and_the_per_url_health_record
"#,
            quote(root.path()),
            quote(&binary)
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        Self { root, program }
    }
    async fn probe(&self) -> Outcome {
        probe(
            Some(self.program.clone()),
            json!({
                "name":"operator label","type":"trojan","server":"1.1.1.1","port":443,
                "password":"fixture pass","sni":"edge.example"
            }),
        )
        .await
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.path().join(name)).unwrap()
    }
    fn requests(&self) -> Vec<String> {
        self.read("requests").lines().map(str::to_owned).collect()
    }
    fn check_cleanup(&self) {
        let dir = PathBuf::from(self.read("directory"));
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("mio-probe-")
        );
        assert!(!dir.exists(), "controller directory outlived probe {dir:?}");
    }
}

// This function runs only in the child instance launched with the binary's
// -d/-f arguments. The wrapper passes no environment from the parent test.
fn controller(case: &str) {
    let evidence = PathBuf::from(env::var_os("TEST_OUTPUT").unwrap());
    let dir = PathBuf::from(env::var_os("HOME").unwrap());
    assert_eq!(fs::canonicalize(&dir).unwrap(), env::current_dir().unwrap());
    for key in ["XDG_CACHE_HOME", "XDG_CONFIG_HOME"] {
        assert_eq!(env::var_os(key).unwrap(), dir);
    }
    let config = dir.join("probe.json");
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    fs::write(evidence.join("directory"), dir.to_str().unwrap()).unwrap();
    fs::copy(&config, evidence.join("config")).unwrap();
    if case == "fail-start" {
        return;
    }
    let socket = PathBuf::from(parsed["external-controller-unix"].as_str().unwrap());
    assert_eq!(socket, dir.join("c"));
    let listener = UnixListener::bind(&socket).unwrap();
    let mut log = fs::File::create(evidence.join("requests")).unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut reader = BufReader::new(&stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut header = String::new();
        while reader.read_line(&mut header).unwrap() > 0 && header != "\r\n" {
            header.clear();
        }
        let mut fields = first.split_whitespace();
        assert_eq!(fields.next(), Some("GET"));
        let path = fields.next().unwrap();
        writeln!(log, "{path}").unwrap();
        let (status, body) = if path == "/version" {
            (200, r#"{"version":"fixture"}"#.to_owned())
        } else if path.starts_with("/proxies/miobridge-probe/delay?") {
            match case {
                "gateway-timeout" => (504, "{}".into()),
                "unavailable" => (503, "{}".into()),
                "bad-arguments" => (400, "{}".into()),
                "redirect" => (302, "{}".into()),
                _ => (200, r#"{"delay":5}"#.to_owned()),
            }
        } else if path == "/proxies/miobridge-probe" {
            match case {
                "missing-details" => (404, "{}".into()),
                "invalid-json" => (200, "not-json".into()),
                "oversize" => (200, "x".repeat(65537)),
                "wrong-url" => (
                    200,
                    json!({"alive":true,"extra":{"https://other.test":{"alive":true}}}).to_string(),
                ),
                "wrong-type" => (
                    200,
                    json!({"extra":{ENDPOINT:{"alive":"true"}}}).to_string(),
                ),
                _ => (
                    200,
                    json!({"alive":false,"extra":{ENDPOINT:{"alive":case=="success"}}}).to_string(),
                ),
            }
        } else {
            panic!("unexpected probe path: {path}")
        };
        let header = format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        if stream.write_all(header.as_bytes()).is_err()
            || stream.write_all(body.as_bytes()).is_err()
        {
            return;
        }
    }
}

#[tokio::test]
async fn probe_uses_only_a_private_controller_and_the_per_url_health_record() {
    if let Ok(case) = env::var("TEST_SCENARIO") {
        controller(&case);
        return;
    }
    let instance = Fixture::new("success");
    assert_eq!(instance.probe().await, Outcome::Reachable);
    let config: Value = serde_json::from_str(&instance.read("config")).unwrap();
    assert_eq!(
        config["proxies"],
        json!([{
            "name":"miobridge-probe","server":"1.1.1.1","port":443,"type":"trojan",
            "password":"fixture pass","sni":"edge.example"
        }])
    );
    assert_eq!(config["rules"], json!(["MATCH,REJECT"]));
    assert_eq!(config["allow-lan"], false);
    assert_eq!(config["log-level"], "silent");
    assert!(config.get("external-controller").is_none());
    let requests = instance.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0], "/version");
    let delay = Url::parse(&format!("http://localhost{}", requests[1])).unwrap();
    assert_eq!(delay.path(), "/proxies/miobridge-probe/delay");
    let params = delay
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(params["expected"], "204");
    assert_eq!(params["timeout"], "5000");
    assert_eq!(params["url"], ENDPOINT);
    assert_eq!(requests[2], "/proxies/miobridge-probe");
    instance.check_cleanup();
}

#[tokio::test]
async fn a_positive_delay_does_not_override_a_failed_expected_status_check() {
    let instance = Fixture::new("wrong-status");
    assert_eq!(instance.probe().await, Outcome::Unreachable);
    assert_eq!(instance.requests().len(), 3);
    instance.check_cleanup();
    for scenario in ["gateway-timeout", "unavailable"] {
        let instance = Fixture::new(scenario);
        assert_eq!(instance.probe().await, Outcome::Unreachable);
        assert_eq!(instance.requests().len(), 2);
        instance.check_cleanup();
    }
}

#[tokio::test]
async fn failed_start_and_uncertain_controller_responses_stay_untested() {
    for scenario in [
        "fail-start",
        "bad-arguments",
        "redirect",
        "missing-details",
        "invalid-json",
        "wrong-url",
        "wrong-type",
        "oversize",
    ] {
        let instance = Fixture::new(scenario);
        assert_eq!(
            instance.probe().await,
            Outcome::Untested("probe-unavailable"),
            "{scenario}"
        );
        instance.check_cleanup();
    }
}

#[tokio::test]
async fn rejected_proxy_does_not_launch_a_kernel_or_create_a_controller_file() {
    let instance = Fixture::new("success");
    let record = json!({"type":"vless","server":"1.1.1.1","port":"443","uuid":"example"});
    for (field, value) in [
        ("port", json!(0)),
        ("port", json!(65536)),
        ("port", json!(123.5)),
        ("server", json!(null)),
        ("type", json!("direct")),
        ("network", json!("kcp")),
        ("plugin", json!("helper")),
        ("dialer-proxy", json!("other")),
        ("peers", json!([])),
        ("interface-name", json!("lo")),
    ] {
        let mut proxy = record.clone();
        proxy[field] = value;
        assert_eq!(
            probe(Some(instance.program.clone()), proxy).await,
            Outcome::Untested("unsupported-config")
        );
    }
    for address in [
        "127.0.0.1",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "hostname",
        "10.0.0.2",
        "192.168.0.1",
        "fe80::42",
        "0.0.0.0",
        "169.254.169.254",
        "bad domain.invalid",
    ] {
        let mut proxy = record.clone();
        proxy["server"] = address.into();
        assert_eq!(
            probe(Some(instance.program.clone()), proxy).await,
            Outcome::Untested("restricted-address")
        );
    }
    assert!(!instance.root.path().join("directory").exists());
}
