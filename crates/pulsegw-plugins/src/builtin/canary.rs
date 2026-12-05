use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use async_trait::async_trait;
use http::Request;
use serde::Deserialize;
use uuid::Uuid;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

/// Weighted traffic split to an alternate upstream (`upstream_override` ext).
#[derive(Clone, Debug, Deserialize)]
struct CanaryConfig {
    /// Alternate upstream id for canary traffic.
    upstream_id: String,
    /// Percent of requests (0–100) sent to the canary upstream.
    #[serde(default = "default_weight")]
    weight: u32,
    /// Optional header for sticky canary bucketing (hash % 100).
    #[serde(default)]
    hash_header: Option<String>,
}

fn default_weight() -> u32 {
    10
}

pub struct CanaryPlugin {
    upstream_id: String,
    weight: u32,
    hash_header: Option<String>,
}

fn in_canary_bucket(weight: u32, key: Option<&str>) -> bool {
    if weight == 0 {
        return false;
    }
    if weight >= 100 {
        return true;
    }
    let bucket = match key {
        Some(k) if !k.is_empty() => {
            let mut hasher = DefaultHasher::new();
            k.hash(&mut hasher);
            (hasher.finish() % 100) as u32
        }
        _ => (Uuid::new_v4().as_u128() % 100) as u32,
    };
    bucket < weight
}

#[async_trait]
impl Plugin for CanaryPlugin {
    fn name(&self) -> &str {
        "canary"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let key = self.hash_header.as_ref().and_then(|name| {
            req.headers()
                .get(name.as_str())
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        });
        if in_canary_bucket(self.weight, key.as_deref()) {
            ctx.set_ext("upstream_override", self.upstream_id.clone());
            ctx.set_ext("canary", "1");
        }
        Ok(PluginAction::Continue)
    }
}

pub struct CanaryFactory;

impl PluginFactory for CanaryFactory {
    fn name(&self) -> &'static str {
        "canary"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: CanaryConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("canary".into(), e.to_string())
        })?;
        if cfg.upstream_id.trim().is_empty() {
            return Err(PluginError::Config(
                "canary".into(),
                "upstream_id is required".into(),
            ));
        }
        if cfg.weight > 100 {
            return Err(PluginError::Config(
                "canary".into(),
                "weight must be 0..=100".into(),
            ));
        }
        Ok(Arc::new(CanaryPlugin {
            upstream_id: cfg.upstream_id,
            weight: cfg.weight,
            hash_header: cfg.hash_header,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weight_bounds() {
        assert!(!in_canary_bucket(0, Some("a")));
        assert!(in_canary_bucket(100, Some("a")));
        assert!(in_canary_bucket(100, None));
    }

    #[test]
    fn sticky_hash_is_stable() {
        let a = in_canary_bucket(50, Some("user-42"));
        let b = in_canary_bucket(50, Some("user-42"));
        assert_eq!(a, b);
    }
}
