use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use async_trait::async_trait;
use http::{Request, StatusCode};
use pulsegw_core::Consumer;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct KeyAuthConfig {
    #[serde(default = "default_header")]
    header: String,
}

fn default_header() -> String {
    "X-API-Key".into()
}

/// Resolves API keys against the shared consumer directory.
pub struct KeyAuthPlugin {
    header: String,
    consumers: Arc<ArcSwap<HashMap<String, Consumer>>>,
}

#[async_trait]
impl Plugin for KeyAuthPlugin {
    fn name(&self) -> &str {
        "key-auth"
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

        if key.is_empty() {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"missing api key"}"#,
            )));
        }

        let directory = self.consumers.load();
        let hashed = pulsegw_core::api_key_index_token(key);
        let Some(consumer) = directory.get(key).or_else(|| directory.get(&hashed)) else {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"invalid api key"}"#,
            )));
        };

        ctx.set_ext("consumer", consumer.username.clone());
        if let Some(tenant) = consumer.tenant.as_ref() {
            ctx.set_ext("consumer_tenant", tenant.clone());
        }
        ctx.set_ext("api_key", key);
        Ok(PluginAction::Continue)
    }
}

pub struct KeyAuthFactory {
    pub consumers: Arc<ArcSwap<HashMap<String, Consumer>>>,
}

impl PluginFactory for KeyAuthFactory {
    fn name(&self) -> &'static str {
        "key-auth"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: KeyAuthConfig = if config.is_null() {
            KeyAuthConfig {
                header: default_header(),
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("key-auth".into(), e.to_string()))?
        };
        Ok(Arc::new(KeyAuthPlugin {
            header: cfg.header,
            consumers: Arc::clone(&self.consumers),
        }))
    }
}
