//! Microsoft Graph calendar client (v1.0). Errors reuse [`crate::caldav::Error`]
//! so the sync engine handles every connector the same way.

pub mod map;

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

pub use crate::caldav::Error;
use map::GraphEvent;

pub type Result<T> = std::result::Result<T, Error>;

const MAX_PAGES: usize = 200;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphCalendar {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub hex_color: Option<String>,
    #[serde(default = "yes")]
    pub can_edit: bool,
    #[serde(default)]
    pub is_default_calendar: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    value: Vec<T>,
    #[serde(rename = "@odata.nextLink", default)]
    next: Option<String>,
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

pub struct GraphClient {
    base: Url,
    token: String,
}

impl GraphClient {
    /// `base` is the Graph root, e.g. `https://graph.microsoft.com/v1.0`.
    pub fn new(base: &str, token: String) -> Result<Self> {
        let base = Url::parse(&format!("{}/", base.trim().trim_end_matches('/')))
            .map_err(|e| Error::Config(format!("invalid Graph URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(Error::Config("Graph URL must be http(s)".into()));
        }
        Ok(Self { base, token })
    }

    /// `base` + path segments (each percent-encoded; Graph ids contain `/`, `+`, `=`).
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
        self.url(&["me", "calendars", id]).to_string()
    }

    /// Canonical URL identifying an event (stored as a resource href).
    pub fn event_url(&self, id: &str) -> String {
        self.url(&["me", "events", id]).to_string()
    }

    /// The id in a calendar or event URL produced above.
    pub fn id_from_url(url: &str) -> Option<String> {
        let u = Url::parse(url).ok()?;
        let last = u.path_segments()?.next_back()?;
        Some(percent_decode(last))
    }

    async fn send(
        &self,
        m: Method,
        url: Url,
        body: Option<&Value>,
        if_match: Option<&str>,
    ) -> Result<(StatusCode, String, Option<String>)> {
        let mut req = http()
            .request(m, url.clone())
            .bearer_auth(&self.token)
            .header(
                "Prefer",
                "outlook.body-content-type=\"text\", outlook.timezone=\"UTC\"",
            );
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(e) = if_match {
            req = req.header("If-Match", e);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let etag = resp
            .headers()
            .get("ETag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = resp.text().await.unwrap_or_default();
        match status.as_u16() {
            200..=299 => Ok((status, text, etag)),
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound(url.to_string())),
            409 | 412 => Err(Error::PreconditionFailed),
            s => Err(Error::Server {
                status: s,
                message: graph_error(&text),
            }),
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T> {
        let (_, text, _) = self.send(Method::GET, url, None, None).await?;
        serde_json::from_str(&text)
            .map_err(|e| Error::Protocol(format!("unexpected Graph response: {e}")))
    }

    async fn get_all<T: serde::de::DeserializeOwned>(&self, first: Url) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut next = Some(first);
        let mut pages = 0;
        while let Some(url) = next.take() {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(Error::Protocol("too many result pages".into()));
            }
            let page: Page<T> = self.get_json(url).await?;
            out.extend(page.value);
            if let Some(link) = page.next {
                let u =
                    Url::parse(&link).map_err(|e| Error::Protocol(format!("bad nextLink: {e}")))?;
                // Never send the token anywhere but the Graph host we were configured with.
                if u.origin() != self.base.origin() || !u.path().starts_with(self.base.path()) {
                    return Err(Error::Protocol(
                        "nextLink points outside the Graph API".into(),
                    ));
                }
                next = Some(u);
            }
        }
        Ok(out)
    }

    pub async fn calendars(&self) -> Result<Vec<GraphCalendar>> {
        self.get_all(self.url(&["me", "calendars"])).await
    }

    pub async fn calendar(&self, id: &str) -> Result<GraphCalendar> {
        self.get_json(self.url(&["me", "calendars", id])).await
    }

    /// Single events and series masters (not individual occurrences).
    pub async fn list_events(&self, calendar_id: &str) -> Result<Vec<GraphEvent>> {
        let mut u = self.url(&["me", "calendars", calendar_id, "events"]);
        u.query_pairs_mut().append_pair("$top", "100");
        self.get_all(u).await
    }

    pub async fn get_event(&self, id: &str) -> Result<GraphEvent> {
        self.get_json(self.url(&["me", "events", id])).await
    }

    /// Occurrences and exceptions of a series master within a window.
    pub async fn instances(
        &self,
        master_id: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<GraphEvent>> {
        let mut u = self.url(&["me", "events", master_id, "instances"]);
        u.query_pairs_mut()
            .append_pair("startDateTime", from)
            .append_pair("endDateTime", to)
            .append_pair("$top", "100");
        self.get_all(u).await
    }

    pub async fn create_event(&self, calendar_id: &str, body: &Value) -> Result<GraphEvent> {
        let (_, text, _) = self
            .send(
                Method::POST,
                self.url(&["me", "calendars", calendar_id, "events"]),
                Some(body),
                None,
            )
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| Error::Protocol(format!("unexpected Graph response: {e}")))
    }

    /// Update an event or occurrence. `change_key` makes it conditional.
    pub async fn update_event(
        &self,
        id: &str,
        body: &Value,
        change_key: Option<&str>,
    ) -> Result<GraphEvent> {
        let if_match = change_key.map(|k| format!("W/\"{k}\""));
        let (_, text, _) = self
            .send(
                Method::PATCH,
                self.url(&["me", "events", id]),
                Some(body),
                if_match.as_deref(),
            )
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| Error::Protocol(format!("unexpected Graph response: {e}")))
    }

    /// Delete an event (or cancel one occurrence). Already gone counts as deleted.
    pub async fn delete_event(&self, id: &str, change_key: Option<&str>) -> Result<()> {
        let if_match = change_key.map(|k| format!("W/\"{k}\""));
        match self
            .send(
                Method::DELETE,
                self.url(&["me", "events", id]),
                None,
                if_match.as_deref(),
            )
            .await
        {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn graph_error(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.chars().take(300).collect())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(h) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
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
    fn ids_survive_url_round_trip() {
        let c = GraphClient::new("https://graph.microsoft.com/v1.0/", "t".into()).unwrap();
        let id = "AAMkAGI2T/abc+def==";
        let u = c.event_url(id);
        assert_eq!(
            u,
            "https://graph.microsoft.com/v1.0/me/events/AAMkAGI2T%2Fabc+def=="
        );
        assert_eq!(GraphClient::id_from_url(&u).as_deref(), Some(id));
        assert_eq!(
            c.calendar_url("cal-1"),
            "https://graph.microsoft.com/v1.0/me/calendars/cal-1"
        );
    }
}
