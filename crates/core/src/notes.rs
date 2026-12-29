//! Personal notes. (Semantic search arrives with embeddings in M6; for now
//! search is a case-insensitive substring match.)

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{ms_to_dt, now_ms, uuid_at};
use crate::reminders::ServerEvent;
use crate::{Core, Error, Result};

const MAX_TITLE: usize = 200;
const MAX_BODY: usize = 100_000;

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub pinned: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NoteInput {
    pub title: Option<String>,
    pub body: Option<String>,
    /// Text appended to the body on a new line (update only).
    pub append: Option<String>,
    pub pinned: Option<bool>,
}

const COLS: &str = "id, title, body, pinned, created_at, updated_at";

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: uuid_at(r, 0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        pinned: r.get(3)?,
        created_at: ms_to_dt(r.get(4)?),
        updated_at: ms_to_dt(r.get(5)?),
    })
}

fn get_owned(c: &Connection, user: Uuid, id: Uuid) -> Result<Note> {
    c.query_row(
        &format!("SELECT {COLS} FROM notes WHERE id = ?1 AND user_id = ?2"),
        params![id.to_string(), user.to_string()],
        from_row,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn check(title: &str, body: &str) -> Result<()> {
    if title.chars().count() > MAX_TITLE {
        return Err(Error::invalid(format!(
            "title must be at most {MAX_TITLE} characters"
        )));
    }
    if body.chars().count() > MAX_BODY {
        return Err(Error::invalid(format!(
            "note body must be at most {MAX_BODY} characters"
        )));
    }
    if title.trim().is_empty() && body.trim().is_empty() {
        return Err(Error::invalid("a note needs a title or a body"));
    }
    Ok(())
}

/// Escape LIKE wildcards so user text matches literally.
fn like_pattern(q: &str) -> String {
    let mut p = String::from("%");
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            p.push('\\');
        }
        p.push(c);
    }
    p.push('%');
    p
}

impl Core {
    /// Notes, pinned first then most recently updated. `query` filters by
    /// substring in the title or body.
    pub async fn list_notes(
        &self,
        ctx: &UserCtx,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Note>> {
        let uid = ctx.user_id().to_string();
        let pattern = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(like_pattern);
        let limit = limit.clamp(1, 500) as i64;
        self.db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLS} FROM notes WHERE user_id = ?1
                       AND (?2 IS NULL OR title LIKE ?2 ESCAPE '\\' OR body LIKE ?2 ESCAPE '\\')
                     ORDER BY pinned DESC, updated_at DESC LIMIT ?3"
                ))?;
                let rows = stmt.query_map(params![uid, pattern, limit], from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn get_note(&self, ctx: &UserCtx, id: Uuid) -> Result<Note> {
        let uid = ctx.user_id();
        self.db().read(move |c| get_owned(c, uid, id)).await
    }

    pub async fn create_note(&self, ctx: &UserCtx, input: NoteInput) -> Result<Note> {
        let title = input.title.unwrap_or_default().trim().to_owned();
        let body = input.body.unwrap_or_default();
        check(&title, &body)?;
        let pinned = input.pinned.unwrap_or(false);
        let uid = ctx.user_id();
        let note = self
            .db()
            .write(move |c| {
                let id = Uuid::now_v7();
                let now = now_ms();
                c.execute(
                    "INSERT INTO notes (id, user_id, title, body, pinned, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![id.to_string(), uid.to_string(), title, body, pinned, now],
                )?;
                get_owned(c, uid, id)
            })
            .await?;
        self.publish(ctx.user_id(), ServerEvent::Changed { what: "notes" });
        Ok(note)
    }

    pub async fn update_note(&self, ctx: &UserCtx, id: Uuid, input: NoteInput) -> Result<Note> {
        let uid = ctx.user_id();
        let note = self
            .db()
            .write(move |c| {
                let mut n = get_owned(c, uid, id)?;
                if let Some(t) = input.title {
                    n.title = t.trim().to_owned();
                }
                if let Some(b) = input.body {
                    n.body = b;
                }
                if let Some(a) = input.append.filter(|a| !a.is_empty()) {
                    if !n.body.is_empty() && !n.body.ends_with('\n') {
                        n.body.push('\n');
                    }
                    n.body.push_str(&a);
                }
                if let Some(p) = input.pinned {
                    n.pinned = p;
                }
                check(&n.title, &n.body)?;
                c.execute(
                    "UPDATE notes SET title = ?2, body = ?3, pinned = ?4, updated_at = ?5 WHERE id = ?1",
                    params![id.to_string(), n.title, n.body, n.pinned, now_ms()],
                )?;
                get_owned(c, uid, id)
            })
            .await?;
        self.publish(ctx.user_id(), ServerEvent::Changed { what: "notes" });
        Ok(note)
    }

    pub async fn delete_note(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM notes WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid],
                )?)
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.publish(ctx.user_id(), ServerEvent::Changed { what: "notes" });
        Ok(())
    }
}
