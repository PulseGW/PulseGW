//! File-lease control-plane leader election + write forwarding.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use crate::router::AdminAppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub holder: String,
    pub expires_unix: u64,
    pub advertise_url: String,
    /// Hex-encoded HMAC-SHA256 over `holder|expires_unix|advertise_url`.
    #[serde(default)]
    pub sig: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct HaStatus {
    pub enabled: bool,
    pub is_leader: bool,
    pub instance_id: String,
    pub leader_url: Option<String>,
    pub lease_path: Option<String>,
}

pub struct LeaderElector {
    enabled: bool,
    instance_id: String,
    advertise_url: String,
    lease_path: PathBuf,
    ttl_secs: u64,
    renew_secs: u64,
    hmac_secret: String,
    allowed_advertise_urls: Vec<String>,
    is_leader: AtomicBool,
    leader_url: Mutex<Option<String>>,
}

impl LeaderElector {
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self {
            enabled: false,
            instance_id: "standalone".into(),
            advertise_url: String::new(),
            lease_path: PathBuf::from("/tmp/pulsegw-cp.lease"),
            ttl_secs: 10,
            renew_secs: 3,
            hmac_secret: String::new(),
            allowed_advertise_urls: Vec::new(),
            is_leader: AtomicBool::new(true),
            leader_url: Mutex::new(None),
        })
    }

    pub fn spawn(
        cfg: &pulsegw_core::AdminHaConfig,
        fallback_advertise: String,
        admin_token: &str,
    ) -> Arc<Self> {
        if !cfg.enabled {
            return Self::disabled();
        }
        let instance_id = cfg
            .instance_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("cp_{}", uuid::Uuid::new_v4().as_simple()));
        let advertise_url = cfg
            .advertise_url
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_advertise);
        let hmac_secret = cfg
            .lease_hmac_secret
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| admin_token.to_string());
        let mut allowed = cfg.allowed_advertise_urls.clone();
        // Always allow our own advertise URL so a single-node HA config works.
        if !advertise_url.is_empty()
            && !allowed
                .iter()
                .any(|u| u.trim_end_matches('/') == advertise_url.trim_end_matches('/'))
        {
            allowed.push(advertise_url.clone());
        }
        let this = Arc::new(Self {
            enabled: true,
            instance_id,
            advertise_url,
            lease_path: PathBuf::from(&cfg.lease_path),
            ttl_secs: cfg.lease_ttl_secs.max(2),
            renew_secs: cfg.renew_secs.max(1).min(cfg.lease_ttl_secs.max(2) / 2),
            hmac_secret,
            allowed_advertise_urls: allowed,
            is_leader: AtomicBool::new(false),
            leader_url: Mutex::new(None),
        });
        let loop_self = Arc::clone(&this);
        tokio::spawn(async move {
            loop {
                loop_self.tick();
                tokio::time::sleep(Duration::from_secs(loop_self.renew_secs)).await;
            }
        });
        this
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_leader(&self) -> bool {
        !self.enabled || self.is_leader.load(Ordering::Acquire)
    }

    pub fn status(&self) -> HaStatus {
        HaStatus {
            enabled: self.enabled,
            is_leader: self.is_leader(),
            instance_id: self.instance_id.clone(),
            leader_url: self.leader_url.lock().ok().and_then(|g| g.clone()),
            lease_path: self.enabled.then(|| self.lease_path.display().to_string()),
        }
    }

    pub fn tick(&self) {
        match try_acquire_or_renew(
            &self.lease_path,
            &self.instance_id,
            &self.advertise_url,
            self.ttl_secs,
            &self.hmac_secret,
        ) {
            Ok(Some(lease)) => {
                let became = !self.is_leader.load(Ordering::Acquire);
                self.is_leader.store(true, Ordering::Release);
                if let Ok(mut g) = self.leader_url.lock() {
                    *g = Some(lease.advertise_url.clone());
                }
                if became {
                    info!(instance = %self.instance_id, url = %lease.advertise_url, "became CP leader");
                }
            }
            Ok(None) => {
                let was = self.is_leader.swap(false, Ordering::AcqRel);
                if was {
                    warn!(instance = %self.instance_id, "lost CP leadership");
                }
                if let Ok(lease) = read_lease_verified(&self.lease_path, &self.hmac_secret) {
                    if advertise_url_allowed(&lease.advertise_url, &self.allowed_advertise_urls) {
                        if let Ok(mut g) = self.leader_url.lock() {
                            *g = Some(lease.advertise_url);
                        }
                    } else {
                        warn!(
                            url = %lease.advertise_url,
                            "ignoring lease advertise_url outside allowlist"
                        );
                        if let Ok(mut g) = self.leader_url.lock() {
                            *g = None;
                        }
                    }
                }
            }
            Err(e) => {
                debug!(error = %e, "lease tick failed");
            }
        }
    }

    pub fn allowed_leader_url(&self, url: &str) -> bool {
        advertise_url_allowed(url, &self.allowed_advertise_urls)
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn lease_payload(holder: &str, expires_unix: u64, advertise_url: &str) -> String {
    format!("{holder}|{expires_unix}|{advertise_url}")
}

/// HMAC-SHA256 (RFC 2104) over the lease payload.
pub fn sign_lease(secret: &str, holder: &str, expires_unix: u64, advertise_url: &str) -> String {
    let mac = hmac_sha256(secret.as_bytes(), lease_payload(holder, expires_unix, advertise_url).as_bytes());
    hex_encode(&mac)
}

pub fn verify_lease_sig(secret: &str, lease: &LeaseRecord) -> bool {
    if lease.sig.is_empty() || secret.is_empty() {
        return false;
    }
    let expected = sign_lease(secret, &lease.holder, lease.expires_unix, &lease.advertise_url);
    constant_time_eq(expected.as_bytes(), lease.sig.as_bytes())
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Sha256::digest(key);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&out);
    mac
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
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

pub fn advertise_url_allowed(url: &str, allowlist: &[String]) -> bool {
    let normalized = url.trim().trim_end_matches('/');
    if normalized.is_empty() {
        return false;
    }
    if !(normalized.starts_with("http://") || normalized.starts_with("https://")) {
        return false;
    }
    // Block obvious SSRF targets even if misconfigured in allowlist.
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("://169.254.169.254")
        || lower.contains("://metadata.google.internal")
        || lower.contains("://metadata.google")
    {
        return false;
    }
    allowlist
        .iter()
        .any(|allowed| allowed.trim().trim_end_matches('/') == normalized)
}

pub fn read_lease(path: &Path) -> Result<LeaseRecord, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

pub fn read_lease_verified(path: &Path, secret: &str) -> Result<LeaseRecord, String> {
    let lease = read_lease(path)?;
    if !verify_lease_sig(secret, &lease) {
        return Err("lease signature invalid".into());
    }
    Ok(lease)
}

/// Returns `Some(lease)` if this instance holds the lease after the call.
pub fn try_acquire_or_renew(
    path: &Path,
    holder: &str,
    advertise_url: &str,
    ttl_secs: u64,
    hmac_secret: &str,
) -> Result<Option<LeaseRecord>, String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = now_unix();
    let existing = read_lease(path).ok().and_then(|l| {
        if verify_lease_sig(hmac_secret, &l) {
            Some(l)
        } else {
            warn!("ignoring lease with invalid signature");
            None
        }
    });
    let can_take = match &existing {
        None => true,
        Some(l) if l.holder == holder => true,
        Some(l) if l.expires_unix <= now => true,
        Some(_) => false,
    };
    if !can_take {
        return Ok(None);
    }
    let expires_unix = now.saturating_add(ttl_secs);
    let lease = LeaseRecord {
        holder: holder.to_string(),
        expires_unix,
        advertise_url: advertise_url.to_string(),
        sig: sign_lease(hmac_secret, holder, expires_unix, advertise_url),
    };
    let tmp = path.with_extension("lease.tmp");
    let body = serde_json::to_string_pretty(&lease).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    // Re-read to detect lost races (best-effort).
    let confirmed = read_lease_verified(path, hmac_secret)?;
    if confirmed.holder != holder {
        return Ok(None);
    }
    Ok(Some(confirmed))
}

pub async fn ha_status(State(state): State<AdminAppState>) -> Json<HaStatus> {
    Json(state.ha.status())
}

/// Forward mutating requests to the lease holder when this replica is a follower.
pub async fn require_leader_or_forward(
    State(state): State<AdminAppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !state.ha.enabled() || state.ha.is_leader() {
        return next.run(req).await;
    }

    let method = req.method().clone();
    if method == Method::GET || method == Method::HEAD || method == Method::OPTIONS {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();
    // Local HA status always.
    if path == "/admin/ha"
        || path.starts_with("/admin/auth/saml/")
        || path.starts_with("/scim/")
    {
        return next.run(req).await;
    }

    let Some(leader) = state.ha.status().leader_url.filter(|u| !u.is_empty()) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            Json(serde_json::json!({
                "error": "no_cp_leader",
                "message": "control-plane leader unknown; retry"
            })),
        )
            .into_response();
    };

    if !state.ha.allowed_leader_url(&leader) {
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "error": "leader_url_not_allowed",
                "message": "lease advertise_url is outside admin.ha.allowed_advertise_urls"
            })),
        )
            .into_response();
    }

    let uri = req.uri();
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    let target = format!("{}{}", leader.trim_end_matches('/'), path_and_query);

    let headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), 32 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("read body: {e}")})),
            )
                .into_response();
        }
    };

    let client = reqwest::Client::new();
    let mut builder = client.request(method, &target);
    for (name, value) in headers.iter() {
        if name == header::HOST || name == header::CONTENT_LENGTH {
            continue;
        }
        if let Ok(v) = value.to_str() {
            builder = builder.header(name.as_str(), v);
        }
    }
    builder = builder.header("X-PulseGW-Forwarded-By", state.ha.status().instance_id);

    match builder.body(body_bytes.to_vec()).send().await {
        Ok(upstream) => {
            let status =
                StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut resp = Response::builder().status(status);
            for (name, value) in upstream.headers().iter() {
                if name == header::TRANSFER_ENCODING || name == header::CONTENT_LENGTH {
                    continue;
                }
                if let (Ok(n), Ok(v)) = (
                    axum::http::HeaderName::try_from(name.as_str()),
                    axum::http::HeaderValue::try_from(value.as_bytes()),
                ) {
                    resp = resp.header(n, v);
                }
            }
            let bytes = upstream.bytes().await.unwrap_or_default();
            resp.body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({
                "error": "leader_forward_failed",
                "message": e.to_string(),
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn acquire_and_steal_after_expiry() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("lease.json");
        let secret = "lease-secret";
        let a = try_acquire_or_renew(&path, "a", "http://a:9180", 1, secret)
            .unwrap()
            .expect("a acquires");
        assert_eq!(a.holder, "a");
        assert!(verify_lease_sig(secret, &a));
        assert!(try_acquire_or_renew(&path, "b", "http://b:9180", 1, secret)
            .unwrap()
            .is_none());
        std::thread::sleep(Duration::from_millis(1100));
        let b = try_acquire_or_renew(&path, "b", "http://b:9180", 5, secret)
            .unwrap()
            .expect("b steals");
        assert_eq!(b.holder, "b");
    }

    #[test]
    fn rejects_tampered_lease() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("lease.json");
        let secret = "lease-secret";
        let _ = try_acquire_or_renew(&path, "a", "http://a:9180", 30, secret)
            .unwrap()
            .unwrap();
        let mut lease = read_lease(&path).unwrap();
        lease.advertise_url = "http://169.254.169.254".into();
        std::fs::write(&path, serde_json::to_string(&lease).unwrap()).unwrap();
        assert!(read_lease_verified(&path, secret).is_err());
    }

    #[test]
    fn allowlist_blocks_metadata() {
        let allow = vec!["http://cp-a:9180".into()];
        assert!(advertise_url_allowed("http://cp-a:9180", &allow));
        assert!(!advertise_url_allowed("http://169.254.169.254", &allow));
        assert!(!advertise_url_allowed("http://evil:9180", &allow));
    }
}
