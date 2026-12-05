//! Control-plane Admin API for dynamic route/upstream management.

mod auth;
mod handlers;
mod router;

pub use router::serve_admin;
pub use router::AdminApp;
