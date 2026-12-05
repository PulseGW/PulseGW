use std::sync::Arc;

use async_trait::async_trait;
use http::{header, Request, StatusCode};
use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct JwtConfig {
    /// HS256 shared secret (required unless `public_key_pem` / `jwks_url` set).
    #[serde(default)]
    secret: String,
    /// PEM-encoded RSA public key for RS256.
    #[serde(default)]
    public_key_pem: Option<String>,
    /// JWKS URL — fetched once at plugin create; first RSA key used for RS256.
    #[serde(default)]
    jwks_url: Option<String>,
    /// `HS256` (default) or `RS256`.
    #[serde(default = "default_alg")]
    algorithm: String,
    #[serde(default = "default_header")]
    header: String,
    #[serde(default = "default_prefix")]
    prefix: String,
}

fn default_alg() -> String {
    "HS256".into()
}

fn default_header() -> String {
    "Authorization".into()
}

fn default_prefix() -> String {
    "Bearer ".into()
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: Option<String>,
    exp: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
}

pub struct JwtAuthPlugin {
    decoding_key: DecodingKey,
    algorithm: Algorithm,
    header: String,
    prefix: String,
}

#[async_trait]
impl Plugin for JwtAuthPlugin {
    fn name(&self) -> &str {
        "jwt-auth"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let raw = req
            .headers()
            .get(&self.header)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        let token = if raw.starts_with(&self.prefix) {
            &raw[self.prefix.len()..]
        } else {
            raw
        };

        if token.is_empty() {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"missing jwt"}"#,
            )));
        }

        let mut validation = Validation::new(self.algorithm);
        validation.validate_exp = true;

        match decode::<Claims>(token, &self.decoding_key, &validation) {
            Ok(data) => {
                if let Some(sub) = data.claims.sub {
                    ctx.set_ext("jwt.sub", sub);
                }
                let _ = header::AUTHORIZATION;
                Ok(PluginAction::Continue)
            }
            Err(e) => Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                &format!(r#"{{"error":"invalid jwt","detail":"{e}"}}"#),
            ))),
        }
    }
}

fn fetch_jwks(url: &str) -> PluginResult<DecodingKey> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| PluginError::Config("jwt-auth".into(), e.to_string()))?;
    let body = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .map_err(|e| PluginError::Config("jwt-auth".into(), format!("jwks fetch: {e}")))?;
    let jwks: Jwks = serde_json::from_slice(&body)
        .map_err(|e| PluginError::Config("jwt-auth".into(), format!("jwks json: {e}")))?;
    let jwk = jwks
        .keys
        .iter()
        .find(|k| k.kty == "RSA" && k.n.is_some() && k.e.is_some())
        .ok_or_else(|| PluginError::Config("jwt-auth".into(), "no RSA key in JWKS".into()))?;
    DecodingKey::from_rsa_components(jwk.n.as_deref().unwrap(), jwk.e.as_deref().unwrap())
        .map_err(|e| PluginError::Config("jwt-auth".into(), format!("jwks rsa: {e}")))
}

pub struct JwtAuthFactory;

impl PluginFactory for JwtAuthFactory {
    fn name(&self) -> &'static str {
        "jwt-auth"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: JwtConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("jwt-auth".into(), e.to_string())
        })?;

        let algorithm = match cfg.algorithm.to_ascii_uppercase().as_str() {
            "RS256" => Algorithm::RS256,
            "HS256" | "" => Algorithm::HS256,
            other => {
                return Err(PluginError::Config(
                    "jwt-auth".into(),
                    format!("unsupported algorithm: {other}"),
                ));
            }
        };

        let decoding_key = match algorithm {
            Algorithm::HS256 => {
                if cfg.secret.is_empty() {
                    return Err(PluginError::Config(
                        "jwt-auth".into(),
                        "secret is required for HS256".into(),
                    ));
                }
                DecodingKey::from_secret(cfg.secret.as_bytes())
            }
            Algorithm::RS256 => {
                if let Some(pem) = cfg.public_key_pem.as_deref().filter(|s| !s.is_empty()) {
                    DecodingKey::from_rsa_pem(pem.as_bytes()).map_err(|e| {
                        PluginError::Config("jwt-auth".into(), format!("public_key_pem: {e}"))
                    })?
                } else if let Some(url) = cfg.jwks_url.as_deref().filter(|s| !s.is_empty()) {
                    fetch_jwks(url)?
                } else {
                    return Err(PluginError::Config(
                        "jwt-auth".into(),
                        "RS256 requires public_key_pem or jwks_url".into(),
                    ));
                }
            }
            _ => {
                return Err(PluginError::Config(
                    "jwt-auth".into(),
                    "unsupported algorithm".into(),
                ));
            }
        };

        Ok(Arc::new(JwtAuthPlugin {
            decoding_key,
            algorithm,
            header: cfg.header,
            prefix: cfg.prefix,
        }))
    }
}
