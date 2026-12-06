use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{serve_admin, AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AdminRbacConfig, AdminRole, AdminSamlConfig, AdminScimConfig, AppState,
    GatewayConfig, ListenerConfig, RoutingTable,
};

async fn spawn_admin() -> SocketAddr {
    // Safety gate for /admin/auth/saml/acs/test (lab only).
    unsafe { std::env::set_var("PULSEGW_ALLOW_SAML_TEST", "1") };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let mut map = std::collections::BTreeMap::new();
    map.insert("pulsegw-admins".into(), AdminRole::Admin);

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
            rbac: Some(AdminRbacConfig {
                claim: "groups".into(),
                map,
                default_role: AdminRole::Viewer,
            }),
            gitops: None,
            ha: None,
            saml: Some(AdminSamlConfig {
                entity_id: "pulsegw".into(),
                acs_url: format!("http://{addr}/admin/auth/saml/acs"),
                idp_sso_url: "https://idp.example/sso".into(),
                idp_certificate_pem: None,
                require_signature: false,
                groups_attribute: "groups".into(),
                allow_test_assertion: true,
                session_ttl_secs: 3600,
                allowed_relay_origins: vec![],
            }),
            scim: Some(AdminScimConfig {
                token: "scim-secret".into(),
                base_path: "/scim/v2".into(),
                persist_path: None,
            }),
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
async fn saml_test_acs_and_scim_provisioning() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let methods: serde_json::Value = client
        .get(format!("{base}/admin/auth/methods"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(methods["saml"].is_object());
    assert!(methods["scim"].is_object());

    // SCIM create user + group
    let res = client
        .post(format!("{base}/scim/v2/Users"))
        .header("Authorization", "Bearer scim-secret")
        .json(&serde_json::json!({
            "userName": "alice@corp",
            "displayName": "Alice",
            "active": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201, "{}", res.text().await.unwrap_or_default());
    let user: serde_json::Value = res.json().await.unwrap();
    let uid = user["id"].as_str().unwrap().to_string();

    let res = client
        .post(format!("{base}/scim/v2/Groups"))
        .header("Authorization", "Bearer scim-secret")
        .json(&serde_json::json!({
            "displayName": "pulsegw-admins",
            "members": [{"value": uid}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);

    let res = client
        .post(format!("{base}/admin/auth/saml/acs/test"))
        .json(&serde_json::json!({
            "subject": "alice@corp",
            "groups": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap_or_default());
    let session: serde_json::Value = res.json().await.unwrap();
    let token = session["access_token"].as_str().unwrap();
    // SCIM group enrichment → admin role
    assert_eq!(session["me"]["role"], "admin");
    assert_eq!(session["me"]["auth"], "saml");

    let res = client
        .get(format!("{base}/admin/me"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let me: serde_json::Value = res.json().await.unwrap();
    assert_eq!(me["subject"], "alice@corp");
    assert_eq!(me["role"], "admin");
}
