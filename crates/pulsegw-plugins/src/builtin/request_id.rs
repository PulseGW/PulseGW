use std::sync::Arc;

use async_trait::async_trait;
use http::{HeaderName, HeaderValue, Request, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct RequestIdConfig {
    #[serde(default = "default_header")]
    header: String,
    /// If true, keep inbound header when present.
    #[serde(default = "default_true")]
    include_in_response: bool,
}

fn default_header() -> String {
    "X-Request-Id".into()
}

fn default_true() -> bool {
    true
}

pub struct RequestIdPlugin {
    header: HeaderName,
    include_in_response: bool,
}

#[async_trait]
impl Plugin for RequestIdPlugin {
    fn name(&self) -> &str {
        "request-id"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let existing = req
            .headers()
            .get(&self.header)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let id = existing.unwrap_or_else(|| Uuid::new_v4().to_string());
        ctx.request_id = id.clone();
        ctx.set_ext("request_id", id.clone());

        if let Ok(v) = HeaderValue::from_str(&id) {
            req.headers_mut().insert(self.header.clone(), v);
        }
        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        if self.include_in_response {
            if let Ok(v) = HeaderValue::from_str(&ctx.request_id) {
                res.headers_mut().insert(self.header.clone(), v);
            }
        }
        Ok(())
    }
}

pub struct RequestIdFactory;

impl PluginFactory for RequestIdFactory {
    fn name(&self) -> &'static str {
        "request-id"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: RequestIdConfig = if config.is_null() {
            RequestIdConfig {
                header: default_header(),
                include_in_response: true,
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("request-id".into(), e.to_string())
            })?
        };
        let header = HeaderName::from_bytes(cfg.header.as_bytes()).map_err(|e| {
            PluginError::Config("request-id".into(), format!("invalid header: {e}"))
        })?;
        Ok(Arc::new(RequestIdPlugin {
            header,
            include_in_response: cfg.include_in_response,
        }))
    }
}
