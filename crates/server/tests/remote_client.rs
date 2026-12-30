//! The native device client (desktop/Android): pair over a relay, then use the
//! server through the local proxy, end to end against the real host.

use std::time::Duration;

use serde_json::{Value, json};
use torg_core::remote::RemoteSettingsInput;
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_remote::client::{RemoteClient, pair};
use torg_server::{AppState, router};

#[tokio::test]
async fn pair_and_use_the_server_through_the_local_proxy() {
    // SAFETY: set before anything reads it.
    unsafe { std::env::set_var("T_ORG_STUN_SERVERS", "") };
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr().unwrap());
    tokio::spawn(torg_remote::dev_relay::serve(relay));

    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(
        dir.path().join("db"),
        SecretBox::from_key(&[3; 32]),
        CoreConfig::default(),
    )
    .await
    .unwrap();
    let op = AdminCtx::local_operator();
    for name in ["alice", "bob"] {
        let user = NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role: Role::User,
        };
        core.create_user(&op, user).await.unwrap();
    }
    core.set_remote_settings(
        &op,
        RemoteSettingsInput {
            enabled: Some(true),
            relays: Some(vec![relay_url.clone()]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::spawn(torg_server::remote::run(
        core.clone(),
        router(AppState::new(core.clone())),
    ));
    for _ in 0..50 {
        if !core.remote_status().relays_connected.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Pair (with confirmation: alice allows it while the device waits).
    let alice = core
        .login("alice", "password123".into(), None)
        .await
        .unwrap();
    let alice_ctx = core.authenticate(&alice.token).await.unwrap().unwrap();
    let invite = core.create_pairing(&alice_ctx).await.unwrap();
    assert!(invite.needs_confirmation);
    let (core2, ctx2) = (core.clone(), alice_ctx.clone());
    let paired = pair(&invite.link, "Desktop test", move || {
        tokio::spawn(async move {
            for _ in 0..50 {
                if let Some(p) = core2.pending_pairings(&ctx2).await.unwrap().first() {
                    core2.decide_pairing(&ctx2, p.id, true).await.unwrap();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    })
    .await
    .unwrap();
    assert_eq!(paired.server, core.server_key().await.unwrap());
    assert_eq!(paired.device_name, "Desktop test");

    let client = RemoteClient::new(paired).unwrap();
    let mut status = client.status();
    client.connect().await.unwrap();
    assert_eq!(status.borrow_and_update().state, "connected");
    let proxy = torg_remote::proxy::start(client.clone()).await.unwrap();
    let http = reqwest::Client::new();
    let url = |p: &str| format!("{}{p}", proxy.url());

    let health: Value = http
        .get(url("/api/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["api"], torg_server::API_VERSION);
    let login: Value = http
        .post(url("/api/auth/login"))
        .json(&json!({ "username": "alice", "password": "password123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = login["token"].as_str().unwrap().to_owned();
    let me: Value = http
        .get(url("/api/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["username"], "alice");

    // A large note round trip (chunked upload and download).
    let body = "y".repeat(90_000);
    let created: Value = http
        .post(url("/api/notes"))
        .bearer_auth(&token)
        .json(&json!({ "title": "Big", "body": body }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let got: Value = http
        .get(url(&format!(
            "/api/notes/{}",
            created["id"].as_str().unwrap()
        )))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["body"].as_str().map(str::len), Some(90_000));

    // The UI comes from the app itself (or the not-built notice in this test build).
    let ui = http.get(url("/")).send().await.unwrap();
    assert_eq!(ui.status(), 200);
    assert!(
        ui.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("connect-src 'self'")
    );

    // Other hosts (DNS rebinding) are refused.
    let rebound = http
        .get(url("/api/health"))
        .header("host", "evil.example:80")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 421);
    // The device is alice's.
    let bob = core.login("bob", "password123".into(), None).await.unwrap();
    assert_eq!(
        http.get(url("/api/me"))
            .bearer_auth(&bob.token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // Removed: requests fail as "unreachable" (the server no longer answers it).
    let id = core.remote_devices(&alice_ctx).await.unwrap()[0].id;
    core.revoke_remote_device(&alice_ctx, id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let res = http.get(url("/api/health")).send().await.unwrap();
    assert_eq!(res.status(), 503);
    let v: Value = res.json().await.unwrap();
    assert_eq!(v["error"], "unreachable");
    assert_ne!(
        client.status().borrow().state,
        "connected",
        "the client noticed"
    );
}
