mod acl;
mod ai_proxy;
mod api_key;
mod canary;
mod cors;
mod ext_plugin;
mod fault_injection;
mod guardrails;
mod ip_restriction;
mod jwt;
mod key_auth;
mod oidc;
mod logging;
mod prompt_redaction;
mod proxy_rewrite;
mod quota;
mod rate_limit;
mod request_id;
mod request_validation;
mod response_cache;
mod retry;
mod waf_basic;

pub use acl::*;
pub use ai_proxy::*;
pub use api_key::*;
pub use canary::*;
pub use cors::*;
pub use ext_plugin::*;
pub use fault_injection::*;
pub use guardrails::*;
pub use ip_restriction::*;
pub use jwt::*;
pub use key_auth::*;
pub use oidc::*;
pub use logging::*;
pub use prompt_redaction::*;
pub use proxy_rewrite::*;
pub use quota::*;
pub use rate_limit::*;
pub use request_id::*;
pub use request_validation::*;
pub use response_cache::*;
pub use retry::*;
pub use waf_basic::*;

use http::{header, Response, StatusCode};

use crate::trait_plugin::{full_body, BoxBody};

pub(crate) fn json_response(status: StatusCode, body: &str) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(full_body(body.to_string()))
        .expect("valid response")
}
