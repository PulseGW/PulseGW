use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize, Default)]
struct AclConfig {
    #[serde(default)]
    whitelist: Vec<String>,
    #[serde(default)]
    blacklist: Vec<String>,
}

pub struct AclPlugin {
    whitelist: HashSet<String>,
    blacklist: HashSet<String>,
}

#[async_trait]
impl Plugin for AclPlugin {
    fn name(&self) -> &str {
        "acl"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let consumer = ctx
            .get_ext("consumer")
            .or_else(|| ctx.get_ext("api_key"))
            .unwrap_or("");

        if consumer.is_empty() {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"consumer required"}"#,
            )));
        }

        if !self.blacklist.is_empty() && self.blacklist.contains(consumer) {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                r#"{"error":"consumer blacklisted"}"#,
            )));
        }
        if !self.whitelist.is_empty() && !self.whitelist.contains(consumer) {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                r#"{"error":"consumer not allowed"}"#,
            )));
        }
        Ok(PluginAction::Continue)
    }
}

pub struct AclFactory;

impl PluginFactory for AclFactory {
    fn name(&self) -> &'static str {
        "acl"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: AclConfig = if config.is_null() {
            AclConfig::default()
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("acl".into(), e.to_string()))?
        };
        if cfg.whitelist.is_empty() && cfg.blacklist.is_empty() {
            return Err(PluginError::Config(
                "acl".into(),
                "whitelist or blacklist must be set".into(),
            ));
        }
        Ok(Arc::new(AclPlugin {
            whitelist: cfg.whitelist.into_iter().collect(),
            blacklist: cfg.blacklist.into_iter().collect(),
        }))
    }
}
