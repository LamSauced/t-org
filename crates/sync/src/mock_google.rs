//! Test helper (feature `test-support`): self-contained mock of Google's OAuth
//! token endpoint and Google Calendar REST API v3.

use std::collections::HashMap;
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
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const CLIENT_ID: &str = "test-client";
pub const CLIENT_SECRET: &str = "test-secret";

#[derive(Clone)]
struct MockCalendar {
    id: String,
    summary: String,
    background_color: String,
    access_role: String,
    primary: bool,
}

#[derive(Default)]
struct MockState {
    /// code -> (challenge, redirect_uri, email)
    codes: HashMap<String, (String, String, String)>,
    /// refresh token -> email
    refresh: HashMap<String, String>,
    /// access token -> (email, expires)
    access: HashMap<String, (String, Instant)>,
    token_ttl: u64,
    issued_access_tokens: usize,
    api_requests: usize,
    calendars: Vec<MockCalendar>,
    /// cal_id -> (event_id -> (event_json, version))
    events: HashMap<String, HashMap<String, (Value, u64)>>,
    /// cal_id -> current monotonic change counter
    versions: HashMap<String, u64>,
    /// cal_id -> invalidated sync token cutoff (tokens <= cutoff return 410)
    invalidated_before: HashMap<String, u64>,
    next_id: u64,
}

impl MockState {
    fn next_version(&mut self, cal_id: &str) -> u64 {
        let v = self.versions.entry(cal_id.to_owned()).or_insert(0);
        *v += 1;
        *v
    }

    fn bump_etag(&mut self) -> String {
        self.next_id += 1;
        format!("\"g-{}\"", self.next_id)
    }

    fn put_event(&mut self, cal_id: &str, mut ev: Value) -> Value {
        let ver = self.next_version(cal_id);
        let id = ev["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.next_id += 1;
                format!("ev{}", self.next_id)
            });
        ev["id"] = json!(id);
        ev["etag"] = json!(self.bump_etag());
        if ev.get("status").is_none() {
            ev["status"] = json!("confirmed");
        }
        self.events
            .entry(cal_id.to_owned())
            .or_default()
            .insert(id, (ev.clone(), ver));
        ev
    }
}

#[derive(Clone)]
pub struct MockGoogle {
    pub base: String,
    state: Arc<Mutex<MockState>>,
}

fn rand_token() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

impl MockGoogle {
    pub async fn start() -> MockGoogle {
        let state = Arc::new(Mutex::new(MockState {
            token_ttl: 3600,
            calendars: vec![
                MockCalendar {
                    id: "primary".into(),
                    summary: "Personal".into(),
                    background_color: "#4285f4".into(),
                    access_role: "owner".into(),
                    primary: true,
                },
                MockCalendar {
                    id: "work@group.calendar.google.com".into(),
                    summary: "Work".into(),
                    background_color: "#0b8043".into(),
                    access_role: "owner".into(),
                    primary: false,
                },
                MockCalendar {
                    id: "holidays@group.calendar.google.com".into(),
                    summary: "Holidays".into(),
                    background_color: "#d50000".into(),
                    access_role: "reader".into(),
                    primary: false,
                },
            ],
            next_id: 1,
            ..Default::default()
        }));
        let app = Router::new()
            .route("/token", post(token_endpoint))
            .route("/calendar/v3/users/me/calendarList", get(list_calendars))
            .route(
                "/calendar/v3/users/me/calendarList/{cal_id}",
                get(get_calendar),
            )
            .route(
                "/calendar/v3/calendars/{cal_id}/events",
                get(list_events).post(create_event),
            )
            .route(
                "/calendar/v3/calendars/{cal_id}/events/{ev_id}",
                get(get_event).put(update_event).delete(delete_event),
            )
            .route(
                "/calendar/v3/calendars/{cal_id}/events/{ev_id}/instances",
                get(list_instances),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        MockGoogle {
            base: format!("http://{addr}"),
            state,
        }
    }

    pub fn auth_url(&self) -> String {
        format!("{}/authorize", self.base)
    }
    pub fn token_url(&self) -> String {
        format!("{}/token", self.base)
    }
    pub fn api_url(&self) -> String {
        format!("{}/calendar/v3", self.base)
    }

    /// Simulate the user approving access at `authorize_url` as `email`.
    /// Returns `(redirect_uri, code, state)` to deliver to the callback.
    pub fn approve(&self, authorize_url: &str, email: &str) -> (String, String, String) {
        let u = Url::parse(authorize_url).expect("authorize url");
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(q.get("client_id").map(String::as_str), Some(CLIENT_ID));
        assert_eq!(
            q.get("code_challenge_method").map(String::as_str),
            Some("S256")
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

    pub fn seed_event(&self, cal_id: &str, ev: Value) -> Value {
        self.state.lock().unwrap().put_event(cal_id, ev)
    }

    pub fn list_raw_events(&self, cal_id: &str) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .events
            .get(cal_id)
            .map(|m| m.values().map(|(e, _)| e.clone()).collect())
            .unwrap_or_default()
    }

    pub fn revoke_all(&self) {
        let mut s = self.state.lock().unwrap();
        s.refresh.clear();
        s.access.clear();
    }

    pub fn invalidate_sync_tokens(&self, cal_id: &str) {
        let mut s = self.state.lock().unwrap();
        let cur = *s.versions.get(cal_id).unwrap_or(&0);
        s.invalidated_before.insert(cal_id.to_owned(), cur);
    }

    pub fn set_token_ttl(&self, secs: u64) {
        self.state.lock().unwrap().token_ttl = secs;
    }

    pub fn issued_access_tokens(&self) -> usize {
        self.state.lock().unwrap().issued_access_tokens
    }

    pub fn api_requests(&self) -> usize {
        self.state.lock().unwrap().api_requests
    }
}

fn oauth_error(code: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({ "error": code })),
    )
        .into_response()
}

fn issue(s: &mut MockState, email: &str, with_refresh: bool) -> Value {
    let at = rand_token();
    s.access.insert(
        at.clone(),
        (
            email.to_owned(),
            Instant::now() + Duration::from_secs(s.token_ttl),
        ),
    );
    s.issued_access_tokens += 1;
    let claims = URL_SAFE_NO_PAD.encode(json!({ "email": email, "sub": "123" }).to_string());
    let mut v = json!({
        "access_token": at,
        "expires_in": s.token_ttl,
        "token_type": "Bearer",
        "id_token": format!("eyJhbGciOiJub25lIn0.{claims}.sig"),
    });
    if with_refresh {
        let rt = rand_token();
        s.refresh.insert(rt.clone(), email.to_owned());
        v["refresh_token"] = json!(rt);
    }
    v
}

async fn token_endpoint(
    State(st): State<Arc<Mutex<MockState>>>,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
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
    match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some((challenge, redirect, email)) = f.get("code").and_then(|c| s.codes.remove(c))
            else {
                return oauth_error("invalid_grant");
            };
            let verifier = f.get("code_verifier").cloned().unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge
                || f.get("redirect_uri") != Some(&redirect)
            {
                return oauth_error("invalid_grant");
            }
            axum::Json(issue(&mut s, &email, true)).into_response()
        }
        Some("refresh_token") => {
            let Some(email) = f
                .get("refresh_token")
                .and_then(|r| s.refresh.get(r))
                .cloned()
            else {
                return oauth_error("invalid_grant");
            };
            axum::Json(issue(&mut s, &email, false)).into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

fn check_auth(s: &mut MockState, headers: &HeaderMap) -> bool {
    s.api_requests += 1;
    let Some(bearer) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    s.access
        .get(bearer)
        .is_some_and(|(_, exp)| *exp > Instant::now())
}

fn unauth() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({ "error": { "code": 401, "message": "Invalid Credentials" } })),
    )
        .into_response()
}

fn cal_json(c: &MockCalendar) -> Value {
    json!({
        "id": c.id,
        "summary": c.summary,
        "backgroundColor": c.background_color,
        "accessRole": c.access_role,
        "primary": c.primary,
    })
}

async fn list_calendars(State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let items: Vec<Value> = s.calendars.iter().map(cal_json).collect();
    axum::Json(json!({ "items": items })).into_response()
}

async fn get_calendar(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path(cal_id): Path<String>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    match s.calendars.iter().find(|c| c.id == cal_id) {
        Some(c) => axum::Json(cal_json(c)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({ "error": { "message": "not found" } })),
        )
            .into_response(),
    }
}

async fn list_events(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path(cal_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let since: Option<u64> = if let Some(tok) = q.get("syncToken") {
        let Ok(v) = tok.parse::<u64>() else {
            return (
                StatusCode::GONE,
                axum::Json(json!({ "error": { "message": "Sync token invalid" } })),
            )
                .into_response();
        };
        if s.invalidated_before
            .get(&cal_id)
            .is_some_and(|cut| v <= *cut)
        {
            return (
                StatusCode::GONE,
                axum::Json(json!({ "error": { "message": "Sync token expired" } })),
            )
                .into_response();
        }
        Some(v)
    } else {
        None
    };
    let cur = *s.versions.get(&cal_id).unwrap_or(&0);
    let items: Vec<Value> = s
        .events
        .get(&cal_id)
        .map(|m| {
            m.values()
                .filter(|(ev, ver)| {
                    if let Some(sv) = since {
                        *ver > sv
                    } else {
                        ev["status"].as_str() != Some("cancelled")
                            || ev.get("recurringEventId").is_some()
                    }
                })
                .map(|(ev, _)| ev.clone())
                .collect()
        })
        .unwrap_or_default();
    axum::Json(json!({
        "items": items,
        "nextSyncToken": cur.to_string(),
    }))
    .into_response()
}

async fn get_event(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path((cal_id, ev_id)): Path<(String, String)>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    match s.events.get(&cal_id).and_then(|m| m.get(&ev_id)) {
        Some((ev, _)) => axum::Json(ev.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({ "error": { "message": "not found" } })),
        )
            .into_response(),
    }
}

async fn create_event(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path(cal_id): Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let ev = s.put_event(&cal_id, body);
    (StatusCode::OK, axum::Json(ev)).into_response()
}

async fn update_event(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path((cal_id, ev_id)): Path<(String, String)>,
    axum::Json(mut body): axum::Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let existing = s
        .events
        .get(&cal_id)
        .and_then(|m| m.get(&ev_id))
        .map(|(e, _)| e.clone());
    if let Some(if_match) = headers.get("if-match").and_then(|v| v.to_str().ok())
        && let Some(cur) = &existing
        && cur["etag"].as_str() != Some(if_match)
    {
        return (
            StatusCode::PRECONDITION_FAILED,
            axum::Json(json!({ "error": { "message": "etag mismatch" } })),
        )
            .into_response();
    }
    body["id"] = json!(ev_id);
    if let Some(cur) = existing {
        if body.get("recurringEventId").is_none()
            && let Some(rec_id) = cur.get("recurringEventId")
        {
            body["recurringEventId"] = rec_id.clone();
        }
        if body.get("originalStartTime").is_none()
            && let Some(ost) = cur.get("originalStartTime")
        {
            body["originalStartTime"] = ost.clone();
        }
    }
    let ev = s.put_event(&cal_id, body);
    axum::Json(ev).into_response()
}

async fn delete_event(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path((cal_id, ev_id)): Path<(String, String)>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let mut existing = s
        .events
        .get(&cal_id)
        .and_then(|m| m.get(&ev_id))
        .map(|(e, _)| e.clone());
    if existing.is_none()
        && let Some((master_id, orig_dt)) = parse_synthetic_instance_id(&ev_id)
        && let Some((master, _)) = s.events.get(&cal_id).and_then(|m| m.get(&master_id))
    {
        let mut base = master.clone();
        base["id"] = json!(ev_id);
        base["recurringEventId"] = json!(master_id);
        base["originalStartTime"] = orig_dt;
        base.as_object_mut().unwrap().remove("recurrence");
        existing = Some(base);
    }
    let Some(existing) = existing else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(if_match) = headers.get("if-match").and_then(|v| v.to_str().ok())
        && existing["etag"].as_str() != Some(if_match)
    {
        return StatusCode::PRECONDITION_FAILED.into_response();
    }
    let mut cancelled = existing;
    cancelled["status"] = json!("cancelled");
    s.put_event(&cal_id, cancelled);
    StatusCode::NO_CONTENT.into_response()
}

async fn list_instances(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    Path((cal_id, ev_id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut s = st.lock().unwrap();
    if !check_auth(&mut s, &headers) {
        return unauth();
    }
    let Some(master) = s
        .events
        .get(&cal_id)
        .and_then(|m| m.get(&ev_id))
        .map(|(e, _)| e.clone())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut by_key: HashMap<String, Value> = HashMap::new();
    // Collect any stored exception/cancelled instances for this master.
    if let Some(m) = s.events.get(&cal_id) {
        for (ev, _) in m.values() {
            if ev["recurringEventId"].as_str() == Some(&ev_id) {
                let key = ev["id"].as_str().unwrap_or_default().to_owned();
                by_key.insert(key, ev.clone());
            }
        }
    }
    // Expand simple RRULE occurrences when timeMin/timeMax are given so pushing overrides works.
    if let (Some(t_min), Some(t_max)) = (q.get("timeMin"), q.get("timeMax"))
        && let (Ok(from), Ok(to)) = (t_min.parse::<Timestamp>(), t_max.parse::<Timestamp>())
        && let Ok(master_item) = torg_sync::google::map::from_google(
            &serde_json::from_value(master.clone()).unwrap_or_default(),
            &ev_id,
        )
        && let Some(rec) = master_item.recurrence()
    {
        let tz = master_item
            .start
            .as_ref()
            .and_then(|w| match w {
                torg_calendar::When::Zoned { tz, .. } => jiff::tz::TimeZone::get(tz).ok(),
                _ => None,
            })
            .unwrap_or(jiff::tz::TimeZone::UTC);
        if let Ok(occs) = rec.between(from, to, &tz, 200) {
            for occ in occs {
                let ts = match occ.to_timestamp(&tz) {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                let suffix = ts.strftime("%Y%m%dT%H%M%SZ").to_string();
                let inst_id = format!("{ev_id}_{suffix}");
                by_key.entry(inst_id.clone()).or_insert_with(|| {
                    let start_dt = if occ.is_date() {
                        json!({ "date": occ.civil().date().to_string() })
                    } else {
                        json!({ "dateTime": ts.to_string(), "timeZone": tz.iana_name().unwrap_or("UTC") })
                    };
                    let mut inst = master.clone();
                    inst["id"] = json!(inst_id);
                    inst["recurringEventId"] = json!(ev_id);
                    inst["originalStartTime"] = start_dt.clone();
                    inst["start"] = start_dt;
                    inst.as_object_mut().unwrap().remove("recurrence");
                    inst
                });
            }
        }
    }
    let items: Vec<Value> = by_key.into_values().collect();
    axum::Json(json!({ "items": items })).into_response()
}

fn parse_synthetic_instance_id(ev_id: &str) -> Option<(String, Value)> {
    let (master_id, suffix) = ev_id.rsplit_once('_')?;
    if suffix.len() == 16 && suffix.ends_with('Z') && suffix.contains('T') {
        let formatted = format!(
            "{}-{}-{}T{}:{}:{}Z",
            &suffix[0..4],
            &suffix[4..6],
            &suffix[6..8],
            &suffix[9..11],
            &suffix[11..13],
            &suffix[13..15]
        );
        if formatted.parse::<Timestamp>().is_ok() {
            return Some((master_id.to_owned(), json!({ "dateTime": formatted })));
        }
    }
    None
}
