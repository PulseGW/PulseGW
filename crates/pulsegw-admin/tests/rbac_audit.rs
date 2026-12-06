use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AdminRbacConfig, AdminRole, AppState, GatewayConfig, ListenerConfig, Route,
    RoutingTable, Upstream, UpstreamNode,
};
use tokio::net::TcpListener;

async fn bind_ephemeral() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

fn sample_config(admin_port: u16, rbac: Option<AdminRbacConfig>) -> GatewayConfig {
    GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: format!("127.0.0.1:{admin_port}"),
            token: "test-token".into(),
            oidc: None,
            rbac,
            gitops: None,
            ha: None,
            saml: None,
            scim: None,
            license: None,
            persist: None,
            cors_origins: vec![],
        },
        tenants: vec![],
        routes: vec![Route {
            id: "echo".into(),
            uri: "/echo".into(),
            methods: vec!["GET".into()],
            hosts: vec![],
            upstream_id: "echo".into(),
            plugins: vec![],
            priority: 0,
timeout: None,
        tenant: None,
        }],
        upstreams: vec![Upstream {
            id: "echo".into(),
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
        }],
        consumers: vec![],
    }
}

async fn spawn_admin(rbac: Option<AdminRbacConfig>) -> SocketAddr {
    let (listener, addr) = bind_ephemeral().await;
    drop(listener);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let cfg = sample_config(addr.port(), rbac);
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);

    tokio::spawn(async move {
        pulsegw_admin::serve_admin(
            AdminApp::new(state, None),
            addr,
            AdminSurface::Full,
        )
        .await
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

async fn request(
    method: &str,
    url: &str,
    token: &str,
    body: Option<&str>,
) -> (u16, String, Option<String>) {
    let client = reqwest::Client::new();
    let mut builder = match method {
        "GET" => client.get(url),
        "POST" => client.post(url),
        "PUT" => client.put(url),
        "DELETE" => client.delete(url),
        _ => panic!("unsupported method"),
    };
    builder = builder.header("Authorization", format!("Bearer {token}"));
    if let Some(body) = body {
        builder = builder
            .header("Content-Type", "application/json")
            .body(body.to_string());
    }
    let res = builder.send().await.unwrap();
    let status = res.status().as_u16();
    let audit = res
        .headers()
        .get("x-pulsegw-audit-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = res.text().await.unwrap();
    (status, text, audit)
}

#[tokio::test]
async fn me_and_audit_with_token_superadmin() {
    let addr = spawn_admin(None).await;
    let base = format!("http://{addr}");

    let (status, body, _) = request("GET", &format!("{base}/admin/me"), "test-token", None).await;
    assert_eq!(status, 200, "{body}");
    let me: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(me["subject"], "admin-token");
    assert_eq!(me["role"], "superadmin");
    assert_eq!(me["auth"], "token");

    let route = serde_json::json!({
        "id": "r1",
        "uri": "/r1",
        "methods": ["GET"],
        "hosts": [],
        "upstream_id": "echo",
        "plugins": [],
        "priority": 1,
        "timeout": null
    });
    let (status, body, audit_id) = request(
        "POST",
        &format!("{base}/admin/routes"),
        "test-token",
        Some(&route.to_string()),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(audit_id.is_some(), "missing audit header");

    let (status, body, _) = request("GET", &format!("{base}/admin/audit"), "test-token", None).await;
    assert_eq!(status, 200, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    let items = list["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert_eq!(items[0]["action"], "route.upsert");
    assert_eq!(items[0]["actor"], "admin-token");
}

#[tokio::test]
async fn unauthorized_without_token() {
    let addr = spawn_admin(None).await;
    let client = reqwest::Client::new();
    let res = client
        .get(format!("http://{addr}/admin/me"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 401);
}

#[tokio::test]
async fn rbac_resolve_prefers_highest_role() {
    let mut map = BTreeMap::new();
    map.insert("pulsegw-viewers".into(), AdminRole::Viewer);
    map.insert("pulsegw-admins".into(), AdminRole::Admin);
    let cfg = AdminRbacConfig {
        claim: "groups".into(),
        map,
        default_role: AdminRole::Viewer,
    };
    assert_eq!(
        cfg.resolve(&["pulsegw-viewers".into(), "pulsegw-admins".into()]),
        AdminRole::Admin
    );
    assert_eq!(cfg.resolve(&["unknown".into()]), AdminRole::Viewer);
}
