//! V2 extensibility: wasmtime WASM + mlua Lua runtimes.

use std::sync::Arc;

use crate::error::{PluginError, PluginResult};
use crate::lua_runtime::{LuaPluginConfig, LuaRuntimePlugin};
use crate::trait_plugin::{Plugin, PluginFactory};
use crate::wasm_runtime::{resolve_module_path, WasmPlugin, WasmPluginConfig};

pub struct WasmPluginFactory;

impl PluginFactory for WasmPluginFactory {
    fn name(&self) -> &'static str {
        "wasm"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let path = config
            .get("module_path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                PluginError::Config("wasm".into(), "module_path is required".into())
            })?;
        let _ = resolve_module_path(path)?;
        let cfg = WasmPluginConfig {
            module_path: path.into(),
            memory_limit_bytes: config
                .get("memory_limit_bytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(16 * 1024 * 1024),
            timeout_ms: config
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(50),
        };
        Ok(Arc::new(WasmPlugin::load(cfg)?))
    }
}

pub struct LuaPluginFactory;

impl PluginFactory for LuaPluginFactory {
    fn name(&self) -> &'static str {
        "lua"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: LuaPluginConfig = if config.is_null() {
            return Err(PluginError::Config(
                "lua".into(),
                "script or script_path is required".into(),
            ));
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("lua".into(), e.to_string()))?
        };
        Ok(Arc::new(LuaRuntimePlugin::from_config(cfg)?))
    }
}
