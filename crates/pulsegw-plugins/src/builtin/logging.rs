use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, Response};
use serde::Deserialize;
use tracing::info;

use crate::context::ProxyContext;
use crate::error::PluginResult;
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct LoggingConfig {
    #[serde(default = "default_true")]
    log_request: bool,
    #[serde(default = "default_true")]
    log_response: bool,
}

fn default_true() -> bool {
    true
}

pub struct LoggingPlugin {
    cfg: LoggingConfig,
}

#[async_trait]
impl Plugin for LoggingPlugin {
    fn name(&self) -> &str {
        "logging"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if self.cfg.log_request {
            info!(
                request_id = %ctx.request_id,
                route = %ctx.route.id,
                method = %req.method(),
                path = %req.uri().path(),
                "incoming request"
            );
        }
        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        if self.cfg.log_response {
            info!(
                request_id = %ctx.request_id,
                route = %ctx.route.id,
                status = %res.status().as_u16(),
                latency_ms = ctx.start.elapsed().as_millis() as u64,
                "outgoing response"
            );
        }
        Ok(())
    }
}

pub struct LoggingFactory;

impl PluginFactory for LoggingFactory {
    fn name(&self) -> &'static str {
        "logging"
    }

    fn create(
        &self,
        config: &serde_json::Value,
    ) -> crate::error::PluginResult<Arc<dyn Plugin>> {
        let cfg: LoggingConfig = if config.is_null() {
            LoggingConfig {
                log_request: true,
                log_response: true,
            }
        } else {
            serde_json::from_value(config.clone()).unwrap_or(LoggingConfig {
                log_request: true,
                log_response: true,
            })
        };
        Ok(Arc::new(LoggingPlugin { cfg }))
    }
}
