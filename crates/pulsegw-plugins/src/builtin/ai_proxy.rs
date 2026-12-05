//! AI / LLM proxy helpers: model allowlist + prompt size guard + estimated token rate limit.

use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;
use governor::{
    clock::DefaultClock, state::keyed::DefaultKeyedStateStore, Quota, RateLimiter,
};
use http::{header, HeaderValue, Request, StatusCode};
use http_body_util::BodyExt;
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
    /// Inject this model via JSON if client omits one (best-effort string replace skipped;
    /// instead set `x-pulsegw-model` header for upstream adapters).
    #[serde(default)]
    default_model: Option<String>,
}

fn default_max_prompt_tokens() -> u32 {
    8_000
}

fn default_token_burst() -> u32 {
    16_000
}

type TokenLimiter = RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>;

pub struct AiProxyPlugin {
    allow_models: Vec<String>,
    max_prompt_tokens: u32,
    default_model: Option<String>,
    token_limiter: Option<TokenLimiter>,
}

fn estimate_tokens(text: &str) -> u32 {
    ((text.len() as u32) / 4).max(1)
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
        *req.body_mut() = full_body(bytes);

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

        if let Some(limiter) = &self.token_limiter {
            let key = ctx
                .get_ext("consumer")
                .or_else(|| ctx.get_ext("api_key"))
                .unwrap_or("anonymous")
                .to_string();
            // Charge estimated prompt tokens against the quota.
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

        Ok(Arc::new(AiProxyPlugin {
            allow_models: cfg.allow_models,
            max_prompt_tokens: cfg.max_prompt_tokens,
            default_model: cfg.default_model,
            token_limiter,
        }))
    }
}
