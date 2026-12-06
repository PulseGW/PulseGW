use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AppState, Consumer, GatewayConfig, ListenerConfig, Route, RoutingTable, Upstream,
    UpstreamNode,
};
use tokio::net::TcpListener;

async fn spawn_admin() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    tokio::time::sleep(Duration::from_millis(20)).await;

    unsafe {
        std::env::set_var("PULSEGW_SECRET_ITEST_KEY", "resolved-key-value");
    }

    let cfg = GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: format!("127.0.0.1:{}", addr.port()),
            token: "test-token".into(),
            oidc: None,
            rbac: None,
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
        consumers: vec![Consumer {
            username: "alice".into(),
            api_key: "env:PULSEGW_SECRET_ITEST_KEY".into(),
            labels: Default::default(),
            tenant: None,
            keys: vec![],
        }],
    };
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    tokio::spawn(async move {
        pulsegw_admin::serve_admin(AdminApp::new(state, None), addr, AdminSurface::Full)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

#[tokio::test]
async fn binding_crud_and_consumer_redaction() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let res = client
        .post(format!("{base}/admin/secrets/bindings"))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({
            "name": "demo",
            "ref": "env:PULSEGW_SECRET_ITEST_KEY",
            "description": "integration"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["resolved"], true);
    assert!(body.get("value").is_none());

    let res = client
        .get(format!("{base}/admin/secrets"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let list: serde_json::Value = res.json().await.unwrap();
    assert_eq!(list["items"][0]["name"], "demo");

    let res = client
        .get(format!("{base}/admin/consumers"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let consumers: Vec<serde_json::Value> = res.json().await.unwrap();
    let alice = consumers.iter().find(|c| c["username"] == "alice").unwrap();
    // Resolved runtime value must not leak via Admin GET.
    assert_eq!(alice["api_key"], "***");
}
