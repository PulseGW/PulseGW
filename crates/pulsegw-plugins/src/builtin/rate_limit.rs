use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;
use governor::{
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed, keyed::DefaultKeyedStateStore},
    Quota, RateLimiter,
};
use http::{Request, Response, StatusCode};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

/// Future Redis-backed rate limiter interface (Phase 4 boundary).
#[async_trait]
pub trait DistributedRateLimiter: Send + Sync {
    async fn check(&self, key: &str) -> PluginResult<bool>;
}

#[derive(Clone, Debug, Deserialize)]
struct RateLimitConfig {
    /// Requests per second.
    #[serde(default = "default_rps")]
    requests_per_second: u32,
    /// Burst capacity.
    #[serde(default = "default_burst")]
    burst: u32,
    /// `global` (default) or `consumer` (per key-auth / api_key identity).
    #[serde(default = "default_key_by")]
    key_by: String,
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

enum LimiterKind {
    Global(RateLimiter<NotKeyed, InMemoryState, DefaultClock>),
    Keyed(RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>),
}

pub struct RateLimitPlugin {
    limiter: LimiterKind,
    key_by: String,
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
            LimiterKind::Keyed(lim) => {
                let key = if self.key_by == "consumer" {
                    ctx.get_ext("consumer")
                        .or_else(|| ctx.get_ext("api_key"))
                        .unwrap_or("anonymous")
                        .to_string()
                } else {
                    "global".into()
                };
                lim.check_key(&key).is_ok()
            }
        };

        if allowed {
            Ok(PluginAction::Continue)
        } else {
            let mut resp: Response<BoxBody> = json_response(
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":"rate limit exceeded"}"#,
            );
            resp.headers_mut().insert(
                http::header::RETRY_AFTER,
                http::HeaderValue::from_static("1"),
            );
            Ok(PluginAction::ShortCircuit(resp))
        }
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
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("rate-limit".into(), e.to_string())
            })?
        };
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
