//! Remote access: settings (admins), paired devices and pairing.
//!
//! `POST /remote/pair` and `GET /remote/pair/{id}` are used by a device that
//! isn't signed in yet: they need a valid one-time code (or the device's own
//! key), and failed codes count against the same limiter as logins.

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use torg_core::remote::{
    PairOutcome, PairRequest, PairStatus, PairingInvite, PendingPairing, RemoteDevice,
    RemoteSettings, RemoteSettingsInput,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Admin, Auth, ClientIp, IdPath, Json, Query};

pub async fn get_settings(
    State(s): State<AppState>,
    Admin(a): Admin,
) -> ApiResult<axum::Json<RemoteSettings>> {
    Ok(axum::Json(s.core.remote_settings(&a).await?))
}

pub async fn put_settings(
    State(s): State<AppState>,
    Admin(a): Admin,
    Json(req): Json<RemoteSettingsInput>,
) -> ApiResult<axum::Json<RemoteSettings>> {
    Ok(axum::Json(s.core.set_remote_settings(&a, req).await?))
}

#[derive(Serialize)]
pub struct Status {
    /// Users may pair devices.
    enabled: bool,
}

pub async fn status(State(s): State<AppState>, Auth(_): Auth) -> ApiResult<axum::Json<Status>> {
    Ok(axum::Json(Status {
        enabled: s.core.remote_enabled().await?,
    }))
}

pub async fn create_pairing(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<PairingInvite>> {
    Ok(axum::Json(s.core.create_pairing(&ctx).await?))
}

pub async fn pending(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<PendingPairing>>> {
    Ok(axum::Json(s.core.pending_pairings(&ctx).await?))
}

#[derive(Deserialize)]
pub struct Decision {
    allow: bool,
}

pub async fn decide(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(d): Json<Decision>,
) -> ApiResult<StatusCode> {
    s.core.decide_pairing(&ctx, id, d.allow).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn devices(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<RemoteDevice>>> {
    Ok(axum::Json(s.core.remote_devices(&ctx).await?))
}

#[derive(Deserialize)]
pub struct Rename {
    name: String,
}

pub async fn rename_device(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(r): Json<Rename>,
) -> ApiResult<StatusCode> {
    s.core.rename_remote_device(&ctx, id, &r.name).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke_device(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.revoke_remote_device(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A device presents its pairing code.
pub async fn pair(
    State(s): State<AppState>,
    ClientIp(ip): ClientIp,
    remote: Option<axum::Extension<crate::extract::RemoteOrigin>>,
    Json(req): Json<PairRequest>,
) -> ApiResult<axum::Json<PairOutcome>> {
    if remote.is_some() {
        return Err(ApiError::Core(torg_core::Error::Forbidden));
    }
    let key = format!("pair|{}", ip.map(|i| i.to_string()).unwrap_or_default());
    if s.limiter.is_blocked(&key) {
        return Err(ApiError::TooManyRequests);
    }
    match s.core.redeem_pairing(req).await {
        Ok(out) => Ok(axum::Json(out)),
        Err(e) => {
            if matches!(e, torg_core::Error::Unauthorized) {
                s.limiter.record_failure(&key);
            }
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
pub struct StatusQuery {
    device_key: String,
}

/// The device that made a pairing request asks where it stands.
pub async fn pair_status(
    State(s): State<AppState>,
    remote: Option<axum::Extension<crate::extract::RemoteOrigin>>,
    IdPath(id): IdPath,
    Query(q): Query<StatusQuery>,
) -> ApiResult<axum::Json<PairStatus>> {
    if remote.is_some() {
        return Err(ApiError::Core(torg_core::Error::Forbidden));
    }
    Ok(axum::Json(s.core.pairing_status(id, &q.device_key).await?))
}
