//! Durable backends for [`crate::store::VersionedConfigStore`]: file JSON + Postgres.

use std::path::PathBuf;
use std::sync::Mutex;

use pulsegw_core::AdminPersistConfig;
use tracing::{info, warn};

use crate::store::{ConfigVersion, ConfigVersionMeta};

fn sslmode_from_url(url: &str) -> String {
    url.split(&['?', '&'][..])
        .find_map(|part| part.strip_prefix("sslmode="))
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn connect_postgres(url: &str) -> Result<postgres::Client, String> {
    let mode = sslmode_from_url(url);
    if mode == "disable" {
        if std::env::var("PULSEGW_ALLOW_INSECURE_POSTGRES")
            .ok()
            .as_deref()
            != Some("1")
        {
            return Err(
                "postgres sslmode=disable requires PULSEGW_ALLOW_INSECURE_POSTGRES=1".into(),
            );
        }
        return postgres::Client::connect(url, postgres::NoTls)
            .map_err(|e| format!("postgres connect (NoTls): {e}"));
    }
    // Default / require / prefer / verify-* → TLS.
    let tls = native_tls::TlsConnector::builder()
        .build()
        .map_err(|e| format!("tls connector: {e}"))?;
    let tls = postgres_native_tls::MakeTlsConnector::new(tls);
    postgres::Client::connect(url, tls).map_err(|e| format!("postgres connect (TLS): {e}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistKind {
    Memory,
    File,
    Postgres,
}

impl PersistKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::File => "file",
            Self::Postgres => "postgres",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "file" => Self::File,
            "postgres" | "pg" | "postgresql" => Self::Postgres,
            _ => Self::Memory,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct FileHistory {
    versions: Vec<StoredVersion>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredVersion {
    meta: ConfigVersionMeta,
    payload: pulsegw_core::GatewayConfig,
}

impl From<ConfigVersion> for StoredVersion {
    fn from(v: ConfigVersion) -> Self {
        Self {
            meta: v.meta,
            payload: v.payload,
        }
    }
}

impl From<StoredVersion> for ConfigVersion {
    fn from(v: StoredVersion) -> Self {
        Self {
            meta: v.meta,
            payload: v.payload,
        }
    }
}

pub struct PersistSink {
    kind: PersistKind,
    file_path: Option<PathBuf>,
    pg_url: Option<String>,
    /// Serialize PG writes (sync client is not Sync across threads freely).
    pg_lock: Mutex<()>,
}

impl PersistSink {
    pub fn from_config(cfg: Option<&AdminPersistConfig>) -> Self {
        let Some(cfg) = cfg else {
            return Self {
                kind: PersistKind::Memory,
                file_path: None,
                pg_url: None,
                pg_lock: Mutex::new(()),
            };
        };
        let kind = PersistKind::parse(&cfg.backend);
        Self {
            kind,
            file_path: cfg.path.as_ref().map(PathBuf::from),
            pg_url: cfg.postgres_url.clone(),
            pg_lock: Mutex::new(()),
        }
    }

    pub fn kind(&self) -> PersistKind {
        self.kind.clone()
    }

    pub fn load(&self) -> Result<Vec<ConfigVersion>, String> {
        match self.kind {
            PersistKind::Memory => Ok(Vec::new()),
            PersistKind::File => self.load_file(),
            PersistKind::Postgres => self.load_postgres(),
        }
    }

    pub fn save_all(&self, versions: &[ConfigVersion]) -> Result<(), String> {
        match self.kind {
            PersistKind::Memory => Ok(()),
            PersistKind::File => self.save_file(versions),
            PersistKind::Postgres => self.save_postgres(versions),
        }
    }

    pub fn append(&self, version: &ConfigVersion) -> Result<(), String> {
        match self.kind {
            PersistKind::Memory => Ok(()),
            PersistKind::File => {
                let mut all = self.load_file().unwrap_or_default();
                all.retain(|v| v.meta.version != version.meta.version);
                all.push(version.clone());
                all.sort_by_key(|v| v.meta.version);
                self.save_file(&all)
            }
            PersistKind::Postgres => self.upsert_postgres(version),
        }
    }

    fn load_file(&self) -> Result<Vec<ConfigVersion>, String> {
        let path = self.file_path.as_ref().ok_or("persist.path required for file backend")?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let hist: FileHistory =
            serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
        Ok(hist.versions.into_iter().map(Into::into).collect())
    }

    fn save_file(&self, versions: &[ConfigVersion]) -> Result<(), String> {
        let path = self.file_path.as_ref().ok_or("persist.path required for file backend")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let hist = FileHistory {
            versions: versions.iter().cloned().map(Into::into).collect(),
        };
        let raw = serde_json::to_string_pretty(&hist).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, raw).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
        Ok(())
    }

    fn with_pg<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut postgres::Client) -> Result<T, String> + Send,
        T: Send,
    {
        let url = self
            .pg_url
            .as_ref()
            .ok_or("persist.postgres_url required for postgres backend")?;
        let _guard = self.pg_lock.lock().unwrap_or_else(|e| e.into_inner());
        // The sync `postgres` client builds its own Tokio runtime. Calling it on a
        // worker thread that already has a runtime panics ("runtime within a runtime").
        // Run connects on a fresh OS thread with no Handle.
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut client = connect_postgres(url)?;
                ensure_schema(&mut client)?;
                f(&mut client)
            })
            .join()
            .map_err(|_| "postgres worker thread panicked".to_string())?
        })
    }

    fn load_postgres(&self) -> Result<Vec<ConfigVersion>, String> {
        self.with_pg(|client| {
            let rows = client
                .query(
                    "SELECT version, hash, actor, comment, created_at, routes, upstreams, consumers, payload
                     FROM pulsegw_config_versions ORDER BY version ASC",
                    &[],
                )
                .map_err(|e| format!("postgres select: {e}"))?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let payload_json: serde_json::Value = row.get(8);
                let payload: pulsegw_core::GatewayConfig = serde_json::from_value(payload_json)
                    .map_err(|e| format!("postgres payload: {e}"))?;
                out.push(ConfigVersion {
                    meta: ConfigVersionMeta {
                        version: row.get::<_, i64>(0) as u64,
                        hash: row.get(1),
                        actor: row.get(2),
                        comment: row.get(3),
                        created_at: row.get(4),
                        routes: row.get::<_, i32>(5) as usize,
                        upstreams: row.get::<_, i32>(6) as usize,
                        consumers: row.get::<_, i32>(7) as usize,
                    },
                    payload,
                });
            }
            Ok(out)
        })
    }

    fn upsert_postgres(&self, version: &ConfigVersion) -> Result<(), String> {
        self.with_pg(|client| {
            let payload = serde_json::to_value(&version.payload).map_err(|e| e.to_string())?;
            client
                .execute(
                    "INSERT INTO pulsegw_config_versions
                        (version, hash, actor, comment, created_at, routes, upstreams, consumers, payload)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
                     ON CONFLICT (version) DO UPDATE SET
                        hash = EXCLUDED.hash,
                        actor = EXCLUDED.actor,
                        comment = EXCLUDED.comment,
                        created_at = EXCLUDED.created_at,
                        routes = EXCLUDED.routes,
                        upstreams = EXCLUDED.upstreams,
                        consumers = EXCLUDED.consumers,
                        payload = EXCLUDED.payload",
                    &[
                        &(version.meta.version as i64),
                        &version.meta.hash,
                        &version.meta.actor,
                        &version.meta.comment,
                        &version.meta.created_at,
                        &(version.meta.routes as i32),
                        &(version.meta.upstreams as i32),
                        &(version.meta.consumers as i32),
                        &payload,
                    ],
                )
                .map_err(|e| format!("postgres upsert: {e}"))?;
            Ok(())
        })
    }

    fn save_postgres(&self, versions: &[ConfigVersion]) -> Result<(), String> {
        self.with_pg(|client| {
            let mut tx = client
                .transaction()
                .map_err(|e| format!("postgres tx: {e}"))?;
            tx.execute("DELETE FROM pulsegw_config_versions", &[])
                .map_err(|e| format!("postgres truncate: {e}"))?;
            for version in versions {
                let payload = serde_json::to_value(&version.payload).map_err(|e| e.to_string())?;
                tx.execute(
                    "INSERT INTO pulsegw_config_versions
                        (version, hash, actor, comment, created_at, routes, upstreams, consumers, payload)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                    &[
                        &(version.meta.version as i64),
                        &version.meta.hash,
                        &version.meta.actor,
                        &version.meta.comment,
                        &version.meta.created_at,
                        &(version.meta.routes as i32),
                        &(version.meta.upstreams as i32),
                        &(version.meta.consumers as i32),
                        &payload,
                    ],
                )
                .map_err(|e| format!("postgres insert: {e}"))?;
            }
            tx.commit()
                .map_err(|e| format!("postgres commit: {e}"))?;
            Ok(())
        })
    }
}

fn ensure_schema(client: &mut postgres::Client) -> Result<(), String> {
    client
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS pulsegw_config_versions (
                version BIGINT PRIMARY KEY,
                hash TEXT NOT NULL,
                actor TEXT NOT NULL,
                comment TEXT,
                created_at TEXT NOT NULL,
                routes INT NOT NULL,
                upstreams INT NOT NULL,
                consumers INT NOT NULL,
                payload JSONB NOT NULL
             )",
        )
        .map_err(|e| format!("postgres schema: {e}"))?;
    Ok(())
}

/// Best-effort boot load; logs and returns empty on soft failure.
pub fn boot_load(sink: &PersistSink) -> Vec<ConfigVersion> {
    match sink.load() {
        Ok(v) => {
            if !v.is_empty() {
                info!(
                    backend = sink.kind().as_str(),
                    versions = v.len(),
                    "loaded config history from persist backend"
                );
            }
            v
        }
        Err(e) => {
            warn!(error = %e, backend = sink.kind().as_str(), "persist load failed; starting empty");
            Vec::new()
        }
    }
}
