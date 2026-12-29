//! Memory: each user's notes, calendar items and chat messages, chunked and
//! indexed for search by meaning (embeddings) and by keywords (SQLite FTS5).
//!
//! - The embedding model is server-wide (admin setting) and reached through
//!   any OpenAI-compatible `/v1/embeddings` endpoint, e.g. a local llama.cpp
//!   server. Without one, search still works by keywords.
//! - A background indexer keeps chunks in step with their sources and embeds
//!   new or changed chunks. Each vector records the model it came from; when
//!   the model changes, everything is re-embedded and searches by meaning
//!   use only vectors from the current model meanwhile.
//! - Every query is scoped to one user: chunks carry their owner's id.

use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use torg_providers::Embedder;

use crate::auth::AdminCtx;
use crate::server_settings::{get, put};
use crate::{Core, Error, Result};

mod index;
mod search;
#[cfg(test)]
mod tests;

pub(crate) use search::recall_block;
pub use search::{MemoryHit, RecallRef};

/// Above this many enabled tools, only the relevant ones are offered per turn.
pub(crate) fn search_tool_limit() -> usize {
    search::TOOL_LIMIT
}

const KEY: &str = "memory.embedding";
const SECRET_CONTEXT: &str = "settings:embedding:api_key";
/// Default minimum similarity for automatic recall (tuned on Qwen3-Embedding with an instruction prefix).
pub const DEFAULT_RECALL_THRESHOLD: f32 = 0.42;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    base_url: Option<String>,
    model: Option<String>,
    /// Base64 of the encrypted key.
    api_key_enc: Option<String>,
    query_prefix: Option<String>,
    recall_threshold: Option<f32>,
}

/// What admins see (the key itself is never returned).
#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingSettings {
    pub configured: bool,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub has_api_key: bool,
    /// Prepended to search queries (not to stored text). Some models want one,
    /// e.g. Qwen3-Embedding: "Instruct: …\nQuery: ".
    pub query_prefix: String,
    pub recall_threshold: f32,
}

/// Update; omitted fields are unchanged. `base_url: ""` turns embeddings off.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EmbeddingInput {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub query_prefix: Option<String>,
    pub recall_threshold: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryStatus {
    pub configured: bool,
    pub chunks: i64,
    pub embedded: i64,
    pub pending: i64,
    pub last_error: Option<String>,
    /// Dimensions of the current model's vectors (once known).
    pub dims: Option<usize>,
}

/// In-memory state shared by the indexer and searches.
#[derive(Default)]
pub(crate) struct State {
    wake: Notify,
    last_error: Mutex<Option<String>>,
    dims: Mutex<Option<usize>>,
    /// Tool description vectors, by fingerprint + text.
    tool_vecs: Mutex<HashMap<String, Vec<f32>>>,
}

/// Resolved settings for the indexer and searches.
#[derive(Clone)]
pub(crate) struct Model {
    embedder: std::sync::Arc<Embedder>,
    /// Identifies the vector space: vectors from different fingerprints don't mix.
    pub fingerprint: String,
    pub query_prefix: String,
    pub recall_threshold: f32,
}

fn load(conn: &Connection) -> Result<Stored> {
    Ok(get(conn, KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

fn view(s: &Stored) -> EmbeddingSettings {
    EmbeddingSettings {
        configured: s.base_url.is_some(),
        base_url: s.base_url.clone(),
        model: s.model.clone(),
        has_api_key: s.api_key_enc.is_some(),
        query_prefix: s.query_prefix.clone().unwrap_or_default(),
        recall_threshold: s.recall_threshold.unwrap_or(DEFAULT_RECALL_THRESHOLD),
    }
}

pub(crate) fn vec_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub(crate) fn blob_to_vec(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

impl Core {
    pub(crate) fn memory(&self) -> &State {
        &self.inner.memory
    }

    /// Ask the indexer to look for changes now.
    pub(crate) fn memory_wake(&self) {
        self.memory().wake.notify_one();
    }

    /// The configured embedding model, if any.
    pub(crate) async fn embedding_model(&self) -> Result<Option<Model>> {
        let s = self.db().read(load).await?;
        let Some(base_url) = s.base_url.clone() else {
            return Ok(None);
        };
        let key = match &s.api_key_enc {
            Some(b64) => {
                let enc = STANDARD
                    .decode(b64)
                    .map_err(|e| Error::Internal(e.into()))?;
                Some(
                    self.secrets()
                        .decrypt_str(SECRET_CONTEXT, &enc)?
                        .to_string(),
                )
            }
            None => None,
        };
        let model = s.model.clone().unwrap_or_default();
        let embedder =
            Embedder::new(&base_url, key, &model).map_err(|e| Error::invalid(e.to_string()))?;
        Ok(Some(Model {
            embedder: std::sync::Arc::new(embedder),
            fingerprint: format!("{base_url}|{model}"),
            query_prefix: s.query_prefix.clone().unwrap_or_default(),
            recall_threshold: s.recall_threshold.unwrap_or(DEFAULT_RECALL_THRESHOLD),
        }))
    }

    pub async fn embedding_settings(&self, _admin: &AdminCtx) -> Result<EmbeddingSettings> {
        Ok(view(&self.db().read(load).await?))
    }

    /// Change the embedding model. A new endpoint/model is tried first (one
    /// test embedding); vectors from a different model are rebuilt in the background.
    pub async fn set_embedding_settings(
        &self,
        admin: &AdminCtx,
        input: EmbeddingInput,
    ) -> Result<EmbeddingSettings> {
        let mut s = self.db().read(load).await?;
        if let Some(u) = input.base_url {
            let u = u.trim();
            if u.is_empty() {
                s = Stored::default();
            } else {
                s.base_url = Some(
                    torg_providers::normalize_base_url(u)
                        .map_err(|e| Error::invalid(e.to_string()))?,
                );
            }
        }
        if let Some(m) = input.model {
            s.model = Some(m.trim().to_owned()).filter(|m| !m.is_empty());
        }
        if let Some(k) = input.api_key {
            s.api_key_enc = match k.trim() {
                "" => None,
                k => Some(STANDARD.encode(self.secrets().encrypt_str(SECRET_CONTEXT, k)?)),
            };
        }
        if let Some(p) = input.query_prefix {
            if p.chars().count() > 1000 {
                return Err(Error::invalid(
                    "query prefix must be at most 1000 characters",
                ));
            }
            s.query_prefix = Some(p).filter(|p| !p.is_empty());
        }
        if let Some(t) = input.recall_threshold {
            if !(0.0..=1.0).contains(&t) {
                return Err(Error::invalid("recall threshold must be between 0 and 1"));
            }
            s.recall_threshold = Some(t);
        }
        let json = serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?;
        let previous = self.db().read(|c| get(c, KEY)).await?;
        self.db().write(move |c| put(c, KEY, Some(&json))).await?;
        if s.base_url.is_some()
            && let Err(e) = self.test_embedding(admin).await
        {
            // Put the old settings back: a model that doesn't answer isn't saved.
            self.db()
                .write(move |c| put(c, KEY, previous.as_deref()))
                .await?;
            return Err(e);
        }
        *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.memory_wake();
        Ok(view(&s))
    }

    /// Embed a sample text. Returns the vector size.
    pub async fn test_embedding(&self, _admin: &AdminCtx) -> Result<usize> {
        let m = self
            .embedding_model()
            .await?
            .ok_or_else(|| Error::invalid("no embedding model is configured"))?;
        let v = m
            .embedder
            .embed(&["t-org embedding test".to_owned()])
            .await
            .map_err(|e| Error::invalid(format!("embedding model: {e}")))?;
        let dims = v[0].len();
        *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()) = Some(dims);
        Ok(dims)
    }

    pub async fn memory_status(&self, _admin: &AdminCtx) -> Result<MemoryStatus> {
        let fp = self.embedding_model().await?.map(|m| m.fingerprint);
        let configured = fp.is_some();
        let (chunks, embedded) = self
            .db()
            .read(move |c| {
                let chunks: i64 =
                    c.query_row("SELECT COUNT(*) FROM memory_chunks", [], |r| r.get(0))?;
                let embedded: i64 = c.query_row(
                    "SELECT COUNT(*) FROM memory_chunks WHERE model = ?1",
                    [fp.unwrap_or_default()],
                    |r| r.get(0),
                )?;
                Ok((chunks, embedded))
            })
            .await?;
        Ok(MemoryStatus {
            configured,
            chunks,
            embedded,
            pending: if configured { chunks - embedded } else { 0 },
            last_error: self
                .memory()
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            dims: *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()),
        })
    }

    /// Drop the whole index and build it again.
    pub async fn rebuild_memory(&self, _admin: &AdminCtx) -> Result<()> {
        self.db()
            .write(|c| {
                c.execute_batch("DELETE FROM memory_chunks; DELETE FROM memory_sources;")?;
                Ok(())
            })
            .await?;
        self.memory_wake();
        Ok(())
    }

    fn set_memory_error(&self, e: Option<String>) {
        *self
            .memory()
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = e;
    }
}
