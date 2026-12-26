//! Framework-independent subscription conversion, storage and node management.
pub mod runtime;
pub mod state;

pub use runtime::RuntimePaths;
pub use state::StateStore;

pub fn digest(input: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(input))
}

pub fn random_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

pub mod config;
pub use config::Config;

pub mod auth;
pub mod notifications;

pub mod proxy;

pub mod nodes;

pub mod conversion;

pub mod external;

pub mod kernels;

pub mod artifacts;
pub mod template;

use anyhow::Result;
use auth::AuthService;
use external::ExternalSources;
use kernels::Mihomo;
use nodes::{AgentClient, Aggregation, NodeRepository};
use notifications::Webhook;
use serde_json::Value;
use std::time::Instant;
use template::Editor;

/// One facade per runtime. Cloning the facade keeps the same HTTP pools,
/// in-flight node requests and revision guards for all application routes.
#[derive(Clone)]
pub struct MioBridgeCore {
    pub config: Config,
    pub state: StateStore,
    pub auth: AuthService,
    pub repository: NodeRepository,
    pub agent: AgentClient,
    pub aggregation: Aggregation,
    pub external: ExternalSources,
    pub mihomo: Mihomo,
    pub notifications: Webhook,
    pub started: Instant,
    #[cfg(feature = "test-support")]
    pub fixture_urls: Option<Vec<String>>,
}
impl MioBridgeCore {
    pub fn discover() -> Result<Self> {
        let paths = RuntimePaths::discover()?;
        let state = StateStore::from_env(&paths)?;
        Self::new(paths, state)
    }
    pub fn new(paths: RuntimePaths, state: StateStore) -> Result<Self> {
        let config = Config::new(paths);
        let mihomo = Mihomo::new(config)?;
        let external = ExternalSources::new(state.clone(), mihomo.executable());
        Ok(Self::with_services(
            state,
            AgentClient::new()?,
            external,
            mihomo,
        ))
    }
    pub fn with_services(
        state: StateStore,
        agent: AgentClient,
        external: ExternalSources,
        mihomo: Mihomo,
    ) -> Self {
        let config = mihomo.config.clone();
        let repository = NodeRepository::new(state.clone());
        let auth = AuthService(state.clone());
        let notifications = Webhook::new(config.clone(), state.clone());
        let aggregation =
            Aggregation::new(repository.clone(), agent.clone(), notifications.clone());
        Self {
            config,
            state,
            auth,
            repository,
            agent,
            aggregation,
            external,
            mihomo,
            notifications,
            started: Instant::now(),
            #[cfg(feature = "test-support")]
            fixture_urls: None,
        }
    }
    pub fn editor(&self) -> Editor {
        Editor {
            config: self.config.clone(),
            state: self.state.clone(),
            external: self.external.clone(),
            mihomo: self.mihomo.clone(),
        }
    }
    pub async fn edit_template(&self, input: Option<Value>, save: bool) -> Result<Value> {
        let managed = self.template_sources().await?;
        self.editor().edit(&managed, input, save).await
    }
    pub async fn update_external(&self, id: &str, data: &Value) -> Result<Option<Value>> {
        let result = self.external.update(id, data).await?;
        if result.is_some() {
            self.editor().prune_removed().await?;
        }
        Ok(result)
    }
    pub async fn delete_external(&self, id: &str) -> Result<bool> {
        let removed = self.external.remove(id).await?;
        if removed {
            self.editor().prune_removed().await?;
        }
        Ok(removed)
    }
    pub async fn refresh_external(&self, id: &str) -> Result<Option<Value>> {
        let result = self.external.refresh(id).await?;
        if result.is_some() {
            self.editor().prune_removed().await?;
        }
        Ok(result)
    }
}

pub mod logs;

pub mod metrics;
