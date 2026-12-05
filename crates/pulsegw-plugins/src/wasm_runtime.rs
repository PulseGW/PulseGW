//! wasmtime-backed WASM plugin runtime with a minimal PulseGW host ABI.
//!
//! # Guest contract
//! - Export `memory`
//! - Export `on_request() -> i32` (`0` = continue, non-zero = short-circuit)
//! - Optional import module `pulsegw`:
//!   - `get_path(ptr, max_len) -> i32`
//!   - `get_method(ptr, max_len) -> i32`
//!   - `get_header(name_ptr, name_len, out_ptr, out_max) -> i32` (-1 if missing)
//!   - `set_request_header(name_ptr, name_len, val_ptr, val_len) -> i32`
//!   - `reject(status: i32)`
//!
//! Modules must live under the allowlisted directory (`PULSEGW_WASM_DIR`, default `./wasm`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use http::{HeaderName, HeaderValue, Request, StatusCode};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction};

#[derive(Clone, Debug)]
pub struct WasmPluginConfig {
    pub module_path: PathBuf,
    pub memory_limit_bytes: u64,
    pub timeout_ms: u64,
}

struct HostState {
    path: String,
    method: String,
    headers: HashMap<String, String>,
    set_headers: Vec<(String, String)>,
    reject_status: Option<u16>,
    limits: StoreLimits,
}

fn allow_dir() -> PathBuf {
    std::env::var("PULSEGW_WASM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("wasm"))
}

/// Resolve and validate a module path against the allowlist directory.
pub fn resolve_module_path(raw: &str) -> PluginResult<PathBuf> {
    if raw.contains("..") {
        return Err(PluginError::Config(
            "wasm".into(),
            "module_path must not contain '..'".into(),
        ));
    }
    let allow = allow_dir()
        .canonicalize()
        .unwrap_or_else(|_| allow_dir());
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        allow.join(raw)
    };
    let canon = candidate.canonicalize().map_err(|e| {
        PluginError::Config(
            "wasm".into(),
            format!("cannot resolve module_path {}: {e}", candidate.display()),
        )
    })?;
    if !canon.starts_with(&allow) {
        return Err(PluginError::Config(
            "wasm".into(),
            format!(
                "module_path must be under allowlisted dir {}",
                allow.display()
            ),
        ));
    }
    Ok(canon)
}

fn build_engine(fuel: bool) -> PluginResult<Engine> {
    let mut cfg = Config::new();
    cfg.cranelift_opt_level(wasmtime::OptLevel::Speed);
    cfg.consume_fuel(fuel);
    Engine::new(&cfg).map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))
}

fn write_str(caller: &mut Caller<'_, HostState>, ptr: i32, max_len: i32, value: &str) -> i32 {
    if ptr < 0 || max_len <= 0 {
        return -1;
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return -1;
    };
    let bytes = value.as_bytes();
    let n = bytes.len().min(max_len as usize);
    if mem.write(caller, ptr as usize, &bytes[..n]).is_err() {
        return -1;
    }
    n as i32
}

fn read_str(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Option<String> {
    if ptr < 0 || len < 0 {
        return None;
    }
    let mem = caller.get_export("memory")?.into_memory()?;
    let mut buf = vec![0u8; len as usize];
    mem.read(caller, ptr as usize, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn link_host(linker: &mut Linker<HostState>) -> PluginResult<()> {
    linker
        .func_wrap(
            "pulsegw",
            "get_path",
            |mut caller: Caller<'_, HostState>, ptr: i32, max_len: i32| -> i32 {
                let path = caller.data().path.clone();
                write_str(&mut caller, ptr, max_len, &path)
            },
        )
        .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

    linker
        .func_wrap(
            "pulsegw",
            "get_method",
            |mut caller: Caller<'_, HostState>, ptr: i32, max_len: i32| -> i32 {
                let method = caller.data().method.clone();
                write_str(&mut caller, ptr, max_len, &method)
            },
        )
        .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

    linker
        .func_wrap(
            "pulsegw",
            "get_header",
            |mut caller: Caller<'_, HostState>,
             name_ptr: i32,
             name_len: i32,
             out_ptr: i32,
             out_max: i32|
             -> i32 {
                let Some(name) = read_str(&mut caller, name_ptr, name_len) else {
                    return -1;
                };
                let key = name.to_ascii_lowercase();
                let value = caller
                    .data()
                    .headers
                    .get(&key)
                    .cloned()
                    .unwrap_or_default();
                if value.is_empty() {
                    return -1;
                }
                write_str(&mut caller, out_ptr, out_max, &value)
            },
        )
        .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

    linker
        .func_wrap(
            "pulsegw",
            "set_request_header",
            |mut caller: Caller<'_, HostState>,
             name_ptr: i32,
             name_len: i32,
             val_ptr: i32,
             val_len: i32|
             -> i32 {
                let Some(name) = read_str(&mut caller, name_ptr, name_len) else {
                    return -1;
                };
                let Some(val) = read_str(&mut caller, val_ptr, val_len) else {
                    return -1;
                };
                caller.data_mut().set_headers.push((name, val));
                0
            },
        )
        .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

    linker
        .func_wrap(
            "pulsegw",
            "reject",
            |mut caller: Caller<'_, HostState>, status: i32| {
                let status = u16::try_from(status).unwrap_or(500);
                caller.data_mut().reject_status = Some(status.max(400));
            },
        )
        .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

    Ok(())
}

pub struct WasmPlugin {
    config: WasmPluginConfig,
    engine: Engine,
    module: Module,
}

impl WasmPlugin {
    pub fn load(config: WasmPluginConfig) -> PluginResult<Self> {
        let path = resolve_module_path(&config.module_path.to_string_lossy())?;
        let engine = build_engine(true)?;
        let wasm_bytes = std::fs::read(&path).map_err(|e| {
            PluginError::Config("wasm".into(), format!("read {}: {e}", path.display()))
        })?;
        let module = Module::new(&engine, &wasm_bytes)
            .map_err(|e| PluginError::Runtime("wasm".into(), format!("compile: {e}")))?;
        Ok(Self {
            config: WasmPluginConfig {
                module_path: path,
                ..config
            },
            engine,
            module,
        })
    }

    /// Load from in-memory bytes (tests / embedded fixtures).
    pub fn load_bytes(config: WasmPluginConfig, bytes: &[u8]) -> PluginResult<Self> {
        let engine = build_engine(true)?;
        let module = Module::new(&engine, bytes)
            .map_err(|e| PluginError::Runtime("wasm".into(), format!("compile: {e}")))?;
        Ok(Self {
            config,
            engine,
            module,
        })
    }

    fn run_on_request(&self, req: &Request<BoxBody>) -> PluginResult<HostState> {
        let mut headers = HashMap::new();
        for (k, v) in req.headers().iter() {
            if let Ok(val) = v.to_str() {
                headers.insert(k.as_str().to_ascii_lowercase(), val.to_string());
            }
        }

        let mem_pages = (self.config.memory_limit_bytes / (64 * 1024)).max(1) as usize;
        let limits = StoreLimitsBuilder::new()
            .memory_size(mem_pages * 64 * 1024)
            .instances(1)
            .tables(2)
            .build();

        let state = HostState {
            path: req.uri().path().to_string(),
            method: req.method().as_str().to_string(),
            headers,
            set_headers: Vec::new(),
            reject_status: None,
            limits,
        };

        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        // ~fuel budget roughly scaled from timeout_ms.
        let fuel = self.config.timeout_ms.saturating_mul(50_000).max(50_000);
        store
            .set_fuel(fuel)
            .map_err(|e| PluginError::Runtime("wasm".into(), e.to_string()))?;

        let mut linker = Linker::new(&self.engine);
        link_host(&mut linker)?;
        let instance = linker
            .instantiate(&mut store, &self.module)
            .map_err(|e| PluginError::Runtime("wasm".into(), format!("instantiate: {e}")))?;

        let on_request = instance
            .get_typed_func::<(), i32>(&mut store, "on_request")
            .map_err(|e| {
                PluginError::Runtime("wasm".into(), format!("missing on_request export: {e}"))
            })?;

        let code = on_request
            .call(&mut store, ())
            .map_err(|e| PluginError::Runtime("wasm".into(), format!("on_request trap: {e}")))?;

        let mut host = store.into_data();
        if code != 0 && host.reject_status.is_none() {
            host.reject_status = Some(403);
        }
        Ok(host)
    }
}

#[async_trait::async_trait]
impl Plugin for WasmPlugin {
    fn name(&self) -> &str {
        "wasm"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let host = self.run_on_request(req)?;

        for (name, value) in host.set_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&value),
            ) {
                req.headers_mut().insert(hn, hv);
            }
        }

        if let Some(status) = host.reject_status {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN);
            return Ok(PluginAction::ShortCircuit(json_response(
                status,
                r#"{"error":"rejected by wasm plugin"}"#,
            )));
        }

        Ok(PluginAction::Continue)
    }
}

/// Always-reject fixture used by unit tests (WAT).
pub const ALWAYS_REJECT_WAT: &str = r#"
(module
  (import "pulsegw" "reject" (func $reject (param i32)))
  (memory (export "memory") 1)
  (func (export "on_request") (result i32)
    (call $reject (i32.const 403))
    (i32.const 1)
  )
)
"#;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use http::Request;

    #[tokio::test]
    async fn wat_reject_short_circuits() {
        let plugin = WasmPlugin::load_bytes(
            WasmPluginConfig {
                module_path: PathBuf::from("reject.wat"),
                memory_limit_bytes: 1024 * 1024,
                timeout_ms: 50,
            },
            ALWAYS_REJECT_WAT.as_bytes(),
        )
        .unwrap();

        let mut req = Request::builder()
            .uri("/x")
            .body(crate::trait_plugin::full_body(""))
            .unwrap();
        let mut ctx = ProxyContext::new(Arc::new(pulsegw_core::Route {
            id: "r".into(),
            uri: "/x".into(),
            methods: vec![],
            hosts: vec![],
            upstream_id: "u".into(),
            plugins: vec![],
            priority: 0,
            timeout: None,
            tenant: None,
        }));
        let action = plugin.on_request(&mut ctx, &mut req).await.unwrap();
        match action {
            PluginAction::ShortCircuit(resp) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
            PluginAction::Continue => panic!("expected short-circuit"),
        }
    }
}
