mod api_key;
mod cors;
mod jwt;
mod logging;
mod rate_limit;

pub use api_key::*;
pub use cors::*;
pub use jwt::*;
pub use logging::*;
pub use rate_limit::*;

use bytes::Bytes;
use http::{header, Response, StatusCode};
use http_body_util::Full;

use crate::trait_plugin::BoxBody;

pub(crate) fn json_response(status: StatusCode, body: &str) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("valid response")
}
