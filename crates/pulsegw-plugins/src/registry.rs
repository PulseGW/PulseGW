use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use pulsegw_core::{Consumer, PluginConfig};

use crate::builtin::{
    AclFactory, AiProxyFactory, ApiKeyAuthFactory, CanaryFactory, CorsFactory,
    FaultInjectionFactory, IpRestrictionFactory, JwtAuthFactory, KeyAuthFactory, LoggingFactory,
    ProxyRewriteFactory, RateLimitFactory, RequestIdFactory, ResponseCacheFactory, RetryFactory,
};
use crate::error::{PluginError, PluginResult};
use crate::ext::{LuaPluginFactory, WasmPluginFactory};
use crate::trait_plugin::{Plugin, PluginFactory};

/// Built-in plugin factory registry.
#[derive(Clone, Default)]
pub struct PluginRegistry {
    factories: HashMap<&'static str, Arc<dyn PluginFactory>>,
}

impl PluginRegistry {
    pub fn with_builtins() -> Self {
        Self::with_consumers(Arc::new(ArcSwap::from_pointee(HashMap::new())))
    }

    pub fn with_consumers(consumers: Arc<ArcSwap<HashMap<String, Consumer>>>) -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(JwtAuthFactory));
        reg.register(Arc::new(ApiKeyAuthFactory));
        reg.register(Arc::new(KeyAuthFactory {
            consumers: Arc::clone(&consumers),
        }));
        reg.register(Arc::new(AclFactory));
        reg.register(Arc::new(RateLimitFactory));
        reg.register(Arc::new(CorsFactory));
        reg.register(Arc::new(LoggingFactory));
        reg.register(Arc::new(ProxyRewriteFactory));
        reg.register(Arc::new(RequestIdFactory));
        reg.register(Arc::new(IpRestrictionFactory));
        reg.register(Arc::new(RetryFactory));
        reg.register(Arc::new(AiProxyFactory));
        reg.register(Arc::new(CanaryFactory));
        reg.register(Arc::new(FaultInjectionFactory));
        reg.register(Arc::new(ResponseCacheFactory));
        // Phase 5 stubs (return 501 at runtime until runtimes are enabled).
        reg.register(Arc::new(WasmPluginFactory));
        reg.register(Arc::new(LuaPluginFactory));
        reg
    }

    pub fn register(&mut self, factory: Arc<dyn PluginFactory>) {
        self.factories.insert(factory.name(), factory);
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
