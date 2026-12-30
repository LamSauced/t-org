//! Searching memory: by meaning (vectors), by keywords (FTS5), or both fused
//! with reciprocal-rank fusion. Every query is limited to one user's chunks,
//! and to sources that still exist.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rusqlite::params;
use serde::Serialize;
use torg_providers::ToolSpec;
use torg_providers::embed::dot;
use uuid::Uuid;

use super::{Model, blob_to_vec};
use crate::auth::UserCtx;
use crate::{Core, Result};

const CANDIDATES: usize = 50;
const RRF_K: f32 = 60.0;
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);
/// Automatic recall: at most this many sources and characters per turn.
const RECALL_MAX: usize = 4;
const RECALL_MAX_CHARS: usize = 2500;
/// …and the best match must stand out from the typical candidate by this much
/// (small talk scores fairly high against every chat message alike).
const RECALL_MARGIN: f32 = 0.08;
/// With more tools than this, only built-ins plus the most relevant others are offered.
pub(crate) const TOOL_LIMIT: usize = 24;
const TOOLS_KEPT: usize = 10;

#[derive(Debug, Clone, Serialize)]
pub struct MemoryHit {
    /// "note", "item", "message" or "file" (working folder; `source_id` is "<user>:<path>").
    pub kind: String,
    pub source_id: String,
    pub conversation_id: Option<String>,
    pub title: String,
    pub text: String,
    /// When the source was last written.
    pub time: jiff::Timestamp,
    /// Cosine similarity, when the hit came from a search by meaning.
    pub similarity: Option<f32>,
}

/// What a reply recalled (stored with the reply, shown in the chat).
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct RecallRef {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub similarity: f32,
}

/// Rows that belong to `user` and whose source still exists.
const LIVE: &str = "c.user_id = ?1 AND (
    (c.kind = 'note' AND EXISTS (SELECT 1 FROM notes n WHERE n.id = c.source_id)) OR
    (c.kind = 'item' AND EXISTS (SELECT 1 FROM cal_items i WHERE i.id = c.source_id)) OR
    (c.kind = 'message' AND EXISTS (SELECT 1 FROM messages m WHERE m.id = c.source_id)) OR
    c.kind = 'file')";

/// Scores of the user's chunks against a query vector, best first.
fn vector_candidates(
    conn: &rusqlite::Connection,
    user: &str,
    fingerprint: &str,
    q: &[f32],
    exclude_conversation: Option<&str>,
) -> Result<Vec<(i64, f32)>> {
    let mut st = conn.prepare_cached(&format!(
        "SELECT c.id, c.embedding FROM memory_chunks c
         WHERE {LIVE} AND c.model = ?2 AND (?3 IS NULL OR c.conversation_id IS NOT ?3)"
    ))?;
    let mut rows = st.query(params![user, fingerprint, exclude_conversation])?;
    let mut scored = Vec::new();
    while let Some(r) = rows.next()? {
        let blob: Vec<u8> = r.get(1)?;
        let v = blob_to_vec(&blob);
        if v.len() == q.len() {
            scored.push((r.get::<_, i64>(0)?, dot(q, &v)));
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(CANDIDATES);
    Ok(scored)
}

/// FTS5 query: each word quoted (no operator injection), any may match.
fn fts_query(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .take(16)
        .map(|w| format!("\"{}\"", w.to_lowercase()))
        .collect();
    (!words.is_empty()).then(|| words.join(" OR "))
}

fn keyword_candidates(
    conn: &rusqlite::Connection,
    user: &str,
    q: &str,
    exclude_conversation: Option<&str>,
) -> Result<Vec<i64>> {
    let Some(m) = fts_query(q) else {
        return Ok(Vec::new());
    };
    let mut st = conn.prepare_cached(&format!(
        "SELECT c.id FROM memory_fts f JOIN memory_chunks c ON c.id = f.rowid
         WHERE memory_fts MATCH ?2 AND {LIVE} AND (?3 IS NULL OR c.conversation_id IS NOT ?3)
         ORDER BY bm25(memory_fts, 2.0, 1.0) LIMIT {CANDIDATES}"
    ))?;
    let ids = st
        .query_map(params![user, m, exclude_conversation], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

fn load_hits(conn: &rusqlite::Connection, ids: &[(i64, Option<f32>)]) -> Result<Vec<MemoryHit>> {
    let mut st = conn.prepare_cached(
        "SELECT kind, source_id, conversation_id, title, text, source_time FROM memory_chunks WHERE id = ?1",
    )?;
    let mut out = Vec::new();
    for (id, sim) in ids {
        if let Some(h) = st
            .query_map([id], |r| {
                Ok(MemoryHit {
                    kind: r.get(0)?,
                    source_id: r.get(1)?,
                    conversation_id: r.get(2)?,
                    title: r.get(3)?,
                    text: r.get(4)?,
                    time: jiff::Timestamp::from_millisecond(r.get(5)?).unwrap_or_default(),
                    similarity: *sim,
                })
            })?
            .next()
        {
            out.push(h?);
        }
    }
    Ok(out)
}

impl Core {
    async fn embed_query(&self, model: &Model, q: &str) -> Option<Vec<f32>> {
        let input = format!("{}{q}", model.query_prefix);
        match tokio::time::timeout(QUERY_TIMEOUT, model.embed(&[input])).await {
            Ok(Ok(mut v)) => v.pop(),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "query embedding failed; keyword search only");
                None
            }
            Err(_) => {
                tracing::warn!("query embedding timed out; keyword search only");
                None
            }
        }
    }

    /// Search the user's memory by meaning and keywords. Returns at most
    /// `limit` hits, one per source (its best chunk).
    pub async fn memory_search(
        &self,
        ctx: &UserCtx,
        query: &str,
        limit: usize,
        exclude_conversation: Option<Uuid>,
    ) -> Result<Vec<MemoryHit>> {
        let query = query.trim().to_owned();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let model = self.embedding_model().await?;
        let qv = match &model {
            Some(m) => self.embed_query(m, &query).await,
            None => None,
        };
        let user = ctx.user_id().to_string();
        let fp = model.map(|m| m.fingerprint).unwrap_or_default();
        let ex = exclude_conversation.map(|c| c.to_string());
        let limit = limit.clamp(1, 20);
        self.db()
            .read(move |c| {
                let vec = match &qv {
                    Some(q) => vector_candidates(c, &user, &fp, q, ex.as_deref())?,
                    None => Vec::new(),
                };
                let kw = keyword_candidates(c, &user, &query, ex.as_deref())?;
                // Reciprocal-rank fusion.
                let mut score: HashMap<i64, f32> = HashMap::new();
                for (rank, (id, _)) in vec.iter().enumerate() {
                    *score.entry(*id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
                }
                for (rank, id) in kw.iter().enumerate() {
                    *score.entry(*id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
                }
                let sims: HashMap<i64, f32> = vec.into_iter().collect();
                let mut ranked: Vec<(i64, f32)> = score.into_iter().collect();
                ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                let ids: Vec<(i64, Option<f32>)> = ranked
                    .iter()
                    .map(|(id, _)| (*id, sims.get(id).copied()))
                    .collect();
                let hits = load_hits(c, &ids)?;
                let mut seen = HashSet::new();
                Ok(hits
                    .into_iter()
                    .filter(|h| seen.insert((h.kind.clone(), h.source_id.clone())))
                    .take(limit)
                    .collect())
            })
            .await
    }

    /// The query vector for `query` (with the model's query prefix), if a model answers.
    pub(crate) async fn memory_query_vec(&self, query: &str) -> Option<Vec<f32>> {
        let model = self.embedding_model().await.ok()??;
        self.embed_query(&model, query).await
    }

    /// What to recall automatically for a query vector: only clearly relevant
    /// matches by meaning, outside the current conversation.
    pub(crate) async fn memory_recall(
        &self,
        ctx: &UserCtx,
        qv: &[f32],
        conversation: Uuid,
    ) -> Result<Vec<MemoryHit>> {
        let Some(model) = self.embedding_model().await? else {
            return Ok(Vec::new());
        };
        let user = ctx.user_id().to_string();
        let (fp, threshold) = (model.fingerprint.clone(), model.recall_threshold);
        let conv = conversation.to_string();
        let q = qv.to_vec();
        self.db()
            .read(move |c| {
                let cands = vector_candidates(c, &user, &fp, &q, Some(&conv))?;
                // A clear match stands out from the typical (median) candidate.
                let median = cands.get(cands.len() / 2).map_or(0.0, |x| x.1);
                let stands_out = |s: f32| cands.len() < 5 || s >= median + RECALL_MARGIN;
                let keep: Vec<(i64, Option<f32>)> = cands
                    .iter()
                    .filter(|(_, s)| *s >= threshold && stands_out(*s))
                    .map(|(id, s)| (*id, Some(*s)))
                    .collect();
                let hits = load_hits(c, &keep)?;
                let mut seen = HashSet::new();
                let mut chars = 0;
                Ok(hits
                    .into_iter()
                    .filter(|h| seen.insert((h.kind.clone(), h.source_id.clone())))
                    .take(RECALL_MAX)
                    .take_while(|h| {
                        chars += h.text.chars().count();
                        chars <= RECALL_MAX_CHARS
                    })
                    .collect())
            })
            .await
    }

    /// With many tools, keep built-ins, tools already used in this
    /// conversation, and the ones most related to the query.
    pub(crate) async fn select_tools(
        &self,
        specs: Vec<(ToolSpec, bool)>,
        query: Option<&[f32]>,
        used: &HashSet<String>,
    ) -> Vec<ToolSpec> {
        if specs.len() <= TOOL_LIMIT {
            return specs.into_iter().map(|(s, _)| s).collect();
        }
        let (Some(q), Ok(Some(model))) = (query, self.embedding_model().await) else {
            return specs.into_iter().map(|(s, _)| s).collect();
        };
        let key = |s: &ToolSpec| format!("{}\n{}: {}", model.fingerprint, s.name, s.description);
        let missing: Vec<&ToolSpec> = {
            let cache = self
                .memory()
                .tool_vecs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            specs
                .iter()
                .filter(|(s, b)| !b && !cache.contains_key(&key(s)))
                .map(|(s, _)| s)
                .collect()
        };
        if !missing.is_empty() {
            let texts: Vec<String> = missing
                .iter()
                .map(|s| format!("{}: {}", s.name, s.description))
                .collect();
            match model.embed(&texts).await {
                Ok(vecs) => {
                    let mut cache = self
                        .memory()
                        .tool_vecs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if cache.len() > 4096 {
                        cache.clear();
                    }
                    for (s, v) in missing.iter().zip(vecs) {
                        cache.insert(key(s), v);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "tool embedding failed; offering all tools");
                    return specs.into_iter().map(|(s, _)| s).collect();
                }
            }
        }
        let cache = self
            .memory()
            .tool_vecs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ranked: Vec<(f32, &ToolSpec)> = specs
            .iter()
            .filter(|(s, builtin)| !builtin && !used.contains(&s.name))
            .filter_map(|(s, _)| cache.get(&key(s)).map(|v| (dot(q, v), s)))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let chosen: HashSet<&str> = ranked
            .iter()
            .take(TOOLS_KEPT)
            .map(|(_, s)| s.name.as_str())
            .collect();
        specs
            .iter()
            .filter(|(s, builtin)| {
                *builtin || used.contains(&s.name) || chosen.contains(s.name.as_str())
            })
            .map(|(s, _)| s.clone())
            .collect()
    }
}

/// The block added to the system prompt for recalled items.
pub(crate) fn recall_block(hits: &[MemoryHit], tz: &jiff::tz::TimeZone) -> String {
    let mut s = String::from(
        "\n\nPossibly relevant items from the user's own notes, calendar, files and earlier chats \
         (found automatically; they may be outdated or unrelated, so use them only if they help, \
         and don't mention this list unless asked):",
    );
    for h in hits {
        let when = h.time.to_zoned_datetime(tz.clone()).strftime("%Y-%m-%d");
        s.push_str(&format!(
            "\n--- {} (written {when})\n{}",
            h.title,
            h.text.trim()
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_queries_are_quoted_words() {
        assert_eq!(
            fts_query("dentist's \"appointment\" OR x*").as_deref(),
            Some("\"dentist\" OR \"appointment\" OR \"or\"")
        );
        assert_eq!(fts_query("? !"), None);
    }
}
