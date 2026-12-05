//! Request shape validation: methods, headers, content-type, body size, lite JSON Schema.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use metrics::counter;
use serde::Deserialize;
use serde_json::Value;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct RequestValidationConfig {
    #[serde(default)]
    allowed_methods: Vec<String>,
    #[serde(default)]
    required_headers: Vec<String>,
    #[serde(default)]
    content_types: Vec<String>,
    #[serde(default)]
    max_body_bytes: Option<usize>,
    /// Subset of JSON Schema: `type`, `required`, `properties` (nested type/required).
    #[serde(default)]
    json_schema: Option<Value>,
    /// `block` (default) or `detect` (log/metric only).
    #[serde(default = "default_mode")]
    mode: String,
}

fn default_mode() -> String {
    "block".into()
}

pub struct RequestValidationPlugin {
    allowed_methods: HashSet<Method>,
    required_headers: Vec<String>,
    content_types: Vec<String>,
    max_body_bytes: Option<usize>,
    json_schema: Option<Value>,
    detect_only: bool,
}

fn blocked(detect: bool, status: StatusCode, body: &str, reason: &str) -> PluginAction {
    counter!("pulsegw_waf_blocked_total", "plugin" => "request-validation", "reason" => reason.to_string())
        .increment(1);
    if detect {
        PluginAction::Continue
    } else {
        PluginAction::ShortCircuit(json_response(status, body))
    }
}

fn validate_lite_schema(schema: &Value, data: &Value, path: &str) -> Result<(), String> {
    if let Some(t) = schema.get("type").and_then(|v| v.as_str()) {
        let ok = match t {
            "object" => data.is_object(),
            "array" => data.is_array(),
            "string" => data.is_string(),
            "number" => data.is_number(),
            "integer" => data.as_i64().is_some() || data.as_u64().is_some(),
            "boolean" => data.is_boolean(),
            "null" => data.is_null(),
            _ => true,
        };
        if !ok {
            return Err(format!("{path}: expected type {t}"));
        }
    }
    if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
        let obj = data.as_object().ok_or_else(|| format!("{path}: expected object"))?;
        for key in required {
            let Some(name) = key.as_str() else { continue };
            if !obj.contains_key(name) {
                return Err(format!("{path}: missing required `{name}`"));
            }
        }
    }
    if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
        if let Some(obj) = data.as_object() {
            for (name, sub) in props {
                if let Some(child) = obj.get(name) {
                    validate_lite_schema(sub, child, &format!("{path}.{name}"))?;
                }
            }
        }
    }
    Ok(())
}

#[async_trait]
impl Plugin for RequestValidationPlugin {
    fn name(&self) -> &str {
        "request-validation"
    }

    async fn on_request(
        &self,
        _ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        if !self.allowed_methods.is_empty() && !self.allowed_methods.contains(req.method()) {
            return Ok(blocked(
                self.detect_only,
                StatusCode::METHOD_NOT_ALLOWED,
                r#"{"error":"method not allowed"}"#,
                "method",
            ));
        }

        for name in &self.required_headers {
            if !req.headers().contains_key(name.as_str()) {
                return Ok(blocked(
                    self.detect_only,
                    StatusCode::BAD_REQUEST,
                    &format!(r#"{{"error":"missing header","header":"{name}"}}"#),
                    "header",
                ));
            }
        }

        if !self.content_types.is_empty() {
            let ct = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let ok = self
                .content_types
                .iter()
                .any(|allowed| ct == allowed.to_ascii_lowercase());
            if !ok {
                return Ok(blocked(
                    self.detect_only,
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    r#"{"error":"unsupported content type"}"#,
                    "content_type",
                ));
            }
        }

        let need_body = self.max_body_bytes.is_some() || self.json_schema.is_some();
        if need_body {
            let body = std::mem::replace(req.body_mut(), full_body(""));
            let collected = body.collect().await.map_err(|e| {
                PluginError::Runtime("request-validation".into(), e.to_string())
            })?;
            let bytes = collected.to_bytes();

            if let Some(max) = self.max_body_bytes {
                if bytes.len() > max {
                    *req.body_mut() = full_body(bytes);
                    return Ok(blocked(
                        self.detect_only,
                        StatusCode::PAYLOAD_TOO_LARGE,
                        r#"{"error":"body too large"}"#,
                        "body_size",
                    ));
                }
            }

            if let Some(schema) = &self.json_schema {
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => {
                        if let Err(e) = validate_lite_schema(schema, &value, "$") {
                            *req.body_mut() = full_body(bytes);
                            return Ok(blocked(
                                self.detect_only,
                                StatusCode::BAD_REQUEST,
                                &format!(
                                    r#"{{"error":"json schema validation failed","detail":{}}}"#,
                                    serde_json::to_string(&e).unwrap_or_else(|_| "\"\"".into())
                                ),
                                "json_schema",
                            ));
                        }
                    }
                    Err(_) => {
                        *req.body_mut() = full_body(bytes);
                        return Ok(blocked(
                            self.detect_only,
                            StatusCode::BAD_REQUEST,
                            r#"{"error":"invalid json body"}"#,
                            "json_parse",
                        ));
                    }
                }
            }

            *req.body_mut() = full_body(bytes);
        }

        Ok(PluginAction::Continue)
    }
}

pub struct RequestValidationFactory;

impl PluginFactory for RequestValidationFactory {
    fn name(&self) -> &'static str {
        "request-validation"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: RequestValidationConfig = if config.is_null() {
            RequestValidationConfig {
                allowed_methods: vec![],
                required_headers: vec![],
                content_types: vec![],
                max_body_bytes: None,
                json_schema: None,
                mode: default_mode(),
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("request-validation".into(), e.to_string())
            })?
        };

        let mut allowed_methods = HashSet::new();
        for m in cfg.allowed_methods {
            let method = m.parse::<Method>().map_err(|e| {
                PluginError::Config("request-validation".into(), format!("bad method `{m}`: {e}"))
            })?;
            allowed_methods.insert(method);
        }

        Ok(Arc::new(RequestValidationPlugin {
            allowed_methods,
            required_headers: cfg.required_headers,
            content_types: cfg.content_types,
            max_body_bytes: cfg.max_body_bytes,
            json_schema: cfg.json_schema,
            detect_only: cfg.mode.eq_ignore_ascii_case("detect"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lite_schema_requires_fields() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["model"],
            "properties": { "model": { "type": "string" } }
        });
        assert!(validate_lite_schema(&schema, &serde_json::json!({"model":"x"}), "$").is_ok());
        assert!(validate_lite_schema(&schema, &serde_json::json!({}), "$").is_err());
    }
}
