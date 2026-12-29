//! Minimal namespace-aware XML tree for WebDAV/CalDAV responses.
//!
//! Untrusted input: DOCTYPE declarations are rejected (so no external or
//! custom entities can be defined), only the five predefined entities and
//! character references are expanded, and depth / element count are bounded.

use quick_xml::NsReader;
use quick_xml::XmlVersion;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;

pub const DAV: &str = "DAV:";
pub const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const CS: &str = "http://calendarserver.org/ns/";
pub const ICAL: &str = "http://apple.com/ns/ical/";

const MAX_DEPTH: usize = 64;
const MAX_ELEMENTS: usize = 500_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub ns: String,
    pub name: String,
    pub text: String,
    /// Attributes by local name (namespaces of attributes are not needed here).
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
}

impl Element {
    pub fn is(&self, ns: &str, name: &str) -> bool {
        self.ns == ns && self.name == name
    }

    pub fn child(&self, ns: &str, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.is(ns, name))
    }

    pub fn children_named<'a>(
        &'a self,
        ns: &'a str,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.is(ns, name))
    }

    /// Follow a path of (namespace, name) steps.
    pub fn path(&self, steps: &[(&str, &str)]) -> Option<&Element> {
        let mut cur = self;
        for (ns, name) in steps {
            cur = cur.child(ns, name)?;
        }
        Some(cur)
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
}

pub fn parse(xml: &str) -> Result<Element, String> {
    let mut reader = NsReader::from_str(xml);
    let mut stack: Vec<Element> = vec![Element::default()]; // synthetic document node
    let mut count = 0usize;
    loop {
        let (res, ev) = reader
            .read_resolved_event()
            .map_err(|e| format!("invalid XML: {e}"))?;
        let ns = match res {
            ResolveResult::Bound(n) => n.as_ref().to_owned(),
            _ => String::new(),
        };
        match ev {
            Event::Start(e) | Event::Empty(e) if stack.len() > MAX_DEPTH => {
                return Err(format!(
                    "XML nested too deeply at <{}>",
                    e.local_name().as_ref()
                ));
            }
            Event::Start(e) => {
                count += 1;
                stack.push(Element {
                    ns,
                    name: e.local_name().as_ref().to_owned(),
                    attrs: attributes(&e)?,
                    ..Default::default()
                });
            }
            Event::Empty(e) => {
                count += 1;
                let el = Element {
                    ns,
                    name: e.local_name().as_ref().to_owned(),
                    attrs: attributes(&e)?,
                    ..Default::default()
                };
                stack.last_mut().expect("document node").children.push(el);
            }
            Event::End(_) => {
                let el = stack.pop().ok_or("unbalanced XML")?;
                stack.last_mut().ok_or("unbalanced XML")?.children.push(el);
            }
            Event::Text(t) => {
                if let Some(cur) = stack.last_mut() {
                    cur.text.push_str(&t.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::CData(t) => {
                if let Some(cur) = stack.last_mut() {
                    cur.text.push_str(&t.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                let s = r.xml_content(XmlVersion::Implicit1_0);
                let ch = if r.is_char_ref() {
                    r.resolve_char_ref()
                        .map_err(|e| format!("bad character reference: {e}"))?
                } else {
                    match s.as_ref() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        other => return Err(format!("unknown XML entity &{other};")),
                    }
                };
                if let (Some(c), Some(cur)) = (ch, stack.last_mut()) {
                    cur.text.push(c);
                }
            }
            Event::DocType(_) => return Err("XML DOCTYPE declarations are not accepted".into()),
            Event::Eof => break,
            _ => {}
        }
        if count > MAX_ELEMENTS {
            return Err("XML document has too many elements".into());
        }
    }
    if stack.len() != 1 {
        return Err("XML document ended early".into());
    }
    let doc = stack.pop().expect("document node");
    doc.children
        .into_iter()
        .next()
        .ok_or_else(|| "empty XML document".into())
}

fn attributes(e: &quick_xml::events::BytesStart<'_>) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for a in e.attributes() {
        let a = a.map_err(|e| format!("invalid XML attribute: {e}"))?;
        if a.key.as_ref().starts_with("xmlns") {
            continue;
        }
        let v = a
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|e| format!("invalid XML attribute value: {e}"))?;
        out.push((a.key.local_name().as_ref().to_owned(), v.into_owned()));
    }
    Ok(out)
}

/// Escape text for inclusion in an XML request body.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaces_entities_and_cdata() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/bob/cal/a%20b.ics</d:href>
    <d:propstat><d:prop><d:getetag>"e&amp;1"</d:getetag>
      <C:comp name="VEVENT"/><C:calendar-data>BEGIN:VCALENDAR&#13;
END:VCALENDAR</C:calendar-data></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  </d:response>
  <response xmlns="DAV:"><href>/x</href><propstat><prop><displayname><![CDATA[A <b>]]></displayname></prop></propstat></response>
</d:multistatus>"#;
        let root = parse(xml).unwrap();
        assert!(root.is(DAV, "multistatus"));
        let r: Vec<_> = root.children_named(DAV, "response").collect();
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0].child(DAV, "href").unwrap().trimmed(),
            "/bob/cal/a%20b.ics"
        );
        let prop = r[0].path(&[(DAV, "propstat"), (DAV, "prop")]).unwrap();
        assert_eq!(prop.child(DAV, "getetag").unwrap().trimmed(), "\"e&1\"");
        assert_eq!(
            prop.child(CALDAV, "calendar-data").unwrap().text,
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR"
        );
        assert_eq!(
            prop.child(CALDAV, "comp").unwrap().attr("name"),
            Some("VEVENT")
        );
        assert_eq!(
            r[1].path(&[(DAV, "propstat"), (DAV, "prop"), (DAV, "displayname")])
                .unwrap()
                .text,
            "A <b>"
        );
    }

    #[test]
    fn rejects_doctype_unknown_entities_and_deep_nesting() {
        assert!(
            parse(r#"<!DOCTYPE x [<!ENTITY e SYSTEM "file:///etc/passwd">]><x>&e;</x>"#).is_err()
        );
        assert!(parse("<x>&lol;</x>").is_err());
        let deep = "<a>".repeat(100) + &"</a>".repeat(100);
        assert!(parse(&deep).is_err());
        assert!(parse("<a><b></a>").is_err());
        assert_eq!(escape("<a&'\">"), "&lt;a&amp;&apos;&quot;&gt;");
    }
}
