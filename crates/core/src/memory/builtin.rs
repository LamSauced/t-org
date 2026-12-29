//! The built-in embedding model: Qwen3-Embedding-0.6B (Q8_0 GGUF) run in
//! this process. Downloaded once into the models directory (hashes pinned),
//! loaded on first use and unloaded again after a while without use.

use std::path::{Path, PathBuf};
#[cfg(feature = "local-embed")]
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
#[cfg(feature = "local-embed")]
use std::time::Instant;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{Core, Error, Result};

pub const NAME: &str = "Qwen3-Embedding-0.6B (Q8_0)";
/// Default query instruction for Qwen3-Embedding (stored text gets none).
pub const QUERY_PREFIX: &str = "Instruct: Given a question from the user, retrieve their notes, calendar entries and past conversations that help answer it\nQuery: ";
/// Unload the model after this long without use (it holds ~650 MB).
#[cfg(feature = "local-embed")]
pub const IDLE_UNLOAD: Duration = Duration::from_secs(10 * 60);

pub(crate) struct FileSpec<'a> {
    pub file: &'a str,
    pub url: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

pub(crate) const GGUF: FileSpec<'static> = FileSpec {
    file: "Qwen3-Embedding-0.6B-Q8_0.gguf",
    url: "https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/main/Qwen3-Embedding-0.6B-Q8_0.gguf",
    sha256: "06507c7b42688469c4e7298b0a1e16deff06caf291cf0a5b278c308249c3e439",
    size: 639_150_592,
};

pub(crate) const TOKENIZER: FileSpec<'static> = FileSpec {
    file: "Qwen3-Embedding-0.6B-tokenizer.json",
    url: "https://huggingface.co/Qwen/Qwen3-Embedding-0.6B/resolve/main/tokenizer.json",
    sha256: "def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a",
    size: 11_423_705,
};

/// Download progress, for the admin page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Download {
    /// "missing", "downloading", "ready" or "error".
    pub state: &'static str,
    pub bytes: u64,
    pub total: u64,
    pub error: Option<String>,
}

#[derive(Default)]
pub(crate) struct Builtin {
    downloading: AtomicBool,
    progress: std::sync::Mutex<Download>,
    #[cfg(feature = "local-embed")]
    loaded: tokio::sync::Mutex<Option<Loaded>>,
}

#[cfg(feature = "local-embed")]
struct Loaded {
    paths: (PathBuf, PathBuf),
    model: Arc<torg_providers::local_embed::LocalEmbedder>,
    last_used: Instant,
}

/// Where the model files are: admin overrides, or the models directory.
#[derive(Clone)]
pub(crate) struct Paths {
    pub gguf: PathBuf,
    pub tokenizer: PathBuf,
    /// Files are ours to download (not admin-supplied paths).
    pub managed: bool,
}

impl Paths {
    pub fn ready(&self) -> bool {
        self.gguf.is_file() && self.tokenizer.is_file()
    }
}

impl Core {
    fn builtin(&self) -> &Builtin {
        &self.memory().builtin
    }

    pub(crate) fn builtin_paths(&self, gguf: Option<&str>, tokenizer: Option<&str>) -> Paths {
        let dir = self.models_dir();
        Paths {
            managed: gguf.is_none() && tokenizer.is_none(),
            gguf: gguf
                .map(PathBuf::from)
                .unwrap_or_else(|| dir.join(GGUF.file)),
            tokenizer: tokenizer
                .map(PathBuf::from)
                .unwrap_or_else(|| dir.join(TOKENIZER.file)),
        }
    }

    pub(crate) fn builtin_download_status(&self, paths: &Paths) -> Download {
        if !self.builtin().downloading.load(Ordering::Relaxed) && paths.ready() {
            return Download {
                state: "ready",
                bytes: 0,
                total: 0,
                error: None,
            };
        }
        let p = self
            .builtin()
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if p.state.is_empty() {
            Download {
                state: "missing",
                ..p
            }
        } else {
            p
        }
    }

    /// Start downloading missing model files in the background (once at a time).
    pub(crate) fn ensure_builtin_downloaded(&self, paths: &Paths) {
        if paths.ready()
            || !paths.managed
            || self.builtin().downloading.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let core = self.clone();
        let paths = paths.clone();
        tokio::spawn(async move {
            tracing::info!(model = NAME, dir = %core.models_dir().display(), "downloading the built-in embedding model");
            let result = core.download_builtin(&paths).await;
            {
                let mut p = core
                    .builtin()
                    .progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match &result {
                    Ok(()) => {
                        *p = Download {
                            state: "ready",
                            ..Default::default()
                        }
                    }
                    Err(e) => {
                        p.state = "error";
                        p.error = Some(e.to_string());
                    }
                }
            }
            match result {
                Ok(()) => tracing::info!("built-in embedding model ready"),
                Err(e) => {
                    tracing::warn!(error = %e, "downloading the embedding model failed; retrying later")
                }
            }
            core.builtin().downloading.store(false, Ordering::SeqCst);
            core.memory_wake();
        });
    }

    async fn download_builtin(&self, paths: &Paths) -> Result<()> {
        let total = GGUF.size + TOKENIZER.size;
        *self
            .builtin()
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Download {
            state: "downloading",
            bytes: 0,
            total,
            error: None,
        };
        let mut done = 0;
        for (spec, dest) in [(&TOKENIZER, &paths.tokenizer), (&GGUF, &paths.gguf)] {
            if !dest.is_file() {
                self.download_file(spec, dest, done).await?;
            }
            done += spec.size;
        }
        Ok(())
    }

    /// Download to `dest.part`, checking size and SHA-256, then rename.
    pub(crate) async fn download_file(
        &self,
        spec: &FileSpec<'_>,
        dest: &Path,
        offset: u64,
    ) -> Result<()> {
        let io = |e: std::io::Error| Error::Internal(anyhow::anyhow!("{}: {e}", dest.display()));
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(io)?;
        }
        let part = dest.with_extension("part");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::upstream(e.to_string()))?;
        let mut resp = client
            .get(spec.url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| Error::upstream(format!("downloading {}: {e}", spec.file)))?;
        let mut file = tokio::fs::File::create(&part).await.map_err(io)?;
        let mut hash = Sha256::new();
        let mut got: u64 = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Error::upstream(format!("downloading {}: {e}", spec.file)))?
        {
            got += chunk.len() as u64;
            if got > spec.size {
                break;
            }
            hash.update(&chunk);
            file.write_all(&chunk).await.map_err(io)?;
            self.builtin()
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .bytes = offset + got;
        }
        file.flush().await.map_err(io)?;
        drop(file);
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != spec.size || digest != spec.sha256 {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(Error::upstream(format!(
                "{} failed verification (got {got} bytes, sha256 {digest}); not used",
                spec.file
            )));
        }
        tokio::fs::rename(&part, dest).await.map_err(io)?;
        Ok(())
    }

    /// The loaded model, loading it if the files are there.
    #[cfg(feature = "local-embed")]
    pub(crate) async fn builtin_model(
        &self,
        paths: &Paths,
    ) -> Result<Option<Arc<torg_providers::local_embed::LocalEmbedder>>> {
        if !paths.ready() || self.builtin().downloading.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut slot = self.builtin().loaded.lock().await;
        let key = (paths.gguf.clone(), paths.tokenizer.clone());
        if let Some(l) = slot.as_mut().filter(|l| l.paths == key) {
            l.last_used = Instant::now();
            return Ok(Some(l.model.clone()));
        }
        let (g, t) = key.clone();
        let model = tokio::task::spawn_blocking(move || {
            torg_providers::local_embed::LocalEmbedder::load(&g, &t)
        })
        .await
        .map_err(|e| Error::Internal(e.into()))?
        .map_err(|e| Error::invalid(e.to_string()))?;
        tracing::info!(model = %paths.gguf.display(), "loaded the built-in embedding model");
        let model = Arc::new(model);
        *slot = Some(Loaded {
            paths: key,
            model: model.clone(),
            last_used: Instant::now(),
        });
        Ok(Some(model))
    }

    pub(crate) async fn builtin_loaded(&self) -> bool {
        #[cfg(feature = "local-embed")]
        {
            self.builtin().loaded.lock().await.is_some()
        }
        #[cfg(not(feature = "local-embed"))]
        {
            false
        }
    }

    /// Free the model's memory after [`IDLE_UNLOAD`] without use.
    pub(crate) async fn unload_idle_builtin(&self) {
        #[cfg(feature = "local-embed")]
        {
            let mut slot = self.builtin().loaded.lock().await;
            if slot
                .as_ref()
                .is_some_and(|l| l.last_used.elapsed() > IDLE_UNLOAD)
            {
                *slot = None;
                tracing::info!("unloaded the idle built-in embedding model");
            }
        }
    }
}
