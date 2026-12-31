//! Telegram bot bridge: admin bot settings and per-user chat linking.

use axum::extract::State;
use axum::http::StatusCode;
use torg_core::telegram::{
    TelegramLinkCode, TelegramLinkInfo, TelegramLinkPatch, TelegramSettings, TelegramSettingsInput,
    TelegramUserStatus,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Admin, Auth, Json};

pub async fn get_settings(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<TelegramSettings>> {
    Ok(axum::Json(s.core.telegram_settings(&a).await?))
}

pub async fn put_settings(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(req): Json<TelegramSettingsInput>,
) -> ApiResult<axum::Json<TelegramSettings>> {
    Ok(axum::Json(s.core.set_telegram_settings(&a, req).await?))
}

pub async fn status(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<TelegramUserStatus>> {
    Ok(axum::Json(s.core.telegram_user_status(&ctx).await?))
}

pub async fn create_link(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<TelegramLinkCode>> {
    Ok(axum::Json(s.core.create_telegram_link_code(&ctx).await?))
}

pub async fn update_link(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(patch): Json<TelegramLinkPatch>,
) -> ApiResult<axum::Json<TelegramLinkInfo>> {
    Ok(axum::Json(s.core.update_telegram_link(&ctx, patch).await?))
}

pub async fn unlink(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<StatusCode> {
    s.core.unlink_telegram(&ctx).await?;
    Ok(StatusCode::NO_CONTENT)
}
