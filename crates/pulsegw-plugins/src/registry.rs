use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use pulsegw_core::{AiUsageStore, Consumer, PluginConfig, Tenant};

use crate::builtin::{
    AclFactory, AiProxyFactory, ApiKeyAuthFactory, CanaryFactory, CorsFactory, ExtPluginFactory,
    FaultInjectionFactory, GuardrailsFactory, IpRestrictionFactory, JwtAuthFactory, KeyAuthFactory,
    LoggingFactory, OidcAuthFactory, PromptRedactionFactory, ProxyRewriteFactory, QuotaFactory,
    QuotaRuntime, RateLimitFactory, RequestIdFactory, RequestValidationFactory,
    ResponseCacheFactory, RetryFactory, WafBasicFactory,
};
use crate::error::{PluginError, PluginResult};
use crate::ext::{LuaPluginFactory, WasmPluginFactory};
use crate::trait_plugin::{Plugin, PluginFactory};

const CHAIN_CACHE_MAX: usize = 512;

/// Built-in plugin factory registry with fingerprint-cached chains.
#[derive(Clone, Default)]
pub struct PluginRegistry {
    factories: HashMap<&'static str, Arc<dyn PluginFactory>>,
    chain_cache: Arc<Mutex<HashMap<u64, Arc<Vec<Arc<dyn Plugin>>>>>>,
}

fn fingerprint(configs: &[PluginConfig]) -> u64 {
    let bytes = serde_json::to_vec(configs).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

impl PluginRegistry {
    pub fn with_builtins() -> Self {
        Self::with_directories(
            Arc::new(ArcSwap::from_pointee(HashMap::new())),
            Arc::new(ArcSwap::from_pointee(Vec::new())),
            Arc::new(AiUsageStore::default()),
        )
    }

    pub fn with_consumers(consumers: Arc<ArcSwap<HashMap<String, Consumer>>>) -> Self {
        Self::with_directories(
            consumers,
            Arc::new(ArcSwap::from_pointee(Vec::new())),
            Arc::new(AiUsageStore::default()),
        )
    }

    pub fn with_directories(
        consumers: Arc<ArcSwap<HashMap<String, Consumer>>>,
        tenants: Arc<ArcSwap<Vec<Tenant>>>,
        usage: Arc<AiUsageStore>,
    ) -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(JwtAuthFactory));
        reg.register(Arc::new(OidcAuthFactory));
        reg.register(Arc::new(ApiKeyAuthFactory));
        reg.register(Arc::new(KeyAuthFactory {
            consumers: Arc::clone(&consumers),
        }));
        reg.register(Arc::new(AclFactory));
        reg.register(Arc::new(RateLimitFactory));
        reg.register(Arc::new(QuotaFactory {
            tenants: Arc::clone(&tenants),
            runtime: Arc::new(QuotaRuntime::new()),
        }));
        reg.register(Arc::new(CorsFactory));
        reg.register(Arc::new(LoggingFactory));
        reg.register(Arc::new(ProxyRewriteFactory));
        reg.register(Arc::new(RequestIdFactory));
        reg.register(Arc::new(IpRestrictionFactory));
        reg.register(Arc::new(RequestValidationFactory));
        reg.register(Arc::new(WafBasicFactory));
        reg.register(Arc::new(PromptRedactionFactory));
        reg.register(Arc::new(GuardrailsFactory));
        reg.register(Arc::new(RetryFactory));
        reg.register(Arc::new(AiProxyFactory {
            tenants,
            usage,
        }));
        reg.register(Arc::new(CanaryFactory));
        reg.register(Arc::new(FaultInjectionFactory));
        reg.register(Arc::new(ResponseCacheFactory));
        reg.register(Arc::new(ExtPluginFactory));
        reg.register(Arc::new(WasmPluginFactory));
        reg.register(Arc::new(LuaPluginFactory));
        reg
    }

    pub fn register(&mut self, factory: Arc<dyn PluginFactory>) {
        self.factories.insert(factory.name(), factory);
    }

    /// Build (or reuse) a plugin chain for the given configs.
    ///
    /// Chains are keyed by a stable JSON fingerprint so stateful plugins
    /// (rate-limit, response-cache) keep process-local state across requests.
    pub fn chain_for(&self, configs: &[PluginConfig]) -> PluginResult<Arc<Vec<Arc<dyn Plugin>>>> {
        let fp = fingerprint(configs);
        if let Ok(cache) = self.chain_cache.lock() {
            if let Some(hit) = cache.get(&fp) {
                return Ok(Arc::clone(hit));
            }
        }

        let chain = Arc::new(self.create_chain(configs)?);
        if let Ok(mut cache) = self.chain_cache.lock() {
            if cache.len() >= CHAIN_CACHE_MAX {
                cache.clear();
            }
            cache.insert(fp, Arc::clone(&chain));
        }
        Ok(chain)
    }

    pub fn clear_chain_cache(&self) {
        if let Ok(mut cache) = self.chain_cache.lock() {
            cache.clear();
        }
    }

    pub fn create_chain(
        &self,
        configs: &[PluginConfig],
    ) -> PluginResult<Vec<Arc<dyn Plugin>>> {
        let mut chain = Vec::with_capacity(configs.len());
        for cfg in configs {
            if !cfg.enabled {
                continue;
            }
            let factory = self
                .factories
                .get(cfg.name.as_str())
                .ok_or_else(|| PluginError::Unknown(cfg.name.clone()))?;
            chain.push(factory.create(&cfg.config)?);
        }
        Ok(chain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsegw_core::PluginConfig;

    #[test]
    fn chain_for_reuses_same_instances() {
        let reg = PluginRegistry::with_builtins();
        let configs = vec![PluginConfig {
            name: "rate-limit".into(),
            enabled: true,
            config: serde_json::json!({
                "requests_per_second": 50,
                "burst": 50,
                "key_by": "global"
            }),
        }];
        let a = reg.chain_for(&configs).expect("chain a");
        let b = reg.chain_for(&configs).expect("chain b");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.len(), 1);
        // Same plugin Arc inside the chain.
        assert!(Arc::ptr_eq(&a[0], &b[0]));
    }

    #[test]
    fn fingerprint_changes_with_config() {
        let a = fingerprint(&[PluginConfig {
            name: "logging".into(),
            enabled: true,
            config: serde_json::json!({}),
        }]);
        let b = fingerprint(&[PluginConfig {
            name: "logging".into(),
            enabled: false,
            config: serde_json::json!({}),
        }]);
        assert_ne!(a, b);
    }
}
