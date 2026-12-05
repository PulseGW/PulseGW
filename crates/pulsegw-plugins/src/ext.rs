//! Phase 5 (V2) extensibility stubs for wasmtime (Proxy-Wasm) and mlua.
//!
//! These adapters are intentionally incomplete: they define the integration
//! surface without pulling heavy runtime dependencies into the MVP build.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, Response, StatusCode};

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

/// Security note: WASM modules must be loaded from an allowlisted directory only.
#[derive(Clone, Debug)]
pub struct WasmPluginConfig {
    pub module_path: PathBuf,
    pub memory_limit_bytes: u64,
    pub timeout_ms: u64,
}

/// Placeholder Wasm plugin — returns 501 until wasmtime integration lands.
pub struct WasmPlugin {
    pub config: WasmPluginConfig,
}

#[async_trait]
impl Plugin for WasmPlugin {
    fn name(&self) -> &str {
        "wasm"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        Ok(PluginAction::ShortCircuit(json_response(
            StatusCode::NOT_IMPLEMENTED,
            r#"{"error":"wasm plugin runtime not enabled yet","hint":"enable wasmtime feature in V2"}"#,
        )))
    }

    async fn on_response(
        &self,
        _ctx: &mut ProxyContext,
        _res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        Ok(())
    }
}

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
        // Allowlist check placeholder — real impl verifies prefix against config.
        if path.contains("..") {
            return Err(PluginError::Config(
                "wasm".into(),
                "module_path must not contain '..'".into(),
            ));
        }
        Ok(Arc::new(WasmPlugin {
            config: WasmPluginConfig {
                module_path: PathBuf::from(path),
                memory_limit_bytes: config
                    .get("memory_limit_bytes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(16 * 1024 * 1024),
                timeout_ms: config
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(50),
            },
        }))
    }
}

/// Placeholder Lua plugin adapter (mlua) — not executed in MVP.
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
            r#"{"error":"lua plugin runtime not enabled yet","hint":"enable mlua feature in V2"}"#,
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

/// Research notes for Proxy-Wasm / wasmtime integration (V2).
pub mod research {
    //! # Proxy-Wasm + wasmtime integration sketch
    //!
    //! 1. Load `.wasm` from allowlisted dir via Admin `POST /admin/plugins/wasm`.
    //! 2. Instantiate with fuel/epoch interruption for `timeout_ms`.
    //! 3. Cap linear memory to `memory_limit_bytes`.
    //! 4. Map ABI hooks: `on_http_request_headers`, `on_http_response_headers`.
    //! 5. Host functions expose limited header get/set + short-circuit status.
    //! 6. Never give filesystem or network host imports by default.
}
