//! OpenAI-compatible `/chat/completions` client. Works with OpenAI, Ollama,
//! llama.cpp, vLLM, LM Studio, OpenRouter, Basalt and similar servers.

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sse::SseParser;
use torg_net::Access;

use crate::{
    ChatEvent, ChatProvider, ChatRequest, ChatStream, FinishReason, Finished, Message, ModelInfo,
    ProviderError, Role, ToolCall, Usage,
};

/// One HTTP client per access level for the whole process (connection
/// pooling, TLS roots loaded once).
pub(crate) fn http(access: Access) -> &'static reqwest::Client {
    static OPEN: OnceLock<reqwest::Client> = OnceLock::new();
    static PUBLIC: OnceLock<reqwest::Client> = OnceLock::new();
    let cell = match access {
        Access::Any => &OPEN,
        Access::PublicOnly => &PUBLIC,
    };
    cell.get_or_init(|| {
        let b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // Max silence between bytes. Generous: local servers may load a model first.
            .read_timeout(Duration::from_secs(600))
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")));
        torg_net::configure(b, access, 10)
            .build()
            .expect("HTTP client configuration is valid")
    })
}

/// Validate a base URL and add `/v1` when only a host was given
/// (`http://host:8080` → `http://host:8080/v1`).
pub fn normalize_base_url(raw: &str) -> Result<String, ProviderError> {
    let mut url = reqwest::Url::parse(raw.trim())
        .map_err(|e| ProviderError::Config(format!("invalid base URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ProviderError::Config(
            "base URL must start with http:// or https://".into(),
        ));
    }
    if url.host_str().is_none() {
        return Err(ProviderError::Config("base URL needs a host".into()));
    }
    if url.path() == "/" || url.path().is_empty() {
        url.set_path("/v1");
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub struct OpenAiCompat {
    base_url: String,
    api_key: Option<String>,
    access: Access,
}

impl OpenAiCompat {
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, ProviderError> {
        Ok(Self {
            base_url: normalize_base_url(base_url)?,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            access: Access::Any,
        })
    }

    /// Restrict where this client may connect (see [`torg_net`]).
    pub fn with_access(mut self, access: Access) -> Result<Self, ProviderError> {
        let url = reqwest::Url::parse(&self.base_url)
            .map_err(|e| ProviderError::Config(e.to_string()))?;
        torg_net::check_url(&url, access).map_err(|e| ProviderError::Config(e.to_string()))?;
        self.access = access;
        Ok(self)
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let req = http(self.access).request(method, format!("{}{path}", self.base_url));
        match &self.api_key {
            Some(k) => req.bearer_auth(k),
            None => req,
        }
    }

    async fn chat_impl(&self, req: ChatRequest) -> Result<ChatStream, ProviderError> {
        let body = build_body(&req);
        let resp = self
            .request(reqwest::Method::POST, "/chat/completions")
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .json(&body)
            .send()
            .await?;
        let resp = check_status(resp).await?;
        let body = resp.bytes_stream().map(|r| r.map(|b| b.to_vec())).boxed();
        Ok(event_stream(body))
    }

    async fn list_models_impl(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let resp = self
            .request(reqwest::Method::GET, "/models")
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        let resp = check_status(resp).await?;
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            data: Vec<Value>,
        }
        let list: List = resp
            .json()
            .await
            .map_err(|e| ProviderError::Protocol(format!("model list: {e}")))?;
        let mut models: Vec<ModelInfo> = list
            .data
            .into_iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_str()?.to_owned();
                let context_length = ["context_length", "context_window", "max_model_len"]
                    .iter()
                    .find_map(|k| m.get(*k).and_then(Value::as_u64))
                    .or_else(|| m.pointer("/meta/n_ctx").and_then(Value::as_u64));
                Some(ModelInfo {
                    id,
                    context_length,
                    vision: detect_vision(&m),
                })
            })
            .collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(models)
    }
}

impl ChatProvider for OpenAiCompat {
    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<ChatStream, ProviderError>> {
        self.chat_impl(req).boxed()
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        self.list_models_impl().boxed()
    }
}

fn build_body(req: &ChatRequest) -> Value {
    let messages: Vec<Value> = req.messages.iter().map(message_json).collect();
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    let obj = body.as_object_mut().expect("object literal");
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": { "name": t.name, "description": t.description, "parameters": t.parameters },
                })
            })
            .collect();
        obj.insert("tools".into(), Value::Array(tools));
    }
    if let Some(t) = req.temperature {
        obj.insert("temperature".into(), json!(t));
    }
    if let Some(m) = req.max_tokens {
        obj.insert("max_tokens".into(), json!(m));
    }
    if let Some(e) = &req.reasoning_effort {
        obj.insert("reasoning_effort".into(), json!(e));
    }
    body
}

fn message_json(m: &Message) -> Value {
    match m.role {
        Role::Assistant if !m.tool_calls.is_empty() => {
            let calls: Vec<Value> = m
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments },
                    })
                })
                .collect();
            let content = if m.content.is_empty() {
                Value::Null
            } else {
                json!(m.content)
            };
            json!({ "role": "assistant", "content": content, "tool_calls": calls })
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": m.tool_call_id.as_deref().unwrap_or_default(),
            "content": m.content,
        }),
        Role::User if !m.images.is_empty() => {
            // OpenAI-style content parts: the text, then each image.
            let mut parts = vec![json!({ "type": "text", "text": m.content })];
            parts.extend(
                m.images
                    .iter()
                    .map(|url| json!({ "type": "image_url", "image_url": { "url": url } })),
            );
            json!({ "role": "user", "content": parts })
        }
        role => json!({ "role": role.as_str(), "content": m.content }),
    }
}

/// Inspect common OpenAI-compatible model metadata fields for vision support.
fn detect_vision(m: &Value) -> Option<bool> {
    if let Some(v) = m.pointer("/capabilities/vision").and_then(Value::as_bool) {
        return Some(v);
    }
    if let Some(v) = m.pointer("/meta/multimodal").and_then(Value::as_bool) {
        return Some(v);
    }
    for ptr in [
        "/input_modalities",
        "/architecture/input_modalities",
        "/modalities",
    ] {
        if let Some(arr) = m.pointer(ptr).and_then(Value::as_array)
            && !arr.is_empty()
        {
            return Some(
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image"))),
            );
        }
    }
    None
}

pub(crate) async fn check_status(
    resp: reqwest::Response,
) -> Result<reqwest::Response, ProviderError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = resp.text().await.unwrap_or_default();
    Err(ProviderError::Api {
        status: status.as_u16(),
        message: error_message(&text),
    })
}

/// Pull a readable message out of the various error body shapes servers use.
fn error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        for ptr in ["/error/message", "/error", "/message", "/detail"] {
            if let Some(s) = v.pointer(ptr).and_then(Value::as_str) {
                return s.to_owned();
            }
        }
    }
    let t = body.trim();
    if t.is_empty() {
        "(empty response)".into()
    } else {
        t.chars().take(500).collect()
    }
}

// ----------------------------------------------------------------- streaming

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Option<Vec<Choice>>,
    #[serde(default)]
    usage: Option<UsageJson>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FnDelta>,
}

#[derive(Deserialize)]
struct FnDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct UsageJson {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    completion_tokens_details: Option<UsageDetails>,
}

#[derive(Deserialize)]
struct UsageDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

#[derive(Default)]
struct PartialCall {
    id: Option<String>,
    name: String,
    arguments: String,
    announced: bool,
}

/// Accumulates streamed deltas into complete tool calls and the final result.
#[derive(Default)]
pub(crate) struct Accumulator {
    calls: BTreeMap<usize, PartialCall>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

impl Accumulator {
    pub fn on_data(
        &mut self,
        data: &str,
        out: &mut VecDeque<ChatEvent>,
    ) -> Result<(), ProviderError> {
        let chunk: Chunk = serde_json::from_str(data).map_err(|e| {
            ProviderError::Protocol(format!("bad stream chunk ({e}): {}", truncate(data)))
        })?;
        if let Some(err) = chunk.error {
            let msg = err
                .pointer("/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| err.to_string());
            return Err(ProviderError::Api {
                status: 200,
                message: msg,
            });
        }
        if let Some(u) = chunk.usage {
            self.usage = Some(Usage {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                reasoning_tokens: u.completion_tokens_details.and_then(|d| d.reasoning_tokens),
            });
        }
        for choice in chunk.choices.unwrap_or_default() {
            if choice.index.unwrap_or(0) != 0 {
                continue;
            }
            if let Some(d) = choice.delta {
                if let Some(r) = d
                    .reasoning_content
                    .or(d.reasoning)
                    .filter(|s| !s.is_empty())
                {
                    out.push_back(ChatEvent::Reasoning(r));
                }
                if let Some(c) = d.content.filter(|s| !s.is_empty()) {
                    out.push_back(ChatEvent::Text(c));
                }
                for (pos, tc) in d.tool_calls.unwrap_or_default().into_iter().enumerate() {
                    let index = tc.index.unwrap_or(pos);
                    let call = self.calls.entry(index).or_default();
                    if call.id.is_none() {
                        call.id = tc.id.filter(|s| !s.is_empty());
                    }
                    if let Some(f) = tc.function {
                        if let Some(n) = f.name {
                            // Most servers send the name once; tolerate ones that repeat it.
                            if call.name.is_empty() || n != call.name {
                                call.name.push_str(&n);
                            }
                        }
                        if let Some(a) = f.arguments {
                            call.arguments.push_str(&a);
                        }
                    }
                    if !call.announced && !call.name.is_empty() {
                        call.announced = true;
                        out.push_back(ChatEvent::ToolCallStarted {
                            index,
                            id: call.id.clone().unwrap_or_else(|| format!("call_{index}")),
                            name: call.name.clone(),
                        });
                    }
                }
            }
            if let Some(f) = choice.finish_reason {
                self.finish_reason = Some(f);
            }
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Finished {
        let tool_calls: Vec<ToolCall> = std::mem::take(&mut self.calls)
            .into_iter()
            .filter(|(_, c)| !c.name.is_empty())
            .map(|(i, c)| ToolCall {
                id: c.id.unwrap_or_else(|| format!("call_{i}")),
                name: c.name,
                arguments: if c.arguments.trim().is_empty() {
                    "{}".into()
                } else {
                    c.arguments
                },
            })
            .collect();
        let finish_reason = match self.finish_reason.as_deref() {
            _ if !tool_calls.is_empty() => FinishReason::ToolCalls,
            Some("stop") | Some("eos") | Some("end_turn") => FinishReason::Stop,
            Some("length") | Some("max_tokens") => FinishReason::Length,
            Some("content_filter") => FinishReason::ContentFilter,
            Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
            _ => FinishReason::Unknown,
        };
        Finished {
            finish_reason,
            tool_calls,
            usage: self.usage.take(),
        }
    }

    fn saw_finish(&self) -> bool {
        self.finish_reason.is_some()
    }
}

fn truncate(s: &str) -> String {
    s.chars().take(200).collect()
}

struct StreamState {
    body: BoxStream<'static, Result<Vec<u8>, reqwest::Error>>,
    sse: SseParser,
    acc: Accumulator,
    queue: VecDeque<Result<ChatEvent, ProviderError>>,
    done: bool,
}

impl StreamState {
    /// Handle one SSE payload. Returns true when the stream is complete.
    fn on_payload(&mut self, data: &str) -> bool {
        if data.trim() == "[DONE]" {
            let fin = self.acc.finish();
            self.queue.push_back(Ok(ChatEvent::Finished(fin)));
            return true;
        }
        let mut events = VecDeque::new();
        match self.acc.on_data(data, &mut events) {
            Ok(()) => {
                self.queue.extend(events.into_iter().map(Ok));
                false
            }
            Err(e) => {
                self.queue.extend(events.into_iter().map(Ok));
                self.queue.push_back(Err(e));
                true
            }
        }
    }
}

pub(crate) fn event_stream(
    body: BoxStream<'static, Result<Vec<u8>, reqwest::Error>>,
) -> ChatStream {
    let state = StreamState {
        body,
        sse: SseParser::default(),
        acc: Accumulator::default(),
        queue: VecDeque::new(),
        done: false,
    };
    futures::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(ev) = st.queue.pop_front() {
                return Some((ev, st));
            }
            if st.done {
                return None;
            }
            match st.body.next().await {
                Some(Ok(bytes)) => {
                    for data in st.sse.push(&bytes) {
                        if st.on_payload(&data) {
                            st.done = true;
                            break;
                        }
                    }
                }
                Some(Err(e)) => {
                    st.queue.push_back(Err(e.into()));
                    st.done = true;
                }
                None => {
                    st.done = true;
                    let tail = st.sse.finish();
                    if let Some(data) = tail
                        && st.on_payload(&data)
                    {
                        continue;
                    }
                    // No [DONE]: accept if the server at least sent a finish reason.
                    if st.acc.saw_finish() {
                        let fin = st.acc.finish();
                        st.queue.push_back(Ok(ChatEvent::Finished(fin)));
                    } else {
                        st.queue.push_back(Err(ProviderError::Protocol(
                            "stream ended before the response was complete".into(),
                        )));
                    }
                }
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_normalization() {
        assert_eq!(
            normalize_base_url("http://localhost:8080").unwrap(),
            "http://localhost:8080/v1"
        );
        assert_eq!(
            normalize_base_url("http://localhost:8080/").unwrap(),
            "http://localhost:8080/v1"
        );
        assert_eq!(
            normalize_base_url("https://api.x.com/v1/").unwrap(),
            "https://api.x.com/v1"
        );
        assert_eq!(
            normalize_base_url(" https://h/api/openai ").unwrap(),
            "https://h/api/openai"
        );
        assert!(normalize_base_url("ftp://h").is_err());
        assert!(normalize_base_url("not a url").is_err());
    }

    #[test]
    fn user_images_become_content_parts() {
        let mut m = Message::user("what is this?");
        m.images = vec!["data:image/jpeg;base64,AAAA".into()];
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![m, Message::user("plain")],
            ..Default::default()
        };
        let b = build_body(&req);
        assert_eq!(
            b["messages"][0]["content"],
            serde_json::json!([
                { "type": "text", "text": "what is this?" },
                { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,AAAA" } },
            ])
        );
        assert_eq!(b["messages"][1]["content"], "plain");
    }

    #[test]
    fn serializes_tool_round_trip_messages() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![
                Message::user("hi"),
                Message::assistant(
                    "",
                    vec![ToolCall {
                        id: "c1".into(),
                        name: "t".into(),
                        arguments: "{}".into(),
                    }],
                ),
                Message::tool_result("c1", "{\"ok\":true}"),
            ],
            reasoning_effort: Some("low".into()),
            ..Default::default()
        };
        let b = build_body(&req);
        assert_eq!(b["messages"][1]["content"], Value::Null);
        assert_eq!(b["messages"][1]["tool_calls"][0]["function"]["name"], "t");
        assert_eq!(b["messages"][2]["tool_call_id"], "c1");
        assert_eq!(b["reasoning_effort"], "low");
        assert!(b.get("tools").is_none());
    }

    #[test]
    fn error_message_shapes() {
        assert_eq!(
            error_message(r#"{"error":{"message":"bad key"}}"#),
            "bad key"
        );
        assert_eq!(
            error_message(r#"{"error":"model not found"}"#),
            "model not found"
        );
        assert_eq!(error_message(r#"{"detail":"nope"}"#), "nope");
        assert_eq!(error_message("plain text"), "plain text");
    }

    #[test]
    fn detects_vision_capabilities_from_model_metadata() {
        assert_eq!(
            detect_vision(&serde_json::json!({ "input_modalities": ["text", "image"] })),
            Some(true)
        );
        assert_eq!(
            detect_vision(&serde_json::json!({ "capabilities": { "vision": true } })),
            Some(true)
        );
        assert_eq!(
            detect_vision(
                &serde_json::json!({ "architecture": { "input_modalities": ["text", "IMAGE"] } })
            ),
            Some(true)
        );
        assert_eq!(
            detect_vision(&serde_json::json!({ "input_modalities": ["text"] })),
            Some(false)
        );
        assert_eq!(detect_vision(&serde_json::json!({})), None);
    }
}
