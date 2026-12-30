use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use torg_core::invites::Registration;
use torg_core::sessions::{LoginResult, SessionInfo};
use torg_core::users::User;
use uuid::Uuid;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Auth, ClientIp, IdPath, Json};

#[derive(Serialize)]
pub struct Health {
    status: &'static str,
    version: &'static str,
    /// API compatibility: the web app warns when it expects a different one.
    api: u32,
    /// True on a fresh install with no accounts: create an admin first.
    setup_required: bool,
    /// Google/Microsoft calendar sign-in is enabled (work in progress).
    oauth_sync: bool,
}

pub async fn health(State(s): State<AppState>) -> ApiResult<axum::Json<Health>> {
    Ok(axum::Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        api: crate::API_VERSION,
        setup_required: s.core.user_count().await? == 0,
        oauth_sync: s.core.config().oauth_sync,
    }))
}

#[derive(Deserialize)]
pub struct LoginReq {
    username: String,
    password: String,
    #[serde(default)]
    device_name: Option<String>,
}

#[derive(Serialize)]
pub struct LoginResp {
    token: String,
    session_id: Uuid,
    expires_at: Timestamp,
    user: User,
}

impl From<LoginResult> for LoginResp {
    fn from(r: LoginResult) -> Self {
        Self {
            token: r.token,
            session_id: r.session_id,
            expires_at: r.expires_at,
            user: r.user,
        }
    }
}

pub async fn login(
    State(s): State<AppState>,
    ClientIp(ip): ClientIp,
    remote: Option<axum::Extension<crate::extract::RemoteOrigin>>,
    Json(req): Json<LoginReq>,
) -> ApiResult<axum::Json<LoginResp>> {
    let key = format!(
        "{}|{}",
        ip.map(|i| i.to_string()).unwrap_or_default(),
        req.username.trim().to_lowercase()
    );
    if s.limiter.is_blocked(&key) {
        return Err(ApiError::TooManyRequests);
    }
    // A paired device may only sign in as the user it was paired for; check
    // before creating a session or clearing the rate limiter.
    if let Some(axum::Extension(o)) = remote
        && s.core.user_id_for_username(&req.username).await? != Some(o.user_id)
    {
        s.limiter.record_failure(&key);
        return Err(ApiError::Core(torg_core::Error::Unauthorized));
    }
    match s
        .core
        .login(&req.username, req.password, req.device_name.as_deref())
        .await
    {
        Ok(res) => {
            s.limiter.clear(&key);
            Ok(axum::Json(res.into()))
        }
        Err(e) => {
            if matches!(e, torg_core::Error::Unauthorized) {
                s.limiter.record_failure(&key);
            }
            Err(e.into())
        }
    }
}

pub async fn register(
    State(s): State<AppState>,
    remote: Option<axum::Extension<crate::extract::RemoteOrigin>>,
    Json(req): Json<Registration>,
) -> ApiResult<impl IntoResponse> {
    if remote.is_some() {
        return Err(ApiError::Core(torg_core::Error::Forbidden));
    }
    let res = s.core.register(req).await?;
    Ok((StatusCode::CREATED, axum::Json(LoginResp::from(res))))
}

pub async fn logout(State(s): State<AppState>, Auth(ctx): Auth) -> ApiResult<StatusCode> {
    s.core.logout(&ctx).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_sessions(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<SessionInfo>>> {
    Ok(axum::Json(s.core.list_sessions(&ctx).await?))
}

pub async fn revoke_session(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.revoke_session(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
