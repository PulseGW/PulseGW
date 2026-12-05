use std::time::Duration;

use bytes::Bytes;
use http::{header, HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use pulsegw_core::{PeerState, TimeoutConfig, UpstreamRuntime};
use tracing::{debug, warn};

pub type BoxBody = Full<Bytes>;
pub type HttpClient = Client<HttpConnector, BoxBody>;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "proxy-connection",
];

pub fn build_client() -> HttpClient {
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.set_connect_timeout(Some(Duration::from_secs(5)));
    Client::builder(TokioExecutor::new()).build(connector)
}

pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
    // Also remove headers listed in Connection.
    if let Some(conn) = headers.get(header::CONNECTION).cloned() {
        if let Ok(v) = conn.to_str() {
            for part in v.split(',') {
                let name = part.trim();
                if !name.is_empty() {
                    if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                        headers.remove(hn);
                    }
                }
            }
        }
    }
}

pub fn inject_forward_headers(headers: &mut HeaderMap, client_addr: Option<&str>) {
    if let Some(addr) = client_addr {
        match headers.entry(HeaderName::from_static("x-forwarded-for")) {
            http::header::Entry::Vacant(e) => {
                if let Ok(v) = HeaderValue::from_str(addr) {
                    e.insert(v);
                }
            }
            http::header::Entry::Occupied(mut e) => {
                let current = e.get().to_str().unwrap_or("").to_string();
                let merged = if current.is_empty() {
                    addr.to_string()
                } else {
                    format!("{current}, {addr}")
                };
                if let Ok(v) = HeaderValue::from_str(&merged) {
                    e.insert(v);
                }
            }
        }
    }
    headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static("http"),
    );
}

/// Forward a buffered request body to the selected peer.
pub async fn forward_request(
    client: &HttpClient,
    upstream: &UpstreamRuntime,
    peer: &PeerState,
    mut req: Request<BoxBody>,
    client_addr: Option<&str>,
    route_timeout: Option<&TimeoutConfig>,
) -> Result<Response<BoxBody>, ForwardError> {
    let timeout_cfg = route_timeout.cloned().unwrap_or_else(|| upstream.timeout.clone());

    strip_hop_by_hop(req.headers_mut());
    inject_forward_headers(req.headers_mut(), client_addr);

    let authority = peer.node.authority();
    req.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(&authority).map_err(|e| ForwardError::InvalidHost(e.to_string()))?,
    );

    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    let uri_str = format!(
        "{}://{}{}",
        upstream.scheme.as_str(),
        authority,
        path_and_query
    );
    let uri: Uri = uri_str
        .parse()
        .map_err(|e: http::uri::InvalidUri| ForwardError::InvalidUri(e.to_string()))?;
    *req.uri_mut() = uri;

    debug!(
        upstream = %upstream.id,
        peer = %authority,
        method = %req.method(),
        "forwarding request"
    );

    let fut = client.request(req);
    let result = tokio::time::timeout(Duration::from_millis(timeout_cfg.request_ms), fut).await;

    match result {
        Ok(Ok(resp)) => {
            let (parts, body) = resp.into_parts();
            let collected = body
                .collect()
                .await
                .map_err(|e| ForwardError::Body(e.to_string()))?;
            let mut out = Response::from_parts(parts, Full::new(collected.to_bytes()));
            strip_hop_by_hop(out.headers_mut());
            Ok(out)
        }
        Ok(Err(e)) => {
            warn!(error = %e, peer = %authority, "upstream request failed");
            Err(ForwardError::Hyper(e.to_string()))
        }
        Err(_) => {
            warn!(peer = %authority, "upstream request timed out");
            Err(ForwardError::Timeout)
        }
    }
}

pub fn error_response(status: StatusCode, msg: &str) -> Response<BoxBody> {
    let body = format!(r#"{{"error":"{msg}"}}"#);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .expect("valid response")
}

#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    #[error("invalid host: {0}")]
    InvalidHost(String),
    #[error("invalid uri: {0}")]
    InvalidUri(String),
    #[error("hyper error: {0}")]
    Hyper(String),
    #[error("body error: {0}")]
    Body(String),
    #[error("upstream timeout")]
    Timeout,
}
