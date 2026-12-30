//! Calendar, task and note tools for the agent. They call the same
//! user-scoped core functions as the REST API, so the model can only touch
//! the current user's data.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use jiff::SignedDuration;
use serde_json::{Value, json};
use torg_calendar::{Alarm, When};
use torg_providers::ToolSpec;
use uuid::Uuid;

use super::{Tool, ToolCx, ToolDef, ToolRegistry, ToolSource};
use crate::calendar::{EventInput, Item, TaskInput};
use crate::notes::NoteInput;

const TIME_HELP: &str =
    "Local time 'YYYY-MM-DDTHH:MM' in the user's time zone, or 'YYYY-MM-DD' for an all-day value";

pub(super) fn register(r: &mut ToolRegistry) {
    for t in [
        Tool_::ListEvents,
        Tool_::CreateEvent,
        Tool_::UpdateEvent,
        Tool_::DeleteEvent,
        Tool_::ListTasks,
        Tool_::CreateTask,
        Tool_::UpdateTask,
        Tool_::DeleteTask,
        Tool_::CreateNote,
        Tool_::SearchNotes,
        Tool_::UpdateNote,
        Tool_::DeleteNote,
    ] {
        // Deleting is the one thing that can't be undone: ask first by default.
        let confirm = matches!(
            t,
            Tool_::DeleteEvent | Tool_::DeleteTask | Tool_::DeleteNote
        );
        r.add(ToolDef::new(Arc::new(t), ToolSource::Builtin, confirm));
    }
}

#[allow(non_camel_case_types)]
#[derive(Clone, Copy)]
enum Tool_ {
    ListEvents,
    CreateEvent,
    UpdateEvent,
    DeleteEvent,
    ListTasks,
    CreateTask,
    UpdateTask,
    DeleteTask,
    CreateNote,
    SearchNotes,
    UpdateNote,
    DeleteNote,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

fn str_arg(args: &Value, k: &str) -> Option<String> {
    args.get(k).and_then(Value::as_str).map(str::to_owned)
}

fn id_arg(args: &Value, k: &str) -> Result<Uuid, String> {
    let s = args
        .get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{k} is required"))?;
    Uuid::parse_str(s.trim()).map_err(|_| format!("{k} {s:?} is not a valid id"))
}

fn reminders_arg(args: &Value) -> Result<Option<Vec<Alarm>>, String> {
    match args.get("reminder_minutes_before") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(v)) => v
            .iter()
            .map(|m| {
                m.as_i64()
                    .map(Alarm::before)
                    .ok_or_else(|| "reminder_minutes_before must be a list of integers".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(Value::Number(n)) => Ok(Some(vec![Alarm::before(
            n.as_i64().ok_or("reminder minutes must be an integer")?,
        )])),
        _ => Err("reminder_minutes_before must be a list of integers".into()),
    }
}

fn occurrence_arg(args: &Value) -> Result<Option<When>, String> {
    str_arg(args, "occurrence")
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.parse::<When>().map_err(|e| format!("occurrence: {e}")))
        .transpose()
}

fn tz_name(cx: &ToolCx<'_>) -> String {
    cx.tz.iana_name().unwrap_or("UTC").to_owned()
}

fn describe_event(item: &Item, cx: &ToolCx<'_>) -> Value {
    let d = &item.data;
    let mut v = json!({
        "event_id": item.id,
        "summary": d.summary,
        "start": d.start.as_ref().map(|s| s.display_in(cx.tz)),
        "end": d.end.as_ref().map(|s| s.display_in(cx.tz)),
    });
    if let Some(l) = &d.location {
        v["location"] = json!(l);
    }
    if let Some(r) = &d.rrule {
        v["repeats"] = json!(r);
    }
    if !d.alarms.is_empty() {
        v["reminder_minutes_before"] = json!(
            d.alarms
                .iter()
                .filter_map(|a| a.minutes_before)
                .collect::<Vec<_>>()
        );
    }
    v
}

fn describe_task(item: &Item, cx: &ToolCx<'_>) -> Value {
    let d = &item.data;
    let mut v = json!({ "task_id": item.id, "title": d.summary, "done": d.completed.is_some() || d.status.as_deref() == Some("COMPLETED") });
    if let Some(due) = &d.due {
        v["due"] = json!(due.display_in(cx.tz));
    }
    if let Some(p) = d.priority {
        v["priority"] = json!(p);
    }
    if let Some(n) = &d.description {
        v["notes"] = json!(n);
    }
    v
}

impl Tool for Tool_ {
    fn spec(&self) -> ToolSpec {
        let (name, description, parameters) = match self {
            Tool_::ListEvents => (
                "calendar_list_events",
                "List calendar events between two times (recurring events are expanded into instances). Use it to answer schedule questions and to check for conflicts.",
                obj(
                    json!({
                        "start": { "type": "string", "description": TIME_HELP },
                        "end": { "type": "string", "description": format!("{TIME_HELP}. A date means through the end of that day.") }
                    }),
                    &["start", "end"],
                ),
            ),
            Tool_::CreateEvent => (
                "calendar_create_event",
                "Create a calendar event. Without end or duration, timed events last 1 hour and all-day events 1 day.",
                obj(
                    json!({
                        "summary": { "type": "string", "description": "Title" },
                        "start": { "type": "string", "description": TIME_HELP },
                        "end": { "type": "string", "description": format!("{TIME_HELP}. For all-day events, the day after the last day.") },
                        "duration_minutes": { "type": "integer" },
                        "location": { "type": "string" },
                        "description": { "type": "string" },
                        "recurrence": { "type": "string", "description": "iCalendar RRULE, e.g. FREQ=WEEKLY;BYDAY=MO,WE or FREQ=MONTHLY;BYMONTHDAY=1;COUNT=6" },
                        "reminder_minutes_before": { "type": "array", "items": { "type": "integer" } }
                    }),
                    &["summary", "start"],
                ),
            ),
            Tool_::UpdateEvent => (
                "calendar_update_event",
                "Change an event. Pass `occurrence` (from calendar_list_events) to change only that instance of a recurring event; otherwise the whole series changes. Omitted fields stay the same; an empty string clears a field.",
                obj(
                    json!({
                        "event_id": { "type": "string" },
                        "occurrence": { "type": "string" },
                        "summary": { "type": "string" },
                        "start": { "type": "string", "description": TIME_HELP },
                        "end": { "type": "string", "description": TIME_HELP },
                        "duration_minutes": { "type": "integer" },
                        "location": { "type": "string" },
                        "description": { "type": "string" },
                        "recurrence": { "type": "string", "description": "New RRULE for the whole series; empty string stops repeating" },
                        "reminder_minutes_before": { "type": "array", "items": { "type": "integer" } }
                    }),
                    &["event_id"],
                ),
            ),
            Tool_::DeleteEvent => (
                "calendar_delete_event",
                "Delete an event. Pass `occurrence` to delete only that instance of a recurring event; otherwise the whole series is deleted.",
                obj(
                    json!({ "event_id": { "type": "string" }, "occurrence": { "type": "string" } }),
                    &["event_id"],
                ),
            ),
            Tool_::ListTasks => (
                "task_list",
                "List the user's to-do tasks (open ones by default).",
                obj(json!({ "include_completed": { "type": "boolean" } }), &[]),
            ),
            Tool_::CreateTask => (
                "task_create",
                "Create a to-do task.",
                obj(
                    json!({
                        "title": { "type": "string" },
                        "due": { "type": "string", "description": TIME_HELP },
                        "priority": { "type": "integer", "description": "1 (highest) to 9 (lowest)" },
                        "notes": { "type": "string" },
                        "reminder_minutes_before": { "type": "array", "items": { "type": "integer" }, "description": "Requires a due time" }
                    }),
                    &["title"],
                ),
            ),
            Tool_::UpdateTask => (
                "task_update",
                "Change a task or mark it done/undone. Omitted fields stay the same; an empty string clears due/notes, priority 0 clears priority.",
                obj(
                    json!({
                        "task_id": { "type": "string" },
                        "title": { "type": "string" },
                        "due": { "type": "string", "description": TIME_HELP },
                        "priority": { "type": "integer" },
                        "notes": { "type": "string" },
                        "completed": { "type": "boolean" },
                        "reminder_minutes_before": { "type": "array", "items": { "type": "integer" } }
                    }),
                    &["task_id"],
                ),
            ),
            Tool_::DeleteTask => (
                "task_delete",
                "Delete a task.",
                obj(json!({ "task_id": { "type": "string" } }), &["task_id"]),
            ),
            Tool_::CreateNote => (
                "note_create",
                "Save a note for the user.",
                obj(
                    json!({ "title": { "type": "string" }, "body": { "type": "string" } }),
                    &["title"],
                ),
            ),
            Tool_::SearchNotes => (
                "note_search",
                "Find the user's notes containing some text (or list recent notes without a query).",
                obj(json!({ "query": { "type": "string" } }), &[]),
            ),
            Tool_::UpdateNote => (
                "note_update",
                "Change a note: replace title/body, or append text to the body.",
                obj(
                    json!({ "note_id": { "type": "string" }, "title": { "type": "string" }, "body": { "type": "string" }, "append": { "type": "string" } }),
                    &["note_id"],
                ),
            ),
            Tool_::DeleteNote => (
                "note_delete",
                "Delete a note.",
                obj(json!({ "note_id": { "type": "string" } }), &["note_id"]),
            ),
        };
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    fn describe<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let (core, u) = (cx.core, cx.user);
            match self {
                Tool_::DeleteNote => {
                    let n = core.get_note(u, id_arg(args, "note_id").ok()?).await.ok()?;
                    let title = if n.title.is_empty() {
                        "Untitled".to_owned()
                    } else {
                        n.title
                    };
                    Some(format!("Delete the note \"{title}\""))
                }
                Tool_::DeleteTask => {
                    let t = core.get_item(u, id_arg(args, "task_id").ok()?).await.ok()?;
                    Some(format!("Delete the task \"{}\"", t.data.summary))
                }
                Tool_::DeleteEvent => {
                    let ev = core
                        .get_item(u, id_arg(args, "event_id").ok()?)
                        .await
                        .ok()?;
                    let occ = occurrence_arg(args).ok()?;
                    Some(match (occ, ev.data.rrule.is_some()) {
                        (Some(o), _) => {
                            format!("Delete the {o} occurrence of \"{}\"", ev.data.summary)
                        }
                        (None, true) => {
                            format!("Delete \"{}\" and all its repeats", ev.data.summary)
                        }
                        (None, false) => format!("Delete the event \"{}\"", ev.data.summary),
                    })
                }
                _ => None,
            }
        }
        .boxed()
    }

    fn call<'a>(&'a self, cx: &'a ToolCx<'a>, args: Value) -> BoxFuture<'a, Result<Value, String>> {
        async move {
            let core = cx.core;
            let u = cx.user;
            let e = |e: crate::Error| e.to_string();
            match self {
                Tool_::ListEvents => {
                    let tz = tz_name(cx);
                    let parse = |k: &str| -> Result<When, String> {
                        When::parse_input(&str_arg(&args, k).ok_or(format!("{k} is required"))?, &tz).map_err(|e| e.0)
                    };
                    let (start, end) = (parse("start")?, parse("end")?);
                    let from = start.to_timestamp(cx.tz).map_err(|e| e.0)?;
                    let mut to = end.to_timestamp(cx.tz).map_err(|e| e.0)?;
                    if end.is_date() {
                        to = to.checked_add(SignedDuration::from_hours(24)).map_err(|e| e.to_string())?;
                    }
                    let occ = core.list_occurrences(u, from, to, None).await.map_err(e)?;
                    let total = occ.len();
                    let list: Vec<Value> = occ
                        .iter()
                        .take(100)
                        .map(|o| {
                            let mut v = json!({
                                "event_id": o.event_id,
                                "summary": o.summary,
                                "start": o.start.display_in(cx.tz),
                                "end": o.end.as_ref().map(|e| e.display_in(cx.tz)),
                                "all_day": o.all_day,
                            });
                            if let Some(l) = &o.location { v["location"] = json!(l); }
                            if let Some(oc) = &o.occurrence { v["occurrence"] = json!(oc); }
                            if let Some(s) = &o.status { v["status"] = json!(s); }
                            v
                        })
                        .collect();
                    Ok(json!({ "events": list, "total": total, "time_zone": tz }))
                }
                Tool_::CreateEvent => {
                    let input = EventInput {
                        summary: str_arg(&args, "summary"),
                        start: str_arg(&args, "start"),
                        end: str_arg(&args, "end"),
                        duration_minutes: args.get("duration_minutes").and_then(Value::as_i64),
                        location: str_arg(&args, "location"),
                        description: str_arg(&args, "description"),
                        rrule: str_arg(&args, "recurrence"),
                        reminders: reminders_arg(&args)?,
                        ..Default::default()
                    };
                    let item = core.create_event(u, input).await.map_err(e)?;
                    Ok(json!({ "created": describe_event(&item, cx) }))
                }
                Tool_::UpdateEvent => {
                    let id = id_arg(&args, "event_id")?;
                    let input = EventInput {
                        summary: str_arg(&args, "summary"),
                        start: str_arg(&args, "start"),
                        end: str_arg(&args, "end"),
                        duration_minutes: args.get("duration_minutes").and_then(Value::as_i64),
                        location: str_arg(&args, "location"),
                        description: str_arg(&args, "description"),
                        rrule: str_arg(&args, "recurrence"),
                        reminders: reminders_arg(&args)?,
                        ..Default::default()
                    };
                    let occurrence = occurrence_arg(&args)?;
                    let item = core.update_event(u, id, input, occurrence.clone()).await.map_err(e)?;
                    let mut v = describe_event(&item, cx);
                    if let Some(occ) = occurrence {
                        // Refer to the series + instance, as calendar_list_events does
                        // (not the internal id of the stored exception).
                        v["event_id"] = json!(id);
                        v["occurrence"] = json!(occ);
                    }
                    Ok(json!({ "updated": v }))
                }
                Tool_::DeleteEvent => {
                    let id = id_arg(&args, "event_id")?;
                    let occ = occurrence_arg(&args)?;
                    let what = if occ.is_some() { "instance" } else { "event" };
                    core.delete_event(u, id, occ).await.map_err(e)?;
                    Ok(json!({ "deleted": what }))
                }
                Tool_::ListTasks => {
                    let all = args.get("include_completed").and_then(Value::as_bool).unwrap_or(false);
                    let tasks = core.list_tasks(u, all).await.map_err(e)?;
                    Ok(json!({ "tasks": tasks.iter().take(200).map(|t| describe_task(t, cx)).collect::<Vec<_>>() }))
                }
                Tool_::CreateTask => {
                    let input = TaskInput {
                        summary: str_arg(&args, "title"),
                        due: str_arg(&args, "due"),
                        priority: args.get("priority").and_then(Value::as_u64).map(|p| p.min(255) as u8),
                        description: str_arg(&args, "notes"),
                        reminders: reminders_arg(&args)?,
                        ..Default::default()
                    };
                    let item = core.create_task(u, input).await.map_err(e)?;
                    Ok(json!({ "created": describe_task(&item, cx) }))
                }
                Tool_::UpdateTask => {
                    let id = id_arg(&args, "task_id")?;
                    let input = TaskInput {
                        summary: str_arg(&args, "title"),
                        due: str_arg(&args, "due"),
                        priority: args.get("priority").and_then(Value::as_u64).map(|p| p.min(255) as u8),
                        description: str_arg(&args, "notes"),
                        reminders: reminders_arg(&args)?,
                        completed: args.get("completed").and_then(Value::as_bool),
                        ..Default::default()
                    };
                    let item = core.update_task(u, id, input).await.map_err(e)?;
                    Ok(json!({ "updated": describe_task(&item, cx) }))
                }
                Tool_::DeleteTask => {
                    core.delete_task(u, id_arg(&args, "task_id")?).await.map_err(e)?;
                    Ok(json!({ "deleted": "task" }))
                }
                Tool_::CreateNote => {
                    let n = core
                        .create_note(u, NoteInput { title: str_arg(&args, "title"), body: str_arg(&args, "body"), ..Default::default() })
                        .await
                        .map_err(e)?;
                    Ok(json!({ "created": { "note_id": n.id, "title": n.title } }))
                }
                Tool_::SearchNotes => {
                    let q = str_arg(&args, "query");
                    let notes = core.list_notes(u, q.as_deref(), 20).await.map_err(e)?;
                    let list: Vec<Value> = notes
                        .iter()
                        .map(|n| {
                            let preview: String = n.body.chars().take(500).collect();
                            json!({ "note_id": n.id, "title": n.title, "body": preview, "updated": n.updated_at.to_zoned_datetime(cx.tz.clone()).strftime("%Y-%m-%d").to_string() })
                        })
                        .collect();
                    Ok(json!({ "notes": list }))
                }
                Tool_::UpdateNote => {
                    let id = id_arg(&args, "note_id")?;
                    let n = core
                        .update_note(
                            u,
                            id,
                            NoteInput { title: str_arg(&args, "title"), body: str_arg(&args, "body"), append: str_arg(&args, "append"), pinned: None },
                        )
                        .await
                        .map_err(e)?;
                    Ok(json!({ "updated": { "note_id": n.id, "title": n.title } }))
                }
                Tool_::DeleteNote => {
                    core.delete_note(u, id_arg(&args, "note_id")?).await.map_err(e)?;
                    Ok(json!({ "deleted": "note" }))
                }
            }
        }
        .boxed()
    }
}
