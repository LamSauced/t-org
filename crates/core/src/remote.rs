//! Remote access: reaching this server from anywhere without opening ports.
//!
//! This part covers identity and pairing; the connection itself (WebRTC, with
//! Nostr relays to find each other) builds on it.
//!
//! - The server has a long-lived key pair (secp256k1, BIP-340 Schnorr: the key
//!   type Nostr uses). Its public key is the server's identity: devices only
//!   accept a server that proves it holds the matching private key.
//! - Each paired device has its own key pair. The server only talks to
//!   registered device keys, so unpaired devices can't even reach sign-in.
//! - Pairing: a signed-in user (or the operator, `t-org-server pair`) creates a
//!   one-time code (128 random bits, 10 minutes, stored only as a hash). It
//!   travels in a QR code or link together with the server's public key. The
//!   device sends the code, its public key and a name, signed with its key.
//!   Unless the admin turned confirmation off, the user then allows or denies
//!   the device from a signed-in device.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::{AdminCtx, UserCtx};
use crate::db::{ms_to_dt, now_ms};
use crate::reminders::ServerEvent;
use crate::server_settings::{get, put};
use crate::{Core, Error, Result};

const KEY_SETTINGS: &str = "remote.settings";
const KEY_IDENTITY: &str = "remote.identity";
const IDENTITY_CONTEXT: &str = "settings:remote:identity";
const TURN_CONTEXT: &str = "settings:remote:turn_credential";

/// Public Nostr relays used to find each other (any can be swapped; messages are encrypted).
pub const DEFAULT_RELAYS: [&str; 3] = [
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
];
/// Where the web app for remote devices is published (GitHub Pages).
pub const DEFAULT_WEB_APP: &str = "https://lamsauced.github.io/t-org/";
/// How long a pairing code, and a request waiting for approval, stay valid.
pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_DEVICES_PER_USER: i64 = 20;
const MAX_RELAYS: usize = 8;
/// Domain separation for what a device signs when pairing.
const PAIR_CONTEXT: &str = "t-org/pair/v1";

// ------------------------------------------------------------------ settings

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    enabled: bool,
    confirm_pairing: Option<bool>,
    relays: Option<Vec<String>>,
    web_app_url: Option<String>,
    name: Option<String>,
    turn_url: Option<String>,
    turn_username: Option<String>,
    /// Base64 of the encrypted credential.
    turn_credential_enc: Option<String>,
}

/// What admins see (the TURN credential itself is never returned).
#[derive(Debug, Clone, Serialize)]
pub struct RemoteSettings {
    pub enabled: bool,
    /// New devices need the user's OK on a signed-in device.
    pub confirm_pairing: bool,
    pub relays: Vec<String>,
    pub web_app_url: String,
    /// Shown to devices when pairing.
    pub name: String,
    /// Optional relay for networks where a direct connection fails (`turn:` / `turns:` URL).
    pub turn_url: Option<String>,
    pub turn_username: Option<String>,
    pub has_turn_credential: bool,
    /// This server's identity (hex public key).
    pub server_key: String,
    pub status: RemoteStatus,
}

/// Update; omitted fields are unchanged, `""` (or an empty list) resets to the default.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RemoteSettingsInput {
    pub enabled: Option<bool>,
    pub confirm_pairing: Option<bool>,
    pub relays: Option<Vec<String>>,
    pub web_app_url: Option<String>,
    pub name: Option<String>,
    pub turn_url: Option<String>,
    pub turn_username: Option<String>,
    pub turn_credential: Option<String>,
}

fn load(conn: &Connection) -> Result<Stored> {
    Ok(match get(conn, KEY_SETTINGS)? {
        Some(v) => serde_json::from_str(&v).map_err(|e| Error::Internal(e.into()))?,
        None => Stored::default(),
    })
}

impl Stored {
    fn relays(&self) -> Vec<String> {
        self.relays
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect())
    }
    fn web_app_url(&self) -> String {
        self.web_app_url
            .clone()
            .unwrap_or_else(|| DEFAULT_WEB_APP.into())
    }
    fn name(&self) -> String {
        self.name.clone().unwrap_or_else(|| "t-org".into())
    }
    fn confirm(&self) -> bool {
        self.confirm_pairing.unwrap_or(true)
    }
}

fn is_local_host(u: &reqwest::Url) -> bool {
    matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn check_relay(r: &str) -> Result<String> {
    let u = reqwest::Url::parse(r.trim())
        .map_err(|_| Error::invalid(format!("relay {r:?} isn't a URL")))?;
    match u.scheme() {
        "wss" => {}
        "ws" if is_local_host(&u) => {}
        _ => {
            return Err(Error::invalid(format!(
                "relay {r:?} must be a wss:// address"
            )));
        }
    }
    Ok(u.to_string().trim_end_matches('/').to_owned())
}

fn check_web_app(w: &str) -> Result<String> {
    let mut u = reqwest::Url::parse(w.trim())
        .map_err(|_| Error::invalid("the web app address isn't a URL"))?;
    if u.scheme() != "https" && !(u.scheme() == "http" && is_local_host(&u)) {
        return Err(Error::invalid("the web app address must be https://"));
    }
    u.set_fragment(None);
    Ok(u.to_string())
}

fn check_turn(t: &str) -> Result<String> {
    let t = t.trim();
    if !(t.starts_with("turn:") || t.starts_with("turns:")) || t.len() > 300 {
        return Err(Error::invalid(
            "the TURN address must start with turn: or turns:",
        ));
    }
    Ok(t.to_owned())
}

fn trimmed(s: &str) -> Option<String> {
    Some(s.trim().to_owned()).filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------ pairing types

/// A one-time pairing invitation for a device (shown as a QR code and a link).
#[derive(Debug, Clone, Serialize)]
pub struct PairingInvite {
    pub id: Uuid,
    /// The one-time code (also inside `link`); shown once, never stored.
    pub code: String,
    /// Opens the web app and pairs: `<web app>#pair=<payload>`.
    pub link: String,
    /// The pairing data on its own (base64url JSON), for apps that scan it.
    pub payload: String,
    pub expires_at: jiff::Timestamp,
    /// QR code of `link`, as SVG.
    pub qr_svg: String,
    /// Whether the user must still allow the device after it uses the code.
    pub needs_confirmation: bool,
}

/// What's inside the QR code / link.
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

/// A device asking to pair.
#[derive(Debug, Clone, Deserialize)]
pub struct PairRequest {
    pub code: String,
    /// The device's public key (hex, 32 bytes).
    pub device_key: String,
    pub device_name: String,
    /// Schnorr signature (hex) over [`pair_digest`], proving the device holds its key.
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairOutcome {
    /// Paired: the device may connect.
    Paired { device_id: Uuid, username: String },
    /// Waiting for the user to allow it.
    Pending { request_id: Uuid },
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairStatus {
    Pending,
    Approved { device_id: Uuid },
    Denied,
    Expired,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteDevice {
    pub id: Uuid,
    pub name: String,
    pub created_at: jiff::Timestamp,
    pub last_seen_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingPairing {
    pub id: Uuid,
    pub device_name: String,
    pub created_at: jiff::Timestamp,
    pub expires_at: jiff::Timestamp,
}

/// What a device signs to pair (SHA-256 of the context, server key, code,
/// device key and name, newline-separated). The web app computes the same.
pub fn pair_digest(server_key: &str, code: &str, device_key: &str, device_name: &str) -> [u8; 32] {
    Sha256::digest(format!(
        "{PAIR_CONTEXT}\n{server_key}\n{code}\n{device_key}\n{device_name}"
    ))
    .into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn code_hash(code: &str) -> String {
    hex(&Sha256::digest(code.trim().as_bytes()))
}

fn clean_device_name(n: &str) -> String {
    let n: String = n
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    if n.is_empty() { "Device".into() } else { n }
}

/// Parse and check a device key (hex, x-only).
pub(crate) fn parse_device_key(k: &str) -> Result<VerifyingKey> {
    unhex(k)
        .filter(|b| b.len() == 32)
        .and_then(|b| VerifyingKey::from_slice(&b).ok())
        .ok_or_else(|| Error::invalid("device_key isn't a valid public key"))
}

fn qr_svg(text: &str) -> Result<String> {
    let qr = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M)
        .map_err(|e| Error::Internal(anyhow::anyhow!("QR code: {e}")))?;
    Ok(qr
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .build())
}

/// The QR code as text for a terminal (two rows per character).
pub fn qr_terminal(text: &str) -> Result<String> {
    let qr = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L)
        .map_err(|e| Error::Internal(anyhow::anyhow!("QR code: {e}")))?;
    let w = qr.width();
    let colors = qr.to_colors();
    let dark = |x: isize, y: isize| {
        x >= 0
            && y >= 0
            && (x as usize) < w
            && (y as usize) < w
            && colors[y as usize * w + x as usize] == qrcode::Color::Dark
    };
    let mut out = String::new();
    // Light-on-dark terminals and dark-on-light ones both scan: draw dark modules as spaces
    // on a light (█) background, with a quiet zone of 2.
    for y in (-2..w as isize + 2).step_by(2) {
        for x in -2..w as isize + 2 {
            out.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            });
        }
        out.push('\n');
    }
    Ok(out)
}

// ------------------------------------------------------------------ for the connection

/// This server's identity for signaling: signs and derives shared keys
/// without handing out the secret key.
#[derive(Clone)]
pub struct RemoteIdentity {
    key: SigningKey,
}

impl RemoteIdentity {
    pub fn public_hex(&self) -> String {
        hex(&self.key.verifying_key().to_bytes())
    }

    /// BIP-340 signature of a 32-byte digest.
    pub fn sign(&self, digest: &[u8; 32]) -> [u8; 64] {
        let mut aux = [0u8; 32];
        rand::fill(&mut aux);
        self.key
            .sign_raw(digest, &aux)
            .expect("signing a 32-byte digest")
            .to_bytes()
    }

    /// ECDH with a peer's x-only key: the shared point's x coordinate.
    pub fn shared_secret(&self, peer_hex: &str) -> Result<[u8; 32]> {
        shared_secret(&self.key, peer_hex)
    }
}

/// ECDH between a Schnorr secret key and an x-only public key (the x
/// coordinate doesn't depend on which y the key lifts to).
pub fn shared_secret(key: &SigningKey, peer_hex: &str) -> Result<[u8; 32]> {
    let x = unhex(peer_hex)
        .filter(|b| b.len() == 32)
        .ok_or_else(|| Error::invalid("bad peer key"))?;
    let mut sec1 = [0u8; 33];
    sec1[0] = 2;
    sec1[1..].copy_from_slice(&x);
    let peer =
        k256::PublicKey::from_sec1_bytes(&sec1).map_err(|_| Error::invalid("bad peer key"))?;
    let shared = k256::ecdh::diffie_hellman(key.as_nonzero_scalar(), peer.as_affine());
    let mut out = [0u8; 32];
    out.copy_from_slice(shared.raw_secret_bytes());
    Ok(out)
}

/// What the connection needs from the settings (includes the TURN credential).
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteConnectionConfig {
    pub enabled: bool,
    pub relays: Vec<String>,
    pub name: String,
    /// `(url, username, credential)`.
    pub turn: Option<(String, Option<String>, Option<String>)>,
}

/// Live state of the connection, shown to admins.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteStatus {
    /// Relays currently connected.
    pub relays_connected: Vec<String>,
    /// Open connections from devices.
    pub sessions: usize,
    /// This server's public address as seen from the internet (STUN), if known.
    pub public_address: Option<String>,
}

#[derive(Default)]
pub(crate) struct RemoteState {
    changed: std::sync::OnceLock<tokio::sync::watch::Sender<u64>>,
    status: std::sync::Mutex<RemoteStatus>,
}

impl RemoteState {
    fn changed(&self) -> &tokio::sync::watch::Sender<u64> {
        self.changed
            .get_or_init(|| tokio::sync::watch::channel(0).0)
    }
}

// ------------------------------------------------------------------ core

impl Core {
    pub async fn remote_identity(&self) -> Result<RemoteIdentity> {
        Ok(RemoteIdentity {
            key: self.identity().await?,
        })
    }

    /// Settings for the connection, TURN credential decrypted.
    pub async fn remote_connection_config(&self) -> Result<RemoteConnectionConfig> {
        let s = self.db().read(load).await?;
        let cred = match &s.turn_credential_enc {
            Some(b64) => {
                let enc = STANDARD
                    .decode(b64)
                    .map_err(|e| Error::Internal(e.into()))?;
                Some(self.secrets().decrypt_str(TURN_CONTEXT, &enc)?.to_string())
            }
            None => None,
        };
        Ok(RemoteConnectionConfig {
            enabled: s.enabled,
            relays: s.relays(),
            name: s.name(),
            turn: s
                .turn_url
                .clone()
                .map(|u| (u, s.turn_username.clone(), cred)),
        })
    }

    /// Changes whenever the remote settings change.
    pub fn remote_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.remote.changed().subscribe()
    }

    pub fn remote_status(&self) -> RemoteStatus {
        self.inner
            .remote
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_remote_status(&self, f: impl FnOnce(&mut RemoteStatus)) {
        f(&mut self
            .inner
            .remote
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner()));
    }

    fn remote_view(&self, s: &Stored, server_key: String) -> RemoteSettings {
        RemoteSettings {
            enabled: s.enabled,
            confirm_pairing: s.confirm(),
            relays: s.relays(),
            web_app_url: s.web_app_url(),
            name: s.name(),
            turn_url: s.turn_url.clone(),
            turn_username: s.turn_username.clone(),
            has_turn_credential: s.turn_credential_enc.is_some(),
            server_key,
            status: self.remote_status(),
        }
    }

    pub async fn remote_settings(&self, _admin: &AdminCtx) -> Result<RemoteSettings> {
        let key = self.server_key().await?;
        let s = self.db().read(load).await?;
        Ok(self.remote_view(&s, key))
    }

    pub async fn set_remote_settings(
        &self,
        _admin: &AdminCtx,
        input: RemoteSettingsInput,
    ) -> Result<RemoteSettings> {
        let relays = match input.relays {
            Some(list) if list.iter().all(|r| r.trim().is_empty()) => Some(None),
            Some(list) => {
                let list: Vec<String> = list
                    .iter()
                    .filter(|r| !r.trim().is_empty())
                    .map(|r| check_relay(r))
                    .collect::<Result<_>>()?;
                if list.len() > MAX_RELAYS {
                    return Err(Error::invalid(format!("at most {MAX_RELAYS} relays")));
                }
                Some(Some(list))
            }
            None => None,
        };
        let web = input
            .web_app_url
            .as_deref()
            .map(|w| trimmed(w).map(|w| check_web_app(&w)).transpose())
            .transpose()?;
        let turn = input
            .turn_url
            .as_deref()
            .map(|t| trimmed(t).map(|t| check_turn(&t)).transpose())
            .transpose()?;
        let name = input
            .name
            .as_deref()
            .map(|n| trimmed(n).map(|n| n.chars().take(60).collect::<String>()));
        let cred = match input.turn_credential.as_deref().map(str::trim) {
            Some("") => Some(None),
            Some(c) => Some(Some(
                STANDARD.encode(self.secrets().encrypt(TURN_CONTEXT, c.as_bytes())?),
            )),
            None => None,
        };
        let s = self
            .db()
            .write(move |c| {
                let mut s = load(c)?;
                if let Some(e) = input.enabled {
                    s.enabled = e;
                }
                if let Some(v) = input.confirm_pairing {
                    s.confirm_pairing = Some(v);
                }
                if let Some(r) = relays {
                    s.relays = r;
                }
                if let Some(w) = web {
                    s.web_app_url = w;
                }
                if let Some(n) = name {
                    s.name = n;
                }
                if let Some(t) = turn {
                    s.turn_url = t;
                }
                if let Some(u) = input.turn_username.as_deref() {
                    s.turn_username = trimmed(u);
                }
                if let Some(c2) = cred {
                    s.turn_credential_enc = c2;
                }
                put(
                    c,
                    KEY_SETTINGS,
                    Some(&serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?),
                )?;
                Ok(s)
            })
            .await?;
        let key = self.server_key().await?;
        self.inner.remote.changed().send_modify(|v| *v += 1);
        Ok(self.remote_view(&s, key))
    }

    /// Whether remote access is on (for users: may they pair devices?).
    pub async fn remote_enabled(&self) -> Result<bool> {
        Ok(self.db().read(load).await?.enabled)
    }

    /// This server's identity key, created on first use.
    pub(crate) async fn identity(&self) -> Result<SigningKey> {
        fn read(core: &Core, c: &Connection) -> Result<Option<SigningKey>> {
            let Some(b64) = get(c, KEY_IDENTITY)? else {
                return Ok(None);
            };
            let enc = STANDARD
                .decode(b64)
                .map_err(|e| Error::Internal(e.into()))?;
            let raw = core.secrets().decrypt(IDENTITY_CONTEXT, &enc)?;
            SigningKey::from_slice(&raw)
                .map(Some)
                .map_err(|_| Error::Internal(anyhow::anyhow!("corrupt server identity key")))
        }
        let core = self.clone();
        if let Some(k) = self.db().read(move |c| read(&core, c)).await? {
            return Ok(k);
        }
        let mut seed = [0u8; 32];
        let key = loop {
            rand::fill(&mut seed);
            if let Ok(k) = SigningKey::from_slice(&seed) {
                break k;
            }
        };
        let enc = STANDARD.encode(self.secrets().encrypt(IDENTITY_CONTEXT, &key.to_bytes())?);
        let core = self.clone();
        // Keep the first if another request created one meanwhile.
        self.db()
            .write(move |c| {
                if let Some(k) = read(&core, c)? {
                    return Ok(k);
                }
                put(c, KEY_IDENTITY, Some(&enc))?;
                Ok(key)
            })
            .await
    }

    /// This server's public identity (hex).
    pub async fn server_key(&self) -> Result<String> {
        Ok(hex(&self.identity().await?.verifying_key().to_bytes()))
    }

    async fn new_pairing(&self, user_id: Uuid, preapproved: bool) -> Result<PairingInvite> {
        let s = self.db().read(load).await?;
        if !s.enabled {
            return Err(Error::invalid(
                "remote access is off (an admin can turn it on under Admin → Server)",
            ));
        }
        let server_key = self.server_key().await?;
        let mut raw = [0u8; 16];
        rand::fill(&mut raw);
        let code = URL_SAFE_NO_PAD.encode(raw);
        let id = Uuid::now_v7();
        let now = now_ms();
        let expires = now + PAIRING_TTL.as_millis() as i64;
        let hash = code_hash(&code);
        self.db()
            .write(move |c| {
                // Old codes and requests aren't needed once expired.
                c.execute("DELETE FROM pairing_codes WHERE expires_at < ?1", [now - 86_400_000])?;
                c.execute(
                    "INSERT INTO pairing_codes (id, user_id, code_hash, preapproved, created_at, expires_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id.to_string(), user_id.to_string(), hash, preapproved, now, expires],
                )?;
                Ok(())
            })
            .await?;
        let payload = PairingPayload {
            v: 1,
            s: server_key,
            c: code.clone(),
            r: s.relays(),
            n: s.name(),
        };
        let payload = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).map_err(|e| Error::Internal(e.into()))?);
        let link = format!("{}#pair={payload}", s.web_app_url());
        Ok(PairingInvite {
            id,
            code,
            qr_svg: qr_svg(&link)?,
            link,
            payload,
            expires_at: ms_to_dt(expires),
            needs_confirmation: !preapproved,
        })
    }

    /// A pairing invitation for one of the user's own devices.
    pub async fn create_pairing(&self, ctx: &UserCtx) -> Result<PairingInvite> {
        let confirm = self.db().read(load).await?.confirm();
        self.new_pairing(ctx.user_id(), !confirm).await
    }

    /// For the operator at the server (`t-org-server pair`): no confirmation needed.
    pub async fn create_pairing_for(
        &self,
        _admin: &AdminCtx,
        username: &str,
    ) -> Result<PairingInvite> {
        let name = username.trim().to_lowercase();
        let uid: Option<String> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT id FROM users WHERE username = ?1 AND disabled = 0",
                    [name],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .await?;
        let uid = uid.and_then(|u| u.parse().ok()).ok_or(Error::NotFound)?;
        self.new_pairing(uid, true).await
    }

    /// A device presents a pairing code. `Err(Unauthorized)` for unknown or expired codes.
    pub async fn redeem_pairing(&self, req: PairRequest) -> Result<PairOutcome> {
        if !self.remote_enabled().await? {
            return Err(Error::Forbidden);
        }
        let server_key = self.server_key().await?;
        let device = parse_device_key(&req.device_key)?;
        let device_hex = hex(&device.to_bytes());
        let name = clean_device_name(&req.device_name);
        let sig = unhex(&req.signature)
            .and_then(|b| Signature::try_from(b.as_slice()).ok())
            .ok_or_else(|| Error::invalid("signature isn't valid"))?;
        // Signed over the name as sent (before cleaning) so the device's view matches.
        device
            .verify_raw(
                &pair_digest(&server_key, req.code.trim(), &device_hex, &req.device_name),
                &sig,
            )
            .map_err(|_| Error::invalid("the signature doesn't match the device key"))?;
        let hash = code_hash(&req.code);
        let now = now_ms();
        let (outcome, notify) = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                let row: Option<(String, String, bool)> = tx
                    .query_row(
                        "SELECT p.id, p.user_id, p.preapproved FROM pairing_codes p JOIN users u ON u.id = p.user_id
                         WHERE p.code_hash = ?1 AND p.used_at IS NULL AND p.expires_at > ?2 AND u.disabled = 0",
                        params![hash, now],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((code_id, user_id, preapproved)) = row else {
                    return Err(Error::Unauthorized);
                };
                let taken: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM remote_devices WHERE public_key = ?1)",
                    [&device_hex],
                    |r| r.get(0),
                )?;
                if taken {
                    return Err(Error::Conflict("this device is already paired".into()));
                }
                let count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM remote_devices WHERE user_id = ?1", [&user_id], |r| r.get(0))?;
                if count >= MAX_DEVICES_PER_USER {
                    return Err(Error::invalid(format!(
                        "at most {MAX_DEVICES_PER_USER} paired devices; remove one first"
                    )));
                }
                // One use only, whatever happens next.
                tx.execute("UPDATE pairing_codes SET used_at = ?2 WHERE id = ?1", params![code_id, now])?;
                let uid: Uuid = user_id.parse().map_err(|e: uuid::Error| Error::Internal(e.into()))?;
                let out = if preapproved {
                    let device_id = insert_device(&tx, &user_id, &name, &device_hex, now)?;
                    let username: String =
                        tx.query_row("SELECT username FROM users WHERE id = ?1", [&user_id], |r| r.get(0))?;
                    (PairOutcome::Paired { device_id, username }, (uid, None))
                } else {
                    let request_id = Uuid::now_v7();
                    tx.execute(
                        "INSERT INTO pairing_requests (id, code_id, user_id, device_name, public_key, status, created_at, expires_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
                        params![
                            request_id.to_string(),
                            code_id,
                            user_id,
                            name,
                            device_hex,
                            now,
                            now + PAIRING_TTL.as_millis() as i64
                        ],
                    )?;
                    (PairOutcome::Pending { request_id }, (uid, Some((request_id, name))))
                };
                tx.commit()?;
                Ok(out)
            })
            .await?;
        match notify {
            (uid, Some((request_id, device_name))) => self.publish(
                uid,
                ServerEvent::PairingRequest {
                    request_id,
                    device_name,
                },
            ),
            (uid, None) => self.publish(uid, ServerEvent::Changed { what: "devices" }),
        }
        Ok(outcome)
    }

    /// Where a pairing request stands (asked by the device that made it).
    pub async fn pairing_status(&self, request_id: Uuid, device_key: &str) -> Result<PairStatus> {
        let device_hex = hex(&parse_device_key(device_key)?.to_bytes());
        let row: Option<(String, Option<String>, i64)> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT status, device_id, expires_at FROM pairing_requests WHERE id = ?1 AND public_key = ?2",
                    params![request_id.to_string(), device_hex],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
            })
            .await?;
        let (status, device_id, expires) = row.ok_or(Error::NotFound)?;
        Ok(match status.as_str() {
            "approved" => PairStatus::Approved {
                device_id: device_id
                    .and_then(|d| d.parse().ok())
                    .ok_or(Error::NotFound)?,
            },
            "denied" => PairStatus::Denied,
            _ if expires < now_ms() => PairStatus::Expired,
            _ => PairStatus::Pending,
        })
    }

    /// The user's devices waiting for approval.
    pub async fn pending_pairings(&self, ctx: &UserCtx) -> Result<Vec<PendingPairing>> {
        let uid = ctx.user_id().to_string();
        let now = now_ms();
        self.db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id, device_name, created_at, expires_at FROM pairing_requests
                     WHERE user_id = ?1 AND status = 'pending' AND expires_at > ?2 ORDER BY created_at",
                )?;
                let rows = st
                    .query_map(params![uid, now], |r| {
                        Ok(PendingPairing {
                            id: crate::db::uuid_at(r, 0)?,
                            device_name: r.get(1)?,
                            created_at: ms_to_dt(r.get(2)?),
                            expires_at: ms_to_dt(r.get(3)?),
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    /// Allow or deny a device waiting to pair (the user's own requests only).
    pub async fn decide_pairing(&self, ctx: &UserCtx, request_id: Uuid, allow: bool) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let now = now_ms();
        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                let row: Option<(String, String, i64)> = tx
                    .query_row(
                        "SELECT device_name, public_key, expires_at FROM pairing_requests
                         WHERE id = ?1 AND user_id = ?2 AND status = 'pending'",
                        params![request_id.to_string(), uid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let (name, key, expires) = row.ok_or(Error::NotFound)?;
                if expires < now {
                    return Err(Error::invalid("this request expired; pair the device again"));
                }
                if allow {
                    let taken: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM remote_devices WHERE public_key = ?1)",
                        [&key],
                        |r| r.get(0),
                    )?;
                    if taken {
                        return Err(Error::Conflict("this device is already paired".into()));
                    }
                    let device_id = insert_device(&tx, &uid, &name, &key, now)?;
                    tx.execute(
                        "UPDATE pairing_requests SET status = 'approved', device_id = ?2, decided_at = ?3 WHERE id = ?1",
                        params![request_id.to_string(), device_id.to_string(), now],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE pairing_requests SET status = 'denied', decided_at = ?2 WHERE id = ?1",
                        params![request_id.to_string(), now],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.publish(ctx.user_id(), ServerEvent::Changed { what: "devices" });
        Ok(())
    }

    pub async fn remote_devices(&self, ctx: &UserCtx) -> Result<Vec<RemoteDevice>> {
        let uid = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id, name, created_at, last_seen_at FROM remote_devices WHERE user_id = ?1 ORDER BY created_at",
                )?;
                let rows = st
                    .query_map([uid], |r| {
                        Ok(RemoteDevice {
                            id: crate::db::uuid_at(r, 0)?,
                            name: r.get(1)?,
                            created_at: ms_to_dt(r.get(2)?),
                            last_seen_at: r.get::<_, Option<i64>>(3)?.map(ms_to_dt),
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn rename_remote_device(&self, ctx: &UserCtx, id: Uuid, name: &str) -> Result<()> {
        let (uid, name) = (ctx.user_id().to_string(), clean_device_name(name));
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "UPDATE remote_devices SET name = ?3 WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid, name],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Remove a paired device: its key stops working at once.
    pub async fn revoke_remote_device(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM remote_devices WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid],
                )?)
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.publish(ctx.user_id(), ServerEvent::Changed { what: "devices" });
        Ok(())
    }

    /// Whether a paired device still exists and its user is active.
    pub async fn remote_device_active(&self, id: Uuid) -> Result<bool> {
        self.db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM remote_devices d JOIN users u ON u.id = d.user_id
                     WHERE d.id = ?1 AND u.disabled = 0)",
                    [id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .await
    }

    /// The paired device with this key, if any (and its user is active): `(device id, user id)`.
    /// Marks it as seen.
    pub async fn remote_device_for_key(&self, key: &str) -> Result<Option<(Uuid, Uuid)>> {
        let Ok(k) = parse_device_key(key) else {
            return Ok(None);
        };
        let key = hex(&k.to_bytes());
        let now = now_ms();
        self.db()
            .write(move |c| {
                let row: Option<(String, String)> = c
                    .query_row(
                        "SELECT d.id, d.user_id FROM remote_devices d JOIN users u ON u.id = d.user_id
                         WHERE d.public_key = ?1 AND u.disabled = 0",
                        [&key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((d, u)) = row else { return Ok(None) };
                c.execute("UPDATE remote_devices SET last_seen_at = ?2 WHERE id = ?1", params![d, now])?;
                Ok(Some((
                    d.parse().map_err(|e: uuid::Error| Error::Internal(e.into()))?,
                    u.parse().map_err(|e: uuid::Error| Error::Internal(e.into()))?,
                )))
            })
            .await
    }
}

fn insert_device(
    tx: &rusqlite::Transaction<'_>,
    user_id: &str,
    name: &str,
    key: &str,
    now: i64,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    tx.execute(
        "INSERT INTO remote_devices (id, user_id, name, public_key, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id.to_string(), user_id, name, key, now],
    )?;
    Ok(id)
}

#[cfg(test)]
mod tests;
