//! Fast keep-alive HTTP helpers for local / CI benchmarks.
//!
//! - default / `echo` — HTTP/1.1 keep-alive echo upstream
//! - `lb` — tiny round-robin reverse proxy in front of PulseGW replicas

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use clap::{Parser, Subcommand};
use http::{Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use tokio::net::TcpListener;
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(
    name = "pulsegw-echo",
    about = "Keep-alive echo upstream and tiny LB for PulseGW benches"
)]
struct Args {
    /// Echo listen address when no subcommand is given (compat with `make bench-echo`).
    #[arg(long, default_value = "127.0.0.1:9000", global = true)]
    listen: SocketAddr,

    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Keep-alive HTTP/1.1 echo.
    Echo,
    /// Round-robin HTTP reverse proxy over gateway replicas.
    Lb {
        /// Comma-separated `host:port` backends (PulseGW listeners).
        #[arg(long, value_delimiter = ',')]
        backends: Vec<String>,
    },
}

type BoxBody = http_body_util::combinators::BoxBody<Bytes, hyper::Error>;

fn full_body(b: impl Into<Bytes>) -> BoxBody {
    Full::new(b.into())
        .map_err(|never| match never {})
        .boxed()
}

async fn handle_echo(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path();
    if path == "/health" {
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(http::header::CONTENT_TYPE, "text/plain")
            .body(Full::new(Bytes::from_static(b"ok")))
            .expect("health response"));
    }

    let body = format!("echo path={path}");
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Full::new(Bytes::from(body)))
        .expect("echo response"))
}

async fn serve_echo(listen: SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind(listen).await?;
    info!(%listen, "pulsegw-echo listening (HTTP keep-alive)");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(conn) => conn,
            Err(err) => {
                warn!(error = %err, "accept failed");
                continue;
            }
        };
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let svc = service_fn(handle_echo);
            if let Err(err) = AutoBuilder::new(TokioExecutor::new())
                .serve_connection(io, svc)
                .await
            {
                tracing::debug!(%peer, error = %err, "connection closed with error");
            }
        });
    }
}

struct LbState {
    backends: Vec<String>,
    rr: AtomicUsize,
    client: Client<HttpConnector, BoxBody>,
}

impl LbState {
    fn next_backend(&self) -> &str {
        let i = self.rr.fetch_add(1, Ordering::Relaxed);
        &self.backends[i % self.backends.len()]
    }
}

async fn handle_lb(
    state: Arc<LbState>,
    req: Request<Incoming>,
) -> Result<Response<BoxBody>, Infallible> {
    let backend = state.next_backend().to_string();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();
    let target: Uri = match format!("http://{backend}{path_and_query}").parse() {
        Ok(u) => u,
        Err(e) => {
            warn!(error = %e, %backend, "bad backend uri");
            return Ok(Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(full_body(r#"{"error":"bad backend"}"#))
                .expect("response"));
        }
    };

    let (parts, body) = req.into_parts();
    let mut out = Request::from_parts(parts, body.map_err(|e| e).boxed());
    *out.uri_mut() = target;
    *out.version_mut() = http::Version::HTTP_11;
    if let Ok(v) = http::HeaderValue::from_str(&backend) {
        out.headers_mut().insert(http::header::HOST, v);
    }

    match state.client.request(out).await {
        Ok(resp) => {
            let (parts, body) = resp.into_parts();
            Ok(Response::from_parts(parts, body.map_err(|e| e).boxed()))
        }
        Err(err) => {
            warn!(error = %err, %backend, "lb upstream error");
            Ok(Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(full_body(r#"{"error":"backend error"}"#))
                .expect("response"))
        }
    }
}

async fn serve_lb(
    listen: SocketAddr,
    backends: Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if backends.is_empty() {
        return Err("lb requires at least one --backends host:port".into());
    }
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    let client = Client::builder(TokioExecutor::new()).build(connector);
    let state = Arc::new(LbState {
        backends,
        rr: AtomicUsize::new(0),
        client,
    });
    let listener = TcpListener::bind(listen).await?;
    info!(%listen, backends = ?state.backends, "pulsegw-echo lb listening");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(conn) => conn,
            Err(err) => {
                warn!(error = %err, "accept failed");
                continue;
            }
        };
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let svc = service_fn(move |req| handle_lb(Arc::clone(&state), req));
            if let Err(err) = AutoBuilder::new(TokioExecutor::new())
                .serve_connection(io, svc)
                .await
            {
                tracing::debug!(%peer, error = %err, "lb connection closed with error");
            }
        });
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    match args.cmd {
        None | Some(Command::Echo) => serve_echo(args.listen).await,
        Some(Command::Lb { backends }) => serve_lb(args.listen, backends).await,
    }
}
