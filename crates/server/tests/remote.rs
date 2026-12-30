//! Remote access end to end, without a browser: a local relay, the real host,
//! and a str0m WebRTC client playing the phone. Pairing and connecting go
//! through the relay; API calls go over the data channel.

use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use k256::schnorr::SigningKey;
use serde_json::{Value, json};
use str0m::change::SdpAnswer;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio_tungstenite::tungstenite::Message;
use torg_core::remote::{RemoteSettingsInput, pair_digest};
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_server::remote::nostr::{Event, KIND, hex};
use torg_server::remote::signal::{self, FromDevice, FromServer};
use torg_server::remote::tunnel::{self, frame};
use torg_server::{AppState, router};

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Phone {
    key: SigningKey,
    pk: String,
    server: String,
    ws: Ws,
}

impl Phone {
    async fn new(relay: &str, server: &str, seed: u8) -> Self {
        let key = SigningKey::from_slice(&[seed; 32]).unwrap();
        let pk = hex(&key.verifying_key().to_bytes());
        let (mut ws, _) = tokio_tungstenite::connect_async(relay).await.unwrap();
        let filter = json!({ "kinds": [KIND], "#p": [pk], "authors": [server] });
        ws.send(Message::text(json!(["REQ", "phone", filter]).to_string()))
            .await
            .unwrap();
        Phone {
            key,
            pk,
            server: server.into(),
            ws,
        }
    }

    fn shared(&self) -> [u8; 32] {
        torg_core::remote::shared_secret(&self.key, &self.server).unwrap()
    }

    fn event(&self, msg: &FromDevice) -> Event {
        let content = signal::seal(&self.shared(), &serde_json::to_vec(msg).unwrap());
        Event::new(
            &self.pk,
            vec![vec!["p".into(), self.server.clone()]],
            content,
            |d| self.key.sign_raw(d, &[0; 32]).unwrap().to_bytes(),
        )
    }

    async fn publish(&mut self, ev: &Event) {
        self.ws
            .send(Message::text(json!(["EVENT", ev]).to_string()))
            .await
            .unwrap();
    }

    /// Send a message; the server's reply to it, if one comes within `wait`.
    async fn ask(&mut self, msg: FromDevice, wait: Duration) -> Option<FromServer> {
        let ev = self.event(&msg);
        self.publish(&ev).await;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let m = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .ok()??
                .ok()?;
            let Message::Text(t) = m else { continue };
            let v: Value = serde_json::from_str(&t).ok()?;
            if v[0] != "EVENT" {
                continue;
            }
            let reply: Event = serde_json::from_value(v[2].clone()).unwrap();
            assert!(reply.verify(), "replies are signed");
            assert_eq!(reply.pubkey, self.server, "by the server's identity key");
            let plain =
                signal::open(&self.shared(), &reply.content).expect("encrypted for this phone");
            let m: FromServer = serde_json::from_slice(&plain).unwrap();
            let re = match &m {
                FromServer::Config { re, .. }
                | FromServer::Answer { re, .. }
                | FromServer::Pair { re, .. }
                | FromServer::PairStatus { re, .. }
                | FromServer::Error { re, .. } => re.clone(),
            };
            if re == ev.id {
                return Some(m);
            }
        }
    }
}

/// A WebRTC data channel to the server, driven on a background task.
struct Channel {
    to_rtc: tokio::sync::mpsc::Sender<Vec<u8>>,
    from_rtc: tokio::sync::mpsc::Receiver<Vec<u8>>,
    next_id: u32,
}

impl Channel {
    async fn open(phone: &mut Phone) -> Result<Channel, String> {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let local = socket.local_addr().unwrap();
        let mut rtc = Rtc::builder().build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        let mut api = rtc.sdp_api();
        let cid = api.add_channel("t-org".into());
        let (offer, pending) = api.apply().unwrap();
        let sdp = serde_json::to_value(&offer).unwrap();
        let answer = match phone
            .ask(
                FromDevice::Offer {
                    sid: "s1".into(),
                    sdp,
                },
                Duration::from_secs(10),
            )
            .await
        {
            Some(FromServer::Answer { sdp, .. }) => sdp,
            other => return Err(format!("no answer: {other:?}")),
        };
        let answer: SdpAnswer = serde_json::from_value(answer).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let (to_rtc, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let (tx, from_rtc) = tokio::sync::mpsc::channel::<Vec<u8>>(1024);
        let (opened_tx, opened) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut opened_tx = Some(opened_tx);
            let mut open = false;
            let mut buf = [0u8; 2048];
            loop {
                let timeout = loop {
                    match rtc.poll_output().unwrap() {
                        Output::Timeout(t) => break t,
                        Output::Transmit(t) => {
                            let _ = socket.send_to(&t.contents, t.destination).await;
                        }
                        Output::Event(RtcEvent::ChannelOpen(id, _)) if id == cid => {
                            open = true;
                            if let Some(o) = opened_tx.take() {
                                let _ = o.send(());
                            }
                        }
                        Output::Event(RtcEvent::ChannelData(d)) => {
                            let _ = tx.send(d.data.to_vec()).await;
                        }
                        Output::Event(_) => {}
                    }
                };
                let wait = timeout
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200));
                tokio::select! {
                    r = socket.recv_from(&mut buf) => {
                        if let Ok((n, source)) = r {
                            let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive {
                                proto: Protocol::Udp, source, destination: local, contents: buf[..n].try_into().unwrap(),
                            }));
                        }
                    }
                    _ = tokio::time::sleep(wait) => { let _ = rtc.handle_input(Input::Timeout(Instant::now())); }
                    f = rx.recv(), if open => {
                        let Some(f) = f else { return };
                        if let Some(mut c) = rtc.channel(cid) { c.write(true, &f).unwrap(); }
                    }
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(15), opened)
            .await
            .map_err(|_| "channel didn't open")?
            .unwrap();
        Ok(Channel {
            to_rtc,
            from_rtc,
            next_id: 1,
        })
    }

    /// An HTTP request over the tunnel: `(status, JSON body)`, or `Err` for a tunnel error.
    async fn call(
        &mut self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        if let Some(t) = token {
            headers.push(("authorization".into(), format!("Bearer {t}")));
        }
        let head = json!({ "method": method, "path": path, "headers": headers });
        self.to_rtc
            .send(frame(tunnel::REQ_HEAD, id, head.to_string().as_bytes()))
            .await
            .unwrap();
        if let Some(b) = body {
            for chunk in b.to_string().as_bytes().chunks(tunnel::CHUNK) {
                self.to_rtc
                    .send(frame(tunnel::REQ_BODY, id, chunk))
                    .await
                    .unwrap();
            }
        }
        self.to_rtc
            .send(frame(tunnel::REQ_END, id, &[]))
            .await
            .unwrap();
        let (mut status, mut data) = (0u16, Vec::new());
        loop {
            let f = tokio::time::timeout(Duration::from_secs(10), self.from_rtc.recv())
                .await
                .map_err(|_| "timeout")?
                .unwrap();
            let (typ, fid, payload) = tunnel::parse(&f).unwrap();
            assert_eq!(fid, id);
            match typ {
                tunnel::RES_HEAD => {
                    status = serde_json::from_slice::<Value>(payload).unwrap()["status"]
                        .as_u64()
                        .unwrap() as u16
                }
                tunnel::RES_BODY => data.extend_from_slice(payload),
                tunnel::RES_END => break,
                tunnel::RES_ERROR => return Err(String::from_utf8_lossy(payload).into()),
                _ => {}
            }
        }
        Ok((
            status,
            if data.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&data).unwrap_or(Value::Null)
            },
        ))
    }
}

async fn user(core: &Core, name: &str) {
    core.create_user(
        &AdminCtx::local_operator(),
        NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role: Role::User,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn pair_connect_and_call_the_api_through_a_relay() {
    // SAFETY: set before anything reads it; this test binary has no other threads using env.
    unsafe { std::env::set_var("T_ORG_STUN_SERVERS", "") };
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr().unwrap());
    tokio::spawn(torg_server::remote::dev_relay::serve(relay));

    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(
        dir.path().join("db"),
        SecretBox::from_key(&[3; 32]),
        CoreConfig::default(),
    )
    .await
    .unwrap();
    user(&core, "alice").await;
    user(&core, "bob").await;
    let op = AdminCtx::local_operator();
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
    let server = core.server_key().await.unwrap();
    // Wait for the host to subscribe.
    for _ in 0..50 {
        if !core.remote_status().relays_connected.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        core.remote_status().relays_connected,
        std::slice::from_ref(&relay_url)
    );

    // An unpaired phone gets no answer.
    let mut phone = Phone::new(&relay_url, &server, 11).await;
    assert_eq!(
        phone.ask(FromDevice::Config, Duration::from_secs(2)).await,
        None,
        "unpaired: silence"
    );

    // Pairing over the relay (operator code: no confirmation).
    let invite = core.create_pairing_for(&op, "alice").await.unwrap();
    let digest = pair_digest(&server, &invite.code, &phone.pk, "Test phone");
    let req = json!({
        "code": invite.code, "device_key": phone.pk, "device_name": "Test phone",
        "signature": hex(&phone.key.sign_raw(&digest, &[1; 32]).unwrap().to_bytes()),
    });
    match phone
        .ask(
            FromDevice::Pair { req: req.clone() },
            Duration::from_secs(5),
        )
        .await
    {
        Some(FromServer::Pair { result, .. }) => assert_eq!(result["status"], "paired", "{result}"),
        other => panic!("{other:?}"),
    }
    // Pairing someone else's key from this phone's signaling key is refused.
    let mut other = Phone::new(&relay_url, &server, 12).await;
    match other
        .ask(FromDevice::Pair { req }, Duration::from_secs(5))
        .await
    {
        Some(FromServer::Pair { result, .. }) => assert_eq!(result["error"], "bad pairing request"),
        r => panic!("{r:?}"),
    }

    // Paired: settings, then a connection.
    match phone.ask(FromDevice::Config, Duration::from_secs(5)).await {
        Some(FromServer::Config {
            relays,
            ice_servers,
            ..
        }) => {
            assert_eq!(relays, std::slice::from_ref(&relay_url));
            assert_eq!(ice_servers, json!([]), "no STUN in this test");
        }
        r => panic!("{r:?}"),
    }
    let mut ch = Channel::open(&mut phone).await.unwrap();
    for _ in 0..20 {
        if core.remote_status().sessions == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(core.remote_status().sessions, 1);

    let (st, v) = ch.call("GET", "/api/health", None, None).await.unwrap();
    assert_eq!(st, 200, "{v}");
    let (st, v) = ch
        .call(
            "POST",
            "/api/auth/login",
            None,
            Some(json!({ "username": "alice", "password": "password123" })),
        )
        .await
        .unwrap();
    assert_eq!(st, 200, "{v}");
    let token = v["token"].as_str().unwrap().to_owned();
    let (st, v) = ch.call("GET", "/api/me", Some(&token), None).await.unwrap();
    assert_eq!((st, v["username"].as_str()), (200, Some("alice")));

    // A big response arrives whole (many chunks, flow control).
    let note = "x".repeat(90_000);
    let (st, created) = ch
        .call(
            "POST",
            "/api/notes",
            Some(&token),
            Some(json!({ "title": "Big", "body": note })),
        )
        .await
        .unwrap();
    assert_eq!(st, 201, "{created}");
    let (st, got) = ch
        .call(
            "GET",
            &format!("/api/notes/{}", created["id"].as_str().unwrap()),
            Some(&token),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        (st, got["body"].as_str().map(str::len)),
        (200, Some(90_000))
    );

    // The phone is alice's: it can't act as bob.
    let (st, _) = ch
        .call(
            "POST",
            "/api/auth/login",
            None,
            Some(json!({ "username": "bob", "password": "password123" })),
        )
        .await
        .unwrap();
    assert_eq!(st, 401, "signing in as another user is refused");
    let bob = core.login("bob", "password123".into(), None).await.unwrap();
    let (st, _) = ch
        .call("GET", "/api/me", Some(&bob.token), None)
        .await
        .unwrap();
    assert_eq!(
        st, 401,
        "another user's token doesn't work over alice's phone"
    );
    // Only the API is reachable, and unauthenticated pairing endpoints are forbidden over a tunnel.
    assert!(ch.call("GET", "/index.html", None, None).await.is_err());
    let (st, _) = ch
        .call(
            "POST",
            "/api/remote/pair",
            None,
            Some(json!({ "code": "x", "device_key": phone.pk, "device_name": "x", "signature": "00" })),
        )
        .await
        .unwrap();
    assert_eq!(st, 403, "pairing endpoint is blocked over a paired tunnel");

    // Forged messages (bad signature) are ignored.
    let mut ev = phone.event(&FromDevice::Config);
    ev.sig = "00".repeat(64);
    phone.publish(&ev).await;
    assert_eq!(
        phone
            .ask(FromDevice::Config, Duration::from_secs(5))
            .await
            .map(|m| matches!(m, FromServer::Config { .. })),
        Some(true)
    );

    // Removed devices get no answer.
    let ctx = core.authenticate(&token).await.unwrap().unwrap();
    let id = core.remote_devices(&ctx).await.unwrap()[0].id;
    core.revoke_remote_device(&ctx, id).await.unwrap();
    assert_eq!(
        phone.ask(FromDevice::Config, Duration::from_secs(2)).await,
        None
    );
    // …and its open connection is cut.
    assert!(
        ch.call("GET", "/api/health", None, None).await.is_err(),
        "the open session ended"
    );
    assert_eq!(core.remote_status().sessions, 0);

    // Turning remote access off disconnects from the relays and closes any open session.
    let mut phone2 = Phone::new(&relay_url, &server, 13).await;
    let invite2 = core.create_pairing_for(&op, "alice").await.unwrap();
    let digest2 = pair_digest(&server, &invite2.code, &phone2.pk, "Test phone 2");
    let req2 = json!({
        "code": invite2.code, "device_key": phone2.pk, "device_name": "Test phone 2",
        "signature": hex(&phone2.key.sign_raw(&digest2, &[2; 32]).unwrap().to_bytes()),
    });
    match phone2
        .ask(FromDevice::Pair { req: req2 }, Duration::from_secs(5))
        .await
    {
        Some(FromServer::Pair { result, .. }) => assert_eq!(result["status"], "paired", "{result}"),
        other => panic!("{other:?}"),
    }
    let mut ch2 = Channel::open(&mut phone2).await.unwrap();
    let (st, _) = ch2.call("GET", "/api/health", None, None).await.unwrap();
    assert_eq!(st, 200);
    core.set_remote_settings(
        &op,
        RemoteSettingsInput {
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(core.remote_status().relays_connected.is_empty());
    assert!(
        ch2.call("GET", "/api/health", None, None).await.is_err(),
        "turning remote access off closes open sessions"
    );
    assert_eq!(core.remote_status().sessions, 0);
}
