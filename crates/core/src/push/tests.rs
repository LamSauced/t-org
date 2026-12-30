//! Web Push tests: the RFC 8291 test vector, plus deliveries to a fake push
//! service checked by an independent Python implementation.

use std::sync::{Arc, Mutex};

use axum::routing::post;

use super::*;
use crate::Role;
use crate::testutil::{self, login};

fn d(s: &str) -> Vec<u8> {
    decode_b64(s).unwrap()
}

/// RFC 8291 Appendix A.
#[test]
fn rfc8291_test_vector() {
    let as_secret =
        SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
    assert_eq!(
        b64url(&public_bytes(&as_secret.public_key())),
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
    );
    let ua_public = d(
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
    );
    let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
    let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
    let body = encrypt(
        b"When I grow up, I want to be a watermelon",
        &ua_public,
        &auth,
        &as_secret,
        &salt,
    )
    .unwrap();
    assert_eq!(
        b64url(&body),
        "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
    );
}

type Seen = Arc<Mutex<Vec<(axum::http::HeaderMap, Vec<u8>)>>>;

/// Fake push service: records requests; `/gone` answers 410.
async fn push_service() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    let app = axum::Router::new()
        .route(
            "/push/{id}",
            post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let seen = s2.clone();
                    async move {
                        seen.lock().unwrap().push((headers, body.to_vec()));
                        axum::http::StatusCode::CREATED
                    }
                },
            ),
        )
        .route(
            "/gone/{id}",
            post(|| async { axum::http::StatusCode::GONE }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A browser-side key pair and auth secret.
fn browser() -> (SecretKey, String, String) {
    let mut seed = [0u8; 32];
    let key = loop {
        rand::fill(&mut seed);
        if let Ok(k) = SecretKey::from_slice(&seed) {
            break k;
        }
    };
    let mut auth = [0u8; 16];
    rand::fill(&mut auth);
    let p256dh = b64url(&public_bytes(&key.public_key()));
    (key, p256dh, b64url(&auth))
}

fn have_python_crypto() -> bool {
    std::process::Command::new("python3")
        .args(["-c", "import cryptography"])
        .status()
        .is_ok_and(|s| s.success())
}

fn sub(endpoint: String, p256dh: &str, auth: &str) -> NewSubscription {
    NewSubscription {
        endpoint,
        keys: SubscriptionKeys {
            p256dh: p256dh.into(),
            auth: auth.into(),
        },
    }
}

#[tokio::test]
async fn deliveries_decrypt_and_verify_independently() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let bob = login(&core, "bob", Role::User).await;
    let (base, seen) = push_service().await;
    let (ua_key, p256dh, auth) = browser();
    let s = core
        .add_push_subscription(&alice, sub(format!("{base}/push/a1"), &p256dh, &auth))
        .await
        .unwrap();
    assert!(s.this_device);
    assert!(
        core.list_push_subscriptions(&bob).await.unwrap().is_empty(),
        "per user"
    );

    let msg = PushMessage {
        title: "Dentist".into(),
        body: "Mon 4 Jan, 3:00 PM · Main St".into(),
        tag: "t1".into(),
        url: "/#/calendar".into(),
    };
    let r = core.push_to_user(alice.user_id(), &msg).await.unwrap();
    assert_eq!((r.sent, r.failed, r.removed), (1, 0, 0));
    assert_eq!(
        core.push_to_user(bob.user_id(), &msg).await.unwrap().sent,
        0
    );

    let (headers, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(headers["content-encoding"], "aes128gcm");
    assert_eq!(headers["ttl"], "86400");
    let authz = headers["authorization"].to_str().unwrap().to_owned();
    assert!(authz.starts_with("vapid t="), "{authz}");

    if !have_python_crypto() {
        eprintln!("SKIPPED independent check: python3 with cryptography not available");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let body_path = dir.path().join("body");
    std::fs::write(&body_path, &body).unwrap();
    let out = std::process::Command::new("python3")
        .arg("-I")
        .arg(format!(
            "{}/tests/fixtures/webpush_check.py",
            env!("CARGO_MANIFEST_DIR")
        ))
        .arg(&body_path)
        .arg(b64url(&ua_key.to_bytes()))
        .arg(&auth)
        .arg(&authz)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let plain: PushMessage = serde_json::from_str(v["plaintext"].as_str().unwrap()).unwrap();
    assert_eq!(plain, msg);
    assert_eq!(
        v["claims"]["aud"],
        base.as_str(),
        "audience is the push service's origin"
    );
    assert_eq!(v["claims"]["sub"], "mailto:admin@t-org.invalid");
    assert!(v["claims"]["exp"].as_i64().unwrap() > jiff::Timestamp::now().as_second());
    assert_eq!(
        v["k"],
        core.push_public_key().await.unwrap(),
        "signed with the advertised key"
    );
}

#[tokio::test]
async fn expired_subscriptions_are_removed_and_sign_out_stops_pushes() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let (base, _) = push_service().await;
    let (_, p256dh, auth) = browser();
    core.add_push_subscription(&alice, sub(format!("{base}/gone/1"), &p256dh, &auth))
        .await
        .unwrap();
    let msg = PushMessage {
        title: "x".into(),
        body: "y".into(),
        tag: "t".into(),
        url: "/".into(),
    };
    let r = core.push_to_user(alice.user_id(), &msg).await.unwrap();
    assert_eq!(r.removed, 1);
    assert!(
        core.list_push_subscriptions(&alice)
            .await
            .unwrap()
            .is_empty()
    );

    // Signing out of the device deletes its subscription.
    core.add_push_subscription(&alice, sub(format!("{base}/push/2"), &p256dh, &auth))
        .await
        .unwrap();
    core.revoke_session(&alice, alice.session_id().unwrap())
        .await
        .unwrap();
    let left: i64 = core
        .db()
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM push_subscriptions", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn bad_keys_are_refused() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let (_, p256dh, _) = browser();
    let e = "http://127.0.0.1:9/push".to_owned();
    assert!(
        core.add_push_subscription(&alice, sub(e.clone(), "AAAA", "BTBZMqHH6r4Tts7J_aSIgg"))
            .await
            .is_err()
    );
    assert!(
        core.add_push_subscription(&alice, sub(e, &p256dh, "short"))
            .await
            .is_err()
    );
    // The public key is stable once created.
    assert_eq!(
        core.push_public_key().await.unwrap(),
        core.push_public_key().await.unwrap()
    );
    assert_eq!(d(&core.push_public_key().await.unwrap()).len(), 65);
}

#[tokio::test]
async fn approvals_and_reminders_become_notifications() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let cid = Uuid::now_v7();
    let m = core
        .push_message_for(
            alice.user_id(),
            &ServerEvent::ApprovalRequired {
                conversation_id: cid,
                call_id: "c9".into(),
                title: "Note delete".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (m.title.as_str(), m.body.as_str()),
        ("t-org needs your OK", "Note delete")
    );
    assert_eq!(m.url, format!("/#/chat/{cid}"));
    assert!(
        core.push_message_for(alice.user_id(), &ServerEvent::Changed { what: "notes" })
            .await
            .is_none()
    );
}

#[tokio::test]
async fn push_subject_uses_remote_web_app_when_public_url_unset() {
    let core = testutil::core().await;
    assert_eq!(core.push_subject().await, "mailto:admin@t-org.invalid");
    core.set_remote_settings(
        &crate::AdminCtx::local_operator(),
        crate::remote::RemoteSettingsInput {
            enabled: Some(true),
            web_app_url: Some("https://example.github.io/t-org/".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        core.push_subject().await,
        "https://example.github.io/t-org/"
    );
    // An explicit HTTPS public_url takes precedence.
    core.set_server_settings(
        &crate::AdminCtx::local_operator(),
        crate::server_settings::ServerSettings {
            public_url: Some("https://org.example.com".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(core.push_subject().await, "https://org.example.com");
}
