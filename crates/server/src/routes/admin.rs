use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Serialize;
use torg_core::invites::{Invite, NewInvite};
use torg_core::users::{NewUser, User, UserPatch};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Admin, IdPath, Json};

pub async fn list_users(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<Vec<User>>> {
    Ok(axum::Json(s.core.list_users(&a).await?))
}

pub async fn create_user(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(req): Json<NewUser>,
) -> ApiResult<impl IntoResponse> {
    let user = s.core.create_user(&a, req).await?;
    Ok((StatusCode::CREATED, axum::Json(user)))
}

pub async fn get_user(
    State(s): State<AppState>,
    Admin(a): Admin,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<User>> {
    Ok(axum::Json(s.core.get_user(&a, id).await?))
}

pub async fn update_user(
    State(s): State<AppState>,
    Admin(a): Admin,
    IdPath(id): IdPath,
    Json(patch): Json<UserPatch>,
) -> ApiResult<axum::Json<User>> {
    Ok(axum::Json(s.core.update_user(&a, id, patch).await?))
}

pub async fn delete_user(
    State(s): State<AppState>,
    Admin(a): Admin,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_user(&a, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_invites(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<Vec<Invite>>> {
    Ok(axum::Json(s.core.list_invites(&a).await?))
}

#[derive(Serialize)]
pub struct CreatedInvite {
    /// The invite code. Only returned here; it cannot be retrieved later.
    code: String,
    invite: Invite,
}

pub async fn create_invite(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(req): Json<NewInvite>,
) -> ApiResult<impl IntoResponse> {
    let (code, invite) = s.core.create_invite(&a, req).await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(CreatedInvite { code, invite }),
    ))
}

pub async fn delete_invite(
    State(s): State<AppState>,
    Admin(a): Admin,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_invite(&a, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
