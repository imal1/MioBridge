use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const RESERVED: [&str; 5] = [
    "/api",
    "/health",
    "/clash.yaml",
    "/raw.txt",
    "/subscription.txt",
];
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema_version: u32,
    pub dashboard_version: String,
    pub artifact_root: String,
    #[serde(default)]
    pub reserved_paths: Vec<String>,
    pub spa_fallback: Option<bool>,
}
#[derive(Clone, Debug)]
pub struct Provider {
    pub root: PathBuf,
    pub manifest: Manifest,
}
impl Provider {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| {
            format!(
                "Dashboard provider is not installed ({}). Install a dashboard provider first.",
                path.display()
            )
        })?;
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid dashboard provider JSON: {}", path.display()))?;
        ensure!(
            manifest.schema_version == 2,
            "Unsupported dashboard provider schema: {}",
            manifest.schema_version
        );
        ensure!(
            !manifest.dashboard_version.trim().is_empty(),
            "dashboardVersion must be a non-empty string"
        );
        let name = &manifest.artifact_root;
        ensure!(
            !name.trim().is_empty()
                && !Path::new(name).is_absolute()
                && !name.split(['\\', '/']).any(|c| c == ".."),
            "artifactRoot must stay inside the provider root"
        );
        let dir = std::path::absolute(path)?
            .parent()
            .context("missing dashboard root")?
            .canonicalize()?;
        let root = dir
            .join(name)
            .canonicalize()
            .context("Dashboard provider artifact root is missing")?;
        ensure!(
            root.is_dir() && root.starts_with(&dir),
            "Dashboard provider path escapes its installation root"
        );
        Ok(Self { root, manifest })
    }
    pub async fn serve(&self, raw: &str, prefix: &str) -> Result<Option<Response>> {
        let Ok(decoded) = percent_decode_str(raw).decode_utf8() else {
            return Ok(None);
        };
        if decoded.contains('\0') {
            return Ok(None);
        }
        let normalized = decoded.replace('\\', "/");
        let mut parts = Vec::new();
        let mut traversal = false;
        for part in normalized.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    traversal = true;
                    parts.pop();
                }
                _ => parts.push(part),
            }
        }
        let pathname = format!("/{}", parts.join("/")).to_ascii_lowercase();
        if RESERVED
            .into_iter()
            .chain(self.manifest.reserved_paths.iter().map(String::as_str))
            .any(|reserved| {
                let value = reserved.to_ascii_lowercase();
                pathname == value
                    || pathname
                        .strip_prefix(&value)
                        .is_some_and(|s| s.starts_with('/'))
            })
        {
            return Ok(None);
        }
        let forbidden = || Some((StatusCode::FORBIDDEN, "Forbidden").into_response());
        if traversal || normalized.contains("..") {
            return Ok(forbidden());
        }
        let mut file = self.root.join(parts.join("/"));
        if file.is_dir() {
            file.push("index.html");
            if !file.is_file() {
                return Ok(forbidden());
            }
        } else if !file.exists() {
            if self.manifest.spa_fallback == Some(false) {
                return Ok(None);
            }
            file = self.root.join("index.html");
            if !file.is_file() {
                return Ok(None);
            }
        }
        let path = file.canonicalize()?;
        if !path.starts_with(&self.root) || !path.is_file() {
            return Ok(forbidden());
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let immutable = ext != "html" && hashed(&self.root, &path);
        let mut response = Response::builder().header("Content-Type", mime(&ext));
        response = if immutable {
            response.header("Cache-Control", "public, max-age=31536000, immutable")
        } else {
            response
                .header("Cache-Control", "no-cache, no-store, must-revalidate")
                .header("Pragma", "no-cache")
                .header("Expires", "0")
                .header("X-Accel-Expires", "0")
                .header("Vary", "X-Forwarded-Prefix")
        };
        let body = if !prefix.is_empty() && ext == "html" {
            Body::from(rewrite(&fs::read_to_string(path)?, prefix))
        } else {
            let file = tokio::fs::File::open(&path).await?;
            response = response.header("Content-Length", file.metadata().await?.len());
            Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file, 32768))
        };
        Ok(Some(response.body(body)?))
    }
}
pub fn normalize_prefix(raw: &str) -> &str {
    let first = raw.split(',').next().unwrap_or_default().trim();
    let s = first.trim_end_matches('/');
    if first.starts_with("//")
        || s.contains("//")
        || !s.starts_with('/')
        || !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_-".contains(&c))
    {
        ""
    } else {
        s
    }
}
fn rewrite(html: &str, prefix: &str) -> String {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<head(?:\s[^>]*)?>").unwrap());
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<(?:script|link)\b[^>]*>").unwrap());
    static ASSET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(\b(?:href|src)=["'])/(assets/|favicon\.svg)"#).unwrap()
    });
    let html = HEAD.replace(
        html,
        format!("$0<meta name=\"miobridge-base\" content=\"{prefix}\" />"),
    );
    TAG.replace_all(&html, |tag: &regex::Captures| {
        ASSET
            .replace_all(&tag[0], format!("$1{prefix}/$2"))
            .into_owned()
    })
    .into_owned()
}
fn hashed(root: &Path, file: &Path) -> bool {
    static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.-][0-9a-f]{8,}\.").unwrap());
    static VITE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)-[a-z0-9_-]{8}\.[a-z0-9]+(?:\.map)?$").unwrap());
    let name = file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    HEX.is_match(name) || file.starts_with(root.join("assets")) && VITE.is_match(name)
}
fn mime(ext: &str) -> &'static str {
    match ext {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "eot" => "application/vnd.ms-fontobject",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}
