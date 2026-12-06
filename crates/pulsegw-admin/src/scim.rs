//! SCIM 2.0 Users / Groups directory (in-memory + optional JSON file persist).

use std::collections::HashMap;
use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;
use uuid::Uuid;

use crate::router::AdminAppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScimUser {
    pub id: String,
    pub user_name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub emails: Vec<String>,
    #[serde(default)]
    pub groups: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScimGroup {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub members: Vec<String>,
}

#[derive(Default)]
pub struct ScimDirectory {
    users: HashMap<String, ScimUser>,
    groups: HashMap<String, ScimGroup>,
    /// userName / subject → user id
    by_username: HashMap<String, String>,
    persist_path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct ScimSnapshot {
    users: Vec<ScimUser>,
    groups: Vec<ScimGroup>,
}

impl ScimDirectory {
    pub fn with_persist_path(path: Option<impl AsRef<std::path::Path>>) -> Self {
        let mut dir = Self::default();
        dir.persist_path = path.map(|p| p.as_ref().to_path_buf());
        if let Some(p) = dir.persist_path.clone() {
            if let Err(e) = dir.load_from_path(&p) {
                warn!(error = %e, path = %p.display(), "scim load failed");
            }
        }
        dir
    }

    fn load_from_path(&mut self, path: &std::path::Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let snap: ScimSnapshot = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        self.users.clear();
        self.groups.clear();
        self.by_username.clear();
        for u in snap.users {
            self.by_username.insert(u.user_name.clone(), u.id.clone());
            self.users.insert(u.id.clone(), u);
        }
        for g in snap.groups {
            self.groups.insert(g.id.clone(), g);
        }
        Ok(())
    }

    fn save(&self) {
        let Some(path) = self.persist_path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let snap = ScimSnapshot {
            users: self.users.values().cloned().collect(),
            groups: self.groups.values().cloned().collect(),
        };
        match serde_json::to_string_pretty(&snap) {
            Ok(raw) => {
                let tmp = path.with_extension("json.tmp");
                if let Err(e) = std::fs::write(&tmp, raw) {
                    warn!(error = %e, "scim persist write failed");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, path) {
                    warn!(error = %e, "scim persist rename failed");
                }
            }
            Err(e) => warn!(error = %e, "scim persist serialize failed"),
        }
    }

    pub fn groups_for_user(&self, subject: &str) -> Vec<String> {
        let uid = self
            .by_username
            .get(subject)
            .cloned()
            .or_else(|| {
                self.users
                    .values()
                    .find(|u| u.user_name == subject || u.id == subject)
                    .map(|u| u.id.clone())
            });
        let Some(uid) = uid else {
            return Vec::new();
        };
        self.groups
            .values()
            .filter(|g| g.members.iter().any(|m| m == &uid || m == subject))
            .map(|g| g.display_name.clone())
            .collect()
    }

    pub fn upsert_user(&mut self, mut user: ScimUser) -> ScimUser {
        if user.id.is_empty() {
            user.id = format!("usr_{}", Uuid::new_v4().as_simple());
        }
        self.by_username
            .insert(user.user_name.clone(), user.id.clone());
        self.users.insert(user.id.clone(), user.clone());
        self.save();
        user
    }

    pub fn upsert_group(&mut self, mut group: ScimGroup) -> ScimGroup {
        if group.id.is_empty() {
            group.id = format!("grp_{}", Uuid::new_v4().as_simple());
        }
        self.groups.insert(group.id.clone(), group.clone());
        self.save();
        group
    }

    pub fn remove_user(&mut self, id: &str) -> bool {
        if let Some(u) = self.users.remove(id) {
            self.by_username.remove(&u.user_name);
            self.save();
            true
        } else {
            false
        }
    }
}

fn scim_authorized(state: &AdminAppState, headers: &HeaderMap) -> Result<(), Response> {
    let admin = state.app.admin_config.load();
    let Some(scim) = admin.scim.as_ref() else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:Error"],"detail":"scim not configured"})),
        )
            .into_response());
    };
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let bearer = auth.strip_prefix("Bearer ").unwrap_or("");
    if !constant_time_eq(bearer.as_bytes(), scim.token.as_bytes()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:Error"],"detail":"unauthorized"})),
        )
            .into_response());
    }
    Ok(())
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

#[derive(Deserialize)]
pub struct ScimUserIn {
    #[serde(rename = "userName")]
    pub user_name: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(rename = "displayName", default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub emails: Option<Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
pub struct ScimGroupIn {
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub members: Option<Vec<serde_json::Value>>,
}

fn user_to_scim_json(u: &ScimUser) -> serde_json::Value {
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "id": u.id,
        "userName": u.user_name,
        "displayName": u.display_name,
        "active": u.active,
        "emails": u.emails.iter().map(|e| json!({"value": e, "primary": true})).collect::<Vec<_>>(),
        "groups": u.groups,
    })
}

fn group_to_scim_json(g: &ScimGroup) -> serde_json::Value {
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
        "id": g.id,
        "displayName": g.display_name,
        "members": g.members.iter().map(|m| json!({"value": m})).collect::<Vec<_>>(),
    })
}

pub async fn scim_service_provider_config(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    scim_authorized(&state, &headers)?;
    Ok(Json(json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
        "patch": { "supported": false },
        "bulk": { "supported": false },
        "filter": { "supported": false },
        "changePassword": { "supported": false },
        "sort": { "supported": false },
        "etag": { "supported": false },
        "authenticationSchemes": [{
            "type": "oauthbearertoken",
            "name": "OAuth Bearer Token",
            "description": "PulseGW SCIM bearer"
        }]
    })))
}

pub async fn list_scim_users(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    scim_authorized(&state, &headers)?;
    let dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let resources: Vec<_> = dir.users.values().map(user_to_scim_json).collect();
    Ok(Json(json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": resources.len(),
        "Resources": resources,
    })))
}

pub async fn create_scim_user(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
    Json(body): Json<ScimUserIn>,
) -> Result<(StatusCode, Json<serde_json::Value>), Response> {
    scim_authorized(&state, &headers)?;
    let user_name = body
        .user_name
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail":"userName required"})),
            )
                .into_response()
        })?;
    let emails = body
        .emails
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| e.get("value").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let user = ScimUser {
        id: body.id.unwrap_or_default(),
        user_name,
        display_name: body.display_name.unwrap_or_default(),
        active: body.active.unwrap_or(true),
        emails,
        groups: vec![],
    };
    let mut dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let saved = dir.upsert_user(user);
    Ok((StatusCode::CREATED, Json(user_to_scim_json(&saved))))
}

pub async fn get_scim_user(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, Response> {
    scim_authorized(&state, &headers)?;
    let dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let Some(u) = dir.users.get(&id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"detail":"user not found"})),
        )
            .into_response());
    };
    Ok(Json(user_to_scim_json(u)))
}

pub async fn delete_scim_user(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    scim_authorized(&state, &headers)?;
    let mut dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    if dir.remove_user(&id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(json!({"detail":"user not found"})),
        )
            .into_response())
    }
}

pub async fn list_scim_groups(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    scim_authorized(&state, &headers)?;
    let dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let resources: Vec<_> = dir.groups.values().map(group_to_scim_json).collect();
    Ok(Json(json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": resources.len(),
        "Resources": resources,
    })))
}

pub async fn create_scim_group(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
    Json(body): Json<ScimGroupIn>,
) -> Result<(StatusCode, Json<serde_json::Value>), Response> {
    scim_authorized(&state, &headers)?;
    let display_name = body
        .display_name
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail":"displayName required"})),
            )
                .into_response()
        })?;
    let members = body
        .members
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m.get("value").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let group = ScimGroup {
        id: body.id.unwrap_or_default(),
        display_name,
        members,
    };
    let mut dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let saved = dir.upsert_group(group);
    Ok((StatusCode::CREATED, Json(group_to_scim_json(&saved))))
}

pub async fn get_scim_group(
    State(state): State<AdminAppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, Response> {
    scim_authorized(&state, &headers)?;
    let dir = state.scim.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"lock"})),
        )
            .into_response()
    })?;
    let Some(g) = dir.groups.get(&id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"detail":"group not found"})),
        )
            .into_response());
    };
    Ok(Json(group_to_scim_json(g)))
}

/// Admin-readable snapshot (Bearer admin auth, not SCIM token).
pub async fn admin_scim_directory(
    State(state): State<AdminAppState>,
) -> Json<serde_json::Value> {
    let dir = state.scim.lock().ok();
    let (users, groups) = match dir {
        Some(d) => (
            d.users.values().cloned().collect::<Vec<_>>(),
            d.groups.values().cloned().collect::<Vec<_>>(),
        ),
        None => (vec![], vec![]),
    };
    Json(json!({ "users": users, "groups": groups }))
}
