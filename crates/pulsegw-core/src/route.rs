use serde::{Deserialize, Serialize};

use crate::config::{PluginConfig, TimeoutConfig};

pub type RouteId = String;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Route {
    pub id: RouteId,
    /// Path pattern for matchit (e.g. `/api/v1/{*rest}` or `/health`).
    pub uri: String,
    /// Empty means all methods are allowed.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Hostnames this route accepts (e.g. `api.example.com`). Empty = any host.
    /// Matching is case-insensitive; optional `:port` on the request Host is stripped.
    #[serde(default)]
    pub hosts: Vec<String>,
    pub upstream_id: String,
    #[serde(default)]
    pub plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub timeout: Option<TimeoutConfig>,
    /// Owning workspace (`None` / omitted = global).
    #[serde(default)]
    pub tenant: Option<String>,
}

impl Route {
    pub fn allows_method(&self, method: &http::Method) -> bool {
        if self.methods.is_empty() {
            return true;
        }
        self.methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(method.as_str()))
    }

    /// `request_host` should already be normalized (lowercase, no port).
    pub fn allows_host(&self, request_host: &str) -> bool {
        if self.hosts.is_empty() {
            return true;
        }
        self.hosts.iter().any(|h| {
            let normalized = normalize_host(h);
            !normalized.is_empty() && normalized == request_host
        })
    }
}

/// Lowercase host and strip `:port` (IPv6 bracket form `[::1]:8080` → `[::1]`).
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_port = if trimmed.starts_with('[') {
        trimmed
            .find(']')
            .map(|i| &trimmed[..=i])
            .unwrap_or(trimmed)
    } else {
        match trimmed.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
            _ => trimmed,
        }
    };
    without_port.to_ascii_lowercase()
}

/// Result of path/host/method route selection.
#[derive(Debug, Clone)]
pub enum RouteMatch {
    Found(std::sync::Arc<Route>),
    /// Path matched at least one route for this host, but not the HTTP method.
    MethodNotAllowed,
    NotFound,
}
