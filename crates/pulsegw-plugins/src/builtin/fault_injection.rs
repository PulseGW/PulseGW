use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http::{Request, StatusCode};
use serde::Deserialize;
use uuid::Uuid;

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize, Default)]
struct FaultInjectionConfig {
    /// Artificial latency before continuing / aborting.
    #[serde(default)]
    delay_ms: u64,
    /// Percent of requests that receive the delay (0–100).
    #[serde(default = "hundred")]
    delay_percentage: u32,
    /// When set, short-circuit with this status for `abort_percentage` of requests.
    #[serde(default)]
    abort_http_status: Option<u16>,
    #[serde(default = "default_abort_body")]
    abort_body: String,
    #[serde(default = "hundred")]
    abort_percentage: u32,
}

fn hundred() -> u32 {
    100
}

fn default_abort_body() -> String {
    r#"{"error":"fault injected"}"#.into()
}

fn roll(percentage: u32) -> bool {
    if percentage == 0 {
        return false;
    }
    if percentage >= 100 {
        return true;
    }
    ((Uuid::new_v4().as_u128() % 100) as u32) < percentage
}

/// Deterministic roll for tests / sticky keys.
#[allow(dead_code)]
fn roll_keyed(percentage: u32, key: &str) -> bool {
    if percentage == 0 {
        return false;
    }
    if percentage >= 100 {
        return true;
    }
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    ((hasher.finish() % 100) as u32) < percentage
}

pub struct FaultInjectionPlugin {
    delay_ms: u64,
    delay_percentage: u32,
    abort_http_status: Option<u16>,
    abort_body: String,
    abort_percentage: u32,
}

#[async_trait]
impl Plugin for FaultInjectionPlugin {
    fn name(&self) -> &str {
        "fault-injection"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if self.delay_ms > 0 && roll(self.delay_percentage) {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }

        if let Some(code) = self.abort_http_status {
            if roll(self.abort_percentage) {
                let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                return Ok(PluginAction::ShortCircuit(json_response(
                    status,
                    &self.abort_body,
                )));
            }
        }

        Ok(PluginAction::Continue)
    }
}

pub struct FaultInjectionFactory;

impl PluginFactory for FaultInjectionFactory {
    fn name(&self) -> &'static str {
        "fault-injection"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: FaultInjectionConfig = if config.is_null() {
            FaultInjectionConfig::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("fault-injection".into(), e.to_string())
            })?
        };
        if cfg.delay_percentage > 100 || cfg.abort_percentage > 100 {
            return Err(PluginError::Config(
                "fault-injection".into(),
                "percentages must be 0..=100".into(),
            ));
        }
        if let Some(code) = cfg.abort_http_status {
            if StatusCode::from_u16(code).is_err() {
                return Err(PluginError::Config(
                    "fault-injection".into(),
                    format!("invalid abort_http_status: {code}"),
                ));
            }
        }
        Ok(Arc::new(FaultInjectionPlugin {
            delay_ms: cfg.delay_ms,
            delay_percentage: cfg.delay_percentage,
            abort_http_status: cfg.abort_http_status,
            abort_body: cfg.abort_body,
            abort_percentage: cfg.abort_percentage,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roll_extremes() {
        assert!(!roll(0));
        assert!(roll(100));
        assert!(!roll_keyed(0, "x"));
        assert!(roll_keyed(100, "x"));
    }
}
