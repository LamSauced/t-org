//! A minimal Nostr relay for development and tests (`cargo run -p torg-remote
//! --example dev_relay`): forwards events to matching subscriptions, stores
//! nothing. Verifies signatures like real relays do.

use std::collections::HashMap;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;

use crate::nostr::Event;

fn matches(filter: &Value, ev: &Event) -> bool {
    let list = |k: &str| filter.get(k).and_then(Value::as_array);
    if let Some(kinds) = list("kinds")
        && !kinds.iter().any(|k| k.as_u64() == Some(ev.kind as u64))
    {
        return false;
    }
    if let Some(authors) = list("authors")
        && !authors
            .iter()
            .any(|a| a.as_str() == Some(ev.pubkey.as_str()))
    {
        return false;
    }
    if let Some(ps) = list("#p") {
        let tagged = |p: &Value| {
            ev.tags.iter().any(|t| {
                t.first().map(String::as_str) == Some("p")
                    && t.get(1).map(String::as_str) == p.as_str()
            })
        };
        if !ps.iter().any(tagged) {
            return false;
        }
    }
    true
}

/// Serve until the task is dropped.
pub async fn serve(listener: TcpListener) {
    let (bus, _) = broadcast::channel::<Event>(1024);
    while let Ok((tcp, _)) = listener.accept().await {
        let bus = bus.clone();
        tokio::spawn(async move {
            let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                return;
            };
            let mut subs: HashMap<String, Value> = HashMap::new();
            let mut rx = bus.subscribe();
            loop {
                tokio::select! {
                    m = ws.next() => {
                        let Some(Ok(Message::Text(t))) = m else {
                            if matches!(m, Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_)))) { continue; }
                            return;
                        };
                        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                        match v.get(0).and_then(Value::as_str) {
                            Some("REQ") => {
                                if let (Some(id), Some(f)) = (v.get(1).and_then(Value::as_str), v.get(2)) {
                                    subs.insert(id.to_owned(), f.clone());
                                    let _ = ws.send(Message::text(json!(["EOSE", id]).to_string())).await;
                                }
                            }
                            Some("CLOSE") => {
                                if let Some(id) = v.get(1).and_then(Value::as_str) {
                                    subs.remove(id);
                                }
                            }
                            Some("EVENT") => {
                                let Some(ev) = v.get(1).and_then(|e| serde_json::from_value::<Event>(e.clone()).ok()) else { continue };
                                let ok = ev.verify();
                                let _ = ws.send(Message::text(json!(["OK", ev.id, ok, if ok { "" } else { "invalid: bad signature" }]).to_string())).await;
                                if ok {
                                    let _ = bus.send(ev);
                                }
                            }
                            _ => {}
                        }
                    }
                    ev = rx.recv() => {
                        let Ok(ev) = ev else { continue };
                        for (id, f) in &subs {
                            if matches(f, &ev) {
                                let _ = ws.send(Message::text(json!(["EVENT", id, ev]).to_string())).await;
                            }
                        }
                    }
                }
            }
        });
    }
}
