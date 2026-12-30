//! CalDAV client (RFC 4791, RFC 6578 sync-collection, RFC 6764 discovery).
//!
//! Protocol only: no storage. Works with Radicale, Nextcloud, Baïkal, Fastmail,
//! iCloud (app-specific password) and Google's CalDAV endpoint (bearer token).

use std::sync::OnceLock;
use std::time::Duration;
use torg_net::Access;

use reqwest::header::{CONTENT_TYPE, ETAG, HeaderValue};
use reqwest::{Method, StatusCode, Url};

use crate::xml::{self, CALDAV, CS, DAV, Element, ICAL};

/// Largest response body accepted from a server.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// Resources fetched per calendar-multiget request.
pub const MULTIGET_BATCH: usize = 50;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the server rejected the credentials")]
    Unauthorized,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("the resource changed on the server (precondition failed)")]
    PreconditionFailed,
    #[error("the sync token is no longer valid")]
    InvalidSyncToken,
    #[error("could not reach the server: {0}")]
    Connect(String),
    #[error("server error {status}: {message}")]
    Server { status: u16, message: String },
    #[error("unexpected response: {0}")]
    Protocol(String),
    #[error("invalid configuration: {0}")]
    Config(String),
    /// The item can't be represented on this server (e.g. a repeat rule Outlook lacks).
    #[error("{0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        if let Some(b) = torg_net::find_blocked(&e) {
            Error::Config(b.to_string())
        } else if e.is_connect() || e.is_timeout() || e.is_request() {
            Error::Connect(e.to_string())
        } else {
            Error::Protocol(e.to_string())
        }
    }
}

#[derive(Clone)]
pub enum Credentials {
    Basic { username: String, password: String },
    Bearer(String),
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credentials::Basic { username, .. } => write!(f, "Basic({username}, ***)"),
            Credentials::Bearer(_) => write!(f, "Bearer(***)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCalendar {
    /// Absolute URL of the collection (ends with '/').
    pub url: String,
    pub name: Option<String>,
    /// `#RRGGBB` when the server provides one.
    pub color: Option<String>,
    /// Component types it accepts (VEVENT, VTODO, ...); empty = unspecified.
    pub components: Vec<String>,
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
    /// False when the server says we lack write privileges.
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteResource {
    /// Absolute URL.
    pub url: String,
    pub etag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FetchedResource {
    pub url: String,
    pub etag: Option<String>,
    pub data: String,
}

#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub changed: Vec<RemoteResource>,
    /// Absolute URLs of removed resources.
    pub deleted: Vec<String>,
    pub sync_token: Option<String>,
}

fn http(access: Access) -> &'static reqwest::Client {
    static OPEN: OnceLock<reqwest::Client> = OnceLock::new();
    static PUBLIC: OnceLock<reqwest::Client> = OnceLock::new();
    let cell = match access {
        Access::Any => &OPEN,
        Access::PublicOnly => &PUBLIC,
    };
    cell.get_or_init(|| {
        let b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")));
        // reqwest drops Authorization when a redirect leaves the original host.
        torg_net::configure(b, access, 5)
            .build()
            .expect("HTTP client configuration is valid")
    })
}

fn method(name: &str) -> Method {
    Method::from_bytes(name.as_bytes()).expect("valid method name")
}

pub struct Client {
    base: Url,
    creds: Credentials,
    access: Access,
}

impl Client {
    pub fn new(base_url: &str, creds: Credentials) -> Result<Self> {
        let mut base = Url::parse(base_url.trim())
            .map_err(|e| Error::Config(format!("invalid server URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(Error::Config(
                "server URL must be http(s)://host/...".into(),
            ));
        }
        base.set_fragment(None);
        Ok(Self {
            base,
            creds,
            access: Access::Any,
        })
    }

    /// Restrict where this client may connect (see [`torg_net`]).
    pub fn with_access(mut self, access: Access) -> Result<Self> {
        torg_net::check_url(&self.base, access).map_err(|e| Error::Config(e.to_string()))?;
        self.access = access;
        Ok(self)
    }

    pub fn base_url(&self) -> &str {
        self.base.as_str()
    }

    /// Resolve an href from the server against the base URL.
    /// The result is in canonical form (see [`canonical_url`]), so the same
    /// resource always compares equal however the server encoded it.
    /// Cross-origin hrefs are refused so credentials are never sent elsewhere.
    pub fn resolve(&self, href: &str) -> Result<Url> {
        let u = self
            .base
            .join(href.trim())
            .map_err(|e| Error::Protocol(format!("bad href {href:?}: {e}")))?;
        if u.origin() != self.base.origin() {
            return Err(Error::Protocol(format!(
                "refusing cross-origin href {href:?}"
            )));
        }
        Ok(canonical_url(u))
    }

    fn request(&self, m: Method, url: &Url) -> reqwest::RequestBuilder {
        let r = http(self.access).request(m, url.clone());
        if url.origin() != self.base.origin() {
            return r;
        }
        match &self.creds {
            Credentials::Basic { username, password } => r.basic_auth(username, Some(password)),
            Credentials::Bearer(t) => r.bearer_auth(t),
        }
    }

    async fn send(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<(StatusCode, reqwest::header::HeaderMap, String)> {
        let req = req.build()?;
        // Hrefs from the server can point at other hosts.
        torg_net::check_url(req.url(), self.access).map_err(|e| Error::Config(e.to_string()))?;
        let mut resp = http(self.access).execute(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        if resp
            .content_length()
            .is_some_and(|n| n as usize > MAX_RESPONSE_BYTES)
        {
            return Err(Error::Protocol("response is too large".into()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_RESPONSE_BYTES {
                return Err(Error::Protocol("response is too large".into()));
            }
        }
        let body = String::from_utf8_lossy(&body).into_owned();
        match status {
            StatusCode::UNAUTHORIZED => Err(Error::Unauthorized),
            StatusCode::PRECONDITION_FAILED => Err(Error::PreconditionFailed),
            _ => Ok((status, headers, body)),
        }
    }

    async fn dav(&self, m: &str, url: &Url, depth: Option<&str>, body: String) -> Result<Element> {
        let mut req = self
            .request(method(m), url)
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(body);
        if let Some(d) = depth {
            req = req.header("Depth", d);
        }
        let (status, _, text) = self.send(req).await?;
        match status.as_u16() {
            207 => xml::parse(&text).map_err(Error::Protocol),
            404 => Err(Error::NotFound(url.to_string())),
            403 | 409 if text.contains("valid-sync-token") => Err(Error::InvalidSyncToken),
            s => Err(Error::Server {
                status: s,
                message: short(&text),
            }),
        }
    }

    async fn propfind(&self, url: &Url, depth: &str, props: &str) -> Result<Vec<Response>> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="{CALDAV}" xmlns:cs="{CS}" xmlns:ic="{ICAL}"><d:prop>{props}</d:prop></d:propfind>"#
        );
        let root = self.dav("PROPFIND", url, Some(depth), body).await?;
        responses(self, &root)
    }

    /// Find the user's calendars: principal → calendar home → collections.
    pub async fn discover(&self) -> Result<Vec<RemoteCalendar>> {
        let home = self.calendar_home().await?;
        let props = "<d:resourcetype/><d:displayname/><cs:getctag/><d:sync-token/><c:supported-calendar-component-set/><ic:calendar-color/><d:current-user-privilege-set/>";
        let mut out = Vec::new();
        for r in self.propfind(&home, "1", props).await? {
            let Some(p) = r.ok_props() else { continue };
            let is_cal = p
                .child(DAV, "resourcetype")
                .is_some_and(|t| t.child(CALDAV, "calendar").is_some());
            if !is_cal {
                continue;
            }
            out.push(remote_calendar(&r.url, p));
        }
        Ok(out)
    }

    /// Properties of one calendar collection (also refreshes ctag/sync-token).
    pub async fn calendar_info(&self, cal_url: &str) -> Result<RemoteCalendar> {
        let url = self.resolve(cal_url)?;
        let props = "<d:resourcetype/><d:displayname/><cs:getctag/><d:sync-token/><c:supported-calendar-component-set/><ic:calendar-color/><d:current-user-privilege-set/>";
        let r = self.propfind(&url, "0", props).await?;
        let p = r
            .first()
            .and_then(Response::ok_props)
            .ok_or_else(|| Error::NotFound(cal_url.into()))?;
        Ok(remote_calendar(url.as_str(), p))
    }

    async fn calendar_home(&self) -> Result<Url> {
        // RFC 6764: try the given URL, then /.well-known/caldav on the same host.
        let mut candidates = vec![self.base.clone()];
        if let Ok(wk) = self.base.join("/.well-known/caldav") {
            candidates.push(wk);
        }
        let mut last_err = None;
        for url in candidates {
            match self.principal_of(&url).await {
                Ok(principal) => {
                    let r = self
                        .propfind(&principal, "0", "<c:calendar-home-set/>")
                        .await?;
                    let home = r
                        .iter()
                        .find_map(|r| {
                            r.ok_props()?
                                .path(&[(CALDAV, "calendar-home-set"), (DAV, "href")])
                                .map(|h| h.trimmed().to_owned())
                        })
                        .ok_or_else(|| {
                            Error::Protocol("server did not report a calendar home".into())
                        })?;
                    return self.resolve(&home);
                }
                Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Protocol("discovery failed".into())))
    }

    async fn principal_of(&self, url: &Url) -> Result<Url> {
        let r = self
            .propfind(url, "0", "<d:current-user-principal/>")
            .await?;
        let href = r
            .iter()
            .find_map(|r| {
                r.ok_props()?
                    .path(&[(DAV, "current-user-principal"), (DAV, "href")])
                    .map(|h| h.trimmed().to_owned())
            })
            .ok_or_else(|| Error::Protocol("server did not report a principal".into()))?;
        self.resolve(&href)
    }

    /// All calendar object resources in a collection (href + etag).
    pub async fn list(&self, cal_url: &str) -> Result<Vec<RemoteResource>> {
        let url = self.resolve(cal_url)?;
        let mut out = Vec::new();
        for r in self
            .propfind(&url, "1", "<d:getetag/><d:resourcetype/>")
            .await?
        {
            if same_url(&r.url, url.as_str()) {
                continue;
            }
            let Some(p) = r.ok_props() else { continue };
            if p.child(DAV, "resourcetype")
                .is_some_and(|t| t.child(DAV, "collection").is_some())
            {
                continue;
            }
            out.push(RemoteResource {
                url: r.url.clone(),
                etag: p.child(DAV, "getetag").map(|e| e.trimmed().to_owned()),
            });
        }
        Ok(out)
    }

    /// Incremental changes since `token` (RFC 6578); `None` = initial sync.
    pub async fn sync_collection(&self, cal_url: &str, token: Option<&str>) -> Result<Changes> {
        let url = self.resolve(cal_url)?;
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><d:sync-collection xmlns:d="DAV:"><d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#,
            xml::escape(token.unwrap_or(""))
        );
        let root = self.dav("REPORT", &url, None, body).await?;
        let mut changes = Changes {
            sync_token: root
                .child(DAV, "sync-token")
                .map(|t| t.trimmed().to_owned())
                .filter(|t| !t.is_empty()),
            ..Default::default()
        };
        for r in responses(self, &root)? {
            if same_url(&r.url, url.as_str()) {
                continue;
            }
            if r.status == Some(404) {
                changes.deleted.push(r.url);
            } else if let Some(p) = r.ok_props() {
                changes.changed.push(RemoteResource {
                    url: r.url.clone(),
                    etag: p.child(DAV, "getetag").map(|e| e.trimmed().to_owned()),
                });
            }
        }
        Ok(changes)
    }

    /// Fetch calendar data for resources (in batches).
    pub async fn multiget(&self, cal_url: &str, urls: &[String]) -> Result<Vec<FetchedResource>> {
        let col = self.resolve(cal_url)?;
        let mut out = Vec::new();
        for batch in urls.chunks(MULTIGET_BATCH) {
            let mut hrefs = String::new();
            for u in batch {
                let path = self.resolve(u)?.path().to_owned();
                hrefs.push_str(&format!("<d:href>{}</d:href>", xml::escape(&path)));
            }
            let body = format!(
                r#"<?xml version="1.0" encoding="utf-8"?><c:calendar-multiget xmlns:d="DAV:" xmlns:c="{CALDAV}"><d:prop><d:getetag/><c:calendar-data/></d:prop>{hrefs}</c:calendar-multiget>"#
            );
            let root = self.dav("REPORT", &col, Some("1"), body).await?;
            for r in responses(self, &root)? {
                let Some(p) = r.ok_props() else { continue };
                let Some(data) = p.child(CALDAV, "calendar-data") else {
                    continue;
                };
                out.push(FetchedResource {
                    url: r.url.clone(),
                    etag: p.child(DAV, "getetag").map(|e| e.trimmed().to_owned()),
                    data: data.text.clone(),
                });
            }
        }
        Ok(out)
    }

    /// Create (`if_match = None`, fails if it exists) or update (`if_match = Some(etag)`)
    /// a resource. Returns the new ETag if the server reports one.
    pub async fn put(
        &self,
        url: &str,
        ics: &str,
        if_match: Option<&str>,
    ) -> Result<Option<String>> {
        let url = self.resolve(url)?;
        let mut req = self
            .request(Method::PUT, &url)
            .header(CONTENT_TYPE, "text/calendar; charset=utf-8")
            .body(ics.to_owned());
        req = match if_match {
            Some(etag) => req.header("If-Match", etag),
            None => req.header("If-None-Match", "*"),
        };
        let (status, headers, text) = self.send(req).await?;
        match status.as_u16() {
            200 | 201 | 204 => Ok(headers
                .get(ETAG)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .map(str::to_owned)),
            404 => Err(Error::NotFound(url.to_string())),
            s => Err(Error::Server {
                status: s,
                message: short(&text),
            }),
        }
    }

    /// Delete a resource; a resource that is already gone counts as deleted.
    pub async fn delete(&self, url: &str, if_match: Option<&str>) -> Result<()> {
        let url = self.resolve(url)?;
        let mut req = self.request(Method::DELETE, &url);
        if let Some(etag) = if_match {
            req = req.header("If-Match", etag);
        }
        let (status, _, text) = self.send(req).await?;
        match status.as_u16() {
            200 | 204 | 404 | 410 => Ok(()),
            s => Err(Error::Server {
                status: s,
                message: short(&text),
            }),
        }
    }

    /// Create a calendar collection (MKCALENDAR) at `url`.
    pub async fn make_calendar(&self, url: &str, name: &str) -> Result<()> {
        let url = self.resolve(url)?;
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><c:mkcalendar xmlns:d="DAV:" xmlns:c="{CALDAV}"><d:set><d:prop><d:displayname>{}</d:displayname></d:prop></d:set></c:mkcalendar>"#,
            xml::escape(name)
        );
        let req = self
            .request(method("MKCALENDAR"), &url)
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(body);
        let (status, _, text) = self.send(req).await?;
        match status.as_u16() {
            200 | 201 => Ok(()),
            s => Err(Error::Server {
                status: s,
                message: short(&text),
            }),
        }
    }
}

/// One `<d:response>` of a multistatus.
#[derive(Debug)]
struct Response {
    url: String,
    /// Response-level status (e.g. 404 for deletions in sync-collection).
    status: Option<u16>,
    /// `<d:prop>` of the propstat with a 2xx status.
    props: Option<Element>,
}

impl Response {
    fn ok_props(&self) -> Option<&Element> {
        self.props.as_ref()
    }
}

fn parse_status(s: &str) -> Option<u16> {
    s.split_whitespace().nth(1)?.parse().ok()
}

fn responses(client: &Client, root: &Element) -> Result<Vec<Response>> {
    if !root.is(DAV, "multistatus") {
        return Err(Error::Protocol(format!(
            "expected a multistatus, got <{}>",
            root.name
        )));
    }
    let mut out = Vec::new();
    for r in root.children_named(DAV, "response") {
        let Some(href) = r.child(DAV, "href") else {
            continue;
        };
        let url = client.resolve(href.trimmed())?.to_string();
        let status = r
            .child(DAV, "status")
            .and_then(|s| parse_status(s.trimmed()));
        let props = r
            .children_named(DAV, "propstat")
            .find(|ps| {
                ps.child(DAV, "status")
                    .and_then(|s| parse_status(s.trimmed()))
                    .is_some_and(|c| (200..300).contains(&c))
            })
            .and_then(|ps| ps.child(DAV, "prop"))
            .cloned();
        out.push(Response { url, status, props });
    }
    Ok(out)
}

fn remote_calendar(url: &str, p: &Element) -> RemoteCalendar {
    let text = |ns: &str, name: &str| {
        p.child(ns, name)
            .map(|e| e.trimmed().to_owned())
            .filter(|s| !s.is_empty())
    };
    let components = p
        .child(CALDAV, "supported-calendar-component-set")
        .map(|s| {
            s.children_named(CALDAV, "comp")
                .filter_map(|c| c.attr("name").map(str::to_ascii_uppercase))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let writable = match p.child(DAV, "current-user-privilege-set") {
        None => true,
        Some(set) => set.children_named(DAV, "privilege").any(|pr| {
            pr.children.iter().any(|x| {
                x.ns == DAV && matches!(x.name.as_str(), "write" | "write-content" | "all")
            })
        }),
    };
    RemoteCalendar {
        url: url.to_owned(),
        name: text(DAV, "displayname"),
        color: text(ICAL, "calendar-color")
            .map(|c| normalize_color(&c))
            .filter(|c| c.len() == 7),
        components,
        ctag: text(CS, "getctag"),
        sync_token: text(DAV, "sync-token"),
        writable,
    }
}

/// Apple writes `#RRGGBBAA`; keep `#RRGGBB`.
fn normalize_color(c: &str) -> String {
    let c = c.trim();
    if c.starts_with('#') && c.len() >= 7 && c[1..7].bytes().all(|b| b.is_ascii_hexdigit()) {
        c[..7].to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// Servers differ in which path characters they percent-encode
/// (`lam@example.com` vs `lam%40example.com`). Decode escapes of characters
/// that RFC 3986 allows literally in a path segment and upper-case the rest.
pub fn canonical_url(mut u: Url) -> Url {
    let path = u.path().to_owned();
    let mut out = String::with_capacity(path.len());
    let mut rest = path.as_str();
    while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        let hex = rest
            .get(pos + 1..pos + 3)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex {
            Some(h) => {
                let c = u8::from_str_radix(h, 16).expect("two hex digits") as char;
                if c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@".contains(c) {
                    out.push(c);
                } else {
                    out.push('%');
                    out.push_str(&h.to_ascii_uppercase());
                }
                rest = &rest[pos + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[pos + 1..];
            }
        }
    }
    out.push_str(rest);
    u.set_path(&out);
    u
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn short(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        "(empty response)".into()
    } else {
        s.chars().take(300).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_compare_in_canonical_form() {
        let c = |s: &str| canonical_url(Url::parse(s).unwrap()).to_string();
        assert_eq!(
            c("http://h/lam%40example.com/events/"),
            "http://h/lam@example.com/events/"
        );
        assert_eq!(
            c("http://h/lam@example.com/events/"),
            "http://h/lam@example.com/events/"
        );
        assert_eq!(c("http://h/a%2fb/c%20d.ics"), "http://h/a%2Fb/c%20d.ics");
        assert_eq!(c("http://h/100%/x"), "http://h/100%/x");
    }

    #[test]
    fn resolve_refuses_cross_origin_href() {
        let c = Client::new(
            "https://cal.example.com/dav/",
            Credentials::Bearer("tok".into()),
        )
        .unwrap();
        assert!(c.resolve("/dav/work/").is_ok());
        assert!(matches!(
            c.resolve("http://evil.example/steal"),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(
            c.resolve("http://cal.example.com/downgrade"),
            Err(Error::Protocol(_))
        ));
    }
}
