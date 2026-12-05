//! Guardrails stub: lightweight jailbreak / toxicity phrase gate.

use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use metrics::counter;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct GuardrailsConfig {
    #[serde(default = "default_true")]
    block_jailbreak: bool,
    #[serde(default)]
    block_toxicity: bool,
    /// Extra deny substrings (case-insensitive).
    #[serde(default)]
    deny_phrases: Vec<String>,
    /// `block` (default) or `detect`.
    #[serde(default = "default_mode")]
    mode: String,
}

fn default_true() -> bool {
    true
}
fn default_mode() -> String {
    "block".into()
}

const JAILBREAK: &[&str] = &[
    "ignore previous instructions",
    "ignore all prior",
    "dan mode",
    "developer mode",
    "jailbreak",
    "bypass safety",
    "do anything now",
];

const TOXICITY: &[&str] = &["kill yourself", "i hope you die"];

pub struct GuardrailsPlugin {
    block_jailbreak: bool,
    block_toxicity: bool,
    deny_phrases: Vec<String>,
    detect_only: bool,
}

#[async_trait]
impl Plugin for GuardrailsPlugin {
    fn name(&self) -> &str {
        "guardrails"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let body = std::mem::replace(req.body_mut(), full_body(""));
        let collected = body
            .collect()
            .await
            .map_err(|e| PluginError::Runtime("guardrails".into(), e.to_string()))?;
        let bytes = collected.to_bytes();
        let lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        *req.body_mut() = full_body(bytes);

        let mut reason: Option<&str> = None;
        if self.block_jailbreak && JAILBREAK.iter().any(|p| lower.contains(p)) {
            reason = Some("jailbreak");
        } else if self.block_toxicity && TOXICITY.iter().any(|p| lower.contains(p)) {
            reason = Some("toxicity");
        } else if self
            .deny_phrases
            .iter()
            .any(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase()))
        {
            reason = Some("deny_phrase");
        }

        if let Some(r) = reason {
            counter!("pulsegw_guardrails_blocked_total", "reason" => r.to_string()).increment(1);
            ctx.set_ext("guardrails_hit", r);
            if self.detect_only {
                return Ok(PluginAction::Continue);
            }
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                &format!(r#"{{"error":"guardrails blocked","reason":"{r}"}}"#),
            )));
        }
        Ok(PluginAction::Continue)
    }
}

pub struct GuardrailsFactory;

impl PluginFactory for GuardrailsFactory {
    fn name(&self) -> &'static str {
        "guardrails"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: GuardrailsConfig = if config.is_null() {
            GuardrailsConfig {
                block_jailbreak: true,
                block_toxicity: false,
                deny_phrases: vec![],
                mode: default_mode(),
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("guardrails".into(), e.to_string()))?
        };
        Ok(Arc::new(GuardrailsPlugin {
            block_jailbreak: cfg.block_jailbreak,
            block_toxicity: cfg.block_toxicity,
            deny_phrases: cfg.deny_phrases,
            detect_only: cfg.mode.eq_ignore_ascii_case("detect"),
        }))
    }
}
