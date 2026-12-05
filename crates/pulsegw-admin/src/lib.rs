//! Control-plane Admin API for dynamic route/upstream management.

mod auth;
mod handlers;
mod router;
mod surface;

pub use handlers::{reload_from_disk, ReloadResponse};
pub use router::{serve_admin, AdminApp};
pub use surface::AdminSurface;
