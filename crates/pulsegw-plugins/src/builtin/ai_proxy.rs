//! AI / LLM proxy helpers: model allowlist, prompt cache, token estimate + usage metering.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use governor::{
    clock::DefaultClock, state::keyed::DefaultKeyedStateStore, Quota, RateLimiter,
};
use http::{header, HeaderValue, Request, Response, StatusCode};
use http_body_util::BodyExt;
use metrics::counter;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct AiProxyConfig {
    /// Allowed model names (OpenAI-compatible `model` JSON field). Empty = allow all.
    #[serde(default)]
    allow_models: Vec<String>,
    /// Reject prompts larger than this many estimated tokens (chars/4).
    #[serde(default = "default_max_prompt_tokens")]
    max_prompt_tokens: u32,
    /// Estimated tokens per second per consumer (0 = disabled).
    #[serde(default)]
    tokens_per_second: u32,
    #[serde(default = "default_token_burst")]
    token_burst: u32,
    /// Inject this model via JSON if client omits one.
    #[serde(default)]
    default_model: Option<String>,
    /// Cache identical prompt bodies for this many seconds (0 = disabled).
    #[serde(default)]
    cache_ttl_seconds: u64,
    #[serde(default = "default_cache_max_entries")]
    cache_max_entries: usize,
}

fn default_max_prompt_tokens() -> u32 {
    8_000
}

fn default_token_burst() -> u32 {
    16_000
}

fn default_cache_max_entries() -> usize {
    256
}

type TokenLimiter = RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>;

#[derive(Clone)]
struct CacheEntry {
    status: StatusCode,
    headers: http::HeaderMap,
    body: Bytes,
    expires: Instant,
}

struct PromptCache {
    entries: HashMap<u64, CacheEntry>,
}

impl PromptCache {
    fn get(&mut self, key: u64) -> Option<CacheEntry> {
        let now = Instant::now();
        if let Some(e) = self.entries.get(&key) {
            if e.expires > now {
                return Some(e.clone());
            }
        }
        self.entries.remove(&key);
        None
    }

    fn put(&mut self, key: u64, entry: CacheEntry, max: usize) {
        let now = Instant::now();
        self.entries.retain(|_, e| e.expires > now);
        if self.entries.len() >= max {
            if let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.expires)
                .map(|(k, _)| *k)
            {
                self.entries.remove(&victim);
            }
        }
        self.entries.insert(key, entry);
    }
}

pub struct AiProxyPlugin {
    allow_models: Vec<String>,
    max_prompt_tokens: u32,
    default_model: Option<String>,
    token_limiter: Option<TokenLimiter>,
    cache_ttl: Option<Duration>,
    cache_max_entries: usize,
    cache: Option<Arc<Mutex<PromptCache>>>,
}

fn estimate_tokens(text: &str) -> u32 {
    ((text.len() as u32) / 4).max(1)
}

fn body_hash(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn record_prompt_tokens(model: &str, source: &str, n: u64) {
    counter!(
        "pulsegw_ai_prompt_tokens_total",
        "model" => model.to_string(),
        "source" => source.to_string()
    )
    .increment(n);
}

fn record_completion_tokens(model: &str, n: u64) {
    counter!(
        "pulsegw_ai_completion_tokens_total",
        "model" => model.to_string()
    )
    .increment(n);
}

fn record_cache(hit: bool) {
    counter!(
        "pulsegw_ai_cache_total",
        "result" => if hit { "hit" } else { "miss" }.to_string()
    )
    .increment(1);
}

#[async_trait]
impl Plugin for AiProxyPlugin {
    fn name(&self) -> &str {
        "ai-proxy"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let body = std::mem::replace(req.body_mut(), full_body(""));
        let collected = body.collect().await.map_err(|e| {
            PluginError::Runtime("ai-proxy".into(), format!("read body: {e}"))
        })?;
        let bytes = collected.to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();

        if let (Some(ttl), Some(cache)) = (self.cache_ttl, &self.cache) {
            let key = body_hash(&bytes);
            ctx.set_ext("ai_cache_key", key.to_string());
            let hit = {
                let mut store = cache.lock().unwrap_or_else(|e| e.into_inner());
                store.get(key)
            };
            if let Some(entry) = hit {
                record_cache(true);
                let mut resp = Response::builder()
                    .status(entry.status)
                    .body(full_body(entry.body))
                    .expect("cached ai response");
                *resp.headers_mut() = entry.headers;
                resp.headers_mut().insert(
                    header::HeaderName::from_static("x-cache"),
                    HeaderValue::from_static("HIT"),
                );
                return Ok(PluginAction::ShortCircuit(resp));
            }
            record_cache(false);
            ctx.set_ext("ai_cache_miss", "1");
            let _ = ttl; // used when storing on response
        }

        *req.body_mut() = full_body(bytes.clone());

        let prompt_tokens = estimate_tokens(&text);
        if prompt_tokens > self.max_prompt_tokens {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!(
                    r#"{{"error":"prompt too large","estimated_tokens":{prompt_tokens},"max":{}}}"#,
                    self.max_prompt_tokens
                ),
            )));
        }

        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(model) = v.get("model").and_then(|m| m.as_str()) {
                if !self.allow_models.is_empty()
                    && !self.allow_models.iter().any(|m| m == model)
                {
                    return Ok(PluginAction::ShortCircuit(json_response(
                        StatusCode::FORBIDDEN,
                        r#"{"error":"model not allowed"}"#,
                    )));
                }
                ctx.set_ext("ai_model", model);
            } else if let Some(default) = &self.default_model {
                ctx.set_ext("ai_model", default.clone());
            }
        }

        let model = ctx.get_ext("ai_model").unwrap_or("unknown").to_string();
        record_prompt_tokens(&model, "estimate", u64::from(prompt_tokens));

        if let Some(limiter) = &self.token_limiter {
            let key = ctx
                .get_ext("consumer")
                .or_else(|| ctx.get_ext("api_key"))
                .unwrap_or("anonymous")
                .to_string();
            let n = NonZeroU32::new(prompt_tokens.max(1)).unwrap();
            if limiter.check_key_n(&key, n).is_err() {
                return Ok(PluginAction::ShortCircuit(json_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    r#"{"error":"token rate limit exceeded"}"#,
                )));
            }
        }

        if let Some(model) = ctx.get_ext("ai_model") {
            if let Ok(v) = HeaderValue::from_str(model) {
                req.headers_mut()
                    .insert(header::HeaderName::from_static("x-pulsegw-model"), v);
            }
        }
        ctx.set_ext("ai_prompt_tokens", prompt_tokens.to_string());
        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        let model = ctx.get_ext("ai_model").unwrap_or("unknown").to_string();

        // Parse OpenAI-style usage when present; also fill prompt cache on miss.
        let should_buffer = ctx.get_ext("ai_cache_miss").is_some()
            || res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("json"));

        if !should_buffer {
            return Ok(());
        }

        let body = std::mem::replace(res.body_mut(), full_body(Bytes::new()));
        let collected = match body.collect().await {
            Ok(c) => c.to_bytes(),
            Err(_) => {
                *res.body_mut() = full_body(Bytes::new());
                return Ok(());
            }
        };

        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&collected) {
            if let Some(usage) = v.get("usage") {
                if let Some(n) = usage.get("prompt_tokens").and_then(|x| x.as_u64()) {
                    record_prompt_tokens(&model, "usage", n);
                }
                if let Some(n) = usage.get("completion_tokens").and_then(|x| x.as_u64()) {
                    record_completion_tokens(&model, n);
                }
            }
        }

        if let (Some(ttl), Some(cache), Some(key_s)) =
            (self.cache_ttl, &self.cache, ctx.get_ext("ai_cache_key"))
        {
            if ctx.get_ext("ai_cache_miss").is_some() && res.status().is_success() {
                if let Ok(key) = key_s.parse::<u64>() {
                    let entry = CacheEntry {
                        status: res.status(),
                        headers: res.headers().clone(),
                        body: collected.clone(),
                        expires: Instant::now() + ttl,
                    };
                    let mut store = cache.lock().unwrap_or_else(|e| e.into_inner());
                    store.put(key, entry, self.cache_max_entries);
                }
            }
            res.headers_mut().insert(
                header::HeaderName::from_static("x-cache"),
                HeaderValue::from_static("MISS"),
            );
        }

        *res.body_mut() = full_body(collected);
        Ok(())
    }
}

pub struct AiProxyFactory;

impl PluginFactory for AiProxyFactory {
    fn name(&self) -> &'static str {
        "ai-proxy"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: AiProxyConfig = if config.is_null() {
            AiProxyConfig {
                allow_models: vec![],
                max_prompt_tokens: default_max_prompt_tokens(),
                tokens_per_second: 0,
                token_burst: default_token_burst(),
                default_model: None,
                cache_ttl_seconds: 0,
                cache_max_entries: default_cache_max_entries(),
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("ai-proxy".into(), e.to_string()))?
        };

        let token_limiter = if cfg.tokens_per_second > 0 {
            let rps = NonZeroU32::new(cfg.tokens_per_second.max(1)).unwrap();
            let burst = NonZeroU32::new(cfg.token_burst.max(1)).unwrap();
            Some(RateLimiter::keyed(
                Quota::per_second(rps).allow_burst(burst),
            ))
        } else {
            None
        };

        let (cache_ttl, cache) = if cfg.cache_ttl_seconds > 0 {
            (
                Some(Duration::from_secs(cfg.cache_ttl_seconds)),
                Some(Arc::new(Mutex::new(PromptCache {
                    entries: HashMap::new(),
                }))),
            )
        } else {
            (None, None)
        };

        Ok(Arc::new(AiProxyPlugin {
            allow_models: cfg.allow_models,
            max_prompt_tokens: cfg.max_prompt_tokens,
            default_model: cfg.default_model,
            token_limiter,
            cache_ttl,
            cache_max_entries: cfg.cache_max_entries.max(1),
            cache,
        }))
    }
}
