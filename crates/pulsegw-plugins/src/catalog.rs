//! Built-in plugin catalog for Admin UI / schema discovery.

use serde::Serialize;
use serde_json::{json, Value};

/// Field type hints for Admin form rendering.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    String,
    Number,
    Boolean,
    /// Comma- or JSON-array-friendly string list.
    StringList,
    NumberList,
    /// Free-form nested JSON (headers maps, etc.).
    Json,
    /// Multi-line text (Lua script).
    Text,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginField {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: FieldType,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginSchema {
    pub name: String,
    pub description: String,
    pub fields: Vec<PluginField>,
    pub default_config: Value,
}

fn field(
    name: &str,
    field_type: FieldType,
    label: &str,
    required: bool,
    default: Option<Value>,
) -> PluginField {
    PluginField {
        name: name.into(),
        field_type,
        label: label.into(),
        description: None,
        required,
        default,
        options: None,
    }
}

fn field_opts(
    name: &str,
    field_type: FieldType,
    label: &str,
    required: bool,
    default: Option<Value>,
    options: &[&str],
) -> PluginField {
    PluginField {
        name: name.into(),
        field_type,
        label: label.into(),
        description: None,
        required,
        default,
        options: Some(options.iter().map(|s| (*s).into()).collect()),
    }
}

fn field_desc(
    name: &str,
    field_type: FieldType,
    label: &str,
    description: &str,
    required: bool,
    default: Option<Value>,
) -> PluginField {
    PluginField {
        name: name.into(),
        field_type,
        label: label.into(),
        description: Some(description.into()),
        required,
        default,
        options: None,
    }
}

/// All built-in plugins with field schemas for Admin consoles.
pub fn builtin_plugin_catalog() -> Vec<PluginSchema> {
    vec![
        PluginSchema {
            name: "logging".into(),
            description: "Access / error logging hooks".into(),
            fields: vec![
                field("log_request", FieldType::Boolean, "Log request", false, Some(json!(true))),
                field("log_response", FieldType::Boolean, "Log response", false, Some(json!(true))),
                field(
                    "sample_rate",
                    FieldType::Number,
                    "Fraction of requests to log (0.0–1.0)",
                    false,
                    Some(json!(1.0)),
                ),
            ],
            default_config: json!({}),
        },
        PluginSchema {
            name: "cors".into(),
            description: "Cross-Origin Resource Sharing headers".into(),
            fields: vec![
                field("allow_origins", FieldType::String, "Allow origins", false, Some(json!("*"))),
                field(
                    "allow_methods",
                    FieldType::String,
                    "Allow methods",
                    false,
                    Some(json!("GET,POST,PUT,PATCH,DELETE,OPTIONS")),
                ),
                field(
                    "allow_headers",
                    FieldType::String,
                    "Allow headers",
                    false,
                    Some(json!("Authorization,Content-Type,X-API-Key")),
                ),
                field(
                    "allow_credentials",
                    FieldType::Boolean,
                    "Allow credentials",
                    false,
                    Some(json!(false)),
                ),
                field("max_age", FieldType::Number, "Max age (seconds)", false, Some(json!(3600))),
            ],
            default_config: json!({ "allow_origins": "*" }),
        },
        PluginSchema {
            name: "rate-limit".into(),
            description: "Token-bucket rate limiting (local or Redis)".into(),
            fields: vec![
                field(
                    "requests_per_second",
                    FieldType::Number,
                    "Requests / second",
                    false,
                    Some(json!(100)),
                ),
                field("burst", FieldType::Number, "Burst", false, Some(json!(200))),
                field_opts(
                    "key_by",
                    FieldType::String,
                    "Key by",
                    false,
                    Some(json!("global")),
                    &["global", "consumer"],
                ),
                field_desc(
                    "redis_url",
                    FieldType::String,
                    "Redis URL",
                    "Optional; falls back to PULSEGW_REDIS_URL",
                    false,
                    None,
                ),
                field(
                    "redis_prefix",
                    FieldType::String,
                    "Redis key prefix",
                    false,
                    Some(json!("pulsegw:rl")),
                ),
            ],
            default_config: json!({
                "requests_per_second": 100,
                "burst": 200,
                "key_by": "global",
                "redis_url": null
            }),
        },
        PluginSchema {
            name: "request-validation".into(),
            description: "Validate method, headers, content-type, body size, lite JSON Schema".into(),
            fields: vec![
                field(
                    "allowed_methods",
                    FieldType::StringList,
                    "Allowed methods",
                    false,
                    Some(json!(["GET", "POST"])),
                ),
                field(
                    "required_headers",
                    FieldType::StringList,
                    "Required headers",
                    false,
                    None,
                ),
                field(
                    "content_types",
                    FieldType::StringList,
                    "Allowed Content-Types",
                    false,
                    Some(json!(["application/json"])),
                ),
                field(
                    "max_body_bytes",
                    FieldType::Number,
                    "Max body bytes",
                    false,
                    Some(json!(1048576)),
                ),
                field("json_schema", FieldType::Json, "Lite JSON Schema", false, None),
                field_opts(
                    "mode",
                    FieldType::String,
                    "Mode",
                    false,
                    Some(json!("block")),
                    &["block", "detect"],
                ),
            ],
            default_config: json!({
                "allowed_methods": [],
                "max_body_bytes": 1048576,
                "mode": "block"
            }),
        },
        PluginSchema {
            name: "waf-basic".into(),
            description: "Basic WAF: URI/header size, path traversal, SQLi/XSS signatures".into(),
            fields: vec![
                field(
                    "max_uri_bytes",
                    FieldType::Number,
                    "Max URI bytes",
                    false,
                    Some(json!(2048)),
                ),
                field(
                    "max_header_bytes",
                    FieldType::Number,
                    "Max headers bytes",
                    false,
                    Some(json!(8192)),
                ),
                field(
                    "block_path_traversal",
                    FieldType::Boolean,
                    "Block path traversal",
                    false,
                    Some(json!(true)),
                ),
                field(
                    "block_sqli",
                    FieldType::Boolean,
                    "Block SQLi signatures",
                    false,
                    Some(json!(true)),
                ),
                field(
                    "block_xss",
                    FieldType::Boolean,
                    "Block XSS signatures",
                    false,
                    Some(json!(true)),
                ),
                field_opts(
                    "mode",
                    FieldType::String,
                    "Mode",
                    false,
                    Some(json!("block")),
                    &["block", "detect"],
                ),
            ],
            default_config: json!({ "mode": "block" }),
        },
        PluginSchema {
            name: "quota".into(),
            description: "Tenant / consumer / route soft quotas (QPS, concurrent, monthly)".into(),
            fields: vec![
                field_opts(
                    "key_by",
                    FieldType::String,
                    "Key by",
                    false,
                    Some(json!("tenant")),
                    &["tenant", "consumer", "route"],
                ),
                field("qps", FieldType::Number, "QPS override", false, None),
                field("concurrent", FieldType::Number, "Concurrent override", false, None),
                field(
                    "monthly_requests",
                    FieldType::Number,
                    "Monthly requests override",
                    false,
                    None,
                ),
                field(
                    "ai_tokens_per_day",
                    FieldType::Number,
                    "AI tokens / day override",
                    false,
                    None,
                ),
            ],
            default_config: json!({ "key_by": "tenant" }),
        },
        PluginSchema {
            name: "api-key-auth".into(),
            description: "Static API keys in plugin config".into(),
            fields: vec![
                field("header", FieldType::String, "Header", false, Some(json!("X-API-Key"))),
                field("keys", FieldType::StringList, "Keys", true, Some(json!(["change-me"]))),
            ],
            default_config: json!({ "header": "X-API-Key", "keys": ["change-me"] }),
        },
        PluginSchema {
            name: "key-auth".into(),
            description: "API keys from Consumers directory".into(),
            fields: vec![field(
                "header",
                FieldType::String,
                "Header",
                false,
                Some(json!("X-API-Key")),
            )],
            default_config: json!({ "header": "X-API-Key" }),
        },
        PluginSchema {
            name: "acl".into(),
            description: "Allow / deny consumers by username".into(),
            fields: vec![
                field("whitelist", FieldType::StringList, "Whitelist", false, Some(json!(["alice"]))),
                field("blacklist", FieldType::StringList, "Blacklist", false, Some(json!([]))),
            ],
            default_config: json!({ "whitelist": ["alice"] }),
        },
        PluginSchema {
            name: "jwt-auth".into(),
            description: "Validate JWT (HMAC / JWKS / OIDC discovery)".into(),
            fields: vec![
                field_opts(
                    "algorithm",
                    FieldType::String,
                    "Algorithm",
                    false,
                    Some(json!("HS256")),
                    &["HS256", "RS256", "ES256", "auto"],
                ),
                field(
                    "secret",
                    FieldType::String,
                    "HMAC secret",
                    false,
                    Some(json!("change-me-in-production")),
                ),
                field("public_key_pem", FieldType::Text, "Public key PEM", false, None),
                field("jwks_url", FieldType::String, "JWKS URL", false, None),
                field("oidc_discovery_url", FieldType::String, "OIDC discovery URL", false, None),
                field("issuer", FieldType::String, "Issuer", false, None),
                field("audience", FieldType::String, "Audience", false, None),
                field("header", FieldType::String, "Header", false, Some(json!("Authorization"))),
                field("prefix", FieldType::String, "Prefix", false, Some(json!("Bearer "))),
            ],
            default_config: json!({
                "algorithm": "HS256",
                "secret": "change-me-in-production",
                "public_key_pem": null,
                "jwks_url": null,
                "oidc_discovery_url": null,
                "issuer": null,
                "audience": null
            }),
        },
        PluginSchema {
            name: "oidc-auth".into(),
            description: "Browser OIDC login + session cookie".into(),
            fields: vec![
                field("discovery_url", FieldType::String, "Discovery URL", true, None),
                field("client_id", FieldType::String, "Client ID", true, Some(json!("pulsegw"))),
                field("client_secret", FieldType::String, "Client secret", false, None),
                field("redirect_uri", FieldType::String, "Redirect URI", true, None),
                field("scopes", FieldType::String, "Scopes", false, Some(json!("openid profile"))),
                field(
                    "session_secret",
                    FieldType::String,
                    "Session secret",
                    true,
                    Some(json!("change-me-session-secret")),
                ),
                field(
                    "callback_path",
                    FieldType::String,
                    "Callback path",
                    false,
                    Some(json!("/_pulsegw/oidc/callback")),
                ),
            ],
            default_config: json!({
                "discovery_url": "https://idp.example/.well-known/openid-configuration",
                "client_id": "pulsegw",
                "client_secret": null,
                "redirect_uri": "https://gw.example/_pulsegw/oidc/callback",
                "scopes": "openid profile",
                "session_secret": "change-me-session-secret",
                "callback_path": "/_pulsegw/oidc/callback"
            }),
        },
        PluginSchema {
            name: "proxy-rewrite".into(),
            description: "Rewrite path, host, or headers before upstream".into(),
            fields: vec![
                field("uri", FieldType::String, "URI rewrite", false, None),
                field("strip_prefix", FieldType::String, "Strip prefix", false, Some(json!("/api"))),
                field("host", FieldType::String, "Host override", false, None),
                field_desc(
                    "headers",
                    FieldType::Json,
                    "Header ops",
                    "JSON: { add, set, remove }",
                    false,
                    Some(json!({ "add": {}, "set": {}, "remove": [] })),
                ),
            ],
            default_config: json!({ "strip_prefix": "/api" }),
        },
        PluginSchema {
            name: "request-id".into(),
            description: "Inject / propagate request ID".into(),
            fields: vec![
                field("header", FieldType::String, "Header", false, Some(json!("X-Request-Id"))),
                field(
                    "include_in_response",
                    FieldType::Boolean,
                    "Include in response",
                    false,
                    Some(json!(true)),
                ),
            ],
            default_config: json!({ "header": "X-Request-Id", "include_in_response": true }),
        },
        PluginSchema {
            name: "ip-restriction".into(),
            description: "Allow / deny by client IP".into(),
            fields: vec![
                field(
                    "whitelist",
                    FieldType::StringList,
                    "Whitelist CIDRs",
                    false,
                    Some(json!(["127.0.0.1"])),
                ),
                field("blacklist", FieldType::StringList, "Blacklist CIDRs", false, Some(json!([]))),
            ],
            default_config: json!({ "whitelist": ["127.0.0.1"] }),
        },
        PluginSchema {
            name: "retry".into(),
            description: "Retry upstream on selected status codes".into(),
            fields: vec![
                field("times", FieldType::Number, "Retry times", false, Some(json!(2))),
                field(
                    "statuses",
                    FieldType::NumberList,
                    "Retry statuses",
                    false,
                    Some(json!([502, 503, 504])),
                ),
            ],
            default_config: json!({ "times": 2, "statuses": [502, 503, 504] }),
        },
        PluginSchema {
            name: "ai-proxy".into(),
            description: "LLM gateway controls (models, tokens, cache)".into(),
            fields: vec![
                field(
                    "allow_models",
                    FieldType::StringList,
                    "Allow models",
                    false,
                    Some(json!(["gpt-4o-mini"])),
                ),
                field(
                    "max_prompt_tokens",
                    FieldType::Number,
                    "Max prompt tokens",
                    false,
                    Some(json!(8000)),
                ),
                field(
                    "tokens_per_second",
                    FieldType::Number,
                    "Tokens / second",
                    false,
                    Some(json!(2000)),
                ),
                field("token_burst", FieldType::Number, "Token burst", false, Some(json!(8000))),
                field(
                    "cache_ttl_seconds",
                    FieldType::Number,
                    "Cache TTL (seconds)",
                    false,
                    Some(json!(30)),
                ),
            ],
            default_config: json!({
                "allow_models": ["gpt-4o-mini"],
                "max_prompt_tokens": 8000,
                "tokens_per_second": 2000,
                "token_burst": 8000,
                "cache_ttl_seconds": 30
            }),
        },
        PluginSchema {
            name: "prompt-redaction".into(),
            description: "Redact PII (email/iban/phone/ssn) from request bodies".into(),
            fields: vec![
                field(
                    "patterns",
                    FieldType::StringList,
                    "Patterns",
                    false,
                    Some(json!(["email", "iban"])),
                ),
                field(
                    "replacement",
                    FieldType::String,
                    "Replacement",
                    false,
                    Some(json!("[REDACTED]")),
                ),
            ],
            default_config: json!({ "patterns": ["email", "iban"], "replacement": "[REDACTED]" }),
        },
        PluginSchema {
            name: "guardrails".into(),
            description: "Jailbreak / toxicity phrase gate (stub)".into(),
            fields: vec![
                field(
                    "block_jailbreak",
                    FieldType::Boolean,
                    "Block jailbreak",
                    false,
                    Some(json!(true)),
                ),
                field(
                    "block_toxicity",
                    FieldType::Boolean,
                    "Block toxicity",
                    false,
                    Some(json!(false)),
                ),
                field(
                    "deny_phrases",
                    FieldType::StringList,
                    "Deny phrases",
                    false,
                    None,
                ),
                field_opts(
                    "mode",
                    FieldType::String,
                    "Mode",
                    false,
                    Some(json!("block")),
                    &["block", "detect"],
                ),
            ],
            default_config: json!({ "block_jailbreak": true, "mode": "block" }),
        },
        PluginSchema {
            name: "canary".into(),
            description: "Weighted canary upstream split".into(),
            fields: vec![
                field(
                    "upstream_id",
                    FieldType::String,
                    "Canary upstream ID",
                    true,
                    Some(json!("canary-upstream")),
                ),
                field("weight", FieldType::Number, "Weight (0-100)", false, Some(json!(10))),
                field("hash_header", FieldType::String, "Hash header", false, Some(json!("X-User-Id"))),
            ],
            default_config: json!({
                "upstream_id": "canary-upstream",
                "weight": 10,
                "hash_header": "X-User-Id"
            }),
        },
        PluginSchema {
            name: "fault-injection".into(),
            description: "Inject latency or abort responses".into(),
            fields: vec![
                field("delay_ms", FieldType::Number, "Delay (ms)", false, Some(json!(100))),
                field("delay_percentage", FieldType::Number, "Delay %", false, Some(json!(10))),
                field(
                    "abort_http_status",
                    FieldType::Number,
                    "Abort HTTP status",
                    false,
                    Some(json!(503)),
                ),
                field("abort_percentage", FieldType::Number, "Abort %", false, Some(json!(0))),
                field(
                    "abort_body",
                    FieldType::String,
                    "Abort body",
                    false,
                    Some(json!("{\"error\":\"fault injected\"}")),
                ),
            ],
            default_config: json!({
                "delay_ms": 100,
                "delay_percentage": 10,
                "abort_http_status": 503,
                "abort_percentage": 0,
                "abort_body": "{\"error\":\"fault injected\"}"
            }),
        },
        PluginSchema {
            name: "response-cache".into(),
            description: "In-process response cache".into(),
            fields: vec![
                field("ttl_seconds", FieldType::Number, "TTL (seconds)", false, Some(json!(60))),
                field(
                    "cache_methods",
                    FieldType::StringList,
                    "Cache methods",
                    false,
                    Some(json!(["GET", "HEAD"])),
                ),
                field(
                    "cache_statuses",
                    FieldType::NumberList,
                    "Cache statuses",
                    false,
                    Some(json!([200])),
                ),
                field("key_headers", FieldType::StringList, "Key headers", false, Some(json!([]))),
                field("max_entries", FieldType::Number, "Max entries", false, Some(json!(1024))),
                field(
                    "max_body_bytes",
                    FieldType::Number,
                    "Max body bytes",
                    false,
                    Some(json!(262144)),
                ),
            ],
            default_config: json!({
                "ttl_seconds": 60,
                "cache_methods": ["GET", "HEAD"],
                "cache_statuses": [200],
                "key_headers": [],
                "max_entries": 1024,
                "max_body_bytes": 262144
            }),
        },
        PluginSchema {
            name: "ext-plugin".into(),
            description: "Call an external HTTP decision service".into(),
            fields: vec![
                field(
                    "http_url",
                    FieldType::String,
                    "HTTP URL",
                    true,
                    Some(json!("http://127.0.0.1:9099/ext")),
                ),
                field("timeout_ms", FieldType::Number, "Timeout (ms)", false, Some(json!(50))),
            ],
            default_config: json!({
                "http_url": "http://127.0.0.1:9099/ext",
                "timeout_ms": 50
            }),
        },
        PluginSchema {
            name: "wasm".into(),
            description: "Run a WASM filter from the module allowlist".into(),
            fields: vec![
                field("module_path", FieldType::String, "Module path", true, Some(json!("deny.wat"))),
                field("timeout_ms", FieldType::Number, "Timeout (ms)", false, Some(json!(50))),
            ],
            default_config: json!({ "module_path": "deny.wat", "timeout_ms": 50 }),
        },
        PluginSchema {
            name: "lua".into(),
            description: "Inline or file-backed Lua request filter".into(),
            fields: vec![
                field(
                    "script",
                    FieldType::Text,
                    "Lua script",
                    false,
                    Some(json!(
                        "local key = pulsegw.get_header(\"x-api-key\")\nif not key then\n  return pulsegw.reject(401, '{\"error\":\"missing key\"}')\nend\n"
                    )),
                ),
                field("timeout_ms", FieldType::Number, "Timeout (ms)", false, Some(json!(50))),
            ],
            default_config: json!({
                "timeout_ms": 50,
                "script": "local key = pulsegw.get_header(\"x-api-key\")\nif not key then\n  return pulsegw.reject(401, '{\"error\":\"missing key\"}')\nend\n"
            }),
        },
    ]
}

/// Names of all catalog plugins (stable order).
pub fn builtin_plugin_names() -> Vec<String> {
    builtin_plugin_catalog()
        .into_iter()
        .map(|p| p.name)
        .collect()
}
