//! Model provider clients. Providers stream [`ChatEvent`]s; tool-call fragments are
//! reassembled here so callers only ever see complete [`ToolCall`]s.

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

pub mod embed;
#[cfg(feature = "local-embed")]
pub mod local_embed;
mod openai;
mod sse;

pub use embed::Embedder;
pub use openai::{OpenAiCompat, normalize_base_url};

// ------------------------------------------------------------------ messages

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// A complete tool call requested by the model. `arguments` is the raw JSON text
/// as produced by the model (it may be invalid JSON; callers must handle that).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Assistant messages only.
    pub tool_calls: Vec<ToolCall>,
    /// Tool messages only: the call this is a result for.
    pub tool_call_id: Option<String>,
    /// User messages only: images for vision models, as `data:` URLs.
    pub images: Vec<String>,
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            images: Vec::new(),
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            tool_calls,
            ..Self::new(Role::Assistant, content)
        }
    }
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(call_id.into()),
            ..Self::new(Role::Tool, content)
        }
    }
}

/// A function the model may call. `name` must match `^[a-zA-Z0-9_-]{1,64}$`
/// (OpenAI-compatible APIs reject other names).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// e.g. "low" / "medium" / "high"; only sent when set.
    pub reasoning_effort: Option<String>,
}

// -------------------------------------------------------------------- events

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    /// Stream ended without a reason (some servers omit it).
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub finish_reason: FinishReason,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// Visible answer text.
    Text(String),
    /// Model "thinking" text (`reasoning_content` / `reasoning`), kept separate.
    Reasoning(String),
    /// The model began a tool call (arguments still streaming). For UI feedback.
    ToolCallStarted {
        index: usize,
        id: String,
        name: String,
    },
    /// Always the last event of a successful stream.
    Finished(Finished),
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    /// True if the server reports image input support, false if text-only, None if unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("could not reach the model server: {0}")]
    Connect(String),
    #[error("model server returned HTTP {status}: {message}")]
    Api { status: u16, message: String },
    #[error("unexpected response from model server: {0}")]
    Protocol(String),
    #[error("model server timed out")]
    Timeout,
    #[error("invalid provider configuration: {0}")]
    Config(String),
}

impl From<reqwest::Error> for ProviderError {
    fn from(e: reqwest::Error) -> Self {
        // reqwest errors include the URL but never headers, so no API key leaks here.
        if let Some(b) = torg_net::find_blocked(&e) {
            ProviderError::Config(b.to_string())
        } else if e.is_timeout() {
            ProviderError::Timeout
        } else if e.is_connect() || e.is_request() {
            ProviderError::Connect(e.to_string())
        } else {
            ProviderError::Protocol(e.to_string())
        }
    }
}

pub type ChatStream = BoxStream<'static, Result<ChatEvent, ProviderError>>;

pub trait ChatProvider: Send + Sync {
    /// Start a streaming chat completion.
    fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<ChatStream, ProviderError>>;
    /// List models the server offers (also serves as a connection test).
    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>>;
}
