//! iCalendar (RFC 5545) content-line parser and writer.
//!
//! This layer is purely syntactic: components, properties and parameters with
//! raw values. It is lossless for anything it does not interpret, so unknown
//! properties survive a parse → write round trip. Value types (dates, text,
//! durations) are decoded by the callers.
//!
//! Input is treated as untrusted: size, line length and nesting are bounded.

use serde::{Deserialize, Serialize};

pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 12;
const FOLD_AT: usize = 75;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<Param>,
    /// Raw value, still escaped as on the wire (see [`unescape_text`]).
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    #[serde(default)]
    pub properties: Vec<Property>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("iCalendar line {line}: {message}")]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

fn err(line: usize, message: impl Into<String>) -> ParseError {
    ParseError {
        line,
        message: message.into(),
    }
}

impl Property {
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.into(),
        }
    }

    /// A TEXT-valued property; `text` is escaped for the wire.
    pub fn text(name: &str, text: &str) -> Self {
        Self::new(name, escape_text(text))
    }

    pub fn with_param(mut self, name: &str, value: impl Into<String>) -> Self {
        self.params.push(Param {
            name: name.to_ascii_uppercase(),
            values: vec![value.into()],
        });
        self
    }

    /// First value of a parameter (names are case-insensitive).
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .and_then(|p| p.values.first())
            .map(String::as_str)
    }

    /// The value decoded as TEXT.
    pub fn text_value(&self) -> String {
        unescape_text(&self.value)
    }

    /// Serialize as one (unfolded) content line without the line break.
    pub fn to_line(&self) -> String {
        let mut s = self.name.clone();
        for p in &self.params {
            s.push(';');
            s.push_str(&p.name);
            s.push('=');
            for (i, v) in p.values.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                write_param_value(&mut s, v);
            }
        }
        s.push(':');
        // A raw CR or LF in a value would inject extra content lines.
        s.push_str(&self.value.replace(['\r', '\n'], " "));
        s
    }
}

impl Component {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            properties: Vec::new(),
            components: Vec::new(),
        }
    }

    pub fn prop(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn props<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Property> + 'a {
        self.properties
            .iter()
            .filter(move |p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn push(&mut self, p: Property) {
        self.properties.push(p);
    }

    /// Serialize with CRLF line endings and 75-octet folding.
    pub fn to_ics(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        fold_into(out, &format!("BEGIN:{}", self.name));
        for p in &self.properties {
            fold_into(out, &p.to_line());
        }
        for c in &self.components {
            c.write(out);
        }
        fold_into(out, &format!("END:{}", self.name));
    }
}

/// Parse iCalendar text into its top-level components (normally one VCALENDAR).
/// Accepts CRLF or bare LF line endings.
pub fn parse(text: &str) -> Result<Vec<Component>, ParseError> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(err(0, "input is too large"));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut stack: Vec<Component> = Vec::new();
    let mut top = Vec::new();
    for (line_no, line) in unfold(text)? {
        if line.trim().is_empty() {
            continue;
        }
        let prop = parse_line(&line).map_err(|m| err(line_no, m))?;
        if prop.name == "BEGIN" {
            if stack.len() >= MAX_DEPTH {
                return Err(err(line_no, "components are nested too deeply"));
            }
            let name = prop.value.trim().to_ascii_uppercase();
            if name.is_empty() {
                return Err(err(line_no, "BEGIN without a component name"));
            }
            stack.push(Component::new(&name));
        } else if prop.name == "END" {
            let name = prop.value.trim().to_ascii_uppercase();
            let Some(c) = stack.pop() else {
                return Err(err(line_no, format!("END:{name} without BEGIN")));
            };
            if c.name != name {
                return Err(err(
                    line_no,
                    format!("END:{name} does not match BEGIN:{}", c.name),
                ));
            }
            match stack.last_mut() {
                Some(parent) => parent.components.push(c),
                None => top.push(c),
            }
        } else {
            match stack.last_mut() {
                Some(c) => c.properties.push(prop),
                None => {
                    return Err(err(
                        line_no,
                        format!("property {} outside a component", prop.name),
                    ));
                }
            }
        }
    }
    if let Some(c) = stack.last() {
        return Err(err(0, format!("BEGIN:{} is never closed", c.name)));
    }
    Ok(top)
}

/// Undo line folding (RFC 5545 §3.1). Returns (first physical line number, logical line).
fn unfold(text: &str) -> Result<Vec<(usize, String)>, ParseError> {
    let mut out: Vec<(usize, String)> = Vec::new();
    for (i, raw) in text.split('\n').enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(cont) = raw.strip_prefix([' ', '\t']) {
            match out.last_mut() {
                Some((_, prev)) => {
                    prev.push_str(cont);
                    if prev.len() > MAX_LINE_BYTES {
                        return Err(err(i + 1, "line is too long"));
                    }
                }
                None => return Err(err(i + 1, "continuation line at start of input")),
            }
        } else {
            if raw.len() > MAX_LINE_BYTES {
                return Err(err(i + 1, "line is too long"));
            }
            out.push((i + 1, raw.to_owned()));
        }
    }
    Ok(out)
}

fn parse_line(line: &str) -> Result<Property, String> {
    let bytes = line.as_bytes();
    let name_end = line.find([';', ':']).ok_or("missing ':' in content line")?;
    let name = &line[..name_end];
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(format!("invalid property name {name:?}"));
    }
    let mut params = Vec::new();
    let mut i = name_end;
    while bytes[i] == b';' {
        i += 1;
        let eq = line[i..]
            .find('=')
            .map(|p| p + i)
            .ok_or("parameter without '='")?;
        let pname = &line[i..eq];
        if pname.is_empty()
            || !pname
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(format!("invalid parameter name {pname:?}"));
        }
        i = eq + 1;
        let mut values = Vec::new();
        loop {
            if bytes.get(i) == Some(&b'"') {
                let close = line[i + 1..]
                    .find('"')
                    .map(|p| p + i + 1)
                    .ok_or("unterminated quoted parameter")?;
                values.push(caret_decode(&line[i + 1..close]));
                i = close + 1;
            } else {
                let end = line[i..]
                    .find([',', ';', ':'])
                    .map(|p| p + i)
                    .ok_or("missing ':' after parameters")?;
                values.push(caret_decode(&line[i..end]));
                i = end;
            }
            match bytes.get(i) {
                Some(b',') => i += 1,
                Some(b';') | Some(b':') => break,
                _ => return Err("malformed parameter value".into()),
            }
        }
        params.push(Param {
            name: pname.to_ascii_uppercase(),
            values,
        });
    }
    if bytes.get(i) != Some(&b':') {
        return Err("missing ':' before value".into());
    }
    Ok(Property {
        name: name.to_ascii_uppercase(),
        params,
        value: line[i + 1..].to_owned(),
    })
}

/// RFC 6868 parameter value encoding: ^n newline, ^^ caret, ^' double quote.
fn caret_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '^' {
            match chars.peek() {
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('^') => {
                    out.push('^');
                    chars.next();
                }
                Some('\'') => {
                    out.push('"');
                    chars.next();
                }
                _ => out.push('^'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn write_param_value(out: &mut String, v: &str) {
    let mut enc = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '^' => enc.push_str("^^"),
            '\n' => enc.push_str("^n"),
            '"' => enc.push_str("^'"),
            '\r' => {}
            c => enc.push(c),
        }
    }
    if enc.contains([':', ';', ',']) {
        out.push('"');
        out.push_str(&enc);
        out.push('"');
    } else {
        out.push_str(&enc);
    }
}

/// Append `line` folded at 75 octets (never splitting a UTF-8 character), with CRLF.
fn fold_into(out: &mut String, line: &str) {
    let mut start = 0;
    let mut first = true;
    while start < line.len() {
        let budget = if first { FOLD_AT } else { FOLD_AT - 1 };
        let mut end = (start + budget).min(line.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        if !first {
            out.push(' ');
        }
        out.push_str(&line[start..end]);
        out.push_str("\r\n");
        start = end;
        first = false;
    }
    if line.is_empty() {
        out.push_str("\r\n");
    }
}

/// Escape TEXT values (RFC 5545 §3.3.11).
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split a comma-separated list value, respecting `\,` escapes.
pub fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            cur.push('\\');
            cur.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ',' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Test//EN\r\n\
BEGIN:VEVENT\r\n\
UID:abc@example.com\r\n\
DTSTART;TZID=\"America/New_York\":20260105T090000\r\n\
SUMMARY:Standup\\, daily\\; really\r\n\
DESCRIPTION:Line one\\nLine two with a very long text that will need to be fol\r\n ded across lines\r\n\
ATTENDEE;CN=\"Doe, Jane\";ROLE=REQ-PARTICIPANT:mailto:jane@example.com\r\n\
X-CUSTOM;X-PARAM=a,b:keep me\r\n\
BEGIN:VALARM\r\n\
TRIGGER:-PT15M\r\n\
ACTION:DISPLAY\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn parses_structure_params_and_folding() {
        let cal = parse(SAMPLE).unwrap();
        assert_eq!(cal.len(), 1);
        let ev = &cal[0].components[0];
        assert_eq!(ev.name, "VEVENT");
        assert_eq!(
            ev.prop("dtstart").unwrap().param("tzid"),
            Some("America/New_York")
        );
        assert_eq!(
            ev.prop("SUMMARY").unwrap().text_value(),
            "Standup, daily; really"
        );
        assert!(
            ev.prop("DESCRIPTION")
                .unwrap()
                .text_value()
                .ends_with("folded across lines")
        );
        let att = ev.prop("ATTENDEE").unwrap();
        assert_eq!(att.param("CN"), Some("Doe, Jane"));
        assert_eq!(att.value, "mailto:jane@example.com");
        assert_eq!(
            ev.prop("X-CUSTOM").unwrap().params[0].values,
            vec!["a", "b"]
        );
        assert_eq!(ev.components[0].prop("TRIGGER").unwrap().value, "-PT15M");
    }

    #[test]
    fn round_trips_losslessly_and_folds_at_75_octets() {
        let cal = parse(SAMPLE).unwrap();
        let out = cal[0].to_ics();
        assert!(out.lines().all(|l| l.len() <= 75), "{out}");
        assert_eq!(parse(&out).unwrap(), cal);
        // Multi-byte characters are never split by folding.
        let mut c = Component::new("VEVENT");
        c.push(Property::text("SUMMARY", &"日本語のテキスト".repeat(20)));
        let back = parse(&c.to_ics()).unwrap();
        assert_eq!(
            back[0].prop("SUMMARY").unwrap().text_value(),
            "日本語のテキスト".repeat(20)
        );
    }

    #[test]
    fn values_cannot_inject_lines_and_params_are_encoded() {
        let mut c = Component::new("VEVENT");
        c.push(Property::new(
            "SUMMARY",
            "evil\r\nEND:VEVENT\r\nBEGIN:VTODO",
        ));
        c.push(Property::new("ATTENDEE", "mailto:x@y").with_param("CN", "Say \"hi\"; ok\nbye^"));
        let back = parse(&c.to_ics()).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].properties.len(), 2);
        assert_eq!(
            back[0].prop("ATTENDEE").unwrap().param("CN"),
            Some("Say \"hi\"; ok\nbye^")
        );
        let text = "a\\b;c,d\ne";
        assert_eq!(unescape_text(&escape_text(text)), text);
    }

    #[test]
    fn rejects_malformed_input() {
        for bad in [
            "BEGIN:VCALENDAR\nEND:VEVENT\n",
            "BEGIN:VCALENDAR\n",
            "SUMMARY:outside\n",
            "BEGIN:VCALENDAR\nNO COLON HERE\nEND:VCALENDAR\n",
            "BEGIN:VCALENDAR\nX;P=\"unterminated:v\nEND:VCALENDAR\n",
            " leading continuation\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let deep = "BEGIN:A\n".repeat(50) + &"END:A\n".repeat(50);
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn tolerates_bare_lf_bom_and_blank_lines() {
        let cal = parse("\u{feff}BEGIN:VCALENDAR\n\nVERSION:2.0\nEND:VCALENDAR").unwrap();
        assert_eq!(cal[0].prop("VERSION").unwrap().value, "2.0");
        assert_eq!(split_list("a\\,b,c"), vec!["a\\,b", "c"]);
    }
}
