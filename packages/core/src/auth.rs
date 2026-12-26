//! Token, password and signed cookie compatibility with MioBridge 2.x.
use crate::{StateStore, random_token};
use anyhow::{Result, bail, ensure};
use hmac::{Hmac, Mac};
use miobridge_protocol::now_ms;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;

const KEY: &str = "auth.yaml";
pub const COOKIE: &str = "miobridge_session";
const SESSION_TTL_MS: i64 = 86_400_000;

// Each scrypt invocation needs a 32 MiB working set. Keep the existing
// request admission limit, but only allocate one working set per process.
static PASSWORD_WORK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Serialize, Deserialize)]
pub struct Administrator {
    username: String,
    salt: String,
    scrypt_hash: String,
}

#[derive(Serialize, Deserialize)]
pub struct AuthConfig {
    pub admin_token: String,
    pub subscription_token: String,
    pub subscription_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    administrator: Option<Administrator>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    revoked_sessions: BTreeMap<String, i64>,
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn equal(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}
fn valid_password(password: &str) -> bool {
    (1..=1024).contains(&password.len())
}

async fn hash(password: &str, salt: &str) -> Result<String> {
    let salt = hex::decode(salt)?;
    let permit = PASSWORD_WORK.lock().await;
    let password = password.as_bytes().to_vec();
    tokio::task::spawn_blocking(move || {
        // A disconnected client cannot cancel an already running worker.
        let _permit = permit;
        let mut result = [0_u8; 32];
        let params = scrypt::Params::new(15, 8, 3, 32).expect("fixed scrypt parameters");
        scrypt::scrypt(&password, &salt, &params, &mut result)
            .map_err(|_| anyhow::anyhow!("密码处理失败"))?;
        Ok(hex::encode(result))
    })
    .await?
}

struct Session<'a> {
    expires: i64,
    nonce: &'a str,
    signature: &'a str,
}
fn session(cookie: &str) -> Option<Session<'_>> {
    let raw = cookie
        .split(';')
        .find_map(|field| field.trim().strip_prefix("miobridge_session="))?;
    let mut parts = raw.split('.');
    let expires = parts.next()?;
    let nonce = parts.next()?;
    let signature = parts.next()?;
    if !expires.bytes().all(|c| c.is_ascii_digit())
        || !valid_hex(nonce)
        || !valid_hex(signature)
        || parts.next().is_some()
    {
        return None;
    }
    Some(Session {
        expires: expires.parse().ok()?,
        nonce,
        signature,
    })
}
pub fn expires_at(cookie: &str) -> Option<i64> {
    session(cookie).map(|s| s.expires)
}

impl AuthConfig {
    fn parse(raw: &str) -> Result<Self> {
        // Most requests read JSON produced by this service. Hand-authored YAML
        // remains valid, and parsing failures never regenerate administrator keys.
        let cfg: Self = serde_json::from_str(raw)
            .or_else(|_| serde_yaml_ng::from_str(raw))
            .map_err(|_| anyhow::anyhow!("auth.yaml 无效，请从备份恢复"))?;
        ensure!(
            valid_hex(&cfg.admin_token)
                && valid_hex(&cfg.subscription_token)
                && cfg
                    .administrator
                    .as_ref()
                    .is_none_or(|admin| !admin.username.is_empty()
                        && valid_hex(&admin.salt)
                        && valid_hex(&admin.scrypt_hash)),
            "auth.yaml 无效，请从备份恢复"
        );
        Ok(cfg)
    }
    fn signature(&self, payload: &str) -> String {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.admin_token.as_bytes()).expect("HMAC key");
        if let Some(admin) = &self.administrator {
            mac.update(admin.salt.as_bytes());
            mac.update(b".");
        }
        mac.update(payload.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }
    fn issue_session(&self) -> Result<String> {
        let payload = format!("{}.{}", now_ms() + SESSION_TTL_MS, random_token()?);
        Ok(format!("{payload}.{}", self.signature(&payload)))
    }
    fn authentic(&self, session: &Session<'_>) -> bool {
        session.expires > now_ms()
            && !self.revoked_sessions.contains_key(session.nonce)
            && equal(
                session.signature,
                &self.signature(&format!("{}.{}", session.expires, session.nonce)),
            )
    }
    pub fn authorized(&self, cookie: &str, authorization: &str) -> bool {
        authorization
            .strip_prefix("Bearer ")
            .is_some_and(|token| equal(token, &self.admin_token))
            || session(cookie).is_some_and(|session| self.authentic(&session))
    }
    pub fn subscription_authorized(&self, token: &str) -> bool {
        !self.subscription_required || equal(token, &self.subscription_token)
    }
    pub fn has_admin(&self) -> bool {
        self.administrator.is_some()
    }
    pub fn login(&self, token: &str) -> Result<Option<String>> {
        if equal(token, &self.admin_token) {
            self.issue_session().map(Some)
        } else {
            Ok(None)
        }
    }
    pub async fn login_password(&self, username: &str, password: &str) -> Result<Option<String>> {
        let Some(admin) = &self.administrator else {
            return Ok(None);
        };
        if !valid_password(password) || username.encode_utf16().count() > 128 {
            return Ok(None);
        }
        let key = hash(password, &admin.salt).await?;
        if equal(&admin.scrypt_hash, &key) && username.trim() == admin.username {
            self.issue_session().map(Some)
        } else {
            Ok(None)
        }
    }
}

#[derive(Clone)]
pub struct AuthService(pub StateStore);
impl AuthService {
    async fn update(
        &self,
        new_install: Option<bool>,
        change: impl Fn(&mut AuthConfig) -> Result<()>,
    ) -> Result<AuthConfig> {
        // Re-read after a lost CAS. A concurrent logout or credential rotation
        // must survive even when a Redis lease expires between reads.
        for _ in 0..10 {
            let raw = self.0.get(KEY).await?;
            let mut cfg = if let Some(existing) = raw.as_deref() {
                AuthConfig::parse(existing)?
            } else {
                let subscription_required = match new_install {
                    Some(v) => v,
                    None => {
                        self.0.get("config.yaml").await?.is_none()
                            && self.0.get("nodes.yaml").await?.is_none()
                    }
                };
                AuthConfig {
                    admin_token: random_token()?,
                    subscription_token: random_token()?,
                    subscription_required,
                    administrator: None,
                    revoked_sessions: BTreeMap::new(),
                }
            };
            change(&mut cfg)?;
            let next = serde_json::to_string(&cfg)?;
            if raw.as_deref() == Some(&next)
                || self.0.compare_and_set(KEY, raw.as_deref(), &next).await?
            {
                return Ok(cfg);
            }
        }
        bail!("认证状态并发更新冲突，请重试")
    }

    pub async fn ensure(&self, new_install: Option<bool>) -> Result<AuthConfig> {
        if let Some(raw) = self.0.get(KEY).await? {
            return AuthConfig::parse(&raw);
        }
        self.update(new_install, |_| Ok(())).await
    }
    pub async fn set_credentials(&self, username: &str, password: &str, reset: bool) -> Result<()> {
        let username = username.trim();
        ensure!(
            (1..=128).contains(&username.encode_utf16().count()),
            "用户名长度应为 1 至 128 个字符"
        );
        ensure!(valid_password(password), "密码不能为空且最多为 1024 字节");
        let salt = random_token()?;
        let key = hash(password, &salt).await?;
        self.update(None, |cfg| {
            if reset {
                ensure!(
                    cfg.administrator
                        .as_ref()
                        .is_some_and(|a| a.username == username),
                    "管理员账号不存在，请检查用户名"
                )
            } else {
                ensure!(
                    cfg.administrator.is_none(),
                    "管理员已存在，请使用 miobridge auth reset-password"
                )
            }
            cfg.administrator = Some(Administrator {
                username: username.into(),
                salt: salt.clone(),
                scrypt_hash: key.clone(),
            });
            cfg.revoked_sessions.clear();
            Ok(())
        })
        .await?;
        Ok(())
    }
    pub async fn rotate(&self, subscription: bool) -> Result<AuthConfig> {
        self.update(None, |cfg| {
            if subscription {
                cfg.subscription_token = random_token()?
            } else {
                cfg.admin_token = random_token()?;
                cfg.revoked_sessions.clear();
            }
            Ok(())
        })
        .await
    }
    pub async fn enable_subscriptions(&self) -> Result<()> {
        self.update(None, |cfg| {
            cfg.subscription_required = true;
            Ok(())
        })
        .await?;
        Ok(())
    }
    pub async fn logout(&self, cookie: &str) -> Result<()> {
        let Some(session) = session(cookie) else {
            return Ok(());
        };
        self.update(None, |cfg| {
            if cfg.authentic(&session) {
                let now = now_ms();
                cfg.revoked_sessions.retain(|_, expires| *expires > now);
                cfg.revoked_sessions
                    .insert(session.nonce.into(), session.expires);
            }
            Ok(())
        })
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn cancelled_password_waiters_do_not_block_following_logins() {
        let busy = PASSWORD_WORK.lock().await;
        let salt = "ab".repeat(32);
        let mut cancelled = Box::pin(hash("cancelled", &salt));
        let mut next = Box::pin(hash("fixture 密码", &salt));
        assert!(futures_util::poll!(&mut cancelled).is_pending());
        assert!(futures_util::poll!(&mut next).is_pending());
        drop(cancelled);
        drop(busy);
        // The next queued request owns the slot even before being polled again.
        assert!(PASSWORD_WORK.try_lock().is_err());
        assert_eq!(
            next.await.unwrap(),
            "95cb3419f3d4e486090faaefed62e1f40bd259f821d482eba9cb1fcf34437209"
        );
    }

    #[tokio::test]
    async fn reads_node_scrypt_and_cookie_vectors() {
        let cfg = AuthConfig::parse(
            &json!({"admin_token":"a".repeat(64),"subscription_token":"b".repeat(64),
            "subscription_required":true,"administrator":{"username":"owner","salt":"ab".repeat(32),
                "scrypt_hash":"95cb3419f3d4e486090faaefed62e1f40bd259f821d482eba9cb1fcf34437209"}})
            .to_string(),
        )
        .unwrap();
        assert!(
            cfg.login_password("owner", "fixture 密码")
                .await
                .unwrap()
                .is_some()
        );
        let cookie = format!(
            "x=1; miobridge_session=4102444800000.{}.cbe33b84042dcc422deccead821f846c9b4c8792b7387e60ef712ce6ea8d2f7a",
            "c".repeat(64)
        );
        assert!(cfg.authorized(&cookie, ""));
        assert!(!cfg.authorized(&cookie.replace("4102444800000", "4102444800001"), ""));
        assert!(!cfg.authorized(&(cookie + ".extra"), ""));
    }
    #[tokio::test]
    async fn concurrent_logouts_and_rotations_do_not_clobber_each_other() {
        let d = tempfile::tempdir().unwrap();
        let service = AuthService(StateStore::local(d.path()));
        let (one, two) = tokio::join!(service.ensure(None), service.ensure(None));
        let cfg = one.unwrap();
        assert!(cfg.subscription_required);
        assert_eq!(cfg.admin_token, two.unwrap().admin_token);
        let cookie = || {
            format!(
                "miobridge_session={}",
                cfg.login(&cfg.admin_token).unwrap().unwrap()
            )
        };
        let (a, b, active) = (cookie(), cookie(), cookie());
        let (ra, rb, rotated) =
            tokio::join!(service.logout(&a), service.logout(&b), service.rotate(true));
        ra.unwrap();
        rb.unwrap();
        let after = service.ensure(None).await.unwrap();
        assert_ne!(cfg.subscription_token, after.subscription_token);
        assert_eq!(
            rotated.unwrap().subscription_token,
            after.subscription_token
        );
        assert!(!after.authorized(&a, ""));
        assert!(!after.authorized(&b, ""));
        assert!(after.authorized(&active, ""));
        let changed = service.rotate(false).await.unwrap();
        assert!(!changed.authorized(&active, ""));
        assert!(!changed.authorized("", &format!("Bearer {}", cfg.admin_token)));
    }
    #[tokio::test]
    async fn upgrade_preserves_public_subscription_and_corruption_does_not_reset_tokens() {
        let d = tempfile::tempdir().unwrap();
        let store = StateStore::local(d.path());
        store.set("nodes.yaml", "nodes: []").await.unwrap();
        let auth = AuthService(store.clone());
        assert!(auth.ensure(None).await.unwrap().subscription_authorized(""));
        auth.enable_subscriptions().await.unwrap();
        assert!(!auth.ensure(None).await.unwrap().subscription_authorized(""));
        store.set(KEY, "invalid").await.unwrap();
        assert!(auth.ensure(None).await.is_err());
        assert_eq!(store.get(KEY).await.unwrap().as_deref(), Some("invalid"));
    }
}
