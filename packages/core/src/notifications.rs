use crate::{Config, StateStore};
use anyhow::{Result, ensure};
use miobridge_protocol::{iso_now, now_ms};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

#[cfg(feature = "test-support")]
pub type Delivery = std::sync::Arc<dyn Fn(&str, &Value) -> u16 + Send + Sync>;

#[derive(Clone)]
pub struct Webhook {
    pub config: Config,
    pub state: StateStore,
    #[cfg(feature = "test-support")]
    pub delivery: Option<Delivery>,
}

impl Webhook {
    pub fn new(config: Config, state: StateStore) -> Self {
        Self {
            config,
            state,
            #[cfg(feature = "test-support")]
            delivery: None,
        }
    }
    async fn deliver(
        &self,
        client: &reqwest::Client,
        url: &url::Url,
        payload: &Value,
    ) -> Option<u16> {
        #[cfg(feature = "test-support")]
        if let Some(delivery) = &self.delivery {
            return Some(delivery(url.as_str(), payload));
        }
        client
            .post(url.clone())
            .json(payload)
            .send()
            .await
            .ok()
            .map(|r| r.status().as_u16())
    }

    pub fn notify(&self, event: &'static str, message: String) {
        let service = self.clone();
        tokio::spawn(async move {
            let _ = service.send(event, &message).await;
        });
    }
    pub async fn send(&self, event: &str, message: &str) -> Result<Option<Value>> {
        let config = self.config.load()?;
        let webhook = &config["notifications"]["webhook"];
        let Some(endpoint) = webhook["url"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if webhook["enabled"] != true
            || (event != "test"
                && !webhook["events"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == event)))
        {
            return Ok(None);
        }
        let url = url::Url::parse(endpoint)?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "Webhook 必须使用 HTTP(S)"
        );
        let timestamp = iso_now();
        let text = format!("[MioBridge] {event}: {message}");
        let payload = match webhook["template"].as_str() {
            Some("telegram") => json!({"chat_id":webhook["target"],"text":text}),
            Some("bark") => json!({"title":"MioBridge","body":text}),
            Some("wechat") => json!({"msgtype":"text","text":{"content":text}}),
            _ => json!({"event":event,"message":message,"timestamp":timestamp}),
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        let mut result = json!({"event":event,"timestamp":timestamp,"ok":false});
        for attempt in 0..4 {
            result["attempts"] = json!(attempt + 1);
            if let Some(code) = self.deliver(&client, &url, &payload).await {
                result["statusCode"] = json!(code);
                if (200..300).contains(&code) {
                    result["ok"] = true.into();
                    break;
                }
            }
            #[cfg(feature = "test-support")]
            if self.delivery.is_some() {
                continue;
            }
            if attempt < 3 {
                tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
            }
        }
        // Store delivery metadata only, never the URL, message or response body.
        let id = format!("{}-{}", now_ms(), Uuid::new_v4());
        result["id"] = id.clone().into();
        self.state
            .write(&format!("notifications/{id}.json"), &result)
            .await?;
        let mut keys = self.state.keys("notifications/").await?;
        keys.sort();
        for key in keys.iter().rev().skip(100) {
            self.state.delete(key).await?;
        }
        Ok(Some(result))
    }
}
