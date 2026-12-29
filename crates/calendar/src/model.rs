//! Events and tasks, mapped to and from VEVENT / VTODO.
//!
//! Properties we interpret become typed fields; everything else (attendees,
//! organizer, X- properties, unknown subcomponents) is kept verbatim in
//! `extra_*` and written back on export, so round trips are lossless for
//! data we don't understand.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ical::{self, Component, Property, split_list, unescape_text};
use crate::recurrence::Recurrence;
use crate::time::{IcalDuration, TimeError, When};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    Event,
    Task,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Event => "event",
            ItemKind::Task => "task",
        }
    }
    fn component(self) -> &'static str {
        match self {
            ItemKind::Event => "VEVENT",
            ItemKind::Task => "VTODO",
        }
    }
}

/// A reminder. Exactly one of `minutes_before` / `at` is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    /// Minutes before the start (events) or due time (tasks). Negative = after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes_before: Option<i64>,
    /// Fixed instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Timestamp>,
    /// Relative to the end (events) instead of the start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relative_to_end: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Max reminder lead time accepted from users/agents (4 weeks).
pub const MAX_ALARM_MINUTES: i64 = 4 * 7 * 24 * 60;

impl Alarm {
    pub fn before(minutes: i64) -> Self {
        Self {
            minutes_before: Some(minutes),
            at: None,
            relative_to_end: false,
            description: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match (self.minutes_before, self.at) {
            (Some(m), None) if m.abs() <= MAX_ALARM_MINUTES => Ok(()),
            (Some(_), None) => Err(format!(
                "reminders can be at most {MAX_ALARM_MINUTES} minutes away"
            )),
            (None, Some(_)) => Ok(()),
            _ => Err("a reminder needs exactly one of minutes_before or at".into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ItemData {
    pub uid: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<When>,
    /// Events: exclusive end (DTEND). For all-day events, the day after the last day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<When>,
    /// Tasks: DUE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<When>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rrule: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rdates: Vec<When>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exdates: Vec<When>,
    /// Set on an edited single instance of a recurring item: its original start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<When>,
    /// TENTATIVE / CONFIRMED / CANCELLED (events); NEEDS-ACTION / IN-PROCESS / COMPLETED / CANCELLED (tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<Timestamp>,
    /// 1 (highest) - 9 (lowest); None = undefined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<Alarm>,
    #[serde(default)]
    pub sequence: i64,
    /// Properties we don't interpret, written back verbatim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_properties: Vec<Property>,
    /// Subcomponents we don't interpret (VALARMs are modelled in `alarms`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_components: Vec<Component>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ModelError(pub String);

impl From<TimeError> for ModelError {
    fn from(e: TimeError) -> Self {
        ModelError(e.0)
    }
}

const MODELLED: &[&str] = &[
    "UID",
    "SUMMARY",
    "DESCRIPTION",
    "LOCATION",
    "DTSTART",
    "DTEND",
    "DURATION",
    "DUE",
    "RRULE",
    "RDATE",
    "EXDATE",
    "RECURRENCE-ID",
    "STATUS",
    "COMPLETED",
    "PRIORITY",
    "CATEGORIES",
    "SEQUENCE",
    "DTSTAMP",
    "CREATED",
    "LAST-MODIFIED",
];

fn when_list(p: &Property) -> Result<Vec<When>, ModelError> {
    if p.param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("PERIOD"))
    {
        // RDATE periods: keep the start of each period.
        return p
            .value
            .split(',')
            .map(|v| {
                When::from_ical_value(v.split('/').next().unwrap_or(v), None, p.param("TZID"))
                    .map_err(Into::into)
            })
            .collect();
    }
    p.value
        .split(',')
        .filter(|v| !v.trim().is_empty())
        .map(|v| {
            When::from_ical_value(v.trim(), p.param("VALUE"), p.param("TZID")).map_err(Into::into)
        })
        .collect()
}

fn parse_utc(p: &Property) -> Option<Timestamp> {
    match When::from_ical(p).ok()? {
        When::Zoned { datetime, tz } => datetime
            .to_zoned_datetime(jiff::tz::TimeZone::get(&tz).ok()?)
            .ok()
            .map(|z| z.timestamp()),
        When::Floating(dt) => dt
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|z| z.timestamp()),
        When::Date(_) => None,
    }
}

fn parse_alarm(c: &Component) -> Option<Alarm> {
    let trig = c.prop("TRIGGER")?;
    let description = c
        .prop("DESCRIPTION")
        .map(Property::text_value)
        .filter(|d| !d.is_empty());
    if trig
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"))
    {
        return Some(Alarm {
            minutes_before: None,
            at: Some(parse_utc(trig)?),
            relative_to_end: false,
            description,
        });
    }
    let d = IcalDuration::parse(&trig.value).ok()?;
    Some(Alarm {
        minutes_before: Some(-d.approx_seconds() / 60),
        at: None,
        relative_to_end: trig
            .param("RELATED")
            .is_some_and(|r| r.eq_ignore_ascii_case("END")),
        description,
    })
}

impl ItemData {
    /// Interpret a VEVENT or VTODO.
    pub fn from_component(c: &Component) -> Result<(ItemKind, ItemData), ModelError> {
        let kind = match c.name.as_str() {
            "VEVENT" => ItemKind::Event,
            "VTODO" => ItemKind::Task,
            other => return Err(ModelError(format!("unsupported component {other}"))),
        };
        let text = |n: &str| {
            c.prop(n)
                .map(Property::text_value)
                .filter(|s| !s.is_empty())
        };
        let time = |n: &str| c.prop(n).map(When::from_ical).transpose();
        let uid = c
            .prop("UID")
            .map(|p| p.value.trim().to_owned())
            .filter(|u| !u.is_empty())
            .ok_or_else(|| ModelError(format!("{} without UID", c.name)))?;
        let start = time("DTSTART")?;
        let mut end = time("DTEND")?;
        if end.is_none()
            && let (Some(s), Some(d)) = (&start, c.prop("DURATION"))
        {
            end = Some(s.add(&IcalDuration::parse(&d.value)?)?);
        }
        let mut rdates = Vec::new();
        let mut exdates = Vec::new();
        for p in c.props("RDATE") {
            rdates.extend(when_list(p)?);
        }
        for p in c.props("EXDATE") {
            exdates.extend(when_list(p)?);
        }
        let mut categories = Vec::new();
        for p in c.props("CATEGORIES") {
            categories.extend(
                split_list(&p.value)
                    .iter()
                    .map(|s| unescape_text(s.trim()))
                    .filter(|s| !s.is_empty()),
            );
        }
        let data = ItemData {
            uid,
            summary: text("SUMMARY").unwrap_or_default(),
            description: text("DESCRIPTION"),
            location: text("LOCATION"),
            start,
            end,
            due: if kind == ItemKind::Task {
                time("DUE")?
            } else {
                None
            },
            rrule: c.prop("RRULE").map(|p| p.value.trim().to_owned()),
            rdates,
            exdates,
            recurrence_id: time("RECURRENCE-ID")?,
            status: c
                .prop("STATUS")
                .map(|p| p.value.trim().to_ascii_uppercase()),
            completed: c.prop("COMPLETED").and_then(parse_utc),
            priority: c
                .prop("PRIORITY")
                .and_then(|p| p.value.trim().parse::<u8>().ok())
                .filter(|p| (1..=9).contains(p)),
            categories,
            alarms: c
                .components
                .iter()
                .filter(|s| s.name == "VALARM")
                .filter_map(parse_alarm)
                .collect(),
            sequence: c
                .prop("SEQUENCE")
                .and_then(|p| p.value.trim().parse().ok())
                .unwrap_or(0),
            extra_properties: c
                .properties
                .iter()
                .filter(|p| !MODELLED.contains(&p.name.as_str()))
                .cloned()
                .collect(),
            extra_components: c
                .components
                .iter()
                .filter(|s| s.name != "VALARM")
                .cloned()
                .collect(),
        };
        Ok((kind, data))
    }

    pub fn to_component(&self, kind: ItemKind, stamp: Timestamp) -> Component {
        let mut c = Component::new(kind.component());
        c.push(Property::new("UID", &self.uid));
        c.push(Property::new(
            "DTSTAMP",
            stamp.strftime("%Y%m%dT%H%M%SZ").to_string(),
        ));
        if let Some(s) = &self.start {
            c.push(s.to_ical("DTSTART"));
        }
        if kind == ItemKind::Event
            && let Some(e) = &self.end
        {
            c.push(e.to_ical("DTEND"));
        }
        if kind == ItemKind::Task
            && let Some(d) = &self.due
        {
            c.push(d.to_ical("DUE"));
        }
        if let Some(r) = &self.recurrence_id {
            c.push(r.to_ical("RECURRENCE-ID"));
        }
        if let Some(r) = &self.rrule {
            c.push(Property::new("RRULE", r));
        }
        for d in &self.rdates {
            c.push(d.to_ical("RDATE"));
        }
        for d in &self.exdates {
            c.push(d.to_ical("EXDATE"));
        }
        c.push(Property::text("SUMMARY", &self.summary));
        if let Some(d) = &self.description {
            c.push(Property::text("DESCRIPTION", d));
        }
        if let Some(l) = &self.location {
            c.push(Property::text("LOCATION", l));
        }
        if let Some(s) = &self.status {
            c.push(Property::new("STATUS", s));
        }
        if let Some(t) = self.completed {
            c.push(Property::new(
                "COMPLETED",
                t.strftime("%Y%m%dT%H%M%SZ").to_string(),
            ));
        }
        if let Some(p) = self.priority {
            c.push(Property::new("PRIORITY", p.to_string()));
        }
        if !self.categories.is_empty() {
            let v: Vec<String> = self
                .categories
                .iter()
                .map(|s| ical::escape_text(s))
                .collect();
            c.push(Property::new("CATEGORIES", v.join(",")));
        }
        if self.sequence > 0 {
            c.push(Property::new("SEQUENCE", self.sequence.to_string()));
        }
        c.properties.extend(self.extra_properties.iter().cloned());
        for a in &self.alarms {
            let mut v = Component::new("VALARM");
            v.push(Property::new("ACTION", "DISPLAY"));
            match (a.minutes_before, a.at) {
                (_, Some(at)) => v.push(
                    Property::new("TRIGGER", at.strftime("%Y%m%dT%H%M%SZ").to_string())
                        .with_param("VALUE", "DATE-TIME"),
                ),
                (Some(m), None) => {
                    let mut p =
                        Property::new("TRIGGER", IcalDuration::from_minutes(-m).to_string());
                    if a.relative_to_end {
                        p = p.with_param("RELATED", "END");
                    }
                    v.push(p);
                }
                (None, None) => continue,
            }
            v.push(Property::text(
                "DESCRIPTION",
                a.description.as_deref().unwrap_or(&self.summary),
            ));
            c.components.push(v);
        }
        c.components.extend(self.extra_components.iter().cloned());
        c
    }

    pub fn recurrence(&self) -> Option<Recurrence<'_>> {
        let start = self.start.as_ref()?;
        Some(Recurrence {
            start,
            rrule: self.rrule.as_deref(),
            rdates: &self.rdates,
            exdates: &self.exdates,
        })
    }

    pub fn is_recurring(&self) -> bool {
        self.rrule.is_some() || !self.rdates.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct ParsedCalendar {
    /// X-WR-CALNAME, if present.
    pub name: Option<String>,
    pub items: Vec<(ItemKind, ItemData)>,
    /// Components that could not be imported, with the reason.
    pub skipped: Vec<String>,
}

/// Parse an iCalendar document. Invalid VEVENT/VTODO components are skipped
/// (and reported) instead of failing the whole import.
pub fn parse_calendar(text: &str) -> Result<ParsedCalendar, ModelError> {
    let top = ical::parse(text).map_err(|e| ModelError(e.to_string()))?;
    let mut out = ParsedCalendar::default();
    let cals: Vec<&Component> = top.iter().filter(|c| c.name == "VCALENDAR").collect();
    if cals.is_empty() {
        return Err(ModelError("no VCALENDAR found".into()));
    }
    for cal in cals {
        if out.name.is_none() {
            out.name = cal
                .prop("X-WR-CALNAME")
                .map(Property::text_value)
                .filter(|n| !n.is_empty());
        }
        for c in &cal.components {
            match c.name.as_str() {
                "VEVENT" | "VTODO" => match ItemData::from_component(c) {
                    Ok(item) => out.items.push(item),
                    Err(e) => out.skipped.push(format!(
                        "{} {}: {e}",
                        c.name,
                        c.prop("UID")
                            .map(|p| p.value.as_str())
                            .unwrap_or("(no UID)")
                    )),
                },
                // VTIMEZONE: TZIDs are resolved to IANA zones instead (Windows names via CLDR).
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Write a VCALENDAR containing `items`.
pub fn write_calendar(
    name: Option<&str>,
    items: &[(ItemKind, &ItemData)],
    stamp: Timestamp,
) -> String {
    let mut cal = Component::new("VCALENDAR");
    cal.push(Property::new("VERSION", "2.0"));
    cal.push(Property::new("PRODID", "-//t-org//t-org calendar//EN"));
    cal.push(Property::new("CALSCALE", "GREGORIAN"));
    if let Some(n) = name {
        cal.push(Property::text("X-WR-CALNAME", n));
    }
    for (kind, item) in items {
        cal.components.push(item.to_component(*kind, stamp));
    }
    cal.to_ics()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTLOOK: &str = "BEGIN:VCALENDAR\r
PRODID:-//Microsoft Corporation//Outlook 16.0 MIMEDIR//EN\r
VERSION:2.0\r
X-WR-CALNAME:Work\r
BEGIN:VTIMEZONE\r
TZID:Pacific Standard Time\r
BEGIN:STANDARD\r
DTSTART:16011104T020000\r
RRULE:FREQ=YEARLY;BYDAY=1SU;BYMONTH=11\r
TZOFFSETFROM:-0700\r
TZOFFSETTO:-0800\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
UID:040000008200E00074C5B7101A82E008\r
DTSTART;TZID=Pacific Standard Time:20260105T090000\r
DURATION:PT30M\r
RRULE:FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20260301T170000Z\r
EXDATE;TZID=Pacific Standard Time:20260107T090000,20260112T090000\r
SUMMARY:Sync\\, weekly\r
ORGANIZER;CN=Boss:mailto:boss@example.com\r
ATTENDEE;CN=\"Doe, Jane\";PARTSTAT=ACCEPTED:mailto:jane@example.com\r
X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r
CATEGORIES:Work,Team\r
BEGIN:VALARM\r
TRIGGER:-PT15M\r
ACTION:DISPLAY\r
DESCRIPTION:Reminder\r
END:VALARM\r
END:VEVENT\r
BEGIN:VEVENT\r
UID:040000008200E00074C5B7101A82E008\r
RECURRENCE-ID;TZID=Pacific Standard Time:20260119T090000\r
DTSTART;TZID=Pacific Standard Time:20260119T100000\r
DTEND;TZID=Pacific Standard Time:20260119T103000\r
SUMMARY:Sync (moved)\r
END:VEVENT\r
BEGIN:VTODO\r
UID:task-1\r
SUMMARY:File taxes\r
DUE;VALUE=DATE:20260415\r
PRIORITY:1\r
STATUS:NEEDS-ACTION\r
END:VTODO\r
BEGIN:VEVENT\r
SUMMARY:broken, no uid\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn imports_outlook_style_calendar() {
        let cal = parse_calendar(OUTLOOK).unwrap();
        assert_eq!(cal.name.as_deref(), Some("Work"));
        assert_eq!(cal.items.len(), 3);
        assert_eq!(cal.skipped.len(), 1);

        let (kind, ev) = &cal.items[0];
        assert_eq!(*kind, ItemKind::Event);
        assert_eq!(ev.summary, "Sync, weekly");
        assert_eq!(
            ev.start.as_ref().unwrap().to_string(),
            "2026-01-05T09:00:00[America/Los_Angeles]"
        );
        assert_eq!(
            ev.end.as_ref().unwrap().to_string(),
            "2026-01-05T09:30:00[America/Los_Angeles]"
        );
        assert_eq!(ev.exdates.len(), 2);
        assert_eq!(ev.categories, vec!["Work", "Team"]);
        assert_eq!(
            ev.alarms,
            vec![Alarm {
                description: Some("Reminder".into()),
                ..Alarm::before(15)
            }]
        );
        let names: Vec<&str> = ev
            .extra_properties
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["ORGANIZER", "ATTENDEE", "X-MICROSOFT-CDO-BUSYSTATUS"]
        );

        let (_, moved) = &cal.items[1];
        assert_eq!(
            moved.recurrence_id.as_ref().unwrap().to_string(),
            "2026-01-19T09:00:00[America/Los_Angeles]"
        );

        let (kind, task) = &cal.items[2];
        assert_eq!(*kind, ItemKind::Task);
        assert_eq!(task.due.as_ref().unwrap().to_string(), "2026-04-15");
        assert_eq!(task.priority, Some(1));
    }

    #[test]
    fn export_round_trip_keeps_unknown_properties() {
        let cal = parse_calendar(OUTLOOK).unwrap();
        let stamp: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let items: Vec<(ItemKind, &ItemData)> = cal.items.iter().map(|(k, d)| (*k, d)).collect();
        let text = write_calendar(cal.name.as_deref(), &items, stamp);
        assert!(
            text.contains("ATTENDEE;CN=\"Doe, Jane\";PARTSTAT=ACCEPTED:mailto:jane@example.com")
        );
        assert!(text.contains("DTSTART;TZID=America/Los_Angeles:20260105T090000"));
        assert!(text.contains("TRIGGER:-PT15M"));
        let again = parse_calendar(&text).unwrap();
        assert_eq!(again.items, cal.items);
    }

    #[test]
    fn alarm_validation() {
        assert!(Alarm::before(30).validate().is_ok());
        assert!(Alarm::before(MAX_ALARM_MINUTES + 1).validate().is_err());
        assert!(
            Alarm {
                minutes_before: None,
                at: None,
                relative_to_end: false,
                description: None
            }
            .validate()
            .is_err()
        );
    }
}
