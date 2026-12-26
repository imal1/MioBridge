use super::{Outcome, localize, string};
use anyhow::Result;
use miobridge::dashboard::daemon::{Address, Daemon};
use miobridge_core::{MioBridgeCore, auth::AuthConfig};
use miobridge_protocol::VERSION;
use qrcode::{Color, EcLevel, QrCode};
use serde_json::Value;

fn yes_no(value: &Value) -> &'static str {
    if value == true { "yes" } else { "no" }
}
fn address(base: &str, auth: &AuthConfig) -> String {
    let mut url = format!("{base}/clash.yaml");
    if auth.subscription_required {
        url.push_str("?token=");
        url.push_str(&auth.subscription_token);
    }
    url
}
pub(super) async fn subscription(core: &MioBridgeCore, qr: bool) -> Result<Outcome> {
    let base = Address::from_config(&core.config)?.public;
    let auth = core.auth.ensure(None).await?;
    let mut url = address(&base, &auth);
    if qr {
        let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M)?;
        for y in 0..code.width() + 4 {
            url.push('\n');
            for x in 0..code.width() + 4 {
                let black = x >= 2
                    && y >= 2
                    && x < code.width() + 2
                    && y < code.width() + 2
                    && code[(x - 2, y - 2)] == Color::Dark;
                url.push_str(if black { "██" } else { "  " });
            }
        }
    }
    Ok(Outcome::ok(url))
}

pub(super) async fn status(core: &MioBridgeCore, json: bool) -> Result<Outcome> {
    let daemon = Daemon::new(&core.config)?;
    let (status, service, metrics) = tokio::join!(core.status(), daemon.status(), core.metrics());
    let mut data = status?;
    let metrics = metrics?;
    let base = &daemon.address.public;
    let url = address(base, &core.auth.ensure(None).await?);
    if json {
        data["dashboard"] = service.state.into();
        data["onlineServers"] = metrics["onlineNodes"].clone();
        data["enabledServers"] = metrics["enabledNodes"].clone();
        if !metrics["lastGeneration"].is_null() {
            data["lastGeneration"] = metrics["lastGeneration"].clone();
        }
        data["subscriptionUrl"] = url.into();
        return Outcome::json(data);
    }
    let mihomo = if data["mihomoAvailable"] == true {
        format!(
            "available ({})",
            data["mihomoVersion"].as_str().unwrap_or("unknown")
        )
    } else {
        "unavailable".into()
    };
    let mut lines = vec![
        format!("MioBridge {VERSION}"),
        format!(
            "{}: {}",
            localize("Clash config", "Clash 配置"),
            yes_no(&data["clashExists"])
        ),
        format!("Mihomo: {mihomo}"),
        format!(
            "{}: {}",
            localize("Nodes", "代理节点"),
            data["nodesCount"].as_u64().unwrap_or_default()
        ),
        format!("{}: {}s", localize("Uptime", "运行时间"), data["uptime"]),
    ];
    if let Some(date) = data["clashLastUpdated"].as_str() {
        lines.push(format!("{}: {date}", localize("Last update", "上次更新")));
    }
    lines.extend([
        format!(
            "{}: {} {base}",
            localize("Dashboard", "控制台"),
            service.state
        ),
        format!(
            "{}: {}/{}",
            localize("Servers online", "服务器在线"),
            metrics["onlineNodes"],
            metrics["enabledNodes"]
        ),
        format!(
            "{}: {}",
            localize("Last generation", "上次生成"),
            metrics["lastGeneration"]["status"].as_str().unwrap_or("—")
        ),
        format!("{}: {url}", localize("Subscription URL", "订阅地址")),
    ]);
    Ok(Outcome::ok(lines.join("\n")))
}
pub(super) async fn metrics(core: &MioBridgeCore, json: bool) -> Result<Outcome> {
    let data = core.metrics().await?;
    if json {
        return Outcome::json(data);
    }
    let clash = &data["artifacts"]["clash"];
    let age = clash["ageSeconds"]
        .as_i64()
        .map(|n| format!(" ({n}s old)"))
        .unwrap_or_default();
    let mut lines = vec![
        format!("MioBridge {VERSION}"),
        format!("Uptime: {}s", data["uptime"]),
        format!(
            "Nodes: {}/{} online",
            data["onlineNodes"], data["enabledNodes"]
        ),
        format!("Sources: {}", data["sources"]),
        format!("Proxies: {}", data["proxies"]),
        format!(
            "Mihomo: {}",
            if data["mihomoAvailable"] == true {
                "available"
            } else {
                "unavailable"
            }
        ),
        format!("Clash: {}{age}", yes_no(&clash["exists"])),
    ];
    let last = &data["lastGeneration"];
    if let Some(status) = last["status"].as_str() {
        let duration = last["durationMs"]
            .as_i64()
            .map(|n| format!(" ({n}ms)"))
            .unwrap_or_default();
        lines.push(format!(
            "Last generation: {status} at {}{duration}",
            string(&last["timestamp"])
        ));
    }
    Ok(Outcome::ok(lines.join("\n")))
}
pub(super) async fn update(core: &MioBridgeCore, json: bool) -> Result<Outcome> {
    let data = core.update_subscription(None, None).await?;
    let success = data["success"] == true && data["clashGenerated"] == true;
    let message = if json {
        data.to_string()
    } else {
        let warnings = data["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let warnings = if warnings.is_empty() {
            warnings
        } else {
            format!("\nWarnings:\n{warnings}")
        };
        format!(
            "{}\nNodes: {}\nClash generated: {}\nBackup: {}{warnings}",
            string(&data["message"]),
            data["nodesCount"],
            yes_no(&data["clashGenerated"]),
            data["backupCreated"]
        )
    };
    Ok(Outcome::new(message, success))
}
