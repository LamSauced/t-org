//! The pairing format, device side. Mirrors `torg_core::remote` (the server
//! side) and `ui/src/lib/pairing.ts`; all three test the same digest vector.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use k256::schnorr::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::nostr::{hex, unhex};

/// What a pairing QR code / link carries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PairingPayload {
    pub v: u8,
    /// Server public key (hex).
    pub s: String,
    /// One-time code.
    pub c: String,
    /// Relays to find the server through.
    pub r: Vec<String>,
    /// Server name.
    pub n: String,
}

/// Read a pairing link (`…#pair=<base64url JSON>`) or a bare payload.
pub fn parse_pairing(link_or_payload: &str) -> anyhow::Result<PairingPayload> {
    let s = link_or_payload.trim();
    let b64 = match s.find("pair=") {
        Some(i) => s[i + 5..].split(['&', '#', ' ']).next().unwrap_or(""),
        None => s,
    };
    let bad = || anyhow::anyhow!("this isn't a valid t-org pairing link");
    let json = URL_SAFE_NO_PAD
        .decode(b64.trim_end_matches('='))
        .map_err(|_| bad())?;
    let p: PairingPayload = serde_json::from_slice(&json).map_err(|_| bad())?;
    if p.v != 1 || p.s.len() != 64 || unhex(&p.s).is_none() || p.c.is_empty() || p.r.is_empty() {
        return Err(bad());
    }
    Ok(p)
}

/// SHA-256 of what a device signs to pair.
pub fn pair_digest(server_key: &str, code: &str, device_key: &str, device_name: &str) -> [u8; 32] {
    Sha256::digest(format!(
        "t-org/pair/v1\n{server_key}\n{code}\n{device_key}\n{device_name}"
    ))
    .into()
}

/// ECDH between a Schnorr secret key and an x-only public key: the shared x coordinate.
pub fn shared_secret(key: &SigningKey, peer_hex: &str) -> anyhow::Result<[u8; 32]> {
    let x = unhex(peer_hex)
        .filter(|b| b.len() == 32)
        .ok_or_else(|| anyhow::anyhow!("bad peer key"))?;
    let mut sec1 = [0u8; 33];
    sec1[0] = 2;
    sec1[1..].copy_from_slice(&x);
    let peer =
        k256::PublicKey::from_sec1_bytes(&sec1).map_err(|_| anyhow::anyhow!("bad peer key"))?;
    let shared = k256::ecdh::diffie_hellman(key.as_nonzero_scalar(), peer.as_affine());
    let mut out = [0u8; 32];
    out.copy_from_slice(shared.raw_secret_bytes());
    Ok(out)
}

pub fn new_device_key() -> SigningKey {
    let mut seed = [0u8; 32];
    loop {
        rand::fill(&mut seed);
        if let Ok(k) = SigningKey::from_slice(&seed) {
            return k;
        }
    }
}

pub fn public_hex(key: &SigningKey) -> String {
    hex(&key.verifying_key().to_bytes())
}

pub fn sign(key: &SigningKey, digest: &[u8; 32]) -> [u8; 64] {
    let mut aux = [0u8; 32];
    rand::fill(&mut aux);
    key.sign_raw(digest, &aux)
        .expect("signing a 32-byte digest")
        .to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_vector_and_links() {
        // Same vector as crates/core/src/remote/tests.rs and ui/src/lib/lib.test.ts.
        let d = pair_digest(&"ab".repeat(32), "code123", &"cd".repeat(32), "Pixel 8");
        assert_eq!(
            hex(&d),
            "c4d6f4cc55d810484b1caad2f7a35c7898b29888776ec8c063ce154428243512"
        );
        let p = PairingPayload {
            v: 1,
            s: "ab".repeat(32),
            c: "c0de".into(),
            r: vec!["wss://r".into()],
            n: "Home".into(),
        };
        let b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p).unwrap());
        assert_eq!(
            parse_pairing(&format!("https://me.github.io/t-org/#pair={b64}")).unwrap(),
            p
        );
        assert_eq!(parse_pairing(&format!("  {b64} ")).unwrap(), p);
        assert!(parse_pairing("https://example.com/#pair=bm9wZQ").is_err());
        let a = new_device_key();
        let b = new_device_key();
        assert_eq!(
            shared_secret(&a, &public_hex(&b)).unwrap(),
            shared_secret(&b, &public_hex(&a)).unwrap()
        );
    }
}
