mod acl;
mod ai_proxy;
mod api_key;
mod cors;
mod ip_restriction;
mod jwt;
mod key_auth;
mod logging;
mod proxy_rewrite;
mod rate_limit;
mod request_id;
mod retry;

pub use acl::*;
pub use ai_proxy::*;
pub use api_key::*;
pub use cors::*;
pub use ip_restriction::*;
pub use jwt::*;
pub use key_auth::*;
pub use logging::*;
pub use proxy_rewrite::*;
pub use rate_limit::*;
pub use request_id::*;
pub use retry::*;

use http::{header, Response, StatusCode};

use crate::trait_plugin::{full_body, BoxBody};

pub(crate) fn json_response(status: StatusCode, body: &str) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(full_body(body.to_string()))
        .expect("valid response")
}
