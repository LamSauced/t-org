//! Downloading model files: streamed to `<dest>.part`, checked against a
//! pinned size and SHA-256, then renamed into place (never used unverified).

use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::memory::FileSpec;
use crate::{Error, Result};

pub(crate) async fn fetch_verified(
    spec: &FileSpec<'_>,
    dest: &Path,
    progress: impl Fn(u64),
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
        progress(got);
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
