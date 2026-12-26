//! File-backed state and the existing Upstash-compatible REST store.
use crate::{
    digest,
    runtime::{RuntimePaths, atomic_write, private_dir, read_optional, validate_key},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::sleep;
use uuid::Uuid;

const RELEASE: &str = "if redis.call('get', KEYS[1]) == ARGV[1] then
    return redis.call('del', KEYS[1])
end
return 0";
const RENEW: &str = "if redis.call('get', KEYS[1]) == ARGV[1] then
    return redis.call('expire', KEYS[1], 30)
end
return 0";
const REPLACE: &str = "if redis.call('GET', KEYS[1]) ~= ARGV[1] then return 0 end
redis.call('SET', KEYS[1], ARGV[2])
return 1";

struct Redis {
    url: String,
    token: String,
    http: reqwest::Client,
    releases: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}
impl Redis {
    async fn command(&self, command: Value) -> Result<Value> {
        let result = self
            .http
            .post(&self.url)
            .bearer_auth(&self.token)
            .json(&command)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        ensure!(
            result.status().is_success(),
            "Redis REST HTTP {}",
            result.status()
        );
        let mut value: Value = result.json().await.map_err(|e| e.without_url())?;
        if let Some(message) = value["error"].as_str() {
            bail!("Redis: {message}")
        }
        value
            .get_mut("result")
            .map(Value::take)
            .context("Redis REST 响应缺少 result")
    }
}

#[derive(Clone)]
pub struct StateStore {
    root: Arc<PathBuf>,
    redis: Option<Arc<Redis>>,
}

/// The OS releases a file lock even on abrupt process exit. Redis leases use
/// unique owners so a delayed release cannot accidentally delete a later lock.
pub struct StateLock {
    _file: Option<File>,
    remote: Option<(Arc<Redis>, String, String, tokio::task::JoinHandle<()>)>,
}
impl Drop for StateLock {
    fn drop(&mut self) {
        if let Some((redis, key, id, renew)) = self.remote.take() {
            renew.abort();
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let conn = redis.clone();
                let task = rt.spawn(async move {
                    let _ = conn.command(json!(["EVAL", RELEASE, 1, key, id])).await;
                });
                let mut pending = redis.releases.lock().unwrap_or_else(|e| e.into_inner());
                pending.retain(|task| !task.is_finished());
                pending.push(task);
            }
        }
    }
}

pub async fn file_lock(base: &Path, key: &str) -> Result<StateLock> {
    validate_key(key)?;
    let dir = base.join(".locks");
    private_dir(&dir)?;
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(digest(key)))?;
    let start = Instant::now();
    loop {
        match handle.try_lock() {
            Ok(()) => {
                return Ok(StateLock {
                    _file: Some(handle),
                    remote: None,
                });
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                ensure!(
                    start.elapsed() < Duration::from_secs(30),
                    "State lock timed out: {key}"
                );
                sleep(Duration::from_millis(10)).await;
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

impl StateStore {
    pub fn local(base: impl Into<PathBuf>) -> Self {
        Self {
            root: Arc::new(base.into()),
            redis: None,
        }
    }
    pub fn from_env(paths: &RuntimePaths) -> Result<Self> {
        let url = env::var("UPSTASH_REDIS_REST_URL").or_else(|_| env::var("KV_REST_API_URL"));
        let token = env::var("UPSTASH_REDIS_REST_TOKEN").or_else(|_| env::var("KV_REST_API_TOKEN"));
        if let (Ok(url), Ok(token)) = (url, token)
            && !url.is_empty()
            && !token.is_empty()
        {
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            return Ok(Self {
                root: Arc::new(paths.base.clone()),
                redis: Some(Arc::new(Redis {
                    url,
                    token,
                    http,
                    releases: Mutex::default(),
                })),
            });
        }
        Ok(Self::local(paths.base.clone()))
    }
    /// Dropping a guard schedules its owner-checked release. A short-lived CLI
    /// must let those requests finish before the Tokio runtime shuts down.
    pub async fn flush_releases(&self) {
        if let Some(redis) = &self.redis {
            let tasks = {
                let mut pending = redis.releases.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *pending)
            };
            for task in tasks {
                let _ = task.await;
            }
        }
    }
    pub fn is_remote(&self) -> bool {
        self.redis.is_some()
    }
    pub fn root(&self) -> &Path {
        self.root.as_path()
    }
    pub async fn get(&self, key: &str) -> Result<Option<String>> {
        validate_key(key)?;
        if let Some(redis) = &self.redis {
            let item = redis
                .command(json!(["GET", format!("miobridge:{key}")]))
                .await?;
            return match item {
                Value::String(text) => Ok(Some(text)),
                Value::Null => Ok(None),
                _ => bail!("Redis GET 返回了无效的数据类型"),
            };
        }
        read_optional(&self.root.join(key))
    }
    pub async fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.get(key)
            .await?
            .map(|s| serde_json::from_str(&s).with_context(|| format!("无效的状态文件 {key}")))
            .transpose()
    }
    pub async fn write<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> Result<()> {
        self.set(key, &serde_json::to_string(value)?).await
    }
    pub async fn set(&self, key: &str, value: &str) -> Result<()> {
        self.set_ttl(key, value, None).await
    }
    pub async fn set_ttl(&self, key: &str, value: &str, seconds: Option<u64>) -> Result<()> {
        validate_key(key)?;
        if let Some(redis) = &self.redis {
            let mut cmd = json!(["SET", format!("miobridge:{key}"), value]);
            if let Some(ttl) = seconds.filter(|s| *s > 0) {
                cmd.as_array_mut()
                    .unwrap()
                    .extend([json!("EX"), json!(ttl)]);
            }
            ensure!(redis.command(cmd).await? == "OK", "Redis SET 未成功");
            return Ok(());
        }
        let path = self.root.join(key);
        let value = value.to_owned();
        tokio::task::spawn_blocking(move || atomic_write(&path, value)).await?
    }
    pub async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&str>,
        value: &str,
    ) -> Result<bool> {
        validate_key(key)?;
        if let Some(redis) = &self.redis {
            let k = format!("miobridge:{key}");
            return if let Some(old) = expected {
                let reply = redis
                    .command(json!(["EVAL", REPLACE, 1, k, old, value]))
                    .await?;
                Ok(reply == 1)
            } else {
                Ok(redis.command(json!(["SET", k, value, "NX"])).await? == "OK")
            };
        }
        let _lock = self.lock(key).await?;
        if self.get(key).await?.as_deref() != expected {
            return Ok(false);
        }
        self.set(key, value).await?;
        Ok(true)
    }
    pub async fn delete(&self, key: &str) -> Result<()> {
        validate_key(key)?;
        if let Some(redis) = &self.redis {
            redis
                .command(json!(["DEL", format!("miobridge:{key}")]))
                .await?;
        } else if let Err(e) = fs::remove_file(self.root.join(key))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(())
    }
    pub async fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        if !prefix.is_empty() {
            validate_key(prefix.trim_end_matches('/'))?;
        }
        if let Some(redis) = &self.redis {
            let mut escaped = String::from("miobridge:");
            for c in prefix.chars() {
                if "*?[]\\".contains(c) {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            let result = redis
                .command(json!(["KEYS", format!("{escaped}*")]))
                .await?;
            let mut keys: Vec<_> = result
                .as_array()
                .context("Redis KEYS 返回了无效的数据类型")?
                .iter()
                .filter_map(|v| v.as_str()?.strip_prefix("miobridge:"))
                .filter(|key| key.starts_with(prefix) && validate_key(key).is_ok())
                .map(str::to_owned)
                .collect();
            keys.sort();
            return Ok(keys);
        }
        let (parent, name) = prefix.split_at(prefix.rfind('/').map_or(0, |i| i + 1));
        let entries = match fs::read_dir(self.root.join(parent)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut keys = vec![];
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(item) = entry.file_name().to_str()
                && item.starts_with(name)
            {
                keys.push(format!("{parent}{item}"));
            }
        }
        keys.sort();
        Ok(keys)
    }
    pub async fn lock(&self, key: &str) -> Result<StateLock> {
        validate_key(key)?;
        let Some(redis) = &self.redis else {
            return file_lock(&self.root, key).await;
        };
        let key = format!("miobridge:lock:{key}");
        let id = Uuid::new_v4().to_string();
        let start = Instant::now();
        loop {
            if redis
                .command(json!(["SET", key, id, "NX", "EX", 30]))
                .await?
                == "OK"
            {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(30),
                "获取 {key} 分布式锁超时"
            );
            sleep(Duration::from_millis(100)).await;
        }
        let (conn, k, owner) = (redis.clone(), key.clone(), id.clone());
        let renew = tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(10)).await;
                let result = conn.command(json!(["EVAL", RENEW, 1, k, owner])).await;
                if !matches!(result,Ok(v) if v==1) {
                    break;
                }
            }
        });
        Ok(StateLock {
            _file: None,
            remote: Some((redis.clone(), key, id, renew)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn contention_serializes_independent_handles() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::local(dir.path());
        let mut jobs = Vec::new();
        for _ in 0..12 {
            let other = StateStore::local(dir.path());
            jobs.push(tokio::spawn(async move {
                let _lock = other.lock("counter").await.unwrap();
                let value = other.read::<u32>("counter").await.unwrap().unwrap_or(0);
                tokio::task::yield_now().await;
                other.write("counter", &(value + 1)).await.unwrap();
            }));
        }
        for job in jobs {
            job.await.unwrap()
        }
        assert_eq!(store.read::<u32>("counter").await.unwrap(), Some(12));
    }
    #[tokio::test]
    async fn conditional_write_and_key_listing() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::local(dir.path());
        assert!(state.compare_and_set("nodes/one", None, "a").await.unwrap());
        assert!(!state.compare_and_set("nodes/one", None, "b").await.unwrap());
        assert!(
            state
                .compare_and_set("nodes/one", Some("a"), "c")
                .await
                .unwrap()
        );
        state.set("nodes/two", "two").await.unwrap();
        assert_eq!(
            state.keys("nodes/").await.unwrap(),
            vec!["nodes/one", "nodes/two"]
        );
        state.delete("nodes/one").await.unwrap();
        assert_eq!(state.keys("nodes/o").await.unwrap(), Vec::<String>::new());
        assert!(state.get("../private").await.is_err());
        assert!(state.keys("/etc").await.is_err());
    }
}

#[cfg(test)]
mod redis_tests;
