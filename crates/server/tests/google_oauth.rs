//! Google sign-in through the HTTP API (browser redirect flow) against mocks.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_server::{AppState, router};
use torg_sync::mock_google::{CLIENT_ID, CLIENT_SECRET, MockGoogle};
use tower::ServiceExt;

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    (
        st,
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap(),
    )
}

async fn login(app: &Router, core: &Core, name: &str, role: Role) -> String {
    core.create_user(
        &AdminCtx::local_operator(),
        NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role,
        },
    )
    .await
    .unwrap();
    let (_, t) = call(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({"username": name, "password": "password123"})),
    )
    .await;
    serde_json::from_str::<Value>(&t).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test]
async fn browser_redirect_flow() {
    let email = "lam@example.com";
    let m = MockGoogle::start().await;
    let dir = tempfile::tempdir().unwrap();
    // Google Calendar v3 sync works with default CoreConfig (oauth_sync: false).
    let core = Core::open(
        dir.path().join("db"),
        SecretBox::from_key(&[4; 32]),
        CoreConfig::default(),
    )
    .await
    .unwrap();
    let app = router(AppState::new(core.clone()));
    let admin = login(&app, &core, "admin", Role::Admin).await;
    let lam = login(&app, &core, "lam", Role::User).await;

    // Users can't see or change OAuth settings.
    let (st, _) = call(
        &app,
        Method::GET,
        "/api/admin/oauth/google",
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call(
        &app,
        Method::PUT,
        "/api/admin/server",
        Some(&admin),
        Some(json!({"public_url": "https://org.example.com/"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call(
        &app,
        Method::PUT,
        "/api/admin/oauth/google",
        Some(&admin),
        Some(json!({
            "client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
            "auth_url": m.auth_url(), "token_url": m.token_url(),
            "api_url": m.api_url()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let settings: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        settings["redirect_uri"],
        "https://org.example.com/api/sync/oauth/callback"
    );
    assert_eq!(settings["has_client_secret"], true);
    assert!(
        !body.contains(CLIENT_SECRET),
        "secret must never be returned"
    );

    let (st, body) = call(
        &app,
        Method::PUT,
        "/api/admin/oauth/google",
        Some(&admin),
        Some(json!({"api_url": "not-a-url"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // User starts; the authorize URL sends Google back to our public callback.
    let (st, body) = call(
        &app,
        Method::POST,
        "/api/sync/oauth/google/start",
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let start: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        start["redirect_uri"],
        "https://org.example.com/api/sync/oauth/callback"
    );
    let (redirect, code, state) = m.approve(start["authorize_url"].as_str().unwrap(), email);
    assert_eq!(redirect, "https://org.example.com/api/sync/oauth/callback");

    // The browser lands on the callback (no bearer token).
    let cb = format!(
        "/api/sync/oauth/callback?state={}&code={}",
        enc(&state),
        enc(&code)
    );
    let (st, html) = call(&app, Method::GET, &cb, None, None).await;
    assert_eq!(st, StatusCode::OK, "{html}");
    assert!(html.contains("Account connected"));
    let (_, accounts) = call(&app, Method::GET, "/api/sync/accounts", Some(&lam), None).await;
    let accounts: Value = serde_json::from_str(&accounts).unwrap();
    assert_eq!(accounts[0]["kind"], "google");
    assert_eq!(accounts[0]["name"], email);
    let id = accounts[0]["id"].as_str().unwrap();
    let (st, cals) = call(
        &app,
        Method::GET,
        &format!("/api/sync/accounts/{id}/calendars"),
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cals}");
    assert!(cals.contains("Holidays"));
    assert!(cals.contains("Work"));

    // Replays and garbage are refused without echoing input.
    let (st, _) = call(&app, Method::GET, &cb, None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let evil = enc("<script>alert(1)</script>");
    let (st, html) = call(
        &app,
        Method::GET,
        &format!("/api/sync/oauth/callback?state={evil}&code={evil}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!html.contains("<script>"));
    let (st, _) = call(
        &app,
        Method::GET,
        "/api/sync/oauth/callback?error=access_denied",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Foreign redirect URIs are rejected at start.
    let (st, _) = call(
        &app,
        Method::POST,
        "/api/sync/oauth/google/start",
        Some(&lam),
        Some(json!({"redirect_uri": "https://evil.example/cb"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn microsoft_browser_redirect_flow() {
    use torg_sync::mock_microsoft::{self, MockMicrosoft};
    let m = MockMicrosoft::start().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(
        dir.path().join("db"),
        SecretBox::from_key(&[6; 32]),
        CoreConfig {
            oauth_sync: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let app = router(AppState::new(core.clone()));
    let admin = login(&app, &core, "admin", Role::Admin).await;
    let lam = login(&app, &core, "lam", Role::User).await;

    let (st, _) = call(
        &app,
        Method::PUT,
        "/api/admin/server",
        Some(&admin),
        Some(json!({"public_url": "https://org.example.com"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call(
        &app,
        Method::PUT,
        "/api/admin/oauth/microsoft",
        Some(&admin),
        Some(json!({"client_id": mock_microsoft::CLIENT_ID, "client_secret": mock_microsoft::CLIENT_SECRET,
                    "auth_url": m.auth_url(), "token_url": m.token_url(), "graph_url": m.graph_url()})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(!body.contains(mock_microsoft::CLIENT_SECRET));
    let (st, _) = call(
        &app,
        Method::PUT,
        "/api/admin/oauth/microsoft",
        Some(&admin),
        Some(json!({"tenant": "evil/../x"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        &app,
        Method::GET,
        "/api/admin/oauth/microsoft",
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call(
        &app,
        Method::POST,
        "/api/sync/oauth/yahoo/start",
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, body) = call(
        &app,
        Method::POST,
        "/api/sync/oauth/microsoft/start",
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let start: Value = serde_json::from_str(&body).unwrap();
    let (_, code, state) = m.approve(start["authorize_url"].as_str().unwrap(), "lam@contoso.com");
    let (st, html) = call(
        &app,
        Method::GET,
        &format!(
            "/api/sync/oauth/callback?state={}&code={}",
            enc(&state),
            enc(&code)
        ),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{html}");
    let (_, accounts) = call(&app, Method::GET, "/api/sync/accounts", Some(&lam), None).await;
    let accounts: Value = serde_json::from_str(&accounts).unwrap();
    assert_eq!(accounts[0]["kind"], "microsoft");
    assert_eq!(accounts[0]["name"], "lam@contoso.com");
    let id = accounts[0]["id"].as_str().unwrap();
    let (st, cals) = call(
        &app,
        Method::GET,
        &format!("/api/sync/accounts/{id}/calendars"),
        Some(&lam),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cals}");
    assert!(cals.contains("Holidays"));
}
