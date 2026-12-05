//! Endpoint × role matrix for the Admin API.

use axum::http::Method;
use pulsegw_core::AdminRole;

/// Minimum role required for `method` + `path`.
pub fn required_role(method: &Method, path: &str) -> AdminRole {
    // Public paths are skipped before this is consulted.
    if path == "/admin/me" || path == "/admin/audit" {
        return AdminRole::Viewer;
    }

    match *method {
        Method::GET | Method::HEAD => AdminRole::Viewer,
        Method::POST if path == "/admin/config/reload" => AdminRole::Admin,
        Method::POST if path == "/admin/config/import" => AdminRole::Admin,
        Method::POST if path == "/admin/config/restore" => AdminRole::Admin,
        Method::POST if path.starts_with("/admin/config/versions/") && path.ends_with("/rollback") => {
            AdminRole::Admin
        }
        Method::POST if path == "/admin/plugins/wasm" => AdminRole::Admin,
        Method::POST if path == "/admin/secrets/bindings" => AdminRole::Admin,
        Method::POST if path.starts_with("/admin/secrets/") && path.ends_with("/rotate") => {
            AdminRole::Admin
        }
        Method::DELETE if path.starts_with("/admin/secrets/") => AdminRole::Admin,
        Method::PUT if path.starts_with("/admin/tenants/") && path.ends_with("/quotas") => {
            AdminRole::Admin
        }
        Method::PUT if path.starts_with("/admin/tenants/") && path.ends_with("/ai-policy") => {
            AdminRole::Admin
        }
        Method::POST
            if path.starts_with("/admin/changes/")
                && (path.ends_with("/approve")
                    || path.ends_with("/apply")
                    || path.ends_with("/reject")) =>
        {
            AdminRole::Admin
        }
        Method::POST if path == "/admin/gitops/webhook" => AdminRole::Operator,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH => AdminRole::Operator,
        _ => AdminRole::Admin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_basics() {
        assert_eq!(
            required_role(&Method::GET, "/admin/routes"),
            AdminRole::Viewer
        );
        assert_eq!(
            required_role(&Method::POST, "/admin/routes"),
            AdminRole::Operator
        );
        assert_eq!(
            required_role(&Method::DELETE, "/admin/routes/x"),
            AdminRole::Operator
        );
        assert_eq!(
            required_role(&Method::POST, "/admin/config/reload"),
            AdminRole::Admin
        );
        assert_eq!(
            required_role(&Method::POST, "/admin/plugins/wasm"),
            AdminRole::Admin
        );
        assert_eq!(
            required_role(&Method::POST, "/admin/config/import"),
            AdminRole::Admin
        );
        assert_eq!(
            required_role(&Method::POST, "/admin/config/versions/3/rollback"),
            AdminRole::Admin
        );
    }
}
