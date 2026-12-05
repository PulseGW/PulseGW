use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use http::{header, Request, StatusCode};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct JwtConfig {
    /// HS256 shared secret (required unless PEM / JWKS / OIDC discovery set).
    #[serde(default)]
    secret: String,
    /// PEM-encoded RSA public key for RS256.
    #[serde(default)]
    public_key_pem: Option<String>,
    /// JWKS URL — used for RS256 (refreshed; keys selected by `kid`).
    #[serde(default)]
    jwks_url: Option<String>,
    /// OIDC discovery document URL; resolves `jwks_uri` (and optionally checks issuer).
    #[serde(default)]
    oidc_discovery_url: Option<String>,
    /// Required JWT `iss` claim when set.
    #[serde(default)]
    issuer: Option<String>,
    /// Required JWT `aud` claim when set (string or single audience).
    #[serde(default)]
    audience: Option<String>,
    /// JWKS cache refresh interval (seconds). Default 300.
    #[serde(default = "default_jwks_refresh")]
    jwks_refresh_secs: u64,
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

fn default_jwks_refresh() -> u64 {
    300
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: Option<String>,
    exp: Option<usize>,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    aud: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct OidcDiscovery {
    issuer: Option<String>,
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
}

struct JwksCache {
    keys: HashMap<String, DecodingKey>,
    /// Fallback when token has no `kid` or kid miss after refresh.
    first: Option<DecodingKey>,
    fetched_at: Instant,
    url: String,
    refresh: Duration,
}

impl JwksCache {
    fn fetch(url: &str, refresh: Duration) -> PluginResult<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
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

        let mut keys = HashMap::new();
        let mut first = None;
        for jwk in jwks.keys {
            if jwk.kty != "RSA" || jwk.n.is_none() || jwk.e.is_none() {
                continue;
            }
            let key = DecodingKey::from_rsa_components(
                jwk.n.as_deref().unwrap(),
                jwk.e.as_deref().unwrap(),
            )
            .map_err(|e| PluginError::Config("jwt-auth".into(), format!("jwks rsa: {e}")))?;
            if first.is_none() {
                first = Some(key.clone());
            }
            let kid = jwk.kid.unwrap_or_else(|| format!("kid-{}", keys.len()));
            keys.insert(kid, key);
        }
        if first.is_none() {
            return Err(PluginError::Config(
                "jwt-auth".into(),
                "no RSA key in JWKS".into(),
            ));
        }
        Ok(Self {
            keys,
            first,
            fetched_at: Instant::now(),
            url: url.to_string(),
            refresh,
        })
    }

    fn refresh_if_stale(&mut self) -> PluginResult<()> {
        if self.fetched_at.elapsed() < self.refresh {
            return Ok(());
        }
        *self = Self::fetch(&self.url, self.refresh)?;
        Ok(())
    }

    fn key_for(&mut self, kid: Option<&str>) -> PluginResult<DecodingKey> {
        self.refresh_if_stale()?;
        if let Some(kid) = kid {
            if let Some(k) = self.keys.get(kid) {
                return Ok(k.clone());
            }
            // Unknown kid — force refresh once.
            *self = Self::fetch(&self.url, self.refresh)?;
            if let Some(k) = self.keys.get(kid) {
                return Ok(k.clone());
            }
        }
        self.first
            .clone()
            .ok_or_else(|| PluginError::Config("jwt-auth".into(), "empty JWKS cache".into()))
    }
}

enum KeySource {
    Static(DecodingKey),
    Jwks(RwLock<JwksCache>),
}

pub struct JwtAuthPlugin {
    key_source: KeySource,
    algorithm: Algorithm,
    header: String,
    prefix: String,
    issuer: Option<String>,
    audience: Option<String>,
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

        let decoding_key = match &self.key_source {
            KeySource::Static(k) => k.clone(),
            KeySource::Jwks(lock) => {
                let kid = decode_header(token).ok().and_then(|h| h.kid);
                let mut cache = lock.write().map_err(|_| {
                    PluginError::Runtime("jwt-auth".into(), "jwks lock poisoned".into())
                })?;
                match cache.key_for(kid.as_deref()) {
                    Ok(k) => k,
                    Err(e) => {
                        return Ok(PluginAction::ShortCircuit(json_response(
                            StatusCode::UNAUTHORIZED,
                            &format!(r#"{{"error":"jwks","detail":"{e}"}}"#),
                        )));
                    }
                }
            }
        };

        let mut validation = Validation::new(self.algorithm);
        validation.validate_exp = true;
        if let Some(ref iss) = self.issuer {
            validation.set_issuer(&[iss]);
        }
        if let Some(ref aud) = self.audience {
            validation.set_audience(&[aud]);
        } else {
            validation.validate_aud = false;
        }

        match decode::<Claims>(token, &decoding_key, &validation) {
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

fn resolve_jwks_url(cfg: &JwtConfig) -> PluginResult<(String, Option<String>)> {
    if let Some(url) = cfg.jwks_url.as_deref().filter(|s| !s.is_empty()) {
        return Ok((url.to_string(), cfg.issuer.clone()));
    }
    let discovery = cfg
        .oidc_discovery_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            PluginError::Config(
                "jwt-auth".into(),
                "RS256 requires public_key_pem, jwks_url, or oidc_discovery_url".into(),
            )
        })?;

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| PluginError::Config("jwt-auth".into(), e.to_string()))?;
    let body = client
        .get(discovery)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .map_err(|e| {
            PluginError::Config("jwt-auth".into(), format!("oidc discovery fetch: {e}"))
        })?;
    let doc: OidcDiscovery = serde_json::from_slice(&body).map_err(|e| {
        PluginError::Config("jwt-auth".into(), format!("oidc discovery json: {e}"))
    })?;
    let issuer = cfg.issuer.clone().or(doc.issuer);
    Ok((doc.jwks_uri, issuer))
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

        let mut issuer = cfg.issuer.clone();
        let audience = cfg.audience.clone();

        let key_source = match algorithm {
            Algorithm::HS256 => {
                if cfg.secret.is_empty() {
                    return Err(PluginError::Config(
                        "jwt-auth".into(),
                        "secret is required for HS256".into(),
                    ));
                }
                KeySource::Static(DecodingKey::from_secret(cfg.secret.as_bytes()))
            }
            Algorithm::RS256 => {
                if let Some(pem) = cfg.public_key_pem.as_deref().filter(|s| !s.is_empty()) {
                    KeySource::Static(DecodingKey::from_rsa_pem(pem.as_bytes()).map_err(|e| {
                        PluginError::Config("jwt-auth".into(), format!("public_key_pem: {e}"))
                    })?)
                } else {
                    let (jwks_url, discovered_iss) = resolve_jwks_url(&cfg)?;
                    if issuer.is_none() {
                        issuer = discovered_iss;
                    }
                    let refresh = Duration::from_secs(cfg.jwks_refresh_secs.max(30));
                    let cache = JwksCache::fetch(&jwks_url, refresh)?;
                    KeySource::Jwks(RwLock::new(cache))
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
            key_source,
            algorithm,
            header: cfg.header,
            prefix: cfg.prefix,
            issuer,
            audience,
        }))
    }
}
