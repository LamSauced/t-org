//! The signaling messages between a device and the server, and their
//! encryption: AES-256-GCM with a key from HKDF-SHA256 over the ECDH shared
//! secret of the two Nostr keys. Content is `base64(nonce ‖ ciphertext)`.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

const INFO: &[u8] = b"t-org/signal/v1";

fn cipher(shared_x: &[u8; 32]) -> Aes256Gcm {
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(None, shared_x)
        .expand(INFO, &mut key)
        .expect("32 bytes is a valid HKDF length");
    Aes256Gcm::new_from_slice(&key).expect("32-byte key")
}

pub fn seal(shared_x: &[u8; 32], plaintext: &[u8]) -> String {
    let mut nonce = [0u8; 12];
    rand::fill(&mut nonce);
    let n = Nonce::try_from(nonce.as_slice()).expect("12-byte nonce");
    let ct = cipher(shared_x)
        .encrypt(&n, plaintext)
        .expect("AES-GCM encryption");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ct);
    STANDARD.encode(out)
}

pub fn open(shared_x: &[u8; 32], content: &str) -> Option<Vec<u8>> {
    let raw = STANDARD.decode(content.trim()).ok()?;
    if raw.len() < 12 + 16 {
        return None;
    }
    let n = Nonce::try_from(&raw[..12]).ok()?;
    cipher(shared_x).decrypt(&n, &raw[12..]).ok()
}

/// From a device.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromDevice {
    /// Ask for connection settings (STUN/TURN servers, current relays).
    Config,
    /// A WebRTC offer (the browser's `RTCSessionDescription` JSON) for session `sid`.
    Offer { sid: String, sdp: Value },
    /// Pair with a one-time code (a `PairRequest`).
    Pair { req: Value },
    /// Where a pairing request stands.
    PairStatus { request_id: String },
}

/// From the server; `re` is the id of the event being answered.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromServer {
    Config {
        re: String,
        ice_servers: Value,
        relays: Vec<String>,
        name: String,
    },
    Answer {
        re: String,
        sid: String,
        sdp: Value,
    },
    Pair {
        re: String,
        result: Value,
    },
    PairStatus {
        re: String,
        result: Value,
    },
    Error {
        re: String,
        message: String,
    },
}

impl FromServer {
    /// The id of the event this answers.
    pub fn re(&self) -> &str {
        match self {
            FromServer::Config { re, .. }
            | FromServer::Answer { re, .. }
            | FromServer::Pair { re, .. }
            | FromServer::PairStatus { re, .. }
            | FromServer::Error { re, .. } => re,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_messages_open_only_with_the_shared_key() {
        let k = [3u8; 32];
        let c = seal(&k, b"{\"t\":\"config\"}");
        assert_ne!(seal(&k, b"x"), seal(&k, b"x"), "random nonces");
        assert_eq!(open(&k, &c).unwrap(), b"{\"t\":\"config\"}");
        assert!(open(&[4u8; 32], &c).is_none(), "wrong key");
        let mut raw = STANDARD.decode(&c).unwrap();
        raw[20] ^= 1;
        assert!(open(&k, &STANDARD.encode(raw)).is_none(), "tampered");
        let m: FromDevice = serde_json::from_slice(&open(&k, &c).unwrap()).unwrap();
        assert_eq!(m, FromDevice::Config);
    }
}
