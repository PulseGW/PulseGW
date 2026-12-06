use std::sync::Arc;

use async_trait::async_trait;
use http::{header, Method, Request, Response, StatusCode};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct CorsConfig {
    #[serde(default = "default_origin")]
    allow_origins: String,
    #[serde(default = "default_methods")]
    allow_methods: String,
    #[serde(default = "default_headers")]
    allow_headers: String,
    #[serde(default)]
    allow_credentials: bool,
    #[serde(default = "default_max_age")]
    max_age: u64,
}

fn default_origin() -> String {
    // Empty forces operators to set an explicit allow list (no implicit "*").
    String::new()
}
fn default_methods() -> String {
    "GET,POST,PUT,PATCH,DELETE,OPTIONS".into()
}
fn default_headers() -> String {
    "Authorization,Content-Type,X-API-Key".into()
}
fn default_max_age() -> u64 {
    3600
}

pub struct CorsPlugin {
    cfg: CorsConfig,
}

impl CorsPlugin {
    fn apply_headers(&self, res: &mut Response<BoxBody>) {
        let h = res.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header::HeaderValue::from_str(&self.cfg.allow_origins)
                .unwrap_or_else(|_| header::HeaderValue::from_static("*")),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::HeaderValue::from_str(&self.cfg.allow_methods)
                .unwrap_or_else(|_| header::HeaderValue::from_static("GET,POST,OPTIONS")),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            header::HeaderValue::from_str(&self.cfg.allow_headers)
                .unwrap_or_else(|_| header::HeaderValue::from_static("*")),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            header::HeaderValue::from_str(&self.cfg.max_age.to_string())
                .unwrap_or_else(|_| header::HeaderValue::from_static("3600")),
        );
        if self.cfg.allow_credentials {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                header::HeaderValue::from_static("true"),
            );
        }
    }
}

#[async_trait]
impl Plugin for CorsPlugin {
    fn name(&self) -> &str {
        "cors"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if req.method() == Method::OPTIONS {
            let mut res = Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(full_body(""))
                .expect("valid");
            self.apply_headers(&mut res);
            return Ok(PluginAction::ShortCircuit(res));
        }
        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        _ctx: &mut ProxyContext,
        res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        self.apply_headers(res);
        Ok(())
    }
}

pub struct CorsFactory;

impl PluginFactory for CorsFactory {
    fn name(&self) -> &'static str {
        "cors"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: CorsConfig = if config.is_null() {
            serde_json::from_value(serde_json::json!({})).unwrap()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("cors".into(), e.to_string())
            })?
        };
        if cfg.allow_origins.trim().is_empty() {
            return Err(PluginError::Config(
                "cors".into(),
                "allow_origins must be set explicitly (prefer concrete origins over *)".into(),
            ));
        }
        Ok(Arc::new(CorsPlugin { cfg }))
    }
}
