use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Fraction of requests to log (`0.0`..=`1.0`). Default `1.0` (all).
    /// Deterministic 1-in-N sampling; request+response for a sampled call stay paired.
    #[serde(default = "default_sample_rate")]
    sample_rate: f64,
}

fn default_true() -> bool {
    true
}

fn default_sample_rate() -> f64 {
    1.0
}

pub struct LoggingPlugin {
    cfg: LoggingConfig,
    /// `1` = log every request; `u64::MAX` = never; else log when counter % n == 0.
    sample_every: u64,
    counter: AtomicU64,
}

impl LoggingPlugin {
    fn from_cfg(cfg: LoggingConfig) -> Self {
        let sample_every = sample_every_from_rate(cfg.sample_rate);
        Self {
            cfg,
            sample_every,
            counter: AtomicU64::new(0),
        }
    }

    fn should_sample(&self) -> bool {
        if self.sample_every == 1 {
            return true;
        }
        if self.sample_every == u64::MAX {
            return false;
        }
        self.counter.fetch_add(1, Ordering::Relaxed) % self.sample_every == 0
    }
}

fn sample_every_from_rate(rate: f64) -> u64 {
    if !rate.is_finite() || rate >= 1.0 {
        return 1;
    }
    if rate <= 0.0 {
        return u64::MAX;
    }
    let every = (1.0 / rate).round() as u64;
    every.max(2)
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
        if !self.should_sample() {
            return Ok(PluginAction::Continue);
        }
        ctx.set_ext("logging.sampled", "1");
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
        if ctx.get_ext("logging.sampled").is_none() {
            return Ok(());
        }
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
                sample_rate: 1.0,
            }
        } else {
            serde_json::from_value(config.clone()).unwrap_or(LoggingConfig {
                log_request: true,
                log_response: true,
                sample_rate: 1.0,
            })
        };
        Ok(Arc::new(LoggingPlugin::from_cfg(cfg)))
    }
}

#[cfg(test)]
mod tests {
    use super::sample_every_from_rate;

    #[test]
    fn sample_every_edges() {
        assert_eq!(sample_every_from_rate(1.0), 1);
        assert_eq!(sample_every_from_rate(2.0), 1);
        assert_eq!(sample_every_from_rate(0.0), u64::MAX);
        assert_eq!(sample_every_from_rate(0.01), 100);
        assert_eq!(sample_every_from_rate(0.5), 2);
    }
}
