//! Keeping the index in step with notes, calendar items and messages (files:
//! see `files.rs`), and
//! embedding what's new.

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{Connection, Transaction, params};
use torg_calendar::ItemData;

use super::vec_to_blob;
use crate::Core;
use crate::Result;

/// Target chunk size in characters (a few paragraphs; well inside small models' context).
const CHUNK_CHARS: usize = 1000;
/// Long chat messages: only the first few chunks are indexed.
const MAX_MESSAGE_CHUNKS: usize = 4;
/// Very short messages ("ok", "thanks") carry nothing worth recalling.
const MIN_MESSAGE_CHARS: usize = 12;
/// Chunks embedded per indexer pass before checking for new work.
const EMBED_PER_PASS: usize = 256;
const IDLE: Duration = Duration::from_secs(60);
const AFTER_ERROR: Duration = Duration::from_secs(120);

pub(crate) struct Chunk {
    pub title: String,
    pub text: String,
}

/// Split text into chunks of about [`CHUNK_CHARS`], preferring paragraph,
/// then line, then sentence boundaries. Each chunk starts with `header`.
pub(super) fn chunk_text(header: &str, body: &str) -> Vec<String> {
    let budget = CHUNK_CHARS
        .saturating_sub(header.chars().count() + 1)
        .max(200);
    let mut pieces: Vec<String> = Vec::new();
    for para in body.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        split_into(para, budget, &mut pieces);
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for p in pieces {
        if !cur.is_empty() && cur.chars().count() + p.chars().count() + 2 > budget {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push_str("\n\n");
        }
        cur.push_str(&p);
    }
    if !cur.is_empty() || chunks.is_empty() {
        chunks.push(cur);
    }
    chunks
        .into_iter()
        .map(|c| {
            if c.is_empty() {
                header.to_owned()
            } else {
                format!("{header}\n{c}")
            }
        })
        .collect()
}

/// Break one paragraph into pieces no longer than `max` characters.
fn split_into(text: &str, max: usize, out: &mut Vec<String>) {
    if text.chars().count() <= max {
        out.push(text.to_owned());
        return;
    }
    // Lines, then sentences, then hard cuts.
    for sep in ["\n", ". "] {
        let parts: Vec<&str> = text.split(sep).collect();
        if parts.len() > 1 {
            let mut cur = String::new();
            for (i, part) in parts.iter().enumerate() {
                let piece = if i + 1 < parts.len() && sep == ". " {
                    format!("{part}.")
                } else {
                    (*part).to_owned()
                };
                if !cur.is_empty() && cur.chars().count() + piece.chars().count() + 1 > max {
                    split_into(cur.trim(), max, out);
                    cur.clear();
                }
                if !cur.is_empty() {
                    cur.push(if sep == "\n" { '\n' } else { ' ' });
                }
                cur.push_str(&piece);
            }
            if !cur.trim().is_empty() {
                split_into(cur.trim(), max, out);
            }
            return;
        }
    }
    let chars: Vec<char> = text.chars().collect();
    for c in chars.chunks(max) {
        out.push(c.iter().collect());
    }
}

fn note_chunks(title: &str, body: &str) -> Vec<Chunk> {
    let title = if title.trim().is_empty() {
        "Untitled"
    } else {
        title.trim()
    };
    let label = format!("Note \"{title}\"");
    chunk_text(&format!("Note: {title}"), body)
        .into_iter()
        .map(|text| Chunk {
            title: label.clone(),
            text,
        })
        .collect()
}

fn item_chunks(kind: &str, d: &ItemData, done: bool) -> Vec<Chunk> {
    let noun = if kind == "task" { "Task" } else { "Event" };
    let mut header = format!("{noun}: {}", d.summary.trim());
    if let Some(s) = &d.start {
        header.push_str(&format!("\nWhen: {s}"));
        if let Some(e) = &d.end {
            header.push_str(&format!(" until {e}"));
        }
    }
    if let Some(due) = &d.due {
        header.push_str(&format!("\nDue: {due}"));
    }
    if let Some(r) = &d.rrule {
        header.push_str(&format!("\nRepeats: {r}"));
    }
    if let Some(l) = d.location.as_deref().filter(|l| !l.trim().is_empty()) {
        header.push_str(&format!("\nWhere: {}", l.trim()));
    }
    if kind == "task" && done {
        header.push_str("\nStatus: done");
    }
    let label = format!("{noun} \"{}\"", d.summary.trim());
    chunk_text(&header, d.description.as_deref().unwrap_or(""))
        .into_iter()
        .map(|text| Chunk {
            title: label.clone(),
            text,
        })
        .collect()
}

fn message_chunks(conversation: &str, role: &str, date: &str, content: &str) -> Vec<Chunk> {
    let who = if role == "user" { "User" } else { "Assistant" };
    let label = format!("Chat \"{conversation}\"");
    chunk_text(
        &format!("Chat \"{conversation}\", {who} ({date}):"),
        content,
    )
    .into_iter()
    .take(MAX_MESSAGE_CHUNKS)
    .map(|text| Chunk {
        title: label.clone(),
        text,
    })
    .collect()
}

// ------------------------------------------------------------------ reconcile

fn indexed_versions(tx: &Transaction<'_>, user: &str, kind: &str) -> Result<HashMap<String, i64>> {
    let mut st = tx.prepare(
        "SELECT source_id, version FROM memory_sources WHERE user_id = ?1 AND kind = ?2",
    )?;
    let rows = st.query_map(params![user, kind], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn replace_source(
    tx: &Transaction<'_>,
    user: &str,
    kind: &str,
    id: &str,
    version: i64,
    conversation: Option<&str>,
    chunks: &[Chunk],
) -> Result<()> {
    tx.execute(
        "DELETE FROM memory_chunks WHERE kind = ?1 AND source_id = ?2",
        params![kind, id],
    )?;
    let mut ins = tx.prepare_cached(
        "INSERT INTO memory_chunks (user_id, kind, source_id, conversation_id, title, text, source_time)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for c in chunks {
        ins.execute(params![
            user,
            kind,
            id,
            conversation,
            c.title,
            c.text,
            version
        ])?;
    }
    tx.execute(
        "INSERT INTO memory_sources (kind, source_id, user_id, version) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, source_id) DO UPDATE SET version = ?4",
        params![kind, id, user, version],
    )?;
    Ok(())
}

pub(super) fn drop_source(tx: &Transaction<'_>, kind: &str, id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM memory_chunks WHERE kind = ?1 AND source_id = ?2",
        params![kind, id],
    )?;
    tx.execute(
        "DELETE FROM memory_sources WHERE kind = ?1 AND source_id = ?2",
        params![kind, id],
    )?;
    Ok(())
}

/// Bring one user's chunks in line with their data. Returns how many sources changed.
pub(super) fn reconcile_user(conn: &mut Connection, user: &str) -> Result<usize> {
    let tx = conn.transaction()?;
    let mut changed = 0;

    // Notes
    let mut seen = indexed_versions(&tx, user, "note")?;
    {
        let mut st =
            tx.prepare("SELECT id, updated_at, title, body FROM notes WHERE user_id = ?1")?;
        let rows: Vec<(String, i64, String, String)> = st
            .query_map([user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, ver, title, body) in rows {
            if seen.remove(&id) != Some(ver) {
                replace_source(
                    &tx,
                    user,
                    "note",
                    &id,
                    ver,
                    None,
                    &note_chunks(&title, &body),
                )?;
                changed += 1;
            }
        }
    }
    for id in seen.keys() {
        drop_source(&tx, "note", id)?;
        changed += 1;
    }

    // Calendar items
    let mut seen = indexed_versions(&tx, user, "item")?;
    {
        let mut st = tx
            .prepare("SELECT id, updated_at, kind, data, done FROM cal_items WHERE user_id = ?1")?;
        let rows: Vec<(String, i64, String, String, bool)> = st
            .query_map([user], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (id, ver, kind, data, done) in rows {
            if seen.remove(&id) == Some(ver) {
                continue;
            }
            let chunks = match serde_json::from_str::<ItemData>(&data) {
                Ok(d) => item_chunks(&kind, &d, done),
                Err(_) => Vec::new(),
            };
            replace_source(&tx, user, "item", &id, ver, None, &chunks)?;
            changed += 1;
        }
    }
    for id in seen.keys() {
        drop_source(&tx, "item", id)?;
        changed += 1;
    }

    // Messages (immutable: only new ones and deletions matter)
    let mut seen = indexed_versions(&tx, user, "message")?;
    {
        let mut st = tx.prepare(
            "SELECT m.id, m.created_at, m.role, m.content, c.id, c.title
             FROM messages m JOIN conversations c ON c.id = m.conversation_id
             WHERE c.user_id = ?1 AND m.role IN ('user', 'assistant')",
        )?;
        let rows: Vec<(String, i64, String, String, String, String)> = st
            .query_map([user], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (id, ver, role, content, conv, title) in rows {
            if seen.remove(&id).is_some() {
                continue;
            }
            let chunks = if content.trim().chars().count() < MIN_MESSAGE_CHARS {
                Vec::new()
            } else {
                let date = jiff::Timestamp::from_millisecond(ver)
                    .map(|t| t.strftime("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                message_chunks(&title, &role, &date, content.trim())
            };
            replace_source(&tx, user, "message", &id, ver, Some(&conv), &chunks)?;
            changed += 1;
        }
    }
    for id in seen.keys() {
        drop_source(&tx, "message", id)?;
        changed += 1;
    }

    tx.commit()?;
    Ok(changed)
}

impl Core {
    /// Reconcile every user's index. Returns how many sources changed.
    pub(crate) async fn memory_reconcile(&self) -> Result<usize> {
        let users: Vec<String> = self
            .db()
            .read(|c| {
                let mut st = c.prepare("SELECT id FROM users")?;
                let ids = st
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(ids)
            })
            .await?;
        let mut changed = 0;
        for u in users {
            changed += self.db().write(move |c| reconcile_user(c, &u)).await?;
        }
        Ok(changed)
    }

    /// Embed chunks that have no vector from the current model. Returns how
    /// many were embedded (0 when there is no model).
    pub(crate) async fn memory_embed_pending(&self) -> Result<usize> {
        let Some(model) = self.embedding_model().await? else {
            return Ok(0);
        };
        let mut done = 0;
        while done < EMBED_PER_PASS {
            let fp = model.fingerprint.clone();
            let batch: Vec<(i64, String)> = self
                .db()
                .read(move |c| {
                    let mut st = c.prepare(
                        "SELECT id, text FROM memory_chunks WHERE model IS NOT ?1 ORDER BY id LIMIT ?2",
                    )?;
                    let rows = st
                        .query_map(params![fp, torg_providers::embed::BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(rows)
                })
                .await?;
            if batch.is_empty() {
                break;
            }
            let texts: Vec<String> = batch.iter().map(|(_, t)| t.clone()).collect();
            let vecs = model
                .embed(&texts)
                .await
                .map_err(|e| crate::Error::upstream(format!("embedding model: {e}")))?;
            *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()) =
                vecs.first().map(Vec::len);
            let fp = model.fingerprint.clone();
            let n = batch.len();
            self.db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    {
                        // The text check skips chunks replaced while we were embedding.
                        let mut up = tx.prepare_cached(
                            "UPDATE memory_chunks SET model = ?2, embedding = ?3 WHERE id = ?1 AND text = ?4",
                        )?;
                        for ((id, text), v) in batch.iter().zip(&vecs) {
                            up.execute(params![id, fp, vec_to_blob(v), text])?;
                        }
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
            done += n;
        }
        Ok(done)
    }

    /// Run the indexer until the task is dropped/aborted.
    pub async fn run_memory_indexer(self) {
        let mut events = self.subscribe();
        // Let startup finish first.
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            let mut wait = IDLE;
            if let Err(e) = self.maintain_builtin().await {
                tracing::warn!(error = %e, "embedding model upkeep failed");
            }
            if let Err(e) = self.memory_reconcile().await {
                tracing::warn!(error = %e, "memory index update failed");
            }
            if let Err(e) = self.memory_reconcile_files().await {
                tracing::warn!(error = %e, "indexing working-folder files failed");
            }
            match self.memory_embed_pending().await {
                Ok(n) => {
                    self.set_memory_error(None);
                    if n > 0 {
                        tracing::debug!(n, "embedded memory chunks");
                        // More may be waiting.
                        wait = Duration::from_millis(100);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "embedding failed; retrying later");
                    self.set_memory_error(Some(e.to_string()));
                    wait = AFTER_ERROR;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.memory().wake.notified() => {}
                r = events.recv() => {
                    if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        events = self.subscribe();
                    }
                }
            }
            // Collect a burst of edits into one pass.
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_respect_size_and_keep_headers() {
        let body = (0..40)
            .map(|i| format!("Paragraph {i} with some words in it."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let chunks = chunk_text("Note: Long", &body);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(c.starts_with("Note: Long\n"), "{c}");
            assert!(
                c.chars().count() <= CHUNK_CHARS + 20,
                "{}",
                c.chars().count()
            );
        }
        // Nothing lost.
        let joined = chunks.join("\n");
        for i in 0..40 {
            assert!(joined.contains(&format!("Paragraph {i} ")));
        }
        // A single huge line without breaks is cut, not dropped.
        let huge = "x".repeat(5000);
        let c = chunk_text("H", &huge);
        assert_eq!(
            c.iter().map(|c| c.matches('x').count()).sum::<usize>(),
            5000
        );
        // Empty body: header only.
        assert_eq!(chunk_text("Note: Empty", ""), ["Note: Empty"]);
    }

    #[test]
    fn item_text_has_the_useful_fields() {
        let d: ItemData = serde_json::from_value(serde_json::json!({
            "uid": "u", "summary": "Dentist", "location": "Main St Dental",
            "start": "2027-01-04T15:00:00[America/Los_Angeles]", "description": "Bring insurance card"
        }))
        .unwrap();
        let c = item_chunks("event", &d, false);
        assert_eq!(c[0].title, "Event \"Dentist\"");
        for want in [
            "Event: Dentist",
            "When: 2027-01-04T15:00:00[America/Los_Angeles]",
            "Where: Main St Dental",
            "Bring insurance card",
        ] {
            assert!(c[0].text.contains(want), "{}", c[0].text);
        }
    }
}
