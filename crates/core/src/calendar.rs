//! Calendars, events and tasks (stored as iCalendar-shaped items).
//!
//! Times given by users or the agent are strings parsed in the user's zone
//! (see [`When::parse_input`]). A recurring event is one stored item; editing a
//! single instance stores an *override* item with the same UID and a
//! RECURRENCE-ID, exactly as iCalendar/CalDAV represent it.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use torg_calendar::model::{ParsedCalendar, parse_calendar, write_calendar};
use torg_calendar::time::{IcalDuration, duration_between};
use torg_calendar::{Alarm, ItemData, ItemKind, When};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{ms_to_dt, now_ms, uuid_at};
use crate::reminders::ServerEvent;
use crate::{Core, Error, Result};

/// Instances returned by one range query.
pub const MAX_OCCURRENCES: usize = 2000;
/// All-day and floating items are placed in the viewer's zone, which can be up
/// to ±14h from UTC; stored spans are widened by this much.
const FLOATING_SLACK_SECS: i64 = 14 * 3600;
const MAX_ALARMS: usize = 10;

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Serialize)]
pub struct Calendar {
    pub id: Uuid,
    pub name: String,
    pub color: Option<String>,
    pub is_default: bool,
    /// Pull-only synced calendars can't be edited locally.
    pub read_only: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CalendarInput {
    pub name: Option<String>,
    /// `#RRGGBB`; empty string clears.
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: Uuid,
    pub calendar_id: Uuid,
    pub kind: ItemKind,
    #[serde(flatten)]
    pub data: ItemData,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// One instance of an event on the timeline.
#[derive(Debug, Clone, Serialize)]
pub struct Occurrence {
    /// The event (for instances of a recurring event: the series).
    pub event_id: Uuid,
    pub calendar_id: Uuid,
    /// Identifies this instance of a recurring event (its original start);
    /// pass it back to edit or delete just this instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<When>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub start: When,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<When>,
    pub all_day: bool,
    /// The start as an instant (all-day/floating values placed in the viewer's zone).
    pub starts_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<Timestamp>,
    pub recurring: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip)]
    sort_key: i64,
}

/// Fields for creating or changing an event. Times are strings in the user's
/// zone. On update, omitted fields are unchanged and `""` clears optional ones.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EventInput {
    pub calendar_id: Option<Uuid>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub duration_minutes: Option<i64>,
    /// RRULE value, e.g. `FREQ=WEEKLY;BYDAY=MO`.
    pub rrule: Option<String>,
    /// Replaces all reminders.
    pub reminders: Option<Vec<Alarm>>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TaskInput {
    pub calendar_id: Option<Uuid>,
    pub summary: Option<String>,
    pub description: Option<String>,
    /// Due date/time; `""` clears.
    pub due: Option<String>,
    /// 1 (highest) - 9; 0 clears.
    pub priority: Option<u8>,
    pub reminders: Option<Vec<Alarm>>,
    pub completed: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub created: usize,
    pub updated: usize,
    pub skipped: Vec<String>,
}

// ---------------------------------------------------------------- helpers

pub(crate) fn cal_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Calendar> {
    Ok(Calendar {
        id: uuid_at(r, 0)?,
        name: r.get(1)?,
        color: r.get(2)?,
        is_default: r.get(3)?,
        created_at: ms_to_dt(r.get(4)?),
        updated_at: ms_to_dt(r.get(5)?),
        read_only: r.get(6)?,
    })
}

pub(crate) const CAL_COLS: &str = "id, name, color, is_default, created_at, updated_at, read_only";
pub(crate) const ITEM_COLS: &str = "id, calendar_id, kind, data, created_at, updated_at";

fn parse_kind(s: &str) -> rusqlite::Result<ItemKind> {
    match s {
        "event" => Ok(ItemKind::Event),
        "task" => Ok(ItemKind::Task),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("unknown item kind {other:?}").into(),
        )),
    }
}

pub(crate) fn item_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    let data: String = r.get(3)?;
    Ok(Item {
        id: uuid_at(r, 0)?,
        calendar_id: uuid_at(r, 1)?,
        kind: parse_kind(&r.get::<_, String>(2)?)?,
        data: serde_json::from_str(&data).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
        })?,
        created_at: ms_to_dt(r.get(4)?),
        updated_at: ms_to_dt(r.get(5)?),
    })
}

fn clean_text(v: &str, field: &str, max: usize) -> Result<String> {
    let v = v.trim();
    if v.chars().count() > max {
        return Err(Error::invalid(format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(v.to_owned())
}

/// `None` = unchanged, `Some(None)` = clear, `Some(Some(x))` = set.
fn optional_text(v: Option<&str>, field: &str, max: usize) -> Result<Option<Option<String>>> {
    v.map(|s| clean_text(s, field, max).map(|s| (!s.is_empty()).then_some(s)))
        .transpose()
}

fn clean_color(c: &str) -> Result<Option<String>> {
    let c = c.trim();
    if c.is_empty() {
        return Ok(None);
    }
    let ok = c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if !ok {
        return Err(Error::invalid("color must look like #3366ff"));
    }
    Ok(Some(c.to_ascii_lowercase()))
}

fn parse_time(s: &str, tz: &str) -> Result<When> {
    When::parse_input(s, tz).map_err(|e| Error::invalid(e.0))
}

fn validate_alarms(alarms: &[Alarm]) -> Result<()> {
    if alarms.len() > MAX_ALARMS {
        return Err(Error::invalid(format!(
            "at most {MAX_ALARMS} reminders per item"
        )));
    }
    alarms
        .iter()
        .try_for_each(|a| a.validate().map_err(Error::invalid))
}

fn validate_status(kind: ItemKind, s: &str) -> Result<String> {
    let s = s.trim().to_ascii_uppercase();
    let ok = match kind {
        ItemKind::Event => ["TENTATIVE", "CONFIRMED", "CANCELLED"].contains(&s.as_str()),
        ItemKind::Task => {
            ["NEEDS-ACTION", "IN-PROCESS", "COMPLETED", "CANCELLED"].contains(&s.as_str())
        }
    };
    if ok {
        Ok(s)
    } else {
        Err(Error::invalid(format!("invalid status {s:?}")))
    }
}

/// Length of an event (end - start), zero/one day if it has no end.
pub(crate) fn event_length(d: &ItemData, tz: &TimeZone) -> IcalDuration {
    match (&d.start, &d.end) {
        (Some(s), Some(e)) => duration_between(s, e, tz).unwrap_or_default(),
        (Some(When::Date(_)), None) => IcalDuration {
            negative: false,
            days: 1,
            seconds: 0,
        },
        _ => IcalDuration::default(),
    }
}

/// Validate an item's internal consistency.
fn validate_item(kind: ItemKind, d: &ItemData) -> Result<()> {
    if d.summary.trim().is_empty() {
        return Err(Error::invalid("a title (summary) is required"));
    }
    if kind == ItemKind::Event && d.start.is_none() {
        return Err(Error::invalid("an event needs a start"));
    }
    if let (Some(s), Some(e)) = (&d.start, &d.end) {
        if s.is_date() != e.is_date() {
            return Err(Error::invalid(
                "start and end must both be dates or both be times",
            ));
        }
        let (a, b) = (
            s.to_timestamp(&TimeZone::UTC),
            e.to_timestamp(&TimeZone::UTC),
        );
        if let (Ok(a), Ok(b)) = (a, b)
            && b < a
        {
            return Err(Error::invalid("end is before start"));
        }
    }
    if d.rrule.is_some() || !d.rdates.is_empty() || !d.exdates.is_empty() {
        let Some(rec) = d.recurrence() else {
            return Err(Error::invalid("a repeating item needs a start"));
        };
        rec.validate().map_err(|e| Error::invalid(e.to_string()))?;
    }
    validate_alarms(&d.alarms)
}

/// Conservative [start, end] bounds (unix seconds) of all instances.
fn compute_span(kind: ItemKind, d: &ItemData) -> (Option<i64>, Option<i64>) {
    let utc = TimeZone::UTC;
    let anchor = match kind {
        ItemKind::Event => d.start.as_ref(),
        ItemKind::Task => d.due.as_ref().or(d.start.as_ref()),
    };
    let Some(anchor) = anchor else {
        return (None, None);
    };
    let slack = if matches!(anchor, When::Zoned { .. }) {
        0
    } else {
        FLOATING_SLACK_SECS
    };
    let Ok(first) = anchor.to_timestamp(&utc) else {
        return (None, None);
    };
    let length = if kind == ItemKind::Event {
        event_length(d, &utc).approx_seconds().max(0) + 86_400
    } else {
        86_400
    };
    if kind == ItemKind::Event
        && d.is_recurring()
        && let Some(rec) = d.recurrence()
    {
        return match rec.first(torg_calendar::recurrence::MAX_INSTANCES) {
            Ok(v) if v.len() < torg_calendar::recurrence::MAX_INSTANCES => {
                let lo = v
                    .iter()
                    .filter_map(|w| w.to_timestamp(&utc).ok())
                    .min()
                    .unwrap_or(first);
                let hi = v
                    .iter()
                    .filter_map(|w| w.to_timestamp(&utc).ok())
                    .max()
                    .unwrap_or(first);
                (
                    Some(lo.as_second().min(first.as_second()) - slack),
                    Some(hi.as_second() + length + slack),
                )
            }
            _ => (Some(first.as_second() - slack), None),
        };
    }
    (
        Some(first.as_second() - slack),
        Some(first.as_second() + length + slack),
    )
}

fn is_done(kind: ItemKind, d: &ItemData) -> bool {
    kind == ItemKind::Task
        && (d.completed.is_some()
            || matches!(d.status.as_deref(), Some("COMPLETED") | Some("CANCELLED")))
}

/// Insert or replace an item row, recomputing derived columns.
/// Next value of the local change counter (sync uses it to find local edits).
pub(crate) fn next_rev(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "UPDATE counters SET value = value + 1 WHERE name = 'item_rev' RETURNING value",
        [],
        |r| r.get(0),
    )?)
}

/// Remember that `uid` was deleted from a synced calendar so the deletion is
/// pushed to the server. No-op for calendars without a sync link, or if other
/// items with that UID remain.
pub(crate) fn record_deletion(conn: &Connection, calendar_id: Uuid, uid: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO cal_tombstones (calendar_id, uid, deleted_at)
         SELECT ?1, ?2, ?3
         WHERE EXISTS (SELECT 1 FROM sync_links WHERE calendar_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM cal_items WHERE calendar_id = ?1 AND uid = ?2)",
        params![calendar_id.to_string(), uid, now_ms()],
    )?;
    Ok(())
}

pub(crate) fn ensure_writable(conn: &Connection, calendar_id: Uuid) -> Result<()> {
    let ro: bool = conn
        .query_row(
            "SELECT read_only FROM calendars WHERE id = ?1",
            [calendar_id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    if ro {
        Err(Error::conflict(
            "this calendar is read-only (it is synced in pull-only mode)",
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn store_item(
    conn: &Connection,
    user_id: Uuid,
    calendar_id: Uuid,
    kind: ItemKind,
    id: Uuid,
    data: &ItemData,
) -> Result<Item> {
    let (span_start, span_end) = compute_span(kind, data);
    let json = serde_json::to_string(data).map_err(|e| Error::Internal(e.into()))?;
    let now = now_ms();
    let rev = next_rev(conn)?;
    conn.execute(
        "DELETE FROM cal_tombstones WHERE calendar_id = ?1 AND uid = ?2",
        params![calendar_id.to_string(), data.uid],
    )?;
    conn.execute(
        "INSERT INTO cal_items (id, user_id, calendar_id, kind, uid, recurrence_id, summary, data, span_start, span_end,
                                has_alarms, done, created_at, updated_at, rev)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14)
         ON CONFLICT (id) DO UPDATE SET calendar_id = ?3, uid = ?5, recurrence_id = ?6, summary = ?7, data = ?8,
             span_start = ?9, span_end = ?10, has_alarms = ?11, done = ?12, updated_at = ?13, rev = ?14",
        params![
            id.to_string(),
            user_id.to_string(),
            calendar_id.to_string(),
            kind.as_str(),
            data.uid,
            data.recurrence_id.as_ref().map(ToString::to_string),
            data.summary,
            json,
            span_start,
            span_end,
            !data.alarms.is_empty(),
            is_done(kind, data),
            now,
            rev
        ],
    )
    .map_err(|e| {
        if crate::error::is_unique_violation(&e) {
            Error::conflict("an item with this UID already exists in the calendar")
        } else {
            e.into()
        }
    })?;
    Ok(conn.query_row(
        &format!("SELECT {ITEM_COLS} FROM cal_items WHERE id = ?1"),
        [id.to_string()],
        item_from_row,
    )?)
}

pub(crate) fn get_owned_item(
    conn: &Connection,
    user_id: Uuid,
    id: Uuid,
    kind: Option<ItemKind>,
) -> Result<Item> {
    let item = conn
        .query_row(
            &format!("SELECT {ITEM_COLS} FROM cal_items WHERE id = ?1 AND user_id = ?2"),
            params![id.to_string(), user_id.to_string()],
            item_from_row,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    match kind {
        Some(k) if k != item.kind => Err(Error::NotFound),
        _ => Ok(item),
    }
}

pub(crate) fn owned_calendar(conn: &Connection, user_id: Uuid, id: Uuid) -> Result<Calendar> {
    conn.query_row(
        &format!("SELECT {CAL_COLS} FROM calendars WHERE id = ?1 AND user_id = ?2"),
        params![id.to_string(), user_id.to_string()],
        cal_from_row,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// The user's default calendar, created on first use.
pub(crate) fn default_calendar(conn: &Connection, user_id: Uuid) -> Result<Calendar> {
    let found = conn
        .query_row(
            &format!(
                "SELECT {CAL_COLS} FROM calendars WHERE user_id = ?1 ORDER BY is_default DESC, created_at LIMIT 1"
            ),
            [user_id.to_string()],
            cal_from_row,
        )
        .optional()?;
    if let Some(c) = found {
        return Ok(c);
    }
    let id = Uuid::now_v7();
    let now = now_ms();
    conn.execute(
        "INSERT INTO calendars (id, user_id, name, color, is_default, created_at, updated_at)
         VALUES (?1, ?2, 'Personal', NULL, 1, ?3, ?3)",
        params![id.to_string(), user_id.to_string(), now],
    )?;
    owned_calendar(conn, user_id, id)
}

fn resolve_calendar(conn: &Connection, user_id: Uuid, id: Option<Uuid>) -> Result<Calendar> {
    match id {
        Some(id) => {
            owned_calendar(conn, user_id, id).map_err(|_| Error::invalid("unknown calendar_id"))
        }
        None => default_calendar(conn, user_id),
    }
}

/// Override keys `(calendar_id, uid) -> {recurrence-id}` for a user.
pub(crate) fn override_keys(
    conn: &Connection,
    user_id: Uuid,
) -> Result<HashMap<(Uuid, String), HashSet<String>>> {
    let mut stmt = conn.prepare(
        "SELECT calendar_id, uid, recurrence_id FROM cal_items WHERE user_id = ?1 AND recurrence_id IS NOT NULL",
    )?;
    let rows = stmt.query_map([user_id.to_string()], |r| {
        Ok((
            uuid_at(r, 0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut map: HashMap<(Uuid, String), HashSet<String>> = HashMap::new();
    for row in rows {
        let (cal, uid, rid) = row?;
        map.entry((cal, uid)).or_default().insert(rid);
    }
    Ok(map)
}

fn occurrence_of(
    item: &Item,
    event_id: Uuid,
    start: When,
    rid: Option<When>,
    tz: &TimeZone,
) -> Option<Occurrence> {
    let length = event_length(&item.data, tz);
    let end = item.data.end.as_ref().and(start.add(&length).ok());
    let starts_at = start.to_timestamp(tz).ok()?;
    let ends_at = end.as_ref().and_then(|e| e.to_timestamp(tz).ok());
    Some(Occurrence {
        event_id,
        calendar_id: item.calendar_id,
        occurrence: rid,
        summary: item.data.summary.clone(),
        location: item.data.location.clone(),
        all_day: start.is_date(),
        sort_key: starts_at.as_second(),
        starts_at,
        ends_at,
        start,
        end,
        recurring: item.data.is_recurring() || item.data.recurrence_id.is_some(),
        status: item.data.status.clone(),
    })
}

/// Instance end as an instant (zero-length events end at their start).
fn instance_end(start: &When, length: &IcalDuration, tz: &TimeZone) -> Option<Timestamp> {
    start.add(length).ok()?.to_timestamp(tz).ok()
}

// ------------------------------------------------------------------ service

impl Core {
    pub(crate) async fn user_tz(&self, ctx: &UserCtx) -> Result<(String, TimeZone)> {
        let s = self.get_chat_settings(ctx).await?;
        Ok((s.tz_name(), s.tz()))
    }

    fn changed(&self, ctx: &UserCtx, what: &'static str) {
        self.publish(ctx.user_id(), ServerEvent::Changed { what });
    }

    // ---- calendars

    pub async fn list_calendars(&self, ctx: &UserCtx) -> Result<Vec<Calendar>> {
        let uid = ctx.user_id();
        self.db()
            .write(move |c| {
                default_calendar(c, uid)?;
                let mut stmt = c.prepare(&format!(
                    "SELECT {CAL_COLS} FROM calendars WHERE user_id = ?1 ORDER BY is_default DESC, name COLLATE NOCASE"
                ))?;
                let rows = stmt.query_map([uid.to_string()], cal_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn create_calendar(&self, ctx: &UserCtx, input: CalendarInput) -> Result<Calendar> {
        let name = clean_text(input.name.as_deref().unwrap_or(""), "name", 100)?;
        if name.is_empty() {
            return Err(Error::invalid("calendar name is required"));
        }
        let color = input
            .color
            .as_deref()
            .map(clean_color)
            .transpose()?
            .flatten();
        let uid = ctx.user_id();
        let cal = self
            .db()
            .write(move |c| {
                let id = Uuid::now_v7();
                let now = now_ms();
                c.execute(
                    "INSERT INTO calendars (id, user_id, name, color, is_default, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
                    params![id.to_string(), uid.to_string(), name, color, now],
                )?;
                owned_calendar(c, uid, id)
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(cal)
    }

    pub async fn update_calendar(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        input: CalendarInput,
    ) -> Result<Calendar> {
        let name = input
            .name
            .as_deref()
            .map(|n| clean_text(n, "name", 100))
            .transpose()?;
        if name.as_deref() == Some("") {
            return Err(Error::invalid("calendar name cannot be empty"));
        }
        let color = input.color.as_deref().map(clean_color).transpose()?;
        let uid = ctx.user_id();
        let cal = self
            .db()
            .write(move |c| {
                owned_calendar(c, uid, id)?;
                if let Some(n) = name {
                    c.execute(
                        "UPDATE calendars SET name = ?2 WHERE id = ?1",
                        params![id.to_string(), n],
                    )?;
                }
                if let Some(col) = color {
                    c.execute(
                        "UPDATE calendars SET color = ?2 WHERE id = ?1",
                        params![id.to_string(), col],
                    )?;
                }
                c.execute(
                    "UPDATE calendars SET updated_at = ?2 WHERE id = ?1",
                    params![id.to_string(), now_ms()],
                )?;
                owned_calendar(c, uid, id)
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(cal)
    }

    /// Delete a calendar and everything in it.
    pub async fn delete_calendar(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id();
        self.db()
            .write(move |c| {
                let cal = owned_calendar(c, uid, id)?;
                let tx = c.transaction()?;
                tx.execute("DELETE FROM calendars WHERE id = ?1", [id.to_string()])?;
                if cal.is_default {
                    // Promote another calendar, if any.
                    tx.execute(
                        "UPDATE calendars SET is_default = 1 WHERE id = (
                             SELECT id FROM calendars WHERE user_id = ?1 ORDER BY created_at LIMIT 1)",
                        [uid.to_string()],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(())
    }

    // ---- events

    pub async fn get_item(&self, ctx: &UserCtx, id: Uuid) -> Result<Item> {
        let uid = ctx.user_id();
        self.db()
            .read(move |c| get_owned_item(c, uid, id, None))
            .await
    }

    pub async fn create_event(&self, ctx: &UserCtx, input: EventInput) -> Result<Item> {
        let (tz_name, _) = self.user_tz(ctx).await?;
        let summary = clean_text(input.summary.as_deref().unwrap_or(""), "summary", 500)?;
        let start = parse_time(
            input
                .start
                .as_deref()
                .ok_or_else(|| Error::invalid("start is required"))?,
            &tz_name,
        )?;
        let end = match (
            input.end.as_deref().filter(|e| !e.trim().is_empty()),
            input.duration_minutes,
        ) {
            (Some(e), _) => parse_time(e, &tz_name)?,
            (None, Some(m)) if m >= 0 && !start.is_date() => start
                .add(&IcalDuration::from_minutes(m))
                .map_err(|e| Error::invalid(e.0))?,
            (None, Some(_)) if start.is_date() => {
                return Err(Error::invalid(
                    "all-day events take an end date, not duration_minutes",
                ));
            }
            (None, Some(_)) => return Err(Error::invalid("duration_minutes must be positive")),
            (None, None) if start.is_date() => start
                .add(&IcalDuration {
                    negative: false,
                    days: 1,
                    seconds: 0,
                })
                .map_err(|e| Error::invalid(e.0))?,
            (None, None) => start
                .add(&IcalDuration::from_minutes(60))
                .map_err(|e| Error::invalid(e.0))?,
        };
        let mut data = ItemData {
            uid: format!("{}@t-org", Uuid::now_v7()),
            summary,
            description: optional_text(input.description.as_deref(), "description", 20_000)?
                .flatten(),
            location: optional_text(input.location.as_deref(), "location", 500)?.flatten(),
            start: Some(start),
            end: Some(end),
            rrule: input
                .rrule
                .map(|r| r.trim().trim_start_matches("RRULE:").to_owned())
                .filter(|r| !r.is_empty()),
            alarms: input.reminders.unwrap_or_default(),
            ..Default::default()
        };
        if let Some(s) = input.status {
            data.status = Some(validate_status(ItemKind::Event, &s)?);
        }
        validate_item(ItemKind::Event, &data)?;
        let uid = ctx.user_id();
        let item = self
            .db()
            .write(move |c| {
                let cal = resolve_calendar(c, uid, input.calendar_id)?;
                ensure_writable(c, cal.id)?;
                store_item(c, uid, cal.id, ItemKind::Event, Uuid::now_v7(), &data)
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(item)
    }

    /// Change an event. With `occurrence`, only that instance of a recurring
    /// event changes (stored as an override); otherwise the whole series.
    pub async fn update_event(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        input: EventInput,
        occurrence: Option<When>,
    ) -> Result<Item> {
        let (tz_name, tz) = self.user_tz(ctx).await?;
        let uid = ctx.user_id();
        let item = self
            .db()
            .write(move |c| {
                let master = get_owned_item(c, uid, id, Some(ItemKind::Event))?;
                ensure_writable(c, master.calendar_id)?;
                let tx = c.transaction()?;
                let (target_id, mut data) = match &occurrence {
                    None => (master.id, master.data.clone()),
                    Some(occ) => {
                        if input.rrule.is_some() {
                            return Err(Error::invalid("the repeat rule can only be changed for the whole series"));
                        }
                        override_target(&tx, &master, occ, &tz)?
                    }
                };
                apply_event_input(&mut data, &input, &tz_name)?;
                data.sequence += 1;
                validate_item(ItemKind::Event, &data)?;
                let cal_id = match (input.calendar_id, &occurrence) {
                    (Some(_), Some(_)) => return Err(Error::invalid("move the whole series, not one instance")),
                    (Some(cal), None) => owned_calendar(&tx, uid, cal).map_err(|_| Error::invalid("unknown calendar_id"))?.id,
                    (None, _) => master.calendar_id,
                };
                if cal_id != master.calendar_id {
                    ensure_writable(&tx, cal_id)?;
                    // Move the whole UID group (overrides too); re-store each so it gets a new rev.
                    let mut stmt = tx.prepare(&format!(
                        "SELECT {ITEM_COLS} FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id IS NOT NULL"
                    ))?;
                    let overrides: Vec<Item> = stmt
                        .query_map(params![master.calendar_id.to_string(), master.data.uid], item_from_row)?
                        .collect::<rusqlite::Result<_>>()?;
                    drop(stmt);
                    for o in overrides {
                        store_item(&tx, uid, cal_id, ItemKind::Event, o.id, &o.data)?;
                    }
                }
                let item = store_item(&tx, uid, cal_id, ItemKind::Event, target_id, &data)?;
                if cal_id != master.calendar_id {
                    record_deletion(&tx, master.calendar_id, &master.data.uid)?;
                }
                tx.commit()?;
                Ok(item)
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(item)
    }

    /// Delete an event. With `occurrence`, only that instance is removed
    /// (added as an EXDATE to the series).
    pub async fn delete_event(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        occurrence: Option<When>,
    ) -> Result<()> {
        let uid = ctx.user_id();
        let (_, tz) = self.user_tz(ctx).await?;
        self.db()
            .write(move |c| {
                let item = get_owned_item(c, uid, id, Some(ItemKind::Event))?;
                ensure_writable(c, item.calendar_id)?;
                let tx = c.transaction()?;
                match occurrence {
                    None => {
                        tx.execute(
                            "DELETE FROM cal_items WHERE calendar_id = ?1 AND uid = ?2",
                            params![item.calendar_id.to_string(), item.data.uid],
                        )?;
                        record_deletion(&tx, item.calendar_id, &item.data.uid)?;
                    }
                    Some(occ) => {
                        if item.data.recurrence_id.is_some() || !item.data.is_recurring() {
                            return Err(Error::invalid("occurrence only applies to recurring events"));
                        }
                        ensure_instance(&tx, &item, &occ, &tz)?;
                        tx.execute(
                            "DELETE FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id = ?3",
                            params![item.calendar_id.to_string(), item.data.uid, occ.to_string()],
                        )?;
                        let mut data = item.data.clone();
                        if !data.exdates.contains(&occ) {
                            data.exdates.push(occ);
                        }
                        data.sequence += 1;
                        store_item(&tx, uid, item.calendar_id, ItemKind::Event, item.id, &data)?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.changed(ctx, "calendar");
        Ok(())
    }

    /// Event instances overlapping `[from, to)`, sorted by start.
    pub async fn list_occurrences(
        &self,
        ctx: &UserCtx,
        from: Timestamp,
        to: Timestamp,
        calendar_id: Option<Uuid>,
    ) -> Result<Vec<Occurrence>> {
        if to <= from {
            return Err(Error::invalid(
                "the end of the range must be after its start",
            ));
        }
        let (_, tz) = self.user_tz(ctx).await?;
        let uid = ctx.user_id();
        self.db()
            .read(move |c| {
                let mut sql = format!(
                    "SELECT {ITEM_COLS} FROM cal_items WHERE user_id = ?1 AND kind = 'event'
                     AND span_start < ?2 AND (span_end IS NULL OR span_end > ?3)"
                );
                if calendar_id.is_some() {
                    sql.push_str(" AND calendar_id = ?4");
                }
                let mut stmt = c.prepare(&sql)?;
                let cal = calendar_id.map(|c| c.to_string()).unwrap_or_default();
                let rows: Vec<Item> = if calendar_id.is_some() {
                    stmt.query_map(
                        params![uid.to_string(), to.as_second(), from.as_second(), cal],
                        item_from_row,
                    )?
                    .collect::<rusqlite::Result<_>>()?
                } else {
                    stmt.query_map(
                        params![uid.to_string(), to.as_second(), from.as_second()],
                        item_from_row,
                    )?
                    .collect::<rusqlite::Result<_>>()?
                };
                let overrides = override_keys(c, uid)?;
                let mut out = Vec::new();
                let mut master_ids: HashMap<(Uuid, String), Uuid> = HashMap::new();
                for item in &rows {
                    if item.data.recurrence_id.is_none() {
                        master_ids.insert((item.calendar_id, item.data.uid.clone()), item.id);
                    }
                }
                for item in &rows {
                    let length = event_length(&item.data, &tz);
                    let Some(start) = &item.data.start else {
                        continue;
                    };
                    if let Some(rid) = &item.data.recurrence_id {
                        // An edited instance: shown where it now is.
                        let series =
                            match master_ids.get(&(item.calendar_id, item.data.uid.clone())) {
                                Some(id) => *id,
                                None => find_master(c, item)?.unwrap_or(item.id),
                            };
                        if overlaps(start, &length, from, to, &tz)
                            && let Some(o) =
                                occurrence_of(item, series, start.clone(), Some(rid.clone()), &tz)
                        {
                            out.push(o);
                        }
                        continue;
                    }
                    if !item.data.is_recurring() {
                        if overlaps(start, &length, from, to, &tz)
                            && let Some(o) = occurrence_of(item, item.id, start.clone(), None, &tz)
                        {
                            out.push(o);
                        }
                        continue;
                    }
                    let rec = item
                        .data
                        .recurrence()
                        .expect("recurring items have a start");
                    let lead =
                        jiff::SignedDuration::from_secs(length.approx_seconds().max(0) + 86_400);
                    let lo = from.checked_sub(lead).unwrap_or(from);
                    let instances = rec
                        .between(lo, to, &tz, MAX_OCCURRENCES)
                        .map_err(|e| Error::invalid(format!("{}: {e}", item.data.summary)))?;
                    let skip = overrides.get(&(item.calendar_id, item.data.uid.clone()));
                    for inst in instances {
                        if skip.is_some_and(|s| s.contains(&inst.to_string())) {
                            continue;
                        }
                        if overlaps(&inst, &length, from, to, &tz)
                            && let Some(o) =
                                occurrence_of(item, item.id, inst.clone(), Some(inst), &tz)
                        {
                            out.push(o);
                        }
                    }
                }
                out.sort_by_key(|o| o.sort_key);
                out.truncate(MAX_OCCURRENCES);
                Ok(out)
            })
            .await
    }

    // ---- tasks

    pub async fn list_tasks(&self, ctx: &UserCtx, include_done: bool) -> Result<Vec<Item>> {
        let uid = ctx.user_id();
        self.db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {ITEM_COLS} FROM cal_items WHERE user_id = ?1 AND kind = 'task' AND (?2 OR done = 0)
                     ORDER BY done, span_start IS NULL, span_start, created_at"
                ))?;
                let rows = stmt.query_map(params![uid.to_string(), include_done], item_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    pub async fn create_task(&self, ctx: &UserCtx, input: TaskInput) -> Result<Item> {
        let (tz_name, _) = self.user_tz(ctx).await?;
        let mut data = ItemData {
            uid: format!("{}@t-org", Uuid::now_v7()),
            status: Some("NEEDS-ACTION".into()),
            ..Default::default()
        };
        apply_task_input(&mut data, &input, &tz_name)?;
        validate_item(ItemKind::Task, &data)?;
        let uid = ctx.user_id();
        let item = self
            .db()
            .write(move |c| {
                let cal = resolve_calendar(c, uid, input.calendar_id)?;
                ensure_writable(c, cal.id)?;
                store_item(c, uid, cal.id, ItemKind::Task, Uuid::now_v7(), &data)
            })
            .await?;
        self.changed(ctx, "tasks");
        Ok(item)
    }

    pub async fn update_task(&self, ctx: &UserCtx, id: Uuid, input: TaskInput) -> Result<Item> {
        let (tz_name, _) = self.user_tz(ctx).await?;
        let uid = ctx.user_id();
        let item = self
            .db()
            .write(move |c| {
                let item = get_owned_item(c, uid, id, Some(ItemKind::Task))?;
                ensure_writable(c, item.calendar_id)?;
                let mut data = item.data.clone();
                apply_task_input(&mut data, &input, &tz_name)?;
                data.sequence += 1;
                validate_item(ItemKind::Task, &data)?;
                let cal_id = match input.calendar_id {
                    Some(cal) => {
                        owned_calendar(c, uid, cal)
                            .map_err(|_| Error::invalid("unknown calendar_id"))?
                            .id
                    }
                    None => item.calendar_id,
                };
                ensure_writable(c, cal_id)?;
                let stored = store_item(c, uid, cal_id, ItemKind::Task, id, &data)?;
                if cal_id != item.calendar_id {
                    record_deletion(c, item.calendar_id, &item.data.uid)?;
                }
                Ok(stored)
            })
            .await?;
        self.changed(ctx, "tasks");
        Ok(item)
    }

    pub async fn delete_task(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id();
        self.db()
            .write(move |c| {
                let item = get_owned_item(c, uid, id, Some(ItemKind::Task))?;
                ensure_writable(c, item.calendar_id)?;
                c.execute("DELETE FROM cal_items WHERE id = ?1", [id.to_string()])?;
                record_deletion(c, item.calendar_id, &item.data.uid)?;
                Ok(())
            })
            .await?;
        self.changed(ctx, "tasks");
        Ok(())
    }

    // ---- import / export

    /// Import an iCalendar document into a calendar. Items are matched by UID
    /// (and RECURRENCE-ID): existing ones are updated, new ones created.
    pub async fn import_ics(
        &self,
        ctx: &UserCtx,
        calendar_id: Uuid,
        text: &str,
    ) -> Result<ImportReport> {
        let ParsedCalendar {
            items, mut skipped, ..
        } = parse_calendar(text).map_err(|e| Error::invalid(e.0))?;
        let uid = ctx.user_id();
        let report = self
            .db()
            .write(move |c| {
                owned_calendar(c, uid, calendar_id)?;
                ensure_writable(c, calendar_id)?;
                let tx = c.transaction()?;
                let (mut created, mut updated) = (0, 0);
                for (kind, mut data) in items {
                    if kind == ItemKind::Event && data.start.is_none() {
                        skipped.push(format!("event {}: no start", data.uid));
                        continue;
                    }
                    if data.summary.trim().is_empty() {
                        data.summary = "(untitled)".into();
                    }
                    data.alarms.truncate(MAX_ALARMS);
                    data.alarms.retain(|a| a.validate().is_ok());
                    if let Err(e) = validate_item(kind, &data) {
                        skipped.push(format!("{} {}: {e}", kind.as_str(), data.uid));
                        continue;
                    }
                    let existing: Option<(String, String)> = tx
                        .query_row(
                            "SELECT id, kind FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND IFNULL(recurrence_id, '') = ?3",
                            params![
                                calendar_id.to_string(),
                                data.uid,
                                data.recurrence_id.as_ref().map(ToString::to_string).unwrap_or_default()
                            ],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let id = match existing {
                        Some((id, k)) if k == kind.as_str() => {
                            updated += 1;
                            Uuid::parse_str(&id).map_err(|e| Error::Internal(e.into()))?
                        }
                        Some(_) => {
                            skipped.push(format!("{}: UID already used by another kind of item", data.uid));
                            continue;
                        }
                        None => {
                            created += 1;
                            Uuid::now_v7()
                        }
                    };
                    store_item(&tx, uid, calendar_id, kind, id, &data)?;
                }
                tx.commit()?;
                Ok(ImportReport { created, updated, skipped })
            })
            .await?;
        self.changed(ctx, "calendar");
        self.changed(ctx, "tasks");
        Ok(report)
    }

    pub async fn export_ics(&self, ctx: &UserCtx, calendar_id: Uuid) -> Result<String> {
        let uid = ctx.user_id();
        let (cal, items) = self
            .db()
            .read(move |c| {
                let cal = owned_calendar(c, uid, calendar_id)?;
                let mut stmt = c.prepare(&format!(
                    "SELECT {ITEM_COLS} FROM cal_items WHERE calendar_id = ?1 ORDER BY uid, recurrence_id IS NOT NULL, rowid"
                ))?;
                let rows = stmt.query_map([calendar_id.to_string()], item_from_row)?;
                Ok((cal, rows.collect::<rusqlite::Result<Vec<_>>>()?))
            })
            .await?;
        let refs: Vec<(ItemKind, &ItemData)> = items.iter().map(|i| (i.kind, &i.data)).collect();
        Ok(write_calendar(Some(&cal.name), &refs, Timestamp::now()))
    }

    /// One event or task (with its edited occurrences) as an iCalendar file.
    /// Returns `(summary, ics)`.
    pub async fn export_item_ics(&self, ctx: &UserCtx, item_id: Uuid) -> Result<(String, String)> {
        let item = self.get_item(ctx, item_id).await?;
        let (cal, uid_s) = (item.calendar_id, item.data.uid.clone());
        let items = self
            .db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {ITEM_COLS} FROM cal_items WHERE calendar_id = ?1 AND json_extract(data, '$.uid') = ?2
                     ORDER BY recurrence_id IS NOT NULL, rowid"
                ))?;
                let rows = stmt.query_map(params![cal.to_string(), uid_s], item_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let items = if items.is_empty() {
            vec![item.clone()]
        } else {
            items
        };
        let refs: Vec<(ItemKind, &ItemData)> = items.iter().map(|i| (i.kind, &i.data)).collect();
        Ok((
            item.data.summary.clone(),
            write_calendar(None, &refs, Timestamp::now()),
        ))
    }
}

fn overlaps(
    start: &When,
    length: &IcalDuration,
    from: Timestamp,
    to: Timestamp,
    tz: &TimeZone,
) -> bool {
    let Ok(s) = start.to_timestamp(tz) else {
        return false;
    };
    let e = instance_end(start, length, tz).unwrap_or(s);
    s < to && (e > from || (e == s && s >= from))
}

fn find_master(conn: &Connection, item: &Item) -> Result<Option<Uuid>> {
    Ok(conn
        .query_row(
            "SELECT id FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id IS NULL",
            params![item.calendar_id.to_string(), item.data.uid],
            |r| uuid_at(r, 0),
        )
        .optional()?)
}

/// Check that `occ` is (or was) an instance of the recurring `master`.
fn ensure_instance(conn: &Connection, master: &Item, occ: &When, tz: &TimeZone) -> Result<()> {
    let has_override: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id = ?3)",
        params![master.calendar_id.to_string(), master.data.uid, occ.to_string()],
        |r| r.get(0),
    )?;
    if has_override {
        return Ok(());
    }
    let rec = master
        .data
        .recurrence()
        .ok_or_else(|| Error::invalid("not a recurring event"))?;
    let at = occ.to_timestamp(tz).map_err(|e| Error::invalid(e.0))?;
    let found = rec
        .between(at, at + jiff::SignedDuration::from_secs(1), tz, 4)
        .map_err(|e| Error::invalid(e.to_string()))?
        .contains(occ);
    if found {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "{occ} is not an instance of this event"
        )))
    }
}

/// The item to edit for one instance: an existing override, or a new one
/// copied from the series.
fn override_target(
    conn: &Connection,
    master: &Item,
    occ: &When,
    tz: &TimeZone,
) -> Result<(Uuid, ItemData)> {
    if master.data.recurrence_id.is_some() || !master.data.is_recurring() {
        return Err(Error::invalid(
            "occurrence only applies to recurring events",
        ));
    }
    ensure_instance(conn, master, occ, tz)?;
    let existing = conn
        .query_row(
            &format!("SELECT {ITEM_COLS} FROM cal_items WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id = ?3"),
            params![master.calendar_id.to_string(), master.data.uid, occ.to_string()],
            item_from_row,
        )
        .optional()?;
    if let Some(o) = existing {
        return Ok((o.id, o.data));
    }
    let length = event_length(&master.data, tz);
    let mut data = master.data.clone();
    data.recurrence_id = Some(occ.clone());
    data.start = Some(occ.clone());
    data.end = master.data.end.as_ref().and(occ.add(&length).ok());
    data.rrule = None;
    data.rdates.clear();
    data.exdates.clear();
    Ok((Uuid::now_v7(), data))
}

fn apply_event_input(d: &mut ItemData, i: &EventInput, tz: &str) -> Result<()> {
    if let Some(s) = &i.summary {
        d.summary = clean_text(s, "summary", 500)?;
    }
    if let Some(v) = optional_text(i.description.as_deref(), "description", 20_000)? {
        d.description = v;
    }
    if let Some(v) = optional_text(i.location.as_deref(), "location", 500)? {
        d.location = v;
    }
    let old_len = d.start.as_ref().map(|_| event_length(d, &TimeZone::UTC));
    if let Some(s) = &i.start {
        let new_start = parse_time(s, tz)?;
        // Keep the length when only the start moves.
        if i.end.is_none()
            && i.duration_minutes.is_none()
            && d.end.is_some()
            && let Some(len) = &old_len
            && new_start.is_date() == d.start.as_ref().is_some_and(When::is_date)
        {
            d.end = new_start.add(len).ok();
        } else if i.end.is_none() && i.duration_minutes.is_none() && d.end.is_some() {
            d.end = None;
        }
        d.start = Some(new_start);
    }
    if let Some(e) = &i.end {
        d.end = if e.trim().is_empty() {
            None
        } else {
            Some(parse_time(e, tz)?)
        };
    }
    if let Some(m) = i.duration_minutes {
        let start = d
            .start
            .as_ref()
            .ok_or_else(|| Error::invalid("set a start first"))?;
        if m < 0 || start.is_date() {
            return Err(Error::invalid(
                "duration_minutes must be positive and only applies to timed events",
            ));
        }
        d.end = Some(
            start
                .add(&IcalDuration::from_minutes(m))
                .map_err(|e| Error::invalid(e.0))?,
        );
    }
    if let Some(r) = &i.rrule {
        let r = r.trim().trim_start_matches("RRULE:");
        d.rrule = (!r.is_empty()).then(|| r.to_owned());
    }
    if let Some(a) = &i.reminders {
        d.alarms = a.clone();
    }
    if let Some(s) = &i.status {
        d.status = if s.trim().is_empty() {
            None
        } else {
            Some(validate_status(ItemKind::Event, s)?)
        };
    }
    Ok(())
}

fn apply_task_input(d: &mut ItemData, i: &TaskInput, tz: &str) -> Result<()> {
    if let Some(s) = &i.summary {
        d.summary = clean_text(s, "summary", 500)?;
    }
    if let Some(v) = optional_text(i.description.as_deref(), "description", 20_000)? {
        d.description = v;
    }
    if let Some(due) = &i.due {
        d.due = if due.trim().is_empty() {
            None
        } else {
            Some(parse_time(due, tz)?)
        };
    }
    match i.priority {
        Some(0) => d.priority = None,
        Some(p @ 1..=9) => d.priority = Some(p),
        Some(_) => {
            return Err(Error::invalid(
                "priority must be 1 (highest) to 9, or 0 to clear",
            ));
        }
        None => {}
    }
    if let Some(a) = &i.reminders {
        if !a.is_empty() && d.due.is_none() {
            return Err(Error::invalid("a task needs a due date for reminders"));
        }
        d.alarms = a.clone();
    }
    match i.completed {
        Some(true) => {
            d.completed = Some(Timestamp::now());
            d.status = Some("COMPLETED".into());
        }
        Some(false) => {
            d.completed = None;
            d.status = Some("NEEDS-ACTION".into());
        }
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use crate::notes::NoteInput;
    use crate::reminders::ServerEvent;
    use crate::settings::ChatSettings;
    use crate::testutil::{self, login};

    async fn user_in(core: &Core, name: &str, tz: &str) -> UserCtx {
        let ctx = login(core, name, Role::User).await;
        core.set_chat_settings(
            &ctx,
            ChatSettings {
                timezone: Some(tz.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        ctx
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn ev(summary: &str, start: &str) -> EventInput {
        EventInput {
            summary: Some(summary.into()),
            start: Some(start.into()),
            ..Default::default()
        }
    }

    async fn summaries(core: &Core, ctx: &UserCtx, from: &str, to: &str) -> Vec<String> {
        core.list_occurrences(ctx, ts(from), ts(to), None)
            .await
            .unwrap()
            .iter()
            .map(|o| format!("{} {}", o.start, o.summary))
            .collect()
    }

    #[tokio::test]
    async fn create_and_list_with_default_calendar() {
        let core = testutil::core().await;
        let alice = user_in(&core, "alice", "America/New_York").await;
        let item = core
            .create_event(&alice, ev("Dentist", "2026-01-06 15:00"))
            .await
            .unwrap();
        assert_eq!(
            item.data.start.as_ref().unwrap().to_string(),
            "2026-01-06T15:00:00[America/New_York]"
        );
        assert_eq!(
            item.data.end.as_ref().unwrap().to_string(),
            "2026-01-06T16:00:00[America/New_York]"
        );
        let cals = core.list_calendars(&alice).await.unwrap();
        assert_eq!(cals.len(), 1);
        assert!(cals[0].is_default);
        assert_eq!(item.calendar_id, cals[0].id);
        assert_eq!(
            summaries(
                &core,
                &alice,
                "2026-01-06T00:00:00Z",
                "2026-01-07T00:00:00Z"
            )
            .await,
            vec!["2026-01-06T15:00:00[America/New_York] Dentist"]
        );
        assert!(
            summaries(
                &core,
                &alice,
                "2026-01-07T00:00:00Z",
                "2026-01-08T00:00:00Z"
            )
            .await
            .is_empty()
        );
    }

    #[tokio::test]
    async fn recurring_series_with_edited_and_deleted_instances() {
        let core = testutil::core().await;
        let alice = user_in(&core, "alice", "Europe/Berlin").await;
        let mut input = ev("Standup", "2026-03-23 09:00");
        input.rrule = Some("FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR".into());
        input.duration_minutes = Some(15);
        let s = core.create_event(&alice, input).await.unwrap();

        // Across the Berlin DST change (2026-03-29) it stays at 09:00 local.
        let week = summaries(
            &core,
            &alice,
            "2026-03-23T00:00:00Z",
            "2026-04-04T00:00:00Z",
        )
        .await;
        assert_eq!(week.len(), 10);
        assert_eq!(week[5], "2026-03-30T09:00:00[Europe/Berlin] Standup");

        let tue: When = "2026-03-24T09:00:00[Europe/Berlin]".parse().unwrap();
        let wed: When = "2026-03-25T09:00:00[Europe/Berlin]".parse().unwrap();
        let moved = EventInput {
            start: Some("2026-03-24 11:00".into()),
            summary: Some("Standup (late)".into()),
            ..Default::default()
        };
        let o = core
            .update_event(&alice, s.id, moved, Some(tue.clone()))
            .await
            .unwrap();
        assert_eq!(o.data.recurrence_id.as_ref(), Some(&tue));
        assert_eq!(
            o.data.end.as_ref().unwrap().to_string(),
            "2026-03-24T11:15:00[Europe/Berlin]"
        );
        core.delete_event(&alice, s.id, Some(wed)).await.unwrap();

        let got = summaries(
            &core,
            &alice,
            "2026-03-23T00:00:00Z",
            "2026-03-27T00:00:00Z",
        )
        .await;
        assert_eq!(
            got,
            vec![
                "2026-03-23T09:00:00[Europe/Berlin] Standup",
                "2026-03-24T11:00:00[Europe/Berlin] Standup (late)",
                "2026-03-26T09:00:00[Europe/Berlin] Standup",
            ]
        );
        // The edited instance reports the series id and its original start.
        let occ = core
            .list_occurrences(
                &alice,
                ts("2026-03-24T00:00:00Z"),
                ts("2026-03-25T00:00:00Z"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(occ[0].event_id, s.id);
        assert_eq!(occ[0].occurrence.as_ref(), Some(&tue));

        let bogus: When = "2026-03-24T10:00:00[Europe/Berlin]".parse().unwrap();
        assert!(matches!(
            core.delete_event(&alice, s.id, Some(bogus)).await,
            Err(Error::Invalid(_))
        ));

        // Deleting the series removes the override too.
        core.delete_event(&alice, s.id, None).await.unwrap();
        assert!(
            summaries(
                &core,
                &alice,
                "2026-03-01T00:00:00Z",
                "2026-05-01T00:00:00Z"
            )
            .await
            .is_empty()
        );
    }

    #[tokio::test]
    async fn all_day_events_follow_the_viewer_zone() {
        let core = testutil::core().await;
        let tokyo = user_in(&core, "kenji", "Asia/Tokyo").await;
        core.create_event(&tokyo, ev("Holiday", "2026-05-05"))
            .await
            .unwrap();
        // May 5 in Tokyo = 2026-05-04T15:00Z .. 2026-05-05T15:00Z
        assert_eq!(
            summaries(
                &core,
                &tokyo,
                "2026-05-04T15:00:00Z",
                "2026-05-04T16:00:00Z"
            )
            .await
            .len(),
            1
        );
        assert!(
            summaries(
                &core,
                &tokyo,
                "2026-05-04T00:00:00Z",
                "2026-05-04T14:59:00Z"
            )
            .await
            .is_empty()
        );
    }

    #[tokio::test]
    async fn validation_errors() {
        let core = testutil::core().await;
        let a = user_in(&core, "alice", "UTC").await;
        let mut bad = ev("x", "2026-01-01 10:00");
        bad.rrule = Some("FREQ=SOMETIMES".into());
        assert!(matches!(
            core.create_event(&a, bad).await,
            Err(Error::Invalid(_))
        ));
        let mut backwards = ev("x", "2026-01-01 10:00");
        backwards.end = Some("2026-01-01 09:00".into());
        assert!(matches!(
            core.create_event(&a, backwards).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            core.create_event(&a, ev("", "2026-01-01")).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            core.create_event(&a, ev("x", "tomorrow-ish")).await,
            Err(Error::Invalid(_))
        ));
        let mut far = ev("x", "2026-01-01 10:00");
        far.reminders = Some(vec![Alarm::before(60 * 24 * 365)]);
        assert!(matches!(
            core.create_event(&a, far).await,
            Err(Error::Invalid(_))
        ));
        let t = TaskInput {
            summary: Some("t".into()),
            reminders: Some(vec![Alarm::before(5)]),
            ..Default::default()
        };
        assert!(matches!(
            core.create_task(&a, t).await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn tasks_lifecycle() {
        let core = testutil::core().await;
        let a = user_in(&core, "alice", "UTC").await;
        let t = core
            .create_task(
                &a,
                TaskInput {
                    summary: Some("Pay rent".into()),
                    due: Some("2026-02-01".into()),
                    priority: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        core.create_task(
            &a,
            TaskInput {
                summary: Some("Someday".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let open: Vec<String> = core
            .list_tasks(&a, false)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.data.summary)
            .collect();
        assert_eq!(open, vec!["Pay rent", "Someday"]);
        let done = core
            .update_task(
                &a,
                t.id,
                TaskInput {
                    completed: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(done.data.status.as_deref(), Some("COMPLETED"));
        assert_eq!(core.list_tasks(&a, false).await.unwrap().len(), 1);
        assert_eq!(core.list_tasks(&a, true).await.unwrap().len(), 2);
        // Tasks aren't events.
        assert!(matches!(
            core.delete_event(&a, t.id, None).await,
            Err(Error::NotFound)
        ));
        core.delete_task(&a, t.id).await.unwrap();
    }

    #[tokio::test]
    async fn users_are_isolated() {
        let core = testutil::core().await;
        let alice = user_in(&core, "alice", "UTC").await;
        let bob = user_in(&core, "bob", "UTC").await;
        let e = core
            .create_event(&alice, ev("Secret", "2026-01-06 15:00"))
            .await
            .unwrap();
        let t = core
            .create_task(
                &alice,
                TaskInput {
                    summary: Some("Secret task".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let n = core
            .create_note(
                &alice,
                NoteInput {
                    title: Some("Secret note".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(
            summaries(&core, &bob, "2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z")
                .await
                .is_empty()
        );
        assert!(matches!(
            core.get_item(&bob, e.id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.update_event(&bob, e.id, ev("x", "2026-01-06"), None)
                .await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.delete_event(&bob, e.id, None).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.update_task(&bob, t.id, TaskInput::default()).await,
            Err(Error::NotFound)
        ));
        assert!(core.list_tasks(&bob, true).await.unwrap().is_empty());
        assert!(matches!(
            core.get_note(&bob, n.id).await,
            Err(Error::NotFound)
        ));
        assert!(
            core.list_notes(&bob, Some("Secret"), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            core.export_ics(&bob, e.calendar_id).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.import_ics(&bob, e.calendar_id, "BEGIN:VCALENDAR\nEND:VCALENDAR")
                .await,
            Err(Error::NotFound)
        ));
        // Bob can't put events into Alice's calendar either.
        let mut sneaky = ev("x", "2026-01-06");
        sneaky.calendar_id = Some(e.calendar_id);
        assert!(matches!(
            core.create_event(&bob, sneaky).await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn ics_import_is_idempotent_and_exports_round_trip() {
        let core = testutil::core().await;
        let a = user_in(&core, "alice", "America/Los_Angeles").await;
        let cal = core.list_calendars(&a).await.unwrap()[0].id;
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:w1\r\nDTSTART;TZID=Pacific Standard Time:20260105T090000\r\nDTEND;TZID=Pacific Standard Time:20260105T093000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Weekly\r\nATTENDEE;CN=Jane:mailto:jane@example.com\r\nEND:VEVENT\r\nBEGIN:VTODO\r\nUID:t1\r\nSUMMARY:Imported task\r\nEND:VTODO\r\nBEGIN:VEVENT\r\nSUMMARY:no uid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let r = core.import_ics(&a, cal, ics).await.unwrap();
        assert_eq!((r.created, r.updated, r.skipped.len()), (2, 0, 1));
        let r = core.import_ics(&a, cal, ics).await.unwrap();
        assert_eq!((r.created, r.updated), (0, 2));
        assert_eq!(
            summaries(&core, &a, "2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z")
                .await
                .len(),
            3
        );

        let out = core.export_ics(&a, cal).await.unwrap();
        assert!(
            out.contains("ATTENDEE;CN=Jane:mailto:jane@example.com"),
            "{out}"
        );
        assert!(out.contains("RRULE:FREQ=WEEKLY;COUNT=3"));
        assert!(out.contains("BEGIN:VTODO"));
        // Importing our own export into a new calendar reproduces the same instances.
        let cal2 = core
            .create_calendar(
                &a,
                CalendarInput {
                    name: Some("Copy".into()),
                    color: Some("#336699".into()),
                },
            )
            .await
            .unwrap();
        let r = core.import_ics(&a, cal2.id, &out).await.unwrap();
        assert_eq!(r.created, 2);
        let copy = core
            .list_occurrences(
                &a,
                ts("2026-01-01T00:00:00Z"),
                ts("2026-02-01T00:00:00Z"),
                Some(cal2.id),
            )
            .await
            .unwrap();
        assert_eq!(copy.len(), 3);
    }

    #[tokio::test]
    async fn reminders_fire_once_per_instance() {
        let core = testutil::core().await;
        let a = user_in(&core, "alice", "UTC").await;
        let mut rx = core.subscribe();
        let mut input = ev("Daily review", "2026-06-01 17:00");
        input.rrule = Some("FREQ=DAILY;COUNT=3".into());
        input.reminders = Some(vec![Alarm::before(10)]);
        let e = core.create_event(&a, input).await.unwrap();
        // Trigger for June 2 is 16:50.
        let n = core
            .fire_due_reminders(ts("2026-06-02T16:45:00Z"), ts("2026-06-02T16:55:00Z"))
            .await
            .unwrap();
        assert_eq!(n, 1);
        let n = core
            .fire_due_reminders(ts("2026-06-02T16:40:00Z"), ts("2026-06-02T17:00:00Z"))
            .await
            .unwrap();
        assert_eq!(n, 0, "already delivered");
        loop {
            let ev = rx.recv().await.unwrap();
            if let ServerEvent::Reminder {
                item_id,
                occurrence,
                ..
            } = ev.event
            {
                assert_eq!(ev.user_id, a.user_id());
                assert_eq!(item_id, e.id);
                assert_eq!(occurrence.to_string(), "2026-06-02T17:00:00[UTC]");
                break;
            }
        }
        // Edited instance: its own reminder replaces the series one.
        let occ: When = "2026-06-03T17:00:00[UTC]".parse().unwrap();
        core.update_event(
            &a,
            e.id,
            EventInput {
                start: Some("2026-06-03 18:00".into()),
                ..Default::default()
            },
            Some(occ),
        )
        .await
        .unwrap();
        let n = core
            .fire_due_reminders(ts("2026-06-03T16:45:00Z"), ts("2026-06-03T16:55:00Z"))
            .await
            .unwrap();
        assert_eq!(n, 0);
        let n = core
            .fire_due_reminders(ts("2026-06-03T17:45:00Z"), ts("2026-06-03T17:55:00Z"))
            .await
            .unwrap();
        assert_eq!(n, 1);
        // Completed tasks don't remind.
        let t = core
            .create_task(
                &a,
                TaskInput {
                    summary: Some("t".into()),
                    due: Some("2026-06-10 12:00".into()),
                    reminders: Some(vec![Alarm::before(60)]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        core.update_task(
            &a,
            t.id,
            TaskInput {
                completed: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            core.fire_due_reminders(ts("2026-06-10T10:00:00Z"), ts("2026-06-10T12:00:00Z"))
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn notes_crud_and_literal_search() {
        let core = testutil::core().await;
        let a = user_in(&core, "alice", "UTC").await;
        let n = core
            .create_note(
                &a,
                NoteInput {
                    title: Some("Groceries".into()),
                    body: Some("milk\neggs".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        core.create_note(
            &a,
            NoteInput {
                title: Some("100% done".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let n = core
            .update_note(
                &a,
                n.id,
                NoteInput {
                    append: Some("bread".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(n.body, "milk\neggs\nbread");
        let hits = |q: &'static str| {
            let core = core.clone();
            let a = a.clone();
            async move {
                core.list_notes(&a, Some(q), 10)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|n| n.title)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(hits("EGGS").await, vec!["Groceries"]);
        assert_eq!(hits("%").await, vec!["100% done"]);
        assert!(hits("_").await.is_empty());
        assert!(matches!(
            core.create_note(&a, NoteInput::default()).await,
            Err(Error::Invalid(_))
        ));
        core.delete_note(&a, n.id).await.unwrap();
    }
}
