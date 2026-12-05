use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct ApiKeyConfig {
    /// Header name carrying the API key.
    #[serde(default = "default_header")]
    header: String,
    /// Accepted keys.
    keys: Vec<String>,
}

fn default_header() -> String {
    "X-API-Key".into()
}

pub struct ApiKeyAuthPlugin {
    header: String,
    keys: HashSet<String>,
}

#[async_trait]
impl Plugin for ApiKeyAuthPlugin {
    fn name(&self) -> &str {
        "api-key-auth"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let key = req
            .headers()
            .get(&self.header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        if key.is_empty() || !self.keys.contains(key) {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"invalid or missing api key"}"#,
            )));
        }

        ctx.set_ext("api_key", key);
        Ok(PluginAction::Continue)
    }
}

pub struct ApiKeyAuthFactory;

impl PluginFactory for ApiKeyAuthFactory {
    fn name(&self) -> &'static str {
        "api-key-auth"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: ApiKeyConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("api-key-auth".into(), e.to_string())
        })?;
        if cfg.keys.is_empty() {
            return Err(PluginError::Config(
                "api-key-auth".into(),
                "keys must not be empty".into(),
            ));
        }
        Ok(Arc::new(ApiKeyAuthPlugin {
            header: cfg.header,
            keys: cfg.keys.into_iter().collect(),
        }))
    }
}
