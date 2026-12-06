use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use pulsegw_core::{AdminOidcConfig, AdminRbacConfig, AdminRole};
use serde::Deserialize;

use crate::principal::{AdminAuthKind, AdminPrincipal};
use crate::rbac::required_role;
use crate::router::AdminAppState;

struct JwksCache {
    keys: HashMap<String, DecodingKey>,
    first: Option<DecodingKey>,
    fetched_at: Instant,
    jwks_uri: String,
    issuer: Option<String>,
}

impl JwksCache {
    fn fetch(oidc: &AdminOidcConfig) -> Result<Self, String> {
        pulsegw_core::assert_safe_oidc_url(&oidc.discovery_url, "admin.oidc.discovery_url")?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let disc: OidcDiscovery = client
            .get(&oidc.discovery_url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|e| format!("oidc discovery: {e}"))?;
        pulsegw_core::assert_safe_oidc_url(&disc.jwks_uri, "admin.oidc jwks_uri")?;
        let mut cache = Self {
            keys: HashMap::new(),
            first: None,
            fetched_at: Instant::now(),
            jwks_uri: disc.jwks_uri.clone(),
            issuer: oidc.issuer.clone().or(disc.issuer),
        };
        cache.load_jwks(&client)?;
        Ok(cache)
    }

    fn load_jwks(&mut self, client: &reqwest::blocking::Client) -> Result<(), String> {
        let body = client
            .get(&self.jwks_uri)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.bytes())
            .map_err(|e| format!("jwks: {e}"))?;
        let jwks: Jwks = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        self.keys.clear();
        self.first = None;
        for jwk in &jwks.keys {
            let Some(key) = jwk_key(jwk)? else {
                continue;
            };
            if self.first.is_none() {
                self.first = Some(key.clone());
            }
            let kid = jwk
                .kid
                .clone()
                .unwrap_or_else(|| format!("kid-{}", self.keys.len()));
            self.keys.insert(kid, key);
        }
        if self.first.is_none() {
            return Err("no RSA/EC keys in JWKS".into());
        }
        self.fetched_at = Instant::now();
        Ok(())
    }

    fn key_for(&mut self, kid: Option<&str>, oidc: &AdminOidcConfig) -> Result<DecodingKey, String> {
        if self.fetched_at.elapsed() >= Duration::from_secs(300) {
            *self = Self::fetch(oidc)?;
        }
        if let Some(kid) = kid {
            if let Some(k) = self.keys.get(kid) {
                return Ok(k.clone());
            }
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| e.to_string())?;
            self.load_jwks(&client)?;
            if let Some(k) = self.keys.get(kid) {
                return Ok(k.clone());
            }
        }
        self.first
            .clone()
            .ok_or_else(|| "empty JWKS".into())
    }
}

fn jwk_key(jwk: &Jwk) -> Result<Option<DecodingKey>, String> {
    match jwk.kty.as_str() {
        "RSA" if jwk.n.is_some() && jwk.e.is_some() => DecodingKey::from_rsa_components(
            jwk.n.as_deref().unwrap(),
            jwk.e.as_deref().unwrap(),
        )
        .map(Some)
        .map_err(|e| e.to_string()),
        "EC" if jwk.x.is_some() && jwk.y.is_some() => {
            if jwk.crv.as_deref().unwrap_or("P-256") != "P-256" {
                return Ok(None);
            }
            DecodingKey::from_ec_components(jwk.x.as_deref().unwrap(), jwk.y.as_deref().unwrap())
                .map(Some)
                .map_err(|e| e.to_string())
        }
        _ => Ok(None),
    }
}

#[derive(Deserialize)]
struct OidcDiscovery {
    jwks_uri: String,
    issuer: Option<String>,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

struct OidcIdentity {
    subject: String,
    claim_values: Vec<String>,
}

fn oidc_cache() -> &'static Mutex<Option<JwksCache>> {
    static CACHE: OnceLock<Mutex<Option<JwksCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn claim_values(claims: &serde_json::Value, claim: &str) -> Vec<String> {
    match claims.get(claim) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn validate_oidc_bearer(
    token: &str,
    oidc: &AdminOidcConfig,
    rbac: Option<&AdminRbacConfig>,
) -> Result<OidcIdentity, String> {
    let header = decode_header(token).map_err(|e| e.to_string())?;
    let alg = match header.alg {
        Algorithm::RS256 | Algorithm::ES256 => header.alg,
        _ => return Err("unsupported alg".into()),
    };

    let mut guard = oidc_cache()
        .lock()
        .map_err(|_| "lock poisoned".to_string())?;
    if guard.is_none() {
        *guard = Some(JwksCache::fetch(oidc)?);
    }
    let cache = guard.as_mut().unwrap();
    let key = cache.key_for(header.kid.as_deref(), oidc)?;
    let issuer = cache.issuer.clone();

    let mut validation = Validation::new(alg);
    validation.algorithms = vec![Algorithm::RS256, Algorithm::ES256];
    validation.validate_exp = true;
    if let Some(iss) = oidc.issuer.as_ref().or(issuer.as_ref()) {
        validation.set_issuer(&[iss.as_str()]);
    }
    // Default aud expectation to client_id so tokens for other apps are rejected.
    let aud = oidc
        .audience
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(oidc.client_id.as_str());
    validation.set_audience(&[aud]);

    let data = decode::<serde_json::Value>(token, &key, &validation).map_err(|e| e.to_string())?;
    let subject = data
        .claims
        .get("sub")
        .and_then(|v| v.as_str())
        .unwrap_or("oidc")
        .to_owned();
    let claim_name = rbac.map(|r| r.claim.as_str()).unwrap_or("groups");
    let claim_values = claim_values(&data.claims, claim_name);
    Ok(OidcIdentity {
        subject,
        claim_values,
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn resolve_oidc_role(rbac: Option<&AdminRbacConfig>, claim_values: &[String]) -> AdminRole {
    match rbac {
        // Backward compatible: no rbac block → full access for authenticated OIDC users.
        None => AdminRole::Superadmin,
        Some(cfg) => cfg.resolve(claim_values),
    }
}

pub async fn require_bearer(
    axum::extract::State(state): axum::extract::State<AdminAppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if req.method() == axum::http::Method::OPTIONS
        || path == "/admin/health"
        || path == "/admin/auth/methods"
        || path == "/admin/auth/saml/login"
        || path == "/admin/auth/saml/acs"
        || path == "/admin/auth/saml/acs/test"
        || path == "/admin/auth/saml/exchange"
        || path.starts_with("/scim/")
    {
        return next.run(req).await;
    }

    let auth = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let bearer = auth.strip_prefix("Bearer ").unwrap_or("");
    if bearer.is_empty() {
        return unauthorized();
    }

    let admin = state.app.admin_config.load();
    let mut principal = if constant_time_eq(bearer.as_bytes(), admin.token.as_bytes()) {
        AdminPrincipal::break_glass_token()
    } else if admin.saml.is_some() {
        if let Ok(p) = crate::saml::validate_session_token(&admin.token, bearer) {
            p
        } else if let Some(ref oidc) = admin.oidc {
            let oidc = oidc.clone();
            let rbac = admin.rbac.clone();
            let token = bearer.to_string();
            let identity = tokio::task::spawn_blocking(move || {
                validate_oidc_bearer(&token, &oidc, rbac.as_ref())
            })
            .await
            .ok()
            .and_then(|r| r.ok());
            match identity {
                Some(id) => AdminPrincipal {
                    subject: id.subject,
                    role: resolve_oidc_role(admin.rbac.as_ref(), &id.claim_values),
                    auth: AdminAuthKind::Oidc,
                    tenants: Vec::new(),
                },
                None => return unauthorized(),
            }
        } else {
            return unauthorized();
        }
    } else if let Some(ref oidc) = admin.oidc {
        let oidc = oidc.clone();
        let rbac = admin.rbac.clone();
        let token = bearer.to_string();
        let identity =
            tokio::task::spawn_blocking(move || validate_oidc_bearer(&token, &oidc, rbac.as_ref()))
                .await
                .ok()
                .and_then(|r| r.ok());
        match identity {
            Some(id) => AdminPrincipal {
                subject: id.subject,
                role: resolve_oidc_role(admin.rbac.as_ref(), &id.claim_values),
                auth: AdminAuthKind::Oidc,
                tenants: Vec::new(),
            },
            None => return unauthorized(),
        }
    } else {
        return unauthorized();
    };

    let tenants = state.app.tenants.load();
    crate::tenancy::populate_principal_tenants(&mut principal, tenants.as_ref());

    let needed = required_role(req.method(), path);
    if !principal.allows(needed) {
        crate::audit::audit_denied(
            &principal,
            &state.audit,
            &format!("{} {}", req.method(), path),
            "admin",
            path,
        );
        return forbidden(needed);
    }

    req.extensions_mut().insert(principal);
    next.run(req).await
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({"error":"unauthorized"})),
    )
        .into_response()
}

fn forbidden(required: AdminRole) -> Response {
    let mut res = (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({
            "error": "forbidden",
            "required_role": required.as_str(),
        })),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(required.as_str()) {
        res.headers_mut()
            .insert("x-pulsegw-required-role", value);
    }
    res
}

/// Public auth capability document for Admin UI.
pub async fn auth_methods(
    axum::extract::State(state): axum::extract::State<AdminAppState>,
) -> axum::Json<serde_json::Value> {
    let admin = state.app.admin_config.load();
    let oidc = admin.oidc.as_ref().map(|o| {
        serde_json::json!({
            "discovery_url": o.discovery_url,
            "client_id": o.client_id,
            "scopes": o.scopes,
            "audience": o.audience,
        })
    });
    let saml = admin.saml.as_ref().map(|s| {
        serde_json::json!({
            "entity_id": s.entity_id,
            "acs_url": s.acs_url,
            "idp_sso_url": s.idp_sso_url,
            "login_path": "/admin/auth/saml/login",
            "allow_test_assertion": s.allow_test_assertion,
        })
    });
    let scim = admin.scim.as_ref().map(|s| {
        serde_json::json!({
            "base_path": s.base_path,
        })
    });
    axum::Json(serde_json::json!({
        "token": true,
        "oidc": oidc,
        "saml": saml,
        "scim": scim,
        "rbac": admin.rbac.is_some(),
    }))
}

/// Current caller identity (`GET /admin/me`).
pub async fn me(
    axum::extract::Extension(principal): axum::extract::Extension<AdminPrincipal>,
) -> axum::Json<AdminPrincipal> {
    axum::Json(principal)
}
