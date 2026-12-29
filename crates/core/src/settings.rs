//! Per-user chat settings.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{now_ms, opt_uuid_at};
use crate::profiles::get_usable;
use crate::{Core, Error, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSettings {
    /// Default provider profile; falls back to the first shared profile with a default model.
    #[serde(default)]
    pub provider_id: Option<Uuid>,
    /// Model id; falls back to the provider's default model.
    #[serde(default)]
    pub model: Option<String>,
    /// e.g. "low", "medium", "high" (sent only when set).
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Extra instructions appended to the built-in system prompt.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// IANA timezone, e.g. "America/Los_Angeles". Defaults to the server's zone.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Bring relevant notes, calendar items and past chats into each reply
    /// automatically (needs an embedding model). On by default.
    #[serde(default = "yes")]
    pub recall: bool,
}

fn yes() -> bool {
    true
}

impl Default for ChatSettings {
    fn default() -> Self {
        Self {
            provider_id: None,
            model: None,
            reasoning_effort: None,
            system_prompt: None,
            timezone: None,
            recall: true,
        }
    }
}

impl ChatSettings {
    /// IANA name of the user's zone (falls back to the server's zone, then UTC).
    pub fn tz_name(&self) -> String {
        self.timezone
            .clone()
            .filter(|n| jiff::tz::TimeZone::get(n).is_ok())
            .or_else(|| jiff::tz::TimeZone::system().iana_name().map(str::to_owned))
            .unwrap_or_else(|| "UTC".into())
    }

    pub fn tz(&self) -> jiff::tz::TimeZone {
        self.timezone
            .as_deref()
            .and_then(|n| jiff::tz::TimeZone::get(n).ok())
            .unwrap_or_else(jiff::tz::TimeZone::system)
    }
}

pub(crate) fn load(conn: &Connection, user_id: Uuid) -> Result<ChatSettings> {
    Ok(conn
        .query_row(
            "SELECT chat_provider_id, chat_model, reasoning_effort, system_prompt, timezone, recall
             FROM user_settings WHERE user_id = ?1",
            [user_id.to_string()],
            |r| {
                Ok(ChatSettings {
                    provider_id: opt_uuid_at(r, 0)?,
                    model: r.get(1)?,
                    reasoning_effort: r.get(2)?,
                    system_prompt: r.get(3)?,
                    timezone: r.get(4)?,
                    recall: r.get(5)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn validate(mut s: ChatSettings) -> Result<ChatSettings> {
    s.model = non_empty(s.model);
    s.reasoning_effort = non_empty(s.reasoning_effort);
    s.system_prompt = non_empty(s.system_prompt);
    s.timezone = non_empty(s.timezone);
    if s.model.as_ref().is_some_and(|m| m.len() > 200) {
        return Err(Error::invalid("model name is too long"));
    }
    if let Some(e) = &s.reasoning_effort
        && (e.len() > 16 || !e.chars().all(|c| c.is_ascii_lowercase()))
    {
        return Err(Error::invalid(
            "reasoning_effort must be a short lowercase word, e.g. \"low\"",
        ));
    }
    if s.system_prompt
        .as_ref()
        .is_some_and(|p| p.chars().count() > 8000)
    {
        return Err(Error::invalid(
            "system prompt must be at most 8000 characters",
        ));
    }
    if let Some(tz) = &s.timezone
        && jiff::tz::TimeZone::get(tz).is_err()
    {
        return Err(Error::invalid(format!("unknown timezone {tz:?}")));
    }
    Ok(s)
}

impl Core {
    pub async fn get_chat_settings(&self, ctx: &UserCtx) -> Result<ChatSettings> {
        let uid = ctx.user_id();
        self.db().read(move |c| load(c, uid)).await
    }

    /// Replace the user's chat settings.
    pub async fn set_chat_settings(&self, ctx: &UserCtx, s: ChatSettings) -> Result<ChatSettings> {
        let s = validate(s)?;
        let ctx2 = ctx.clone();
        let uid = ctx.user_id();
        self.db()
            .write(move |c| {
                if let Some(pid) = s.provider_id {
                    get_usable(c, &ctx2, pid).map_err(|e| match e {
                        Error::NotFound => Error::invalid("unknown provider_id"),
                        e => e,
                    })?;
                }
                c.execute(
                    "INSERT INTO user_settings (user_id, chat_provider_id, chat_model, reasoning_effort, system_prompt, timezone, updated_at, recall)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (user_id) DO UPDATE SET chat_provider_id = ?2, chat_model = ?3,
                         reasoning_effort = ?4, system_prompt = ?5, timezone = ?6, updated_at = ?7, recall = ?8",
                    params![
                        uid.to_string(),
                        s.provider_id.map(|p| p.to_string()),
                        s.model,
                        s.reasoning_effort,
                        s.system_prompt,
                        s.timezone,
                        now_ms(),
                        s.recall
                    ],
                )?;
                load(c, uid)
            })
            .await
    }
}
