use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post};

use crate::AppState;
use crate::error::ApiError;

mod admin;
mod auth;
mod chat;
mod me;
mod organizer;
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
            "/calendars",
            get(organizer::list_calendars).post(organizer::create_calendar),
        )
        .route(
            "/calendars/{id}",
            patch(organizer::update_calendar).delete(organizer::delete_calendar),
        )
        .route(
            "/calendars/{id}/ics",
            get(organizer::export_ics)
                .post(organizer::import_ics)
                .layer(DefaultBodyLimit::max(torg_core::cal::ical::MAX_INPUT_BYTES)),
        )
        .route(
            "/events",
            get(organizer::list_events).post(organizer::create_event),
        )
        .route(
            "/events/{id}",
            get(organizer::get_item)
                .patch(organizer::update_event)
                .delete(organizer::delete_event),
        )
        .route(
            "/tasks",
            get(organizer::list_tasks).post(organizer::create_task),
        )
        .route(
            "/tasks/{id}",
            get(organizer::get_item)
                .patch(organizer::update_task)
                .delete(organizer::delete_task),
        )
        .route(
            "/notes",
            get(organizer::list_notes).post(organizer::create_note),
        )
        .route(
            "/notes/{id}",
            get(organizer::get_note)
                .patch(organizer::update_note)
                .delete(organizer::delete_note),
        )
        .route("/stream", get(organizer::stream))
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
