//! Remote access: paired devices reach this server from anywhere.
//!
//! While remote access is on, the server listens on Nostr relays for
//! encrypted messages addressed to its key (see `nostr.rs`, `signal.rs`).
//! A paired device asks for connection settings, then sends a WebRTC offer;
//! the server answers (signed with its identity key, so the device knows it's
//! really this server, and the answer pins the connection's DTLS fingerprint)
//! and the device connects directly (`session.rs`), through NATs, carrying
//! API requests over the data channel (`tunnel.rs`).
//!
//! Only paired device keys get answers, except for pairing itself (which
//! needs a valid one-time code).

pub mod session;

// The protocol pieces shared with devices live in torg-remote.
pub use torg_remote::{dev_relay, nostr, signal, stun, tunnel};

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use serde_json::{Value, json};
use torg_core::Core;
use torg_core::remote::{PairRequest, RemoteIdentity};
use uuid::Uuid;

use crate::extract::RemoteOrigin;
use nostr::{Event, RelayPool};
use signal::{FromDevice, FromServer};

const MAX_SESSIONS: usize = 64;
const MAX_SESSIONS_PER_DEVICE: usize = 4;
const MAX_CONCURRENT_HANDLES: usize = 64;
/// Pairing attempts accepted per minute per sender pubkey, and globally across all senders.
const PAIR_PER_KEY_PER_MINUTE: usize = 5;
const PAIR_GLOBAL_PER_MINUTE: usize = 60;

/// Run remote access for as long as the server runs, following the settings.
pub async fn run(core: Core, router: Router) {
    let mut changes = core.remote_changes();
    loop {
        match core.remote_connection_config().await {
            Ok(cfg) if cfg.enabled => {
                if let Err(e) = run_enabled(&core, &router, cfg, &mut changes).await {
                    tracing::warn!(error = %e, "remote access stopped");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
            Ok(_) => {
                core.update_remote_status(|s| *s = Default::default());
                if changes.changed().await.is_err() {
                    return;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading remote access settings failed");
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    }
}

type SessionEntry = (u64, Option<tokio::task::AbortHandle>);
type SessionMap = HashMap<Uuid, Vec<SessionEntry>>;
type PairTimes = (HashMap<String, VecDeque<Instant>>, VecDeque<Instant>);

struct Host {
    core: Core,
    router: Router,
    identity: RemoteIdentity,
    pk: String,
    pool: RelayPool,
    stun: Vec<String>,
    ice_servers: Value,
    relays: Vec<String>,
    name: String,
    /// Open sessions per device: (session number, abort handle once accepted; `None` while negotiating).
    sessions: Mutex<SessionMap>,
    next_session: std::sync::atomic::AtomicU64,
    handle_limit: Arc<tokio::sync::Semaphore>,
    pair_times: Mutex<PairTimes>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect::<Vec<_>>();
        for (_, list) in sessions {
            for (_, handle) in list {
                if let Some(t) = handle {
                    t.abort();
                }
            }
        }
    }
}

async fn run_enabled(
    core: &Core,
    router: &Router,
    cfg: torg_core::remote::RemoteConnectionConfig,
    changes: &mut tokio::sync::watch::Receiver<u64>,
) -> anyhow::Result<()> {
    let identity = core.remote_identity().await?;
    let pk = identity.public_hex();
    let filter = json!({ "kinds": [nostr::KIND], "#p": [pk], "since": jiff::Timestamp::now().as_second() - 60 });
    let (pool, mut rx) = RelayPool::start(&cfg.relays, filter);
    let stun = stun::servers();
    let mut ice = Vec::new();
    if !stun.is_empty() {
        ice.push(json!({ "urls": stun.iter().map(|s| format!("stun:{s}")).collect::<Vec<_>>() }));
    }
    if let Some((url, user, cred)) = &cfg.turn {
        let mut entry = serde_json::Map::new();
        entry.insert("urls".into(), json!(url));
        if let Some(u) = user {
            entry.insert("username".into(), json!(u));
        }
        if let Some(c) = cred {
            entry.insert("credential".into(), json!(c));
        }
        ice.push(Value::Object(entry));
    }
    let host = Arc::new(Host {
        core: core.clone(),
        router: router.clone(),
        identity,
        pk,
        pool,
        stun,
        ice_servers: Value::Array(ice),
        relays: cfg.relays.clone(),
        name: cfg.name.clone(),
        sessions: Mutex::new(HashMap::new()),
        next_session: Default::default(),
        handle_limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HANDLES)),
        pair_times: Mutex::new((HashMap::new(), VecDeque::new())),
    });
    let mut events = core.subscribe();
    let mut sweep = tokio::time::interval(Duration::from_secs(60));
    tracing::info!(relays = cfg.relays.len(), "remote access on");
    let mut seen: HashSet<String> = HashSet::new();
    let mut order: VecDeque<String> = VecDeque::new();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let Some(ev) = ev else { anyhow::bail!("relay pool stopped") };
                // The same event arrives from every relay.
                if !seen.insert(ev.id.clone()) {
                    continue;
                }
                order.push_back(ev.id.clone());
                if order.len() > 10_000 && let Some(old) = order.pop_front() {
                    seen.remove(&old);
                }
                let Ok(permit) = host.handle_limit.clone().try_acquire_owned() else {
                    tracing::debug!("dropping remote signaling event: handler limit reached");
                    continue;
                };
                let h = host.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    h.handle(ev).await;
                });
            }
            r = changes.changed() => {
                core.update_remote_status(|s| *s = Default::default());
                if r.is_err() {
                    anyhow::bail!("settings watch closed");
                }
                return Ok(());
            }
            ev = events.recv() => {
                // A device removed (or a pairing decided): end sessions of devices that are gone.
                let devices_changed = match ev {
                    Ok(e) => matches!(e.event, torg_core::reminders::ServerEvent::Changed { what: "devices" }),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(_) => false,
                };
                if devices_changed {
                    host.end_removed_sessions().await;
                }
            }
            _ = sweep.tick() => host.end_removed_sessions().await,
            _ = tick.tick() => {
                let relays = host.pool.connected();
                let sessions = host.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().map(Vec::len).sum();
                core.update_remote_status(|s| {
                    s.relays_connected = relays;
                    s.sessions = sessions;
                });
            }
        }
    }
}

impl Host {
    fn reply(&self, to: &Event, shared: &[u8; 32], msg: &FromServer) {
        let content = signal::seal(shared, &serde_json::to_vec(msg).unwrap_or_default());
        let tags = vec![
            vec!["p".into(), to.pubkey.clone()],
            vec!["e".into(), to.id.clone()],
        ];
        let ev = Event::new(&self.pk, tags, content, |d| self.identity.sign(d));
        self.pool.publish(&ev);
    }

    fn pair_allowed(&self, pubkey: &str) -> bool {
        let mut state = self.pair_times.lock().unwrap_or_else(|e| e.into_inner());
        let (by_key, global) = &mut *state;
        let now = Instant::now();
        let window = Duration::from_secs(60);
        while global
            .front()
            .is_some_and(|t| now.duration_since(*t) > window)
        {
            global.pop_front();
        }
        if global.len() >= PAIR_GLOBAL_PER_MINUTE {
            return false;
        }
        // Periodically drop stale per-key buckets.
        if by_key.len() > 256 {
            by_key.retain(|_, q| {
                while q.front().is_some_and(|t| now.duration_since(*t) > window) {
                    q.pop_front();
                }
                !q.is_empty()
            });
        }
        let q = by_key.entry(pubkey.to_owned()).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) > window) {
            q.pop_front();
        }
        if q.len() >= PAIR_PER_KEY_PER_MINUTE {
            return false;
        }
        q.push_back(now);
        global.push_back(now);
        true
    }

    async fn handle(self: Arc<Self>, ev: Event) {
        if ev.recipient() != Some(self.pk.as_str()) || !ev.is_fresh() || !ev.verify() {
            return;
        }
        let device = self
            .core
            .remote_device_for_key(&ev.pubkey)
            .await
            .ok()
            .flatten();
        let Ok(shared) = self.identity.shared_secret(&ev.pubkey) else {
            return;
        };
        let Some(plain) = signal::open(&shared, &ev.content) else {
            return;
        };
        let Ok(msg) = serde_json::from_slice::<FromDevice>(&plain) else {
            return;
        };
        let re = ev.id.clone();
        match (msg, device) {
            (FromDevice::Config, Some(_)) => {
                let msg = FromServer::Config {
                    re,
                    ice_servers: self.ice_servers.clone(),
                    relays: self.relays.clone(),
                    name: self.name.clone(),
                };
                self.reply(&ev, &shared, &msg);
            }
            (FromDevice::Offer { sid, sdp }, Some((device_id, user_id))) => {
                let msg = match self.start_session(device_id, user_id, sdp).await {
                    Ok(answer) => FromServer::Answer {
                        re,
                        sid,
                        sdp: answer,
                    },
                    Err(e) => {
                        tracing::warn!(error = %e, "remote offer failed");
                        FromServer::Error {
                            re,
                            message: e.to_string(),
                        }
                    }
                };
                self.reply(&ev, &shared, &msg);
            }
            (FromDevice::Pair { req }, _) => {
                let result = if !self.pair_allowed(&ev.pubkey) {
                    json!({ "error": "too many pairing attempts; try again in a minute" })
                } else {
                    match serde_json::from_value::<PairRequest>(req) {
                        // The key signing these messages must be the key being paired.
                        Ok(r) if r.device_key.eq_ignore_ascii_case(&ev.pubkey) => {
                            match self.core.redeem_pairing(r).await {
                                Ok(out) => serde_json::to_value(out).unwrap_or_default(),
                                Err(torg_core::Error::Unauthorized) => {
                                    json!({ "error": "this pairing code is invalid or expired" })
                                }
                                Err(e) => json!({ "error": e.to_string() }),
                            }
                        }
                        _ => json!({ "error": "bad pairing request" }),
                    }
                };
                self.reply(&ev, &shared, &FromServer::Pair { re, result });
            }
            (FromDevice::PairStatus { request_id }, _) => {
                let result = match request_id.parse() {
                    Ok(id) => match self.core.pairing_status(id, &ev.pubkey).await {
                        Ok(s) => serde_json::to_value(s).unwrap_or_default(),
                        Err(_) => json!({ "error": "unknown request" }),
                    },
                    Err(_) => json!({ "error": "unknown request" }),
                };
                self.reply(&ev, &shared, &FromServer::PairStatus { re, result });
            }
            // Unpaired devices get no answer to anything else.
            (_, None) => {}
        }
    }

    /// End the sessions of devices that were removed (or whose user was disabled).
    async fn end_removed_sessions(&self) {
        let devices: Vec<Uuid> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .copied()
            .collect();
        for d in devices {
            if self.core.remote_device_active(d).await.unwrap_or(true) {
                continue;
            }
            if let Some(list) = self
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&d)
            {
                tracing::info!(device = %d, "ending sessions of a removed device");
                for (_, t) in list {
                    if let Some(t) = t {
                        t.abort();
                    }
                }
            }
        }
    }

    async fn start_session(
        self: &Arc<Self>,
        device_id: Uuid,
        user_id: Uuid,
        sdp: Value,
    ) -> anyhow::Result<Value> {
        let n = self
            .next_session
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if s.values().map(Vec::len).sum::<usize>() >= MAX_SESSIONS {
                anyhow::bail!("the server is busy; try again shortly");
            }
            if s.get(&device_id).map_or(0, Vec::len) >= MAX_SESSIONS_PER_DEVICE {
                anyhow::bail!("this device has too many connections open");
            }
            // Reserve the slot before awaiting STUN so concurrent offers can't bypass limits.
            s.entry(device_id).or_default().push((n, None));
        }
        struct ReserveGuard<'a> {
            host: &'a Host,
            device_id: Uuid,
            n: u64,
            active: bool,
        }
        impl Drop for ReserveGuard<'_> {
            fn drop(&mut self) {
                if !self.active {
                    return;
                }
                let mut s = self.host.sessions.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(list) = s.get_mut(&self.device_id) {
                    list.retain(|(id, _)| *id != self.n);
                    if list.is_empty() {
                        s.remove(&self.device_id);
                    }
                }
            }
        }
        let mut guard = ReserveGuard {
            host: self,
            device_id,
            n,
            active: true,
        };
        let me = Arc::downgrade(self);
        let done = move || {
            let Some(me) = me.upgrade() else { return };
            let mut s = me.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = s.get_mut(&device_id) {
                list.retain(|(id, _)| *id != n);
                if list.is_empty() {
                    s.remove(&device_id);
                }
            }
        };
        let origin = RemoteOrigin { user_id, device_id };
        let (answer, public, task) =
            session::accept(self.router.clone(), origin, sdp, &self.stun, done).await?;
        guard.active = false;
        let mut abort_now = false;
        {
            let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = s.get_mut(&device_id)
                && let Some(entry) = list.iter_mut().find(|(id, _)| *id == n)
            {
                if task.is_finished() {
                    list.retain(|(id, _)| *id != n);
                    if list.is_empty() {
                        s.remove(&device_id);
                    }
                } else {
                    entry.1 = Some(task.clone());
                }
            } else {
                // Device was revoked (or session already ended) while STUN ran.
                abort_now = true;
            }
        }
        if abort_now {
            task.abort();
            anyhow::bail!("device is no longer paired");
        }
        if let Some(p) = public {
            self.core
                .update_remote_status(|s| s.public_address = Some(p.to_string()));
        }
        Ok(answer)
    }
}
