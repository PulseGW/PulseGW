//! mlua-backed Lua plugin runtime with a small PulseGW host API.
//!
//! # Guest contract
//! Inline `script` or `script_path` under `PULSEGW_LUA_DIR` (default `./lua`).
//!
//! Global table `pulsegw`:
//! - `path` / `method` (strings)
//! - `get_header(name) -> string|nil`
//! - `set_header(name, value)`
//! - `set_ext(key, value)`
//! - `reject(status[, body])` — short-circuit; returns `"reject"`
//!
//! Returning `"reject"` (or calling `reject`) short-circuits; anything else continues.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{HeaderName, HeaderValue, Request, StatusCode};
use mlua::{Lua, LuaOptions, StdLib, Value};
use serde::Deserialize;

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction};

#[derive(Clone, Debug, Deserialize)]
pub struct LuaPluginConfig {
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub script_path: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_memory_bytes")]
    pub memory_limit_bytes: usize,
}

fn default_timeout_ms() -> u64 {
    50
}

fn default_memory_bytes() -> usize {
    2 * 1024 * 1024
}

fn allow_dir() -> PathBuf {
    std::env::var("PULSEGW_LUA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("lua"))
}

/// Resolve and validate a script path against the allowlist directory.
pub fn resolve_script_path(raw: &str) -> PluginResult<PathBuf> {
    if raw.contains("..") {
        return Err(PluginError::Config(
            "lua".into(),
            "script_path must not contain '..'".into(),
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
            "lua".into(),
            format!("cannot resolve script_path {}: {e}", candidate.display()),
        )
    })?;
    if !canon.starts_with(&allow) {
        return Err(PluginError::Config(
            "lua".into(),
            format!(
                "script_path must be under allowlisted dir {}",
                allow.display()
            ),
        ));
    }
    Ok(canon)
}

#[derive(Default)]
struct HostState {
    path: String,
    method: String,
    headers: HashMap<String, String>,
    set_headers: Vec<(String, String)>,
    set_ext: Vec<(String, String)>,
    reject_status: Option<u16>,
    reject_body: String,
}

fn run_lua(
    script: &str,
    memory_limit_bytes: usize,
    host: Arc<Mutex<HostState>>,
) -> PluginResult<()> {
    let lua = Lua::new_with(
        StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::PACKAGE,
        LuaOptions::default(),
    )
    .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    // Restricted stdlib + memory ceiling (Luau-only sandbox API is not used with lua54).
    lua.set_memory_limit(memory_limit_bytes)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    let pg = lua
        .create_table()
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    {
        let h = host.lock().unwrap_or_else(|e| e.into_inner());
        pg.set("path", h.path.clone())
            .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
        pg.set("method", h.method.clone())
            .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
    }

    let host_get = Arc::clone(&host);
    let get_header = lua
        .create_function(move |_, name: String| {
            let h = host_get.lock().unwrap_or_else(|e| e.into_inner());
            Ok(h.headers.get(&name.to_ascii_lowercase()).cloned())
        })
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
    pg.set("get_header", get_header)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    let host_set = Arc::clone(&host);
    let set_header = lua
        .create_function(move |_, (name, value): (String, String)| {
            let mut h = host_set.lock().unwrap_or_else(|e| e.into_inner());
            h.set_headers.push((name, value));
            Ok(())
        })
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
    pg.set("set_header", set_header)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    let host_ext = Arc::clone(&host);
    let set_ext = lua
        .create_function(move |_, (key, value): (String, String)| {
            let mut h = host_ext.lock().unwrap_or_else(|e| e.into_inner());
            h.set_ext.push((key, value));
            Ok(())
        })
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
    pg.set("set_ext", set_ext)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    let host_rej = Arc::clone(&host);
    let reject = lua
        .create_function(move |_, (status, body): (u16, Option<String>)| {
            let mut h = host_rej.lock().unwrap_or_else(|e| e.into_inner());
            h.reject_status = Some(status);
            h.reject_body = body.unwrap_or_else(|| r#"{"error":"rejected by lua"}"#.into());
            Ok("reject")
        })
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;
    pg.set("reject", reject)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    lua.globals()
        .set("pulsegw", pg)
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    let result: Value = lua
        .load(script)
        .set_name("pulsegw-lua-plugin")
        .eval()
        .map_err(|e| PluginError::Runtime("lua".into(), e.to_string()))?;

    if let Value::String(s) = result {
        if s.to_str()
            .map(|v| v == "reject")
            .unwrap_or(false)
        {
            // reject already recorded via pulsegw.reject
            return Ok(());
        }
    }
    Ok(())
}

pub struct LuaRuntimePlugin {
    script: String,
    timeout_ms: u64,
    memory_limit_bytes: usize,
}

impl LuaRuntimePlugin {
    pub fn from_config(cfg: LuaPluginConfig) -> PluginResult<Self> {
        let script = if let Some(path) = cfg.script_path.as_deref().filter(|s| !s.is_empty()) {
            let resolved = resolve_script_path(path)?;
            std::fs::read_to_string(&resolved).map_err(|e| {
                PluginError::Config(
                    "lua".into(),
                    format!("failed to read {}: {e}", resolved.display()),
                )
            })?
        } else if let Some(inline) = cfg.script.filter(|s| !s.trim().is_empty()) {
            inline
        } else {
            return Err(PluginError::Config(
                "lua".into(),
                "script or script_path is required".into(),
            ));
        };

        Ok(Self {
            script,
            timeout_ms: cfg.timeout_ms.max(1),
            memory_limit_bytes: cfg.memory_limit_bytes.max(64 * 1024),
        })
    }
}

#[async_trait::async_trait]
impl Plugin for LuaRuntimePlugin {
    fn name(&self) -> &str {
        "lua"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let mut headers = HashMap::new();
        for (name, value) in req.headers().iter() {
            if let Ok(v) = value.to_str() {
                headers.insert(name.as_str().to_ascii_lowercase(), v.to_string());
            }
        }

        let host = Arc::new(Mutex::new(HostState {
            path: req.uri().path().to_string(),
            method: req.method().as_str().to_string(),
            headers,
            set_headers: Vec::new(),
            set_ext: Vec::new(),
            reject_status: None,
            reject_body: String::new(),
        }));

        let script = self.script.clone();
        let memory = self.memory_limit_bytes;
        let host_run = Arc::clone(&host);
        let join = tokio::task::spawn_blocking(move || run_lua(&script, memory, host_run));

        match tokio::time::timeout(Duration::from_millis(self.timeout_ms), join).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => return Err(e),
            Ok(Err(e)) => {
                return Err(PluginError::Runtime(
                    "lua".into(),
                    format!("lua task join error: {e}"),
                ));
            }
            Err(_) => {
                return Err(PluginError::Runtime(
                    "lua".into(),
                    format!("script exceeded timeout_ms={}", self.timeout_ms),
                ));
            }
        }

        let state = host.lock().unwrap_or_else(|e| e.into_inner());
        for (k, v) in &state.set_ext {
            ctx.set_ext(k.clone(), v.clone());
        }
        for (name, value) in &state.set_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().insert(hn, hv);
            }
        }

        if let Some(status) = state.reject_status {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN);
            return Ok(PluginAction::ShortCircuit(json_response(
                code,
                &state.reject_body,
            )));
        }

        Ok(PluginAction::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::Method;
    use pulsegw_core::Route;

    fn empty_route() -> Arc<Route> {
        Arc::new(Route {
            id: "r".into(),
            uri: "/".into(),
            methods: vec!["GET".into()],
            hosts: vec![],
            upstream_id: "u".into(),
            plugins: vec![],
            priority: 0,
            timeout: None,
            tenant: None,
        })
    }

    #[tokio::test]
    async fn reject_short_circuits() {
        let plugin = LuaRuntimePlugin::from_config(LuaPluginConfig {
            script: Some(
                r#"
                return pulsegw.reject(418, '{"error":"teapot"}')
                "#
                .into(),
            ),
            script_path: None,
            timeout_ms: 200,
            memory_limit_bytes: default_memory_bytes(),
        })
        .unwrap();

        let mut ctx = ProxyContext::new(empty_route());
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/x")
            .body(crate::trait_plugin::full_body(""))
            .unwrap();
        match plugin.on_request(&mut ctx, &mut req).await.unwrap() {
            PluginAction::ShortCircuit(resp) => {
                assert_eq!(resp.status(), StatusCode::IM_A_TEAPOT);
            }
            PluginAction::Continue => panic!("expected reject"),
        }
    }

    #[tokio::test]
    async fn continue_and_set_header() {
        let plugin = LuaRuntimePlugin::from_config(LuaPluginConfig {
            script: Some(
                r#"
                pulsegw.set_header("X-Lua", "1")
                pulsegw.set_ext("lua", "ok")
                "#
                .into(),
            ),
            script_path: None,
            timeout_ms: 200,
            memory_limit_bytes: default_memory_bytes(),
        })
        .unwrap();

        let mut ctx = ProxyContext::new(empty_route());
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/ok")
            .body(crate::trait_plugin::full_body(""))
            .unwrap();
        match plugin.on_request(&mut ctx, &mut req).await.unwrap() {
            PluginAction::Continue => {
                assert_eq!(
                    req.headers().get("X-Lua").and_then(|v| v.to_str().ok()),
                    Some("1")
                );
                assert_eq!(ctx.get_ext("lua"), Some("ok"));
            }
            PluginAction::ShortCircuit(_) => panic!("expected continue"),
        }
    }
}
