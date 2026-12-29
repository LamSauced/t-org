use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use torg_core::profiles::{NewProvider, ProviderPatch, ProviderProfile};
use torg_core::providers::{ModelInfo, ToolSpec};
use torg_core::settings::ChatSettings;

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Json};

pub async fn list(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<ProviderProfile>>> {
    Ok(axum::Json(s.core.list_providers(&ctx).await?))
}

pub async fn create(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<NewProvider>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_provider(&ctx, req).await?),
    ))
}

pub async fn get(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<ProviderProfile>> {
    Ok(axum::Json(s.core.get_provider(&ctx, id).await?))
}

pub async fn update(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(patch): Json<ProviderPatch>,
) -> ApiResult<axum::Json<ProviderProfile>> {
    Ok(axum::Json(s.core.update_provider(&ctx, id, patch).await?))
}

pub async fn delete(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_provider(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Models offered by the provider's server. Also works as a connection test.
pub async fn models(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<Vec<ModelInfo>>> {
    Ok(axum::Json(s.core.provider_models(&ctx, id).await?))
}

pub async fn get_chat_settings(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<ChatSettings>> {
    Ok(axum::Json(s.core.get_chat_settings(&ctx).await?))
}

pub async fn put_chat_settings(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<ChatSettings>,
) -> ApiResult<axum::Json<ChatSettings>> {
    Ok(axum::Json(s.core.set_chat_settings(&ctx, req).await?))
}

/// Tools the agent can use for this user.
pub async fn tools(State(s): State<AppState>, Auth(ctx): Auth) -> axum::Json<Vec<ToolSpec>> {
    axum::Json(s.core.tool_registry(&ctx).specs())
}
