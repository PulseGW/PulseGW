use std::sync::Arc;

use async_trait::async_trait;
use http::uri::{PathAndQuery, Uri};
use http::{header, HeaderName, HeaderValue, Request};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize, Default)]
struct ProxyRewriteConfig {
    /// Replace path (+ optional query). Use `$uri` / `$path` placeholders.
    #[serde(default)]
    uri: Option<String>,
    /// Strip this path prefix before forwarding (e.g. `/api`).
    #[serde(default)]
    strip_prefix: Option<String>,
    /// Override Host / authority for upstream.
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    headers: HeaderOps,
}

#[derive(Clone, Debug, Deserialize, Default)]
struct HeaderOps {
    #[serde(default)]
    add: std::collections::HashMap<String, String>,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    set: std::collections::HashMap<String, String>,
}

pub struct ProxyRewritePlugin {
    cfg: ProxyRewriteConfig,
}

#[async_trait]
impl Plugin for ProxyRewritePlugin {
    fn name(&self) -> &str {
        "proxy-rewrite"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let path = req.uri().path().to_string();
        let query = req.uri().query().map(str::to_string);

        let mut new_path = path.clone();
        if let Some(prefix) = &self.cfg.strip_prefix {
            if let Some(stripped) = new_path.strip_prefix(prefix.as_str()) {
                new_path = if stripped.is_empty() {
                    "/".into()
                } else if stripped.starts_with('/') {
                    stripped.to_string()
                } else {
                    format!("/{stripped}")
                };
            }
        }

        if let Some(template) = &self.cfg.uri {
            new_path = template
                .replace("$uri", &path)
                .replace("$path", &new_path);
            if !new_path.starts_with('/') {
                new_path = format!("/{new_path}");
            }
        }

        let pq = match &query {
            Some(q) if !new_path.contains('?') => format!("{new_path}?{q}"),
            _ => new_path,
        };
        let pq: PathAndQuery = pq.parse().map_err(|e| {
            PluginError::Runtime("proxy-rewrite".into(), format!("invalid path: {e}"))
        })?;

        let mut parts = req.uri().clone().into_parts();
        parts.path_and_query = Some(pq);
        let new_uri = Uri::from_parts(parts).map_err(|e| {
            PluginError::Runtime("proxy-rewrite".into(), format!("uri rebuild: {e}"))
        })?;
        *req.uri_mut() = new_uri;

        if let Some(host) = &self.cfg.host {
            ctx.set_ext("rewrite_host", host.clone());
            if let Ok(v) = HeaderValue::from_str(host) {
                req.headers_mut().insert(header::HOST, v);
            }
        }

        for name in &self.cfg.headers.remove {
            if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                req.headers_mut().remove(hn);
            }
        }
        for (name, value) in &self.cfg.headers.set {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().insert(hn, hv);
            }
        }
        for (name, value) in &self.cfg.headers.add {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().append(hn, hv);
            }
        }

        Ok(PluginAction::Continue)
    }
}

pub struct ProxyRewriteFactory;

impl PluginFactory for ProxyRewriteFactory {
    fn name(&self) -> &'static str {
        "proxy-rewrite"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: ProxyRewriteConfig = if config.is_null() {
            ProxyRewriteConfig::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("proxy-rewrite".into(), e.to_string())
            })?
        };
        Ok(Arc::new(ProxyRewritePlugin { cfg }))
    }
}
