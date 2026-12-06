use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;
use governor::{
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed, keyed::DefaultKeyedStateStore},
    Quota, RateLimiter,
};
use http::{Request, Response, StatusCode};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

/// Distributed rate limiter backend (Redis).
#[async_trait]
pub trait DistributedRateLimiter: Send + Sync {
    async fn check(&self, key: &str) -> PluginResult<bool>;
}

#[derive(Clone, Debug, Deserialize)]
struct RateLimitConfig {
    /// Requests per second (used to size the fixed window).
    #[serde(default = "default_rps")]
    requests_per_second: u32,
    /// Burst / max requests allowed in the window.
    #[serde(default = "default_burst")]
    burst: u32,
    /// `global` (default) or `consumer` (per key-auth / api_key identity).
    #[serde(default = "default_key_by")]
    key_by: String,
    /// Optional Redis URL. Falls back to `PULSEGW_REDIS_URL`.
    #[serde(default)]
    redis_url: Option<String>,
    /// Key prefix in Redis (default `pulsegw:rl`).
    #[serde(default = "default_prefix")]
    redis_prefix: String,
}

fn default_rps() -> u32 {
    100
}

fn default_burst() -> u32 {
    100
}

fn default_key_by() -> String {
    "global".into()
}

fn default_prefix() -> String {
    "pulsegw:rl".into()
}

fn resolve_redis_url(cfg: &RateLimitConfig) -> Option<String> {
    cfg.redis_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("PULSEGW_REDIS_URL").ok())
        .filter(|s| !s.trim().is_empty())
}

/// Derive a key-HMAC secret from Redis URL password and/or `PULSEGW_REDIS_KEY_HMAC`.
fn redis_key_hmac_secret(url: &str) -> String {
    if let Ok(explicit) = std::env::var("PULSEGW_REDIS_KEY_HMAC") {
        if !explicit.trim().is_empty() {
            return explicit;
        }
    }
    // Prefer the Redis password embedded in the URL when present.
    if let Some(rest) = url.strip_prefix("redis://").or_else(|| url.strip_prefix("rediss://"))
    {
        if let Some(at) = rest.find('@') {
            let creds = &rest[..at];
            if let Some((_, pass)) = creds.split_once(':') {
                if !pass.is_empty() {
                    return pass.to_string();
                }
            }
        }
    }
    // Fallback: namespace with URL host so keys aren't trivially guessable across tenants.
    url.to_string()
}

fn hmac_identity(secret: &str, identity: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.update(b"|");
    hasher.update(identity.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Fixed-window counter in Redis: at most `limit` hits per 1s bucket.
pub struct RedisRateLimiter {
    conn: ConnectionManager,
    limit: u32,
    prefix: String,
    key_secret: String,
}

impl RedisRateLimiter {
    pub async fn connect(
        url: &str,
        limit: u32,
        prefix: String,
        key_secret: String,
    ) -> PluginResult<Self> {
        let client = redis::Client::open(url).map_err(|e| {
            PluginError::Config("rate-limit".into(), format!("invalid redis_url: {e}"))
        })?;
        let conn = ConnectionManager::new(client).await.map_err(|e| {
            PluginError::Config("rate-limit".into(), format!("redis connect failed: {e}"))
        })?;
        Ok(Self {
            conn,
            limit: limit.max(1),
            prefix,
            key_secret,
        })
    }
}

#[async_trait]
impl DistributedRateLimiter for RedisRateLimiter {
    async fn check(&self, key: &str) -> PluginResult<bool> {
        let bucket = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let id = hmac_identity(&self.key_secret, key);
        let redis_key = format!("{}:{}:{}", self.prefix, id, bucket);
        let mut conn = self.conn.clone();
        let count: u64 = conn.incr(&redis_key, 1u64).await.map_err(|e| {
            PluginError::Runtime("rate-limit".into(), format!("redis INCR failed: {e}"))
        })?;
        if count == 1 {
            let _: () = conn.expire(&redis_key, 2i64).await.map_err(|e| {
                PluginError::Runtime("rate-limit".into(), format!("redis EXPIRE failed: {e}"))
            })?;
        }
        Ok(count <= u64::from(self.limit))
    }
}

/// Lazily connects to Redis on first request (avoids `block_on` inside the async runtime).
struct LazyRedisLimiter {
    url: String,
    limit: u32,
    prefix: String,
    key_secret: String,
    cell: OnceCell<Arc<dyn DistributedRateLimiter>>,
}

impl LazyRedisLimiter {
    async fn get(&self) -> PluginResult<&Arc<dyn DistributedRateLimiter>> {
        self.cell
            .get_or_try_init(|| async {
                let lim = RedisRateLimiter::connect(
                    &self.url,
                    self.limit,
                    self.prefix.clone(),
                    self.key_secret.clone(),
                )
                .await?;
                Ok(Arc::new(lim) as Arc<dyn DistributedRateLimiter>)
            })
            .await
    }
}

enum LimiterKind {
    Global(RateLimiter<NotKeyed, InMemoryState, DefaultClock>),
    Keyed(RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>),
    Distributed(Arc<dyn DistributedRateLimiter>),
    DistributedLazy(LazyRedisLimiter),
}

pub struct RateLimitPlugin {
    limiter: LimiterKind,
    key_by: String,
}

impl RateLimitPlugin {
    fn identity_key(&self, ctx: &ProxyContext) -> String {
        if self.key_by == "consumer" {
            ctx.get_ext("consumer")
                .or_else(|| ctx.get_ext("api_key"))
                .unwrap_or("anonymous")
                .to_string()
        } else {
            "global".into()
        }
    }
}

#[async_trait]
impl Plugin for RateLimitPlugin {
    fn name(&self) -> &str {
        "rate-limit"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let allowed = match &self.limiter {
            LimiterKind::Global(lim) => lim.check().is_ok(),
            LimiterKind::Keyed(lim) => lim.check_key(&self.identity_key(ctx)).is_ok(),
            LimiterKind::Distributed(lim) => lim.check(&self.identity_key(ctx)).await?,
            LimiterKind::DistributedLazy(lazy) => {
                lazy.get().await?.check(&self.identity_key(ctx)).await?
            }
        };

        if allowed {
            Ok(PluginAction::Continue)
        } else {
            let mut resp: Response<BoxBody> = json_response(
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":"rate limit exceeded"}"#,
            );
            let headers = resp.headers_mut();
            headers.insert(
                http::header::RETRY_AFTER,
                http::HeaderValue::from_static("1"),
            );
            headers.insert(
                "X-RateLimit-Remaining",
                http::HeaderValue::from_static("0"),
            );
            headers.insert(
                "X-RateLimit-Reset",
                http::HeaderValue::from_static("1"),
            );
            Ok(PluginAction::ShortCircuit(resp))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_key_hmac_is_stable_and_secret_dependent() {
        let a = hmac_identity("secret-a", "consumer-1");
        let b = hmac_identity("secret-a", "consumer-1");
        let c = hmac_identity("secret-b", "consumer-1");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn redis_key_secret_prefers_url_password() {
        let s = redis_key_hmac_secret("redis://:s3cret@redis:6379");
        assert_eq!(s, "s3cret");
    }
}

pub struct RateLimitFactory;

impl PluginFactory for RateLimitFactory {
    fn name(&self) -> &'static str {
        "rate-limit"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: RateLimitConfig = if config.is_null() {
            RateLimitConfig {
                requests_per_second: default_rps(),
                burst: default_burst(),
                key_by: default_key_by(),
                redis_url: None,
                redis_prefix: default_prefix(),
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("rate-limit".into(), e.to_string())
            })?
        };

        let limit = cfg.burst.max(cfg.requests_per_second).max(1);

        if let Some(url) = resolve_redis_url(&cfg) {
            let prefix = if cfg.redis_prefix.trim().is_empty() {
                default_prefix()
            } else {
                cfg.redis_prefix.clone()
            };
            let key_secret = redis_key_hmac_secret(&url);
            // Defer Redis connect until the first request — `create()` runs on the
            // request path inside the Tokio runtime, so `block_on` would panic.
            return Ok(Arc::new(RateLimitPlugin {
                limiter: LimiterKind::DistributedLazy(LazyRedisLimiter {
                    url,
                    limit,
                    prefix,
                    key_secret,
                    cell: OnceCell::new(),
                }),
                key_by: cfg.key_by,
            }));
        }

        let rps = NonZeroU32::new(cfg.requests_per_second.max(1)).unwrap();
        let burst = NonZeroU32::new(cfg.burst.max(1)).unwrap();
        let quota = Quota::per_second(rps).allow_burst(burst);
        let limiter = if cfg.key_by == "consumer" {
            LimiterKind::Keyed(RateLimiter::keyed(quota))
        } else {
            LimiterKind::Global(RateLimiter::direct(quota))
        };
        Ok(Arc::new(RateLimitPlugin {
            limiter,
            key_by: cfg.key_by,
        }))
    }
}
