//! Lightweight WAF: size limits, path traversal, common SQLi/XSS signatures.

use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};
use metrics::counter;
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct WafBasicConfig {
    #[serde(default = "default_max_uri")]
    max_uri_bytes: usize,
    #[serde(default = "default_max_header")]
    max_header_bytes: usize,
    #[serde(default = "default_true")]
    block_path_traversal: bool,
    #[serde(default = "default_true")]
    block_sqli: bool,
    #[serde(default = "default_true")]
    block_xss: bool,
    /// `block` (default) or `detect`.
    #[serde(default = "default_mode")]
    mode: String,
}

fn default_max_uri() -> usize {
    2048
}
fn default_max_header() -> usize {
    8192
}
fn default_true() -> bool {
    true
}
fn default_mode() -> String {
    "block".into()
}

const SQLI: &[&str] = &[
    "' or ",
    "'or ",
    "\" or ",
    " union select",
    "union select",
    " sleep(",
    "benchmark(",
    ";--",
    "/*",
    "xp_cmdshell",
];

const XSS: &[&str] = &[
    "<script",
    "</script",
    "javascript:",
    "onerror=",
    "onload=",
    "<img",
    "document.cookie",
];

pub struct WafBasicPlugin {
    max_uri_bytes: usize,
    max_header_bytes: usize,
    block_path_traversal: bool,
    block_sqli: bool,
    block_xss: bool,
    detect_only: bool,
}

fn emit(reason: &str) {
    counter!("pulsegw_waf_blocked_total", "plugin" => "waf-basic", "reason" => reason.to_string())
        .increment(1);
}

fn decide(detect: bool, reason: &str) -> PluginAction {
    emit(reason);
    if detect {
        PluginAction::Continue
    } else {
        PluginAction::ShortCircuit(json_response(
            StatusCode::FORBIDDEN,
            &format!(r#"{{"error":"waf blocked","reason":"{reason}"}}"#),
        ))
    }
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

fn has_path_traversal(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.contains("../")
        || lower.contains("..\\")
        || lower.contains("%2e%2e/")
        || lower.contains("%2e%2e%2f")
        || lower.contains("%2e%2e\\")
        || lower.contains("..%2f")
        || lower.contains("%252e%252e")
}

fn scan_signatures(hay: &str, list: &[&str]) -> bool {
    list.iter().any(|sig| contains_ci(hay, sig))
}

#[async_trait]
impl Plugin for WafBasicPlugin {
    fn name(&self) -> &str {
        "waf-basic"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let uri = req.uri().to_string();
        if uri.len() > self.max_uri_bytes {
            return Ok(decide(self.detect_only, "uri_size"));
        }
        if self.block_path_traversal && has_path_traversal(&uri) {
            return Ok(decide(self.detect_only, "path_traversal"));
        }

        let mut header_bytes = 0usize;
        let mut header_blob = String::new();
        for (name, value) in req.headers() {
            header_bytes += name.as_str().len() + value.as_bytes().len();
            if let Ok(v) = value.to_str() {
                header_blob.push_str(v);
                header_blob.push(' ');
            }
        }
        if header_bytes > self.max_header_bytes {
            return Ok(decide(self.detect_only, "header_size"));
        }

        let query = req.uri().query().unwrap_or("");
        let path = req.uri().path();
        let hay = format!("{path}?{query} {header_blob}");

        if self.block_sqli && scan_signatures(&hay, SQLI) {
            return Ok(decide(self.detect_only, "sqli"));
        }
        if self.block_xss && scan_signatures(&hay, XSS) {
            return Ok(decide(self.detect_only, "xss"));
        }

        Ok(PluginAction::Continue)
    }
}

pub struct WafBasicFactory;

impl PluginFactory for WafBasicFactory {
    fn name(&self) -> &'static str {
        "waf-basic"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: WafBasicConfig = if config.is_null() {
            WafBasicConfig {
                max_uri_bytes: default_max_uri(),
                max_header_bytes: default_max_header(),
                block_path_traversal: true,
                block_sqli: true,
                block_xss: true,
                mode: default_mode(),
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("waf-basic".into(), e.to_string()))?
        };

        Ok(Arc::new(WafBasicPlugin {
            max_uri_bytes: cfg.max_uri_bytes.max(64),
            max_header_bytes: cfg.max_header_bytes.max(256),
            block_path_traversal: cfg.block_path_traversal,
            block_sqli: cfg.block_sqli,
            block_xss: cfg.block_xss,
            detect_only: cfg.mode.eq_ignore_ascii_case("detect"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_traversal_and_sqli() {
        assert!(has_path_traversal("/api/../etc/passwd"));
        assert!(has_path_traversal("/x/%2e%2e/y"));
        assert!(scan_signatures("id=1 union select", SQLI));
        assert!(scan_signatures("<script>alert(1)</script>", XSS));
    }
}
