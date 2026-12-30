//! Files users upload (from chat), e.g. to attach to emails.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use torg_core::files::StoredFile;

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Query};

#[derive(Deserialize)]
pub struct UploadQuery {
    name: String,
}

/// `POST /api/files?name=report.pdf` with the raw file as the body.
pub async fn upload(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let f = s.core.upload_file(&ctx, &q.name, ct, body.to_vec()).await?;
    Ok((StatusCode::CREATED, axum::Json(f)))
}

pub async fn list(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<StoredFile>>> {
    Ok(axum::Json(s.core.list_files(&ctx).await?))
}

/// Download. Always as an attachment, sandboxed: uploaded HTML/SVG never runs in t-org's origin.
pub async fn download(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<impl IntoResponse> {
    let (f, data) = s.core.read_file(&ctx, id).await?;
    let ascii: String = f
        .filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .filter(|c| *c != '"' && *c != '\\')
        .collect();
    let encoded: String = f
        .filename
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    Ok((
        [
            (header::CONTENT_TYPE, f.content_type.clone()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"),
            ),
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        data,
    ))
}

pub async fn delete(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_file(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
