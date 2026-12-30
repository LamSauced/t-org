//! HTTP over the WebRTC data channel.
//!
//! Binary frames: `[type: u8][request id: u32 BE][payload]`. A request is
//! `REQ_HEAD` (JSON `{method, path, headers}`), any number of `REQ_BODY`, then
//! `REQ_END`; the response comes back as `RES_HEAD` (JSON `{status, headers}`),
//! `RES_BODY` chunks and `RES_END` (or `RES_ERROR`). `CANCEL` stops a request
//! (e.g. the live event stream). Requests go through the normal API router,
//! so sign-in, permissions and limits apply exactly as over HTTP, and they're
//! tagged with the device's user ([`RemoteOrigin`]): a device can only act as
//! the user it was paired for.

use std::collections::HashMap;

use axum::Router;
use axum::body::Body;
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tower::ServiceExt;

use crate::RemoteOrigin;

pub const REQ_HEAD: u8 = 1;
pub const REQ_BODY: u8 = 2;
pub const REQ_END: u8 = 3;
pub const RES_HEAD: u8 = 4;
pub const RES_BODY: u8 = 5;
pub const RES_END: u8 = 6;
pub const CANCEL: u8 = 7;
pub const RES_ERROR: u8 = 8;

/// Largest response chunk (well under data channel message limits).
pub const CHUNK: usize = 16 * 1024;
const MAX_BODY: usize = 24 * 1024 * 1024;
const MAX_CONCURRENT: usize = 32;

pub fn frame(typ: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + payload.len());
    f.push(typ);
    f.extend_from_slice(&id.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

pub fn parse(f: &[u8]) -> Option<(u8, u32, &[u8])> {
    if f.len() < 5 {
        return None;
    }
    Some((f[0], u32::from_be_bytes([f[1], f[2], f[3], f[4]]), &f[5..]))
}

#[derive(Debug, Deserialize)]
struct Head {
    method: String,
    path: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

#[derive(Debug, Serialize)]
struct ResHead {
    status: u16,
    headers: Vec<(String, String)>,
}

struct Pending {
    head: Head,
    body: Vec<u8>,
}

/// One device connection's requests.
pub struct Tunnel {
    router: Router,
    origin: RemoteOrigin,
    out: mpsc::Sender<Vec<u8>>,
    pending: HashMap<u32, Pending>,
    running: HashMap<u32, tokio::task::JoinHandle<()>>,
}

impl Tunnel {
    pub fn new(router: Router, origin: RemoteOrigin, out: mpsc::Sender<Vec<u8>>) -> Self {
        Tunnel {
            router,
            origin,
            out,
            pending: HashMap::new(),
            running: HashMap::new(),
        }
    }

    fn fail(&self, id: u32, msg: &str) {
        let _ = self.out.try_send(frame(RES_ERROR, id, msg.as_bytes()));
    }

    pub fn on_frame(&mut self, data: &[u8]) {
        let Some((typ, id, payload)) = parse(data) else {
            return;
        };
        match typ {
            REQ_HEAD => {
                self.running.retain(|_, t| !t.is_finished());
                if self.running.len() + self.pending.len() >= MAX_CONCURRENT {
                    return self.fail(id, "too many requests at once");
                }
                match serde_json::from_slice::<Head>(payload) {
                    Ok(head) if head.path.starts_with("/api/") => {
                        self.pending.insert(
                            id,
                            Pending {
                                head,
                                body: Vec::new(),
                            },
                        );
                    }
                    Ok(_) => self.fail(id, "only /api/ requests are allowed"),
                    Err(_) => self.fail(id, "bad request head"),
                }
            }
            REQ_BODY => {
                let too_big = match self.pending.get_mut(&id) {
                    Some(p) => {
                        p.body.extend_from_slice(payload);
                        p.body.len() > MAX_BODY
                    }
                    None => false,
                };
                if too_big {
                    self.pending.remove(&id);
                    self.fail(id, "request body too large");
                }
            }
            REQ_END => {
                if let Some(p) = self.pending.remove(&id) {
                    let (router, origin, out) =
                        (self.router.clone(), self.origin, self.out.clone());
                    self.running
                        .insert(id, tokio::spawn(dispatch(router, origin, out, id, p)));
                }
            }
            CANCEL => {
                self.pending.remove(&id);
                if let Some(t) = self.running.remove(&id) {
                    t.abort();
                }
            }
            _ => {}
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        for t in self.running.values() {
            t.abort();
        }
    }
}

async fn dispatch(
    router: Router,
    origin: RemoteOrigin,
    out: mpsc::Sender<Vec<u8>>,
    id: u32,
    p: Pending,
) {
    let mut req = axum::http::Request::builder()
        .method(p.head.method.as_str())
        .uri(p.head.path.as_str());
    for (k, v) in &p.head.headers {
        let lk = k.to_ascii_lowercase();
        // Hop-by-hop and computed headers are the transport's business.
        if !matches!(
            lk.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding" | "accept-encoding"
        ) {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    let Ok(mut req) = req.body(Body::from(p.body)) else {
        let _ = out.send(frame(RES_ERROR, id, b"bad request")).await;
        return;
    };
    req.extensions_mut().insert(origin);
    let res = match router.oneshot(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    let head = ResHead {
        status: res.status().as_u16(),
        headers: res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect(),
    };
    if out
        .send(frame(
            RES_HEAD,
            id,
            &serde_json::to_vec(&head).unwrap_or_default(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut body = res.into_body();
    while let Some(f) = body.frame().await {
        let Ok(f) = f else {
            let _ = out.send(frame(RES_ERROR, id, b"response failed")).await;
            return;
        };
        if let Ok(data) = f.into_data() {
            for c in data.chunks(CHUNK) {
                if out.send(frame(RES_BODY, id, c)).await.is_err() {
                    return;
                }
            }
        }
    }
    let _ = out.send(frame(RES_END, id, &[])).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let f = frame(RES_BODY, 0xDEAD_BEEF, b"hi");
        assert_eq!(parse(&f), Some((RES_BODY, 0xDEAD_BEEF, &b"hi"[..])));
        assert_eq!(parse(&[1, 2]), None);
    }
}
