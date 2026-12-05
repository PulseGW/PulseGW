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
use tracing::{debug, info, warn};

use crate::router::AdminAppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub holder: String,
    pub expires_unix: u64,
    pub advertise_url: String,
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
            is_leader: AtomicBool::new(true),
            leader_url: Mutex::new(None),
        })
    }

    pub fn spawn(
        cfg: &pulsegw_core::AdminHaConfig,
        fallback_advertise: String,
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
        let this = Arc::new(Self {
            enabled: true,
            instance_id,
            advertise_url,
            lease_path: PathBuf::from(&cfg.lease_path),
            ttl_secs: cfg.lease_ttl_secs.max(2),
            renew_secs: cfg.renew_secs.max(1).min(cfg.lease_ttl_secs.max(2) / 2),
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
                if let Ok(lease) = read_lease(&self.lease_path) {
                    if let Ok(mut g) = self.leader_url.lock() {
                        *g = Some(lease.advertise_url);
                    }
                }
            }
            Err(e) => {
                debug!(error = %e, "lease tick failed");
            }
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn read_lease(path: &Path) -> Result<LeaseRecord, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

/// Returns `Some(lease)` if this instance holds the lease after the call.
pub fn try_acquire_or_renew(
    path: &Path,
    holder: &str,
    advertise_url: &str,
    ttl_secs: u64,
) -> Result<Option<LeaseRecord>, String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now = now_unix();
    let existing = read_lease(path).ok();
    let can_take = match &existing {
        None => true,
        Some(l) if l.holder == holder => true,
        Some(l) if l.expires_unix <= now => true,
        Some(_) => false,
    };
    if !can_take {
        return Ok(None);
    }
    let lease = LeaseRecord {
        holder: holder.to_string(),
        expires_unix: now.saturating_add(ttl_secs),
        advertise_url: advertise_url.to_string(),
    };
    let tmp = path.with_extension("lease.tmp");
    let body = serde_json::to_string_pretty(&lease).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    // Re-read to detect lost races (best-effort).
    let confirmed = read_lease(path)?;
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
                "leader": leader,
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
        let a = try_acquire_or_renew(&path, "a", "http://a", 1)
            .unwrap()
            .expect("a acquires");
        assert_eq!(a.holder, "a");
        assert!(try_acquire_or_renew(&path, "b", "http://b", 1)
            .unwrap()
            .is_none());
        std::thread::sleep(Duration::from_millis(1100));
        let b = try_acquire_or_renew(&path, "b", "http://b", 5)
            .unwrap()
            .expect("b steals");
        assert_eq!(b.holder, "b");
    }
}
