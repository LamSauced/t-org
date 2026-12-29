//! Mapping between Microsoft Graph events and our iCalendar-shaped items.
//!
//! Graph returns times in UTC (unless asked otherwise) plus the event's
//! original Windows time zone; recurrence is a structured "patterned
//! recurrence" instead of an RRULE. Only RRULEs that Outlook can express are
//! converted; anything else is an explicit error, never a silent change.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_calendar::time::resolve_tzid;
use torg_calendar::{Alarm, ItemData, When};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DateTimeTz {
    /// e.g. `2026-01-05T09:00:00.0000000`
    pub date_time: String,
    /// Windows or IANA name, or `UTC`.
    pub time_zone: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ItemBody {
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    #[serde(default)]
    pub display_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecurrencePattern {
    /// daily, weekly, absoluteMonthly, relativeMonthly, absoluteYearly, relativeYearly
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default = "one")]
    pub interval: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days_of_week: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub day_of_month: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub month: i64,
    /// first, second, third, fourth, last
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_day_of_week: Option<String>,
}

fn one() -> i64 {
    1
}
fn is_zero(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecurrenceRange {
    /// endDate, noEnd, numbered
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_date: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub number_of_occurrences: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_time_zone: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PatternedRecurrence {
    pub pattern: RecurrencePattern,
    pub range: RecurrenceRange,
}

/// The subset of a Graph event we read.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GraphEvent {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<ItemBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<DateTimeTz>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<DateTimeTz>,
    #[serde(default)]
    pub is_all_day: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<PatternedRecurrence>,
    /// singleInstance, occurrence, exception, seriesMaster
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_master_id: Option<String>,
    /// For occurrences/exceptions: the original start (UTC, `2026-01-07T17:00:00Z`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_start_time_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_end_time_zone: Option<String>,
    #[serde(default, rename = "iCalUId", skip_serializing_if = "Option::is_none")]
    pub ical_uid: Option<String>,
    #[serde(default)]
    pub is_cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_reminder_on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder_minutes_before_start: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MapError(pub String);

fn err(m: impl Into<String>) -> MapError {
    MapError(m.into())
}

const DAYS: [(&str, &str); 7] = [
    ("sunday", "SU"),
    ("monday", "MO"),
    ("tuesday", "TU"),
    ("wednesday", "WE"),
    ("thursday", "TH"),
    ("friday", "FR"),
    ("saturday", "SA"),
];
const INDEX: [(&str, i8); 5] = [
    ("first", 1),
    ("second", 2),
    ("third", 3),
    ("fourth", 4),
    ("last", -1),
];

fn day_code(graph: &str) -> Result<&'static str, MapError> {
    DAYS.iter()
        .find(|(g, _)| g.eq_ignore_ascii_case(graph))
        .map(|(_, c)| *c)
        .ok_or_else(|| err(format!("unknown day {graph:?}")))
}

fn day_name(code: &str) -> Result<&'static str, MapError> {
    DAYS.iter()
        .find(|(_, c)| c.eq_ignore_ascii_case(code))
        .map(|(g, _)| *g)
        .ok_or_else(|| err(format!("unknown day {code:?}")))
}

/// Parse a Graph `dateTime` (`2026-01-05T09:00:00.0000000`) as a civil time.
fn civil(s: &str) -> Result<DateTime, MapError> {
    let s = s.trim();
    let s = match s.find('.') {
        Some(dot) => &s[..dot],
        None => s,
    };
    s.trim_end_matches('Z')
        .parse::<DateTime>()
        .map_err(|e| err(format!("bad dateTime {s:?}: {e}")))
}

/// A Graph time as an instant.
fn instant(t: &DateTimeTz) -> Result<Timestamp, MapError> {
    let zone = resolve_tzid(&t.time_zone)
        .ok_or_else(|| err(format!("unknown time zone {:?}", t.time_zone)))?;
    let tz = TimeZone::get(&zone).map_err(|e| err(e.to_string()))?;
    civil(&t.date_time)?
        .to_zoned_datetime(tz)
        .map(|z| z.timestamp())
        .map_err(|e| err(e.to_string()))
}

/// Instant of a Graph `originalStart` (`2026-01-07T17:00:00Z` or with offset).
fn parse_offset(s: &str) -> Result<Timestamp, MapError> {
    s.trim()
        .parse::<Timestamp>()
        .map_err(|e| err(format!("bad timestamp {s:?}: {e}")))
}

/// The event's own zone (IANA), from `originalStartTimeZone` or the start's zone.
fn event_zone(ev: &GraphEvent) -> String {
    ev.original_start_time_zone
        .as_deref()
        .or(ev.start.as_ref().map(|s| s.time_zone.as_str()))
        .and_then(resolve_tzid)
        .unwrap_or_else(|| "UTC".into())
}

fn when_at(ts: Timestamp, zone: &str, all_day: bool) -> Result<When, MapError> {
    let tz = TimeZone::get(zone).map_err(|e| err(e.to_string()))?;
    let z = ts.to_zoned_datetime(tz);
    Ok(if all_day {
        When::Date(z.date())
    } else {
        When::Zoned {
            datetime: z.datetime(),
            tz: zone.to_owned(),
        }
    })
}

/// Graph patterned recurrence → RRULE (relative to the event's start).
pub fn rrule_from_pattern(r: &PatternedRecurrence, start: &When) -> Result<String, MapError> {
    let p = &r.pattern;
    let mut parts = Vec::new();
    let days = || -> Result<String, MapError> {
        Ok(p.days_of_week
            .iter()
            .map(|d| day_code(d))
            .collect::<Result<Vec<_>, _>>()?
            .join(","))
    };
    let index = || -> Result<i8, MapError> {
        let name = p.index.as_deref().unwrap_or("first");
        INDEX
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, i)| *i)
            .ok_or_else(|| err(format!("unknown index {name:?}")))
    };
    match p.kind.as_str() {
        "daily" => parts.push("FREQ=DAILY".to_owned()),
        "weekly" => {
            parts.push("FREQ=WEEKLY".into());
            if !p.days_of_week.is_empty() {
                parts.push(format!("BYDAY={}", days()?));
            }
            if let Some(f) = &p.first_day_of_week {
                parts.push(format!("WKST={}", day_code(f)?));
            }
        }
        "absoluteMonthly" => parts.extend([
            "FREQ=MONTHLY".into(),
            format!("BYMONTHDAY={}", p.day_of_month),
        ]),
        "relativeMonthly" => parts.extend([
            "FREQ=MONTHLY".into(),
            format!("BYDAY={}", days()?),
            format!("BYSETPOS={}", index()?),
        ]),
        "absoluteYearly" => parts.extend([
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", p.month),
            format!("BYMONTHDAY={}", p.day_of_month),
        ]),
        "relativeYearly" => parts.extend([
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", p.month),
            format!("BYDAY={}", days()?),
            format!("BYSETPOS={}", index()?),
        ]),
        other => return Err(err(format!("unsupported recurrence type {other:?}"))),
    }
    if p.interval > 1 {
        parts.push(format!("INTERVAL={}", p.interval));
    }
    match r.range.kind.as_str() {
        "numbered" if r.range.number_of_occurrences > 0 => {
            parts.push(format!("COUNT={}", r.range.number_of_occurrences))
        }
        "endDate" => {
            let end: Date = r
                .range
                .end_date
                .as_deref()
                .unwrap_or("")
                .parse()
                .map_err(|e| err(format!("bad endDate: {e}")))?;
            parts.push(match start {
                When::Date(_) => format!("UNTIL={}", end.strftime("%Y%m%d")),
                When::Floating(_) => format!(
                    "UNTIL={}",
                    end.to_datetime(jiff::civil::time(23, 59, 59, 0))
                        .strftime("%Y%m%dT%H%M%S")
                ),
                When::Zoned { tz, .. } => {
                    // The whole end date counts, in the event's zone.
                    let zone = TimeZone::get(tz).map_err(|e| err(e.to_string()))?;
                    let last = end
                        .to_datetime(jiff::civil::time(23, 59, 59, 0))
                        .to_zoned_datetime(zone)
                        .map_err(|e| err(e.to_string()))?;
                    format!("UNTIL={}", last.timestamp().strftime("%Y%m%dT%H%M%SZ"))
                }
            });
        }
        _ => {}
    }
    Ok(parts.join(";"))
}

/// RRULE → Graph patterned recurrence. Errors for rules Outlook can't express.
pub fn pattern_from_rrule(rule: &str, start: &When) -> Result<PatternedRecurrence, MapError> {
    let unsupported = |why: &str| {
        err(format!(
            "Outlook can't represent this repeat rule ({why}): {rule}"
        ))
    };
    let mut freq = None;
    let mut interval = 1;
    let (mut byday, mut bymonthday, mut bymonth, mut bysetpos, mut count, mut until, mut wkst) =
        (None, None, None, None, None, None, None);
    for part in rule
        .trim()
        .trim_start_matches("RRULE:")
        .split(';')
        .filter(|p| !p.is_empty())
    {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| unsupported("malformed part"))?;
        match k.to_ascii_uppercase().as_str() {
            "FREQ" => freq = Some(v.to_ascii_uppercase()),
            "INTERVAL" => interval = v.parse().map_err(|_| unsupported("bad INTERVAL"))?,
            "BYDAY" => byday = Some(v.to_ascii_uppercase()),
            "BYMONTHDAY" => bymonthday = Some(v.to_owned()),
            "BYMONTH" => bymonth = Some(v.to_owned()),
            "BYSETPOS" => bysetpos = Some(v.to_owned()),
            "COUNT" => count = Some(v.parse::<i64>().map_err(|_| unsupported("bad COUNT"))?),
            "UNTIL" => until = Some(v.to_owned()),
            "WKST" => wkst = Some(v.to_ascii_uppercase()),
            other => return Err(unsupported(&format!("{other} is not supported"))),
        }
    }
    let start_civil = start.civil();
    let start_day = || {
        DAYS[start_civil.weekday().to_sunday_zero_offset() as usize]
            .0
            .to_owned()
    };
    let single = |v: &Option<String>, what: &str| -> Result<Option<i64>, MapError> {
        match v {
            None => Ok(None),
            Some(s) if !s.contains(',') => s
                .parse()
                .map(Some)
                .map_err(|_| unsupported(&format!("bad {what}"))),
            Some(_) => Err(unsupported(&format!("several {what} values"))),
        }
    };
    let index_name = |n: i64| -> Result<String, MapError> {
        INDEX
            .iter()
            .find(|(_, i)| i64::from(*i) == n)
            .map(|(name, _)| (*name).to_owned())
            .ok_or_else(|| unsupported("position must be 1-4 or -1"))
    };
    // BYDAY: plain list ("MO,WE") or one ordinal day ("2TU", "-1FR").
    let parse_days = |s: &str| -> Result<(Option<i64>, Vec<String>), MapError> {
        let mut ord = None;
        let mut days = Vec::new();
        for d in s.split(',') {
            let split = d
                .find(|c: char| c.is_ascii_alphabetic())
                .ok_or_else(|| unsupported("bad BYDAY"))?;
            let (n, code) = d.split_at(split);
            if !n.is_empty() {
                if ord.is_some() || s.contains(',') {
                    return Err(unsupported("ordinal days must be a single day"));
                }
                ord = Some(
                    n.trim_start_matches('+')
                        .parse::<i64>()
                        .map_err(|_| unsupported("bad BYDAY"))?,
                );
            }
            days.push(day_name(code)?.to_owned());
        }
        Ok((ord, days))
    };
    let mut pattern = RecurrencePattern {
        interval,
        ..Default::default()
    };
    match freq.as_deref() {
        Some("DAILY")
            if byday.is_none()
                && bymonthday.is_none()
                && bymonth.is_none()
                && bysetpos.is_none() =>
        {
            pattern.kind = "daily".into()
        }
        Some("WEEKLY") if bymonthday.is_none() && bymonth.is_none() && bysetpos.is_none() => {
            pattern.kind = "weekly".into();
            pattern.days_of_week = match &byday {
                Some(d) => {
                    let (ord, days) = parse_days(d)?;
                    if ord.is_some() {
                        return Err(unsupported("weekly rules can't use ordinal days"));
                    }
                    days
                }
                None => vec![start_day()],
            };
            pattern.first_day_of_week = Some(day_name(wkst.as_deref().unwrap_or("MO"))?.to_owned());
        }
        Some(f @ ("MONTHLY" | "YEARLY")) => {
            let yearly = f == "YEARLY";
            if yearly {
                pattern.month =
                    single(&bymonth, "BYMONTH")?.unwrap_or(i64::from(start_civil.month()));
            } else if bymonth.is_some() {
                return Err(unsupported("monthly rules can't filter by month"));
            }
            match (&byday, &bymonthday) {
                (Some(d), None) => {
                    let (ord, days) = parse_days(d)?;
                    let pos = match (ord, single(&bysetpos, "BYSETPOS")?) {
                        (Some(o), None) => o,
                        (None, Some(p)) => p,
                        _ => return Err(unsupported("needs exactly one position")),
                    };
                    pattern.kind = if yearly {
                        "relativeYearly"
                    } else {
                        "relativeMonthly"
                    }
                    .into();
                    pattern.days_of_week = days;
                    pattern.index = Some(index_name(pos)?);
                }
                (None, _) if bysetpos.is_none() => {
                    let dom =
                        single(&bymonthday, "BYMONTHDAY")?.unwrap_or(i64::from(start_civil.day()));
                    if !(1..=31).contains(&dom) {
                        return Err(unsupported("negative days of the month"));
                    }
                    pattern.kind = if yearly {
                        "absoluteYearly"
                    } else {
                        "absoluteMonthly"
                    }
                    .into();
                    pattern.day_of_month = dom;
                }
                _ => return Err(unsupported("combination of BYDAY, BYMONTHDAY and BYSETPOS")),
            }
        }
        _ => return Err(unsupported("frequency or filters")),
    }
    let start_date = start_civil.date();
    let range = match (count, until) {
        (Some(_), Some(_)) => return Err(unsupported("COUNT and UNTIL together")),
        (Some(n), None) => RecurrenceRange {
            kind: "numbered".into(),
            start_date: start_date.to_string(),
            number_of_occurrences: n,
            ..Default::default()
        },
        (None, Some(u)) => {
            let w = When::from_ical_value(&u, None, None).map_err(|e| unsupported(&e.0))?;
            // Outlook ends on a date in the event's zone.
            let end_date = match (&w, start) {
                (When::Date(d), _) => *d,
                (When::Zoned { .. }, When::Zoned { tz, .. }) => {
                    let ts = w
                        .to_timestamp(&TimeZone::UTC)
                        .map_err(|e| unsupported(&e.0))?;
                    ts.to_zoned_datetime(TimeZone::get(tz).map_err(|e| err(e.to_string()))?)
                        .date()
                }
                _ => w.civil().date(),
            };
            RecurrenceRange {
                kind: "endDate".into(),
                start_date: start_date.to_string(),
                end_date: Some(end_date.to_string()),
                ..Default::default()
            }
        }
        (None, None) => RecurrenceRange {
            kind: "noEnd".into(),
            start_date: start_date.to_string(),
            ..Default::default()
        },
    };
    Ok(PatternedRecurrence { pattern, range })
}

/// A Graph event (single or series master) as an item. Exceptions are mapped
/// separately with [`from_graph_instance`].
pub fn from_graph(ev: &GraphEvent, uid: &str) -> Result<ItemData, MapError> {
    let zone = event_zone(ev);
    let start_ts = instant(ev.start.as_ref().ok_or_else(|| err("event has no start"))?)?;
    let start = when_at(start_ts, &zone, ev.is_all_day)?;
    let end = match &ev.end {
        Some(e) => {
            let end_zone = ev
                .original_end_time_zone
                .as_deref()
                .and_then(resolve_tzid)
                .unwrap_or_else(|| zone.clone());
            Some(when_at(
                instant(e)?,
                if ev.is_all_day { &zone } else { &end_zone },
                ev.is_all_day,
            )?)
        }
        None => None,
    };
    let rrule = ev
        .recurrence
        .as_ref()
        .map(|r| rrule_from_pattern(r, &start))
        .transpose()?;
    Ok(ItemData {
        uid: uid.to_owned(),
        summary: ev.subject.clone().unwrap_or_default(),
        description: ev
            .body
            .as_ref()
            .map(|b| b.content.trim().to_owned())
            .filter(|c| !c.is_empty()),
        location: ev
            .location
            .as_ref()
            .map(|l| l.display_name.trim().to_owned())
            .filter(|l| !l.is_empty()),
        start: Some(start),
        end,
        rrule,
        status: ev.is_cancelled.then(|| "CANCELLED".to_owned()),
        alarms: match (ev.is_reminder_on, ev.reminder_minutes_before_start) {
            (Some(true), Some(m)) => vec![Alarm::before(m)],
            _ => Vec::new(),
        },
        categories: ev.categories.clone(),
        ..Default::default()
    })
}

/// An edited occurrence ("exception") of `master` as an override item.
pub fn from_graph_instance(
    inst: &GraphEvent,
    master: &GraphEvent,
    uid: &str,
) -> Result<ItemData, MapError> {
    let original = parse_offset(
        inst.original_start
            .as_deref()
            .ok_or_else(|| err("occurrence without originalStart"))?,
    )?;
    let mut data = from_graph(inst, uid)?;
    data.rrule = None;
    data.recurrence_id = Some(when_at(original, &event_zone(master), master.is_all_day)?);
    Ok(data)
}

/// Original start of an occurrence, as the same kind of value as the master's start.
pub fn occurrence_id(inst: &GraphEvent, master: &GraphEvent) -> Result<When, MapError> {
    let original = parse_offset(
        inst.original_start
            .as_deref()
            .ok_or_else(|| err("occurrence without originalStart"))?,
    )?;
    when_at(original, &event_zone(master), master.is_all_day)
}

fn graph_time(w: &When, fallback_tz: &str) -> Value {
    match w {
        When::Date(d) => json!({ "dateTime": format!("{d}T00:00:00"), "timeZone": fallback_tz }),
        When::Floating(dt) => {
            json!({ "dateTime": dt.strftime("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": fallback_tz })
        }
        When::Zoned { datetime, tz } => {
            json!({ "dateTime": datetime.strftime("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": tz })
        }
    }
}

/// An item as a Graph create/update body. `user_tz` places all-day and
/// floating values (Graph has no zone-less times).
pub fn to_graph(item: &ItemData, user_tz: &str) -> Result<Value, MapError> {
    let start = item
        .start
        .as_ref()
        .ok_or_else(|| err("event has no start"))?;
    let all_day = start.is_date();
    let end = match &item.end {
        Some(e) => e.clone(),
        None if all_day => start
            .add(&torg_calendar::IcalDuration {
                negative: false,
                days: 1,
                seconds: 0,
            })
            .map_err(|e| err(e.0))?,
        None => start.clone(),
    };
    let mut body = json!({
        "subject": item.summary,
        "body": { "contentType": "text", "content": item.description.clone().unwrap_or_default() },
        "start": graph_time(start, user_tz),
        "end": graph_time(&end, user_tz),
        "isAllDay": all_day,
        "location": { "displayName": item.location.clone().unwrap_or_default() },
        "categories": item.categories,
    });
    match item
        .alarms
        .iter()
        .find_map(|a| a.minutes_before.filter(|m| *m >= 0 && !a.relative_to_end))
    {
        Some(m) => {
            body["isReminderOn"] = json!(true);
            body["reminderMinutesBeforeStart"] = json!(m);
        }
        None => body["isReminderOn"] = json!(false),
    }
    if !item.rdates.is_empty() {
        return Err(err(
            "Outlook can't represent extra dates (RDATE) in a series",
        ));
    }
    body["recurrence"] = match (&item.rrule, &item.recurrence_id) {
        (Some(r), None) => {
            serde_json::to_value(pattern_from_rrule(r, start)?).expect("serializable")
        }
        _ => Value::Null,
    };
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> When {
        s.parse().unwrap()
    }

    fn pr(kind: &str, f: impl FnOnce(&mut RecurrencePattern)) -> PatternedRecurrence {
        let mut p = RecurrencePattern {
            kind: kind.into(),
            interval: 1,
            ..Default::default()
        };
        f(&mut p);
        PatternedRecurrence {
            pattern: p,
            range: RecurrenceRange {
                kind: "noEnd".into(),
                start_date: "2026-01-05".into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn graph_patterns_to_rrule() {
        let start = w("2026-01-05T09:00:00[America/Los_Angeles]");
        let cases = [
            (pr("daily", |p| p.interval = 2), "FREQ=DAILY;INTERVAL=2"),
            (
                pr("weekly", |p| {
                    p.days_of_week = vec!["monday".into(), "wednesday".into()];
                    p.first_day_of_week = Some("sunday".into());
                }),
                "FREQ=WEEKLY;BYDAY=MO,WE;WKST=SU",
            ),
            (
                pr("absoluteMonthly", |p| p.day_of_month = 15),
                "FREQ=MONTHLY;BYMONTHDAY=15",
            ),
            (
                pr("relativeMonthly", |p| {
                    p.days_of_week = vec!["friday".into()];
                    p.index = Some("last".into());
                }),
                "FREQ=MONTHLY;BYDAY=FR;BYSETPOS=-1",
            ),
            (
                pr("absoluteYearly", |p| {
                    p.month = 3;
                    p.day_of_month = 14;
                }),
                "FREQ=YEARLY;BYMONTH=3;BYMONTHDAY=14",
            ),
            (
                pr("relativeYearly", |p| {
                    p.month = 11;
                    p.days_of_week = vec!["thursday".into()];
                    p.index = Some("fourth".into());
                }),
                "FREQ=YEARLY;BYMONTH=11;BYDAY=TH;BYSETPOS=4",
            ),
        ];
        for (p, want) in cases {
            assert_eq!(rrule_from_pattern(&p, &start).unwrap(), want);
        }
        let mut numbered = pr("daily", |_| {});
        numbered.range = RecurrenceRange {
            kind: "numbered".into(),
            start_date: "2026-01-05".into(),
            number_of_occurrences: 5,
            ..Default::default()
        };
        assert_eq!(
            rrule_from_pattern(&numbered, &start).unwrap(),
            "FREQ=DAILY;COUNT=5"
        );
        let mut until = pr("daily", |_| {});
        until.range = RecurrenceRange {
            kind: "endDate".into(),
            start_date: "2026-01-05".into(),
            end_date: Some("2026-01-31".into()),
            ..Default::default()
        };
        // End of Jan 31 in Los Angeles = 2026-02-01T07:59:59Z.
        assert_eq!(
            rrule_from_pattern(&until, &start).unwrap(),
            "FREQ=DAILY;UNTIL=20260201T075959Z"
        );
        assert_eq!(
            rrule_from_pattern(&until, &w("2026-01-05")).unwrap(),
            "FREQ=DAILY;UNTIL=20260131"
        );
    }

    #[test]
    fn rrule_round_trips_through_graph_patterns() {
        let start = w("2026-01-05T09:00:00[Europe/Berlin]");
        for rule in [
            "FREQ=DAILY",
            "FREQ=DAILY;INTERVAL=3;COUNT=10",
            "FREQ=WEEKLY;BYDAY=MO,WE,FR;WKST=MO",
            "FREQ=WEEKLY;BYDAY=TU;WKST=SU;INTERVAL=2",
            "FREQ=MONTHLY;BYMONTHDAY=31",
            "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1",
            "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=29",
            "FREQ=YEARLY;BYMONTH=11;BYDAY=TH;BYSETPOS=4",
        ] {
            let p = pattern_from_rrule(rule, &start).unwrap();
            let back = rrule_from_pattern(&p, &start).unwrap();
            // Same instances either way (checked by expansion, not string equality).
            let a = torg_calendar::Recurrence {
                start: &start,
                rrule: Some(rule),
                rdates: &[],
                exdates: &[],
            }
            .first(40)
            .unwrap();
            let b = torg_calendar::Recurrence {
                start: &start,
                rrule: Some(&back),
                rdates: &[],
                exdates: &[],
            }
            .first(40)
            .unwrap();
            assert_eq!(a, b, "{rule} -> {back}");
        }
        // Shorthands normalise to explicit patterns.
        let p = pattern_from_rrule("FREQ=MONTHLY;BYDAY=2TU", &start).unwrap();
        assert_eq!(
            (p.pattern.kind.as_str(), p.pattern.index.as_deref()),
            ("relativeMonthly", Some("second"))
        );
        let p = pattern_from_rrule("FREQ=WEEKLY", &start).unwrap();
        assert_eq!(p.pattern.days_of_week, vec!["monday"]); // 2026-01-05 is a Monday
        let p = pattern_from_rrule("FREQ=DAILY;UNTIL=20260131T225959Z", &start).unwrap();
        assert_eq!(p.range.end_date.as_deref(), Some("2026-01-31"));
    }

    #[test]
    fn unrepresentable_rules_are_errors() {
        let start = w("2026-01-05T09:00:00[UTC]");
        for rule in [
            "FREQ=HOURLY",
            "FREQ=MONTHLY;BYMONTHDAY=1,15",
            "FREQ=MONTHLY;BYMONTHDAY=-1",
            "FREQ=MONTHLY;BYDAY=1MO,3MO",
            "FREQ=YEARLY;BYWEEKNO=20",
            "FREQ=DAILY;BYHOUR=9,17",
            "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=5",
        ] {
            assert!(pattern_from_rrule(rule, &start).is_err(), "{rule}");
        }
    }

    #[test]
    fn graph_event_to_item_and_back() {
        let ev: GraphEvent = serde_json::from_value(json!({
            "id": "AAMk1", "changeKey": "ck1", "iCalUId": "040000008200E00074C5B7101A82E008",
            "subject": "Team sync", "body": {"contentType": "text", "content": "Agenda\n"},
            "start": {"dateTime": "2026-01-05T17:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-01-05T17:30:00.0000000", "timeZone": "UTC"},
            "originalStartTimeZone": "Pacific Standard Time", "originalEndTimeZone": "Pacific Standard Time",
            "isAllDay": false, "location": {"displayName": "Room 4"},
            "type": "seriesMaster",
            "recurrence": {"pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday"], "firstDayOfWeek": "sunday"},
                           "range": {"type": "numbered", "startDate": "2026-01-05", "numberOfOccurrences": 4}},
            "isReminderOn": true, "reminderMinutesBeforeStart": 10, "categories": ["Work"]
        }))
        .unwrap();
        let item = from_graph(&ev, "uid-1").unwrap();
        assert_eq!(
            item.start.as_ref().unwrap().to_string(),
            "2026-01-05T09:00:00[America/Los_Angeles]"
        );
        assert_eq!(
            item.end.as_ref().unwrap().to_string(),
            "2026-01-05T09:30:00[America/Los_Angeles]"
        );
        assert_eq!(
            item.rrule.as_deref(),
            Some("FREQ=WEEKLY;BYDAY=MO;WKST=SU;COUNT=4")
        );
        assert_eq!(item.description.as_deref(), Some("Agenda"));
        assert_eq!(item.alarms, vec![Alarm::before(10)]);
        let body = to_graph(&item, "UTC").unwrap();
        assert_eq!(
            body["start"],
            json!({"dateTime": "2026-01-05T09:00:00", "timeZone": "America/Los_Angeles"})
        );
        assert_eq!(body["recurrence"]["range"]["numberOfOccurrences"], 4);
        assert_eq!(body["reminderMinutesBeforeStart"], 10);
    }

    #[test]
    fn all_day_events_keep_their_dates() {
        // Graph returns all-day events in UTC; in Tokyo they start at local midnight.
        let ev: GraphEvent = serde_json::from_value(json!({
            "id": "x", "subject": "Holiday", "isAllDay": true,
            "start": {"dateTime": "2026-05-04T15:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-05-05T15:00:00.0000000", "timeZone": "UTC"},
            "originalStartTimeZone": "Tokyo Standard Time"
        }))
        .unwrap();
        let item = from_graph(&ev, "u").unwrap();
        assert_eq!(item.start.as_ref().unwrap().to_string(), "2026-05-05");
        assert_eq!(item.end.as_ref().unwrap().to_string(), "2026-05-06");
        let body = to_graph(&item, "Asia/Tokyo").unwrap();
        assert_eq!(body["isAllDay"], true);
        assert_eq!(body["start"]["dateTime"], "2026-05-05T00:00:00");
    }

    #[test]
    fn exceptions_get_recurrence_ids() {
        let master: GraphEvent = serde_json::from_value(json!({
            "id": "m", "subject": "Standup", "type": "seriesMaster", "originalStartTimeZone": "W. Europe Standard Time",
            "start": {"dateTime": "2026-01-05T08:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2026-01-05T08:15:00", "timeZone": "UTC"}
        }))
        .unwrap();
        let inst: GraphEvent = serde_json::from_value(json!({
            "id": "m_occ", "subject": "Standup (late)", "type": "exception", "seriesMasterId": "m",
            "originalStart": "2026-01-07T08:00:00Z", "originalStartTimeZone": "W. Europe Standard Time",
            "start": {"dateTime": "2026-01-07T10:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2026-01-07T10:15:00", "timeZone": "UTC"}
        }))
        .unwrap();
        let o = from_graph_instance(&inst, &master, "u").unwrap();
        assert_eq!(
            o.recurrence_id.unwrap().to_string(),
            "2026-01-07T09:00:00[Europe/Berlin]"
        );
        assert_eq!(
            o.start.unwrap().to_string(),
            "2026-01-07T11:00:00[Europe/Berlin]"
        );
        assert!(o.rrule.is_none());
    }
}
