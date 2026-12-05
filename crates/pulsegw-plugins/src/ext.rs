//! V2 extensibility: wasmtime WASM runtime + Lua stub.

use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};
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

/// Placeholder Lua plugin adapter (mlua) — not executed yet.
pub struct LuaPlugin {
    pub script: String,
}

#[async_trait]
impl Plugin for LuaPlugin {
    fn name(&self) -> &str {
        "lua"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        Ok(PluginAction::ShortCircuit(json_response(
            StatusCode::NOT_IMPLEMENTED,
            r#"{"error":"lua plugin runtime not enabled yet","hint":"enable mlua feature in a later release"}"#,
        )))
    }
}

pub struct LuaPluginFactory;

impl PluginFactory for LuaPluginFactory {
    fn name(&self) -> &'static str {
        "lua"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let script = config
            .get("script")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if script.is_empty() {
            return Err(PluginError::Config(
                "lua".into(),
                "script is required".into(),
            ));
        }
        Ok(Arc::new(LuaPlugin { script }))
    }
}
