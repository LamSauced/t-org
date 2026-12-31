//! Telegram bot bridge: chat with the assistant, approve tool calls with
//! inline buttons, and receive calendar/task reminders from Telegram.
//!
//! Uses outbound HTTPS long polling (`getUpdates`), so it works behind NAT and
//! strict firewalls without opening ports or configuring webhooks.

mod bridge;

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth::{AdminCtx, Role, UserCtx};
use crate::db::{ms_to_dt, now_ms, opt_uuid_at, uuid_at};
use crate::server_settings::{get, put};
use crate::{Core, Error, Result};

const KEY_SETTINGS: &str = "telegram.settings";
const TOKEN_CONTEXT: &str = "settings:telegram:bot_token";
const LINK_CODE_TTL: Duration = Duration::from_secs(10 * 60);
pub(crate) const DEFAULT_API_BASE: &str = "https://api.telegram.org";

// ------------------------------------------------------------------ state

#[derive(Debug, Clone, Default, Serialize)]
pub struct TelegramStatus {
    pub connected: bool,
    pub bot_username: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct TelegramState {
    changed: std::sync::OnceLock<watch::Sender<u64>>,
    status: std::sync::Mutex<TelegramStatus>,
}

impl TelegramState {
    fn changed(&self) -> &watch::Sender<u64> {
        self.changed.get_or_init(|| watch::channel(0).0)
    }
}

// ------------------------------------------------------------------ DTOs

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredSettings {
    #[serde(default)]
    enabled: bool,
    bot_token_enc: Option<String>,
    bot_username: Option<String>,
}

/// Admin view of the Telegram bot settings (the bot token itself is never returned).
#[derive(Debug, Clone, Serialize)]
pub struct TelegramSettings {
    pub enabled: bool,
    pub has_bot_token: bool,
    pub bot_username: Option<String>,
    pub status: TelegramStatus,
}

/// Partial update; `bot_token: Some("")` clears the stored token and disables the bot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TelegramSettingsInput {
    pub enabled: Option<bool>,
    pub bot_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelegramLinkInfo {
    pub chat_id: i64,
    pub username: Option<String>,
    pub label: String,
    pub active_conversation_id: Option<Uuid>,
    pub notify_reminders: bool,
    pub created_at: Timestamp,
    pub last_seen_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelegramUserStatus {
    pub enabled: bool,
    pub bot_username: Option<String>,
    pub link: Option<TelegramLinkInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelegramLinkCode {
    pub code: String,
    pub deep_link: Option<String>,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TelegramLinkPatch {
    pub notify_reminders: Option<bool>,
}

// ------------------------------------------------------------------ helpers

fn load_settings(conn: &Connection) -> Result<StoredSettings> {
    Ok(match get(conn, KEY_SETTINGS)? {
        Some(v) => serde_json::from_str(&v).map_err(|e| Error::Internal(e.into()))?,
        None => StoredSettings::default(),
    })
}

fn validate_bot_token(token: &str) -> Result<String> {
    let t = token.trim();
    let Some((id, secret)) = t.split_once(':') else {
        return Err(Error::invalid(
            "Telegram bot token must look like 123456:ABC-DEF…",
        ));
    };
    if t.len() > 256
        || t.chars().any(char::is_whitespace)
        || id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || secret.is_empty()
    {
        return Err(Error::invalid(
            "Telegram bot token must look like 123456:ABC-DEF…",
        ));
    }
    Ok(t.to_owned())
}

fn code_hash(code: &str) -> String {
    let digest = Sha256::digest(code.trim().as_bytes());
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn link_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TelegramLinkInfo> {
    Ok(TelegramLinkInfo {
        chat_id: r.get(0)?,
        username: r.get(1)?,
        label: r.get(2)?,
        active_conversation_id: opt_uuid_at(r, 3)?,
        notify_reminders: r.get::<_, i64>(4)? != 0,
        created_at: ms_to_dt(r.get(5)?),
        last_seen_at: r.get::<_, Option<i64>>(6)?.map(ms_to_dt),
    })
}

// ------------------------------------------------------------------ Core API

impl Core {
    pub(crate) fn telegram_changes(&self) -> watch::Receiver<u64> {
        self.inner.telegram.changed().subscribe()
    }

    pub(crate) fn update_telegram_status(&self, f: impl FnOnce(&mut TelegramStatus)) {
        f(&mut self
            .inner
            .telegram
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner()));
    }

    pub fn telegram_status(&self) -> TelegramStatus {
        self.inner
            .telegram
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn telegram_settings(&self, _ctx: &AdminCtx) -> Result<TelegramSettings> {
        let s = self.db().read(load_settings).await?;
        let status = self.telegram_status();
        let bot_username = status.bot_username.clone().or(s.bot_username);
        Ok(TelegramSettings {
            enabled: s.enabled,
            has_bot_token: s.bot_token_enc.is_some(),
            bot_username,
            status,
        })
    }

    pub async fn set_telegram_settings(
        &self,
        _ctx: &AdminCtx,
        input: TelegramSettingsInput,
    ) -> Result<TelegramSettings> {
        let new_token = match input.bot_token {
            Some(raw) if raw.trim().is_empty() => Some(None),
            Some(raw) => {
                let valid = validate_bot_token(&raw)?;
                let enc = self.secrets().encrypt_str(TOKEN_CONTEXT, &valid)?;
                Some(Some(STANDARD.encode(enc)))
            }
            None => None,
        };
        let enabled_opt = input.enabled;
        self.db()
            .write(move |c| {
                let mut s = load_settings(c)?;
                if let Some(tok) = new_token {
                    let cleared = tok.is_none();
                    s.bot_token_enc = tok;
                    s.bot_username = None;
                    if cleared && enabled_opt != Some(true) {
                        s.enabled = false;
                    }
                }
                if let Some(en) = enabled_opt {
                    s.enabled = en;
                }
                if s.enabled && s.bot_token_enc.is_none() {
                    return Err(Error::invalid("set a bot token before enabling Telegram"));
                }
                let json = serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?;
                put(c, KEY_SETTINGS, Some(&json))?;
                Ok(())
            })
            .await?;
        self.update_telegram_status(|st| {
            st.connected = false;
            st.last_error = None;
            st.bot_username = None;
        });
        self.inner.telegram.changed().send_modify(|v| *v += 1);
        self.telegram_settings(_ctx).await
    }

    pub async fn telegram_user_status(&self, ctx: &UserCtx) -> Result<TelegramUserStatus> {
        let uid = ctx.user_id();
        let (settings, link) = self
            .db()
            .read(move |c| {
                let settings = load_settings(c)?;
                let link = c
                    .query_row(
                        "SELECT chat_id, telegram_username, telegram_label, active_conversation_id,
                                notify_reminders, created_at, last_seen_at
                         FROM telegram_links WHERE user_id = ?1",
                        [uid.to_string()],
                        link_from_row,
                    )
                    .optional()?;
                Ok((settings, link))
            })
            .await?;
        let bot_username = self
            .telegram_status()
            .bot_username
            .or(settings.bot_username);
        Ok(TelegramUserStatus {
            enabled: settings.enabled,
            bot_username,
            link,
        })
    }

    pub async fn create_telegram_link_code(&self, ctx: &UserCtx) -> Result<TelegramLinkCode> {
        let uid = ctx.user_id();
        let mut raw = [0u8; 16];
        rand::fill(&mut raw);
        let code = URL_SAFE_NO_PAD.encode(raw);
        let hash = code_hash(&code);
        let now = now_ms();
        let expires_ms = now + LINK_CODE_TTL.as_millis() as i64;
        let stored_username = self
            .db()
            .write(move |c| {
                let s = load_settings(c)?;
                if !s.enabled {
                    return Err(Error::invalid("Telegram is not enabled on this server"));
                }
                c.execute(
                    "DELETE FROM telegram_link_codes WHERE user_id = ?1",
                    [uid.to_string()],
                )?;
                let id = Uuid::now_v7();
                c.execute(
                    "INSERT INTO telegram_link_codes (id, user_id, code_hash, created_at, expires_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.to_string(), uid.to_string(), hash, now, expires_ms],
                )?;
                Ok(s.bot_username)
            })
            .await?;
        let bot_username = self.telegram_status().bot_username.or(stored_username);
        let deep_link = bot_username.map(|u| format!("https://t.me/{u}?start={code}"));
        Ok(TelegramLinkCode {
            code,
            deep_link,
            expires_at: ms_to_dt(expires_ms),
        })
    }

    pub async fn update_telegram_link(
        &self,
        ctx: &UserCtx,
        patch: TelegramLinkPatch,
    ) -> Result<TelegramLinkInfo> {
        let uid = ctx.user_id();
        self.db()
            .write(move |c| {
                if let Some(nr) = patch.notify_reminders {
                    let n = c.execute(
                        "UPDATE telegram_links SET notify_reminders = ?2 WHERE user_id = ?1",
                        params![uid.to_string(), i64::from(nr)],
                    )?;
                    if n == 0 {
                        return Err(Error::NotFound);
                    }
                }
                c.query_row(
                    "SELECT chat_id, telegram_username, telegram_label, active_conversation_id,
                            notify_reminders, created_at, last_seen_at
                     FROM telegram_links WHERE user_id = ?1",
                    [uid.to_string()],
                    link_from_row,
                )
                .optional()?
                .ok_or(Error::NotFound)
            })
            .await
    }

    pub async fn unlink_telegram(&self, ctx: &UserCtx) -> Result<()> {
        let uid = ctx.user_id();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM telegram_links WHERE user_id = ?1",
                    [uid.to_string()],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    // -------------------------------------------------------------- bridge helpers

    pub(crate) async fn telegram_bot_token(&self) -> Result<Option<String>> {
        let s = self.db().read(load_settings).await?;
        if !s.enabled {
            return Ok(None);
        }
        let Some(b64) = s.bot_token_enc else {
            return Ok(None);
        };
        let enc = STANDARD
            .decode(b64)
            .map_err(|e| Error::Internal(e.into()))?;
        Ok(Some(
            self.secrets().decrypt_str(TOKEN_CONTEXT, &enc)?.to_string(),
        ))
    }

    pub(crate) async fn telegram_set_bot_username(&self, username: Option<String>) -> Result<()> {
        self.db()
            .write(move |c| {
                let mut s = load_settings(c)?;
                if s.bot_username != username {
                    s.bot_username = username;
                    let json = serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?;
                    put(c, KEY_SETTINGS, Some(&json))?;
                }
                Ok(())
            })
            .await
    }

    pub(crate) async fn telegram_resolve_chat(
        &self,
        chat_id: i64,
    ) -> Result<Option<(UserCtx, Option<Uuid>, bool)>> {
        let now = now_ms();
        self.db()
            .write(move |c| {
                let row = c
                    .query_row(
                        "SELECT u.id, u.username, u.role, l.active_conversation_id, l.notify_reminders
                         FROM telegram_links l
                         JOIN users u ON u.id = l.user_id
                         WHERE l.chat_id = ?1 AND u.disabled = 0",
                        [chat_id],
                        |r| {
                            Ok((
                                uuid_at(r, 0)?,
                                r.get::<_, String>(1)?,
                                Role::parse(&r.get::<_, String>(2)?)?,
                                opt_uuid_at(r, 3)?,
                                r.get::<_, i64>(4)? != 0,
                            ))
                        },
                    )
                    .optional()?;
                let Some((uid, username, role, active_conv, notify)) = row else {
                    return Ok(None);
                };
                c.execute(
                    "UPDATE telegram_links SET last_seen_at = ?2 WHERE chat_id = ?1",
                    params![chat_id, now],
                )?;
                Ok(Some((UserCtx::new(uid, username, role, None), active_conv, notify)))
            })
            .await
    }

    pub(crate) async fn telegram_set_active_conversation(
        &self,
        user_id: Uuid,
        conv_id: Option<Uuid>,
    ) -> Result<()> {
        self.db()
            .write(move |c| {
                c.execute(
                    "UPDATE telegram_links SET active_conversation_id = ?2 WHERE user_id = ?1",
                    params![user_id.to_string(), conv_id.map(|id| id.to_string())],
                )?;
                Ok(())
            })
            .await
    }

    pub(crate) async fn telegram_redeem_link_code(
        &self,
        code: &str,
        chat_id: i64,
        username: Option<&str>,
        label: &str,
    ) -> Result<String> {
        let hash = code_hash(code);
        let username = username.map(str::to_owned);
        let label = {
            let trimmed: String = label
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(80)
                .collect();
            if trimmed.is_empty() {
                "Telegram".to_owned()
            } else {
                trimmed
            }
        };
        let now = now_ms();
        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                let row = tx
                    .query_row(
                        "SELECT lc.id, lc.user_id, u.display_name
                         FROM telegram_link_codes lc
                         JOIN users u ON u.id = lc.user_id
                         WHERE lc.code_hash = ?1 AND lc.used_at IS NULL
                           AND lc.expires_at > ?2 AND u.disabled = 0",
                        params![hash, now],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                    )
                    .optional()?
                    .ok_or_else(|| Error::invalid("that link code is invalid or expired"))?;
                let (code_id, user_id, display_name) = row;
                let existing_owner: Option<String> = tx
                    .query_row(
                        "SELECT user_id FROM telegram_links WHERE chat_id = ?1",
                        [chat_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(owner) = existing_owner
                    && owner != user_id
                {
                    return Err(Error::conflict(
                        "this Telegram chat is already linked to another t-org account",
                    ));
                }
                tx.execute(
                    "UPDATE telegram_link_codes SET used_at = ?2 WHERE id = ?1",
                    params![code_id, now],
                )?;
                tx.execute(
                    "INSERT INTO telegram_links
                         (user_id, chat_id, telegram_username, telegram_label, notify_reminders, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)
                     ON CONFLICT (user_id) DO UPDATE SET
                         chat_id = excluded.chat_id,
                         telegram_username = excluded.telegram_username,
                         telegram_label = excluded.telegram_label,
                         last_seen_at = excluded.last_seen_at",
                    params![user_id, chat_id, username, label, now],
                )?;
                tx.commit()?;
                Ok(display_name)
            })
            .await
    }

    pub(crate) async fn telegram_chat_for_reminders(&self, user_id: Uuid) -> Result<Option<i64>> {
        self.db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT l.chat_id
                     FROM telegram_links l
                     JOIN users u ON u.id = l.user_id
                     WHERE l.user_id = ?1 AND l.notify_reminders = 1 AND u.disabled = 0",
                    [user_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .await
    }

    pub(crate) async fn format_reminder_for_telegram(
        &self,
        user_id: Uuid,
        summary: &str,
        location: Option<&str>,
        at: Timestamp,
    ) -> String {
        let tz = self
            .db()
            .read(move |c| Ok(crate::settings::load(c, user_id)?.tz()))
            .await
            .unwrap_or(jiff::tz::TimeZone::UTC);
        let when = at
            .to_zoned_datetime(tz)
            .strftime("%a %-d %b, %-I:%M %p")
            .to_string();
        match location {
            Some(l) if !l.is_empty() => format!("⏰ {summary}\n{when} · {l}"),
            _ => format!("⏰ {summary}\n{when}"),
        }
    }
}
