//! Google Calendar REST API v3 client. Errors reuse [`crate::caldav::Error`]
//! so the sync engine handles every connector the same way.

pub mod map;

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

pub use crate::caldav::Error;
pub use map::{GoogleCalendar, GoogleEvent};

pub type Result<T> = std::result::Result<T, Error>;

const MAX_PAGES: usize = 200;

#[derive(Debug, Clone, Default)]
pub struct EventList {
    pub items: Vec<GoogleEvent>,
    pub next_sync_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
    #[serde(default)]
    next_page_token: Option<String>,
    #[serde(default)]
    next_sync_token: Option<String>,
}

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client configuration is valid")
    })
}

pub struct GoogleClient {
    base: Url,
    token: String,
}

impl GoogleClient {
    /// `base` is the Google Calendar v3 API root, e.g. `https://www.googleapis.com/calendar/v3`.
    pub fn new(base: &str, token: String) -> Result<Self> {
        let base = Url::parse(&format!("{}/", base.trim().trim_end_matches('/')))
            .map_err(|e| Error::Config(format!("invalid Google Calendar API URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(Error::Config(
                "Google Calendar API URL must be http(s)".into(),
            ));
        }
        Ok(Self { base, token })
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut u = self.base.clone();
        {
            let mut p = u.path_segments_mut().expect("http URLs have paths");
            p.pop_if_empty();
            for s in segments {
                p.push(s);
            }
        }
        u
    }

    /// Canonical URL identifying a calendar (stored as a link's remote URL).
    pub fn calendar_url(&self, id: &str) -> String {
        self.url(&["calendars", id]).to_string()
    }

    /// Canonical URL identifying an event (stored as a resource href).
    pub fn event_url(&self, calendar_id: &str, event_id: &str) -> String {
        self.url(&["calendars", calendar_id, "events", event_id])
            .to_string()
    }

    /// Extract the calendar id from a URL produced by [`Self::calendar_url`].
    pub fn calendar_id_from_url(url: &str) -> Option<String> {
        let u = Url::parse(url).ok()?;
        let segs: Vec<&str> = u.path_segments()?.collect();
        let pos = segs.iter().rposition(|s| *s == "calendars")?;
        let id = segs.get(pos + 1)?;
        Some(percent_decode(id))
    }

    /// Extract `(calendar_id, event_id)` from a URL produced by [`Self::event_url`].
    pub fn event_id_from_url(url: &str) -> Option<(String, String)> {
        let u = Url::parse(url).ok()?;
        let segs: Vec<&str> = u.path_segments()?.collect();
        let ev_pos = segs.iter().rposition(|s| *s == "events")?;
        let cal_pos = segs[..ev_pos].iter().rposition(|s| *s == "calendars")?;
        if cal_pos + 1 >= ev_pos {
            return None;
        }
        let cal_id = segs.get(cal_pos + 1)?;
        let ev_id = segs.get(ev_pos + 1)?;
        Some((percent_decode(cal_id), percent_decode(ev_id)))
    }

    async fn send(
        &self,
        m: Method,
        url: Url,
        body: Option<&Value>,
        if_match: Option<&str>,
    ) -> Result<(StatusCode, String)> {
        let mut req = http().request(m, url).bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(e) = if_match {
            req = req.header("If-Match", e);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, text))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T> {
        let (status, text) = self.send(Method::GET, url.clone(), None, None).await?;
        match status.as_u16() {
            200..=299 => serde_json::from_str(&text)
                .map_err(|e| Error::Protocol(format!("unexpected Google response: {e}"))),
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound(url.to_string())),
            410 => Err(Error::InvalidSyncToken),
            412 => Err(Error::PreconditionFailed),
            s => Err(Error::Server {
                status: s,
                message: google_error(&text),
            }),
        }
    }

    async fn get_all<T: serde::de::DeserializeOwned>(
        &self,
        first: Url,
    ) -> Result<(Vec<T>, Option<String>)> {
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        let mut sync_token = None;
        for _ in 0..MAX_PAGES {
            let mut u = first.clone();
            if let Some(pt) = &page_token {
                u.query_pairs_mut().append_pair("pageToken", pt);
            }
            let page: Page<T> = self.get_json(u).await?;
            out.extend(page.items);
            if let Some(st) = page.next_sync_token {
                sync_token = Some(st);
            }
            match page.next_page_token {
                Some(pt) if !pt.is_empty() => page_token = Some(pt),
                _ => return Ok((out, sync_token)),
            }
        }
        Err(Error::Protocol("too many result pages".into()))
    }

    pub async fn calendars(&self) -> Result<Vec<GoogleCalendar>> {
        let mut u = self.url(&["users", "me", "calendarList"]);
        u.query_pairs_mut().append_pair("maxResults", "250");
        let (items, _) = self.get_all::<GoogleCalendar>(u).await?;
        Ok(items.into_iter().filter(|c| !c.deleted).collect())
    }

    pub async fn calendar(&self, calendar_id: &str) -> Result<GoogleCalendar> {
        self.get_json(self.url(&["users", "me", "calendarList", calendar_id]))
            .await
    }

    pub async fn list_events(
        &self,
        calendar_id: &str,
        sync_token: Option<&str>,
    ) -> Result<EventList> {
        let mut u = self.url(&["calendars", calendar_id, "events"]);
        u.query_pairs_mut()
            .append_pair("maxResults", "250")
            .append_pair("showDeleted", "true");
        if let Some(st) = sync_token {
            u.query_pairs_mut().append_pair("syncToken", st);
        }
        let (items, next_sync_token) = self.get_all::<GoogleEvent>(u).await?;
        Ok(EventList {
            items,
            next_sync_token,
        })
    }

    pub async fn get_event(&self, calendar_id: &str, event_id: &str) -> Result<GoogleEvent> {
        self.get_json(self.url(&["calendars", calendar_id, "events", event_id]))
            .await
    }

    pub async fn list_instances(
        &self,
        calendar_id: &str,
        event_id: &str,
        time_min: Option<&str>,
        time_max: Option<&str>,
    ) -> Result<Vec<GoogleEvent>> {
        let mut u = self.url(&["calendars", calendar_id, "events", event_id, "instances"]);
        u.query_pairs_mut()
            .append_pair("maxResults", "250")
            .append_pair("showDeleted", "true");
        if let Some(min) = time_min {
            u.query_pairs_mut().append_pair("timeMin", min);
        }
        if let Some(max) = time_max {
            u.query_pairs_mut().append_pair("timeMax", max);
        }
        let (items, _) = self.get_all::<GoogleEvent>(u).await?;
        Ok(items)
    }

    pub async fn create_event(&self, calendar_id: &str, body: &Value) -> Result<GoogleEvent> {
        let (status, text) = self
            .send(
                Method::POST,
                self.url(&["calendars", calendar_id, "events"]),
                Some(body),
                None,
            )
            .await?;
        parse_event_response(status, &text, calendar_id)
    }

    pub async fn update_event(
        &self,
        calendar_id: &str,
        event_id: &str,
        body: &Value,
        if_match: Option<&str>,
    ) -> Result<GoogleEvent> {
        let url = self.url(&["calendars", calendar_id, "events", event_id]);
        let (status, text) = self
            .send(Method::PUT, url.clone(), Some(body), if_match)
            .await?;
        if status == StatusCode::GONE {
            return Err(Error::NotFound(url.to_string()));
        }
        parse_event_response(status, &text, url.as_str())
    }

    pub async fn delete_event(
        &self,
        calendar_id: &str,
        event_id: &str,
        if_match: Option<&str>,
    ) -> Result<()> {
        let url = self.url(&["calendars", calendar_id, "events", event_id]);
        let (status, text) = self.send(Method::DELETE, url, None, if_match).await?;
        match status.as_u16() {
            200 | 204 | 404 | 410 => Ok(()),
            401 => Err(Error::Unauthorized),
            412 => Err(Error::PreconditionFailed),
            s => Err(Error::Server {
                status: s,
                message: google_error(&text),
            }),
        }
    }
}

fn parse_event_response(status: StatusCode, text: &str, ctx: &str) -> Result<GoogleEvent> {
    match status.as_u16() {
        200..=299 => serde_json::from_str(text)
            .map_err(|e| Error::Protocol(format!("unexpected Google response: {e}"))),
        401 => Err(Error::Unauthorized),
        404 => Err(Error::NotFound(ctx.to_owned())),
        409 | 412 => Err(Error::PreconditionFailed),
        s => Err(Error::Server {
            status: s,
            message: google_error(text),
        }),
    }
}

fn google_error(text: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(msg) = v["error"]["message"].as_str()
    {
        return msg.to_owned();
    }
    text.chars().take(300).collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(h) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(h, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_round_trips_special_calendar_and_event_ids() {
        let c = GoogleClient::new("https://www.googleapis.com/calendar/v3", "tok".into()).unwrap();
        let cal_id = "c_12345abc@group.calendar.google.com";
        let ev_id = "abc_123+xyz";
        let cal_url = c.calendar_url(cal_id);
        let ev_url = c.event_url(cal_id, ev_id);
        assert_eq!(
            GoogleClient::calendar_id_from_url(&cal_url).as_deref(),
            Some(cal_id)
        );
        assert_eq!(
            GoogleClient::event_id_from_url(&ev_url),
            Some((cal_id.to_owned(), ev_id.to_owned()))
        );
    }
}
