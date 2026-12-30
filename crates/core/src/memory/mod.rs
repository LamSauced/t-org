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
use std::path::Path;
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

mod builtin;
mod files;
mod index;
mod search;
#[cfg(test)]
mod tests;

pub(crate) use builtin::FileSpec;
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

pub use builtin::Download;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    /// "builtin", "server" or "off". Unset: "server" if a URL is set, else "builtin".
    mode: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    /// Base64 of the encrypted key.
    api_key_enc: Option<String>,
    query_prefix: Option<String>,
    recall_threshold: Option<f32>,
    /// Built-in model files supplied by the operator instead of downloaded.
    gguf_path: Option<String>,
    tokenizer_path: Option<String>,
}

impl Stored {
    fn mode(&self) -> &str {
        match self.mode.as_deref() {
            Some(m) => m,
            None if self.base_url.is_some() => "server",
            None => "builtin",
        }
    }

    fn query_prefix(&self) -> String {
        match (&self.query_prefix, self.mode()) {
            (Some(p), _) => p.clone(),
            (None, "builtin") => builtin::QUERY_PREFIX.to_owned(),
            (None, _) => String::new(),
        }
    }
}

/// What admins see (the key itself is never returned).
#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingSettings {
    /// "builtin" (default), "server" or "off".
    pub mode: String,
    /// This build includes the built-in model.
    pub builtin_available: bool,
    pub builtin_name: &'static str,
    pub builtin_download: Download,
    pub builtin_loaded: bool,
    /// Operator-supplied model files (CLI only).
    pub gguf_path: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub has_api_key: bool,
    /// Prepended to search queries (not to stored text). Some models want one,
    /// e.g. Qwen3-Embedding: "Instruct: …\nQuery: ".
    pub query_prefix: String,
    pub recall_threshold: f32,
}

/// Update; omitted fields are unchanged.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EmbeddingInput {
    /// "builtin", "server" or "off".
    pub mode: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub query_prefix: Option<String>,
    pub recall_threshold: Option<f32>,
    /// Built-in mode: use these files instead of downloading ("" = download).
    #[serde(skip)]
    pub gguf_path: Option<String>,
    #[serde(skip)]
    pub tokenizer_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryStatus {
    pub configured: bool,
    pub mode: String,
    pub chunks: i64,
    pub embedded: i64,
    pub pending: i64,
    pub last_error: Option<String>,
    /// Dimensions of the current model's vectors (once known).
    pub dims: Option<usize>,
    pub builtin_download: Option<Download>,
}

/// In-memory state shared by the indexer and searches.
#[derive(Default)]
pub(crate) struct State {
    wake: Notify,
    last_error: Mutex<Option<String>>,
    dims: Mutex<Option<usize>>,
    /// Tool description vectors, by fingerprint + text.
    tool_vecs: Mutex<HashMap<String, Vec<f32>>>,
    builtin: builtin::Builtin,
}

#[derive(Clone)]
enum Backend {
    Server(std::sync::Arc<Embedder>),
    #[cfg(feature = "local-embed")]
    Builtin(std::sync::Arc<torg_providers::local_embed::LocalEmbedder>),
}

/// Resolved settings for the indexer and searches.
#[derive(Clone)]
pub(crate) struct Model {
    backend: Backend,
    /// Identifies the vector space: vectors from different fingerprints don't mix.
    pub fingerprint: String,
    pub query_prefix: String,
    pub recall_threshold: f32,
}

impl Model {
    pub(crate) async fn embed(
        &self,
        texts: &[String],
    ) -> std::result::Result<Vec<Vec<f32>>, torg_providers::ProviderError> {
        match &self.backend {
            Backend::Server(e) => e.embed(texts).await,
            #[cfg(feature = "local-embed")]
            Backend::Builtin(m) => m.embed(texts).await,
        }
    }
}

fn load(conn: &Connection) -> Result<Stored> {
    Ok(get(conn, KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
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

    fn builtin_paths_for(&self, s: &Stored) -> builtin::Paths {
        self.builtin_paths(s.gguf_path.as_deref(), s.tokenizer_path.as_deref())
    }

    /// The configured embedding model, if it can be used right now (the
    /// built-in one may still be downloading).
    pub(crate) async fn embedding_model(&self) -> Result<Option<Model>> {
        let s = self.db().read(load).await?;
        let query_prefix = s.query_prefix();
        let recall_threshold = s.recall_threshold.unwrap_or(DEFAULT_RECALL_THRESHOLD);
        match s.mode() {
            "server" => {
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
                let embedder = Embedder::new(&base_url, key, &model)
                    .map_err(|e| Error::invalid(e.to_string()))?;
                Ok(Some(Model {
                    backend: Backend::Server(std::sync::Arc::new(embedder)),
                    fingerprint: format!("{base_url}|{model}"),
                    query_prefix,
                    recall_threshold,
                }))
            }
            #[cfg(feature = "local-embed")]
            "builtin" => {
                let paths = self.builtin_paths_for(&s);
                let Some(m) = self.builtin_model(&paths).await? else {
                    return Ok(None);
                };
                let file = paths
                    .gguf
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Some(Model {
                    backend: Backend::Builtin(m),
                    fingerprint: format!("builtin:{file}"),
                    query_prefix,
                    recall_threshold,
                }))
            }
            _ => Ok(None),
        }
    }

    /// Indexer housekeeping for the built-in model: fetch it if missing, free it when idle.
    pub(crate) async fn maintain_builtin(&self) -> Result<()> {
        let s = self.db().read(load).await?;
        if cfg!(feature = "local-embed") && s.mode() == "builtin" {
            self.ensure_builtin_downloaded(&self.builtin_paths_for(&s));
        }
        self.unload_idle_builtin().await;
        Ok(())
    }

    async fn view(&self, s: &Stored) -> EmbeddingSettings {
        let paths = self.builtin_paths_for(s);
        EmbeddingSettings {
            mode: s.mode().to_owned(),
            builtin_available: cfg!(feature = "local-embed"),
            builtin_name: builtin::NAME,
            builtin_download: self.builtin_download_status(&paths),
            builtin_loaded: self.builtin_loaded().await,
            gguf_path: s.gguf_path.clone(),
            base_url: s.base_url.clone(),
            model: s.model.clone(),
            has_api_key: s.api_key_enc.is_some(),
            query_prefix: s.query_prefix(),
            recall_threshold: s.recall_threshold.unwrap_or(DEFAULT_RECALL_THRESHOLD),
        }
    }

    pub async fn embedding_settings(&self, _admin: &AdminCtx) -> Result<EmbeddingSettings> {
        let s = self.db().read(load).await?;
        Ok(self.view(&s).await)
    }

    /// Change the embedding model. A server is tried first (one test
    /// embedding); the built-in model is downloaded in the background if
    /// needed. Vectors from a different model are rebuilt in the background.
    pub async fn set_embedding_settings(
        &self,
        admin: &AdminCtx,
        input: EmbeddingInput,
    ) -> Result<EmbeddingSettings> {
        let mut s = self.db().read(load).await?;
        if let Some(m) = input.mode {
            match m.as_str() {
                "builtin" if !cfg!(feature = "local-embed") => {
                    return Err(Error::invalid(
                        "this build doesn't include the built-in model; use an embedding server",
                    ));
                }
                "builtin" | "server" | "off" => {
                    // The query prefix default follows the mode unless one was set explicitly.
                    if s.mode() != m && input.query_prefix.is_none() {
                        s.query_prefix = None;
                    }
                    s.mode = Some(m);
                }
                _ => {
                    return Err(Error::invalid(
                        "mode must be \"builtin\", \"server\" or \"off\"",
                    ));
                }
            }
        }
        if let Some(u) = input.base_url {
            let u = u.trim();
            s.base_url = if u.is_empty() {
                None
            } else {
                Some(
                    torg_providers::normalize_base_url(u)
                        .map_err(|e| Error::invalid(e.to_string()))?,
                )
            };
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
            s.query_prefix = Some(p);
        }
        if let Some(t) = input.recall_threshold {
            if !(0.0..=1.0).contains(&t) {
                return Err(Error::invalid("recall threshold must be between 0 and 1"));
            }
            s.recall_threshold = Some(t);
        }
        for (field, v) in [
            (&mut s.gguf_path, input.gguf_path),
            (&mut s.tokenizer_path, input.tokenizer_path),
        ] {
            if let Some(v) = v {
                let v = v.trim().to_owned();
                if !v.is_empty() && !Path::new(&v).is_file() {
                    return Err(Error::invalid(format!("{v} is not a file")));
                }
                *field = Some(v).filter(|v| !v.is_empty());
            }
        }
        if s.mode() == "server" && s.base_url.is_none() {
            return Err(Error::invalid("an embedding server needs a URL"));
        }
        if s.mode() == "builtin" && s.gguf_path.is_some() != s.tokenizer_path.is_some() {
            return Err(Error::invalid(
                "give both the model (GGUF) and tokenizer files, or neither",
            ));
        }
        let json = serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?;
        let previous = self.db().read(|c| get(c, KEY)).await?;
        self.db().write(move |c| put(c, KEY, Some(&json))).await?;
        let check = match s.mode() {
            "server" => true,
            // Files present: make sure they load; missing: they download in the background.
            "builtin" => self.builtin_paths_for(&s).ready(),
            _ => false,
        };
        if check && let Err(e) = self.test_embedding(admin).await {
            // A model that doesn't work isn't saved.
            self.db()
                .write(move |c| put(c, KEY, previous.as_deref()))
                .await?;
            return Err(e);
        }
        *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.maintain_builtin().await?;
        self.memory_wake();
        Ok(self.view(&s).await)
    }

    /// Embed a sample text. Returns the vector size.
    pub async fn test_embedding(&self, _admin: &AdminCtx) -> Result<usize> {
        let s = self.db().read(load).await?;
        let Some(m) = self.embedding_model().await? else {
            return Err(Error::invalid(match s.mode() {
                "builtin" => {
                    let d = self.builtin_download_status(&self.builtin_paths_for(&s));
                    match d.error {
                        Some(e) => format!("the built-in model couldn't be downloaded: {e}"),
                        None if d.total > 0 => format!(
                            "the built-in model is still downloading ({}%)",
                            d.bytes * 100 / d.total
                        ),
                        None => "the built-in model isn't downloaded yet".to_owned(),
                    }
                }
                _ => "no embedding model is configured".to_owned(),
            }));
        };
        let v = m
            .embed(&["t-org embedding test".to_owned()])
            .await
            .map_err(|e| Error::invalid(format!("embedding model: {e}")))?;
        let dims = v[0].len();
        *self.memory().dims.lock().unwrap_or_else(|e| e.into_inner()) = Some(dims);
        Ok(dims)
    }

    pub async fn memory_status(&self, _admin: &AdminCtx) -> Result<MemoryStatus> {
        let s = self.db().read(load).await?;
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
            mode: s.mode().to_owned(),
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
            builtin_download: (s.mode() == "builtin")
                .then(|| self.builtin_download_status(&self.builtin_paths_for(&s))),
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
