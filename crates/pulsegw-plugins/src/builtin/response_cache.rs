use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct ResponseCacheConfig {
    #[serde(default = "default_ttl")]
    ttl_seconds: u64,
    #[serde(default = "default_methods")]
    cache_methods: Vec<String>,
    #[serde(default = "default_statuses")]
    cache_statuses: Vec<u16>,
    /// Extra request headers included in the cache key.
    #[serde(default)]
    key_headers: Vec<String>,
    #[serde(default = "default_max_entries")]
    max_entries: usize,
    #[serde(default = "default_max_body")]
    max_body_bytes: usize,
}

fn default_ttl() -> u64 {
    60
}

fn default_methods() -> Vec<String> {
    vec!["GET".into(), "HEAD".into()]
}

fn default_statuses() -> Vec<u16> {
    vec![200]
}

fn default_max_entries() -> usize {
    1024
}

fn default_max_body() -> usize {
    256 * 1024
}

#[derive(Clone)]
struct CacheEntry {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    expires: Instant,
}

struct CacheStore {
    entries: HashMap<String, CacheEntry>,
}

impl CacheStore {
    fn get(&mut self, key: &str) -> Option<CacheEntry> {
        let now = Instant::now();
        if let Some(entry) = self.entries.get(key) {
            if entry.expires > now {
                return Some(entry.clone());
            }
        }
        self.entries.remove(key);
        None
    }

    fn put(&mut self, key: String, entry: CacheEntry, max_entries: usize) {
        let now = Instant::now();
        self.entries.retain(|_, e| e.expires > now);
        if self.entries.len() >= max_entries {
            // Simple eviction: drop the soonest-expiring entry.
            if let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.expires)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&victim);
            }
        }
        self.entries.insert(key, entry);
    }
}

/// Process-wide store (also safe if a chain is rebuilt; primary reuse is via `chain_for`).
fn shared_store() -> Arc<Mutex<CacheStore>> {
    static STORE: OnceLock<Arc<Mutex<CacheStore>>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            Arc::new(Mutex::new(CacheStore {
                entries: HashMap::new(),
            }))
        })
        .clone()
}

pub struct ResponseCachePlugin {
    store: Arc<Mutex<CacheStore>>,
    ttl: Duration,
    methods: Vec<Method>,
    statuses: Vec<u16>,
    key_headers: Vec<HeaderName>,
    max_entries: usize,
    max_body_bytes: usize,
}

impl ResponseCachePlugin {
    fn cache_key(&self, ctx: &ProxyContext, req: &Request<BoxBody>) -> String {
        // Include route id so two routes sharing a URI pattern cannot poison each other.
        let mut key = format!("{} {} {}", ctx.route.id, req.method(), req.uri());
        for name in &self.key_headers {
            let val = req
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            key.push('\0');
            key.push_str(name.as_str());
            key.push('=');
            key.push_str(val);
        }
        key
    }

    fn method_allowed(&self, method: &Method) -> bool {
        self.methods.iter().any(|m| m == method)
    }
}

#[async_trait]
impl Plugin for ResponseCachePlugin {
    fn name(&self) -> &str {
        "response-cache"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if !self.method_allowed(req.method()) {
            return Ok(PluginAction::Continue);
        }
        // Skip caching authenticated traffic by default.
        if req.headers().contains_key(header::AUTHORIZATION) {
            return Ok(PluginAction::Continue);
        }

        let key = self.cache_key(ctx, req);
        ctx.set_ext("cache_key", key.clone());

        let hit = {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.get(&key)
        };

        if let Some(entry) = hit {
            let mut resp = Response::builder()
                .status(entry.status)
                .body(full_body(entry.body))
                .expect("cached response");
            *resp.headers_mut() = entry.headers;
            resp.headers_mut()
                .insert(HeaderName::from_static("x-cache"), HeaderValue::from_static("HIT"));
            return Ok(PluginAction::ShortCircuit(resp));
        }

        ctx.set_ext("cache_miss", "1");
        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        if ctx.get_ext("cache_miss").is_none() {
            return Ok(());
        }
        let Some(key) = ctx.get_ext("cache_key").map(str::to_string) else {
            return Ok(());
        };
        if !self.statuses.contains(&res.status().as_u16()) {
            res.headers_mut()
                .insert(HeaderName::from_static("x-cache"), HeaderValue::from_static("MISS"));
            return Ok(());
        }

        let body = std::mem::replace(res.body_mut(), full_body(Bytes::new()));
        let collected = match body.collect().await {
            Ok(c) => c.to_bytes(),
            Err(_) => {
                *res.body_mut() = full_body(Bytes::new());
                return Ok(());
            }
        };

        if collected.len() <= self.max_body_bytes {
            let entry = CacheEntry {
                status: res.status(),
                headers: res.headers().clone(),
                body: collected.clone(),
                expires: Instant::now() + self.ttl,
            };
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.put(key, entry, self.max_entries);
        }

        *res.body_mut() = full_body(collected);
        res.headers_mut()
            .insert(HeaderName::from_static("x-cache"), HeaderValue::from_static("MISS"));
        Ok(())
    }
}

pub struct ResponseCacheFactory;

impl PluginFactory for ResponseCacheFactory {
    fn name(&self) -> &'static str {
        "response-cache"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: ResponseCacheConfig = if config.is_null() {
            ResponseCacheConfig {
                ttl_seconds: default_ttl(),
                cache_methods: default_methods(),
                cache_statuses: default_statuses(),
                key_headers: Vec::new(),
                max_entries: default_max_entries(),
                max_body_bytes: default_max_body(),
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("response-cache".into(), e.to_string())
            })?
        };

        let mut methods = Vec::new();
        for m in &cfg.cache_methods {
            methods.push(m.parse::<Method>().map_err(|e| {
                PluginError::Config("response-cache".into(), format!("invalid method {m}: {e}"))
            })?);
        }
        let mut key_headers = Vec::new();
        for name in &cfg.key_headers {
            key_headers.push(HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
                PluginError::Config("response-cache".into(), format!("invalid header {name}: {e}"))
            })?);
        }

        Ok(Arc::new(ResponseCachePlugin {
            store: shared_store(),
            ttl: Duration::from_secs(cfg.ttl_seconds.max(1)),
            methods,
            statuses: cfg.cache_statuses,
            key_headers,
            max_entries: cfg.max_entries.max(1),
            max_body_bytes: cfg.max_body_bytes.max(1),
        }))
    }
}
