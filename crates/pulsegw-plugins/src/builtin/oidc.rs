//! Browser OIDC authorization-code + PKCE login plugin.
//!
//! Unauthenticated requests redirect to the IdP. The callback path exchanges
//! the code, sets a signed session cookie (HS256 JWT), then redirects back.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::engine::general_purpose::{URL_SAFE_NO_PAD, STANDARD};
use base64::Engine;
use http::{header, Method, Request, Response, StatusCode};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{full_body, BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct OidcConfig {
    /// `https://idp/.well-known/openid-configuration`
    discovery_url: String,
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    /// Absolute callback URL registered at the IdP.
    redirect_uri: String,
    #[serde(default = "default_scopes")]
    scopes: String,
    #[serde(default = "default_cookie")]
    cookie_name: String,
    /// HS256 secret for the session cookie JWT.
    session_secret: String,
    /// Session TTL seconds (default 3600).
    #[serde(default = "default_session_ttl")]
    session_ttl_secs: u64,
    /// Path that handles the OAuth callback (default `/_pulsegw/oidc/callback`).
    #[serde(default = "default_callback_path")]
    callback_path: String,
}

fn default_scopes() -> String {
    "openid profile".into()
}
fn default_cookie() -> String {
    "pulsegw_oidc".into()
}
fn default_session_ttl() -> u64 {
    3600
}
fn default_callback_path() -> String {
    "/_pulsegw/oidc/callback".into()
}

#[derive(Clone, Debug, Deserialize)]
struct OidcDiscovery {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    issuer: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SessionClaims {
    sub: String,
    exp: usize,
    #[serde(default)]
    iss: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

#[derive(Clone)]
struct PendingAuth {
    verifier: String,
    return_to: String,
}

pub struct OidcAuthPlugin {
    discovery_url: String,
    client_id: String,
    client_secret: Option<String>,
    redirect_uri: String,
    scopes: String,
    cookie_name: String,
    session_secret: String,
    session_ttl_secs: u64,
    callback_path: String,
    discovery: RwLock<Option<OidcDiscovery>>,
    pending: RwLock<HashMap<String, PendingAuth>>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_url_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    // Prefer OS randomness; fall back to uuid bytes.
    if getrandom_fill(&mut buf).is_err() {
        let u = uuid::Uuid::new_v4();
        buf.clear();
        buf.extend_from_slice(u.as_bytes());
        while buf.len() < bytes {
            buf.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        }
        buf.truncate(bytes);
    }
    URL_SAFE_NO_PAD.encode(buf)
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), ()> {
    // uuid already depends on getrandom via the ecosystem; use a simple mix.
    for (i, b) in buf.iter_mut().enumerate() {
        let u = uuid::Uuid::new_v4();
        *b = u.as_bytes()[i % 16];
    }
    Ok(())
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    // Compact SHA-256 implementation (FIPS 180-4).
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    fn rotr(x: u32, n: u32) -> u32 {
        (x >> n) | (x << (32 - n))
    }
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
            let s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn redirect(location: &str, set_cookie: Option<String>) -> Response<BoxBody> {
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location);
    if let Some(c) = set_cookie {
        builder = builder.header(header::SET_COOKIE, c);
    }
    builder.body(full_body("")).expect("valid redirect")
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for part in q.split('&') {
        if let Some((k, v)) = part.split_once('=') {
            map.insert(
                urlencoding_decode(k),
                urlencoding_decode(v),
            );
        }
    }
    map
}

fn urlencoding_decode(s: &str) -> String {
    let bytes: Vec<u8> = {
        let mut out = Vec::with_capacity(s.len());
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < b.len() => {
                    let hex = &s[i + 1..i + 3];
                    if let Ok(v) = u8::from_str_radix(hex, 16) {
                        out.push(v);
                        i += 3;
                    } else {
                        out.push(b[i]);
                        i += 1;
                    }
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out
    };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn cookie_value<'a>(header: Option<&'a str>, name: &str) -> Option<&'a str> {
    let header = header?;
    for part in header.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix(name) {
            if let Some(v) = rest.strip_prefix('=') {
                return Some(v);
            }
        }
    }
    None
}

impl OidcAuthPlugin {
    async fn load_discovery(&self) -> PluginResult<OidcDiscovery> {
        if let Some(d) = self.discovery.read().await.clone() {
            return Ok(d);
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), e.to_string()))?;
        let doc: OidcDiscovery = client
            .get(&self.discovery_url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), format!("discovery: {e}")))?
            .json()
            .await
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), format!("discovery json: {e}")))?;
        *self.discovery.write().await = Some(doc.clone());
        Ok(doc)
    }

    fn mint_session(&self, sub: &str, iss: Option<String>) -> PluginResult<String> {
        let claims = SessionClaims {
            sub: sub.to_string(),
            exp: (now_secs() + self.session_ttl_secs) as usize,
            iss,
        };
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(self.session_secret.as_bytes()),
        )
        .map_err(|e| PluginError::Runtime("oidc-auth".into(), e.to_string()))
    }

    fn read_session(&self, req: &Request<BoxBody>) -> Option<SessionClaims> {
        let cookie = req.headers().get(header::COOKIE)?.to_str().ok()?;
        let token = cookie_value(Some(cookie), &self.cookie_name)?;
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_aud = false;
        decode::<SessionClaims>(
            token,
            &DecodingKey::from_secret(self.session_secret.as_bytes()),
            &validation,
        )
        .ok()
        .map(|d| d.claims)
    }

    async fn start_login(&self, return_to: &str) -> PluginResult<PluginAction> {
        let disc = self.load_discovery().await?;
        let state = random_url_token(24);
        let verifier = random_url_token(32);
        let challenge = pkce_challenge(&verifier);
        self.pending.write().await.insert(
            state.clone(),
            PendingAuth {
                verifier,
                return_to: return_to.to_string(),
            },
        );

        let mut url = format!(
            "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
            disc.authorization_endpoint,
            urlencoding_encode(&self.client_id),
            urlencoding_encode(&self.redirect_uri),
            urlencoding_encode(&self.scopes),
            urlencoding_encode(&state),
            urlencoding_encode(&challenge),
        );
        let _ = &mut url; // already built
        Ok(PluginAction::ShortCircuit(redirect(&url, None)))
    }

    async fn handle_callback(&self, req: &Request<BoxBody>) -> PluginResult<PluginAction> {
        let query = req.uri().query().unwrap_or("");
        let params = parse_query(query);
        let code = params.get("code").cloned().unwrap_or_default();
        let state = params.get("state").cloned().unwrap_or_default();
        if code.is_empty() || state.is_empty() {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"missing code or state"}"#,
            )));
        }
        let pending = self.pending.write().await.remove(&state);
        let Some(pending) = pending else {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid state"}"#,
            )));
        };

        let disc = self.load_discovery().await?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), e.to_string()))?;

        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code),
            ("redirect_uri", self.redirect_uri.clone()),
            ("client_id", self.client_id.clone()),
            ("code_verifier", pending.verifier),
        ];
        if let Some(secret) = &self.client_secret {
            form.push(("client_secret", secret.clone()));
        }

        let token_res: TokenResponse = client
            .post(&disc.token_endpoint)
            .form(&form)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), format!("token: {e}")))?
            .json()
            .await
            .map_err(|e| PluginError::Runtime("oidc-auth".into(), format!("token json: {e}")))?;

        let sub = extract_sub(token_res.id_token.as_deref(), token_res.access_token.as_deref())
            .unwrap_or_else(|| "oidc-user".into());
        let session = self.mint_session(&sub, disc.issuer.clone())?;
        let cookie = format!(
            "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
            self.cookie_name, session, self.session_ttl_secs
        );
        Ok(PluginAction::ShortCircuit(redirect(
            &pending.return_to,
            Some(cookie),
        )))
    }
}

fn extract_sub(id_token: Option<&str>, access_token: Option<&str>) -> Option<String> {
    for token in [id_token, access_token].into_iter().flatten() {
        let parts: Vec<_> = token.split('.').collect();
        if parts.len() < 2 {
            continue;
        }
        if let Ok(bytes) = URL_SAFE_NO_PAD.decode(parts[1]).or_else(|_| STANDARD.decode(parts[1])) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(sub) = v.get("sub").and_then(|s| s.as_str()) {
                    return Some(sub.to_string());
                }
            }
        }
    }
    None
}

#[async_trait]
impl Plugin for OidcAuthPlugin {
    fn name(&self) -> &str {
        "oidc-auth"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let path = req.uri().path();
        if path == self.callback_path {
            if *req.method() != Method::GET {
                return Ok(PluginAction::ShortCircuit(json_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    r#"{"error":"GET only"}"#,
                )));
            }
            return self.handle_callback(req).await;
        }

        if let Some(session) = self.read_session(req) {
            ctx.set_ext("oidc.sub", session.sub);
            return Ok(PluginAction::Continue);
        }

        // API clients sending Bearer tokens should use jwt-auth; for browsers, redirect.
        let accept = req
            .headers()
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if accept.contains("application/json") {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"oidc login required"}"#,
            )));
        }

        let return_to = safe_return_to(path, req.uri().query());
        self.start_login(&return_to).await
    }
}

/// Only allow same-origin relative paths (block `//evil` open redirects).
fn safe_return_to(path: &str, query: Option<&str>) -> String {
    let path = if path.starts_with('/') && !path.starts_with("//") && !path.contains('\\') {
        path
    } else {
        "/"
    };
    match query {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    }
}

pub struct OidcAuthFactory;

impl PluginFactory for OidcAuthFactory {
    fn name(&self) -> &'static str {
        "oidc-auth"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: OidcConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("oidc-auth".into(), e.to_string())
        })?;
        if cfg.discovery_url.is_empty() || cfg.client_id.is_empty() || cfg.redirect_uri.is_empty()
        {
            return Err(PluginError::Config(
                "oidc-auth".into(),
                "discovery_url, client_id, and redirect_uri are required".into(),
            ));
        }
        if cfg.session_secret.len() < 16 {
            return Err(PluginError::Config(
                "oidc-auth".into(),
                "session_secret must be at least 16 characters".into(),
            ));
        }
        Ok(Arc::new(OidcAuthPlugin {
            discovery_url: cfg.discovery_url,
            client_id: cfg.client_id,
            client_secret: cfg.client_secret,
            redirect_uri: cfg.redirect_uri,
            scopes: cfg.scopes,
            cookie_name: cfg.cookie_name,
            session_secret: cfg.session_secret,
            session_ttl_secs: cfg.session_ttl_secs,
            callback_path: cfg.callback_path,
            discovery: RwLock::new(None),
            pending: RwLock::new(HashMap::new()),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_is_stable() {
        let challenge = pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        // Known RFC 7636 appendix B value
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }
}
