use crate::{host::Hosts, scenario};
use anyhow::{Result, bail, ensure};
use axum::{
    Json, Router,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use miobridge::{
    dashboard::{
        Dashboard,
        provider::{Manifest, Provider},
    },
    merge,
    remote::Remote,
};
use miobridge_core::{
    Config, MioBridgeCore, RuntimePaths, StateStore,
    config::DEFAULT_TEMPLATE,
    external::{ExternalSources, probe::Outcome},
    kernels::Mihomo,
    nodes::{AgentClient, Aggregation},
};
use miobridge_protocol::{VERSION, iso_now};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::watch;

#[derive(Default)]
struct Observed {
    requests: Vec<Value>,
    webhooks: Vec<Value>,
    refreshes: u64,
    downloads: u64,
}

pub struct Fixture {
    pub dashboard: Arc<Dashboard>,
    pub router: Router,
    hold: watch::Sender<String>,
    hosts: Hosts,
    flags: Arc<Mutex<Value>>,
    observed: Arc<Mutex<Observed>>,
    sequence: AtomicU64,
}

fn provider() -> Provider {
    Provider {
        root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../frontend/dist"),
        manifest: Manifest {
            schema_version: 2,
            dashboard_version: VERSION.to_owned(),
            artifact_root: ".".into(),
            reserved_paths: vec!["/__e2e__".into()],
            spa_fallback: Some(true),
        },
    }
}

fn upstream(flags: &Value, url: &str) -> Result<String> {
    if let Some(hosts) = flags["hosts"].as_array() {
        let password = flags["password"].as_str().unwrap_or("first-test-password");
        return Ok(hosts
            .iter()
            .filter_map(Value::as_str)
            .map(|host| format!("trojan://{password}@{host}.example.test:443#same"))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if url::Url::parse(url)?.host_str() == Some("backup.example.test") {
        return Ok("trojan://fixture@backup.example.test:443#backup".into());
    }
    match flags.get("primary") {
        Some(Value::Null) => bail!("模拟上游暂时不可用"),
        Some(Value::String(content)) => Ok(content.clone()),
        _ => Ok("trojan://fixture@upstream.example.invalid:443#upstream".into()),
    }
}
impl Fixture {
    pub async fn create(origin: &str, auth: &str, scenario: &str) -> Result<Arc<Self>> {
        let mut controls = json!({});
        match scenario {
            "template" => controls["hosts"] = json!(["one", "two"]),
            "external" => {
                controls["primary"] = "trojan://fixture@primary.example.test:443#primary".into()
            }
            "baseline" | "empty" => (),
            _ => bail!("Unknown fixture scenario"),
        }
        let temp = Arc::new(TempDir::with_prefix("miobridge-e2e-")?);
        let paths = RuntimePaths::new(temp.path());
        let store = StateStore::local(&paths.base);
        store.set("auth.yaml", auth).await?;
        fs::write(&paths.template, DEFAULT_TEMPLATE)?;
        let flags = Arc::new(Mutex::new(controls));
        let observed = Arc::new(Mutex::new(Observed::default()));
        let hosts = Hosts::new(flags.clone());
        let simulated = hosts.clone();
        // Keep the per-scenario directory alive until the last asynchronous
        // deployment or publication has released its clone of the core.
        let agent = AgentClient::with_transport(Arc::new(move |node, path| {
            let _keep = &temp;
            let result = simulated.agent(&node, &path);
            Box::pin(async move { result })
        }))?;
        let events = observed.clone();
        let settings = flags.clone();
        let feeds = ExternalSources::with_adapters(
            store.clone(),
            Arc::new(move |url| {
                events.lock().unwrap().refreshes += 1;
                let content = upstream(&settings.lock().unwrap(), &url);
                Box::pin(async move { content })
            }),
            Arc::new(move |proxy| {
                Box::pin(async move {
                    if proxy["server"] == "two.example.test" {
                        Outcome::Unreachable
                    } else {
                        Outcome::Reachable
                    }
                })
            }),
        );
        let config = Config::new(paths);
        let endpoint = format!("{origin}/__e2e__/webhook");
        let baseline = json!({
            "app":{"port":3000,"log_level":"info"},
            "network":{"request_timeout":30000},
            "subscription":{"enabled":false,"retry_delays_minutes":[1,5,15],"cron":"0 */6 * * *","freshness_hours":24,"node_drop_percent":30,"backup_retention":30},
            "protocols":{"sing_box_configs":["/etc/sing-box/config.json"]},
            "notifications":{"webhook":{"enabled":true,"url":endpoint,"events":[]}}
        });
        config
            .replace(&serde_yaml_ng::to_string(&baseline)?)
            .await?;
        let mihomo = Mihomo {
            config,
            candidates: vec![env::current_exe()?],
        };
        let mut core = MioBridgeCore::with_services(store, agent, feeds, mihomo);
        core.fixture_urls = Some(if matches!(scenario, "external" | "baseline") {
            vec!["trojan://fixture@local.example.test:443#local".into()]
        } else {
            vec![]
        });
        let deliveries = observed.clone();
        let status = flags.clone();
        core.notifications.delivery = Some(Arc::new(move |url, payload| {
            if url != endpoint {
                return 502;
            }
            deliveries.lock().unwrap().webhooks.push(payload.clone());
            status.lock().unwrap()["webhookStatus"]
                .as_u64()
                .unwrap_or(204) as u16
        }));
        core.aggregation = Aggregation::new(
            core.repository.clone(),
            core.agent.clone(),
            core.notifications.clone(),
        );
        core.ensure_directories()?;
        if scenario == "baseline" {
            scenario::nodes(&core, false).await?;
            scenario::artifact(&core, &json!({"artifactsMissing":false}))?;
            scenario::job(&core.state, "succeeded", false, 1).await?;
        }
        core.log(
            "info",
            "fixture control ready",
            json!({"component":"control"}),
        );
        core.log(
            "error",
            "fixture diagnostic marker",
            json!({"component":"subscription"}),
        );
        let mut remote = Remote::new(Arc::new(core));
        remote.transport = Arc::new(hosts.clone());
        remote.acceptance.stabilization = Duration::ZERO;
        let mut dashboard = Dashboard::with_remote(remote, provider());
        let (hold, rx) = watch::channel(String::new());
        Arc::get_mut(&mut dashboard).unwrap().deployments.hold = Some(rx);
        dashboard.deployments.recover().await?;
        let router = dashboard.clone().router();
        Ok(Arc::new(Self {
            dashboard,
            router,
            hold,
            hosts,
            flags,
            observed,
            sequence: AtomicU64::new(2),
        }))
    }

    pub async fn control(&self, changes: Value) -> Result<()> {
        ensure!(changes.is_object(), "Expected controls");
        let core = &self.dashboard.core;
        merge(&mut self.flags.lock().unwrap(), changes.clone());
        if let Some(stage) = changes.get("deploymentHoldAt") {
            self.hold
                .send_replace(stage.as_str().unwrap_or("").to_owned());
        }
        if let Some(disabled) = changes["maintenanceLingerDisabled"].as_bool() {
            self.hosts.linger(!disabled);
        }
        if let Some(empty) = changes["nodesEmpty"].as_bool() {
            scenario::nodes(core, empty).await?;
        }
        if let Some(status) = changes["subscriptionJobStatus"].as_str() {
            let failed = self.flags.lock().unwrap()["clashGenerationFailed"] == true;
            scenario::job(
                &core.state,
                status,
                failed,
                self.sequence.fetch_add(1, Ordering::Relaxed),
            )
            .await?;
        }
        if changes["artifactStale"] == "clash.yaml" {
            core.config
                .set(&[("subscription.enabled".into(), true.into())])
                .await?;
        }
        if changes["legacySecrets"] == true {
            let mut legacy = core.config.load()?;
            legacy["notifications"]["webhook"]["token"] = "e2e-password".into();
            miobridge_core::runtime::atomic_write(
                &core.config.paths.config,
                serde_yaml_ng::to_string(&legacy)?,
            )?;
        }
        scenario::artifact(core, &changes)
    }
    pub fn webhook(&self, body: Value) -> u16 {
        self.observed.lock().unwrap().webhooks.push(body);
        self.flags.lock().unwrap()["webhookStatus"]
            .as_u64()
            .unwrap_or(204) as u16
    }
    pub fn record(&self, parts: &Parts, body: Value) {
        let mut headers = json!({});
        for (key, value) in &parts.headers {
            if let Ok(s) = value.to_str() {
                headers[key.as_str()] = s.into();
            }
        }
        let mut query = json!({});
        for (key, value) in url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        {
            let previous = &mut query[key.as_ref()];
            match previous {
                Value::Null => *previous = value.into_owned().into(),
                Value::Array(items) => items.push(value.into_owned().into()),
                other => *other = json!([other, value]),
            }
        }
        let mut obs = self.observed.lock().unwrap();
        if parts.uri.path() == "/api/deployments/agent/manual-config" {
            obs.downloads += 1;
        }
        obs.requests.push(
            json!({"method":parts.method.as_str(),"path":parts.uri.to_string(),
            "headers":headers,"query":query,"body":body}),
        );
    }
    pub async fn snapshot(&self) -> Result<Value> {
        let app = &self.dashboard;
        let mut nodes = vec![];
        for node in app.core.repository.list(false).await? {
            let mut public = node.public();
            public["nodeId"] = node.id.into();
            for (flat, key) in [
                ("sshHostKey", "hostKey"),
                ("sshUser", "user"),
                ("sshPort", "port"),
                ("sshAuthMethod", "authMethod"),
            ] {
                if let Some(v) = node.ssh.get(key) {
                    public[flat] = v.clone();
                }
            }
            public["configuredKernels"] = json!(node.kernels);
            nodes.push(public);
        }
        let all = app.deployments.list(&[]).await?;
        let tasks: Vec<_> = all.as_object().unwrap().values().collect();
        let jobs = app.jobs.list().await?;
        let policy = app.jobs.policy().await?;
        let artifacts = app.jobs.artifacts(None).await?;
        let flags = self.flags.lock().unwrap();
        let obs = self.observed.lock().unwrap();
        Ok(
            json!({"requests":obs.requests,"nodes":nodes,"deploymentTasks":tasks,"subscriptionJobs":jobs,
            "downloadedManualConfigs":obs.downloads,"config":app.core.config.load()?,"policy":policy,
            "artifacts":artifacts,"webhooks":obs.webhooks,"refreshes":obs.refreshes,"version":VERSION,
            "webhookStatus":flags["webhookStatus"].as_u64().unwrap_or(204)}),
        )
    }
    pub fn failure(&self, method: &str, path: &str) -> Option<Response> {
        let flags = self.flags.lock().unwrap();
        let on = |name: &str| flags[name] == true;
        if path == "/api/main-upgrade" || path.starts_with("/api/main-upgrade/") {
            if method == "GET" {
                return Some(Json(json!({"success":true,"data":{"status":"idle","currentVersion":VERSION,"latestVersion":VERSION,"available":false}})).into_response());
            }
            return Some(StatusCode::FORBIDDEN.into_response());
        }
        let (code, reason, legacy) = match (method, path) {
            ("PATCH", "/api/config") if on("configSaveFailure") => {
                (500, "fixture config save failure", false)
            }
            ("POST", "/api/config/restore") if on("configRestoreFailure") => {
                (500, "fixture last-good restore failure", false)
            }
            ("POST", "/api/subscription-jobs/preflight") if on("subscriptionPreflightFailure") => {
                (503, "fixture subscription preflight failure", false)
            }
            ("POST", "/api/subscription-jobs/preflight") if flags["subscriptionReady"] == false => {
                return Some(Json(json!({"success":true,"data":{"ready":false,"sourcesTotal":0,"nodesEstimated":0,"warnings":[],"blockingErrors":["没有可读来源"]}})).into_response());
            }
            ("POST", "/api/subscription-jobs") if on("subscriptionStartFailure") => {
                (503, "fixture subscription start failure", false)
            }
            ("POST", "/api/subscription-jobs") if flags["subscriptionReady"] == false => {
                (409, "没有可读来源", false)
            }
            ("POST", p)
                if p.starts_with("/api/subscription-jobs/")
                    && p.ends_with("/retry")
                    && on("subscriptionRetryFailure") =>
            {
                (503, "fixture subscription retry failure", false)
            }
            ("PUT", "/api/subscription-policy") if on("policyInvalid") => {
                (422, "订阅策略无效", false)
            }
            ("GET", "/api/logs") if on("logFailure") => (502, "fixture log failure", false),
            ("POST", "/api/convert") if on("conversionFailure") => {
                (500, "fixture converter failure", true)
            }
            ("POST", p) if p.starts_with("/api/cluster/agent/") && on("agentFailure") => {
                (500, "Agent 操作失败（E2E fixture）", true)
            }
            ("POST", "/api/cluster/kernel/detect") if on("kernelFailure") => {
                (500, "运行时检测失败（E2E fixture）", true)
            }
            ("PUT", "/api/cluster/nodes") if on("monitoringFailure") => {
                (500, "Agent 监控配置验证失败（E2E fixture）", true)
            }
            ("POST", p) if p.ends_with("/diagnostics") && on("maintenanceDiagnosticsFailure") => {
                (502, "SSH 连接不可用（E2E fixture）", false)
            }
            ("POST", p) if p.ends_with("/repair") && on("maintenanceAcceptanceFailure") => {
                (502, "修复后公网 HMAC 验收失败（E2E fixture）", false)
            }
            ("POST", p)
                if p.ends_with("/migrate-service") && on("maintenanceAcceptanceFailure") =>
            {
                (
                    502,
                    "迁移后公网 HMAC 验收失败；已恢复迁移前的用户级服务（E2E fixture）",
                    false,
                )
            }
            _ => return None,
        };
        let error = if legacy {
            json!(reason)
        } else {
            json!({"code":"E2E_FAILURE","message":reason,"retryable":true})
        };
        Some(
            (
                StatusCode::from_u16(code).unwrap(),
                Json(json!({"success":false,"timestamp":iso_now(),"error":error})),
            )
                .into_response(),
        )
    }
}
