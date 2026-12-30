//! Per-user server events (reminders, change notifications) and the reminder
//! scheduler.
//!
//! The scheduler checks every few seconds which reminders became due since the
//! last check, records each in `reminder_log` (so every reminder fires exactly
//! once, across restarts and multiple devices), and publishes it on the event
//! bus. Clients receive events through `GET /api/stream`.

use std::collections::HashMap;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rusqlite::params;
use serde::Serialize;
use tokio::sync::broadcast;
use torg_calendar::{ItemKind, When};
use uuid::Uuid;

use crate::calendar::{ITEM_COLS, Item, event_length, item_from_row, override_keys};
use crate::db::now_ms;
use crate::settings;
use crate::{Core, Result};

/// How often the scheduler wakes up.
const TICK: Duration = Duration::from_secs(15);
/// On startup, reminders missed within this window are still delivered.
const CATCH_UP: SignedDuration = SignedDuration::from_mins(30);
/// Fired-reminder records older than this are deleted.
const LOG_RETENTION_DAYS: i64 = 60;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Reminder {
        item_id: Uuid,
        kind: ItemKind,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        location: Option<String>,
        /// Which instance (start for events, due for tasks).
        occurrence: When,
        /// When the instance starts / is due.
        at: Timestamp,
    },
    /// A tool call in a reply waits for the user's approval.
    ApprovalRequired {
        conversation_id: Uuid,
        call_id: String,
        title: String,
    },
    /// A device used one of the user's pairing codes and waits to be allowed.
    PairingRequest {
        request_id: Uuid,
        device_name: String,
    },
    /// Data changed on the server; clients should refresh `what`
    /// ("calendar", "tasks" or "notes").
    Changed { what: &'static str },
}

#[derive(Debug, Clone)]
pub struct UserEvent {
    pub user_id: Uuid,
    pub event: ServerEvent,
}

pub(crate) type Bus = broadcast::Sender<UserEvent>;

pub(crate) fn new_bus() -> Bus {
    broadcast::channel(256).0
}

impl Core {
    pub(crate) fn publish(&self, user_id: Uuid, event: ServerEvent) {
        // No subscribers is fine.
        let _ = self.inner.bus.send(UserEvent { user_id, event });
    }

    /// Receive events for all users; filter by `user_id`.
    pub fn subscribe(&self) -> broadcast::Receiver<UserEvent> {
        self.inner.bus.subscribe()
    }

    /// Run the reminder scheduler until the task is dropped/aborted.
    pub async fn run_reminder_scheduler(self) {
        let mut last = Timestamp::now() - CATCH_UP;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks: u64 = 0;
        loop {
            tick.tick().await;
            let now = Timestamp::now();
            match self.fire_due_reminders(last, now).await {
                Ok(0) => last = now,
                Ok(n) => {
                    tracing::info!(n, "reminders delivered");
                    last = now;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reminder check failed");
                    // Retry this window on the next tick, bounded by CATCH_UP.
                    last = last.max(now - CATCH_UP);
                }
            }
            ticks += 1;
            if ticks % 240 == 1 {
                let cutoff = now_ms() - LOG_RETENTION_DAYS * 86_400_000;
                let _ = self
                    .db()
                    .write(move |c| {
                        Ok(c.execute("DELETE FROM reminder_log WHERE fired_at < ?1", [cutoff])?)
                    })
                    .await;
            }
        }
    }

    /// Deliver every reminder whose trigger time lies in `[from, to)` and has
    /// not been delivered before. Returns how many were delivered.
    pub async fn fire_due_reminders(&self, from: Timestamp, to: Timestamp) -> Result<usize> {
        let lead = torg_calendar::model::MAX_ALARM_MINUTES * 60 + 2 * 86_400;
        let (items, overrides, tzs) = self
            .db()
            .read(move |c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {ITEM_COLS}, user_id FROM cal_items
                     WHERE has_alarms = 1 AND done = 0 AND (span_end IS NULL OR span_end > ?1)"
                ))?;
                let rows = stmt
                    .query_map([from.as_second() - lead], |r| {
                        Ok((item_from_row(r)?, crate::db::uuid_at(r, 6)?))
                    })?
                    .collect::<rusqlite::Result<Vec<(Item, Uuid)>>>()?;
                let mut overrides = HashMap::new();
                let mut tzs = HashMap::new();
                for (_, user) in &rows {
                    if !tzs.contains_key(user) {
                        tzs.insert(*user, settings::load(c, *user)?.tz());
                        overrides.insert(*user, override_keys(c, *user)?);
                    }
                }
                Ok((rows, overrides, tzs))
            })
            .await?;

        let mut due: Vec<(Uuid, Item, String, usize, When, Timestamp)> = Vec::new();
        for (item, user) in items {
            let tz = &tzs[&user];
            let d = &item.data;
            if d.status.as_deref() == Some("CANCELLED") {
                continue;
            }
            let anchor = match item.kind {
                ItemKind::Event => d.start.clone(),
                ItemKind::Task => d.due.clone().or_else(|| d.start.clone()),
            };
            let Some(anchor) = anchor else { continue };
            let length = event_length(d, tz);
            let skip = overrides[&user].get(&(item.calendar_id, d.uid.clone()));
            for (idx, alarm) in d.alarms.iter().enumerate() {
                if let Some(at) = alarm.at {
                    if at >= from
                        && at < to
                        && let Ok(ts) = anchor.to_timestamp(tz)
                    {
                        due.push((
                            user,
                            item.clone(),
                            anchor.to_string(),
                            idx,
                            anchor.clone(),
                            ts,
                        ));
                    }
                    continue;
                }
                let Some(minutes) = alarm.minutes_before else {
                    continue;
                };
                // trigger = instance anchor - minutes (+ length if relative to the end)
                let mut offset = SignedDuration::from_mins(minutes);
                if alarm.relative_to_end && item.kind == ItemKind::Event {
                    offset -= SignedDuration::from_secs(length.approx_seconds());
                }
                let (Ok(lo), Ok(hi)) = (from.checked_add(offset), to.checked_add(offset)) else {
                    continue;
                };
                let instances: Vec<When> = if item.kind == ItemKind::Event && d.is_recurring() {
                    match d.recurrence().map(|r| r.between(lo, hi, tz, 100)) {
                        Some(Ok(v)) => v,
                        _ => continue,
                    }
                } else {
                    match anchor.to_timestamp(tz) {
                        Ok(ts) if ts >= lo && ts < hi => vec![anchor.clone()],
                        _ => Vec::new(),
                    }
                };
                for inst in instances {
                    if d.recurrence_id.is_none()
                        && skip.is_some_and(|s| s.contains(&inst.to_string()))
                    {
                        continue; // this instance was edited; its override has its own reminders
                    }
                    if let Ok(ts) = inst.to_timestamp(tz) {
                        due.push((user, item.clone(), inst.to_string(), idx, inst, ts));
                    }
                }
            }
        }
        if due.is_empty() {
            return Ok(0);
        }

        let keys: Vec<(String, String, i64)> = due
            .iter()
            .map(|(_, item, occ, idx, _, _)| (item.id.to_string(), occ.clone(), *idx as i64))
            .collect();
        let fresh: Vec<bool> = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                let now = now_ms();
                let mut out = Vec::with_capacity(keys.len());
                for (id, occ, idx) in keys {
                    let n = tx.execute(
                        "INSERT OR IGNORE INTO reminder_log (item_id, occurrence, alarm, fired_at) VALUES (?1, ?2, ?3, ?4)",
                        params![id, occ, idx, now],
                    )?;
                    out.push(n == 1);
                }
                tx.commit()?;
                Ok(out)
            })
            .await?;
        let mut delivered = 0;
        for ((user, item, _, _, occurrence, at), fresh) in due.into_iter().zip(fresh) {
            if !fresh {
                continue;
            }
            delivered += 1;
            self.publish(
                user,
                ServerEvent::Reminder {
                    item_id: item.id,
                    kind: item.kind,
                    summary: item.data.summary.clone(),
                    location: item.data.location.clone(),
                    occurrence,
                    at,
                },
            );
        }
        Ok(delivered)
    }
}
