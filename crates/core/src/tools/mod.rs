//! Tools the agent can call. Built-ins live here; MCP and custom tools (M5)
//! will plug into the same [`Tool`] trait.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use torg_providers::{ToolCall, ToolSpec};

use crate::Core;
use crate::auth::UserCtx;

mod organizer;

/// Max size of a tool result handed back to the model.
const MAX_RESULT_BYTES: usize = 32 * 1024;
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// Everything a tool may use while running on behalf of a user.
pub struct ToolCx<'a> {
    pub core: &'a Core,
    pub user: &'a UserCtx,
    pub tz: &'a jiff::tz::TimeZone,
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Run with parsed JSON-object arguments. `Err` is a message shown to the model.
    fn call<'a>(&'a self, cx: &'a ToolCx<'a>, args: Value) -> BoxFuture<'a, Result<Value, String>>;
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn builtin() -> Self {
        let mut r = Self::default();
        r.register(Arc::new(GetCurrentTime));
        organizer::register(&mut r);
        r
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec()).collect()
    }

    /// Execute a model-requested call. Returns `(ok, content for the model)`.
    pub async fn run(&self, cx: &ToolCx<'_>, call: &ToolCall) -> (bool, String) {
        let Some(tool) = self.tools.iter().find(|t| t.spec().name == call.name) else {
            return (false, format!("error: unknown tool {:?}", call.name));
        };
        let args: Value = match call.arguments.trim() {
            "" => json!({}),
            raw => match serde_json::from_str(raw) {
                Ok(v @ Value::Object(_)) => v,
                Ok(_) => return (false, "error: arguments must be a JSON object".into()),
                Err(e) => return (false, format!("error: arguments are not valid JSON: {e}")),
            },
        };
        let res = tokio::time::timeout(TOOL_TIMEOUT, tool.call(cx, args)).await;
        let (ok, content) = match res {
            Ok(Ok(Value::String(s))) => (true, s),
            Ok(Ok(v)) => (true, v.to_string()),
            Ok(Err(e)) => (false, format!("error: {e}")),
            Err(_) => (
                false,
                format!("error: tool timed out after {}s", TOOL_TIMEOUT.as_secs()),
            ),
        };
        (ok, truncate_utf8(content, MAX_RESULT_BYTES))
    }
}

fn truncate_utf8(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n…(truncated)");
    }
    s
}

// ----------------------------------------------------------------- built-ins

struct GetCurrentTime;

impl Tool for GetCurrentTime {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "get_current_time".into(),
            description:
                "Get the current date and time, in the user's timezone or a given IANA timezone."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "timezone": {
                        "type": "string",
                        "description": "IANA timezone such as \"Asia/Tokyo\". Omit for the user's own timezone."
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn call<'a>(&'a self, cx: &'a ToolCx<'a>, args: Value) -> BoxFuture<'a, Result<Value, String>> {
        async move {
            let tz = match args.get("timezone").and_then(Value::as_str) {
                Some(name) => jiff::tz::TimeZone::get(name)
                    .map_err(|_| format!("unknown timezone {name:?}"))?,
                None => cx.tz.clone(),
            };
            let now = jiff::Timestamp::now().to_zoned_datetime(tz.clone());
            Ok(json!({
                "datetime": now.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
                "weekday": now.strftime("%A").to_string(),
                "timezone": tz.iana_name().unwrap_or("UTC"),
                "readable": now.strftime("%A, %B %-d, %Y, %-I:%M %p").to_string(),
            }))
        }
        .boxed()
    }
}
