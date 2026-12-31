use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};

use crate::AppState;
use crate::error::ApiError;

mod admin;
mod auth;
mod chat;
mod email;
mod files;
mod me;
mod memory;
mod organizer;
mod providers;
mod push;
mod remote;
mod sync;
mod telegram;
mod tools;
mod workspace;

pub fn api() -> Router<AppState> {
    Router::new()
        .route("/health", get(auth::health))
        .route("/auth/login", post(auth::login))
        .route("/remote/pair", post(remote::pair))
        .route("/remote/pair/{id}", get(remote::pair_status))
        .route("/remote", get(remote::status))
        .route("/remote/pairings", post(remote::create_pairing))
        .route("/remote/pairings/pending", get(remote::pending))
        .route("/remote/pairings/{id}/decide", post(remote::decide))
        .route("/remote/devices", get(remote::devices))
        .route(
            "/remote/devices/{id}",
            patch(remote::rename_device).delete(remote::revoke_device),
        )
        .route(
            "/admin/remote",
            get(remote::get_settings).put(remote::put_settings),
        )
        .route(
            "/admin/telegram",
            get(telegram::get_settings).put(telegram::put_settings),
        )
        .route(
            "/telegram",
            get(telegram::status)
                .patch(telegram::update_link)
                .delete(telegram::unlink),
        )
        .route("/telegram/link", post(telegram::create_link))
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
        .route("/tools", get(tools::list))
        .route("/tools/{name}/prefs", put(tools::set_pref))
        .route("/mcp/servers", get(tools::list_mcp).post(tools::create_mcp))
        .route(
            "/mcp/servers/{id}",
            put(tools::update_mcp).delete(tools::delete_mcp),
        )
        .route("/mcp/servers/{id}/refresh", post(tools::refresh_mcp))
        .route(
            "/custom-tools",
            get(tools::list_custom).post(tools::create_custom),
        )
        .route(
            "/custom-tools/{id}",
            put(tools::update_custom).delete(tools::delete_custom),
        )
        .route("/custom-tools/{id}/test", post(tools::test_custom))
        .route(
            "/conversations/{id}/approvals/{call_id}",
            post(tools::decide),
        )
        .route("/memory/search", get(memory::search))
        .route(
            "/email/account",
            get(email::get_account)
                .put(email::put_account)
                .delete(email::delete_account),
        )
        .route("/email/account/test", post(email::test))
        .route(
            "/files",
            get(files::list)
                .post(files::upload)
                .layer(DefaultBodyLimit::max(
                    torg_core::files::MAX_FILE_BYTES + 64 * 1024,
                )),
        )
        .route("/files/{id}", get(files::download).delete(files::delete))
        .route("/workspace", get(workspace::get).put(workspace::put))
        .route("/workspace/entries", get(workspace::entries))
        .route("/workspace/versions", get(workspace::versions))
        .route("/workspace/versions/{id}", get(workspace::version_download))
        .route(
            "/workspace/versions/{id}/preview",
            get(workspace::version_preview),
        )
        .route(
            "/workspace/versions/{id}/restore",
            post(workspace::version_restore),
        )
        .route(
            "/workspace/file",
            get(workspace::download)
                .post(workspace::upload)
                .delete(workspace::delete)
                .layer(DefaultBodyLimit::max(
                    torg_core::files::MAX_FILE_BYTES + 64 * 1024,
                )),
        )
        .route("/email/batches", get(email::batches))
        .route("/email/batches/{id}", delete(email::discard))
        .route("/push/key", get(push::key))
        .route("/push/subscriptions", get(push::list).post(push::subscribe))
        .route("/push/subscriptions/{id}", delete(push::unsubscribe))
        .route("/push/test", post(push::test))
        .route(
            "/admin/embedding",
            get(memory::get_embedding).put(memory::put_embedding),
        )
        .route("/admin/embedding/test", post(memory::test_embedding))
        .route("/admin/memory", get(memory::status))
        .route("/admin/memory/rebuild", post(memory::rebuild))
        .route(
            "/admin/network",
            get(tools::get_network).put(tools::put_network),
        )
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
            "/sync/accounts",
            get(sync::list_accounts).post(sync::create_account),
        )
        .route(
            "/sync/accounts/{id}",
            patch(sync::update_account).delete(sync::delete_account),
        )
        .route("/sync/accounts/{id}/calendars", get(sync::remote_calendars))
        .route("/sync/accounts/{id}/links", post(sync::link))
        .route("/sync/accounts/{id}/sync", post(sync::sync_now))
        .route("/sync/links/{id}", delete(sync::unlink))
        .route("/sync/conflicts", get(sync::list_conflicts))
        .route("/sync/conflicts/{id}", delete(sync::dismiss_conflict))
        .route("/sync/conflicts/{id}/restore", post(sync::restore_conflict))
        .route("/sync/oauth/{provider}/start", post(sync::oauth_start))
        .route("/sync/oauth/{provider}/finish", post(sync::oauth_finish))
        .route("/sync/oauth/callback", get(sync::oauth_callback))
        .route(
            "/admin/oauth/google",
            get(sync::get_google_settings).put(sync::put_google_settings),
        )
        .route(
            "/admin/oauth/microsoft",
            get(sync::get_microsoft_settings).put(sync::put_microsoft_settings),
        )
        .route(
            "/admin/server",
            get(sync::get_server_settings).put(sync::put_server_settings),
        )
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
