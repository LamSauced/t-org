//! The device side of remote access, natively (desktop and Android apps):
//! pairing over the relays, then a WebRTC connection (str0m) carrying API
//! requests. [`crate::proxy`] puts it behind a local HTTP address.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use k256::schnorr::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use str0m::change::SdpAnswer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event as RtcEvent, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, watch};

use crate::nostr::{Event, KIND, RelayPool, unhex};
use crate::pairing::{PairingPayload, pair_digest, parse_pairing, public_hex, shared_secret, sign};
use crate::signal::{self, FromDevice, FromServer};
use crate::tunnel::{self, frame};

const HIGH_WATER: usize = 1024 * 1024;

/// A server this device is paired with (kept by the app; includes the device's secret key).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PairedServer {
    /// Server identity (hex public key).
    pub server: String,
    pub relays: Vec<String>,
    pub name: String,
    /// This device's secret key (hex).
    pub device_secret: String,
    pub device_name: String,
}

impl PairedServer {
    fn key(&self) -> anyhow::Result<SigningKey> {
        let raw =
            unhex(&self.device_secret).ok_or_else(|| anyhow::anyhow!("corrupt device key"))?;
        Ok(SigningKey::from_slice(&raw)?)
    }
}

// ------------------------------------------------------------------ signaling

/// Talks to one server through the relays, as one device.
pub struct Signaler {
    key: SigningKey,
    pk: String,
    server: String,
    shared: [u8; 32],
    relays_count: usize,
    pool: RelayPool,
    waiting: Arc<Mutex<HashMap<String, oneshot::Sender<FromServer>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Signaler {
    pub fn new(server: &str, key: SigningKey, relays: &[String]) -> anyhow::Result<Self> {
        let pk = public_hex(&key);
        let shared = shared_secret(&key, server)?;
        let filter = json!({ "kinds": [KIND], "#p": [pk], "authors": [server] });
        let (pool, mut rx) = RelayPool::start(relays, filter);
        let waiting: Arc<Mutex<HashMap<String, oneshot::Sender<FromServer>>>> = Arc::default();
        let (w, srv) = (waiting.clone(), server.to_owned());
        let task = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                // Only the server's own key, and only replies someone waits for.
                if ev.pubkey != srv || !ev.is_fresh() || !ev.verify() {
                    continue;
                }
                let Some(plain) = signal::open(&shared, &ev.content) else {
                    continue;
                };
                let Ok(m) = serde_json::from_slice::<FromServer>(&plain) else {
                    continue;
                };
                if let Some(tx) = w.lock().unwrap_or_else(|e| e.into_inner()).remove(m.re()) {
                    let _ = tx.send(m);
                }
            }
        });
        Ok(Signaler {
            key,
            pk,
            server: server.to_owned(),
            shared,
            relays_count: relays.len(),
            pool,
            waiting,
            task,
        })
    }

    /// Send a message and wait for the server's reply to it.
    pub async fn ask(&self, msg: &FromDevice, timeout: Duration) -> anyhow::Result<FromServer> {
        for _ in 0..80 {
            if !self.pool.connected().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if self.pool.connected().is_empty() {
            anyhow::bail!("can't reach any relay; check the internet connection");
        }
        // Give slower relays a brief moment so the first publish hits more than one.
        if self.relays_count > 1 && self.pool.connected().len() < self.relays_count {
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if self.pool.connected().len() >= self.relays_count {
                    break;
                }
            }
        }
        let content = signal::seal(&self.shared, &serde_json::to_vec(msg)?);
        let ev = Event::new(
            &self.pk,
            vec![vec!["p".into(), self.server.clone()]],
            content,
            |d| sign(&self.key, d),
        );
        let (tx, mut rx) = oneshot::channel();
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ev.id.clone(), tx);
        self.pool.publish(&ev);
        let retry_after = Duration::from_secs(4);
        if timeout > retry_after {
            match tokio::time::timeout(retry_after, &mut rx).await {
                Ok(Ok(m)) => return Ok(m),
                Ok(Err(_)) => {
                    self.waiting
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&ev.id);
                    anyhow::bail!("the server didn't answer; is it running, with remote access on?")
                }
                Err(_) => {
                    // Re-publish once in case another relay connected after the first send.
                    self.pool.publish(&ev);
                }
            }
        }
        match tokio::time::timeout(
            timeout
                .saturating_sub(retry_after)
                .max(Duration::from_secs(1)),
            rx,
        )
        .await
        {
            Ok(Ok(m)) => Ok(m),
            _ => {
                self.waiting
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&ev.id);
                anyhow::bail!("the server didn't answer; is it running, with remote access on?")
            }
        }
    }
}

impl Drop for Signaler {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Pair with the server in a pairing link. `on_waiting` runs if the user must
/// first allow this device on a signed-in device.
pub async fn pair(
    link: &str,
    device_name: &str,
    on_waiting: impl FnOnce(),
) -> anyhow::Result<PairedServer> {
    let p: PairingPayload = parse_pairing(link)?;
    let key = crate::pairing::new_device_key();
    let pk = public_hex(&key);
    let name = device_name.trim().to_owned();
    let digest = pair_digest(&p.s, &p.c, &pk, &name);
    let req = json!({ "code": p.c, "device_key": pk, "device_name": name, "signature": crate::nostr::hex(&sign(&key, &digest)) });
    let signaler = Signaler::new(&p.s, key.clone(), &p.r)?;
    let res = match signaler
        .ask(&FromDevice::Pair { req }, Duration::from_secs(20))
        .await?
    {
        FromServer::Pair { result, .. } => result,
        _ => anyhow::bail!("unexpected reply"),
    };
    if let Some(e) = res["error"].as_str() {
        anyhow::bail!("{e}");
    }
    match res["status"].as_str() {
        Some("paired") => {}
        Some("pending") => {
            on_waiting();
            let id = res["request_id"].as_str().unwrap_or_default().to_owned();
            let deadline = Instant::now() + Duration::from_secs(600);
            loop {
                if Instant::now() > deadline {
                    anyhow::bail!("nobody allowed this device in time; pair it again");
                }
                tokio::time::sleep(Duration::from_millis(2500)).await;
                let st = match signaler
                    .ask(
                        &FromDevice::PairStatus {
                            request_id: id.clone(),
                        },
                        Duration::from_secs(15),
                    )
                    .await?
                {
                    FromServer::PairStatus { result, .. } => result,
                    _ => continue,
                };
                match st["status"].as_str() {
                    Some("approved") => break,
                    Some("denied") => anyhow::bail!("the pairing was denied"),
                    Some("expired") => anyhow::bail!("the pairing request expired; pair it again"),
                    _ => {}
                }
            }
        }
        _ => anyhow::bail!("unexpected reply"),
    }
    Ok(PairedServer {
        server: p.s,
        relays: p.r,
        name: p.n,
        device_secret: crate::nostr::hex(&key.to_bytes()),
        device_name: name,
    })
}

// ------------------------------------------------------------------ connection

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Status {
    /// "idle", "connecting", "connected" or "failed".
    pub state: &'static str,
    pub error: Option<String>,
}

type Head = Result<(u16, Vec<(String, String)>), String>;

struct Pending {
    head: Option<oneshot::Sender<Head>>,
    body: mpsc::UnboundedSender<Result<Vec<u8>, String>>,
}

struct Conn {
    to_rtc: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<u32, Pending>>>,
    next: AtomicU32,
    alive: Arc<AtomicBool>,
}

/// A response coming over the tunnel. Dropping it before the end cancels the request.
pub struct RemoteResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: mpsc::UnboundedReceiver<Result<Vec<u8>, String>>,
    cancel: Option<(u32, mpsc::Sender<Vec<u8>>)>,
}

impl RemoteResponse {
    /// The response has been read to the end: nothing to cancel.
    pub fn finished(&mut self) {
        self.cancel = None;
    }
}

impl Drop for RemoteResponse {
    fn drop(&mut self) {
        if let Some((id, tx)) = self.cancel.take() {
            let _ = tx.try_send(frame(tunnel::CANCEL, id, &[]));
        }
    }
}

/// The connection to one paired server; connects on first use and again after drops.
pub struct RemoteClient {
    paired: PairedServer,
    signaler: Signaler,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
    status: Arc<watch::Sender<Status>>,
}

fn primary_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// `stun:host:port` URLs from RTCIceServer-style JSON (TURN isn't used natively).
fn stun_servers(ice: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for s in ice.as_array().into_iter().flatten() {
        let urls = match &s["urls"] {
            Value::String(u) => vec![u.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(|u| u.as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        out.extend(urls.into_iter().filter_map(|u| {
            u.strip_prefix("stun:")
                .map(|h| h.split('?').next().unwrap_or(h).to_owned())
        }));
    }
    out
}

impl RemoteClient {
    pub fn new(paired: PairedServer) -> anyhow::Result<Arc<Self>> {
        let signaler = Signaler::new(&paired.server, paired.key()?, &paired.relays)?;
        Ok(Arc::new(RemoteClient {
            paired,
            signaler,
            conn: tokio::sync::Mutex::new(None),
            status: Arc::new(
                watch::channel(Status {
                    state: "idle",
                    error: None,
                })
                .0,
            ),
        }))
    }

    pub fn name(&self) -> &str {
        &self.paired.name
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    fn set(&self, state: &'static str, error: Option<String>) {
        self.status.send_replace(Status { state, error });
    }

    /// Connect now (if not connected), e.g. to check the server is reachable.
    pub async fn connect(&self) -> anyhow::Result<()> {
        self.conn().await.map(|_| ())
    }

    async fn conn(&self) -> anyhow::Result<Arc<Conn>> {
        let mut slot = self.conn.lock().await;
        if let Some(c) = slot.as_ref()
            && c.alive.load(Ordering::Relaxed)
        {
            return Ok(c.clone());
        }
        self.set("connecting", None);
        match self.open().await {
            Ok(c) => {
                *slot = Some(c.clone());
                self.set("connected", None);
                Ok(c)
            }
            Err(e) => {
                *slot = None;
                self.set("failed", Some(e.to_string()));
                Err(e)
            }
        }
    }

    async fn open(&self) -> anyhow::Result<Arc<Conn>> {
        let ice = match self
            .signaler
            .ask(&FromDevice::Config, Duration::from_secs(15))
            .await?
        {
            FromServer::Config { ice_servers, .. } => ice_servers,
            _ => anyhow::bail!("unexpected reply"),
        };
        let mut sockets = Vec::new();
        if let Some(ip) = primary_ip() {
            sockets.push(UdpSocket::bind(SocketAddr::new(ip, 0)).await?);
        }
        sockets.push(UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?);
        let mut rtc = Rtc::builder().build(Instant::now());
        for s in &sockets {
            if let Ok(c) = Candidate::host(s.local_addr()?, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        if let Some(s) = sockets.first()
            && !s.local_addr()?.ip().is_loopback()
            && let Some(p) = crate::stun::public_address(s, &stun_servers(&ice)).await
            && p != s.local_addr()?
            && let Ok(c) = Candidate::server_reflexive(p, s.local_addr()?, "udp")
        {
            rtc.add_local_candidate(c);
        }
        let mut api = rtc.sdp_api();
        let cid = api.add_channel("t-org".into());
        let (offer, pending_offer) = api
            .apply()
            .ok_or_else(|| anyhow::anyhow!("couldn't create an offer"))?;
        let sdp = serde_json::to_value(&offer)?;
        let sid = uuid::Uuid::new_v4().to_string();
        let answer = match self
            .signaler
            .ask(&FromDevice::Offer { sid, sdp }, Duration::from_secs(20))
            .await?
        {
            FromServer::Answer { sdp, .. } => sdp,
            FromServer::Error { message, .. } => anyhow::bail!("{message}"),
            _ => anyhow::bail!("unexpected reply"),
        };
        let answer: SdpAnswer = serde_json::from_value(answer)?;
        rtc.sdp_api().accept_answer(pending_offer, answer)?;

        let (to_rtc, from_app) = mpsc::channel::<Vec<u8>>(64);
        let pending: Arc<Mutex<HashMap<u32, Pending>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let (pending_c, alive_c) = (pending.clone(), alive.clone());
        let (opened_tx, opened) = oneshot::channel();
        let lost = self.status.clone();
        let on_end = move || {
            lost.send_if_modified(|s| {
                let was = s.state == "connected";
                if was {
                    *s = Status {
                        state: "idle",
                        error: Some("the connection dropped".into()),
                    };
                }
                was
            });
        };
        tokio::spawn(async move {
            run(rtc, sockets, cid, from_app, pending, alive, opened_tx).await;
            on_end();
        });
        match tokio::time::timeout(Duration::from_secs(20), opened).await {
            Ok(Ok(())) => {}
            _ => {
                alive_c.store(false, Ordering::Relaxed);
                anyhow::bail!(
                    "couldn't connect to {} (no direct path between the networks)",
                    self.paired.name
                )
            }
        }
        Ok(Arc::new(Conn {
            to_rtc,
            pending: pending_c,
            next: AtomicU32::new(1),
            alive: alive_c,
        }))
    }

    /// An HTTP request to the server's API (`path` starts with `/api/`).
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> anyhow::Result<RemoteResponse> {
        let conn = self.conn().await?;
        let id = conn.next.fetch_add(1, Ordering::Relaxed);
        let (head_tx, head_rx) = oneshot::channel();
        let (body_tx, body_rx) = mpsc::unbounded_channel();
        conn.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                Pending {
                    head: Some(head_tx),
                    body: body_tx,
                },
            );
        let head = json!({ "method": method, "path": path, "headers": headers });
        let send = async {
            conn.to_rtc
                .send(frame(tunnel::REQ_HEAD, id, head.to_string().as_bytes()))
                .await?;
            for c in body.chunks(tunnel::CHUNK) {
                conn.to_rtc.send(frame(tunnel::REQ_BODY, id, c)).await?;
            }
            conn.to_rtc.send(frame(tunnel::REQ_END, id, &[])).await?;
            anyhow::Ok(())
        };
        if send.await.is_err() {
            conn.alive.store(false, Ordering::Relaxed);
            anyhow::bail!("the connection to {} dropped", self.paired.name);
        }
        match head_rx.await {
            Ok(Ok((status, headers))) => Ok(RemoteResponse {
                status,
                headers,
                body: body_rx,
                cancel: Some((id, conn.to_rtc.clone())),
            }),
            Ok(Err(e)) => anyhow::bail!("{e}"),
            Err(_) => anyhow::bail!("the connection to {} dropped", self.paired.name),
        }
    }
}

async fn run(
    mut rtc: Rtc,
    sockets: Vec<UdpSocket>,
    cid: ChannelId,
    mut from_app: mpsc::Receiver<Vec<u8>>,
    pending: Arc<Mutex<HashMap<u32, Pending>>>,
    alive: Arc<AtomicBool>,
    opened: oneshot::Sender<()>,
) {
    let mut opened = Some(opened);
    let mut open = false;
    let locals: Vec<SocketAddr> = sockets.iter().filter_map(|s| s.local_addr().ok()).collect();
    let (mut buf0, mut buf1) = ([0u8; 2048], [0u8; 2048]);
    let result: anyhow::Result<()> = async {
        loop {
            let timeout = loop {
                match rtc.poll_output()? {
                    Output::Timeout(t) => break t,
                    Output::Transmit(t) => {
                        let i = locals.iter().position(|a| *a == t.source).unwrap_or(0);
                        let _ = sockets[i].send_to(&t.contents, t.destination).await;
                    }
                    Output::Event(e) => match e {
                        RtcEvent::ChannelOpen(id, _) if id == cid => {
                            open = true;
                            if let Some(o) = opened.take() {
                                let _ = o.send(());
                            }
                        }
                        RtcEvent::ChannelData(d) => on_frame(&pending, &d.data),
                        RtcEvent::ChannelClose(_) => return Ok(()),
                        RtcEvent::IceConnectionStateChange(IceConnectionState::Disconnected) => return Ok(()),
                        _ => {}
                    },
                }
            };
            if !alive.load(Ordering::Relaxed) {
                return Ok(());
            }
            let can_send = open && rtc.channel(cid).is_some_and(|mut c| c.buffered_amount() < HIGH_WATER);
            let wait = timeout.saturating_duration_since(Instant::now()).min(Duration::from_millis(500));
            tokio::select! {
                r = sockets[0].recv_from(&mut buf0) => {
                    if let Ok((n, source)) = r && let Ok(contents) = buf0[..n].try_into() {
                        rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: locals[0], contents }))?;
                    }
                }
                r = async {
                    match sockets.get(1) {
                        Some(s) => s.recv_from(&mut buf1).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Ok((n, source)) = r && let Ok(contents) = buf1[..n].try_into() {
                        rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: locals[1], contents }))?;
                    }
                }
                _ = tokio::time::sleep(wait) => rtc.handle_input(Input::Timeout(Instant::now()))?,
                f = from_app.recv(), if can_send => {
                    let Some(f) = f else { return Ok(()) };
                    if let Some(mut c) = rtc.channel(cid) {
                        c.write(true, &f)?;
                    }
                }
            }
        }
    }
    .await;
    if let Err(e) = result {
        tracing::debug!(error = %e, "remote connection ended");
    }
    alive.store(false, Ordering::Relaxed);
    // Whoever waits gets an error (dropping the senders).
    pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn on_frame(pending: &Mutex<HashMap<u32, Pending>>, data: &[u8]) {
    let Some((typ, id, payload)) = tunnel::parse(data) else {
        return;
    };
    let mut map = pending.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = map.get_mut(&id) else { return };
    match typ {
        tunnel::RES_HEAD => {
            let head: Value = serde_json::from_slice(payload).unwrap_or_default();
            let status = head["status"].as_u64().unwrap_or(502) as u16;
            let headers = head["headers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| {
                    Some((
                        h.get(0)?.as_str()?.to_owned(),
                        h.get(1)?.as_str()?.to_owned(),
                    ))
                })
                .collect();
            if let Some(tx) = p.head.take() {
                let _ = tx.send(Ok((status, headers)));
            }
        }
        tunnel::RES_BODY => {
            let _ = p.body.send(Ok(payload.to_vec()));
        }
        tunnel::RES_END => {
            map.remove(&id);
        }
        tunnel::RES_ERROR => {
            let msg = String::from_utf8_lossy(payload).into_owned();
            if let Some(tx) = p.head.take() {
                let _ = tx.send(Err(msg));
            } else {
                let _ = p.body.send(Err(msg));
            }
            map.remove(&id);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_urls_from_ice_servers() {
        let ice = json!([
            { "urls": ["stun:stun.l.google.com:19302", "stun:stun.cloudflare.com:3478"] },
            { "urls": "turns:turn.example.com:443?transport=tcp", "username": "u", "credential": "c" },
            { "urls": "stun:s.example:3478?x=1" },
        ]);
        assert_eq!(
            stun_servers(&ice),
            [
                "stun.l.google.com:19302",
                "stun.cloudflare.com:3478",
                "s.example:3478"
            ]
        );
    }
}
