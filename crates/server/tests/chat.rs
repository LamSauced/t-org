//! End-to-end chat over HTTP against a fake OpenAI-compatible model server.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use torg_core::users::NewUser;
use torg_core::{AdminCtx, Core, CoreConfig, Role, SecretBox};
use torg_server::{AppState, router};
use tower::ServiceExt;

/// Requests the fake model server received: (Authorization header, JSON body).
type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

/// Fake model server: first call asks for get_current_time, second answers.
async fn fake_model() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let seen2 = seen.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: axum::http::HeaderMap, body: String| {
                let seen = seen2.clone();
                async move {
                    let auth = headers.get(header::AUTHORIZATION).map(|v| v.to_str().unwrap().to_owned());
                    let mut seen = seen.lock().unwrap();
                    seen.push((auth, serde_json::from_str(&body).unwrap()));
                    let sse = if seen.len() == 1 {
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_current_time\",\"arguments\":\"\"}}]}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{}\"}}]}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                            "data: [DONE]\n\n"
                        )
                    } else {
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"user wants time\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"It is \"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"now.\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":7}}\n\n",
                            "data: [DONE]\n\n"
                        )
                    };
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                }
            }),
        )
        .route("/v1/models", get(|| async { axum::Json(json!({"data":[{"id":"fake-model"}]})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

struct T {
    app: Router,
    _dir: tempfile::TempDir,
}

impl T {
    async fn new() -> (Self, Core) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(
            dir.path().join("db"),
            SecretBox::from_key(&[5; 32]),
            CoreConfig::default(),
        )
        .await
        .unwrap();
        (
            T {
                app: router(AppState::new(core.clone())),
                _dir: dir,
            },
            core,
        )
    }

    async fn raw(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let req = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                req.body(Body::from(b.to_string())).unwrap()
            }
            None => req.body(Body::empty()).unwrap(),
        };
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn json(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (st, text) = self.raw(method, uri, token, body).await;
        (
            st,
            if text.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap()
            },
        )
    }
}

async fn user(core: &Core, t: &T, name: &str, role: Role) -> String {
    core.create_user(
        &AdminCtx::local_operator(),
        NewUser {
            username: name.into(),
            display_name: None,
            password: "password123".into(),
            role,
        },
    )
    .await
    .unwrap();
    let req = Request::post("/api/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username": name, "password": "password123"}).to_string(),
        ))
        .unwrap();
    let res = t.app.clone().oneshot(req).await.unwrap();
    let v: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    v["token"].as_str().unwrap().to_owned()
}

fn sse_events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect()
}

#[tokio::test]
async fn chat_with_tool_call_over_sse() {
    let (model_url, seen) = fake_model().await;
    let (t, core) = T::new().await;
    let admin = user(&core, &t, "admin", Role::Admin).await;
    let alice = user(&core, &t, "alice", Role::User).await;

    // Admin adds a shared provider; alice can see it but not the key.
    let (st, p) = t
        .json(
            Method::POST,
            "/api/providers",
            &admin,
            Some(json!({"name":"Fake","base_url": model_url, "api_key":"sk-shh","default_model":"fake-model","shared":true})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    let (_, list) = t.json(Method::GET, "/api/providers", &alice, None).await;
    assert_eq!(list[0]["name"], "Fake");
    assert_eq!(list[0]["has_api_key"], true);
    assert_eq!(list[0]["can_edit"], false);
    assert!(!list.to_string().contains("sk-shh"));

    let pid = p["id"].as_str().unwrap();
    let (st, models) = t
        .json(
            Method::GET,
            &format!("/api/providers/{pid}/models"),
            &alice,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(models[0]["id"], "fake-model");

    // Alice chats with no explicit settings: the shared default is used.
    let (st, conv) = t
        .json(Method::POST, "/api/conversations", &alice, None)
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let cid = conv["id"].as_str().unwrap();
    let (st, body) = t
        .raw(
            Method::POST,
            &format!("/api/conversations/{cid}/messages"),
            &alice,
            Some(json!({"text":"what time is it?"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let events = sse_events(&body);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types.first(), Some(&"message"));
    assert!(types.contains(&"tool_call_started"));
    assert!(types.contains(&"reasoning"));
    assert_eq!(types.last(), Some(&"done"), "{types:?}");
    let text: String = events
        .iter()
        .filter(|e| e["type"] == "text")
        .map(|e| e["text"].as_str().unwrap())
        .collect();
    assert_eq!(text, "It is now.");
    assert_eq!(events.last().unwrap()["usage"]["prompt_tokens"], 50);

    // The model server got the key, the tool, and the tool result on the second call.
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0.as_deref(), Some("Bearer sk-shh"));
        assert_eq!(seen[0].1["model"], "fake-model");
        assert_eq!(
            seen[0].1["tools"][0]["function"]["name"],
            "get_current_time"
        );
        let msgs = seen[1].1["messages"].as_array().unwrap();
        assert_eq!(msgs.last().unwrap()["role"], "tool");
        assert_eq!(msgs.last().unwrap()["tool_call_id"], "call_1");
    }

    // Stored history, title from first message.
    let (_, detail) = t
        .json(
            Method::GET,
            &format!("/api/conversations/{cid}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(detail["title"], "what time is it?");
    assert_eq!(detail["active"], false);
    let roles: Vec<&str> = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);

    // Another user can't read or post to it.
    let bob = user(&core, &t, "bob", Role::User).await;
    let (st, _) = t
        .json(
            Method::GET,
            &format!("/api/conversations/{cid}"),
            &bob,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = t
        .json(
            Method::POST,
            &format!("/api/conversations/{cid}/messages"),
            &bob,
            Some(json!({"text":"hi"})),
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn chat_settings_and_errors() {
    let (t, core) = T::new().await;
    let alice = user(&core, &t, "alice", Role::User).await;
    let (_, conv) = t
        .json(
            Method::POST,
            "/api/conversations",
            &alice,
            Some(json!({"title":"Plans"})),
        )
        .await;
    let cid = conv["id"].as_str().unwrap();

    // Nothing configured yet → 400 before any streaming starts.
    let (st, v) = t
        .json(
            Method::POST,
            &format!("/api/conversations/{cid}/messages"),
            &alice,
            Some(json!({"text":"hi"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("no model configured")
    );

    let (st, v) = t
        .json(
            Method::PUT,
            "/api/me/chat-settings",
            &alice,
            Some(json!({"timezone":"Mars/Olympus"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, v) = t
        .json(
            Method::PUT,
            "/api/me/chat-settings",
            &alice,
            Some(json!({"timezone":"Asia/Tokyo","reasoning_effort":"low","system_prompt":"Be brief."})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["timezone"], "Asia/Tokyo");

    // Unreachable model server → 502 from the models endpoint.
    let (_, p) = t
        .json(
            Method::POST,
            "/api/providers",
            &alice,
            Some(json!({"name":"Dead","base_url":"http://127.0.0.1:1"})),
        )
        .await;
    let (st, v) = t
        .json(
            Method::GET,
            &format!("/api/providers/{}/models", p["id"].as_str().unwrap()),
            &alice,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{v}");

    let (_, tools) = t.json(Method::GET, "/api/tools", &alice, None).await;
    assert_eq!(tools[0]["name"], "get_current_time");
}
