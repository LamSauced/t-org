use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use torg_core::users::User;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Auth, Json};

pub async fn get_me(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<axum::Json<User>> {
    Ok(axum::Json(s.core.me(&ctx).await?))
}

#[derive(Deserialize)]
pub struct UpdateMe {
    display_name: Option<String>,
}

pub async fn update_me(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<UpdateMe>,
) -> ApiResult<axum::Json<User>> {
    let user = match req.display_name {
        Some(name) => s.core.update_display_name(&ctx, &name).await?,
        None => s.core.me(&ctx).await?,
    };
    Ok(axum::Json(user))
}

#[derive(Deserialize)]
pub struct ChangePassword {
    current_password: String,
    new_password: String,
}

pub async fn change_password(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<ChangePassword>,
) -> ApiResult<StatusCode> {
    match s
        .core
        .change_password(&ctx, req.current_password, req.new_password)
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        // Wrong current password is a validation error, not a failed authentication.
        Err(torg_core::Error::Unauthorized) => {
            Err(ApiError::BadRequest("current password is incorrect".into()))
        }
        Err(e) => Err(e.into()),
    }
}
