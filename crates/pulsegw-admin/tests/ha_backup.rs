use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{serve_admin, AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AdminHaConfig, AppState, GatewayConfig, ListenerConfig, RoutingTable,
};

async fn spawn_admin() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let cfg = GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: addr.to_string(),
            token: "test-token".into(),
            oidc: None,
            rbac: None,
            gitops: None,
            ha: Some(AdminHaConfig {
                enabled: false,
                ..Default::default()
            }),
            saml: None,
            scim: None,
            license: None,
            persist: None,
            cors_origins: vec![],
        },
        tenants: vec![],
        routes: vec![],
        upstreams: vec![],
        consumers: vec![],
    };
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    tokio::spawn(async move {
        serve_admin(AdminApp::new(state, None), addr, AdminSurface::Full)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

#[tokio::test]
async fn backup_and_restore_roundtrip() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let auth = |req: reqwest::RequestBuilder| req.header("Authorization", "Bearer test-token");

    let res = auth(client.get(format!("{base}/admin/ha")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ha: serde_json::Value = res.json().await.unwrap();
    assert_eq!(ha["is_leader"], true);

    // Mutate to create version 2.
    let res = auth(client.post(format!("{base}/admin/consumers")))
        .json(&serde_json::json!({
            "username": "u1",
            "api_key": "k1",
            "labels": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap_or_default());

    let backup: serde_json::Value = auth(client.get(format!("{base}/admin/config/backup")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(backup["versions"].as_array().unwrap().len() >= 2);

    let res = auth(client.post(format!("{base}/admin/config/restore")))
        .json(&backup)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap_or_default());

    let res = auth(client.get(format!("{base}/admin/consumers")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap_or_default());
    let consumers: Vec<serde_json::Value> = res.json().await.unwrap();
    assert!(consumers.iter().any(|c| c["username"] == "u1"));
}
