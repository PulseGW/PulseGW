use std::sync::Arc;

use async_trait::async_trait;
use http::Request;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct RetryConfig {
    /// Extra attempts after the first try (0 = no retry).
    #[serde(default = "default_times")]
    times: u32,
    /// Retry on these upstream HTTP statuses (and on transport errors).
    #[serde(default = "default_statuses")]
    statuses: Vec<u16>,
}

fn default_times() -> u32 {
    2
}

fn default_statuses() -> Vec<u16> {
    vec![502, 503, 504]
}

pub struct RetryPlugin {
    times: u32,
    statuses: Vec<u16>,
}

#[async_trait]
impl Plugin for RetryPlugin {
    fn name(&self) -> &str {
        "retry"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        ctx.set_ext("retry_times", self.times.to_string());
        ctx.set_ext(
            "retry_statuses",
            self.statuses
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
        Ok(PluginAction::Continue)
    }
}

pub struct RetryFactory;

impl PluginFactory for RetryFactory {
    fn name(&self) -> &'static str {
        "retry"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: RetryConfig = if config.is_null() {
            RetryConfig {
                times: default_times(),
                statuses: default_statuses(),
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("retry".into(), e.to_string()))?
        };
        Ok(Arc::new(RetryPlugin {
            times: cfg.times,
            statuses: cfg.statuses,
        }))
    }
}
