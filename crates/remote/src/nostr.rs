//! Just enough Nostr (NIP-01) to find each other: signed events, and a pool of
//! relay connections that reconnects on its own.
//!
//! Signaling uses ephemeral events (relays pass them on without storing) of
//! kind [`KIND`], addressed with a `p` tag, content encrypted for the
//! recipient (see `signal.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;

/// Ephemeral, application-specific event kind for t-org signaling.
pub const KIND: u32 = 25050;
/// Events older (or newer) than this are ignored (replays, broken clocks).
pub const MAX_SKEW_SECS: i64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: i64,
    pub kind: u32,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn event_id(
    pubkey: &str,
    created_at: i64,
    kind: u32,
    tags: &[Vec<String>],
    content: &str,
) -> [u8; 32] {
    // NIP-01: sha256 of the compact JSON array.
    let ser = json!([0, pubkey, created_at, kind, tags, content]).to_string();
    Sha256::digest(ser.as_bytes()).into()
}

impl Event {
    /// A signed event; `sign` signs a 32-byte digest with the key of `pubkey`.
    pub fn new(
        pubkey: &str,
        tags: Vec<Vec<String>>,
        content: String,
        sign: impl FnOnce(&[u8; 32]) -> [u8; 64],
    ) -> Self {
        let created_at = jiff::Timestamp::now().as_second();
        let id = event_id(pubkey, created_at, KIND, &tags, &content);
        Event {
            id: hex(&id),
            pubkey: pubkey.to_owned(),
            created_at,
            kind: KIND,
            tags,
            content,
            sig: hex(&sign(&id)),
        }
    }

    /// The id matches the content and the signature is the author's.
    pub fn verify(&self) -> bool {
        let id = event_id(
            &self.pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        );
        if hex(&id) != self.id {
            return false;
        }
        let (Some(pk), Some(sig)) = (unhex(&self.pubkey), unhex(&self.sig)) else {
            return false;
        };
        let (Ok(pk), Ok(sig)) = (
            k256::schnorr::VerifyingKey::from_slice(&pk),
            k256::schnorr::Signature::try_from(sig.as_slice()),
        ) else {
            return false;
        };
        pk.verify_raw(&id, &sig).is_ok()
    }

    /// Recent enough to act on.
    pub fn is_fresh(&self) -> bool {
        (jiff::Timestamp::now().as_second() - self.created_at).abs() <= MAX_SKEW_SECS
    }

    /// The first `p` tag (the recipient).
    pub fn recipient(&self) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("p"))
            .and_then(|t| t.get(1))
            .map(String::as_str)
    }
}

/// Connections to several relays: everything received that matches the
/// subscription comes out of one channel (duplicates included; the caller
/// de-duplicates by id), and published events go to every relay.
pub struct RelayPool {
    out: broadcast::Sender<String>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    connected: Arc<Mutex<HashMap<String, bool>>>,
}

impl RelayPool {
    /// Connect to `relays`, subscribing with `filter` (a NIP-01 filter object).
    pub fn start(relays: &[String], filter: Value) -> (Self, mpsc::Receiver<Event>) {
        let (out, _) = broadcast::channel(256);
        let (tx, rx) = mpsc::channel(256);
        let connected = Arc::new(Mutex::new(HashMap::new()));
        let tasks = relays
            .iter()
            .map(|url| {
                let (url, filter, tx, out, connected) = (
                    url.clone(),
                    filter.clone(),
                    tx.clone(),
                    out.clone(),
                    connected.clone(),
                );
                tokio::spawn(async move { relay_loop(url, filter, tx, out, connected).await })
            })
            .collect();
        (
            RelayPool {
                out,
                tasks,
                connected,
            },
            rx,
        )
    }

    pub fn publish(&self, ev: &Event) {
        let _ = self.out.send(json!(["EVENT", ev]).to_string());
    }

    pub fn connected(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, up)| **up)
            .map(|(u, _)| u.clone())
            .collect();
        v.sort();
        v
    }
}

impl Drop for RelayPool {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

async fn relay_loop(
    url: String,
    filter: Value,
    tx: mpsc::Sender<Event>,
    out: broadcast::Sender<String>,
    connected: Arc<Mutex<HashMap<String, bool>>>,
) {
    let mut backoff = Duration::from_secs(1);
    let set = |up: bool| {
        connected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(url.clone(), up);
    };
    loop {
        let mut outgoing = out.subscribe();
        match tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(url.as_str()),
        )
        .await
        {
            Ok(Ok((mut ws, _))) => {
                let sub = json!(["REQ", "t-org", filter]).to_string();
                if ws.send(Message::text(sub)).await.is_ok() {
                    set(true);
                    tracing::debug!(relay = %url, "relay connected");
                    backoff = Duration::from_secs(1);
                    let mut ping = tokio::time::interval(Duration::from_secs(30));
                    ping.tick().await;
                    let mut awaiting_pong = false;
                    loop {
                        tokio::select! {
                            msg = ws.next() => match msg {
                                Some(Ok(Message::Text(t))) => {
                                    awaiting_pong = false;
                                    if let Some(ev) = parse_event(&t)
                                        && tx.send(ev).await.is_err()
                                    {
                                        return;
                                    }
                                }
                                Some(Ok(Message::Ping(p))) => {
                                    let _ = ws.send(Message::Pong(p)).await;
                                }
                                Some(Ok(Message::Pong(_))) => {
                                    awaiting_pong = false;
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                Some(Ok(_)) => {}
                            },
                            m = outgoing.recv() => match m {
                                Ok(text) => {
                                    if ws.send(Message::text(text)).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => {}
                                Err(broadcast::error::RecvError::Closed) => return,
                            },
                            _ = ping.tick() => {
                                if awaiting_pong {
                                    tracing::debug!(relay = %url, "relay stopped answering pings; reconnecting");
                                    break;
                                }
                                awaiting_pong = true;
                                if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Err(e)) => tracing::debug!(relay = %url, error = %e, "relay connection failed"),
            Err(_) => tracing::debug!(relay = %url, "relay connection timed out"),
        }
        set(false);
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// `["EVENT", <sub>, <event>]` from a relay.
fn parse_event(text: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(text).ok()?;
    let arr = v.as_array()?;
    if arr.first()?.as_str()? != "EVENT" {
        return None;
    }
    serde_json::from_value(arr.get(2)?.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_events_verify_and_tampering_fails() {
        let key = k256::schnorr::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let pk = hex(&key.verifying_key().to_bytes());
        let ev = Event::new(
            &pk,
            vec![vec!["p".into(), "ab".repeat(32)]],
            "hello".into(),
            |d| key.sign_raw(d, &[0; 32]).unwrap().to_bytes(),
        );
        assert!(ev.verify() && ev.is_fresh());
        assert_eq!(ev.recipient(), Some("ab".repeat(32).as_str()));
        let mut bad = ev.clone();
        bad.content = "hellO".into();
        assert!(!bad.verify(), "content changed");
        let mut bad = ev.clone();
        bad.pubkey = hex(&k256::schnorr::SigningKey::from_slice(&[8u8; 32])
            .unwrap()
            .verifying_key()
            .to_bytes());
        assert!(!bad.verify(), "other author");
        let mut old = ev.clone();
        old.created_at -= 3600;
        assert!(!old.is_fresh());
        // What a relay sends.
        let line = json!(["EVENT", "t-org", ev]).to_string();
        assert_eq!(parse_event(&line), Some(ev));
        assert_eq!(parse_event(r#"["EOSE","t-org"]"#), None);
    }

    /// The id serialization matches NIP-01's reference (nostr-tools) for a known event.
    #[test]
    fn nip01_id_vector() {
        let id = event_id(
            "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
            1_700_000_000,
            1,
            &[vec!["p".into(), "x".into()]],
            "a \"quote\" and\nnewline",
        );
        let manual = Sha256::digest(
            br#"[0,"79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",1700000000,1,[["p","x"]],"a \"quote\" and\nnewline"]"#,
        );
        assert_eq!(id.as_slice(), manual.as_slice());
    }
}
