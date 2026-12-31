//! Mapping between Google Calendar REST API v3 resources and our
//! iCalendar-shaped items.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_calendar::ical::{self, split_list};
use torg_calendar::model::MAX_ALARM_MINUTES;
use torg_calendar::time::resolve_tzid;
use torg_calendar::{Alarm, ItemData, When};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoogleCalendar {
    pub id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub summary_override: Option<String>,
    #[serde(default)]
    pub background_color: Option<String>,
    #[serde(default)]
    pub access_role: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub deleted: bool,
}

impl GoogleCalendar {
    pub fn display_name(&self) -> &str {
        self.summary_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some(self.summary.as_str()).filter(|s| !s.trim().is_empty()))
            .unwrap_or(&self.id)
    }

    pub fn is_writable(&self) -> bool {
        matches!(self.access_role.as_str(), "owner" | "writer")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventDateTime {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReminderOverride {
    #[serde(default)]
    pub method: String,
    pub minutes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventReminders {
    #[serde(default)]
    pub use_default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<ReminderOverride>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GoogleEvent {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// confirmed, tentative, cancelled
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<EventDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<EventDateTime>,
    /// RFC 5545 lines: `RRULE:...`, `EXDATE...`, `RDATE...`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recurrence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurring_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_start_time: Option<EventDateTime>,
    #[serde(default, rename = "iCalUID", skip_serializing_if = "Option::is_none")]
    pub ical_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminders: Option<EventReminders>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MapError(pub String);

fn err(m: impl Into<String>) -> MapError {
    MapError(m.into())
}

fn parse_event_dt(dt: &EventDateTime) -> Result<When, MapError> {
    if let Some(d) = dt.date.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let date: Date = d.parse().map_err(|e| err(format!("bad date {d:?}: {e}")))?;
        return Ok(When::Date(date));
    }
    let raw = dt
        .date_time
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("event date/time is missing both date and dateTime"))?;
    let ts: Timestamp = raw
        .parse()
        .map_err(|e| err(format!("bad dateTime {raw:?}: {e}")))?;
    let zone_name = dt
        .time_zone
        .as_deref()
        .and_then(resolve_tzid)
        .unwrap_or_else(|| "UTC".into());
    let tz = TimeZone::get(&zone_name).map_err(|e| err(e.to_string()))?;
    let civil = ts.to_zoned_datetime(tz).datetime();
    Ok(When::Zoned {
        datetime: civil,
        tz: zone_name,
    })
}

fn parse_recurrence_dates(line: &str) -> Result<Vec<When>, MapError> {
    let wrapped = format!("BEGIN:VEVENT\r\n{line}\r\nEND:VEVENT\r\n");
    let comps =
        ical::parse(&wrapped).map_err(|e| err(format!("bad recurrence line {line:?}: {e}")))?;
    let Some(prop) = comps.first().and_then(|c| c.properties.first()) else {
        return Ok(Vec::new());
    };
    let value_type = prop.param("VALUE");
    let tzid = prop.param("TZID");
    let mut out = Vec::new();
    for v in split_list(&prop.value) {
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        let w = When::from_ical_value(v, value_type, tzid)
            .map_err(|e| err(format!("bad recurrence date {v:?}: {e}")))?;
        out.push(w);
    }
    Ok(out)
}

/// Convert a Google Calendar v3 event to `ItemData`.
pub fn from_google(ev: &GoogleEvent, uid: &str) -> Result<ItemData, MapError> {
    let start = ev.start.as_ref().map(parse_event_dt).transpose()?;
    let end = ev.end.as_ref().map(parse_event_dt).transpose()?;
    let mut rrule = None;
    let mut rdates = Vec::new();
    let mut exdates = Vec::new();
    for line in &ev.recurrence {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if let Some(val) = upper.strip_prefix("RRULE:") {
            let _ = val;
            rrule = Some(trimmed[6..].trim().to_owned());
        } else if upper.starts_with("EXDATE") {
            exdates.extend(parse_recurrence_dates(trimmed)?);
        } else if upper.starts_with("RDATE") {
            rdates.extend(parse_recurrence_dates(trimmed)?);
        }
    }
    let mut alarms = Vec::new();
    if let Some(rem) = &ev.reminders {
        let mut seen = Vec::new();
        for o in &rem.overrides {
            if (0..=MAX_ALARM_MINUTES).contains(&o.minutes) && !seen.contains(&o.minutes) {
                seen.push(o.minutes);
                alarms.push(Alarm::before(o.minutes));
            }
        }
    }
    let status = ev.status.as_deref().and_then(|s| match s {
        "confirmed" => Some("CONFIRMED".into()),
        "tentative" => Some("TENTATIVE".into()),
        "cancelled" => Some("CANCELLED".into()),
        _ => None,
    });
    let recurrence_id = if ev.recurring_event_id.is_some() {
        ev.original_start_time
            .as_ref()
            .map(parse_event_dt)
            .transpose()?
    } else {
        None
    };
    Ok(ItemData {
        uid: uid.to_owned(),
        summary: ev.summary.clone().unwrap_or_default(),
        description: ev.description.clone().filter(|s| !s.is_empty()),
        location: ev.location.clone().filter(|s| !s.is_empty()),
        start,
        end,
        rrule,
        rdates,
        exdates,
        recurrence_id,
        status,
        alarms,
        ..Default::default()
    })
}

/// Convert an instance's `originalStartTime` (falling back to `start`) into the
/// same `When` representation as `master.start`.
pub fn occurrence_id(inst: &GoogleEvent, master: &GoogleEvent) -> Result<When, MapError> {
    let raw = inst
        .original_start_time
        .as_ref()
        .or(inst.start.as_ref())
        .ok_or_else(|| err("instance missing originalStartTime and start"))?;
    let parsed = parse_event_dt(raw)?;
    let master_start = master.start.as_ref().map(parse_event_dt).transpose()?;
    match (parsed, master_start) {
        (When::Date(d), _) => Ok(When::Date(d)),
        (w, Some(When::Date(_))) => Ok(When::Date(w.civil().date())),
        (w, Some(When::Zoned { tz, .. })) => {
            let zone = TimeZone::get(&tz).map_err(|e| err(e.to_string()))?;
            let ts = w
                .to_timestamp(&TimeZone::UTC)
                .map_err(|e| err(e.to_string()))?;
            Ok(When::Zoned {
                datetime: ts.to_zoned_datetime(zone).datetime(),
                tz,
            })
        }
        (w, _) => Ok(w),
    }
}

fn when_to_google(w: &When, user_tz: &str) -> Result<Value, MapError> {
    match w {
        When::Date(d) => Ok(json!({ "date": d.to_string() })),
        When::Zoned { datetime, tz } => {
            let zone_name = resolve_tzid(tz).unwrap_or_else(|| "UTC".into());
            let zone = TimeZone::get(&zone_name).map_err(|e| err(e.to_string()))?;
            let zdt = datetime
                .to_zoned_datetime(zone)
                .map_err(|e| err(e.to_string()))?;
            let date_time = if zone_name == "UTC" {
                zdt.timestamp().to_string()
            } else {
                // RFC 3339 with offset (no bracketed `[Zone]` suffix).
                zdt.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
            };
            Ok(json!({
                "dateTime": date_time,
                "timeZone": zone_name,
            }))
        }
        When::Floating(dt) => {
            let zone_name = resolve_tzid(user_tz).unwrap_or_else(|| "UTC".into());
            let zone = TimeZone::get(&zone_name).map_err(|e| err(e.to_string()))?;
            let zdt = dt.to_zoned_datetime(zone).map_err(|e| err(e.to_string()))?;
            let date_time = if zone_name == "UTC" {
                zdt.timestamp().to_string()
            } else {
                zdt.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
            };
            Ok(json!({
                "dateTime": date_time,
                "timeZone": zone_name,
            }))
        }
    }
}

fn default_end(start: &When) -> When {
    match start {
        When::Date(d) => When::Date(d.tomorrow().unwrap_or(*d)),
        When::Zoned { datetime, tz } => When::Zoned {
            datetime: datetime
                .checked_add(jiff::Span::new().hours(1))
                .unwrap_or(*datetime),
            tz: tz.clone(),
        },
        When::Floating(dt) => {
            When::Floating(dt.checked_add(jiff::Span::new().hours(1)).unwrap_or(*dt))
        }
    }
}

/// Convert `ItemData` to a Google Calendar API v3 event body.
pub fn to_google(item: &ItemData, user_tz: &str) -> Result<Value, MapError> {
    let start = item
        .start
        .as_ref()
        .ok_or_else(|| err("event is missing start time"))?;
    let end = item.end.clone().unwrap_or_else(|| default_end(start));
    let mut obj = serde_json::Map::new();
    obj.insert("summary".into(), json!(item.summary));
    if let Some(d) = &item.description {
        obj.insert("description".into(), json!(d));
    } else {
        obj.insert("description".into(), json!(""));
    }
    if let Some(l) = &item.location {
        obj.insert("location".into(), json!(l));
    } else {
        obj.insert("location".into(), json!(""));
    }
    obj.insert("start".into(), when_to_google(start, user_tz)?);
    obj.insert("end".into(), when_to_google(&end, user_tz)?);
    if let Some(st) = &item.status {
        let mapped = match st.to_ascii_uppercase().as_str() {
            "TENTATIVE" => Some("tentative"),
            "CANCELLED" => Some("cancelled"),
            "CONFIRMED" => Some("confirmed"),
            _ => None,
        };
        if let Some(s) = mapped {
            obj.insert("status".into(), json!(s));
        }
    }
    if let Some(rrule) = item.rrule.as_deref().filter(|s| !s.trim().is_empty()) {
        let line = if rrule.to_ascii_uppercase().starts_with("RRULE:") {
            rrule.trim().to_owned()
        } else {
            format!("RRULE:{}", rrule.trim())
        };
        obj.insert("recurrence".into(), json!([line]));
    }
    let mut overrides = Vec::new();
    for a in &item.alarms {
        if let Some(m) = a.minutes_before
            && m >= 0
            && overrides.len() < 5
        {
            overrides.push(json!({
                "method": "popup",
                "minutes": m.clamp(0, MAX_ALARM_MINUTES),
            }));
        }
    }
    if !item.alarms.is_empty() {
        obj.insert(
            "reminders".into(),
            json!({
                "useDefault": false,
                "overrides": overrides,
            }),
        );
    }
    Ok(Value::Object(obj))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_zoned_all_day_recurring_and_reminders() {
        // Zoned event with reminders.
        let item = ItemData {
            uid: "u1".into(),
            summary: "Standup".into(),
            description: Some("Daily sync".into()),
            location: Some("Room A".into()),
            start: Some(When::Zoned {
                datetime: "2026-03-01T09:00:00".parse().unwrap(),
                tz: "America/Los_Angeles".into(),
            }),
            end: Some(When::Zoned {
                datetime: "2026-03-01T09:30:00".parse().unwrap(),
                tz: "America/Los_Angeles".into(),
            }),
            rrule: Some("FREQ=WEEKLY;BYDAY=MO,WE,FR".into()),
            status: Some("CONFIRMED".into()),
            alarms: vec![Alarm::before(15), Alarm::before(60)],
            ..Default::default()
        };
        let body = to_google(&item, "America/Los_Angeles").unwrap();
        assert_eq!(body["summary"], "Standup");
        assert_eq!(body["start"]["timeZone"], "America/Los_Angeles");
        assert_eq!(body["start"]["dateTime"], "2026-03-01T09:00:00-08:00");
        assert_eq!(
            body["recurrence"],
            json!(["RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR"])
        );
        assert_eq!(body["reminders"]["useDefault"], false);
        assert_eq!(body["reminders"]["overrides"].as_array().unwrap().len(), 2);

        let mut parsed_ev: GoogleEvent = serde_json::from_value(body).unwrap();
        parsed_ev
            .recurrence
            .push("EXDATE;TZID=America/Los_Angeles:20260304T090000".into());
        let back = from_google(&parsed_ev, "u1").unwrap();
        assert_eq!(back.summary, "Standup");
        assert_eq!(back.rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO,WE,FR"));
        assert_eq!(back.exdates.len(), 1);
        assert_eq!(back.alarms.len(), 2);
        assert_eq!(back.alarms[0].minutes_before, Some(15));
        assert_eq!(back.start, item.start);

        // All-day event.
        let allday = ItemData {
            uid: "u2".into(),
            summary: "Offsite".into(),
            start: Some(When::Date("2026-04-10".parse().unwrap())),
            ..Default::default()
        };
        let ad_body = to_google(&allday, "UTC").unwrap();
        assert_eq!(ad_body["start"], json!({ "date": "2026-04-10" }));
        assert_eq!(ad_body["end"], json!({ "date": "2026-04-11" }));
        let ad_ev: GoogleEvent = serde_json::from_value(ad_body).unwrap();
        assert_eq!(from_google(&ad_ev, "u2").unwrap().start, allday.start);

        // Floating time uses user_tz.
        let floating = ItemData {
            uid: "u3".into(),
            summary: "Call".into(),
            start: Some(When::Floating("2026-05-01T14:00:00".parse().unwrap())),
            ..Default::default()
        };
        let fl_body = to_google(&floating, "UTC").unwrap();
        assert_eq!(fl_body["start"]["dateTime"], "2026-05-01T14:00:00Z");
        assert_eq!(fl_body["start"]["timeZone"], "UTC");

        // Exception occurrence_id aligns to master zone.
        let inst = GoogleEvent {
            id: "ev1_20260304T170000Z".into(),
            recurring_event_id: Some("ev1".into()),
            original_start_time: Some(EventDateTime {
                date_time: Some("2026-03-04T17:00:00Z".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            occurrence_id(&inst, &parsed_ev).unwrap(),
            When::Zoned {
                datetime: "2026-03-04T09:00:00".parse().unwrap(),
                tz: "America/Los_Angeles".into(),
            }
        );
    }
}
