use super::{Dashboard, HttpRequest, json_response, legacy_error, legacy_ok, routes::field};
use crate::merge;
use anyhow::{Context, Result, ensure};
use axum::response::{IntoResponse, Response};
use miobridge_core::{
    Config,
    config::{self, FIELDS, put_path},
    nodes::sensitive,
    runtime::atomic_write,
    state::file_lock,
};
use miobridge_protocol::VERSION;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn differences(before: &Value, after: &Value, path: &str, out: &mut Vec<Value>) {
    if before == after {
        return;
    }
    if let (Some(left), Some(right)) = (before.as_object(), after.as_object()) {
        for key in left
            .keys()
            .chain(right.keys().filter(|k| !left.contains_key(*k)))
        {
            let next = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            differences(&before[key], &after[key], &next, out);
        }
    } else {
        out.push(json!({"path":if path.is_empty(){"$"}else{path},"before":before,"after":after}));
    }
}
fn redact_config(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (k, v) in fields {
                if sensitive(k) && !v.is_null() && v != "" {
                    *v = "<redacted>".into();
                } else {
                    redact_config(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_config),
        _ => {}
    }
}
fn sing_box_configs(config: &Config) -> Result<Value> {
    Ok(config.load()?["protocols"]
        .get("sing_box_configs")
        .cloned()
        .unwrap_or_else(|| json!(["vless-reality", "hysteria2", "trojan", "tuic", "vmess"])))
}

async fn generate(config: &Config, input: &str, output: Option<&str>) -> Result<()> {
    let paths = &config.paths;
    let mut doc = config::parse_document(&fs::read_to_string(input)?)?;
    put_path(&mut doc, "directories.data_dir", json!(paths.data));
    put_path(&mut doc, "directories.log_dir", json!(paths.logs));
    put_path(&mut doc, "directories.backup_dir", json!(paths.backups));
    put_path(&mut doc, "binaries.mihomo_path", json!(paths.bin));
    let text = serde_yaml_ng::to_string(&doc)?;
    let target = output
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config.clone());
    if target == paths.config {
        config.replace(&text).await?;
    } else {
        ensure!(
            target
                .extension()
                .is_some_and(|s| s == "yaml" || s == "yml"),
            "输出必须是 YAML 文件"
        );
        let _guard = file_lock(&paths.base, "config.yaml").await?;
        atomic_write(&target, text)?;
    }
    Ok(())
}

pub(super) async fn route(app: &Dashboard, req: &HttpRequest) -> Result<Option<Response>> {
    let core = &app.core;
    let config = &core.config;
    let body = &req.body;
    let response = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/config/schema") => req.ok(json!({"fields":*FIELDS})),
        ("GET", "/api/config/effective") => req.ok(json!({
            "config": config.load()?,
            "path": config.paths.config,
            "template": config.template_path()
        })),
        ("POST", "/api/config/validate") => {
            let source = if let Some(s) = body.as_str().or_else(|| body["source"].as_str()) {
                s.to_owned()
            } else if body.is_null() {
                "{}".to_string()
            } else {
                serde_yaml_ng::to_string(body)?
            };
            let validation = config::validate_source(&source);
            req.reply(if validation.valid { 200 } else { 422 }, validation)
        }
        ("PATCH", "/api/config") => {
            if let Some(changes) = body["changes"].as_array() {
                let mut values = vec![];
                for (i, item) in changes.iter().enumerate() {
                    let key = item["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .with_context(|| format!("缺少字段: changes.{i}.path"))?;
                    values.push((key.to_owned(), item["value"].clone()));
                }
                req.ok(config.set(&values).await?)
            } else {
                let result = config
                    .set(&[(field(body, "path")?.to_owned(), body["value"].clone())])
                    .await?;
                req.ok(&result["results"][0])
            }
        }
        ("POST", "/api/config/restore") => req.ok(config.restore().await?),
        ("GET", "/api/config/export") => {
            let mut doc = config.load()?;
            redact_config(&mut doc);
            let headers = [
                ("content-type", "application/yaml; charset=utf-8"),
                (
                    "content-disposition",
                    "attachment; filename=\"miobridge-config.yaml\"",
                ),
            ];
            (headers, serde_yaml_ng::to_string(&doc)?).into_response()
        }
        ("POST", "/api/config/import/preview") => {
            let source = field(body, "source")?;
            let incoming = config::parse_yaml(source)?;
            let validation = config::validate_source(source);
            let mut changes = vec![];
            differences(&config.load()?, &incoming, "", &mut changes);
            req.reply(
                if validation.valid { 200 } else { 422 },
                json!({"validation":validation,"differences":changes}),
            )
        }
        ("GET", "/api/configs") => legacy_ok(json!({"configs":sing_box_configs(config)?})),
        ("POST", "/api/configs") => {
            if let Some(configs) = body["configs"].as_array() {
                if configs.is_empty() {
                    legacy_error(400, "配置列表不能为空")
                } else {
                    config
                        .set(&[("protocols.sing_box_configs".to_string(), json!(configs))])
                        .await?;
                    legacy_ok(json!({"configs":configs,"count":configs.len()}))
                }
            } else {
                legacy_error(400, "请提供有效的configs数组")
            }
        }
        ("GET", "/api/yaml/config") => legacy_ok(config.load()?),
        ("GET", "/api/yaml/frontend") => {
            let mut doc = config.load()?;
            let mut app = json!({"name":"miobridge","version":VERSION,"environment":"production","port":3000});
            merge(&mut app, doc["app"].take());
            doc["app"] = app;
            put_path(
                &mut doc,
                "protocols.sing_box_configs",
                sing_box_configs(config)?,
            );
            legacy_ok(doc)
        }
        ("GET", "/api/yaml/validate") => {
            legacy_ok(config.paths.config.is_file() && config.load().is_ok())
        }
        ("POST", "/api/yaml/generate") => {
            if let Some(path) = body["templatePath"].as_str().filter(|s| !s.is_empty()) {
                legacy_ok(
                    generate(config, path, body["outputPath"].as_str())
                        .await
                        .is_ok(),
                )
            } else {
                json_response(
                    400,
                    &json!({"success":false,"message":"请提供模板文件路径 (templatePath)"}),
                )
            }
        }
        ("POST", "/api/notifications/test") => {
            let record = core
                .notifications
                .send("test", "通知测试")
                .await?
                .context("Webhook 尚未启用或未配置 URL")?;
            req.reply(if record["ok"] == true { 200 } else { 502 }, record)
        }
        ("GET", "/api/notifications/history") => {
            let mut keys = core.state.keys("notifications/").await?;
            keys.sort();
            let mut records = vec![];
            for key in keys.into_iter().rev().take(100) {
                if let Ok(Some(record)) = core.state.read::<Value>(&key).await {
                    records.push(record)
                }
            }
            req.ok(json!({"records":records}))
        }
        _ => return Ok(None),
    };
    Ok(Some(response))
}
