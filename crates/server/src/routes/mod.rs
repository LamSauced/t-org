use axum::Router;
use axum::routing::{delete, get, post};

use crate::AppState;
use crate::error::ApiError;

mod admin;
mod auth;
mod chat;
mod me;
mod providers;

pub fn api() -> Router<AppState> {
    Router::new()
        .route("/health", get(auth::health))
        .route("/auth/login", post(auth::login))
        .route("/auth/register", post(auth::register))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/sessions", get(auth::list_sessions))
        .route("/auth/sessions/{id}", delete(auth::revoke_session))
        .route("/me", get(me::get_me).patch(me::update_me))
        .route("/me/password", post(me::change_password))
        .route(
            "/me/chat-settings",
            get(providers::get_chat_settings).put(providers::put_chat_settings),
        )
        .route("/providers", get(providers::list).post(providers::create))
        .route(
            "/providers/{id}",
            get(providers::get)
                .patch(providers::update)
                .delete(providers::delete),
        )
        .route("/providers/{id}/models", get(providers::models))
        .route("/tools", get(providers::tools))
        .route("/conversations", get(chat::list).post(chat::create))
        .route(
            "/conversations/{id}",
            get(chat::get).patch(chat::update).delete(chat::delete),
        )
        .route("/conversations/{id}/messages", post(chat::send))
        .route("/conversations/{id}/cancel", post(chat::cancel))
        .route(
            "/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route(
            "/admin/users/{id}",
            get(admin::get_user)
                .patch(admin::update_user)
                .delete(admin::delete_user),
        )
        .route(
            "/admin/invites",
            get(admin::list_invites).post(admin::create_invite),
        )
        .route("/admin/invites/{id}", delete(admin::delete_invite))
        .fallback(|| async { ApiError::NotFound })
}
