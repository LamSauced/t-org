use std::convert::Infallible;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use serde::{Deserialize, Serialize};
use torg_core::agent::ApprovalRequest;
use torg_core::chat::{ChatMessage, Conversation, ConversationPatch, NewConversation};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Auth, IdPath, Json};

pub async fn list(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<Conversation>>> {
    Ok(axum::Json(s.core.list_conversations(&ctx).await?))
}

pub async fn create(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    body: axum::body::Bytes,
) -> ApiResult<impl IntoResponse> {
    // The body is optional: an empty POST creates a conversation with defaults.
    let new: NewConversation = if body.iter().all(u8::is_ascii_whitespace) {
        NewConversation::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::BadRequest(e.to_string()))?
    };
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_conversation(&ctx, new).await?),
    ))
}

#[derive(Serialize)]
pub struct ConversationDetail {
    #[serde(flatten)]
    conversation: Conversation,
    messages: Vec<ChatMessage>,
    /// A reply is currently being generated.
    active: bool,
    /// Tool calls in the running reply waiting for the user's approval.
    pending_approvals: Vec<ApprovalRequest>,
}

pub async fn get(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<ConversationDetail>> {
    let (conversation, messages) = s.core.get_conversation(&ctx, id).await?;
    Ok(axum::Json(ConversationDetail {
        conversation,
        messages,
        active: s.core.is_turn_active(id),
        pending_approvals: s.core.pending_approvals(&ctx, id),
    }))
}

pub async fn update(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(patch): Json<ConversationPatch>,
) -> ApiResult<axum::Json<Conversation>> {
    Ok(axum::Json(
        s.core.update_conversation(&ctx, id, patch).await?,
    ))
}

pub async fn delete(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_conversation(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SendMessage {
    text: String,
}

/// Send a message and stream the reply as Server-Sent Events. Each event's data
/// is a JSON `AgentEvent` (`{"type": "text", ...}`); the last is `done` or `error`.
/// If the client disconnects, generation continues and is saved.
pub async fn send(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<SendMessage>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let turn = s.core.start_turn(&ctx, id, req.text).await?;
    let stream = futures::stream::unfold(turn.events, |mut rx| async move {
        let ev = rx.recv().await?;
        let event = Event::default().json_data(&ev).unwrap_or_else(|_| {
            Event::default().data(r#"{"type":"error","message":"serialization failed"}"#)
        });
        Some((Ok(event), rx))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub async fn cancel(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.cancel_turn(&ctx, id)?;
    Ok(StatusCode::ACCEPTED)
}
