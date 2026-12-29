//! Calendar time values.
//!
//! [`When`] mirrors iCalendar's three kinds of start/end values:
//! - `Date`: all-day, no time and no zone (`2026-01-05`)
//! - `Zoned`: wall-clock time in an IANA zone (`2026-01-05T09:00:00[America/New_York]`);
//!   UTC times are `Zoned` with zone `UTC`
//! - `Floating`: wall-clock time in whatever zone the viewer is in (`2026-01-05T09:00:00`)
//!
//! The string forms above are also the JSON representation.

use std::fmt;
use std::str::FromStr;

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ical::Property;
use crate::windows_zones::WINDOWS_TO_IANA;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum When {
    Date(Date),
    Zoned { datetime: DateTime, tz: String },
    Floating(DateTime),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TimeError(pub String);

fn terr(m: impl Into<String>) -> TimeError {
    TimeError(m.into())
}

/// Resolve a TZID as found in the wild to an IANA zone name:
/// IANA names, Windows names (Outlook/Exchange, via CLDR) and the
/// `/mozilla.org/.../Area/City` style some older clients write.
pub fn resolve_tzid(tzid: &str) -> Option<String> {
    let t = tzid.trim().trim_matches('"');
    if t.eq_ignore_ascii_case("utc") || t.eq_ignore_ascii_case("z") || t.eq_ignore_ascii_case("gmt")
    {
        return Some("UTC".into());
    }
    if TimeZone::get(t).is_ok() {
        return Some(t.to_owned());
    }
    if let Ok(i) = WINDOWS_TO_IANA.binary_search_by(|(w, _)| (*w).cmp(t)) {
        return Some(WINDOWS_TO_IANA[i].1.to_owned());
    }
    if let Some((_, iana)) = WINDOWS_TO_IANA
        .iter()
        .find(|(w, _)| w.eq_ignore_ascii_case(t))
    {
        return Some((*iana).to_owned());
    }
    // "/mozilla.org/20050126_1/America/New_York", "/citadel.org/.../Europe/Berlin"
    let parts: Vec<&str> = t.split('/').filter(|p| !p.is_empty()).collect();
    for n in (1..=parts.len().min(3)).rev() {
        let candidate = parts[parts.len() - n..].join("/");
        if TimeZone::get(&candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

pub(crate) fn zone(name: &str) -> Result<TimeZone, TimeError> {
    TimeZone::get(name).map_err(|_| terr(format!("unknown time zone {name:?}")))
}

impl When {
    pub fn zoned(datetime: DateTime, tz: &str) -> Result<Self, TimeError> {
        let tz = resolve_tzid(tz).ok_or_else(|| terr(format!("unknown time zone {tz:?}")))?;
        Ok(When::Zoned { datetime, tz })
    }

    pub fn is_date(&self) -> bool {
        matches!(self, When::Date(_))
    }

    /// The instant this value denotes. All-day and floating values are
    /// interpreted in `viewer` (the user's zone). DST gaps resolve forward,
    /// overlaps to the earlier time (RFC 5545 §3.3.5).
    pub fn to_timestamp(&self, viewer: &TimeZone) -> Result<Timestamp, TimeError> {
        let zdt = match self {
            When::Date(d) => d
                .to_datetime(jiff::civil::Time::midnight())
                .to_zoned_datetime(viewer.clone()),
            When::Floating(dt) => dt.to_zoned_datetime(viewer.clone()),
            When::Zoned { datetime, tz } => datetime.to_zoned_datetime(zone(tz)?),
        };
        zdt.map(|z| z.timestamp()).map_err(|e| terr(e.to_string()))
    }

    /// Wall-clock date-time (all-day values are midnight).
    pub fn civil(&self) -> DateTime {
        match self {
            When::Date(d) => d.to_datetime(jiff::civil::Time::midnight()),
            When::Floating(dt) | When::Zoned { datetime: dt, .. } => *dt,
        }
    }

    /// Same kind of value as `self`, with the wall-clock time of `instant`
    /// (used to turn an instant computed for a zoned event back into a `When`).
    pub fn from_timestamp_like(
        &self,
        instant: Timestamp,
        viewer: &TimeZone,
    ) -> Result<When, TimeError> {
        Ok(match self {
            When::Date(_) => When::Date(instant.to_zoned_datetime(viewer.clone()).date()),
            When::Floating(_) => {
                When::Floating(instant.to_zoned_datetime(viewer.clone()).datetime())
            }
            When::Zoned { tz, .. } => When::Zoned {
                datetime: instant.to_zoned_datetime(zone(tz)?).datetime(),
                tz: tz.clone(),
            },
        })
    }

    /// Add an iCalendar duration: days are nominal (calendar days, DST-safe),
    /// seconds are exact.
    pub fn add(&self, d: &IcalDuration) -> Result<When, TimeError> {
        let sign = if d.negative { -1 } else { 1 };
        let days = sign * d.days;
        let secs = sign * d.seconds;
        let overflow = |_| terr("date out of range");
        Ok(match self {
            When::Date(date) => {
                if secs != 0 {
                    return Err(terr("an all-day value can only move by whole days"));
                }
                When::Date(
                    date.checked_add(jiff::Span::new().days(days))
                        .map_err(overflow)?,
                )
            }
            When::Floating(dt) => When::Floating(
                dt.checked_add(jiff::Span::new().days(days))
                    .and_then(|x| x.checked_add(SignedDuration::from_secs(secs)))
                    .map_err(overflow)?,
            ),
            When::Zoned { datetime, tz } => {
                let shifted = datetime
                    .checked_add(jiff::Span::new().days(days))
                    .map_err(overflow)?;
                let z = shifted
                    .to_zoned_datetime(zone(tz)?)
                    .map_err(|e| terr(e.to_string()))?;
                let z = z
                    .checked_add(SignedDuration::from_secs(secs))
                    .map_err(overflow)?;
                When::Zoned {
                    datetime: z.datetime(),
                    tz: tz.clone(),
                }
            }
        })
    }

    /// Decode a DTSTART/DTEND/DUE/RECURRENCE-ID/EXDATE-style property value.
    pub fn from_ical(prop: &Property) -> Result<When, TimeError> {
        Self::from_ical_value(prop.value.trim(), prop.param("VALUE"), prop.param("TZID"))
    }

    pub fn from_ical_value(
        v: &str,
        value_type: Option<&str>,
        tzid: Option<&str>,
    ) -> Result<When, TimeError> {
        let is_date = value_type.is_some_and(|t| t.eq_ignore_ascii_case("DATE")) || v.len() == 8;
        if is_date {
            return parse_ical_date(v).map(When::Date);
        }
        let (body, utc) = match v.strip_suffix(['Z', 'z']) {
            Some(b) => (b, true),
            None => (v, false),
        };
        let (d, t) = body
            .split_once(['T', 't'])
            .ok_or_else(|| terr(format!("bad DATE-TIME {v:?}")))?;
        let date = parse_ical_date(d)?;
        if t.len() != 6 || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(terr(format!("bad DATE-TIME {v:?}")));
        }
        let n = |i: usize| t[i..i + 2].parse::<i8>().unwrap_or(-1);
        let sec = n(4).min(59); // leap second 60 -> 59
        let time = jiff::civil::Time::new(n(0), n(2), sec, 0)
            .map_err(|_| terr(format!("bad time {v:?}")))?;
        let dt = date.to_datetime(time);
        if utc {
            return Ok(When::Zoned {
                datetime: dt,
                tz: "UTC".into(),
            });
        }
        match tzid {
            Some(id) => When::zoned(dt, id),
            None => Ok(When::Floating(dt)),
        }
    }

    /// Encode as an iCalendar property (`TZID` parameter or `Z` suffix as needed).
    pub fn to_ical(&self, name: &str) -> Property {
        match self {
            When::Date(d) => Property::new(name, fmt_ical_date(*d)).with_param("VALUE", "DATE"),
            When::Floating(dt) => Property::new(name, fmt_ical_datetime(*dt)),
            When::Zoned { datetime, tz } if tz == "UTC" => {
                Property::new(name, format!("{}Z", fmt_ical_datetime(*datetime)))
            }
            When::Zoned { datetime, tz } => {
                Property::new(name, fmt_ical_datetime(*datetime)).with_param("TZID", tz)
            }
        }
    }

    /// Parse user/agent input. Accepted forms:
    /// - `2026-01-05` (all-day)
    /// - `2026-01-05T09:00[:00]` or `2026-01-05 09:00` (wall time in `default_tz`)
    /// - `2026-01-05T09:00:00Z` / `...+02:00` (an instant; shown in `default_tz`)
    /// - `2026-01-05T09:00:00[Europe/Berlin]` (wall time in that zone)
    /// - `floating:2026-01-05T09:00` (explicitly zone-less)
    pub fn parse_input(s: &str, default_tz: &str) -> Result<When, TimeError> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("floating:") {
            return rest
                .trim()
                .parse::<DateTime>()
                .map(When::Floating)
                .map_err(|e| terr(e.to_string()));
        }
        if s.len() == 10 {
            return s
                .parse::<Date>()
                .map(When::Date)
                .map_err(|_| terr(format!("invalid date {s:?}")));
        }
        let s = s.replacen(' ', "T", 1);
        if let Some(open) = s.find('[') {
            let tz = s[open + 1..].trim_end_matches(']');
            let dt: DateTime = s[..open]
                .parse()
                .map_err(|e: jiff::Error| terr(e.to_string()))?;
            return When::zoned(dt, tz);
        }
        if let Ok(dt) = s.parse::<DateTime>()
            && !s.ends_with(['Z', 'z'])
            && !s[10..].contains(['+', '-'])
        {
            return When::zoned(dt, default_tz);
        }
        let ts: Timestamp = s.parse().map_err(|_| {
            terr(format!(
                "invalid date/time {s:?}; use YYYY-MM-DD or YYYY-MM-DDTHH:MM"
            ))
        })?;
        let tz = zone(default_tz)?;
        Ok(When::Zoned {
            datetime: ts.to_zoned_datetime(tz).datetime(),
            tz: default_tz.to_owned(),
        })
    }

    /// Human-friendly rendering in the viewer's zone (used for agent output).
    pub fn display_in(&self, viewer: &TimeZone) -> String {
        match self {
            When::Date(d) => d.strftime("%a %Y-%m-%d").to_string(),
            When::Floating(dt) => dt.strftime("%a %Y-%m-%d %H:%M").to_string(),
            When::Zoned { .. } => match self.to_timestamp(viewer) {
                Ok(ts) => ts
                    .to_zoned_datetime(viewer.clone())
                    .strftime("%a %Y-%m-%d %H:%M")
                    .to_string(),
                Err(_) => self.to_string(),
            },
        }
    }
}

fn parse_ical_date(s: &str) -> Result<Date, TimeError> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(terr(format!("bad DATE {s:?}")));
    }
    let y: i16 = s[0..4].parse().map_err(|_| terr("bad year"))?;
    let m: i8 = s[4..6].parse().map_err(|_| terr("bad month"))?;
    let d: i8 = s[6..8].parse().map_err(|_| terr("bad day"))?;
    Date::new(y, m, d).map_err(|_| terr(format!("invalid date {s:?}")))
}

fn fmt_ical_date(d: Date) -> String {
    format!("{:04}{:02}{:02}", d.year(), d.month(), d.day())
}

fn fmt_ical_datetime(dt: DateTime) -> String {
    format!(
        "{}T{:02}{:02}{:02}",
        fmt_ical_date(dt.date()),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            When::Date(d) => write!(f, "{d}"),
            When::Floating(dt) => write!(f, "{}", dt.strftime("%Y-%m-%dT%H:%M:%S")),
            When::Zoned { datetime, tz } => {
                write!(f, "{}[{tz}]", datetime.strftime("%Y-%m-%dT%H:%M:%S"))
            }
        }
    }
}

impl FromStr for When {
    type Err = TimeError;
    /// Parse the canonical string form (see module docs).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.len() == 10 {
            return s
                .parse::<Date>()
                .map(When::Date)
                .map_err(|_| terr(format!("invalid date {s:?}")));
        }
        if let Some(open) = s.find('[') {
            let tz = s[open + 1..].trim_end_matches(']');
            let dt: DateTime = s[..open]
                .parse()
                .map_err(|e: jiff::Error| terr(e.to_string()))?;
            return When::zoned(dt, tz);
        }
        s.parse::<DateTime>()
            .map(When::Floating)
            .map_err(|e| terr(e.to_string()))
    }
}

impl Serialize for When {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for When {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// An iCalendar DURATION (RFC 5545 §3.3.6): weeks/days are nominal, H/M/S exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IcalDuration {
    pub negative: bool,
    pub days: i64,
    pub seconds: i64,
}

impl IcalDuration {
    pub fn parse(s: &str) -> Result<Self, TimeError> {
        let bad = || terr(format!("bad DURATION {s:?}"));
        let s = s.trim();
        let (negative, rest) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let rest = rest.strip_prefix(['P', 'p']).ok_or_else(bad)?;
        let (mut days, mut seconds, mut num, mut in_time, mut any) =
            (0i64, 0i64, String::new(), false, false);
        let mut time_units = false;
        for c in rest.chars() {
            match c.to_ascii_uppercase() {
                '0'..='9' => num.push(c),
                'T' if !in_time && num.is_empty() => in_time = true,
                unit => {
                    let n: i64 = num.parse().map_err(|_| bad())?;
                    num.clear();
                    any = true;
                    time_units |= in_time;
                    let add = |acc: i64, mul: i64| acc.checked_add(n.checked_mul(mul)?);
                    match (unit, in_time) {
                        ('W', false) => days = add(days, 7).ok_or_else(bad)?,
                        ('D', false) => days = add(days, 1).ok_or_else(bad)?,
                        ('H', true) => seconds = add(seconds, 3600).ok_or_else(bad)?,
                        ('M', true) => seconds = add(seconds, 60).ok_or_else(bad)?,
                        ('S', true) => seconds = add(seconds, 1).ok_or_else(bad)?,
                        _ => return Err(bad()),
                    }
                }
            }
        }
        if !num.is_empty()
            || !any
            || (in_time && !time_units)
            || days > 1_000_000
            || seconds > 86_400 * 1_000_000
        {
            return Err(bad());
        }
        Ok(Self {
            negative,
            days,
            seconds,
        })
    }

    pub fn from_minutes(m: i64) -> Self {
        Self {
            negative: m < 0,
            days: 0,
            seconds: m.abs() * 60,
        }
    }

    /// Total length treating days as 24h (for alarms and display).
    pub fn approx_seconds(&self) -> i64 {
        let s = self.days * 86_400 + self.seconds;
        if self.negative { -s } else { s }
    }
}

impl fmt::Display for IcalDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negative {
            write!(f, "-")?;
        }
        write!(f, "P")?;
        if self.days > 0 {
            write!(f, "{}D", self.days)?;
        }
        if self.seconds > 0 || self.days == 0 {
            write!(f, "T")?;
            let (h, m, s) = (
                self.seconds / 3600,
                self.seconds % 3600 / 60,
                self.seconds % 60,
            );
            if h > 0 {
                write!(f, "{h}H")?;
            }
            if m > 0 {
                write!(f, "{m}M")?;
            }
            if s > 0 || (h == 0 && m == 0) {
                write!(f, "{s}S")?;
            }
        }
        Ok(())
    }
}

/// Exact length between two values of the same kind, as an iCalendar duration
/// (whole days for all-day values).
pub fn duration_between(
    start: &When,
    end: &When,
    viewer: &TimeZone,
) -> Result<IcalDuration, TimeError> {
    match (start, end) {
        (When::Date(a), When::Date(b)) => {
            let days = a.until(*b).map_err(|e| terr(e.to_string()))?.get_days() as i64;
            Ok(IcalDuration {
                negative: days < 0,
                days: days.abs(),
                seconds: 0,
            })
        }
        _ => {
            let secs =
                end.to_timestamp(viewer)?.as_second() - start.to_timestamp(viewer)?.as_second();
            Ok(IcalDuration {
                negative: secs < 0,
                days: 0,
                seconds: secs.abs(),
            })
        }
    }
}

pub(crate) fn zoned_from_occur(z: &ZonedDateTime) -> When {
    When::Zoned {
        datetime: z.datetime(),
        tz: z.time_zone().iana_name().unwrap_or("UTC").to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_string_round_trip() {
        for s in [
            "2026-01-05",
            "2026-01-05T09:00:00",
            "2026-01-05T09:00:00[America/New_York]",
            "2026-01-05T09:00:00[UTC]",
        ] {
            let w: When = s.parse().unwrap();
            assert_eq!(w.to_string(), s);
            let json = serde_json::to_string(&w).unwrap();
            assert_eq!(serde_json::from_str::<When>(&json).unwrap(), w);
        }
        assert!("2026-02-30".parse::<When>().is_err());
        assert!("2026-01-05T09:00:00[Mars/Base]".parse::<When>().is_err());
    }

    #[test]
    fn ical_values() {
        let w = When::from_ical_value("20260105T090000", None, Some("W. Europe Standard Time"))
            .unwrap();
        assert_eq!(w.to_string(), "2026-01-05T09:00:00[Europe/Berlin]");
        let w = When::from_ical_value("20260105T090000Z", None, None).unwrap();
        assert_eq!(w.to_string(), "2026-01-05T09:00:00[UTC]");
        let p = w.to_ical("DTSTART");
        assert_eq!(p.to_line(), "DTSTART:20260105T090000Z");
        let d = When::from_ical_value("20260105", Some("DATE"), None).unwrap();
        assert_eq!(
            d.to_ical("DTSTART").to_line(),
            "DTSTART;VALUE=DATE:20260105"
        );
        let z = When::from_ical_value(
            "20260105T090000",
            None,
            Some("/mozilla.org/20050126_1/America/New_York"),
        )
        .unwrap();
        assert_eq!(
            z.to_ical("DTSTART").to_line(),
            "DTSTART;TZID=America/New_York:20260105T090000"
        );
        assert!(
            When::from_ical_value("20260105T090000", None, Some("Nowhere Standard Time")).is_err()
        );
        assert!(When::from_ical_value("2026010", None, None).is_err());
    }

    #[test]
    fn every_windows_zone_maps_to_a_known_iana_zone() {
        assert!(
            WINDOWS_TO_IANA.windows(2).all(|w| w[0].0 < w[1].0),
            "table must be sorted"
        );
        for (win, iana) in WINDOWS_TO_IANA {
            assert!(TimeZone::get(iana).is_ok(), "{win} -> {iana}");
        }
        assert_eq!(
            resolve_tzid("Pacific Standard Time").as_deref(),
            Some("America/Los_Angeles")
        );
    }

    #[test]
    fn user_input_forms() {
        let tz = "America/Los_Angeles";
        assert_eq!(
            When::parse_input("2026-01-05", tz).unwrap().to_string(),
            "2026-01-05"
        );
        assert_eq!(
            When::parse_input("2026-01-05 09:30", tz)
                .unwrap()
                .to_string(),
            "2026-01-05T09:30:00[America/Los_Angeles]"
        );
        assert_eq!(
            When::parse_input("2026-01-05T17:30:00Z", tz)
                .unwrap()
                .to_string(),
            "2026-01-05T09:30:00[America/Los_Angeles]"
        );
        assert_eq!(
            When::parse_input("2026-01-05T09:00[Asia/Tokyo]", tz)
                .unwrap()
                .to_string(),
            "2026-01-05T09:00:00[Asia/Tokyo]"
        );
        assert!(When::parse_input("next tuesday", tz).is_err());
    }

    #[test]
    fn durations_and_dst_safe_addition() {
        let d = IcalDuration::parse("P1W2DT3H4M5S").unwrap();
        assert_eq!((d.days, d.seconds), (9, 3 * 3600 + 4 * 60 + 5));
        assert_eq!(
            IcalDuration::parse("-PT15M").unwrap().approx_seconds(),
            -900
        );
        assert_eq!(IcalDuration::parse("PT15M").unwrap().to_string(), "PT15M");
        for bad in ["P", "PT", "1D", "P1H", "PT1D", "P1DT"] {
            assert!(IcalDuration::parse(bad).is_err(), "{bad}");
        }
        // One nominal day across the spring-forward change keeps 09:00 wall time.
        let w: When = "2026-03-07T09:00:00[America/New_York]".parse().unwrap();
        let next = w
            .add(&IcalDuration {
                negative: false,
                days: 1,
                seconds: 0,
            })
            .unwrap();
        assert_eq!(next.to_string(), "2026-03-08T09:00:00[America/New_York]");
    }
}
