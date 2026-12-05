use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use pulsegw_core::{PeerState, Route};

/// Per-request context shared across the plugin pipeline and proxy core.
#[derive(Debug)]
pub struct ProxyContext {
    pub request_id: String,
    pub route: Arc<Route>,
    pub peer: Option<Arc<PeerState>>,
    pub start: Instant,
    /// Arbitrary plugin bag (stringly-typed extensions).
    pub extensions: HashMap<String, String>,
}

impl ProxyContext {
    pub fn new(route: Arc<Route>) -> Self {
        Self {
            request_id: uuid::Uuid::new_v4().to_string(),
            route,
            peer: None,
            start: Instant::now(),
            extensions: HashMap::new(),
        }
    }

    pub fn set_ext(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.extensions.insert(key.into(), value.into());
    }

    pub fn get_ext(&self, key: &str) -> Option<&str> {
        self.extensions.get(key).map(String::as_str)
    }
}
