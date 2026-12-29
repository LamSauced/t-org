use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use futures::StreamExt;
use torg_providers::{
    ChatEvent, ChatProvider, ChatRequest, FinishReason, Message, OpenAiCompat, ProviderError,
    ToolSpec,
};

const BASALT_FIXTURE: &str = include_str!("fixtures/basalt_parallel_tools.sse");

/// Start a fake server answering /v1/chat/completions with `status` + `body`.
/// Returns its base URL and the captured request (auth header, JSON body).
async fn fake_server(
    status: StatusCode,
    body: &'static str,
) -> (
    String,
    Arc<Mutex<Option<(Option<String>, serde_json::Value)>>>,
) {
    let seen = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, body_in: String| {
                let seen = seen2.clone();
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .map(|v| v.to_str().unwrap().to_owned());
                    *seen.lock().unwrap() = Some((auth, serde_json::from_str(&body_in).unwrap()));
                    (status, [(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                }
            }),
        )
        .route(
            "/v1/models",
            get(|| async {
                axum::Json(serde_json::json!({"object":"list","data":[
                    {"id":"zeta","meta":{"n_ctx":128000}},
                    {"id":"alpha","context_length":8192},
                    {"no_id":true}
                ]}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

async fn collect(p: &OpenAiCompat, req: ChatRequest) -> Vec<Result<ChatEvent, ProviderError>> {
    p.chat(req).await.unwrap().collect().await
}

fn req() -> ChatRequest {
    ChatRequest {
        model: "amuse-glummer".into(),
        messages: vec![Message::user("time in Tokyo and Paris?")],
        tools: vec![ToolSpec {
            name: "get_time".into(),
            description: "Get time".into(),
            parameters: serde_json::json!({"type":"object","properties":{"tz":{"type":"string"}}}),
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn parses_real_basalt_stream_with_parallel_tool_calls() {
    let (url, seen) = fake_server(StatusCode::OK, BASALT_FIXTURE).await;
    let p = OpenAiCompat::new(&url, Some("sk-test".into())).unwrap();
    let events = collect(&p, req()).await;

    let (auth, body) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer sk-test"));
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"][0]["function"]["name"], "get_time");

    let events: Vec<ChatEvent> = events.into_iter().map(Result::unwrap).collect();
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "I'll check the current time in both Tokyo and Paris.");
    assert!(events.iter().any(|e| matches!(e, ChatEvent::Reasoning(_))));
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ToolCallStarted { index, name, .. } => Some((*index, name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(started, vec![(0, "get_time"), (1, "get_time")]);

    let ChatEvent::Finished(fin) = events.last().unwrap() else {
        panic!("last event must be Finished")
    };
    assert_eq!(fin.finish_reason, FinishReason::ToolCalls);
    assert_eq!(fin.tool_calls.len(), 2);
    assert_eq!(fin.tool_calls[0].id, "call_b96937627cd3492f8d8476b1");
    assert_eq!(fin.tool_calls[0].arguments, r#"{"tz":"Asia/Tokyo"}"#);
    assert_eq!(fin.tool_calls[1].arguments, r#"{"tz":"Europe/Paris"}"#);
    let usage = fin.usage.as_ref().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (676, 239));
    assert_eq!(usage.reasoning_tokens, Some(122));
}

#[tokio::test]
async fn http_errors_surface_server_message() {
    let (url, _) = fake_server(
        StatusCode::UNAUTHORIZED,
        r#"{"error":{"message":"invalid api key"}}"#,
    )
    .await;
    let p = OpenAiCompat::new(&url, None).unwrap();
    match p.chat(req()).await {
        Err(ProviderError::Api { status, message }) => {
            assert_eq!(status, 401);
            assert_eq!(message, "invalid api key");
        }
        other => panic!("expected Api error, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn stream_without_done_marker_is_accepted_if_finished() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
                data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let (url, _) = fake_server(StatusCode::OK, body).await;
    let p = OpenAiCompat::new(&url, None).unwrap();
    let events: Vec<_> = collect(&p, req())
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(events[0], ChatEvent::Text("hi".into()));
    assert!(matches!(&events[1], ChatEvent::Finished(f) if f.finish_reason == FinishReason::Stop));
}

#[tokio::test]
async fn truncated_stream_is_an_error() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let (url, _) = fake_server(StatusCode::OK, body).await;
    let p = OpenAiCompat::new(&url, None).unwrap();
    let events = collect(&p, req()).await;
    assert!(matches!(
        events.last(),
        Some(Err(ProviderError::Protocol(_)))
    ));
}

#[tokio::test]
async fn mid_stream_error_object() {
    let body = "data: {\"error\":{\"message\":\"out of memory\"}}\n\n";
    let (url, _) = fake_server(StatusCode::OK, body).await;
    let p = OpenAiCompat::new(&url, None).unwrap();
    let events = collect(&p, req()).await;
    assert!(
        matches!(&events[0], Err(ProviderError::Api { message, .. }) if message == "out of memory")
    );
}

#[tokio::test]
async fn lists_models_with_context_lengths() {
    let (url, _) = fake_server(StatusCode::OK, "").await;
    let p = OpenAiCompat::new(&url, None).unwrap();
    let models = p.list_models().await.unwrap();
    let got: Vec<_> = models
        .iter()
        .map(|m| (m.id.as_str(), m.context_length))
        .collect();
    assert_eq!(got, vec![("alpha", Some(8192)), ("zeta", Some(128000))]);
}

#[tokio::test]
async fn unreachable_server_is_a_connect_error() {
    let p = OpenAiCompat::new("http://127.0.0.1:1", None).unwrap();
    assert!(matches!(
        p.chat(req()).await,
        Err(ProviderError::Connect(_))
    ));
}

/// Live check against a real server:
/// `T_ORG_TEST_OPENAI_URL=http://localhost:8080 T_ORG_TEST_MODEL=amuse-glummer cargo test -p torg-providers -- --ignored`
#[tokio::test]
#[ignore]
async fn live_server_tool_call() {
    let url = std::env::var("T_ORG_TEST_OPENAI_URL").expect("T_ORG_TEST_OPENAI_URL");
    let model = std::env::var("T_ORG_TEST_MODEL").expect("T_ORG_TEST_MODEL");
    let p = OpenAiCompat::new(&url, std::env::var("T_ORG_TEST_API_KEY").ok()).unwrap();
    assert!(p.list_models().await.unwrap().iter().any(|m| m.id == model));
    let mut r = req();
    r.model = model;
    r.reasoning_effort = Some("low".into());
    let events: Vec<_> = collect(&p, r)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let ChatEvent::Finished(fin) = events.last().unwrap() else {
        panic!()
    };
    assert!(
        !fin.tool_calls.is_empty(),
        "model did not call the tool: {events:?}"
    );
    for c in &fin.tool_calls {
        serde_json::from_str::<serde_json::Value>(&c.arguments).expect("arguments are JSON");
    }
}

/// Live check against a local embedding server (Qwen3-Embedding on :8081), if running.
#[tokio::test]
async fn live_embeddings_if_available() {
    let url =
        std::env::var("T_ORG_TEST_EMBED_URL").unwrap_or_else(|_| "http://127.0.0.1:8081".into());
    let e = torg_providers::Embedder::new(&url, None, "").unwrap();
    let inputs: Vec<String> = (0..20).map(|i| format!("note number {i}")).collect();
    match e.embed(&inputs).await {
        Ok(v) => {
            assert_eq!(v.len(), 20, "batched across requests, order kept");
            let n: f32 = v[0].iter().map(|x| x * x).sum();
            assert!((n - 1.0).abs() < 1e-3);
            // Same text → same vector, regardless of batch position.
            let again = e.embed(&[inputs[17].clone()]).await.unwrap();
            assert!(torg_providers::embed::dot(&again[0], &v[17]) > 0.999);
        }
        Err(err) => eprintln!("SKIPPED (no embedding server at {url}): {err}"),
    }
}
