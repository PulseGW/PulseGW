//! Integration tests: mock upstream + proxy + admin hot-reload.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use pulsegw_admin::{serve_admin, AdminApp};
use pulsegw_config::load_from_yaml;
use pulsegw_core::{AppState, Route, RoutingTable, Upstream, UpstreamNode};
use pulsegw_proxy::{ensure_crypto_provider, ProxyServer};
use tokio::net::TcpListener;

fn init_crypto() {
    ensure_crypto_provider();
}

async fn bind_ephemeral() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

async fn spawn_echo_upstream() -> SocketAddr {
    let (listener, addr) = bind_ephemeral().await;
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let io = TokioIo::new(stream);
            tokio::spawn(async move {
                let svc = service_fn(|req: Request<Incoming>| async move {
                    let path = req.uri().path().to_string();
                    if path == "/health" {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(200)
                                .body(Full::new(Bytes::from_static(b"ok")))
                                .unwrap(),
                        );
                    }
                    let (parts, body) = req.into_parts();
                    let bytes = body.collect().await.unwrap().to_bytes();
                    let body = format!(
                        "method={} path={} body_len={}",
                        parts.method,
                        parts.uri.path(),
                        bytes.len()
                    );
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
                });
                let _ = AutoBuilder::new(hyper_util::rt::TokioExecutor::new())
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    addr
}

fn yaml_for(upstream_port: u16, proxy_port: u16, admin_port: u16) -> String {
    format!(
        r#"
listeners:
  - address: "127.0.0.1:{proxy_port}"
admin:
  address: "127.0.0.1:{admin_port}"
  token: "test-token"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {upstream_port}
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET, POST]
    upstream_id: echo
    plugins:
      - name: logging
        enabled: true
        config: {{}}
"#
    )
}

async fn http_get(uri: &str) -> (StatusCode, String) {
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn admin_request(
    method: &str,
    uri: &str,
    token: &str,
    body: Option<String>,
) -> (StatusCode, String) {
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let req = builder
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn proxy_forwards_to_upstream() {
    init_crypto();
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    let (admin_listener, admin_addr) = bind_ephemeral().await;
    let yaml = yaml_for(up.port(), proxy_addr.port(), admin_addr.port());
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, cfg.admin.token.clone());

    // Serve using already-bound listeners by spawning accept loops manually via serve on addr.
    // Drop listeners so ports are free for ProxyServer / admin bind.
    drop(proxy_listener);
    drop(admin_listener);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let proxy_state = state.clone();
    let admin_state = state.clone();
    tokio::spawn(async move {
        ProxyServer::new(proxy_state)
            .serve(proxy_addr)
            .await
            .unwrap();
    });
    tokio::spawn(async move {
        serve_admin(
            AdminApp::new(admin_state, None),
            admin_addr,
            pulsegw_admin::AdminSurface::Full,
        )
        .await
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (status, body) = http_get(&format!("http://{proxy_addr}/echo/hello")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("path=/echo/hello"), "body={body}");

    let (status, _) = http_get(&format!("http://{proxy_addr}/missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, health) = admin_request(
        "GET",
        &format!("http://{admin_addr}/admin/health"),
        "test-token",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(health.contains("\"status\":\"ok\""));
}

#[tokio::test]
async fn admin_hot_reload_adds_route() {
    init_crypto();
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    let (admin_listener, admin_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    drop(admin_listener);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let yaml = yaml_for(up.port(), proxy_addr.port(), admin_addr.port());
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, "test-token");

    tokio::spawn({
        let state = state.clone();
        async move {
            ProxyServer::new(state).serve(proxy_addr).await.unwrap();
        }
    });
    tokio::spawn({
        let state = state.clone();
        async move {
            serve_admin(
                AdminApp::new(state, None),
                admin_addr,
                pulsegw_admin::AdminSurface::Full,
            )
            .await
            .unwrap();
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (status, _) = http_get(&format!("http://{proxy_addr}/v2/item")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let route = Route {
        id: "v2".into(),
        uri: "/v2/*".into(),
        methods: vec!["GET".into()],
        hosts: vec![],
        upstream_id: "echo".into(),
        plugins: vec![],
        priority: 5,
timeout: None,
    tenant: None,
    };
    let (status, _) = admin_request(
        "POST",
        &format!("http://{admin_addr}/admin/routes"),
        "test-token",
        Some(serde_json::to_string(&route).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = http_get(&format!("http://{proxy_addr}/v2/item")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("path=/v2/item"), "body={body}");
}

#[tokio::test]
async fn api_key_plugin_short_circuits() {
    init_crypto();
    let up = spawn_echo_upstream().await;
    let cfg_yaml = format!(
        r#"
listeners:
  - address: "127.0.0.1:0"
admin:
  address: "127.0.0.1:0"
  token: "t"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {port}
routes:
  - id: secure
    uri: /secure/*
    methods: [GET]
    upstream_id: echo
    plugins:
      - name: api-key-auth
        enabled: true
        config:
          keys: ["good-key"]
"#,
        port = up.port()
    );
    // Override listener with real ephemeral ports.
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let mut cfg = load_from_yaml(&cfg_yaml).unwrap();
    cfg.listeners[0].address = proxy_addr.to_string();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, "t");

    tokio::spawn(async move {
        ProxyServer::new(state).serve(proxy_addr).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .uri(format!("http://{proxy_addr}/secure/x"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let req = Request::builder()
        .uri(format!("http://{proxy_addr}/secure/x"))
        .header("X-API-Key", "good-key")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn circuit_breaker_opens_after_failures() {
    use pulsegw_core::{CircuitBreakerConfig, PeerState};

    let peer = Arc::new(PeerState::new(
        UpstreamNode {
            host: "127.0.0.1".into(),
            port: 1,
            weight: 1,
        },
        0,
    ));
    let cfg = CircuitBreakerConfig {
        failure_threshold: 3,
        success_threshold: 1,
        open_ms: 60_000,
    };
    assert!(peer.circuit_allows(Some(&cfg)));
    peer.circuit_on_failure(Some(&cfg));
    peer.circuit_on_failure(Some(&cfg));
    peer.circuit_on_failure(Some(&cfg));
    assert!(!peer.circuit_allows(Some(&cfg)));
}

#[tokio::test]
async fn unhealthy_upstream_returns_503_retry_after() {
    init_crypto();
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Closed port — peer will be marked unhealthy before the request.
    let yaml = yaml_for(1, proxy_addr.port(), 1);
    let mut cfg = load_from_yaml(&yaml).unwrap();
    cfg.listeners[0].address = proxy_addr.to_string();
    let table = RoutingTable::build(&cfg).unwrap();
    table
        .upstreams
        .get("echo")
        .unwrap()
        .peers[0]
        .set_healthy(false);
    let state = AppState::new(table, "t");
    tokio::spawn(async move {
        ProxyServer::new(state).serve(proxy_addr).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .uri(format!("http://{proxy_addr}/echo/hello"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.headers()
            .get(http::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(
        String::from_utf8_lossy(&body).contains("no healthy upstream peers"),
        "body={body:?}"
    );
}

#[test]
fn routing_table_rejects_duplicate_route() {
    let up = Upstream {
        id: "u".into(),
        nodes: vec![UpstreamNode {
            host: "127.0.0.1".into(),
            port: 9,
            weight: 1,
        }],
        scheme: Default::default(),
        lb: Default::default(),
        health_check: None,
        circuit_breaker: None,
        hash_on: None,
        sticky_cookie: None,
        client_cert_file: None,
        client_key_file: None,
discovery: None,
    tenant: None,
    };
    let route = Route {
        id: "r".into(),
        uri: "/a".into(),
        methods: vec![],
        hosts: vec![],
        upstream_id: "u".into(),
        plugins: vec![],
        priority: 0,
timeout: None,
    tenant: None,
    };
    let cfg = pulsegw_core::GatewayConfig {
        listeners: vec![pulsegw_core::ListenerConfig {
            address: "0.0.0.0:1".into(),
            tls: None,
            protocol: pulsegw_core::ListenerProtocol::Http,
            upstream_id: None,
        }],
        admin: Default::default(),
        tenants: vec![],
        routes: vec![route.clone(), route],
        upstreams: vec![up],
        consumers: vec![],
    };
    assert!(RoutingTable::build(&cfg).is_err());
}

#[tokio::test]
async fn streams_large_request_body() {
    init_crypto();
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let yaml = yaml_for(up.port(), proxy_addr.port(), 1);
    let mut cfg = load_from_yaml(&yaml).unwrap();
    cfg.listeners[0].address = proxy_addr.to_string();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, "t");
    tokio::spawn(async move {
        ProxyServer::new(state).serve(proxy_addr).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let payload = vec![b'x'; 64 * 1024];
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .method("POST")
        .uri(format!("http://{proxy_addr}/echo/big"))
        .body(Full::new(Bytes::from(payload)))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("body_len=65536"), "body={text}");
}

#[tokio::test]
async fn persists_admin_route_to_disk() {
    init_crypto();
    let up = spawn_echo_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("gateway.yaml");

    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    let (admin_listener, admin_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    drop(admin_listener);
    tokio::time::sleep(Duration::from_millis(40)).await;

    let yaml = yaml_for(up.port(), proxy_addr.port(), admin_addr.port());
    std::fs::write(&config_path, &yaml).unwrap();
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, Some(config_path.clone()))
        .with_persist_to_disk(true);

    tokio::spawn({
        let state = state.clone();
        async move {
            ProxyServer::new(state).serve(proxy_addr).await.unwrap();
        }
    });
    tokio::spawn({
        let state = state.clone();
        async move {
            serve_admin(
                AdminApp::new(state, None),
                admin_addr,
                pulsegw_admin::AdminSurface::Full,
            )
            .await
            .unwrap();
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let route = Route {
        id: "persisted".into(),
        uri: "/persisted".into(),
        methods: vec!["GET".into()],
        hosts: vec![],
        upstream_id: "echo".into(),
        plugins: vec![],
        priority: 1,
timeout: None,
    tenant: None,
    };
    let (status, _) = admin_request(
        "POST",
        &format!("http://{admin_addr}/admin/routes"),
        "test-token",
        Some(serde_json::to_string(&route).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let reloaded = pulsegw_config::load_from_file(&config_path).unwrap();
    assert!(
        reloaded.routes.iter().any(|r| r.id == "persisted"),
        "persisted route missing from {:?}",
        reloaded.routes.iter().map(|r| &r.id).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn tls_listener_terminates_https() {
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, ServerName};
    use tokio_rustls::TlsConnector;

    init_crypto();
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("server.crt");
    let key_path = dir.path().join("server.key");

    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress(std::net::IpAddr::V4(
            std::net::Ipv4Addr::LOCALHOST,
        )));
    let key_pair = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key_pair).unwrap();
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, key_pair.serialize_pem()).unwrap();

    let yaml = format!(
        r#"
listeners:
  - address: "{proxy_addr}"
    tls:
      cert_file: "{cert}"
      key_file: "{key}"
admin:
  address: "127.0.0.1:0"
  token: "t"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {up_port}
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET]
    upstream_id: echo
"#,
        proxy_addr = proxy_addr,
        cert = cert_path.display(),
        key = key_path.display(),
        up_port = up.port()
    );
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    let listeners = cfg.listeners.clone();

    tokio::spawn(async move {
        ProxyServer::new(state)
            .serve_listeners(listeners)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut root = rustls::RootCertStore::empty();
    root.add(CertificateDer::from(cert.der().to_vec())).unwrap();
    let client_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(root)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let tcp = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
    let server_name = ServerName::try_from("localhost").unwrap();
    let tls = connector.connect(server_name, tcp).await.unwrap();
    let io = TokioIo::new(tls);

    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let req = Request::builder()
        .uri(format!("https://localhost/echo/tls"))
        .header("host", "localhost")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(
        String::from_utf8_lossy(&body).contains("path=/echo/tls"),
        "unexpected body"
    );
}

#[tokio::test]
async fn tls_http2_client_to_http1_upstream() {
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, ServerName};
    use tokio_rustls::TlsConnector;

    init_crypto();
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("server.crt");
    let key_path = dir.path().join("server.key");

    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress(std::net::IpAddr::V4(
            std::net::Ipv4Addr::LOCALHOST,
        )));
    let key_pair = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key_pair).unwrap();
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, key_pair.serialize_pem()).unwrap();

    let yaml = format!(
        r#"
listeners:
  - address: "{proxy_addr}"
    tls:
      cert_file: "{cert}"
      key_file: "{key}"
admin:
  address: "127.0.0.1:0"
  token: "t"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {up_port}
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET]
    upstream_id: echo
"#,
        proxy_addr = proxy_addr,
        cert = cert_path.display(),
        key = key_path.display(),
        up_port = up.port()
    );
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    let listeners = cfg.listeners.clone();

    tokio::spawn(async move {
        ProxyServer::new(state)
            .serve_listeners(listeners)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut root = rustls::RootCertStore::empty();
    root.add(CertificateDer::from(cert.der().to_vec())).unwrap();
    let mut client_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(root)
        .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"h2".to_vec()];
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let tcp = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
    let server_name = ServerName::try_from("localhost").unwrap();
    let tls = connector.connect(server_name, tcp).await.unwrap();
    let io = TokioIo::new(tls);

    let (mut sender, conn) =
        hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), io)
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let req = Request::builder()
        .uri(format!("https://localhost/echo/h2"))
        .header("host", "localhost")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "h2 client → cleartext h1 upstream should work"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(
        String::from_utf8_lossy(&body).contains("path=/echo/h2"),
        "unexpected body"
    );
}

#[tokio::test]
async fn tcp_stream_proxy_tunnels_bytes() {
    init_crypto();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Raw TCP echo upstream.
    let (up_listener, up_addr) = bind_ephemeral().await;
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = up_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                if let Ok(n) = stream.read(&mut buf).await {
                    let _ = stream.write_all(&buf[..n]).await;
                }
            });
        }
    });

    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let yaml = format!(
        r#"
listeners:
  - address: "127.0.0.1:{proxy_port}"
    protocol: tcp
    upstream_id: echo
admin:
  address: "127.0.0.1:0"
  token: "test-token"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {up_port}
routes: []
"#,
        proxy_port = proxy_addr.port(),
        up_port = up_addr.port(),
    );
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    let listeners = cfg.listeners.clone();
    tokio::spawn(async move {
        ProxyServer::new(state)
            .serve_listeners(listeners)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let mut client = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
    client.write_all(b"ping-tcp").await.unwrap();
    let mut buf = [0u8; 16];
    let n = client.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"ping-tcp");
}
