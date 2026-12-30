//! Web Push: the server's public key, this user's subscriptions, a test send.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Serialize;
use torg_core::push::{NewSubscription, PushMessage, PushReport, PushSubscription};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Json};

#[derive(Serialize)]
pub struct Key {
    /// `applicationServerKey` for `PushManager.subscribe` (base64url).
    public_key: String,
}

pub async fn key(State(s): State<AppState>, Auth(_): Auth) -> ApiResult<axum::Json<Key>> {
    Ok(axum::Json(Key {
        public_key: s.core.push_public_key().await?,
    }))
}

pub async fn list(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<PushSubscription>>> {
    Ok(axum::Json(s.core.list_push_subscriptions(&ctx).await?))
}

pub async fn subscribe(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(sub): Json<NewSubscription>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.add_push_subscription(&ctx, sub).await?),
    ))
}

pub async fn unsubscribe(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_push_subscription(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test notification to all of the user's devices.
pub async fn test(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<axum::Json<PushReport>> {
    let msg = PushMessage {
        title: "t-org".into(),
        body: "Notifications work on this device.".into(),
        tag: "t-org-test".into(),
        url: "/#/settings".into(),
    };
    Ok(axum::Json(s.core.push_to_user(ctx.user_id(), &msg).await?))
}
