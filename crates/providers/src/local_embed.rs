//! Embeddings computed in this process: Qwen3-Embedding from a GGUF file on
//! the CPU, through fastembed's pure-Rust (candle) backend. No native
//! libraries; the weights stay quantized in memory.

use std::path::Path;
use std::sync::Arc;

use candle_core::Device;
use fastembed::Qwen3TextEmbedding;

use crate::ProviderError;
use crate::embed::BATCH;

/// Longest input in tokens (chunks are ~1000 characters, well below this).
const MAX_TOKENS: usize = 1024;

pub struct LocalEmbedder {
    model: Qwen3TextEmbedding,
}

impl LocalEmbedder {
    /// Load a Qwen3-Embedding GGUF file and its `tokenizer.json` (takes ~0.5 s for 0.6B Q8).
    pub fn load(gguf: &Path, tokenizer: &Path) -> Result<Self, ProviderError> {
        let model = Qwen3TextEmbedding::from_gguf(gguf, tokenizer, &Device::Cpu, MAX_TOKENS)
            .map_err(|e| ProviderError::Config(format!("loading {}: {e}", gguf.display())))?;
        Ok(Self { model })
    }

    /// Embed on a blocking thread. Vectors are L2-normalized.
    pub async fn embed(
        self: &Arc<Self>,
        inputs: &[String],
    ) -> Result<Vec<Vec<f32>>, ProviderError> {
        let this = self.clone();
        let inputs: Vec<String> = inputs
            .iter()
            .map(|s| {
                if s.trim().is_empty() {
                    " ".to_owned()
                } else {
                    s.clone()
                }
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(inputs.len());
            for batch in inputs.chunks(BATCH) {
                let v = this
                    .model
                    .embed(batch)
                    .map_err(|e| ProviderError::Protocol(format!("embedding: {e}")))?;
                out.extend(v.into_iter().map(crate::embed::normalize));
            }
            Ok(out)
        })
        .await
        .map_err(|e| ProviderError::Protocol(format!("embedding task failed: {e}")))?
    }
}
