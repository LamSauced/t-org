//! Pairing tests: settings, the confirm / pre-approved flows, one-time codes,
//! signatures, expiry, revocation and isolation between users.

use super::*;
use crate::testutil::{self, login};
use crate::{AdminCtx, Role};

struct Device {
    key: SigningKey,
}

impl Device {
    fn new() -> Self {
        let mut seed = [0u8; 32];
        loop {
            rand::fill(&mut seed);
            if let Ok(key) = SigningKey::from_slice(&seed) {
                return Self { key };
            }
        }
    }
    fn public(&self) -> String {
        hex(&self.key.verifying_key().to_bytes())
    }
    /// The request a device sends for `invite`, as the web app would build it.
    fn request(&self, invite: &PairingInvite, name: &str) -> PairRequest {
        let payload: PairingPayload =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&invite.payload).unwrap()).unwrap();
        let digest = pair_digest(&payload.s, &payload.c, &self.public(), name);
        let sig = self.key.sign_raw(&digest, &[7u8; 32]).unwrap();
        PairRequest {
            code: payload.c,
            device_key: self.public(),
            device_name: name.into(),
            signature: hex(&sig.to_bytes()),
        }
    }
}

async fn enable(core: &Core, confirm: bool) {
    core.set_remote_settings(
        &AdminCtx::local_operator(),
        RemoteSettingsInput {
            enabled: Some(true),
            confirm_pairing: Some(confirm),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn settings_defaults_and_validation() {
    let core = testutil::core().await;
    let op = AdminCtx::local_operator();
    let s = core.remote_settings(&op).await.unwrap();
    assert!(!s.enabled && s.confirm_pairing);
    assert_eq!(s.relays, DEFAULT_RELAYS);
    assert_eq!(s.web_app_url, DEFAULT_WEB_APP);
    assert_eq!(s.server_key.len(), 64);
    assert_eq!(
        core.server_key().await.unwrap(),
        s.server_key,
        "identity is stable"
    );

    for bad in [
        RemoteSettingsInput {
            relays: Some(vec!["https://relay.example".into()]),
            ..Default::default()
        },
        RemoteSettingsInput {
            relays: Some(vec!["ws://relay.example".into()]),
            ..Default::default()
        },
        RemoteSettingsInput {
            web_app_url: Some("http://example.com/app".into()),
            ..Default::default()
        },
        RemoteSettingsInput {
            turn_url: Some("https://turn.example".into()),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            core.set_remote_settings(&op, bad).await,
            Err(Error::Invalid(_))
        ));
    }
    let s = core
        .set_remote_settings(
            &op,
            RemoteSettingsInput {
                relays: Some(vec![
                    "wss://relay.one/".into(),
                    "ws://127.0.0.1:7745".into(),
                ]),
                web_app_url: Some("https://me.github.io/t-org/#old".into()),
                name: Some("  Home server ".into()),
                turn_url: Some("turns:turn.example.com:443?transport=tcp".into()),
                turn_username: Some("u1".into()),
                turn_credential: Some("s3cret".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(s.relays, ["wss://relay.one", "ws://127.0.0.1:7745"]);
    assert_eq!(s.web_app_url, "https://me.github.io/t-org/");
    assert_eq!(s.name, "Home server");
    assert!(s.has_turn_credential);
    assert!(
        !serde_json::to_string(&s).unwrap().contains("s3cret"),
        "the credential is never returned"
    );
    let stored = core
        .db()
        .read(|c| get(c, KEY_SETTINGS))
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.contains("s3cret"), "stored encrypted");
    // Empty values reset to the defaults.
    let s = core
        .set_remote_settings(
            &op,
            RemoteSettingsInput {
                relays: Some(vec![]),
                web_app_url: Some("".into()),
                turn_credential: Some("".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            s.relays.len(),
            s.web_app_url.as_str(),
            s.has_turn_credential
        ),
        (3, DEFAULT_WEB_APP, false)
    );
}

#[tokio::test]
async fn pairing_with_confirmation() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let bob = login(&core, "bob", Role::User).await;
    assert!(
        matches!(core.create_pairing(&alice).await, Err(Error::Invalid(_))),
        "off by default"
    );
    enable(&core, true).await;
    let mut events = core.subscribe();

    let invite = core.create_pairing(&alice).await.unwrap();
    assert!(invite.needs_confirmation);
    assert!(invite.link.starts_with(&format!("{DEFAULT_WEB_APP}#pair=")));
    assert!(invite.qr_svg.contains("<svg"));
    let payload: PairingPayload =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&invite.payload).unwrap()).unwrap();
    assert_eq!(payload.s, core.server_key().await.unwrap());
    assert_eq!(payload.c, invite.code);
    let code = invite.code.clone();
    let stored: i64 = core
        .db()
        .read(move |c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM pairing_codes WHERE code_hash = ?1",
                [code],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(stored, 0, "only the hash is stored");

    let phone = Device::new();
    let out = core
        .redeem_pairing(phone.request(&invite, "Pixel 8"))
        .await
        .unwrap();
    let PairOutcome::Pending { request_id } = out else {
        panic!("{out:?}")
    };
    let ev = events.recv().await.unwrap();
    assert_eq!(ev.user_id, alice.user_id());
    assert!(
        matches!(ev.event, ServerEvent::PairingRequest { request_id: r, ref device_name } if r == request_id && device_name == "Pixel 8")
    );
    let push = core
        .push_message_for(alice.user_id(), &ev.event)
        .await
        .unwrap();
    assert_eq!(push.title, "Allow a new device?");

    assert_eq!(
        core.pairing_status(request_id, &phone.public())
            .await
            .unwrap(),
        PairStatus::Pending
    );
    assert!(
        core.pairing_status(request_id, &Device::new().public())
            .await
            .is_err(),
        "only the requesting device"
    );
    assert!(
        core.remote_device_for_key(&phone.public())
            .await
            .unwrap()
            .is_none(),
        "not paired yet"
    );
    assert_eq!(
        core.pending_pairings(&alice).await.unwrap()[0].device_name,
        "Pixel 8"
    );
    assert!(core.pending_pairings(&bob).await.unwrap().is_empty());
    assert!(
        matches!(
            core.decide_pairing(&bob, request_id, true).await,
            Err(Error::NotFound)
        ),
        "bob can't allow it"
    );

    // The code was used up by the request.
    let again = core
        .redeem_pairing(Device::new().request(&invite, "Other"))
        .await;
    assert!(matches!(again, Err(Error::Unauthorized)), "{again:?}");

    core.decide_pairing(&alice, request_id, true).await.unwrap();
    let PairStatus::Approved { device_id } = core
        .pairing_status(request_id, &phone.public())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        core.remote_device_for_key(&phone.public()).await.unwrap(),
        Some((device_id, alice.user_id()))
    );
    let list = core.remote_devices(&alice).await.unwrap();
    assert_eq!((list.len(), list[0].name.as_str()), (1, "Pixel 8"));
    assert!(
        list[0].last_seen_at.is_some(),
        "marked as seen when it connected"
    );
    assert!(core.remote_devices(&bob).await.unwrap().is_empty());
    assert!(
        core.decide_pairing(&alice, request_id, true).await.is_err(),
        "decided once"
    );

    // The same device can't pair twice.
    let invite = core.create_pairing(&alice).await.unwrap();
    assert!(matches!(
        core.redeem_pairing(phone.request(&invite, "Pixel 8")).await,
        Err(Error::Conflict(_))
    ));

    // Rename, then revoke: the key stops working at once.
    assert!(
        core.rename_remote_device(&bob, device_id, "x")
            .await
            .is_err()
    );
    core.rename_remote_device(&alice, device_id, "  Alice's phone ")
        .await
        .unwrap();
    assert_eq!(
        core.remote_devices(&alice).await.unwrap()[0].name,
        "Alice's phone"
    );
    assert!(matches!(
        core.revoke_remote_device(&bob, device_id).await,
        Err(Error::NotFound)
    ));
    core.revoke_remote_device(&alice, device_id).await.unwrap();
    assert!(
        core.remote_device_for_key(&phone.public())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn denied_expired_and_forged_requests() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    enable(&core, true).await;

    // Denied: never paired.
    let invite = core.create_pairing(&alice).await.unwrap();
    let phone = Device::new();
    let PairOutcome::Pending { request_id } = core
        .redeem_pairing(phone.request(&invite, "Laptop"))
        .await
        .unwrap()
    else {
        panic!()
    };
    core.decide_pairing(&alice, request_id, false)
        .await
        .unwrap();
    assert_eq!(
        core.pairing_status(request_id, &phone.public())
            .await
            .unwrap(),
        PairStatus::Denied
    );
    assert!(
        core.remote_device_for_key(&phone.public())
            .await
            .unwrap()
            .is_none()
    );

    // Forged: signed for another name, or by another key, or garbage.
    let invite = core.create_pairing(&alice).await.unwrap();
    let mut req = phone.request(&invite, "Laptop");
    req.device_name = "Totally legit".into();
    assert!(matches!(
        core.redeem_pairing(req).await,
        Err(Error::Invalid(_))
    ));
    let mut req = phone.request(&invite, "Laptop");
    req.device_key = Device::new().public();
    assert!(matches!(
        core.redeem_pairing(req).await,
        Err(Error::Invalid(_))
    ));
    let mut req = phone.request(&invite, "Laptop");
    req.signature = "00".repeat(64);
    assert!(core.redeem_pairing(req).await.is_err());
    // …and failed attempts don't burn the code.
    assert!(matches!(
        core.redeem_pairing(phone.request(&invite, "Laptop")).await,
        Ok(PairOutcome::Pending { .. })
    ));

    // Unknown and expired codes.
    let mut req = phone.request(&invite, "Laptop");
    req.code = "nope".into();
    let digest = pair_digest(
        &core.server_key().await.unwrap(),
        "nope",
        &phone.public(),
        "Laptop",
    );
    req.signature = hex(&phone.key.sign_raw(&digest, &[1; 32]).unwrap().to_bytes());
    assert!(matches!(
        core.redeem_pairing(req).await,
        Err(Error::Unauthorized)
    ));
    let invite = core.create_pairing(&alice).await.unwrap();
    core.db()
        .write(|c| Ok(c.execute("UPDATE pairing_codes SET expires_at = 0", [])?))
        .await
        .unwrap();
    assert!(matches!(
        core.redeem_pairing(Device::new().request(&invite, "Late"))
            .await,
        Err(Error::Unauthorized)
    ));

    // A request left pending past its time expires and can't be allowed.
    let invite = core.create_pairing(&alice).await.unwrap();
    let late = Device::new();
    let PairOutcome::Pending { request_id } = core
        .redeem_pairing(late.request(&invite, "Late"))
        .await
        .unwrap()
    else {
        panic!()
    };
    core.db()
        .write(|c| Ok(c.execute("UPDATE pairing_requests SET expires_at = 1", [])?))
        .await
        .unwrap();
    assert_eq!(
        core.pairing_status(request_id, &late.public())
            .await
            .unwrap(),
        PairStatus::Expired
    );
    assert!(core.decide_pairing(&alice, request_id, true).await.is_err());
    assert!(core.pending_pairings(&alice).await.unwrap().is_empty());

    // Turning remote access off stops pairing.
    let invite = core.create_pairing(&alice).await.unwrap();
    core.set_remote_settings(
        &AdminCtx::local_operator(),
        RemoteSettingsInput {
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        core.redeem_pairing(Device::new().request(&invite, "x"))
            .await,
        Err(Error::Forbidden)
    ));
}

#[tokio::test]
async fn preapproved_pairing_and_disabled_users() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    enable(&core, false).await;
    // Confirmation off: the code alone pairs the device.
    let invite = core.create_pairing(&alice).await.unwrap();
    assert!(!invite.needs_confirmation);
    let phone = Device::new();
    let out = core
        .redeem_pairing(phone.request(&invite, "Phone"))
        .await
        .unwrap();
    assert!(
        matches!(out, PairOutcome::Paired { ref username, .. } if username == "alice"),
        "{out:?}"
    );

    // The operator's codes (t-org-server pair) are pre-approved even with confirmation on.
    enable(&core, true).await;
    let op = AdminCtx::local_operator();
    assert!(matches!(
        core.create_pairing_for(&op, "nobody").await,
        Err(Error::NotFound)
    ));
    let invite = core.create_pairing_for(&op, " Alice ").await.unwrap();
    assert!(!invite.needs_confirmation);
    let tablet = Device::new();
    assert!(matches!(
        core.redeem_pairing(tablet.request(&invite, "Tablet"))
            .await
            .unwrap(),
        PairOutcome::Paired { .. }
    ));
    assert_eq!(core.remote_devices(&alice).await.unwrap().len(), 2);

    // A disabled user's devices stop working, and their codes don't pair.
    let invite = core.create_pairing(&alice).await.unwrap();
    core.db()
        .write(|c| Ok(c.execute("UPDATE users SET disabled = 1 WHERE username = 'alice'", [])?))
        .await
        .unwrap();
    assert!(
        core.remote_device_for_key(&phone.public())
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        core.redeem_pairing(Device::new().request(&invite, "x"))
            .await,
        Err(Error::Unauthorized)
    ));
}

/// The web app computes the same digest (ui/src/lib/lib.test.ts has this vector too).
#[test]
fn pair_digest_vector() {
    let d = pair_digest(&"ab".repeat(32), "code123", &"cd".repeat(32), "Pixel 8");
    assert_eq!(
        hex(&d),
        "c4d6f4cc55d810484b1caad2f7a35c7898b29888776ec8c063ce154428243512"
    );
}

#[test]
fn terminal_qr_and_names() {
    let qr = qr_terminal("https://me.github.io/t-org/#pair=abc").unwrap();
    let lines: Vec<&str> = qr.lines().collect();
    assert!(
        lines.len() > 10
            && lines
                .iter()
                .all(|l| l.chars().count() == lines[0].chars().count())
    );
    assert_eq!(clean_device_name("  \u{7}  "), "Device");
    assert_eq!(clean_device_name(&"x".repeat(100)).len(), 60);
}
