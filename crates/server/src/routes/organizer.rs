use std::convert::Infallible;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use jiff::SignedDuration;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use torg_core::cal::When;
use torg_core::calendar::{
    Calendar, CalendarInput, EventInput, ImportReport, Item, Occurrence, TaskInput,
};
use torg_core::notes::{Note, NoteInput};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::extract::{Auth, IdPath, Json, Query};

// ---------------------------------------------------------------- calendars

pub async fn list_calendars(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> ApiResult<axum::Json<Vec<Calendar>>> {
    Ok(axum::Json(s.core.list_calendars(&ctx).await?))
}

pub async fn create_calendar(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<CalendarInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_calendar(&ctx, req).await?),
    ))
}

pub async fn update_calendar(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<CalendarInput>,
) -> ApiResult<axum::Json<Calendar>> {
    Ok(axum::Json(s.core.update_calendar(&ctx, id, req).await?))
}

pub async fn delete_calendar(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_calendar(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Download the calendar as an .ics file.
pub async fn export_ics(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<impl IntoResponse> {
    let text = s.core.export_ics(&ctx, id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"calendar.ics\"",
            ),
        ],
        text,
    ))
}

/// Import an .ics document (request body) into the calendar.
pub async fn import_ics(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    body: Bytes,
) -> ApiResult<axum::Json<ImportReport>> {
    let text = std::str::from_utf8(&body)
        .map_err(|_| ApiError::BadRequest("calendar data must be UTF-8".into()))?;
    Ok(axum::Json(s.core.import_ics(&ctx, id, text).await?))
}

// ------------------------------------------------------------------- events

#[derive(Deserialize)]
pub struct RangeQuery {
    /// Start of the range (user-zone time or date).
    from: String,
    /// End of the range; a date means through the end of that day.
    to: String,
    calendar_id: Option<uuid::Uuid>,
}

pub async fn list_events(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<RangeQuery>,
) -> ApiResult<axum::Json<Vec<Occurrence>>> {
    let settings = s.core.get_chat_settings(&ctx).await?;
    let (name, tz) = (settings.tz_name(), settings.tz());
    let parse = |v: &str| When::parse_input(v, &name).map_err(|e| ApiError::BadRequest(e.0));
    let (from, to) = (parse(&q.from)?, parse(&q.to)?);
    let from_ts = from
        .to_timestamp(&tz)
        .map_err(|e| ApiError::BadRequest(e.0))?;
    let mut to_ts = to
        .to_timestamp(&tz)
        .map_err(|e| ApiError::BadRequest(e.0))?;
    if to.is_date() {
        to_ts = to_ts
            .checked_add(SignedDuration::from_hours(24))
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    Ok(axum::Json(
        s.core
            .list_occurrences(&ctx, from_ts, to_ts, q.calendar_id)
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct OccurrenceQuery {
    /// Limit the change to one instance of a recurring event.
    occurrence: Option<When>,
}

pub async fn create_event(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<EventInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_event(&ctx, req).await?),
    ))
}

pub async fn get_item(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<Item>> {
    Ok(axum::Json(s.core.get_item(&ctx, id).await?))
}

pub async fn update_event(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Query(q): Query<OccurrenceQuery>,
    Json(req): Json<EventInput>,
) -> ApiResult<axum::Json<Item>> {
    Ok(axum::Json(
        s.core.update_event(&ctx, id, req, q.occurrence).await?,
    ))
}

pub async fn delete_event(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Query(q): Query<OccurrenceQuery>,
) -> ApiResult<StatusCode> {
    s.core.delete_event(&ctx, id, q.occurrence).await?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------------- tasks

#[derive(Deserialize)]
pub struct TaskQuery {
    #[serde(default)]
    include_completed: bool,
}

pub async fn list_tasks(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<TaskQuery>,
) -> ApiResult<axum::Json<Vec<Item>>> {
    Ok(axum::Json(
        s.core.list_tasks(&ctx, q.include_completed).await?,
    ))
}

pub async fn create_task(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<TaskInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_task(&ctx, req).await?),
    ))
}

pub async fn update_task(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<TaskInput>,
) -> ApiResult<axum::Json<Item>> {
    Ok(axum::Json(s.core.update_task(&ctx, id, req).await?))
}

pub async fn delete_task(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_task(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------------- notes

#[derive(Deserialize)]
pub struct NoteQuery {
    q: Option<String>,
    limit: Option<usize>,
}

pub async fn list_notes(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Query(q): Query<NoteQuery>,
) -> ApiResult<axum::Json<Vec<Note>>> {
    Ok(axum::Json(
        s.core
            .list_notes(&ctx, q.q.as_deref(), q.limit.unwrap_or(100))
            .await?,
    ))
}

pub async fn create_note(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    Json(req): Json<NoteInput>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        axum::Json(s.core.create_note(&ctx, req).await?),
    ))
}

pub async fn get_note(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<axum::Json<Note>> {
    Ok(axum::Json(s.core.get_note(&ctx, id).await?))
}

pub async fn update_note(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
    Json(req): Json<NoteInput>,
) -> ApiResult<axum::Json<Note>> {
    Ok(axum::Json(s.core.update_note(&ctx, id, req).await?))
}

pub async fn delete_note(
    State(s): State<AppState>,
    Auth(ctx): Auth,
    IdPath(id): IdPath,
) -> ApiResult<StatusCode> {
    s.core.delete_note(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- stream

/// Server-Sent Events for the signed-in user: reminders and change
/// notifications (`{"type":"reminder",...}`, `{"type":"changed","what":"calendar"}`).
/// If the client falls behind, it receives `{"type":"resync"}` and should reload.
pub async fn stream(
    State(s): State<AppState>,
    Auth(ctx): Auth,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = s.core.subscribe();
    let user = ctx.user_id();
    let events = futures::stream::unfold(rx, move |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) if ev.user_id == user => {
                    let event = Event::default()
                        .json_data(&ev.event)
                        .unwrap_or_else(|_| Event::default().data("{}"));
                    return Some((Ok(event), rx));
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => {
                    return Some((Ok(Event::default().data(r#"{"type":"resync"}"#)), rx));
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}
