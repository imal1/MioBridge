use crate::{config::Config, links};
use anyhow::{Context, Result, ensure};
use miobridge_protocol::{
    AgentSources, KERNELS, Kernel, KernelStatus, WireSource, iso_now, process::run,
};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::{process::Command, sync::Mutex};

const TTL: Duration = Duration::from_secs(300);
const MAX_DOCUMENT: u64 = 16 * 1024 * 1024;
const MAX_HOSTS: usize = 32;
static COLOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());

#[derive(Clone, PartialEq, Eq, Debug)]
struct ConfigFile {
    path: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
}

fn files(kernel: &Kernel) -> Result<Vec<ConfigFile>> {
    let mut candidates = Vec::new();
    let default = kernel.default_path();
    let local = format!("/usr/local{default}");
    match kernel.config_path.as_deref() {
        Some(custom) if custom != default && custom != local => {
            candidates.push(PathBuf::from(custom))
        }
        _ => {
            candidates.push(PathBuf::from(default));
            candidates.push(PathBuf::from(local));
            for root in ["/etc", "/usr/local/etc"] {
                candidates.push(Path::new(root).join(&kernel.kind).join("conf"));
            }
        }
    }
    let mut out = vec![];
    let mut add = |path: PathBuf, meta: fs::Metadata| {
        if meta.is_file() && path.extension().is_some_and(|e| e == "json") {
            out.push(ConfigFile {
                path,
                modified: meta.modified().ok(),
                size: meta.len(),
            });
        }
    };
    for path in candidates {
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if meta.is_dir() {
            let mut entries = fs::read_dir(path)?
                .map(|e| e.map(|f| f.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            entries.sort();
            for p in entries {
                let m = fs::metadata(&p)?;
                add(p, m);
            }
        } else {
            add(path, meta);
        }
    }
    Ok(out)
}

async fn find_binary(kind: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for root in env::split_paths(&path).filter(|d| d.is_absolute()) {
        let candidate = root.join(kind);
        if !candidate.is_file() {
            continue;
        }
        if let Ok(out) = run(
            Command::new(&candidate).arg("help"),
            None,
            Duration::from_secs(5),
            1024 * 1024,
        )
        .await
            && out.status.success()
            && out.stdout.contains("url [name]")
        {
            return Some(candidate);
        }
    }
    None
}

async fn from_wrapper(executable: &Path, file: &Path) -> Result<Vec<String>> {
    // 233boy resolves a basename relative to its own conf directory.
    let name = file.file_name().context("缺少配置文件名")?;
    let output = run(
        Command::new(executable).arg("url").arg(name),
        None,
        Duration::from_secs(10),
        4 * 1024 * 1024,
    )
    .await?
    .success()?;
    Ok(COLOR
        .replace_all(&output, "")
        .lines()
        .map(str::trim)
        .filter(|line| {
            let Some((scheme, _)) = line.split_once("://") else {
                return false;
            };
            matches!(
                scheme,
                "vless"
                    | "vmess"
                    | "ss"
                    | "ssr"
                    | "trojan"
                    | "hysteria2"
                    | "hy2"
                    | "tuic"
                    | "wireguard"
            )
        })
        .map(str::to_owned)
        .collect())
}

async fn extract(
    kind: &str,
    file: &ConfigFile,
    host: &str,
    executable: Option<&Path>,
) -> Result<Vec<String>> {
    if let Some(exe) = executable
        && let Ok(urls) = from_wrapper(exe, &file.path).await
        && !urls.is_empty()
    {
        return Ok(urls);
    }
    ensure!(file.size <= MAX_DOCUMENT, "内核配置超过 16 MiB");
    let raw = tokio::fs::read(&file.path).await?;
    let doc = serde_json::from_slice(&raw)?;
    Ok(links::export(kind, &doc, host))
}

type Signature = Vec<Result<Vec<ConfigFile>, String>>;
pub struct Payload {
    // Keep the serialized catalog in place of a second owned set of links.
    // Only health/status and the envelope timestamp change on cache hits.
    pub encoded: Box<serde_json::value::RawValue>,
    pub compressed: tokio::sync::OnceCell<Option<crate::response::GzipPrefix>>,
    pub nodes_count: usize,
    pub kernels: Vec<KernelStatus>,
    pub etag: String,
}

struct Snapshot {
    at: Instant,
    signature: Signature,
    data: Arc<Payload>,
}
#[derive(Default)]
struct Inner {
    snapshots: HashMap<String, Snapshot>,
    binaries: HashMap<String, (Instant, Option<PathBuf>)>,
}

#[derive(Default)]
pub struct Collector(Mutex<Inner>);

impl Collector {
    pub async fn collect(&self, cfg: &Config, host: &str) -> Arc<Payload> {
        // A single worker per Agent coalesces simultaneous /status and /urls
        // calls. Health checks use neither this lock nor the kernel processes.
        let mut cache = self.0.lock().await;
        let signature: Signature = cfg
            .kernels
            .iter()
            .map(|k| files(k).map_err(|e| e.to_string()))
            .collect();
        if let Some(prev) = cache.snapshots.get(host)
            && prev.at.elapsed() < TTL
            && prev.signature == signature
        {
            return Arc::clone(&prev.data);
        }
        let mut seen = HashSet::new();
        let mut sources = Vec::new();
        let mut kernels = Vec::with_capacity(KERNELS.len());
        for kind in KERNELS {
            let config = cfg.kernels.iter().position(|k| k.kind == kind);
            let binary = match cache.binaries.get(kind) {
                Some((time, path)) if time.elapsed() < TTL => path.clone(),
                _ => {
                    let path = find_binary(kind).await;
                    cache
                        .binaries
                        .insert(kind.to_owned(), (Instant::now(), path.clone()));
                    path
                }
            };
            let mut status = KernelStatus::unavailable(kind, config.map(|i| &cfg.kernels[i]));
            status.config_paths.clear();
            status.detected = binary.is_some();
            status.binary_path = binary.as_ref().map(|p| p.display().to_string());
            if let Some(index) = config {
                match &signature[index] {
                    Err(e) => status.error = Some(e.clone()),
                    Ok(files) => {
                        let mut errors = Vec::new();
                        for file in files {
                            status.config_paths.push(file.path.display().to_string());
                            match extract(kind, file, host, binary.as_deref()).await {
                                Ok(urls) => {
                                    status.accessible = true;
                                    for url in urls {
                                        if seen.insert(url.clone()) {
                                            sources.push(WireSource {
                                                kernel: kind.into(),
                                                url,
                                            });
                                            status.nodes_count += 1;
                                        }
                                    }
                                }
                                Err(e) => errors.push(format!("{}: {e}", file.path.display())),
                            }
                        }
                        if !errors.is_empty() {
                            status.error = Some(errors.join("; "));
                        }
                    }
                }
            }
            kernels.push(status);
        }
        let data = AgentSources {
            sources,
            kernels,
            collected_at: iso_now(),
        };
        // The envelope timestamp can differ between requests. The weak
        // validator identifies the entire logical payload, including errors.
        let encoded = serde_json::value::to_raw_value(&data).expect("serializable Agent sources");
        let token = miobridge_protocol::sign(
            &cfg.node.secret,
            "sources-v1",
            "ETAG",
            "/api/urls",
            encoded.get().as_bytes(),
        );
        let data = Arc::new(Payload {
            encoded,
            compressed: Default::default(),
            nodes_count: data.sources.len(),
            kernels: data.kernels,
            etag: format!("W/\"{token}\""),
        });
        if cache.snapshots.len() >= MAX_HOSTS
            && !cache.snapshots.contains_key(host)
            && let Some(key) = cache
                .snapshots
                .iter()
                .min_by_key(|(_, s)| s.at)
                .map(|(k, _)| k.clone())
        {
            cache.snapshots.remove(&key);
        }
        cache.snapshots.insert(
            host.to_owned(),
            Snapshot {
                at: Instant::now(),
                signature,
                data: data.clone(),
            },
        );
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Identity;
    #[tokio::test]
    async fn directory_changes_invalidate_cache_and_duplicate_urls_collapse() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            node: Identity {
                id: "n".into(),
                name: "n".into(),
                secret: "x".into(),
            },
            port: 3001,
            kernels: vec![Kernel {
                kind: "sing-box".into(),
                config_path: Some(dir.path().display().to_string()),
            }],
        };
        let raw =
            r#"{"inbounds":[{"type":"trojan","listen_port":443,"users":[{"password":"p"}]}]}"#;
        for file in ["b.json", "a.json", "extra.txt"] {
            fs::write(dir.path().join(file), raw).unwrap();
        }
        let c = Collector::default();
        let (a, b) = tokio::join!(c.collect(&config, "host"), c.collect(&config, "host"));
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.nodes_count, 1);
        assert_eq!(a.kernels[0].config_paths.len(), 2);
        assert!(a.kernels[0].config_paths[0].ends_with("a.json"));
        assert!(a.kernels[0].accessible);
        fs::write(dir.path().join("bad.json"), "{").unwrap();
        let next = c.collect(&config, "host").await;
        assert!(!Arc::ptr_eq(&a, &next));
        assert_ne!(a.etag, next.etag);
        assert!(
            next.kernels[0]
                .error
                .as_deref()
                .unwrap()
                .contains("bad.json")
        );
        assert_eq!(next.kernels[0].nodes_count, 1);
        let changed = c.collect(&config, "new.host").await;
        let reply: AgentSources = serde_json::from_str(changed.encoded.get()).unwrap();
        assert!(reply.sources[0].url.contains("@new.host:"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wrapper_receives_basename_and_only_its_links_survive() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrapper");
        fs::write(&path,"#!/bin/sh\n[ \"$2\" = 'some.json' ] || exit 1\nprintf 'info\\n\\033[32mvless://one\\033[0m\\nnoise\\n'\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            from_wrapper(&path, Path::new("/conf/some.json"))
                .await
                .unwrap(),
            vec!["vless://one"]
        );
    }
}
