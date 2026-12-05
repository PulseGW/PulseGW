//! Versioned gateway config store (memory + optional file/Postgres persist).

use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pulsegw_core::{AdminPersistConfig, GatewayConfig};
use serde::Serialize;
use tracing::warn;

use crate::store_persist::{boot_load, PersistKind, PersistSink};

const DEFAULT_CAPACITY: usize = 256;

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct ConfigVersionMeta {
    pub version: u64,
    pub hash: String,
    pub actor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub created_at: String,
    pub routes: usize,
    pub upstreams: usize,
    pub consumers: usize,
}

#[derive(Clone, Debug)]
pub struct ConfigVersion {
    pub meta: ConfigVersionMeta,
    pub payload: GatewayConfig,
}

/// Append-only versioned snapshots of [`GatewayConfig`].
pub struct VersionedConfigStore {
    versions: Mutex<VecDeque<ConfigVersion>>,
    current: AtomicU64,
    capacity: usize,
    persist: PersistSink,
}

impl Default for VersionedConfigStore {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}

impl VersionedConfigStore {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            versions: Mutex::new(VecDeque::new()),
            current: AtomicU64::new(0),
            capacity: capacity.max(1),
            persist: PersistSink::from_config(None),
        }
    }

    pub fn with_persist(capacity: usize, cfg: Option<&AdminPersistConfig>) -> Self {
        let persist = PersistSink::from_config(cfg);
        let loaded = boot_load(&persist);
        let current = loaded.last().map(|v| v.meta.version).unwrap_or(0);
        let mut deque = VecDeque::new();
        for v in loaded {
            deque.push_back(v);
        }
        while deque.len() > capacity.max(1) {
            deque.pop_front();
        }
        Self {
            versions: Mutex::new(deque),
            current: AtomicU64::new(current),
            capacity: capacity.max(1),
            persist,
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.persist.kind().as_str()
    }

    pub fn persist_kind(&self) -> PersistKind {
        self.persist.kind()
    }

    pub fn current_version(&self) -> u64 {
        self.current.load(Ordering::Relaxed)
    }

    /// Seed version 1 from boot config when the store is empty.
    pub fn seed(&self, cfg: &GatewayConfig, actor: &str, comment: Option<&str>) -> u64 {
        let guard = self.versions.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_empty() {
            return self.current_version();
        }
        drop(guard);
        self.commit(cfg, actor, comment)
    }

    pub fn commit(&self, cfg: &GatewayConfig, actor: &str, comment: Option<&str>) -> u64 {
        let version = self.current.fetch_add(1, Ordering::Relaxed) + 1;
        let meta = ConfigVersionMeta {
            version,
            hash: config_hash(cfg),
            actor: actor.to_owned(),
            comment: comment.map(str::to_owned),
            created_at: now_rfc3339(),
            routes: cfg.routes.len(),
            upstreams: cfg.upstreams.len(),
            consumers: cfg.consumers.len(),
        };
        let entry = ConfigVersion {
            meta: meta.clone(),
            payload: cfg.clone(),
        };
        if let Err(e) = self.persist.append(&entry) {
            warn!(error = %e, version, "config persist append failed");
        }
        if let Ok(mut guard) = self.versions.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
        version
    }

    pub fn list(&self, limit: usize) -> Vec<ConfigVersionMeta> {
        let limit = limit.clamp(1, 500);
        let Ok(guard) = self.versions.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .rev()
            .take(limit)
            .map(|v| v.meta.clone())
            .collect()
    }

    pub fn get(&self, version: u64) -> Option<ConfigVersion> {
        let Ok(guard) = self.versions.lock() else {
            return None;
        };
        guard.iter().find(|v| v.meta.version == version).cloned()
    }

    pub fn current_meta(&self) -> Option<ConfigVersionMeta> {
        let v = self.current_version();
        if v == 0 {
            return None;
        }
        self.get(v).map(|c| c.meta)
    }

    /// Full history for backup (oldest → newest).
    pub fn export_all(&self) -> Vec<ConfigVersion> {
        let Ok(guard) = self.versions.lock() else {
            return Vec::new();
        };
        guard.iter().cloned().collect()
    }

    /// Replace history from a backup (keeps version numbers). Applies last payload via caller.
    pub fn restore_history(&self, versions: Vec<ConfigVersion>) -> Result<u64, String> {
        if versions.is_empty() {
            return Err("backup has no versions".into());
        }
        let mut sorted = versions;
        sorted.sort_by_key(|v| v.meta.version);
        let last = sorted.last().map(|v| v.meta.version).unwrap_or(0);
        let Ok(mut guard) = self.versions.lock() else {
            return Err("store lock poisoned".into());
        };
        guard.clear();
        for v in sorted {
            guard.push_back(v);
        }
        while guard.len() > self.capacity {
            guard.pop_front();
        }
        self.current.store(last, Ordering::Relaxed);
        let snapshot: Vec<_> = guard.iter().cloned().collect();
        drop(guard);
        if let Err(e) = self.persist.save_all(&snapshot) {
            warn!(error = %e, "config persist restore failed");
        }
        Ok(last)
    }
}

pub fn config_hash(cfg: &GatewayConfig) -> String {
    let bytes = serde_json::to_vec(cfg).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Parse `If-Match` as a bare version number (`42` or `"42"`).
pub fn parse_if_match(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get("if-match")?.to_str().ok()?.trim();
    let raw = raw.trim_matches('"');
    if raw == "*" {
        return None;
    }
    raw.parse().ok()
}

/// When `If-Match` is present and does not equal the current version → 409.
pub fn check_if_match(headers: &HeaderMap, store: &VersionedConfigStore) -> Result<(), Response> {
    let Some(expected) = parse_if_match(headers) else {
        return Ok(());
    };
    let current = store.current_version();
    if expected == current {
        return Ok(());
    }
    Err((
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "stale_version",
            "current": current,
            "if_match": expected,
        })),
    )
        .into_response())
}

pub fn with_config_version_header(mut response: Response, version: u64) -> Response {
    if let Ok(value) = HeaderValue::from_str(&version.to_string()) {
        response
            .headers_mut()
            .insert("x-pulsegw-config-version", value);
    }
    response
}

fn now_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = secs / 86_400;
    let time_of_day = secs % 86_400;
    let hour = time_of_day / 3600;
    let min = (time_of_day % 3600) / 60;
    let sec = time_of_day % 60;
    let (year, month, day) = civil_from_days(days as i32);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsegw_core::{AdminConfig, ListenerConfig};

    fn sample() -> GatewayConfig {
        GatewayConfig {
            listeners: vec![ListenerConfig {
                address: "0.0.0.0:8080".into(),
                tls: None,
                protocol: Default::default(),
                upstream_id: None,
            }],
            admin: AdminConfig::default(),
            tenants: vec![],
            routes: vec![],
            upstreams: vec![],
            consumers: vec![],
        }
    }

    #[test]
    fn versions_increment() {
        let store = VersionedConfigStore::default();
        let v1 = store.seed(&sample(), "boot", Some("init"));
        assert_eq!(v1, 1);
        let mut cfg = sample();
        cfg.routes.clear();
        let v2 = store.commit(&cfg, "alice", Some("noop"));
        assert_eq!(v2, 2);
        assert_eq!(store.list(10).len(), 2);
        assert_eq!(store.get(1).unwrap().meta.actor, "boot");
    }
}
