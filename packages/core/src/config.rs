use crate::{
    RuntimePaths, digest,
    runtime::{atomic_write, read_optional},
    state::file_lock,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Timelike, Utc};
use chrono_tz::Tz;
use croner::Cron;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};

pub const DEFAULT_TEMPLATE: &str = include_str!("../resources/template.yaml");
const LEGACY_TEMPLATES: [&str; 2] = [
    "d600f3147fe636af98389bc040453ae3795a0f67d9441b24cfb2b8cb69e5f1ea",
    "0d9ac825710a9fecbc8d4402ac4c01933e4bdb36f1f3fee0d9db473426f5af77",
];

pub fn previous_default(source: &str) -> bool {
    LEGACY_TEMPLATES.contains(&digest(source).as_str())
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub restart_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<String>>,
}
pub static FIELDS: LazyLock<Vec<Field>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../resources/config-fields.json"))
        .expect("built-in config schema")
});

#[derive(Serialize, Debug)]
pub struct Issue {
    pub path: String,
    pub message: String,
}
#[derive(Serialize, Debug)]
pub struct Validation {
    pub valid: bool,
    pub issues: Vec<Issue>,
}
impl Validation {
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.valid,
            "{}",
            self.issues
                .iter()
                .map(|i| format!("{}: {}", i.path, i.message))
                .collect::<Vec<_>>()
                .join("; ")
        );
        Ok(())
    }
}

pub fn parse_yaml(source: &str) -> Result<Value> {
    // Go through a YAML mapping first, so duplicate keys cannot overwrite
    // earlier values when deserializing to JSON.
    let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(source)?;
    Ok(serde_json::to_value(yaml)?)
}
pub fn parse_document(source: &str) -> Result<Value> {
    let v = parse_yaml(source)?;
    ensure!(v.is_object(), "config root must be an object");
    Ok(v)
}
pub fn field(path: &str) -> Result<&'static Field> {
    FIELDS
        .iter()
        .find(|f| f.path == path)
        .with_context(|| format!("不支持的配置字段: {path}"))
}

pub fn get_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |v, k| v.get(k))
}
pub fn put_path(doc: &mut Value, path: &str, value: Value) {
    let mut current = doc;
    for part in path.split('.') {
        if !current.is_object() {
            *current = json!({});
        }
        current = &mut current[part];
    }
    *current = value;
}

pub fn schedule(expression: &str) -> Result<Cron> {
    ensure!(
        expression.split_whitespace().count() == 5,
        "Cron 必须包含 5 个字段"
    );
    expression
        .parse::<Cron>()
        .map_err(|e| anyhow::anyhow!("Cron 或时区无效: {e}"))
}

pub fn next_run(expression: &str, after: DateTime<Utc>, timezone: &str) -> Result<DateTime<Utc>> {
    let tz = timezone.parse::<Tz>().context("无效的 IANA 时区")?;
    // Five-field schedules are minute aligned. Croner preserves the input
    // fraction if the next second already matches an occurrence.
    let start = after.with_nanosecond(0).context("调度时间无效")?;
    Ok(schedule(expression)?
        .find_next_occurrence(&start.with_timezone(&tz), false)?
        .with_timezone(&Utc))
}

impl Field {
    pub fn validate(&self, value: &Value) -> Result<()> {
        match self.kind.as_str() {
            "string[]" | "number[]" => {
                let list = value.as_array().context("必须是非空数组")?;
                ensure!(
                    !list.is_empty()
                        || matches!(
                            self.path.as_str(),
                            "subscription.retry_delays_minutes" | "notifications.webhook.events"
                        ),
                    "必须是非空数组"
                );
                if self.kind == "string[]" {
                    ensure!(
                        list.iter()
                            .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())),
                        "数组元素必须为 string"
                    );
                } else {
                    ensure!(list.iter().all(Value::is_number), "数组元素必须为 number");
                }
            }
            "string" => {
                let s = value.as_str().context("必须是 string")?;
                ensure!(!s.trim().is_empty(), "不能为空");
                match self.path.as_str() {
                    "app.public_base_url" => {
                        let url = url::Url::parse(s).context("必须是有效的 HTTP(S) 地址")?;
                        ensure!(
                            matches!(url.scheme(), "http" | "https")
                                && url.host().is_some()
                                && url.username().is_empty()
                                && url.password().is_none()
                                && url.query().is_none()
                                && url.fragment().is_none(),
                            "必须是 HTTP(S) 公网基地址，不包含凭据、查询或片段"
                        );
                    }
                    "subscription.cron" => {
                        schedule(s)?;
                    }
                    "app.timezone" => {
                        s.parse::<Tz>().context("无效的 IANA 时区")?;
                    }
                    _ => {}
                }
                if let Some(values) = &self.allowed {
                    ensure!(
                        values.iter().any(|v| v == s),
                        "只允许: {}",
                        values.join(", ")
                    );
                }
            }
            "number" => {
                let n = value.as_f64().context("必须是 number")?;
                if let Some(min) = self.minimum {
                    ensure!(n >= min as f64, "不能小于 {min}");
                }
                if let Some(max) = self.maximum {
                    ensure!(n <= max as f64, "不能大于 {max}");
                }
                if self.path == "app.port" {
                    ensure!(n.fract() == 0., "端口必须是整数");
                }
            }
            "boolean" => ensure!(value.is_boolean(), "必须是 boolean"),
            _ => bail!("未知配置类型"),
        }
        Ok(())
    }
}
const COMPAT_FIELDS: [&str; 8] = [
    "app.name",
    "app.version",
    "app.environment",
    "app.log_level",
    "binaries.xray_path",
    "binaries.v2ray_path",
    "subscription.clash_filename",
    "deployment.concurrency",
];

fn shape(doc: &Value, parent: &str, issues: &mut Vec<Issue>) {
    let Some(map) = doc.as_object() else {
        issues.push(Issue {
            path: parent.into(),
            message: "必须是对象".into(),
        });
        return;
    };
    for (key, v) in map {
        let path = if parent == "$" {
            key.to_owned()
        } else {
            format!("{parent}.{key}")
        };
        if !key.contains('.')
            && (COMPAT_FIELDS.contains(&path.as_str()) || FIELDS.iter().any(|f| f.path == path))
        {
            continue;
        }
        let prefix = format!("{path}.");
        if !key.contains('.') && FIELDS.iter().any(|f| f.path.starts_with(&prefix)) {
            shape(v, &path, issues);
        } else {
            issues.push(Issue {
                path,
                message: "未知配置字段".into(),
            });
        }
    }
}

pub fn validate(doc: &Value) -> Validation {
    let mut issues = Vec::new();
    shape(doc, "$", &mut issues);
    for f in FIELDS.iter() {
        if let Some(value) = get_path(doc, &f.path)
            && let Err(e) = f.validate(value)
        {
            issues.push(Issue {
                path: f.path.clone(),
                message: e.to_string(),
            });
        }
    }
    for key in ["app.name", "app.version", "app.environment"] {
        if let Some(value) = get_path(doc, key)
            && !value.as_str().is_some_and(|s| !s.trim().is_empty())
        {
            issues.push(Issue {
                path: key.into(),
                message: "必须是非空字符串".into(),
            });
        }
    }
    if let Some(configs) = doc["protocols"]["sing_box_configs"].as_array() {
        let mut seen = HashSet::new();
        if !configs.iter().all(|s| seen.insert(s)) {
            issues.push(Issue {
                path: "protocols.sing_box_configs".into(),
                message: "配置名称不能重复".into(),
            });
        }
    }
    Validation {
        valid: issues.is_empty(),
        issues,
    }
}

pub fn validate_source(source: &str) -> Validation {
    match parse_document(source) {
        Ok(doc) => validate(&doc),
        Err(e) => Validation {
            valid: false,
            issues: vec![Issue {
                path: "$".into(),
                message: e.to_string(),
            }],
        },
    }
}

type ParsedConfig = Option<(String, Value)>;

#[derive(Clone)]
pub struct Config {
    pub paths: RuntimePaths,
    parsed: Arc<Mutex<ParsedConfig>>,
}

impl Config {
    pub fn new(paths: RuntimePaths) -> Self {
        Self {
            paths,
            parsed: Default::default(),
        }
    }
    pub fn source(&self) -> Result<String> {
        Ok(read_optional(&self.paths.config)?.unwrap_or_default())
    }
    pub fn load(&self) -> Result<Value> {
        // Re-read the file for edits by another process. Use the entire
        // contents as the key, even for same-size atomic replacements.
        let Some(raw) = read_optional(&self.paths.config)? else {
            return Ok(json!({}));
        };
        let mut cached = self.parsed.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((key, doc)) = cached.as_ref()
            && key == &raw
        {
            return Ok(doc.clone());
        }
        let doc = parse_document(&raw)?;
        *cached = (raw.len() <= 256 * 1024).then(|| (raw, doc.clone()));
        Ok(doc)
    }
    pub fn read_field(&self, path: &str) -> Result<Value> {
        field(path)?;
        Ok(get_path(&self.load()?, path)
            .cloned()
            .unwrap_or(Value::Null))
    }
    pub fn template_path(&self) -> PathBuf {
        let user = self.paths.base.join("template.user.yaml");
        if user.exists() {
            return user;
        }
        self.default_template_path()
    }
    pub fn default_template_path(&self) -> PathBuf {
        let staged = self.paths.base.join("template.yaml.new");
        if staged.is_file()
            && fs::read_to_string(&self.paths.template).is_ok_and(|s| previous_default(&s))
            && fs::read_to_string(&staged).is_ok_and(|s| s == DEFAULT_TEMPLATE)
        {
            return staged;
        }
        self.paths.template.clone()
    }
    pub fn default_template(&self) -> Result<String> {
        Ok(read_optional(&self.default_template_path())?
            .unwrap_or_else(|| DEFAULT_TEMPLATE.to_owned()))
    }
    pub fn directory(&self, key: &str) -> Result<PathBuf> {
        let doc = self.load()?;
        if let Some(p) = doc["directories"][key].as_str() {
            return Ok(PathBuf::from(p));
        }
        Ok(match key {
            "data_dir" => &self.paths.data,
            "log_dir" => &self.paths.logs,
            "backup_dir" => &self.paths.backups,
            _ => bail!("未知目录 {key}"),
        }
        .clone())
    }

    fn commit(&self, source: &str) -> Result<Value> {
        let mut result = json!({});
        if let Some(old) = read_optional(&self.paths.config)?
            && validate_source(&old).valid
        {
            let backup = self.paths.base.join("config.yaml.last-good");
            atomic_write(&backup, old)?;
            result["backupPath"] = json!(backup);
        }
        atomic_write(&self.paths.config, source)?;
        Ok(result)
    }
    pub async fn replace(&self, source: &str) -> Result<Value> {
        validate_source(source).check()?;
        let _lock = file_lock(&self.paths.base, "config.yaml").await?;
        self.commit(source)
    }
    pub async fn set(&self, changes: &[(String, Value)]) -> Result<Value> {
        ensure!(!changes.is_empty(), "至少需要一个配置变更");
        let _lock = file_lock(&self.paths.base, "config.yaml").await?;
        let mut doc = self.load()?;
        let mut seen = HashSet::new();
        let mut restart = false;
        let mut results = Vec::new();
        for (path, value) in changes {
            ensure!(seen.insert(path), "配置字段不能重复");
            let def = field(path)?;
            def.validate(value)
                .map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
            put_path(&mut doc, path, value.clone());
            restart |= def.restart_required;
            results.push(json!({"path":path,"value":value,"restartRequired":def.restart_required,"applied":true}));
        }
        validate(&doc).check()?;
        let mut result = self.commit(&serde_yaml_ng::to_string(&doc)?)?;
        if let Some(path) = result.get("backupPath") {
            for change in &mut results {
                change["backupPath"] = path.clone();
            }
        }
        result["results"] = Value::Array(results);
        result["restartRequired"] = restart.into();
        Ok(result)
    }
    pub async fn restore(&self) -> Result<Value> {
        let _lock = file_lock(&self.paths.base, "config.yaml").await?;
        let source = read_optional(&self.paths.base.join("config.yaml.last-good"))?
            .context("没有可恢复的 last-good 配置")?;
        validate_source(&source).check()?;
        let backup = self.paths.base.join("config.yaml.pre-restore");
        if let Some(current) = read_optional(&self.paths.config)? {
            atomic_write(&backup, current)?;
        }
        atomic_write(&self.paths.config, source)?;
        Ok(json!({"restored":true,"backupPath":backup}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documented_config_and_schema_contract() {
        let validation = validate_source(include_str!("../../../config.yaml.example"));
        assert!(validation.valid, "{:?}", validation.issues);
        assert_eq!(FIELDS.len(), 28);
        for invalid in [
            "app:\n  port: 0",
            "app:\n  port: 90000",
            "app:\n  port: 80\n  port: 81",
            "app: []",
            "protocols:\n  sing_box_configs: [vless, vless]",
            "subscription:\n  cron: '1 2 3'",
            "app:\n  timezone: Earth/Nowhere",
            "app:\n  public_base_url: https://u:p@example.com",
            "app:\n  public_base_url: https://example.com/?q=one",
            "logs:\n  level: trace",
            "app.port: 80",
            "deployment:\n  missing: true",
            "null",
        ] {
            assert!(!validate_source(invalid).valid, "{invalid}");
        }
    }
    #[tokio::test]
    async fn invalid_batch_never_replaces_configuration_or_backup() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::new(RuntimePaths::new(d.path()));
        let original = "app:\n  port: 4000\n# custom\n";
        cfg.replace(original).await.unwrap();
        assert!(
            cfg.set(&[
                ("app.port".into(), json!(4001)),
                ("app.timezone".into(), json!("invalid"))
            ])
            .await
            .is_err()
        );
        assert_eq!(cfg.source().unwrap(), original);
        assert!(!d.path().join("config.yaml.last-good").exists());
        let result = cfg
            .set(&[
                ("app.port".into(), json!(4001)),
                ("logs.level".into(), json!("debug")),
            ])
            .await
            .unwrap();
        assert_eq!(result["restartRequired"], true);
        assert_eq!(cfg.read_field("app.port").unwrap(), 4001);
        cfg.restore().await.unwrap();
        assert_eq!(cfg.source().unwrap(), original);
        assert!(d.path().join("config.yaml.pre-restore").exists());
    }
    #[test]
    fn timezone_schedule_uses_local_wall_clock() {
        let now = DateTime::parse_from_rfc3339("2026-03-01T11:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            next_run("0 6 * * *", now, "Asia/Shanghai")
                .unwrap()
                .to_rfc3339(),
            "2026-03-01T22:00:00+00:00"
        );
    }
    #[test]
    fn customizations_win_over_staged_updates() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::new(RuntimePaths::new(d.path()));
        let old = include_str!("../test/fixtures/template-v1.4.1.yaml");
        fs::write(&cfg.paths.template, old).unwrap();
        fs::write(d.path().join("template.yaml.new"), DEFAULT_TEMPLATE).unwrap();
        assert!(cfg.template_path().ends_with("template.yaml.new"));
        fs::write(&cfg.paths.template, format!("{old}\n# custom")).unwrap();
        assert_eq!(cfg.template_path(), cfg.paths.template);
        fs::write(d.path().join("template.user.yaml"), "user").unwrap();
        assert!(cfg.template_path().ends_with("template.user.yaml"));
    }
}
