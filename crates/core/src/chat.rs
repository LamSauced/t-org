//! Conversations and their stored messages.

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Deserializer, Serialize};
use torg_providers::{Role, ToolCall};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{ms_to_dt, now_ms, opt_uuid_at, uuid_at};
use crate::profiles::get_usable;
use crate::{Core, Error, Result};

pub const DEFAULT_TITLE: &str = "New chat";

#[derive(Debug, Clone, Serialize)]
pub struct Conversation {
    pub id: Uuid,
    pub title: String,
    /// Per-conversation override of the user's default provider/model.
    pub provider_id: Option<Uuid>,
    pub model: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub id: Uuid,
    pub role: Role,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Model, token usage, finish reason, error, ...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewConversation {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub provider_id: Option<Uuid>,
    #[serde(default)]
    pub model: Option<String>,
}

/// `None` = leave unchanged; `Some(None)` (JSON `null`) = clear.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConversationPatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub provider_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "double_option")]
    pub model: Option<Option<String>>,
}

fn double_option<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// A message to store.
pub(crate) struct NewMessage {
    pub role: Role,
    pub content: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub meta: Option<serde_json::Value>,
}

impl NewMessage {
    pub fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            meta: None,
        }
    }
}

const CONV_COLS: &str = "id, title, provider_id, model, created_at, updated_at";
const MSG_COLS: &str =
    "id, role, content, reasoning, tool_calls, tool_call_id, tool_name, meta, created_at";

fn conv_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        id: uuid_at(r, 0)?,
        title: r.get(1)?,
        provider_id: opt_uuid_at(r, 2)?,
        model: r.get(3)?,
        created_at: ms_to_dt(r.get(4)?),
        updated_at: ms_to_dt(r.get(5)?),
    })
}

fn json_col<T: serde::de::DeserializeOwned>(
    r: &rusqlite::Row<'_>,
    idx: usize,
) -> rusqlite::Result<Option<T>> {
    let s: Option<String> = r.get(idx)?;
    s.map(|s| {
        serde_json::from_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
        })
    })
    .transpose()
}

fn parse_role(s: &str) -> rusqlite::Result<Role> {
    match s {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "tool" => Ok(Role::Tool),
        "system" => Ok(Role::System),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Text,
            format!("unknown message role {other:?}").into(),
        )),
    }
}

fn msg_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatMessage> {
    Ok(ChatMessage {
        id: uuid_at(r, 0)?,
        role: parse_role(&r.get::<_, String>(1)?)?,
        content: r.get(2)?,
        reasoning: r.get(3)?,
        tool_calls: json_col(r, 4)?.unwrap_or_default(),
        tool_call_id: r.get(5)?,
        tool_name: r.get(6)?,
        meta: json_col(r, 7)?,
        created_at: ms_to_dt(r.get(8)?),
    })
}

/// Load a conversation only if it belongs to `user_id`.
pub(crate) fn get_owned(conn: &Connection, user_id: Uuid, id: Uuid) -> Result<Conversation> {
    conn.query_row(
        &format!("SELECT {CONV_COLS} FROM conversations WHERE id = ?1 AND user_id = ?2"),
        params![id.to_string(), user_id.to_string()],
        conv_from_row,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// All messages of a conversation in order. Caller must have checked ownership.
pub(crate) fn load_messages(conn: &Connection, conversation_id: Uuid) -> Result<Vec<ChatMessage>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {MSG_COLS} FROM messages WHERE conversation_id = ?1 ORDER BY rowid"
    ))?;
    let rows = stmt.query_map([conversation_id.to_string()], msg_from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn insert_message(
    conn: &Connection,
    conversation_id: Uuid,
    m: NewMessage,
) -> Result<ChatMessage> {
    let id = Uuid::now_v7();
    let now = now_ms();
    let tool_calls = if m.tool_calls.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&m.tool_calls).map_err(|e| Error::Internal(e.into()))?)
    };
    let meta = m.meta.as_ref().map(serde_json::Value::to_string);
    conn.execute(
        "INSERT INTO messages (id, conversation_id, role, content, reasoning, tool_calls, tool_call_id, tool_name, meta, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id.to_string(),
            conversation_id.to_string(),
            m.role.as_str(),
            m.content,
            m.reasoning,
            tool_calls,
            m.tool_call_id,
            m.tool_name,
            meta,
            now
        ],
    )?;
    conn.execute(
        "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
        params![conversation_id.to_string(), now],
    )?;
    Ok(conn.query_row(
        &format!("SELECT {MSG_COLS} FROM messages WHERE id = ?1"),
        [id.to_string()],
        msg_from_row,
    )?)
}

pub(crate) fn clean_title(t: &str) -> String {
    let first_line = t
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(DEFAULT_TITLE);
    let mut title: String = first_line.chars().take(80).collect();
    if first_line.chars().count() > 80 {
        title.push('…');
    }
    title
}

impl Core {
    pub async fn list_conversations(&self, ctx: &UserCtx) -> Result<Vec<Conversation>> {
        let uid = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {CONV_COLS} FROM conversations WHERE user_id = ?1 ORDER BY updated_at DESC"
                ))?;
                let rows = stmt.query_map([uid], conv_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn create_conversation(
        &self,
        ctx: &UserCtx,
        new: NewConversation,
    ) -> Result<Conversation> {
        let ctx2 = ctx.clone();
        let title = new
            .title
            .as_deref()
            .map(clean_title)
            .unwrap_or_else(|| DEFAULT_TITLE.into());
        let model = new
            .model
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty());
        self.db()
            .write(move |c| {
                if let Some(pid) = new.provider_id {
                    get_usable(c, &ctx2, pid).map_err(|_| Error::invalid("unknown provider_id"))?;
                }
                let id = Uuid::now_v7();
                let now = now_ms();
                c.execute(
                    "INSERT INTO conversations (id, user_id, title, provider_id, model, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![
                        id.to_string(),
                        ctx2.user_id().to_string(),
                        title,
                        new.provider_id.map(|p| p.to_string()),
                        model,
                        now
                    ],
                )?;
                get_owned(c, ctx2.user_id(), id)
            })
            .await
    }

    pub async fn get_conversation(
        &self,
        ctx: &UserCtx,
        id: Uuid,
    ) -> Result<(Conversation, Vec<ChatMessage>)> {
        let uid = ctx.user_id();
        self.db()
            .read(move |c| {
                let conv = get_owned(c, uid, id)?;
                let msgs = load_messages(c, id)?;
                Ok((conv, msgs))
            })
            .await
    }

    pub async fn update_conversation(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        patch: ConversationPatch,
    ) -> Result<Conversation> {
        let ctx2 = ctx.clone();
        self.db()
            .write(move |c| {
                let uid = ctx2.user_id();
                get_owned(c, uid, id)?;
                let tx = c.transaction()?;
                if let Some(t) = patch.title {
                    tx.execute(
                        "UPDATE conversations SET title = ?2 WHERE id = ?1",
                        params![id.to_string(), clean_title(&t)],
                    )?;
                }
                if let Some(p) = patch.provider_id {
                    if let Some(pid) = p {
                        get_usable(&tx, &ctx2, pid)
                            .map_err(|_| Error::invalid("unknown provider_id"))?;
                    }
                    tx.execute(
                        "UPDATE conversations SET provider_id = ?2 WHERE id = ?1",
                        params![id.to_string(), p.map(|p| p.to_string())],
                    )?;
                }
                if let Some(m) = patch.model {
                    let m = m.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
                    tx.execute(
                        "UPDATE conversations SET model = ?2 WHERE id = ?1",
                        params![id.to_string(), m],
                    )?;
                }
                let conv = get_owned(&tx, uid, id)?;
                tx.commit()?;
                Ok(conv)
            })
            .await
    }

    pub async fn delete_conversation(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM conversations WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid],
                )?)
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.memory_wake();
        self.abort_turn(id);
        Ok(())
    }
}
