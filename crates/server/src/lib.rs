//! t-org HTTP API. Used by the headless binary and embedded by the desktop app.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{Method, header};
use tokio::net::TcpListener;
use torg_core::Core;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub mod error;
pub mod extract;
mod limiter;
pub mod remote;
mod routes;

use limiter::LoginLimiter;

/// Bumped when the API changes incompatibly; the web app compares it with its
/// own (`ui/src/lib/version.ts`) and asks to update the older side.
pub const API_VERSION: u32 = 1;

#[derive(Clone)]
pub struct AppState {
    pub core: Core,
    limiter: Arc<LoginLimiter>,
}

impl AppState {
    pub fn new(core: Core) -> Self {
        Self {
            core,
            limiter: Arc::new(LoginLimiter::new(5, Duration::from_secs(15 * 60))),
        }
    }
}

pub fn router(state: AppState) -> Router {
    // Auth is a bearer token, never a cookie, so allowing any origin is safe and
    // lets the desktop/mobile shells and dev servers talk to the API.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);

    Router::new()
        .nest("/api", routes::api())
        .fallback(torg_remote::ui::serve)
        .layer(CompressionLayer::new())
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Serve until `shutdown` resolves. Also runs periodic maintenance tasks.
pub async fn serve(
    core: Core,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let maintenance = tokio::spawn(maintenance(core.clone()));
    let reminders = tokio::spawn(core.clone().run_reminder_scheduler());
    let sync = tokio::spawn(core.clone().run_sync_scheduler());
    let memory = tokio::spawn(core.clone().run_memory_indexer());
    let push = tokio::spawn(core.clone().run_push_sender());
    let telegram = tokio::spawn(core.clone().run_telegram_bridge());
    let state = AppState::new(core.clone());
    let remote = tokio::spawn(remote::run(core, router(state.clone())));
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    let res = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await;
    maintenance.abort();
    reminders.abort();
    sync.abort();
    memory.abort();
    push.abort();
    telegram.abort();
    remote.abort();
    res
}

async fn maintenance(core: Core) {
    let mut tick = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        tick.tick().await;
        match core.purge_expired_sessions().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(n, "purged expired sessions"),
            Err(e) => tracing::warn!(error = %e, "session purge failed"),
        }
        match core.purge_expired_email_drafts().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(n, "purged expired email drafts"),
            Err(e) => tracing::warn!(error = %e, "email draft purge failed"),
        }
    }
}
