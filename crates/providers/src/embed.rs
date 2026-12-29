//! Embedding models behind an OpenAI-compatible `/v1/embeddings` endpoint
//! (llama.cpp server, Ollama, LM Studio, HF TEI, OpenAI, ...).

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use torg_net::Access;

use crate::ProviderError;
use crate::openai::{check_status, http, normalize_base_url};

/// Inputs per request (servers limit batch size; CPU servers are slow anyway).
pub const BATCH: usize = 16;
/// Characters per input; longer text is cut (chunks are smaller than this).
const MAX_INPUT_CHARS: usize = 8000;

pub struct Embedder {
    base_url: String,
    api_key: Option<String>,
    model: String,
    access: Access,
}

impl Embedder {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: &str,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            base_url: normalize_base_url(base_url)?,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: model.trim().to_owned(),
            access: Access::Any,
        })
    }

    pub fn with_access(mut self, access: Access) -> Result<Self, ProviderError> {
        let url = reqwest::Url::parse(&self.base_url)
            .map_err(|e| ProviderError::Config(e.to_string()))?;
        torg_net::check_url(&url, access).map_err(|e| ProviderError::Config(e.to_string()))?;
        self.access = access;
        Ok(self)
    }

    /// Embed `inputs` (any number; sent in batches). Vectors are L2-normalized,
    /// so cosine similarity is a dot product.
    pub async fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        let mut out = Vec::with_capacity(inputs.len());
        for batch in inputs.chunks(BATCH) {
            out.extend(self.embed_batch(batch).await?);
        }
        Ok(out)
    }

    async fn embed_batch(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        let input: Vec<String> = inputs
            .iter()
            .map(|s| {
                let s = s.trim();
                let s: String = s.chars().take(MAX_INPUT_CHARS).collect();
                if s.is_empty() { " ".to_owned() } else { s }
            })
            .collect();
        let mut body = json!({ "input": input, "encoding_format": "float" });
        if !self.model.is_empty() {
            body["model"] = json!(self.model);
        }
        let mut req = http(self.access)
            .post(format!("{}/embeddings", self.base_url))
            .timeout(Duration::from_secs(120))
            .json(&body);
        if let Some(k) = &self.api_key {
            req = req.bearer_auth(k);
        }
        let resp = check_status(req.send().await?).await?;
        #[derive(Deserialize)]
        struct Item {
            #[serde(default)]
            index: Option<usize>,
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct Resp {
            data: Vec<Item>,
        }
        let mut r: Resp = resp
            .json()
            .await
            .map_err(|e| ProviderError::Protocol(format!("embeddings response: {e}")))?;
        if r.data.len() != input.len() {
            return Err(ProviderError::Protocol(format!(
                "asked for {} embeddings, got {}",
                input.len(),
                r.data.len()
            )));
        }
        // Servers may return items out of order; `index` says where they go.
        if r.data.iter().all(|d| d.index.is_some()) {
            r.data.sort_by_key(|d| d.index);
        }
        let dims = r.data[0].embedding.len();
        let mut vecs = Vec::with_capacity(r.data.len());
        for d in r.data {
            if d.embedding.is_empty() || d.embedding.len() != dims {
                return Err(ProviderError::Protocol(
                    "embeddings have inconsistent sizes".into(),
                ));
            }
            if d.embedding.iter().any(|x| !x.is_finite()) {
                return Err(ProviderError::Protocol(
                    "embedding contains NaN or infinity".into(),
                ));
            }
            vecs.push(normalize(d.embedding));
        }
        Ok(vecs)
    }
}

pub fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        let v = normalize(vec![3.0, 4.0]);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        assert_eq!(normalize(vec![0.0, 0.0]), vec![0.0, 0.0]);
        assert!((dot(&v, &v) - 1.0).abs() < 1e-6);
    }
}
