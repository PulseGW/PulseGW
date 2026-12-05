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
    pub upstream_id: String,
    #[serde(default)]
    pub plugins: Vec<PluginConfig>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub timeout: Option<TimeoutConfig>,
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
}
