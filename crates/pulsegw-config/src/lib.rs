//! Configuration loading (YAML/JSON) and validation for PulseGW.

mod secrets;

pub use secrets::{
    redact_consumer, redact_gateway_config, redact_json_value, redact_route, SecretBinding,
    SecretBindingView, SecretError, SecretRef, SecretRegistry, SecretResult,
};

use std::fs;
use std::path::Path;

use pulsegw_core::{is_insecure_admin_token, CoreError, GatewayConfig, RoutingTable};
use thiserror::Error;
use tracing::info;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse YAML: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("failed to parse JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("unsupported config extension for {0} (use .yaml/.yml/.json)")]
    UnsupportedExtension(String),
}

pub type ConfigResult<T> = Result<T, ConfigError>;

/// Load gateway config from a YAML or JSON file.
pub fn load_from_file(path: impl AsRef<Path>) -> ConfigResult<GatewayConfig> {
    let path = path.as_ref();
    let path_str = path.display().to_string();
    let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path_str.clone(),
        source,
    })?;

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let config = match ext.as_str() {
        "yaml" | "yml" => serde_yaml::from_str(&raw)?,
        "json" => serde_json::from_str(&raw)?,
        _ => return Err(ConfigError::UnsupportedExtension(path_str)),
    };

    validate(&config)?;
    info!(path = %path.display(), "loaded gateway configuration");
    Ok(config)
}

/// Parse YAML string (useful for tests).
pub fn load_from_yaml(yaml: &str) -> ConfigResult<GatewayConfig> {
    let config: GatewayConfig = serde_yaml::from_str(yaml)?;
    validate(&config)?;
    Ok(config)
}

/// Parse JSON string.
pub fn load_from_json(json: &str) -> ConfigResult<GatewayConfig> {
    let config: GatewayConfig = serde_json::from_str(json)?;
    validate(&config)?;
    Ok(config)
}

/// Reject empty / well-known insecure admin tokens.
/// Secret refs (`env:…`, `file:…`, `secret://…`) are allowed at load time and
/// must resolve to a concrete secret before the process serves traffic.
pub fn validate_admin_token(token: &str) -> ConfigResult<()> {
    let token = token.trim();
    if SecretRef::looks_like_ref(token) {
        return Ok(());
    }
    if token.is_empty() {
        return Err(ConfigError::Core(CoreError::Validation(
            "admin.token must not be empty; set admin.token or PULSEGW_ADMIN_TOKEN".into(),
        )));
    }
    if is_insecure_admin_token(token) {
        return Err(ConfigError::Core(CoreError::Validation(
            "admin.token uses a well-known insecure value; set a unique secret via admin.token or PULSEGW_ADMIN_TOKEN".into(),
        )));
    }
    Ok(())
}

/// Validate semantic constraints and that a RoutingTable can be built.
pub fn validate(config: &GatewayConfig) -> ConfigResult<()> {
    if config.listeners.is_empty() {
        return Err(ConfigError::Core(CoreError::Validation(
            "at least one listener is required".into(),
        )));
    }
    validate_admin_token(&config.admin.token)?;
    for listener in &config.listeners {
        if listener.protocol == pulsegw_core::ListenerProtocol::Tcp {
            let Some(ref upstream_id) = listener.upstream_id else {
                return Err(ConfigError::Core(CoreError::Validation(format!(
                    "tcp listener {} requires upstream_id",
                    listener.address
                ))));
            };
            if !config.upstreams.iter().any(|u| u.id == *upstream_id) {
                return Err(ConfigError::Core(CoreError::Validation(format!(
                    "tcp listener {} upstream_id `{upstream_id}` not found",
                    listener.address
                ))));
            }
            if listener.tls.is_some() {
                return Err(ConfigError::Core(CoreError::Validation(format!(
                    "tcp listener {} does not support tls yet",
                    listener.address
                ))));
            }
        }
    }
    // Building the table exercises orphan/duplicate checks.
    let _ = RoutingTable::build(config)?;
    Ok(())
}

/// Build a routing table from a validated config.
pub fn build_table(config: &GatewayConfig) -> ConfigResult<RoutingTable> {
    Ok(RoutingTable::build(config)?)
}

/// Atomically write gateway config as YAML (temp sibling → rename).
pub fn save_to_file(path: impl AsRef<Path>, config: &GatewayConfig) -> ConfigResult<()> {
    let path = path.as_ref();
    let path_str = path.display().to_string();
    let yaml = serde_yaml::to_string(config)?;
    let tmp_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("gateway.yaml")
        ));
    fs::write(&tmp_path, yaml.as_bytes()).map_err(|source| ConfigError::Io {
        path: tmp_path.display().to_string(),
        source,
    })?;
    fs::rename(&tmp_path, path).map_err(|source| ConfigError::Io {
        path: path_str,
        source,
    })?;
    info!(path = %path.display(), "persisted gateway configuration");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
listeners:
  - address: "0.0.0.0:8080"
admin:
  address: "127.0.0.1:9180"
  token: "test-token"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: 9000
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET, POST]
    upstream_id: echo
"#;

    #[test]
    fn loads_yaml() {
        let cfg = load_from_yaml(SAMPLE).unwrap();
        assert_eq!(cfg.routes.len(), 1);
        assert_eq!(cfg.upstreams[0].id, "echo");
    }

    #[test]
    fn rejects_orphan() {
        let bad = SAMPLE.replace("upstream_id: echo", "upstream_id: missing");
        assert!(load_from_yaml(&bad).is_err());
    }

    #[test]
    fn rejects_empty_admin_token() {
        let bad = SAMPLE.replace("token: \"test-token\"", "token: \"\"");
        assert!(load_from_yaml(&bad).is_err());
    }

    #[test]
    fn rejects_insecure_admin_token() {
        let bad = SAMPLE.replace("token: \"test-token\"", "token: \"pulsegw-dev-token\"");
        assert!(load_from_yaml(&bad).is_err());
    }

    #[test]
    fn allows_admin_token_secret_ref() {
        let ok = SAMPLE.replace("token: \"test-token\"", "token: \"env:PULSEGW_ADMIN_TOKEN\"");
        assert!(load_from_yaml(&ok).is_ok());
    }
}
