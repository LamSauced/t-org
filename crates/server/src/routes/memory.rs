//! Memory: search for users; embedding model settings and index status for admins.

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use torg_core::memory::{EmbeddingInput, EmbeddingSettings, MemoryHit, MemoryStatus};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Admin, Auth, Json, Query};

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    #[serde(default)]
    limit: Option<usize>,
}

pub async fn search(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<SearchQuery>,
) -> ApiResult<axum::Json<Vec<MemoryHit>>> {
    Ok(axum::Json(
        s.core
            .memory_search(&ctx, &q.q, q.limit.unwrap_or(10), None)
            .await?,
    ))
}

pub async fn get_embedding(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<EmbeddingSettings>> {
    Ok(axum::Json(s.core.embedding_settings(&a).await?))
}

pub async fn put_embedding(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(input): Json<EmbeddingInput>,
) -> ApiResult<axum::Json<EmbeddingSettings>> {
    Ok(axum::Json(s.core.set_embedding_settings(&a, input).await?))
}

#[derive(Serialize)]
pub struct TestResult {
    dims: usize,
    ms: u128,
}

pub async fn test_embedding(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<TestResult>> {
    let t = std::time::Instant::now();
    let dims = s.core.test_embedding(&a).await?;
    Ok(axum::Json(TestResult {
        dims,
        ms: t.elapsed().as_millis(),
    }))
}

pub async fn status(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<MemoryStatus>> {
    Ok(axum::Json(s.core.memory_status(&a).await?))
}

pub async fn rebuild(State(s): State<AppState>, Admin(a): Admin) -> ApiResult<StatusCode> {
    s.core.rebuild_memory(&a).await?;
    Ok(StatusCode::ACCEPTED)
}
