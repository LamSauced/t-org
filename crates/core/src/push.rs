//! Web Push: system notifications on phones and computers while t-org isn't
//! open (reminders, tool calls waiting for approval).
//!
//! Implemented from the RFCs on RustCrypto primitives:
//! - RFC 8291 message encryption (ECDH P-256 + HKDF-SHA256 + AES-128-GCM,
//!   `aes128gcm` content coding from RFC 8188),
//! - RFC 8292 VAPID (an ES256-signed JWT identifying this server).
//!
//! The browser gives us an endpoint URL at its push service (Google, Apple,
//! Mozilla…). Endpoints must be https and public (they are user-supplied URLs).

use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use torg_net::Access;
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{now_ms, uuid_at};
use crate::reminders::ServerEvent;
use crate::server_settings::{get, put};
use crate::{Core, Error, Result};

const KEY: &str = "push.vapid";
const SECRET_CONTEXT: &str = "settings:push:vapid";
const RECORD_SIZE: u32 = 4096;
/// Push services accept ~4 KB; keep payloads well under.
const MAX_PAYLOAD: usize = 3000;
const TTL_SECS: u32 = 24 * 60 * 60;
/// Subscriptions that fail this many times in a row are dropped.
const MAX_FAILURES: i64 = 10;
const MAX_SUBSCRIPTIONS_PER_USER: i64 = 20;

/// What a notification shows. `url` is opened (within the app) when tapped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PushMessage {
    pub title: String,
    pub body: String,
    pub tag: String,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

/// As produced by the browser's `PushSubscription.toJSON()`.
#[derive(Debug, Clone, Deserialize)]
pub struct NewSubscription {
    pub endpoint: String,
    pub keys: SubscriptionKeys,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushSubscription {
    pub id: Uuid,
    pub label: String,
    /// The push service's host (e.g. fcm.googleapis.com), not the full endpoint.
    pub service: String,
    pub this_device: bool,
    pub created_at: jiff::Timestamp,
    pub last_ok_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PushReport {
    pub sent: usize,
    pub failed: usize,
    pub removed: usize,
}

// ------------------------------------------------------------------ crypto

fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Browsers send base64url, sometimes padded or in standard base64.
fn decode_b64(s: &str) -> Option<Vec<u8>> {
    let t = s.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD.decode(t).ok().or_else(|| {
        base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(t)
            .ok()
    })
}

fn public_bytes(pk: &PublicKey) -> Vec<u8> {
    pk.to_sec1_point(false).as_bytes().to_vec()
}

fn hkdf_expand(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("valid HKDF length");
    out
}

/// RFC 8291 `aes128gcm` encryption of `payload` for a subscription.
/// `as_secret` and `salt` are random per message (parameters for tests).
pub(crate) fn encrypt(
    payload: &[u8],
    ua_public: &[u8],
    auth_secret: &[u8],
    as_secret: &SecretKey,
    salt: &[u8; 16],
) -> Result<Vec<u8>> {
    let ua = PublicKey::from_sec1_bytes(ua_public)
        .map_err(|_| Error::invalid("bad subscription key"))?;
    let as_public = public_bytes(&as_secret.public_key());
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua.as_affine());
    // IKM = HKDF(auth_secret, ecdh_secret, "WebPush: info" || 0 || ua_public || as_public)
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(&as_public);
    let ikm = hkdf_expand(
        auth_secret,
        shared.raw_secret_bytes().as_slice(),
        &key_info,
        32,
    );
    let cek = hkdf_expand(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16);
    let nonce = hkdf_expand(salt, &ikm, b"Content-Encoding: nonce\0", 12);
    // One record: the payload, then the last-record delimiter (0x02), no padding.
    let mut plain = payload.to_vec();
    plain.push(2);
    let cipher = Aes128Gcm::new_from_slice(&cek).expect("16-byte key");
    let nonce = Nonce::try_from(nonce.as_slice()).expect("12-byte nonce");
    let ct = cipher
        .encrypt(&nonce, plain.as_slice())
        .map_err(|_| Error::Internal(anyhow::anyhow!("push encryption failed")))?;
    // Header: salt (16) | record size (4) | key id length (1) | key id (the server's public key).
    let mut body = Vec::with_capacity(21 + as_public.len() + ct.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(&as_public);
    body.extend_from_slice(&ct);
    Ok(body)
}

/// RFC 8292 VAPID JWT for the push service at `audience` (its origin).
pub(crate) fn vapid_jwt(key: &SecretKey, audience: &str, subject: &str, exp: i64) -> String {
    let header = b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64url(
        json!({ "aud": audience, "exp": exp, "sub": subject })
            .to_string()
            .as_bytes(),
    );
    let signing_input = format!("{header}.{claims}");
    let sig: Signature = SigningKey::from(key).sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64url(&sig.to_bytes()))
}

// ------------------------------------------------------------------ storage

fn vapid_key(core: &Core, conn: &Connection) -> Result<Option<SecretKey>> {
    let Some(b64) = get(conn, KEY)? else {
        return Ok(None);
    };
    let enc = STANDARD
        .decode(b64)
        .map_err(|e| Error::Internal(e.into()))?;
    let raw = core.secrets().decrypt(SECRET_CONTEXT, &enc)?;
    Ok(Some(SecretKey::from_slice(&raw).map_err(|_| {
        Error::Internal(anyhow::anyhow!("corrupt VAPID key"))
    })?))
}

struct Sub {
    id: String,
    endpoint: String,
    p256dh: Vec<u8>,
    auth: Vec<u8>,
}

fn http_client() -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")));
        torg_net::configure(b, Access::PublicOnly, 3)
            .build()
            .expect("HTTP client configuration is valid")
    })
}

impl Core {
    /// This server's VAPID key, created on first use.
    async fn vapid(&self) -> Result<SecretKey> {
        let core = self.clone();
        if let Some(k) = self.db().read(move |c| vapid_key(&core, c)).await? {
            return Ok(k);
        }
        let mut seed = [0u8; 32];
        let key = loop {
            rand::fill(&mut seed);
            if let Ok(k) = SecretKey::from_slice(&seed) {
                break k;
            }
        };
        let enc = STANDARD.encode(self.secrets().encrypt(SECRET_CONTEXT, &key.to_bytes())?);
        let core = self.clone();
        // Another request may have created one meanwhile: keep the first.
        self.db()
            .write(move |c| {
                if let Some(k) = vapid_key(&core, c)? {
                    return Ok(k);
                }
                put(c, KEY, Some(&enc))?;
                Ok(key)
            })
            .await
    }

    /// The `applicationServerKey` browsers subscribe with (base64url).
    pub async fn push_public_key(&self) -> Result<String> {
        Ok(b64url(&public_bytes(&self.vapid().await?.public_key())))
    }

    /// Register (or move to this user/session) a browser's subscription.
    pub async fn add_push_subscription(
        &self,
        ctx: &UserCtx,
        sub: NewSubscription,
    ) -> Result<PushSubscription> {
        let url = reqwest::Url::parse(sub.endpoint.trim())
            .map_err(|_| Error::invalid("endpoint must be a URL"))?;
        if url.scheme() != "https" && !cfg!(test) {
            return Err(Error::invalid("push endpoints must be https"));
        }
        if !cfg!(test) {
            torg_net::check_url(&url, Access::PublicOnly)
                .map_err(|e| Error::invalid(e.to_string()))?;
        }
        let p256dh = decode_b64(&sub.keys.p256dh)
            .filter(|k| PublicKey::from_sec1_bytes(k).is_ok())
            .ok_or_else(|| Error::invalid("keys.p256dh is not a P-256 public key"))?;
        let auth = decode_b64(&sub.keys.auth)
            .filter(|a| a.len() == 16)
            .ok_or_else(|| Error::invalid("keys.auth must be 16 bytes"))?;
        let (uid, sid) = (ctx.user_id(), ctx.session_id());
        let endpoint = url.to_string();
        let id = self
            .db()
            .write(move |c| {
                let count: i64 = c.query_row(
                    "SELECT COUNT(*) FROM push_subscriptions WHERE user_id = ?1 AND endpoint != ?2",
                    params![uid.to_string(), endpoint],
                    |r| r.get(0),
                )?;
                if count >= MAX_SUBSCRIPTIONS_PER_USER {
                    return Err(Error::invalid(format!(
                        "at most {MAX_SUBSCRIPTIONS_PER_USER} push subscriptions per user; remove an old one first"
                    )));
                }
                let label: String = match sid {
                    Some(s) => c
                        .query_row("SELECT device_name FROM sessions WHERE id = ?1", [s.to_string()], |r| r.get(0))
                        .unwrap_or_else(|_| "Device".into()),
                    None => "Device".into(),
                };
                let id = Uuid::now_v7();
                c.execute(
                    "INSERT INTO push_subscriptions (id, user_id, session_id, endpoint, p256dh, auth, label, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (endpoint) DO UPDATE SET user_id = ?2, session_id = ?3, p256dh = ?5, auth = ?6,
                         label = ?7, failures = 0",
                    params![id.to_string(), uid.to_string(), sid.map(|s| s.to_string()), endpoint, p256dh, auth, label, now_ms()],
                )?;
                let id: String =
                    c.query_row("SELECT id FROM push_subscriptions WHERE endpoint = ?1", [&endpoint], |r| r.get(0))?;
                Ok(id)
            })
            .await?;
        self.list_push_subscriptions(ctx)
            .await?
            .into_iter()
            .find(|s| s.id.to_string() == id)
            .ok_or(Error::NotFound)
    }

    pub async fn list_push_subscriptions(&self, ctx: &UserCtx) -> Result<Vec<PushSubscription>> {
        let (uid, sid) = (ctx.user_id(), ctx.session_id());
        self.db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id, label, endpoint, session_id, created_at, last_ok_at FROM push_subscriptions
                     WHERE user_id = ?1 ORDER BY created_at",
                )?;
                let rows = st.query_map([uid.to_string()], |r| {
                    let endpoint: String = r.get(2)?;
                    let session: Option<String> = r.get(3)?;
                    let ts = |v: Option<i64>| v.and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok());
                    Ok(PushSubscription {
                        id: uuid_at(r, 0)?,
                        label: r.get(1)?,
                        service: reqwest::Url::parse(&endpoint)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_owned))
                            .unwrap_or_default(),
                        this_device: session.is_some() && session == sid.map(|s| s.to_string()),
                        created_at: ts(r.get(4)?).unwrap_or_default(),
                        last_ok_at: ts(r.get(5)?),
                    })
                })?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub async fn delete_push_subscription(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM push_subscriptions WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid.to_string()],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Send a notification to every device of `user` that subscribed.
    pub async fn push_to_user(&self, user: Uuid, msg: &PushMessage) -> Result<PushReport> {
        let subs: Vec<Sub> = self
            .db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id, endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = ?1",
                )?;
                let rows = st.query_map([user.to_string()], |r| {
                    Ok(Sub {
                        id: r.get(0)?,
                        endpoint: r.get(1)?,
                        p256dh: r.get(2)?,
                        auth: r.get(3)?,
                    })
                })?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        let mut report = PushReport::default();
        if subs.is_empty() {
            return Ok(report);
        }
        let key = self.vapid().await?;
        let mut payload = serde_json::to_vec(msg).map_err(|e| Error::Internal(e.into()))?;
        if payload.len() > MAX_PAYLOAD {
            let short = PushMessage {
                body: msg.body.chars().take(500).collect(),
                ..msg.clone()
            };
            payload = serde_json::to_vec(&short).map_err(|e| Error::Internal(e.into()))?;
        }
        let subject = self.push_subject().await;
        for s in subs {
            match self.deliver(&key, &subject, &s, &payload).await {
                Delivery::Ok => {
                    report.sent += 1;
                    let id = s.id.clone();
                    self.db()
                        .write(move |c| {
                            c.execute(
                                "UPDATE push_subscriptions SET last_ok_at = ?2, failures = 0 WHERE id = ?1",
                                params![id, now_ms()],
                            )?;
                            Ok(())
                        })
                        .await?;
                }
                Delivery::Gone => {
                    report.removed += 1;
                    let id = s.id.clone();
                    self.db()
                        .write(move |c| {
                            c.execute("DELETE FROM push_subscriptions WHERE id = ?1", [id])?;
                            Ok(())
                        })
                        .await?;
                }
                Delivery::Failed(e) => {
                    report.failed += 1;
                    tracing::warn!(error = %e, "push delivery failed");
                    let id = s.id.clone();
                    self.db()
                        .write(move |c| {
                            c.execute(
                                "UPDATE push_subscriptions SET failures = failures + 1 WHERE id = ?1",
                                [&id],
                            )?;
                            c.execute(
                                "DELETE FROM push_subscriptions WHERE id = ?1 AND failures >= ?2",
                                params![id, MAX_FAILURES],
                            )?;
                            Ok(())
                        })
                        .await?;
                }
            }
        }
        Ok(report)
    }

    /// VAPID `sub`: the public URL if it's https, else the remote web app URL
    /// when remote access is enabled (Apple rejects `.invalid`), else a placeholder.
    async fn push_subject(&self) -> String {
        let (public_url, remote_web_app) = self
            .db()
            .read(|c| {
                let public_url = get(c, "server.public_url")?
                    .and_then(|v| serde_json::from_str::<String>(&v).ok());
                let remote_web_app = get(c, "remote.settings")?
                    .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
                    .filter(|v| v["enabled"].as_bool() == Some(true))
                    .map(|v| {
                        v["web_app_url"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(crate::remote::DEFAULT_WEB_APP)
                            .to_owned()
                    });
                Ok((public_url, remote_web_app))
            })
            .await
            .unwrap_or((None, None));
        if let Some(u) = public_url
            && u.starts_with("https://")
        {
            return u;
        }
        if let Some(u) = remote_web_app
            && u.starts_with("https://")
        {
            return u;
        }
        "mailto:admin@t-org.invalid".into()
    }

    async fn deliver(&self, key: &SecretKey, subject: &str, s: &Sub, payload: &[u8]) -> Delivery {
        let Ok(url) = reqwest::Url::parse(&s.endpoint) else {
            return Delivery::Gone;
        };
        let audience = url.origin().ascii_serialization();
        let exp = jiff::Timestamp::now().as_second() + 12 * 3600;
        let jwt = vapid_jwt(key, &audience, subject, exp);
        let mut salt = [0u8; 16];
        rand::fill(&mut salt);
        let mut seed = [0u8; 32];
        let ephemeral = loop {
            rand::fill(&mut seed);
            if let Ok(k) = SecretKey::from_slice(&seed) {
                break k;
            }
        };
        let body = match encrypt(payload, &s.p256dh, &s.auth, &ephemeral, &salt) {
            Ok(b) => b,
            Err(_) => return Delivery::Gone,
        };
        let client = if cfg!(test) {
            test_client()
        } else {
            http_client()
        };
        let resp = client
            .post(url)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", TTL_SECS.to_string())
            .header("Urgency", "high")
            .header(
                "Authorization",
                format!(
                    "vapid t={jwt}, k={}",
                    b64url(&public_bytes(&key.public_key()))
                ),
            )
            .body(body)
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => Delivery::Ok,
            // The subscription expired or was revoked.
            Ok(r) if matches!(r.status().as_u16(), 404 | 410) => {
                let status = r.status();
                let detail: String = r
                    .text()
                    .await
                    .unwrap_or_default()
                    .chars()
                    .take(300)
                    .collect();
                tracing::info!(%status, detail, service = %audience, "push subscription expired; removed");
                Delivery::Gone
            }
            Ok(r) => Delivery::Failed(format!("push service answered {}", r.status())),
            Err(e) => Delivery::Failed(e.to_string()),
        }
    }

    /// Deliver server events as pushes until the task is dropped/aborted.
    pub async fn run_push_sender(self) {
        let mut events = self.subscribe();
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
        loop {
            let ev = match events.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(n, "push sender fell behind; some notifications skipped");
                    continue;
                }
                Err(_) => return,
            };
            let Some(msg) = self.push_message_for(ev.user_id, &ev.event).await else {
                continue;
            };
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                tracing::warn!("push sender busy; skipping notification");
                continue;
            };
            let core = self.clone();
            let user = ev.user_id;
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(e) = core.push_to_user(user, &msg).await {
                    tracing::warn!(error = %e, "push failed");
                }
            });
        }
    }

    pub(crate) async fn push_message_for(
        &self,
        user: Uuid,
        ev: &ServerEvent,
    ) -> Option<PushMessage> {
        match ev {
            ServerEvent::Reminder {
                item_id,
                summary,
                location,
                at,
                occurrence,
                ..
            } => {
                let tz = self
                    .db()
                    .read(move |c| Ok(crate::settings::load(c, user)?.tz()))
                    .await
                    .unwrap_or(jiff::tz::TimeZone::UTC);
                let when = at
                    .to_zoned_datetime(tz)
                    .strftime("%a %-d %b, %-I:%M %p")
                    .to_string();
                let body = match location {
                    Some(l) => format!("{when} · {l}"),
                    None => when,
                };
                Some(PushMessage {
                    title: summary.clone(),
                    body,
                    tag: format!("{item_id}:{occurrence}"),
                    url: "/#/calendar".into(),
                })
            }
            ServerEvent::ApprovalRequired {
                conversation_id,
                call_id,
                title,
            } => Some(PushMessage {
                title: "t-org needs your OK".into(),
                body: title.clone(),
                tag: format!("approval:{call_id}"),
                url: format!("/#/chat/{conversation_id}"),
            }),
            ServerEvent::PairingRequest {
                request_id,
                device_name,
            } => Some(PushMessage {
                title: "Allow a new device?".into(),
                body: format!("{device_name} wants to connect to your t-org"),
                tag: format!("pairing:{request_id}"),
                url: "/#/settings/devices".into(),
            }),
            ServerEvent::Changed { .. } => None,
        }
    }
}

enum Delivery {
    Ok,
    Gone,
    Failed(String),
}

/// Tests deliver to a local fake push service.
fn test_client() -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

#[cfg(test)]
mod tests;
