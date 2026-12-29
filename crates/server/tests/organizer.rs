use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_server::{AppState, router};
use tower::ServiceExt;

struct T {
    app: Router,
    core: Core,
    _dir: tempfile::TempDir,
}

impl T {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(
            dir.path().join("db"),
            SecretBox::from_key(&[9; 32]),
            CoreConfig::default(),
        )
        .await
        .unwrap();
        T {
            app: router(AppState::new(core.clone())),
            core,
            _dir: dir,
        }
    }

    fn req(method: Method, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
        let b = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        }
    }

    async fn raw(&self, req: Request<Body>) -> (StatusCode, String) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let st = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (st, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn json(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (st, text) = self.raw(Self::req(method, uri, token, body)).await;
        (
            st,
            if text.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            },
        )
    }

    async fn user(&self, name: &str, tz: &str) -> String {
        self.core
            .create_user(
                &AdminCtx::local_operator(),
                NewUser {
                    username: name.into(),
                    display_name: None,
                    password: "password123".into(),
                    role: Role::User,
                },
            )
            .await
            .unwrap();
        let login = Request::post("/api/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"username": name, "password": "password123"}).to_string(),
            ))
            .unwrap();
        let (_, text) = self.raw(login).await;
        let token = serde_json::from_str::<Value>(&text).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let (st, _) = self
            .json(
                Method::PUT,
                "/api/me/chat-settings",
                &token,
                Some(json!({"timezone": tz})),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        token
    }
}

/// Percent-encode a query value ("[", "]", ":" and "+" in occurrence keys).
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn events_over_http() {
    let t = T::new().await;
    let a = t.user("alice", "America/New_York").await;
    let (st, ev) = t
        .json(
            Method::POST,
            "/api/events",
            &a,
            Some(json!({"summary": "Gym", "start": "2026-02-02 07:00", "duration_minutes": 45, "rrule": "FREQ=WEEKLY;BYDAY=MO,TH;COUNT=4", "reminders": [{"minutes_before": 15}]})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{ev}");
    assert_eq!(ev["start"], "2026-02-02T07:00:00[America/New_York]");
    let id = ev["id"].as_str().unwrap().to_owned();

    let (st, list) = t
        .json(
            Method::GET,
            "/api/events?from=2026-02-01&to=2026-02-28",
            &a,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{list}");
    let starts: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["start"].as_str().unwrap())
        .collect();
    assert_eq!(starts.len(), 4);
    let occ = list[1]["occurrence"].as_str().unwrap().to_owned();
    assert_eq!(occ, "2026-02-05T07:00:00[America/New_York]");

    // Move only the second instance.
    let (st, o) = t
        .json(
            Method::PATCH,
            &format!("/api/events/{id}?occurrence={}", enc(&occ)),
            &a,
            Some(json!({"start": "2026-02-05 18:00"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{o}");
    assert_eq!(o["recurrence_id"], occ);
    // Delete the third.
    let third = list[2]["occurrence"].as_str().unwrap();
    let (st, _) = t
        .json(
            Method::DELETE,
            &format!("/api/events/{id}?occurrence={}", enc(third)),
            &a,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, list) = t
        .json(
            Method::GET,
            "/api/events?from=2026-02-01&to=2026-02-28",
            &a,
            None,
        )
        .await;
    let starts: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["start"].as_str().unwrap())
        .collect();
    assert_eq!(
        starts,
        vec![
            "2026-02-02T07:00:00[America/New_York]",
            "2026-02-05T18:00:00[America/New_York]",
            "2026-02-12T07:00:00[America/New_York]"
        ]
    );

    let (st, v) = t
        .json(
            Method::GET,
            "/api/events?from=garbage&to=2026-02-28",
            &a,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, _) = t.json(Method::GET, "/api/events", &a, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Isolation over HTTP.
    let b = t.user("bob", "UTC").await;
    let (st, _) = t
        .json(Method::GET, &format!("/api/events/{id}"), &b, None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (_, bl) = t
        .json(
            Method::GET,
            "/api/events?from=2026-02-01&to=2026-02-28",
            &b,
            None,
        )
        .await;
    assert_eq!(bl, json!([]));
}

#[tokio::test]
async fn ics_tasks_and_notes_over_http() {
    let t = T::new().await;
    let a = t.user("alice", "Europe/London").await;
    let (_, cals) = t.json(Method::GET, "/api/calendars", &a, None).await;
    let cal = cals[0]["id"].as_str().unwrap().to_owned();

    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x1\r\nDTSTART;VALUE=DATE:20260301\r\nSUMMARY:Trip\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let req = Request::post(format!("/api/calendars/{cal}/ics"))
        .header("authorization", format!("Bearer {a}"))
        .header("content-type", "text/calendar")
        .body(Body::from(ics))
        .unwrap();
    let (st, report) = t.raw(req).await;
    assert_eq!(st, StatusCode::OK, "{report}");
    assert!(report.contains("\"created\":1"));
    let res = t
        .app
        .clone()
        .oneshot(T::req(
            Method::GET,
            &format!("/api/calendars/{cal}/ics"),
            &a,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(
        res.headers()["content-type"],
        "text/calendar; charset=utf-8"
    );
    let body =
        String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(
        body.contains("UID:x1") && body.contains("DTSTART;VALUE=DATE:20260301"),
        "{body}"
    );

    let (st, task) = t
        .json(
            Method::POST,
            "/api/tasks",
            &a,
            Some(json!({"summary": "Book hotel", "due": "2026-02-20", "priority": 2})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{task}");
    let tid = task["id"].as_str().unwrap();
    let (_, done) = t
        .json(
            Method::PATCH,
            &format!("/api/tasks/{tid}"),
            &a,
            Some(json!({"completed": true})),
        )
        .await;
    assert_eq!(done["status"], "COMPLETED");
    let (_, open) = t.json(Method::GET, "/api/tasks", &a, None).await;
    assert_eq!(open, json!([]));
    let (_, all) = t
        .json(Method::GET, "/api/tasks?include_completed=true", &a, None)
        .await;
    assert_eq!(all.as_array().unwrap().len(), 1);

    let (st, note) = t
        .json(
            Method::POST,
            "/api/notes",
            &a,
            Some(json!({"title": "Packing", "body": "passport"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let nid = note["id"].as_str().unwrap();
    let (_, n) = t
        .json(
            Method::PATCH,
            &format!("/api/notes/{nid}"),
            &a,
            Some(json!({"append": "charger"})),
        )
        .await;
    assert_eq!(n["body"], "passport\ncharger");
    let (_, found) = t.json(Method::GET, "/api/notes?q=CHARGER", &a, None).await;
    assert_eq!(found[0]["title"], "Packing");
}

#[tokio::test]
async fn stream_delivers_only_own_events() {
    let t = T::new().await;
    let a = t.user("alice", "UTC").await;
    let b = t.user("bob", "UTC").await;
    let res = t
        .app
        .clone()
        .oneshot(T::req(Method::GET, "/api/stream", &a, None))
        .await
        .unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body();

    // Bob's change must not reach Alice; Alice's must.
    let (st, _) = t
        .json(
            Method::POST,
            "/api/notes",
            &b,
            Some(json!({"title": "bob's"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = t
        .json(
            Method::POST,
            "/api/notes",
            &a,
            Some(json!({"title": "alice's"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);

    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("event within 5s")
        .unwrap()
        .unwrap();
    let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
    assert!(
        text.contains(r#""type":"changed""#) && text.contains(r#""what":"notes""#),
        "{text}"
    );
    // Nothing else queued (Bob's event was filtered out).
    let next = tokio::time::timeout(Duration::from_millis(300), body.frame()).await;
    assert!(next.is_err(), "unexpected extra event: {next:?}");
}
