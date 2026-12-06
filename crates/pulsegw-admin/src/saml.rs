//! SAML 2.0 Admin SSO (AuthnRequest + ACS → session JWT).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use pulsegw_core::{AdminRbacConfig, AdminRole, AdminSamlConfig};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::principal::{AdminAuthKind, AdminPrincipal};
use crate::router::AdminAppState;

const SAML_CODE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct SamlCodeStore {
    inner: Arc<Mutex<HashMap<String, SamlPendingSession>>>,
}

struct SamlPendingSession {
    access_token: String,
    expires_in: u64,
    me: AdminPrincipal,
    created: Instant,
}

impl SamlCodeStore {
    pub fn issue(&self, access_token: String, expires_in: u64, me: AdminPrincipal) -> String {
        let code = Uuid::new_v4().to_string();
        if let Ok(mut guard) = self.inner.lock() {
            guard.retain(|_, v| v.created.elapsed() < SAML_CODE_TTL);
            guard.insert(
                code.clone(),
                SamlPendingSession {
                    access_token,
                    expires_in,
                    me,
                    created: Instant::now(),
                },
            );
        }
        code
    }

    pub fn take(&self, code: &str) -> Option<(String, u64, AdminPrincipal)> {
        let mut guard = self.inner.lock().ok()?;
        guard.retain(|_, v| v.created.elapsed() < SAML_CODE_TTL);
        let pending = guard.remove(code)?;
        Some((pending.access_token, pending.expires_in, pending.me))
    }
}

fn http_origin(absolute: &str) -> Option<String> {
    let (scheme, rest) = absolute.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        // Reject missing host and userinfo (credential injection).
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

/// Validate RelayState for post-ACS browser redirect.
/// Absolute URLs require an exact origin match in `allowed_relay_origins`.
/// Relative paths must start with `/` and must not be protocol-relative (`//`).
pub fn validate_relay_state(relay: &str, allowed_origins: &[String]) -> Option<String> {
    let relay = relay.trim();
    if relay.is_empty() {
        return None;
    }
    if relay.starts_with("http://") || relay.starts_with("https://") {
        let origin = http_origin(relay)?;
        if !allowed_origins
            .iter()
            .any(|o| o.trim_end_matches('/') == origin)
        {
            return None;
        }
        // Drop fragment so tokens cannot be smuggled back in.
        let clean = relay.split('#').next().unwrap_or(relay).to_string();
        return Some(clean);
    }
    if relay.starts_with('/') && !relay.starts_with("//") && !relay.contains('\\') {
        return Some(relay.to_string());
    }
    None
}

#[derive(Deserialize)]
pub struct SamlLoginQuery {
    pub relay_state: Option<String>,
}

#[derive(Deserialize)]
pub struct SamlAcsForm {
    #[serde(rename = "SAMLResponse")]
    pub saml_response: Option<String>,
    #[serde(rename = "RelayState")]
    pub relay_state: Option<String>,
}

#[derive(Deserialize)]
pub struct SamlTestAssertion {
    pub subject: String,
    #[serde(default)]
    pub groups: Vec<String>,
}

#[derive(Deserialize)]
pub struct SamlExchangeBody {
    pub code: String,
}

#[derive(Serialize, Deserialize)]
struct SessionClaims {
    sub: String,
    role: String,
    auth: String,
    #[serde(default)]
    groups: Vec<String>,
    exp: u64,
    iat: u64,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn build_authn_request(cfg: &AdminSamlConfig) -> String {
    let id = format!("_pgw{}", Uuid::new_v4().as_simple());
    let issue_instant = {
        let secs = now_unix();
        let days = secs / 86_400;
        let tod = secs % 86_400;
        let (y, m, d) = civil_from_days(days as i32);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            tod / 3600,
            (tod % 3600) / 60,
            tod % 60
        )
    };
    format!(
        r#"<?xml version="1.0"?>
<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol"
  xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion"
  ID="{id}" Version="2.0" IssueInstant="{issue_instant}"
  AssertionConsumerServiceURL="{acs}" Destination="{dest}">
  <saml:Issuer>{issuer}</saml:Issuer>
</samlp:AuthnRequest>"#,
        acs = xml_escape(&cfg.acs_url),
        dest = xml_escape(&cfg.idp_sso_url),
        issuer = xml_escape(&cfg.entity_id),
    )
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

/// Extract NameID + attribute values from a (possibly base64) SAML Response XML.
///
/// Identity is taken only from `<Assertion>` scope (XSW mitigation). Comments are
/// stripped before parsing.
pub fn parse_saml_response_xml(
    raw_or_b64: &str,
    groups_attr: &str,
) -> Result<(String, Vec<String>), String> {
    parse_saml_response_xml_scoped(raw_or_b64, groups_attr, None)
}

/// Like [`parse_saml_response_xml`], but when `forced_scope` is set (signed
/// Assertion material from XML-DSig), only that scope is parsed.
pub fn parse_saml_response_xml_scoped(
    raw_or_b64: &str,
    groups_attr: &str,
    forced_scope: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let xml = if let Some(scope) = forced_scope {
        scope.to_string()
    } else if raw_or_b64.trim_start().starts_with('<') {
        raw_or_b64.to_string()
    } else {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_or_b64.trim())
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw_or_b64.trim()))
            .map_err(|e| format!("saml base64: {e}"))?;
        String::from_utf8(bytes).map_err(|e| format!("saml utf8: {e}"))?
    };

    let xml = crate::saml_dsig::strip_xml_comments(&xml)?;
    let xml = crate::saml_dsig::assertion_parse_scope(&xml);

    let subject = extract_tag(&xml, "NameID")
        .or_else(|| extract_tag(&xml, "saml:NameID"))
        .ok_or_else(|| "NameID missing".to_string())?;

    let mut groups = extract_attribute_values(&xml, groups_attr);
    if groups.is_empty() {
        groups = extract_attribute_values(&xml, "group");
    }
    Ok((subject, groups))
}

fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after = xml[start..].find('>')? + start + 1;
    let end = xml[after..].find(&close)? + after;
    Some(xml[after..end].trim().to_string())
}

fn extract_attribute_values(xml: &str, name: &str) -> Vec<String> {
    // Match <Attribute …> blocks (skip AttributeStatement / AttributeValue).
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(idx) = rest.find("<Attribute") {
        let after = &rest[idx..];
        if after.starts_with("<AttributeStatement") || after.starts_with("<AttributeValue") {
            rest = &rest[idx + 1..];
            continue;
        }
        let Some(end_rel) = after.find("</Attribute>") else {
            break;
        };
        let block = &after[..end_rel];
        let name_ok = block.contains(&format!("Name=\"{name}\""))
            || block.contains(&format!("Name='{name}'"))
            || block.contains(&format!("FriendlyName=\"{name}\""));
        if name_ok {
            let mut b = block;
            while let Some(v) = extract_tag(b, "AttributeValue")
                .or_else(|| extract_tag(b, "saml:AttributeValue"))
            {
                out.push(v.clone());
                if let Some(pos) = b.find(&v) {
                    b = &b[pos + v.len()..];
                } else {
                    break;
                }
            }
        }
        rest = &after[end_rel + "</Attribute>".len()..];
    }
    out
}

pub fn issue_session_token(
    admin_token: &str,
    subject: &str,
    role: AdminRole,
    groups: Vec<String>,
    ttl_secs: u64,
) -> Result<String, String> {
    let iat = now_unix();
    let claims = SessionClaims {
        sub: subject.to_string(),
        role: role.as_str().to_string(),
        auth: "saml".into(),
        groups,
        exp: iat.saturating_add(ttl_secs.max(60)),
        iat,
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(admin_token.as_bytes()),
    )
    .map_err(|e| e.to_string())
}

pub fn validate_session_token(
    admin_token: &str,
    token: &str,
) -> Result<AdminPrincipal, String> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_aud = false;
    let data = decode::<SessionClaims>(
        token,
        &DecodingKey::from_secret(admin_token.as_bytes()),
        &validation,
    )
    .map_err(|e| e.to_string())?;
    if data.claims.auth != "saml" {
        return Err("not a saml session".into());
    }
    let role = AdminRole::parse(&data.claims.role).unwrap_or(AdminRole::Viewer);
    Ok(AdminPrincipal {
        subject: data.claims.sub,
        role,
        auth: AdminAuthKind::Saml,
        tenants: Vec::new(),
    })
}

fn resolve_role(rbac: Option<&AdminRbacConfig>, groups: &[String]) -> AdminRole {
    match rbac {
        None => AdminRole::Viewer,
        Some(cfg) => cfg.resolve(groups),
    }
}

pub async fn saml_login(
    State(state): State<AdminAppState>,
    Query(q): Query<SamlLoginQuery>,
) -> Response {
    let admin = state.app.admin_config.load();
    let Some(cfg) = admin.saml.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"saml not configured"})),
        )
            .into_response();
    };
    let req_xml = build_authn_request(&cfg);
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(req_xml.as_bytes());
    // Deflate optional; many IdPs accept plain base64 for lab Redirect.
    let mut url = format!(
        "{}{}SAMLRequest={}",
        cfg.idp_sso_url,
        if cfg.idp_sso_url.contains('?') { "&" } else { "?" },
        urlencoding_encode(&b64)
    );
    if let Some(rs) = q.relay_state {
        // Drop unsafe absolute RelayState before it ever reaches the IdP.
        if validate_relay_state(&rs, &cfg.allowed_relay_origins).is_some() {
            url.push_str("&RelayState=");
            url.push_str(&urlencoding_encode(&rs));
        }
    }
    Redirect::temporary(&url).into_response()
}

fn urlencoding_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn saml_acs(
    State(state): State<AdminAppState>,
    form: Form<SamlAcsForm>,
) -> Response {
    let admin = state.app.admin_config.load();
    let Some(cfg) = admin.saml.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"saml not configured"})),
        )
            .into_response();
    };
    let Some(raw) = form.saml_response.as_deref() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"SAMLResponse required"})),
        )
            .into_response();
    };
    if cfg.require_signature {
        let Some(pem) = cfg.idp_certificate_pem.as_deref() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"require_signature set but no idp_certificate_pem"})),
            )
                .into_response();
        };
        let xml_for_sig = if raw.trim_start().starts_with('<') {
            raw.to_string()
        } else {
            use base64::Engine;
            match base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .or_else(|_| {
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw.trim())
                }) {
                Ok(b) => String::from_utf8(b).unwrap_or_default(),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({"error": format!("saml base64: {e}")})),
                    )
                        .into_response();
                }
            }
        };
        match crate::saml_dsig::verify_xml_signature_scoped(&xml_for_sig, pem) {
            Ok(signed_scope) => {
                let (subject, groups) =
                    match parse_saml_response_xml_scoped(raw, &cfg.groups_attribute, Some(&signed_scope))
                    {
                        Ok(v) => v,
                        Err(e) => {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error": e})),
                            )
                                .into_response();
                        }
                    };
                return finish_saml_login(
                    &state,
                    &cfg,
                    &subject,
                    groups,
                    form.relay_state.clone(),
                );
            }
            Err(e) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": format!("saml signature: {e}")})),
                )
                    .into_response();
            }
        }
    }

    let (subject, groups) = match parse_saml_response_xml(raw, &cfg.groups_attribute) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e})),
            )
                .into_response();
        }
    };
    finish_saml_login(&state, &cfg, &subject, groups, form.relay_state.clone())
}

pub async fn saml_acs_test(
    State(state): State<AdminAppState>,
    Json(body): Json<SamlTestAssertion>,
) -> Response {
    let admin = state.app.admin_config.load();
    let Some(cfg) = admin.saml.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"saml not configured"})),
        )
            .into_response();
    };
    if !cfg.allow_test_assertion {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error":"test assertions disabled"})),
        )
            .into_response();
    }
    // Second gate: lab-only env flag (config alone is not enough for identity injection).
    if std::env::var("PULSEGW_ALLOW_SAML_TEST").ok().as_deref() != Some("1") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "test assertions require PULSEGW_ALLOW_SAML_TEST=1"
            })),
        )
            .into_response();
    }
    finish_saml_login(&state, &cfg, &body.subject, body.groups, None)
}

pub async fn saml_exchange(
    State(state): State<AdminAppState>,
    Json(body): Json<SamlExchangeBody>,
) -> Response {
    let Some((access_token, expires_in, me)) = state.saml_codes.take(body.code.trim()) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "invalid or expired saml code"})),
        )
            .into_response();
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": expires_in,
            "me": me,
        })),
    )
        .into_response()
}

fn finish_saml_login(
    state: &AdminAppState,
    cfg: &AdminSamlConfig,
    subject: &str,
    mut groups: Vec<String>,
    relay_state: Option<String>,
) -> Response {
    // Enrich with SCIM group membership when present.
    if let Ok(dir) = state.scim.lock() {
        groups.extend(dir.groups_for_user(subject));
    }
    groups.sort();
    groups.dedup();

    let admin = state.app.admin_config.load();
    let role = resolve_role(admin.rbac.as_ref(), &groups);
    let token = match issue_session_token(
        &admin.token,
        subject,
        role,
        groups.clone(),
        cfg.session_ttl_secs,
    ) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e})),
            )
                .into_response();
        }
    };

    let mut principal = AdminPrincipal {
        subject: subject.to_string(),
        role,
        auth: AdminAuthKind::Saml,
        tenants: Vec::new(),
    };
    crate::tenancy::populate_principal_tenants(&mut principal, state.app.tenants.load().as_ref());

    if let Some(rs) = relay_state.as_deref() {
        if let Some(dest) = validate_relay_state(rs, &cfg.allowed_relay_origins) {
            // Never put JWTs in redirect URLs — issue a one-time code instead.
            let code = state
                .saml_codes
                .issue(token, cfg.session_ttl_secs, principal.clone());
            let sep = if dest.contains('?') { '&' } else { '?' };
            let redirect_to = format!("{dest}{sep}saml_code={code}");
            return Redirect::temporary(&redirect_to).into_response();
        }
    }

    let body = serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": cfg.session_ttl_secs,
        "me": principal,
        "relay_state": relay_state,
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_name_id_and_groups() {
        let xml = r#"
        <Response>
          <Assertion>
            <Subject><NameID>alice@corp</NameID></Subject>
            <AttributeStatement>
              <Attribute Name="groups">
                <AttributeValue>pulsegw-admins</AttributeValue>
                <AttributeValue>ops</AttributeValue>
              </Attribute>
            </AttributeStatement>
          </Assertion>
        </Response>"#;
        let (sub, groups) = parse_saml_response_xml(xml, "groups").unwrap();
        assert_eq!(sub, "alice@corp");
        assert!(groups.contains(&"pulsegw-admins".into()));
    }

    #[test]
    fn xsw_ignores_nameid_outside_assertion() {
        let xml = r#"
        <Response>
          <NameID>attacker@evil</NameID>
          <Assertion>
            <Subject><NameID>alice@corp</NameID></Subject>
          </Assertion>
        </Response>"#;
        let (sub, _) = parse_saml_response_xml(xml, "groups").unwrap();
        assert_eq!(sub, "alice@corp");
    }

    #[test]
    fn rejects_absolute_relay_without_allowlist() {
        assert!(validate_relay_state("https://evil.example/steal", &[]).is_none());
    }

    #[test]
    fn accepts_allowlisted_origin_only() {
        let allowed = vec!["https://admin.example".into()];
        let got =
            validate_relay_state("https://admin.example/login", &allowed).expect("allowed");
        assert!(got.starts_with("https://admin.example/login"));
        assert!(validate_relay_state("https://evil.example/login", &allowed).is_none());
    }

    #[test]
    fn accepts_safe_relative_relay() {
        assert_eq!(
            validate_relay_state("/login", &[]).as_deref(),
            Some("/login")
        );
        assert!(validate_relay_state("//evil.example/steal", &[]).is_none());
    }
}
