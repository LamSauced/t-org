use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Serialize;
use torg_core::sync::{
    AccountPatch, DiscoveredCalendar, LinkInput, LinkReport, NewCaldavAccount, SyncAccount,
    SyncConflict, SyncLink,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::extract::{Auth, IdPath, Json};

pub async fn list_accounts(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<SyncAccount>>> {
    Ok(axum::Json(s.core.list_sync_accounts(&ctx).await?))
}

#[derive(Serialize)]
pub struct CreatedAccount {
    account: SyncAccount,
    /// Calendars found on the server; link the ones to sync.
    calendars: Vec<DiscoveredCalendar>,
}

/// Add a CalDAV account (credentials are verified first).
pub async fn create_account(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<NewCaldavAccount>,
) -> ApiResult<impl IntoResponse> {
    let (account, calendars) = s.core.create_caldav_account(&ctx, req).await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(CreatedAccount { account, calendars }),
    ))
}

pub async fn update_account(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<AccountPatch>,
) -> ApiResult<axum::Json<SyncAccount>> {
    Ok(axum::Json(s.core.update_sync_account(&ctx, id, req).await?))
}

pub async fn delete_account(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_sync_account(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remote_calendars(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<Vec<DiscoveredCalendar>>> {
    Ok(axum::Json(
        s.core.discover_remote_calendars(&ctx, id).await?,
    ))
}

pub async fn link(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<LinkInput>,
) -> ApiResult<impl IntoResponse> {
    let link: SyncLink = s.core.link_calendar(&ctx, id, req).await?;
    Ok((StatusCode::CREATED, axum::Json(link)))
}

pub async fn unlink(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.unlink_calendar(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn sync_now(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<Vec<LinkReport>>> {
    Ok(axum::Json(s.core.sync_account_now(&ctx, id).await?))
}

pub async fn list_conflicts(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<SyncConflict>>> {
    Ok(axum::Json(s.core.list_sync_conflicts(&ctx).await?))
}

pub async fn restore_conflict(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.restore_sync_conflict(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn dismiss_conflict(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.dismiss_sync_conflict(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- OAuth

#[derive(serde::Deserialize)]
pub struct StartReq {
    /// Loopback URI for the desktop app; omit to use this server's callback.
    #[serde(default)]
    redirect_uri: Option<String>,
}

fn provider_of(name: &str) -> ApiResult<torg_core::sync::OAuthProvider> {
    match name {
        "google" => Ok(torg_core::sync::OAuthProvider::Google),
        "microsoft" => Ok(torg_core::sync::OAuthProvider::Microsoft),
        _ => Err(crate::error::ApiError::NotFound),
    }
}

/// `POST /api/sync/oauth/{google|microsoft}/start`
pub async fn oauth_start(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    axum::extract::Path(provider): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<axum::Json<torg_core::sync::OAuthStart>> {
    let provider = provider_of(&provider)?;
    let req: StartReq = if body.iter().all(u8::is_ascii_whitespace) {
        StartReq { redirect_uri: None }
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| crate::error::ApiError::BadRequest(e.to_string()))?
    };
    Ok(axum::Json(
        s.core.start_oauth(&ctx, provider, req.redirect_uri).await?,
    ))
}

#[derive(serde::Deserialize)]
pub struct FinishReq {
    state: String,
    code: String,
}

/// Desktop/loopback flow: the client received the code and hands it over.
/// `POST /api/sync/oauth/{provider}/finish` (the `state` determines the provider).
pub async fn oauth_finish(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    axum::extract::Path(provider): axum::extract::Path<String>,
    Json(req): Json<FinishReq>,
) -> ApiResult<impl IntoResponse> {
    provider_of(&provider)?;
    let (account, calendars) = s
        .core
        .finish_oauth(Some(&ctx), &req.state, &req.code)
        .await?;
    Ok((
        StatusCode::CREATED,
        axum::Json(CreatedAccount { account, calendars }),
    ))
}

#[derive(serde::Deserialize)]
pub struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

/// Browser redirect target registered with Google. Unauthenticated: the
/// single-use `state` identifies the user. The page never echoes input.
pub async fn oauth_callback(
    State(s): State<AppState>,
    remote: Option<axum::Extension<crate::extract::RemoteOrigin>>,
    axum::extract::Query(q): axum::extract::Query<CallbackQuery>,
) -> impl IntoResponse {
    let page = |status: StatusCode, title: &str, text: &str| {
        let html = format!(
            "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width'>\
             <title>t-org</title></head><body style='font-family:system-ui;max-width:32rem;margin:4rem auto;padding:0 1rem'>\
             <h1>{title}</h1><p>{text}</p></body></html>"
        );
        (
            status,
            [
                (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (axum::http::header::CACHE_CONTROL, "no-store"),
                (axum::http::header::REFERRER_POLICY, "no-referrer"),
            ],
            html,
        )
    };
    if remote.is_some() {
        return page(
            StatusCode::FORBIDDEN,
            "Not allowed",
            "OAuth callbacks aren't available over remote access.",
        );
    }
    if q.error.is_some() {
        return page(
            StatusCode::BAD_REQUEST,
            "Not connected",
            "Access wasn't granted. You can close this window and try again.",
        );
    }
    let (Some(state), Some(code)) = (q.state, q.code) else {
        return page(
            StatusCode::BAD_REQUEST,
            "Not connected",
            "This link is incomplete. Start again from t-org.",
        );
    };
    match s.core.finish_oauth(None, &state, &code).await {
        Ok(_) => page(
            StatusCode::OK,
            "Account connected",
            "You can close this window and choose which calendars to sync in t-org.",
        ),
        Err(torg_core::Error::Invalid(_)) => page(
            StatusCode::BAD_REQUEST,
            "Not connected",
            "This sign-in link is invalid or has expired. Start again from t-org.",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "OAuth sign-in failed");
            page(
                StatusCode::BAD_GATEWAY,
                "Not connected",
                "Sign-in failed. Please try again in a moment.",
            )
        }
    }
}

// ------------------------------------------------------------- admin config

pub async fn get_google_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
) -> ApiResult<axum::Json<torg_core::server_settings::GoogleOAuthSettings>> {
    Ok(axum::Json(s.core.google_oauth_settings(&a).await?))
}

pub async fn put_google_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
    Json(req): Json<torg_core::server_settings::GoogleOAuthInput>,
) -> ApiResult<axum::Json<torg_core::server_settings::GoogleOAuthSettings>> {
    Ok(axum::Json(s.core.set_google_oauth_settings(&a, req).await?))
}

pub async fn get_server_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
) -> ApiResult<axum::Json<torg_core::server_settings::ServerSettings>> {
    Ok(axum::Json(s.core.server_settings(&a).await?))
}

pub async fn put_server_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
    Json(req): Json<torg_core::server_settings::ServerSettings>,
) -> ApiResult<axum::Json<torg_core::server_settings::ServerSettings>> {
    Ok(axum::Json(s.core.set_server_settings(&a, req).await?))
}

pub async fn get_microsoft_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
) -> ApiResult<axum::Json<torg_core::server_settings::MicrosoftOAuthSettings>> {
    Ok(axum::Json(s.core.microsoft_oauth_settings(&a).await?))
}

pub async fn put_microsoft_settings(
    State(s): State<AppState>,
    crate::extract::Admin(a): crate::extract::Admin,
    Json(req): Json<torg_core::server_settings::MicrosoftOAuthInput>,
) -> ApiResult<axum::Json<torg_core::server_settings::MicrosoftOAuthSettings>> {
    Ok(axum::Json(
        s.core.set_microsoft_oauth_settings(&a, req).await?,
    ))
}
