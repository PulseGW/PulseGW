//! Control-plane Admin API for dynamic route/upstream management.

mod audit;
mod auth;
mod change_store;
mod changes_api;
mod config_api;
mod consumers_api;
mod ha;
mod handlers;
mod license;
mod principal;
mod rbac;
mod router;
mod saml;
mod saml_dsig;
mod scim;
mod store_persist;
mod secrets_api;
mod store;
mod surface;
mod tenancy;
mod tenants_api;
mod usage_api;

pub use license::{check_license, load_license, LicenseStatus};

pub use handlers::{reload_from_disk, ReloadResponse};
pub use principal::{AdminAuthKind, AdminPrincipal};
pub use router::{serve_admin, AdminApp, AdminAppState};
pub use store::VersionedConfigStore;
pub use surface::AdminSurface;
