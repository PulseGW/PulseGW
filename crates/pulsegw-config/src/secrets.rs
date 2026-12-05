//! Secret references for config values (`env:`, `file:`, `secret://…`).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::RwLock;

use pulsegw_core::{Consumer, GatewayConfig, Route};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

const REDACTED: &str = "***";

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("invalid secret ref `{0}`")]
    InvalidRef(String),
    #[error("env var `{0}` is not set")]
    MissingEnv(String),
    #[error("failed to read secret file {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("secret binding `{0}` is not registered")]
    MissingBinding(String),
    #[error("vault secret error: {0}")]
    Vault(String),
    #[error("unsupported secret scheme `{0}`")]
    UnsupportedScheme(String),
}

pub type SecretResult<T> = Result<T, SecretError>;

/// Parsed secret reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretRef {
    /// `env:VAR_NAME`
    Env(String),
    /// `file:/absolute/or/relative/path`
    File(PathBuf),
    /// Named binding registered via Admin (`secret://binding/name`)
    Binding(String),
    /// Vault KV v2: `secret://vault/path/to/secret#key`
    Vault { path: String, key: String },
}

impl SecretRef {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if let Some(name) = raw.strip_prefix("env:") {
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            return Some(Self::Env(name.to_owned()));
        }
        if let Some(path) = raw.strip_prefix("file:") {
            let path = path.trim();
            if path.is_empty() {
                return None;
            }
            return Some(Self::File(PathBuf::from(path)));
        }
        if let Some(rest) = raw.strip_prefix("secret://") {
            if let Some(name) = rest.strip_prefix("binding/") {
                let name = name.trim();
                if name.is_empty() || name.contains('/') {
                    return None;
                }
                return Some(Self::Binding(name.to_owned()));
            }
            if let Some(rest) = rest.strip_prefix("vault/") {
                let (path, key) = match rest.rsplit_once('#') {
                    Some((p, k)) => (p.trim(), k.trim()),
                    None => (rest.trim(), "value"),
                };
                if path.is_empty() || key.is_empty() {
                    return None;
                }
                return Some(Self::Vault {
                    path: path.to_owned(),
                    key: key.to_owned(),
                });
            }
        }
        None
    }

    pub fn looks_like_ref(raw: &str) -> bool {
        let t = raw.trim();
        t.starts_with("env:") || t.starts_with("file:") || t.starts_with("secret://")
    }

    pub fn display(&self) -> String {
        match self {
            Self::Env(n) => format!("env:{n}"),
            Self::File(p) => format!("file:{}", p.display()),
            Self::Binding(n) => format!("secret://binding/{n}"),
            Self::Vault { path, key } => format!("secret://vault/{path}#{key}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecretBinding {
    pub name: String,
    /// Underlying ref (`env:…`, `file:…`, `secret://vault/…`).
    pub r#ref: String,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SecretBindingView {
    pub name: String,
    pub r#ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub resolved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Process-local binding registry + optional Vault settings.
#[derive(Default)]
pub struct SecretRegistry {
    bindings: RwLock<BTreeMap<String, SecretBinding>>,
}

impl SecretRegistry {
    pub fn list(&self) -> Vec<SecretBinding> {
        self.bindings
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn upsert(&self, binding: SecretBinding) -> SecretResult<()> {
        if binding.name.trim().is_empty() {
            return Err(SecretError::InvalidRef("empty binding name".into()));
        }
        if SecretRef::parse(&binding.r#ref).is_none() {
            return Err(SecretError::InvalidRef(binding.r#ref.clone()));
        }
        if matches!(SecretRef::parse(&binding.r#ref), Some(SecretRef::Binding(_))) {
            return Err(SecretError::InvalidRef(
                "bindings cannot point at other bindings".into(),
            ));
        }
        if let Ok(mut guard) = self.bindings.write() {
            guard.insert(binding.name.clone(), binding);
        }
        Ok(())
    }

    pub fn remove(&self, name: &str) -> bool {
        self.bindings
            .write()
            .map(|mut g| g.remove(name).is_some())
            .unwrap_or(false)
    }

    pub fn get(&self, name: &str) -> Option<SecretBinding> {
        self.bindings
            .read()
            .ok()
            .and_then(|g| g.get(name).cloned())
    }

    pub fn resolve_ref(&self, secret_ref: &SecretRef) -> SecretResult<String> {
        match secret_ref {
            SecretRef::Env(name) => std::env::var(name).map_err(|_| SecretError::MissingEnv(name.clone())),
            SecretRef::File(path) => {
                let raw = fs::read_to_string(path).map_err(|source| SecretError::Io {
                    path: path.display().to_string(),
                    source,
                })?;
                Ok(raw.trim_end_matches(['\r', '\n']).to_owned())
            }
            SecretRef::Binding(name) => {
                let binding = self
                    .get(name)
                    .ok_or_else(|| SecretError::MissingBinding(name.clone()))?;
                let inner = SecretRef::parse(&binding.r#ref)
                    .ok_or_else(|| SecretError::InvalidRef(binding.r#ref.clone()))?;
                self.resolve_ref(&inner)
            }
            SecretRef::Vault { path, key } => resolve_vault_kv(path, key),
        }
    }

    pub fn resolve_raw(&self, raw: &str) -> SecretResult<Option<String>> {
        match SecretRef::parse(raw) {
            Some(r) => Ok(Some(self.resolve_ref(&r)?)),
            None => Ok(None),
        }
    }

    /// Resolve all secret refs inside a gateway config (JSON walk).
    pub fn resolve_config(&self, cfg: &GatewayConfig) -> SecretResult<GatewayConfig> {
        let mut value = serde_json::to_value(cfg).map_err(|e| {
            SecretError::InvalidRef(format!("serialize config: {e}"))
        })?;
        resolve_json_value(self, &mut value)?;
        serde_json::from_value(value).map_err(|e| {
            SecretError::InvalidRef(format!("deserialize resolved config: {e}"))
        })
    }

    pub fn view_binding(&self, binding: &SecretBinding) -> SecretBindingView {
        let (resolved, last_error) = match SecretRef::parse(&binding.r#ref)
            .ok_or_else(|| SecretError::InvalidRef(binding.r#ref.clone()))
            .and_then(|r| self.resolve_ref(&r))
        {
            Ok(_) => (true, None),
            Err(e) => (false, Some(e.to_string())),
        };
        SecretBindingView {
            name: binding.name.clone(),
            r#ref: binding.r#ref.clone(),
            tenant: binding.tenant.clone(),
            description: binding.description.clone(),
            resolved,
            last_error,
        }
    }
}

fn resolve_vault_kv(path: &str, key: &str) -> SecretResult<String> {
    let addr = std::env::var("VAULT_ADDR").map_err(|_| {
        SecretError::Vault("VAULT_ADDR is not set".into())
    })?;
    let token = std::env::var("VAULT_TOKEN").map_err(|_| {
        SecretError::Vault("VAULT_TOKEN is not set".into())
    })?;
    // KV v2 data path: /v1/<mount>/data/<path> — default mount `secret`.
    let (mount, rest) = match path.split_once('/') {
        Some((m, r)) => (m, r),
        None => ("secret", path),
    };
    let url = format!(
        "{}/v1/{mount}/data/{rest}",
        addr.trim_end_matches('/')
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| SecretError::Vault(e.to_string()))?;
    let resp = client
        .get(&url)
        .header("X-Vault-Token", token)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| SecretError::Vault(e.to_string()))?;
    let body: serde_json::Value = resp.json().map_err(|e| SecretError::Vault(e.to_string()))?;
    body.pointer(&format!("/data/data/{key}"))
        .or_else(|| body.pointer(&format!("/data/{key}")))
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| SecretError::Vault(format!("key `{key}` not found in vault path `{path}`")))
}

fn resolve_json_value(registry: &SecretRegistry, value: &mut serde_json::Value) -> SecretResult<()> {
    match value {
        serde_json::Value::String(s) => {
            if let Some(resolved) = registry.resolve_raw(s)? {
                debug!(original = %s, "resolved secret ref");
                *s = resolved;
            }
            Ok(())
        }
        serde_json::Value::Array(items) => {
            for item in items {
                resolve_json_value(registry, item)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for (_k, v) in map.iter_mut() {
                resolve_json_value(registry, v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_sensitive_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "token"
            | "api_key"
            | "secret"
            | "client_secret"
            | "session_secret"
            | "password"
            | "private_key"
            | "client_key"
            | "client_key_file"
            | "keys"
            | "keys_from"
    )
}

/// Redact sensitive string fields for Admin GET responses.
pub fn redact_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        serde_json::Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                if let Some(v) = map.get_mut(&key) {
                    if is_sensitive_key(&key) {
                        match v {
                            serde_json::Value::String(s) => {
                                // Keep secret refs visible; redact only concrete values.
                                if !s.is_empty() && !SecretRef::looks_like_ref(s) {
                                    *s = REDACTED.into();
                                }
                            }
                            serde_json::Value::Array(items) => {
                                for item in items {
                                    if let serde_json::Value::String(s) = item {
                                        if !s.is_empty() && !SecretRef::looks_like_ref(s) {
                                            *s = REDACTED.into();
                                        }
                                    } else {
                                        redact_json_value(item);
                                    }
                                }
                            }
                            other => redact_json_value(other),
                        }
                    } else {
                        redact_json_value(v);
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn redact_gateway_config(cfg: &GatewayConfig) -> GatewayConfig {
    let mut value = serde_json::to_value(cfg).unwrap_or(serde_json::Value::Null);
    redact_json_value(&mut value);
    serde_json::from_value(value).unwrap_or_else(|_| cfg.clone())
}

pub fn redact_consumer(consumer: &Consumer) -> Consumer {
    let mut c = consumer.clone();
    if !c.api_key.is_empty() {
        c.api_key = REDACTED.into();
    }
    for key in &mut c.keys {
        if !key.key_hash.is_empty() {
            key.key_hash = REDACTED.into();
        }
    }
    c
}

pub fn redact_route(route: &Route) -> Route {
    let mut value = serde_json::to_value(route).unwrap_or(serde_json::Value::Null);
    redact_json_value(&mut value);
    serde_json::from_value(value).unwrap_or_else(|_| route.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_refs() {
        assert_eq!(
            SecretRef::parse("env:FOO"),
            Some(SecretRef::Env("FOO".into()))
        );
        assert_eq!(
            SecretRef::parse("file:/tmp/x"),
            Some(SecretRef::File(PathBuf::from("/tmp/x")))
        );
        assert_eq!(
            SecretRef::parse("secret://binding/openai"),
            Some(SecretRef::Binding("openai".into()))
        );
        assert_eq!(
            SecretRef::parse("secret://vault/secret/ai#api_key"),
            Some(SecretRef::Vault {
                path: "secret/ai".into(),
                key: "api_key".into(),
            })
        );
        assert!(SecretRef::parse("plaintext").is_none());
    }

    #[test]
    fn resolves_env_and_file() {
        let reg = SecretRegistry::default();
        unsafe { std::env::set_var("PULSEGW_TEST_SECRET", "s3cr3t") };
        assert_eq!(
            reg.resolve_ref(&SecretRef::Env("PULSEGW_TEST_SECRET".into()))
                .unwrap(),
            "s3cr3t"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key.txt");
        let mut f = fs::File::create(&path).unwrap();
        writeln!(f, "from-file").unwrap();
        assert_eq!(
            reg.resolve_ref(&SecretRef::File(path)).unwrap(),
            "from-file"
        );
        unsafe { std::env::remove_var("PULSEGW_TEST_SECRET") };
    }

    #[test]
    fn binding_and_redaction() {
        let reg = SecretRegistry::default();
        unsafe { std::env::set_var("PULSEGW_BIND_SECRET", "bound-value") };
        reg.upsert(SecretBinding {
            name: "demo".into(),
            r#ref: "env:PULSEGW_BIND_SECRET".into(),
            tenant: None,
            description: Some("demo".into()),
        })
        .unwrap();
        assert_eq!(
            reg.resolve_ref(&SecretRef::Binding("demo".into())).unwrap(),
            "bound-value"
        );

        let mut v = serde_json::json!({
            "api_key": "hunter2",
            "name": "alice",
            "config": { "secret": "x", "header": "X-API-Key" }
        });
        redact_json_value(&mut v);
        assert_eq!(v["api_key"], REDACTED);
        assert_eq!(v["config"]["secret"], REDACTED);
        assert_eq!(v["name"], "alice");
        unsafe { std::env::remove_var("PULSEGW_BIND_SECRET") };
    }
}
