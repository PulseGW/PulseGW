use std::collections::HashMap;
use std::sync::Arc;

use pulsegw_core::PluginConfig;

use crate::builtin::{
    ApiKeyAuthFactory, CorsFactory, JwtAuthFactory, LoggingFactory, RateLimitFactory,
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
        let mut reg = Self::default();
        reg.register(Arc::new(JwtAuthFactory));
        reg.register(Arc::new(ApiKeyAuthFactory));
        reg.register(Arc::new(RateLimitFactory));
        reg.register(Arc::new(CorsFactory));
        reg.register(Arc::new(LoggingFactory));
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
        let mut chain = Vec::new();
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
