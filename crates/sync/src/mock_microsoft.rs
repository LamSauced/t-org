//! Test helper (feature `test-support`): an in-memory mock of the Microsoft
//! identity platform token endpoint and the Graph calendar API.
//!
//! Like Graph it returns times in UTC with the event's original (Windows)
//! time zone, expands series masters into occurrences/exceptions, enforces
//! bearer tokens and `If-Match`, paginates with `@odata.nextLink`, and rotates
//! refresh tokens on every refresh.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use torg_calendar::time::resolve_tzid;
use torg_calendar::{Recurrence, When};

use torg_sync::graph::map::{PatternedRecurrence, rrule_from_pattern};

pub const CLIENT_ID: &str = "ms-test-client";
pub const CLIENT_SECRET: &str = "ms-test-secret";

struct MEvent {
    calendar: String,
    /// As created (times in their original zone).
    data: Value,
    change: u64,
    ical_uid: String,
    /// originalStart (UTC, `2026-01-07T17:00:00Z`) -> exception fields.
    exceptions: BTreeMap<String, Value>,
    cancelled: BTreeSet<String>,
}

#[derive(Default)]
struct MState {
    codes: HashMap<String, (String, String, String)>,
    refresh: HashMap<String, String>,
    access: HashMap<String, (String, Instant)>,
    token_ttl: u64,
    issued_access_tokens: usize,
    /// (id, name, can_edit, is_default)
    calendars: Vec<(String, String, bool, bool)>,
    events: BTreeMap<String, MEvent>,
    next_id: u64,
    page_size: usize,
    base: String,
}

#[derive(Clone)]
pub struct MockMicrosoft {
    pub base: String,
    state: Arc<Mutex<MState>>,
}

fn rand_token() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

impl MockMicrosoft {
    pub const DEFAULT_CALENDAR: &'static str = "cal-default";
    pub const READ_ONLY_CALENDAR: &'static str = "cal-holidays";

    pub async fn start() -> MockMicrosoft {
        let state = Arc::new(Mutex::new(MState {
            token_ttl: 3600,
            page_size: 2,
            calendars: vec![
                (Self::DEFAULT_CALENDAR.into(), "Calendar".into(), true, true),
                (
                    Self::READ_ONLY_CALENDAR.into(),
                    "Holidays".into(),
                    false,
                    false,
                ),
            ],
            ..Default::default()
        }));
        let app = Router::new()
            .route("/token", post(token_endpoint))
            .route("/v1.0/me/calendars", get(list_calendars))
            .route("/v1.0/me/calendars/{cid}", get(get_calendar))
            .route(
                "/v1.0/me/calendars/{cid}/events",
                get(list_events).post(create_event),
            )
            .route(
                "/v1.0/me/events/{id}",
                get(get_event).patch(patch_event).delete(delete_event),
            )
            .route("/v1.0/me/events/{id}/instances", get(instances))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base = format!("http://{addr}");
        state.lock().unwrap().base = base.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        MockMicrosoft { base, state }
    }

    pub fn auth_url(&self) -> String {
        format!("{}/authorize", self.base)
    }
    pub fn token_url(&self) -> String {
        format!("{}/token", self.base)
    }
    pub fn graph_url(&self) -> String {
        format!("{}/v1.0", self.base)
    }

    /// Simulate the user consenting as `email`; returns `(redirect_uri, code, state)`.
    pub fn approve(&self, authorize_url: &str, email: &str) -> (String, String, String) {
        let u = Url::parse(authorize_url).expect("authorize url");
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(q.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert!(
            q.get("scope").is_some_and(|s| s.contains("offline_access")),
            "offline_access scope required"
        );
        let code = rand_token();
        self.state.lock().unwrap().codes.insert(
            code.clone(),
            (
                q["code_challenge"].clone(),
                q["redirect_uri"].clone(),
                email.to_owned(),
            ),
        );
        (q["redirect_uri"].clone(), code, q["state"].clone())
    }

    pub fn revoke_all(&self) {
        let mut s = self.state.lock().unwrap();
        s.refresh.clear();
        s.access.clear();
    }
    pub fn set_token_ttl(&self, secs: u64) {
        self.state.lock().unwrap().token_ttl = secs;
    }
    pub fn issued_access_tokens(&self) -> usize {
        self.state.lock().unwrap().issued_access_tokens
    }

    /// Server-side create (as if made in Outlook). Returns the event id.
    pub fn add_event(&self, calendar: &str, data: Value) -> String {
        let mut s = self.state.lock().unwrap();
        insert_event(&mut s, calendar, data)
    }

    /// Server-side edit of an event (merges fields).
    pub fn edit_event(&self, id: &str, fields: Value) {
        let mut s = self.state.lock().unwrap();
        let ev = s.events.get_mut(id).expect("event");
        merge(&mut ev.data, &fields);
        ev.change += 1;
    }

    pub fn delete_event(&self, id: &str) {
        self.state.lock().unwrap().events.remove(id);
    }

    /// Server-side edit of one occurrence (`original_utc` like `2026-01-07T17:00:00Z`).
    pub fn edit_occurrence(&self, master: &str, original_utc: &str, fields: Value) {
        let mut s = self.state.lock().unwrap();
        let ev = s.events.get_mut(master).expect("master");
        ev.exceptions
            .entry(original_utc.to_owned())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        ev.change += 1;
    }

    pub fn cancel_occurrence(&self, master: &str, original_utc: &str) {
        let mut s = self.state.lock().unwrap();
        let ev = s.events.get_mut(master).expect("master");
        ev.cancelled.insert(original_utc.to_owned());
        ev.change += 1;
    }

    /// Rendered events of a calendar (as Graph would return them).
    pub fn events(&self, calendar: &str) -> Vec<Value> {
        let s = self.state.lock().unwrap();
        s.events
            .iter()
            .filter(|(_, e)| e.calendar == calendar)
            .map(|(id, e)| render(id, e))
            .collect()
    }

    /// Rendered occurrences of a series in a window (UTC timestamps).
    pub fn occurrences(&self, master: &str, from: &str, to: &str) -> Vec<Value> {
        let s = self.state.lock().unwrap();
        expand(
            master,
            &s.events[master],
            from.parse().unwrap(),
            to.parse().unwrap(),
        )
    }
}

// ------------------------------------------------------------------ storage

fn insert_event(s: &mut MState, calendar: &str, data: Value) -> String {
    s.next_id += 1;
    let id = format!("evt-{}", s.next_id);
    s.events.insert(
        id.clone(),
        MEvent {
            calendar: calendar.to_owned(),
            data,
            change: 1,
            ical_uid: format!("ms-uid-{}", s.next_id),
            exceptions: BTreeMap::new(),
            cancelled: BTreeSet::new(),
        },
    );
    id
}

fn merge(target: &mut Value, fields: &Value) {
    if let (Some(t), Some(f)) = (target.as_object_mut(), fields.as_object()) {
        for (k, v) in f {
            t.insert(k.clone(), v.clone());
        }
    }
}

fn zone_of(t: &Value) -> TimeZone {
    let name = t["timeZone"]
        .as_str()
        .and_then(resolve_tzid)
        .unwrap_or_else(|| "UTC".into());
    TimeZone::get(&name).unwrap_or(TimeZone::UTC)
}

fn civil(s: &str) -> jiff::civil::DateTime {
    let s = s.split('.').next().unwrap_or(s).trim_end_matches('Z');
    s.parse().expect("dateTime")
}

fn to_ts(t: &Value) -> Timestamp {
    civil(t["dateTime"].as_str().unwrap())
        .to_zoned_datetime(zone_of(t))
        .unwrap()
        .timestamp()
}

fn utc(ts: Timestamp) -> Value {
    json!({ "dateTime": format!("{}.0000000", ts.strftime("%Y-%m-%dT%H:%M:%S")), "timeZone": "UTC" })
}

fn render_fields(id: &str, data: &Value, kind: &str, change: u64, ical_uid: &str) -> Value {
    let mut v = data.clone();
    let o = v.as_object_mut().unwrap();
    o.insert("id".into(), json!(id));
    o.insert("type".into(), json!(kind));
    o.insert("changeKey".into(), json!(format!("ck{change}")));
    o.insert("@odata.etag".into(), json!(format!("W/\"ck{change}\"")));
    o.insert("iCalUId".into(), json!(ical_uid));
    o.insert(
        "originalStartTimeZone".into(),
        data["start"]["timeZone"].clone(),
    );
    o.insert(
        "originalEndTimeZone".into(),
        data["end"]["timeZone"].clone(),
    );
    o.insert("start".into(), utc(to_ts(&data["start"])));
    o.insert("end".into(), utc(to_ts(&data["end"])));
    v
}

fn render(id: &str, e: &MEvent) -> Value {
    let kind = if e.data.get("recurrence").is_some_and(|r| !r.is_null()) {
        "seriesMaster"
    } else {
        "singleInstance"
    };
    render_fields(id, &e.data, kind, e.change, &e.ical_uid)
}

fn master_start(e: &MEvent) -> When {
    let start = &e.data["start"];
    if e.data["isAllDay"].as_bool().unwrap_or(false) {
        When::Date(civil(start["dateTime"].as_str().unwrap()).date())
    } else {
        let tz = start["timeZone"]
            .as_str()
            .and_then(resolve_tzid)
            .unwrap_or_else(|| "UTC".into());
        When::Zoned {
            datetime: civil(start["dateTime"].as_str().unwrap()),
            tz,
        }
    }
}

fn expand(master: &str, e: &MEvent, from: Timestamp, to: Timestamp) -> Vec<Value> {
    let pattern: PatternedRecurrence =
        serde_json::from_value(e.data["recurrence"].clone()).expect("recurrence");
    let start = master_start(e);
    let rule = rrule_from_pattern(&pattern, &start).expect("pattern");
    let tz = zone_of(&e.data["start"]);
    let len = to_ts(&e.data["end"]).as_second() - to_ts(&e.data["start"]).as_second();
    let rec = Recurrence {
        start: &start,
        rrule: Some(&rule),
        rdates: &[],
        exdates: &[],
    };
    let mut out = Vec::new();
    for occ in rec.between(from, to, &tz, 1000).expect("expand") {
        let ts = occ.to_timestamp(&tz).unwrap();
        let orig = ts.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
        if e.cancelled.contains(&orig) {
            continue;
        }
        let id = format!("{master}_OCC_{}", ts.strftime("%Y%m%dT%H%M%SZ"));
        let mut data = e.data.clone();
        data.as_object_mut().unwrap().remove("recurrence");
        let start_tz = data["start"]["timeZone"].clone();
        data["start"] = json!({ "dateTime": ts.to_zoned_datetime(tz.clone()).strftime("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": start_tz });
        let end_ts = Timestamp::from_second(ts.as_second() + len).unwrap();
        data["end"] = json!({ "dateTime": end_ts.to_zoned_datetime(tz.clone()).strftime("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": start_tz });
        let kind = match e.exceptions.get(&orig) {
            Some(fields) => {
                merge(&mut data, fields);
                "exception"
            }
            None => "occurrence",
        };
        let mut v = render_fields(&id, &data, kind, e.change, &e.ical_uid);
        v["seriesMasterId"] = json!(master);
        v["originalStart"] = json!(orig);
        out.push(v);
    }
    out
}

/// Split an occurrence id into (master id, original start UTC).
fn split_occurrence(id: &str) -> Option<(String, String)> {
    let (master, compact) = id.split_once("_OCC_")?;
    let dt: jiff::civil::DateTime = jiff::fmt::strtime::parse("%Y%m%dT%H%M%SZ", compact)
        .ok()?
        .to_datetime()
        .ok()?;
    Some((
        master.to_owned(),
        format!("{}Z", dt.strftime("%Y-%m-%dT%H:%M:%S")),
    ))
}

// ----------------------------------------------------------------- handlers

type St = State<Arc<Mutex<MState>>>;

fn graph_error(status: StatusCode, code: &str) -> Response {
    (
        status,
        axum::Json(json!({ "error": { "code": code, "message": code } })),
    )
        .into_response()
}

fn authorize(s: &MState, headers: &HeaderMap) -> Result<(), Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match token.and_then(|t| s.access.get(t)) {
        Some((_, exp)) if *exp > Instant::now() => Ok(()),
        _ => Err(graph_error(
            StatusCode::UNAUTHORIZED,
            "InvalidAuthenticationToken",
        )),
    }
}

fn calendar_json(c: &(String, String, bool, bool)) -> Value {
    json!({ "id": c.0, "name": c.1, "canEdit": c.2, "isDefaultCalendar": c.3, "hexColor": "#2266cc" })
}

async fn list_calendars(State(st): St, headers: HeaderMap) -> Response {
    let s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    axum::Json(json!({ "value": s.calendars.iter().map(calendar_json).collect::<Vec<_>>() }))
        .into_response()
}

async fn get_calendar(State(st): St, headers: HeaderMap, Path(cid): Path<String>) -> Response {
    let s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    match s.calendars.iter().find(|c| c.0 == cid) {
        Some(c) => axum::Json(calendar_json(c)).into_response(),
        None => graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
    }
}

async fn list_events(
    State(st): St,
    headers: HeaderMap,
    Path(cid): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    let skip: usize = q.get("$skip").and_then(|v| v.parse().ok()).unwrap_or(0);
    let all: Vec<Value> = s
        .events
        .iter()
        .filter(|(_, e)| e.calendar == cid)
        .map(|(id, e)| render(id, e))
        .collect();
    let page: Vec<Value> = all.iter().skip(skip).take(s.page_size).cloned().collect();
    let mut body = json!({ "value": page });
    if skip + s.page_size < all.len() {
        body["@odata.nextLink"] = json!(format!(
            "{}/v1.0/me/calendars/{cid}/events?$top=100&$skip={}",
            s.base,
            skip + s.page_size
        ));
    }
    axum::Json(body).into_response()
}

async fn create_event(
    State(st): St,
    headers: HeaderMap,
    Path(cid): Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    match s.calendars.iter().find(|c| c.0 == cid) {
        Some(c) if c.2 => {}
        Some(_) => return graph_error(StatusCode::FORBIDDEN, "ErrorAccessDenied"),
        None => return graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
    }
    if body.get("start").is_none() || body.get("end").is_none() || body.get("subject").is_none() {
        return graph_error(StatusCode::BAD_REQUEST, "ErrorInvalidRequest");
    }
    let mut data = body;
    if data.get("recurrence").is_some_and(Value::is_null) {
        data.as_object_mut().unwrap().remove("recurrence");
    }
    let id = insert_event(&mut s, &cid, data);
    let e = &s.events[&id];
    (StatusCode::CREATED, axum::Json(render(&id, e))).into_response()
}

async fn get_event(State(st): St, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    match s.events.get(&id) {
        Some(e) => axum::Json(render(&id, e)).into_response(),
        None => graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
    }
}

fn check_if_match(headers: &HeaderMap, change: u64) -> Result<(), Response> {
    match headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
        Some(v) if v != format!("W/\"ck{change}\"") => Err(graph_error(
            StatusCode::PRECONDITION_FAILED,
            "ErrorIrresolvableConflict",
        )),
        _ => Ok(()),
    }
}

async fn patch_event(
    State(st): St,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    if let Some((master, orig)) = split_occurrence(&id) {
        let Some(e) = s.events.get_mut(&master) else {
            return graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound");
        };
        let mut fields = body;
        if let Some(o) = fields.as_object_mut() {
            o.remove("recurrence");
        }
        e.exceptions
            .entry(orig.clone())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().cloned().unwrap_or_default());
        e.change += 1;
        let from =
            Timestamp::from_second(orig.parse::<Timestamp>().unwrap().as_second() - 1).unwrap();
        let to = Timestamp::from_second(from.as_second() + 2).unwrap();
        let inst = expand(&master, &s.events[&master], from, to);
        return match inst.into_iter().next() {
            Some(v) => axum::Json(v).into_response(),
            None => graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
        };
    }
    let Some(e) = s.events.get_mut(&id) else {
        return graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound");
    };
    if let Err(r) = check_if_match(&headers, e.change) {
        return r;
    }
    merge(&mut e.data, &body);
    if e.data.get("recurrence").is_some_and(Value::is_null) {
        e.data.as_object_mut().unwrap().remove("recurrence");
    }
    e.change += 1;
    axum::Json(render(&id, e)).into_response()
}

async fn delete_event(State(st): St, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let mut s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    if let Some((master, orig)) = split_occurrence(&id) {
        return match s.events.get_mut(&master) {
            Some(e) => {
                e.cancelled.insert(orig);
                e.change += 1;
                StatusCode::NO_CONTENT.into_response()
            }
            None => graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
        };
    }
    if let Some(e) = s.events.get(&id)
        && let Err(r) = check_if_match(&headers, e.change)
    {
        return r;
    }
    match s.events.remove(&id) {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
    }
}

async fn instances(
    State(st): St,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let s = st.lock().unwrap();
    if let Err(r) = authorize(&s, &headers) {
        return r;
    }
    let Some(e) = s.events.get(&id) else {
        return graph_error(StatusCode::NOT_FOUND, "ErrorItemNotFound");
    };
    let parse = |k: &str| q.get(k).and_then(|v| v.parse::<Timestamp>().ok());
    let (Some(from), Some(to)) = (parse("startDateTime"), parse("endDateTime")) else {
        return graph_error(StatusCode::BAD_REQUEST, "ErrorInvalidParameter");
    };
    if e.data.get("recurrence").is_none() {
        return axum::Json(json!({ "value": [] })).into_response();
    }
    axum::Json(json!({ "value": expand(&id, e, from, to) })).into_response()
}

async fn token_endpoint(State(st): St, Form(f): Form<HashMap<String, String>>) -> Response {
    let mut s = st.lock().unwrap();
    if f.get("client_id").map(String::as_str) != Some(CLIENT_ID)
        || f.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
    {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({ "error": "invalid_client" })),
        )
            .into_response();
    }
    let email = match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some((challenge, redirect, email)) = f.get("code").and_then(|c| s.codes.remove(c))
            else {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            };
            let verifier = f.get("code_verifier").cloned().unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge
                || f.get("redirect_uri") != Some(&redirect)
            {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
            email
        }
        Some("refresh_token") => {
            // Microsoft rotates refresh tokens: the old one stops working.
            let Some(email) = f.get("refresh_token").and_then(|r| s.refresh.remove(r)) else {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            };
            email
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({ "error": "unsupported_grant_type" })),
            )
                .into_response();
        }
    };
    let at = rand_token();
    let rt = rand_token();
    let ttl = s.token_ttl;
    s.access.insert(
        at.clone(),
        (email.clone(), Instant::now() + Duration::from_secs(ttl)),
    );
    s.refresh.insert(rt.clone(), email.clone());
    s.issued_access_tokens += 1;
    // Like many Microsoft accounts: no `email` claim, only `preferred_username`.
    let claims =
        URL_SAFE_NO_PAD.encode(json!({ "preferred_username": email, "oid": "1" }).to_string());
    axum::Json(json!({
        "access_token": at, "refresh_token": rt, "expires_in": ttl, "token_type": "Bearer",
        "id_token": format!("eyJhbGciOiJub25lIn0.{claims}.sig"),
    }))
    .into_response()
}
