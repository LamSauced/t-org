//! The user's working folder: settings, browsing, upload/download/delete,
//! earlier versions and restoring them.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use torg_core::workspace::{Entry, Version, WorkspaceInfo, WorkspaceInput};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Json, Query};

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    path: String,
}

pub async fn get(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<WorkspaceInfo>> {
    Ok(axum::Json(s.core.workspace(&ctx).await?))
}

pub async fn put(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(input): Json<WorkspaceInput>,
) -> ApiResult<axum::Json<WorkspaceInfo>> {
    Ok(axum::Json(s.core.set_workspace(&ctx, input).await?))
}

pub async fn entries(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<PathQuery>,
) -> ApiResult<axum::Json<Vec<Entry>>> {
    Ok(axum::Json(s.core.workspace_list(&ctx, &q.path).await?))
}

/// Download (as an attachment, sandboxed).
pub async fn download(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<PathQuery>,
) -> ApiResult<impl IntoResponse> {
    let (shown, data) = s.core.workspace_read_bytes(&ctx, &q.path).await?;
    Ok(attachment(&shown, data))
}

/// A file download: never rendered by the browser.
fn attachment(shown: &str, data: Vec<u8>) -> impl IntoResponse + use<> {
    let name = shown.rsplit('/').next().unwrap_or("file").to_owned();
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"),
            ),
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        data,
    )
}

/// Upload a new file (never overwrites).
pub async fn upload(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<PathQuery>,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    let shown = s
        .core
        .workspace_create(&ctx, &q.path, body.to_vec())
        .await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(serde_json::json!({ "path": shown })),
    ))
}

pub async fn delete(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<PathQuery>,
) -> ApiResult<StatusCode> {
    s.core.workspace_delete(&ctx, &q.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn versions(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<PathQuery>,
) -> ApiResult<axum::Json<Vec<Version>>> {
    let path = Some(q.path.as_str()).filter(|p| !p.is_empty());
    Ok(axum::Json(s.core.workspace_versions(&ctx, path).await?))
}

/// Download an earlier version.
pub async fn version_download(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<impl IntoResponse> {
    let (v, data) = s.core.workspace_version_bytes(&ctx, id).await?;
    Ok(attachment(&v.path, data))
}

/// What restoring would change (a diff for text files).
pub async fn version_preview(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<serde_json::Value>> {
    let summary = s.core.workspace_restore_summary(&ctx, id).await?;
    Ok(axum::Json(serde_json::json!({ "summary": summary })))
}

pub async fn version_restore(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<serde_json::Value>> {
    let path = s.core.workspace_restore(&ctx, id).await?;
    Ok(axum::Json(serde_json::json!({ "path": path })))
}
