use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_server::{AppState, router};
use tower::ServiceExt;

struct T {
    app: Router,
    core: Core,
    _dir: tempfile::TempDir,
}

async fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(
        dir.path().join("db"),
        SecretBox::from_key(&[3; 32]),
        CoreConfig::default(),
    )
    .await
    .unwrap();
    T {
        app: router(AppState::new(core.clone())),
        core,
        _dir: dir,
    }
}

impl T {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, v)
    }

    async fn add_user(&self, name: &str, role: Role) {
        self.core
            .create_user(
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
    }

    async fn login(&self, name: &str) -> String {
        let (st, v) = self
            .call(
                Method::POST,
                "/api/auth/login",
                None,
                Some(json!({"username": name, "password": "password123"})),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v["token"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn health_reports_setup_state() {
    let t = setup().await;
    let (st, v) = t.call(Method::GET, "/api/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["setup_required"], true);
    t.add_user("admin", Role::Admin).await;
    let (_, v) = t.call(Method::GET, "/api/health", None, None).await;
    assert_eq!(v["setup_required"], false);
}

#[tokio::test]
async fn auth_required_and_errors_are_json() {
    let t = setup().await;
    let (st, v) = t.call(Method::GET, "/api/me", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(v["error"], "unauthenticated");
    let (st, _) = t
        .call(Method::GET, "/api/me", Some("tos_bogus"), None)
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, v) = t
        .call(
            Method::POST,
            "/api/auth/login",
            None,
            Some(json!({"nope": 1})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid");
    let (st, v) = t.call(Method::GET, "/api/does-not-exist", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(v["error"], "not_found");
}

#[tokio::test]
async fn regular_users_cannot_use_admin_endpoints() {
    let t = setup().await;
    t.add_user("admin", Role::Admin).await;
    t.add_user("bob", Role::User).await;
    let bob = t.login("bob").await;
    for (m, uri) in [
        (Method::GET, "/api/admin/users"),
        (Method::GET, "/api/admin/invites"),
        (Method::POST, "/api/admin/invites"),
    ] {
        let body = (m == Method::POST).then(|| json!({}));
        let (st, _) = t.call(m, uri, Some(&bob), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{uri}");
    }
    let admin = t.login("admin").await;
    let (st, v) = t
        .call(Method::GET, "/api/admin/users", Some(&admin), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn sessions_are_isolated_between_users() {
    let t = setup().await;
    t.add_user("alice", Role::User).await;
    t.add_user("bob", Role::User).await;
    let alice = t.login("alice").await;
    let bob = t.login("bob").await;

    let (_, alice_sessions) = t
        .call(Method::GET, "/api/auth/sessions", Some(&alice), None)
        .await;
    let alice_sid = alice_sessions[0]["id"].as_str().unwrap();

    let (_, bob_sessions) = t
        .call(Method::GET, "/api/auth/sessions", Some(&bob), None)
        .await;
    assert_eq!(bob_sessions.as_array().unwrap().len(), 1);
    assert_ne!(bob_sessions[0]["id"].as_str().unwrap(), alice_sid);

    let (st, _) = t
        .call(
            Method::DELETE,
            &format!("/api/auth/sessions/{alice_sid}"),
            Some(&bob),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = t.call(Method::GET, "/api/me", Some(&alice), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = t
        .call(Method::POST, "/api/auth/logout", Some(&alice), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = t.call(Method::GET, "/api/me", Some(&alice), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn repeated_failed_logins_are_rate_limited() {
    let t = setup().await;
    t.add_user("alice", Role::User).await;
    let bad = json!({"username": "alice", "password": "wrong-password"});
    for _ in 0..5 {
        let (st, _) = t
            .call(Method::POST, "/api/auth/login", None, Some(bad.clone()))
            .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st, v) = t
        .call(Method::POST, "/api/auth/login", None, Some(bad))
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(v["error"], "rate_limited");
    // Even the right password is refused while blocked.
    let good = json!({"username": "alice", "password": "password123"});
    let (st, _) = t
        .call(Method::POST, "/api/auth/login", None, Some(good))
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn invite_registration_flow() {
    let t = setup().await;
    t.add_user("admin", Role::Admin).await;
    let admin = t.login("admin").await;
    let (st, v) = t
        .call(
            Method::POST,
            "/api/admin/invites",
            Some(&admin),
            Some(json!({"note": "for carol"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let code = v["code"].as_str().unwrap().to_owned();

    let (st, v) = t
        .call(
            Method::POST,
            "/api/auth/register",
            None,
            Some(json!({"invite": code, "username": "carol", "password": "password123"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["user"]["role"], "user");
    let carol = v["token"].as_str().unwrap().to_owned();
    let (_, me) = t.call(Method::GET, "/api/me", Some(&carol), None).await;
    assert_eq!(me["username"], "carol");

    let (st, _) = t
        .call(
            Method::POST,
            "/api/auth/register",
            None,
            Some(json!({"invite": code, "username": "mallory", "password": "password123"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn admin_cannot_remove_last_admin_over_api() {
    let t = setup().await;
    t.add_user("admin", Role::Admin).await;
    let admin = t.login("admin").await;
    let (_, me) = t.call(Method::GET, "/api/me", Some(&admin), None).await;
    let id = me["id"].as_str().unwrap();
    let (st, v) = t
        .call(
            Method::PATCH,
            &format!("/api/admin/users/{id}"),
            Some(&admin),
            Some(json!({"role": "user"})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    let (st, _) = t
        .call(
            Method::DELETE,
            &format!("/api/admin/users/{id}"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[tokio::test]
async fn change_password_via_api() {
    let t = setup().await;
    t.add_user("bob", Role::User).await;
    let bob = t.login("bob").await;
    let (st, v) = t
        .call(
            Method::POST,
            "/api/me/password",
            Some(&bob),
            Some(json!({"current_password": "nope-nope", "new_password": "newpassword1"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, _) = t
        .call(
            Method::POST,
            "/api/me/password",
            Some(&bob),
            Some(json!({"current_password": "password123", "new_password": "newpassword1"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // Current session survives.
    let (st, _) = t.call(Method::GET, "/api/me", Some(&bob), None).await;
    assert_eq!(st, StatusCode::OK);
}
