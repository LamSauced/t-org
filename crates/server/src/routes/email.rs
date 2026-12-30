//! Email: the user's SMTP account and the batches the assistant drafted/sent.

use axum::extract::State;
use axum::http::StatusCode;
use torg_core::email::{EmailAccount, EmailAccountInput, EmailBatch};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Json};

pub async fn get_account(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Option<EmailAccount>>> {
    Ok(axum::Json(s.core.email_account(&ctx).await?))
}

pub async fn put_account(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(input): Json<EmailAccountInput>,
) -> ApiResult<axum::Json<EmailAccount>> {
    Ok(axum::Json(s.core.set_email_account(&ctx, input).await?))
}

pub async fn delete_account(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<StatusCode> {
    s.core.delete_email_account(&ctx).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<StatusCode> {
    s.core.send_test_email(&ctx).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn batches(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<EmailBatch>>> {
    Ok(axum::Json(s.core.list_email_batches(&ctx).await?))
}

pub async fn discard(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.discard_email_batch(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
