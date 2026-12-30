//! Tools the agent can call: built-ins, the user's MCP servers' tools and
//! custom (HTTP / shell) tools, all behind the same [`Tool`] trait.
//!
//! A registry is built per user and per turn. Each tool has defaults for
//! whether it is on and whether the user must approve each call ("ask
//! first"); users override them in settings ([`ToolPref`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_providers::{ToolCall, ToolSpec};
use uuid::Uuid;

use crate::Core;
use crate::auth::UserCtx;
use crate::{Error, Result};

pub mod custom;
mod organizer;

/// Max size of a tool result handed back to the model.
const MAX_RESULT_BYTES: usize = 32 * 1024;
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// Everything a tool may use while running on behalf of a user.
pub struct ToolCx<'a> {
    pub core: &'a Core,
    pub user: &'a UserCtx,
    pub tz: &'a jiff::tz::TimeZone,
    /// The chat model accepts images (its provider is marked as vision-capable).
    pub vision: bool,
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Run with parsed JSON-object arguments. `Err` is a message shown to the model.
    fn call<'a>(&'a self, cx: &'a ToolCx<'a>, args: Value) -> BoxFuture<'a, Result<Value, String>>;

    /// A plain-language summary of what a call would do, for approval prompts
    /// (e.g. "Delete note \"Groceries\""). `None`: the prompt shows the arguments.
    fn describe<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        _args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
}

/// Where a tool comes from.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolSource {
    Builtin,
    Mcp { server_id: Uuid, server: String },
    Custom { id: Uuid, tool_kind: String },
}

/// A tool plus its defaults, ready to add to a registry.
pub struct ToolDef {
    pub tool: Arc<dyn Tool>,
    pub spec: ToolSpec,
    /// Short human label for settings and approval prompts.
    pub title: String,
    pub source: ToolSource,
    /// Ask the user before each call unless they turned that off.
    pub default_confirm: bool,
    /// Always ask; the user can't turn it off (shell tools).
    pub confirm_locked: bool,
}

impl ToolDef {
    pub fn new(tool: Arc<dyn Tool>, source: ToolSource, default_confirm: bool) -> Self {
        let spec = tool.spec();
        Self {
            title: title_from_name(&spec.name),
            spec,
            tool,
            source,
            default_confirm,
            confirm_locked: false,
        }
    }
}

/// "calendar_delete_event" → "Calendar delete event".
fn title_from_name(name: &str) -> String {
    let s = name.replace(['_', '-'], " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => s,
    }
}

/// Names the model APIs accept (OpenAI: `^[a-zA-Z0-9_-]{1,64}$`).
pub fn valid_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A user's override for one tool; `None` = the tool's default.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolPref {
    pub enabled: Option<bool>,
    pub confirm: Option<bool>,
}

/// What settings show for a tool.
#[derive(Debug, Clone, Serialize)]
pub struct ToolInfo {
    pub name: String,
    pub title: String,
    pub description: String,
    pub source: ToolSource,
    pub enabled: bool,
    pub confirm: bool,
    pub default_confirm: bool,
    pub confirm_locked: bool,
}

struct Entry {
    def: ToolDef,
    enabled: bool,
    confirm: bool,
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Entry>,
}

impl ToolRegistry {
    /// Built-in tools with their defaults (no user preferences applied).
    pub fn builtin() -> Self {
        let mut r = Self::default();
        r.add(ToolDef::new(
            Arc::new(GetCurrentTime),
            ToolSource::Builtin,
            false,
        ));
        r.add(ToolDef::new(
            Arc::new(MemorySearch),
            ToolSource::Builtin,
            false,
        ));
        r.add(ToolDef::new(
            Arc::new(crate::files::FileList),
            ToolSource::Builtin,
            false,
        ));
        r.add(ToolDef::new(
            Arc::new(crate::files::FileRead),
            ToolSource::Builtin,
            false,
        ));
        r.add(ToolDef::new(
            Arc::new(crate::vision::ViewImage),
            ToolSource::Builtin,
            false,
        ));
        organizer::register(&mut r);
        r
    }

    /// Add a tool. A name that is already taken is skipped (earlier sources
    /// win: built-ins, then server-wide, then personal).
    pub fn add(&mut self, def: ToolDef) -> bool {
        if self.tools.iter().any(|e| e.def.spec.name == def.spec.name) {
            tracing::warn!(tool = %def.spec.name, "duplicate tool name skipped");
            return false;
        }
        let confirm = def.default_confirm || def.confirm_locked;
        self.tools.push(Entry {
            def,
            enabled: true,
            confirm,
        });
        true
    }

    pub fn apply_prefs(&mut self, prefs: &HashMap<String, ToolPref>) {
        for e in &mut self.tools {
            let p = prefs.get(&e.def.spec.name).copied().unwrap_or_default();
            e.enabled = p.enabled.unwrap_or(true);
            e.confirm = e.def.confirm_locked || p.confirm.unwrap_or(e.def.default_confirm);
        }
    }

    fn get(&self, name: &str) -> Option<&Entry> {
        self.tools.iter().find(|e| e.def.spec.name == name)
    }

    /// Specs of the tools that are turned on (what the model sees).
    /// Enabled specs, each marked as built-in or not (for tool selection).
    pub fn specs_tagged(&self) -> Vec<(ToolSpec, bool)> {
        self.tools
            .iter()
            .filter(|e| e.enabled)
            .map(|e| (e.def.spec.clone(), e.def.source == ToolSource::Builtin))
            .collect()
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .filter(|e| e.enabled)
            .map(|e| e.def.spec.clone())
            .collect()
    }

    pub fn info(&self) -> Vec<ToolInfo> {
        self.tools
            .iter()
            .map(|e| ToolInfo {
                name: e.def.spec.name.clone(),
                title: e.def.title.clone(),
                description: e.def.spec.description.clone(),
                source: e.def.source.clone(),
                enabled: e.enabled,
                confirm: e.confirm,
                default_confirm: e.def.default_confirm,
                confirm_locked: e.def.confirm_locked,
            })
            .collect()
    }

    /// Must the user approve this call first?
    pub fn needs_confirm(&self, name: &str) -> bool {
        self.get(name).is_some_and(|e| e.enabled && e.confirm)
    }

    pub fn title(&self, name: &str) -> String {
        self.get(name)
            .map(|e| e.def.title.clone())
            .unwrap_or_else(|| title_from_name(name))
    }

    pub fn source(&self, name: &str) -> Option<&ToolSource> {
        self.get(name).map(|e| &e.def.source)
    }

    /// Summary of a call for its approval prompt (see [`Tool::describe`]).
    pub async fn describe(&self, cx: &ToolCx<'_>, call: &ToolCall) -> Option<String> {
        let e = self.get(&call.name)?;
        let args = parse_args(&call.arguments).ok()?;
        let tool = e.def.tool.clone();
        tokio::time::timeout(Duration::from_secs(5), tool.describe(cx, &args))
            .await
            .ok()
            .flatten()
    }

    /// Execute a model-requested call. Returns `(ok, content for the model)`.
    pub async fn run(&self, cx: &ToolCx<'_>, call: &ToolCall) -> (bool, String) {
        let tool = match self.get(&call.name) {
            Some(e) if e.enabled => e.def.tool.clone(),
            Some(_) => {
                return (
                    false,
                    format!("error: the tool {:?} is turned off", call.name),
                );
            }
            None => return (false, format!("error: unknown tool {:?}", call.name)),
        };
        let args = match parse_args(&call.arguments) {
            Ok(v) => v,
            Err(e) => return (false, e),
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

/// Arguments as a JSON object (`""` = no arguments).
pub(crate) fn parse_args(raw: &str) -> std::result::Result<Value, String> {
    match raw.trim() {
        "" => Ok(json!({})),
        raw => match serde_json::from_str(raw) {
            Ok(v @ Value::Object(_)) => Ok(v),
            Ok(_) => Err("error: arguments must be a JSON object".into()),
            Err(e) => Err(format!("error: arguments are not valid JSON: {e}")),
        },
    }
}

// ------------------------------------------------------------------ prefs

pub(crate) fn load_prefs(conn: &Connection, user: Uuid) -> Result<HashMap<String, ToolPref>> {
    let mut st =
        conn.prepare("SELECT tool, enabled, confirm FROM tool_prefs WHERE user_id = ?1")?;
    let rows = st.query_map([user.to_string()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            ToolPref {
                enabled: r.get(1)?,
                confirm: r.get(2)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn save_pref(conn: &Connection, user: Uuid, tool: &str, p: ToolPref) -> Result<()> {
    if p == ToolPref::default() {
        conn.execute(
            "DELETE FROM tool_prefs WHERE user_id = ?1 AND tool = ?2",
            params![user.to_string(), tool],
        )?;
    } else {
        conn.execute(
            "INSERT INTO tool_prefs (user_id, tool, enabled, confirm) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id, tool) DO UPDATE SET enabled = ?3, confirm = ?4",
            params![user.to_string(), tool, p.enabled, p.confirm],
        )?;
    }
    Ok(())
}

impl Core {
    /// Every tool this user can use, with their preferences applied. MCP
    /// servers that can't be reached are skipped (their status shows in settings).
    pub async fn tool_registry(&self, ctx: &UserCtx) -> Result<ToolRegistry> {
        let mut r = ToolRegistry::builtin();
        for def in self.workspace_tool_defs(ctx).await? {
            r.add(def);
        }
        for def in self.email_tool_defs(ctx).await? {
            r.add(def);
        }
        for def in custom::defs_for(self, ctx).await? {
            r.add(def);
        }
        for def in self.mcp_tool_defs(ctx).await? {
            r.add(def);
        }
        let uid = ctx.user_id();
        let prefs = self.db().read(move |c| load_prefs(c, uid)).await?;
        r.apply_prefs(&prefs);
        Ok(r)
    }

    pub async fn list_tools(&self, ctx: &UserCtx) -> Result<Vec<ToolInfo>> {
        Ok(self.tool_registry(ctx).await?.info())
    }

    /// Set (or with both fields `None`, reset) the user's preference for a tool.
    pub async fn set_tool_pref(
        &self,
        ctx: &UserCtx,
        tool: &str,
        pref: ToolPref,
    ) -> Result<ToolInfo> {
        if !valid_tool_name(tool) {
            return Err(Error::NotFound);
        }
        let uid = ctx.user_id();
        let name = tool.to_owned();
        self.db()
            .write(move |c| save_pref(c, uid, &name, pref))
            .await?;
        self.list_tools(ctx)
            .await?
            .into_iter()
            .find(|t| t.name == tool)
            .ok_or(Error::NotFound)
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

struct MemorySearch;

impl Tool for MemorySearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "memory_search".into(),
            description: "Search everything the user has stored: notes, calendar events, tasks and earlier \
                          conversations, by meaning and by keywords. Use it when the user refers to something \
                          they told you or wrote down before, or when their own information would help."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "What to look for, in natural language or keywords" },
                    "limit": { "type": "integer", "description": "Max results (default 6, max 20)" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        }
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let q = args.get("query").and_then(Value::as_str).ok_or("query is required")?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(6) as usize;
            let hits = cx.core.memory_search(cx.user, q, limit, None).await.map_err(|e| e.to_string())?;
            let tz = cx.tz.clone();
            Ok(json!({
                "results": hits.iter().map(|h| json!({
                    "type": h.kind,
                    "id": h.source_id,
                    "title": h.title,
                    "written": h.time.to_zoned_datetime(tz.clone()).strftime("%Y-%m-%d").to_string(),
                    "text": h.text,
                })).collect::<Vec<_>>(),
            }))
        }
        .boxed()
    }
}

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
