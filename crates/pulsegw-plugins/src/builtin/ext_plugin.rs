//! External sidecar plugin (HTTP or Unix socket JSON RPC).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;

use crate::builtin::json_response;
use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

#[derive(Clone, Debug, Deserialize)]
struct ExtPluginConfig {
    /// HTTP(S) URL of the sidecar (e.g. `http://127.0.0.1:9099/ext`).
    #[serde(default)]
    http_url: Option<String>,
    /// Unix domain socket path for HTTP/1 over UDS.
    #[serde(default)]
    unix_socket: Option<String>,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    50
}

#[derive(Serialize)]
struct ExtRequest<'a> {
    method: &'a str,
    path: &'a str,
    headers: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct ExtResponse {
    #[serde(default = "default_action")]
    action: String,
    status: Option<u16>,
    body: Option<String>,
    #[serde(default)]
    set_headers: HashMap<String, String>,
    #[serde(default)]
    remove_headers: Vec<String>,
    #[serde(default)]
    set_ext: HashMap<String, String>,
}

fn default_action() -> String {
    "continue".into()
}

pub struct ExtPlugin {
    http_url: Option<String>,
    unix_socket: Option<String>,
    timeout: Duration,
}

async fn call_http(url: &str, payload: &[u8], timeout: Duration) -> PluginResult<ExtResponse> {
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::copy_from_slice(payload)))
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?;
    let fut = client.request(req);
    let resp = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| PluginError::Runtime("ext-plugin".into(), "timeout".into()))?
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?;
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?
        .to_bytes();
    serde_json::from_slice(&bytes)
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), format!("bad response json: {e}")))
}

async fn call_unix(path: &str, payload: &[u8], timeout: Duration) -> PluginResult<ExtResponse> {
    let connect = UnixStream::connect(path);
    let stream = tokio::time::timeout(timeout, connect)
        .await
        .map_err(|_| PluginError::Runtime("ext-plugin".into(), "unix connect timeout".into()))?
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), format!("unix connect: {e}")))?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), format!("handshake: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri(Uri::from_static("http://localhost/ext"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::HOST, "localhost")
        .body(Full::new(Bytes::copy_from_slice(payload)))
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?;
    let fut = sender.send_request(req);
    let resp = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| PluginError::Runtime("ext-plugin".into(), "timeout".into()))?
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?;
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), e.to_string()))?
        .to_bytes();
    serde_json::from_slice(&bytes)
        .map_err(|e| PluginError::Runtime("ext-plugin".into(), format!("bad response json: {e}")))
}

#[async_trait]
impl Plugin for ExtPlugin {
    fn name(&self) -> &str {
        "ext-plugin"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let mut headers = HashMap::new();
        for (k, v) in req.headers().iter() {
            if let Ok(s) = v.to_str() {
                headers.insert(k.as_str().to_string(), s.to_string());
            }
        }
        let payload = ExtRequest {
            method: req.method().as_str(),
            path: req.uri().path(),
            headers,
        };
        let body = serde_json::to_vec(&payload).map_err(|e| {
            PluginError::Runtime("ext-plugin".into(), format!("serialize: {e}"))
        })?;

        let ext = if let Some(url) = &self.http_url {
            call_http(url, &body, self.timeout).await?
        } else if let Some(sock) = &self.unix_socket {
            call_unix(sock, &body, self.timeout).await?
        } else {
            return Err(PluginError::Config(
                "ext-plugin".into(),
                "http_url or unix_socket required".into(),
            ));
        };

        for name in &ext.remove_headers {
            if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                req.headers_mut().remove(hn);
            }
        }
        for (name, value) in &ext.set_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req.headers_mut().insert(hn, hv);
            }
        }
        for (k, v) in &ext.set_ext {
            ctx.set_ext(k.clone(), v.clone());
        }

        if ext.action.eq_ignore_ascii_case("reject") {
            let status =
                StatusCode::from_u16(ext.status.unwrap_or(403)).unwrap_or(StatusCode::FORBIDDEN);
            let body = ext
                .body
                .unwrap_or_else(|| r#"{"error":"rejected by ext-plugin"}"#.into());
            return Ok(PluginAction::ShortCircuit(json_response(status, &body)));
        }

        Ok(PluginAction::Continue)
    }
}

pub struct ExtPluginFactory;

impl PluginFactory for ExtPluginFactory {
    fn name(&self) -> &'static str {
        "ext-plugin"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: ExtPluginConfig = serde_json::from_value(config.clone()).map_err(|e| {
            PluginError::Config("ext-plugin".into(), e.to_string())
        })?;
        let has_http = cfg
            .http_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_unix = cfg
            .unix_socket
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_http == has_unix {
            return Err(PluginError::Config(
                "ext-plugin".into(),
                "set exactly one of http_url or unix_socket".into(),
            ));
        }
        Ok(Arc::new(ExtPlugin {
            http_url: cfg.http_url.filter(|s| !s.trim().is_empty()),
            unix_socket: cfg.unix_socket.filter(|s| !s.trim().is_empty()),
            timeout: Duration::from_millis(cfg.timeout_ms.max(1)),
        }))
    }
}
