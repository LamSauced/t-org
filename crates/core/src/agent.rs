//! The agent loop: send the conversation to the model, run requested tools,
//! feed results back, repeat until the model answers without tool calls.
//!
//! A turn runs as a background task. Its events go to the caller through a
//! channel, but the turn keeps going (and keeps saving) if the caller goes away,
//! so a phone that drops its connection can reload the conversation later.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use serde::Serialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};
use torg_providers::{ChatEvent, ChatProvider, ChatRequest, Message, Role, Usage};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::chat::{
    ChatMessage, Conversation, DEFAULT_TITLE, NewMessage, clean_title, get_owned, insert_message,
    load_messages,
};
use crate::profiles::{ProviderProfile, fallback_shared, get_usable};
use crate::settings::{self, ChatSettings};
use crate::tools::{ToolCx, ToolPref, ToolRegistry, ToolSource, load_prefs, save_pref};
use crate::{Core, Error, Result};

/// Max model calls per turn (each tool round trip is one).
pub const MAX_STEPS: usize = 10;
/// Most recent messages sent to the model.
const HISTORY_LIMIT: usize = 200;
const MAX_INPUT_CHARS: usize = 100_000;
/// How long a tool call waits for the user's approval before giving up.
pub const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// A tool call waiting for the user to approve or deny it.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    pub call_id: String,
    pub name: String,
    pub title: String,
    /// The call's arguments as the model sent them (JSON text).
    pub arguments: String,
    /// What the call would do, in plain language (when the tool can say).
    pub summary: Option<String>,
    pub source: Option<ToolSource>,
    pub expires_at: jiff::Timestamp,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// A message was stored: the user's message, an assistant step, or a tool result.
    Message {
        message: ChatMessage,
    },
    Reasoning {
        text: String,
    },
    Text {
        text: String,
    },
    /// The model started requesting a tool (arguments follow in the stored message).
    ToolCallStarted {
        id: String,
        name: String,
    },
    /// A tool call is paused until the user approves or denies it.
    ApprovalRequired {
        #[serde(flatten)]
        request: ApprovalRequest,
    },
    /// The approval was answered, timed out or cancelled.
    ApprovalResolved {
        call_id: String,
        /// "approved", "denied", "timed_out" or "cancelled".
        outcome: &'static str,
    },
    /// Final event of a successful or cancelled turn.
    Done {
        usage: Usage,
        cancelled: bool,
    },
    /// Final event of a failed turn.
    Error {
        message: String,
    },
}

pub struct Turn {
    pub conversation: Conversation,
    pub events: mpsc::Receiver<AgentEvent>,
}

pub(crate) struct ActiveTurn {
    user_id: Uuid,
    cancel: watch::Sender<bool>,
    approvals: HashMap<String, PendingApproval>,
}

struct PendingApproval {
    request: ApprovalRequest,
    reply: oneshot::Sender<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Approved,
    Denied,
    TimedOut,
    Cancelled,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Approved => "approved",
            Decision::Denied => "denied",
            Decision::TimedOut => "timed_out",
            Decision::Cancelled => "cancelled",
        }
    }
}

pub(crate) type ActiveTurns = std::sync::Mutex<HashMap<Uuid, ActiveTurn>>;

/// Removes the conversation from the active-turn map when the task ends (or panics).
struct TurnGuard {
    core: Core,
    conversation_id: Uuid,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.core
            .turns()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.conversation_id);
    }
}

struct Resolved {
    conversation: Conversation,
    settings: ChatSettings,
    profile: ProviderProfile,
    model: String,
}

fn resolve(conn: &rusqlite::Connection, ctx: &UserCtx, conversation_id: Uuid) -> Result<Resolved> {
    let conversation = get_owned(conn, ctx.user_id(), conversation_id)?;
    let settings = settings::load(conn, ctx.user_id())?;
    let none_configured =
        || Error::invalid("no model configured: add a provider and choose a model in settings");
    let (profile, model) = if let Some(pid) = conversation.provider_id {
        (get_usable(conn, ctx, pid)?, conversation.model.clone())
    } else if let Some(pid) = settings.provider_id {
        let model = conversation
            .model
            .clone()
            .or_else(|| settings.model.clone());
        (get_usable(conn, ctx, pid)?, model)
    } else {
        (
            fallback_shared(conn)?.ok_or_else(none_configured)?,
            conversation.model.clone(),
        )
    };
    let model = model
        .or_else(|| profile.default_model.clone())
        .ok_or_else(|| {
            Error::invalid(format!("no model selected for provider {:?}", profile.name))
        })?;
    Ok(Resolved {
        conversation,
        settings,
        profile,
        model,
    })
}

fn system_prompt(ctx: &UserCtx, display_name: &str, s: &ChatSettings) -> String {
    let tz = s.tz();
    let now = jiff::Timestamp::now().to_zoned_datetime(tz.clone());
    let mut p = format!(
        "You are t-org, a personal organizer and assistant for {display_name} (username {}).\n\
         Current date and time: {} ({}).\n\
         Be concise and practical. Use the available tools when they help, and never invent tool results.\n\
         Some tools ask the user to approve each call. If the user declines one, don't retry it unless they ask; \
         say what you would have done instead.",
        ctx.username(),
        now.strftime("%A, %B %-d, %Y, %H:%M"),
        tz.iana_name().unwrap_or("UTC"),
    );
    if let Some(extra) = &s.system_prompt {
        p.push_str("\n\n");
        p.push_str(extra);
    }
    p
}

/// Convert stored messages into model input, repairing anything a crash or
/// cancellation could have left inconsistent (tool calls without results).
pub(crate) fn to_model_history(msgs: &[ChatMessage]) -> Vec<Message> {
    let start = msgs.len().saturating_sub(HISTORY_LIMIT);
    let window = &msgs[start..];
    // Never start mid-exchange.
    let first_user = window
        .iter()
        .position(|m| m.role == Role::User)
        .unwrap_or(window.len());
    let mut out = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let flush = |pending: &mut Vec<String>, out: &mut Vec<Message>| {
        for id in pending.drain(..) {
            out.push(Message::tool_result(
                id,
                "error: no result (the run was interrupted)",
            ));
        }
    };
    for m in &window[first_user..] {
        match m.role {
            Role::User => {
                flush(&mut pending, &mut out);
                out.push(Message::user(m.content.clone()));
            }
            Role::Assistant => {
                flush(&mut pending, &mut out);
                if m.content.is_empty() && m.tool_calls.is_empty() {
                    continue; // failed step with no output
                }
                pending = m.tool_calls.iter().map(|c| c.id.clone()).collect();
                out.push(Message::assistant(m.content.clone(), m.tool_calls.clone()));
            }
            Role::Tool => {
                let Some(id) = &m.tool_call_id else { continue };
                if let Some(pos) = pending.iter().position(|p| p == id) {
                    pending.remove(pos);
                    out.push(Message::tool_result(id.clone(), m.content.clone()));
                }
            }
            Role::System => {}
        }
    }
    flush(&mut pending, &mut out);
    out
}

async fn cancelled(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn add_usage(total: &mut Usage, u: &Usage) {
    total.prompt_tokens += u.prompt_tokens;
    total.completion_tokens += u.completion_tokens;
    if let Some(r) = u.reasoning_tokens {
        *total.reasoning_tokens.get_or_insert(0) += r;
    }
}

impl Core {
    pub(crate) fn turns(&self) -> &ActiveTurns {
        &self.inner.turns
    }

    /// Start answering `text` in a conversation. Fails fast (before any model
    /// call) if the conversation, provider or model can't be resolved, or if a
    /// reply is already being generated in this conversation.
    pub async fn start_turn(
        &self,
        ctx: &UserCtx,
        conversation_id: Uuid,
        text: String,
    ) -> Result<Turn> {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return Err(Error::invalid("message is empty"));
        }
        if text.chars().count() > MAX_INPUT_CHARS {
            return Err(Error::invalid("message is too long"));
        }
        let ctx2 = ctx.clone();
        let r = self
            .db()
            .read(move |c| resolve(c, &ctx2, conversation_id))
            .await?;
        let client = self.provider_client(&r.profile).await?;
        let display_name = self.me(ctx).await?.display_name;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut turns = self.turns().lock().unwrap_or_else(|e| e.into_inner());
            if turns.contains_key(&conversation_id) {
                return Err(Error::conflict(
                    "a reply is already being generated in this conversation",
                ));
            }
            turns.insert(
                conversation_id,
                ActiveTurn {
                    user_id: ctx.user_id(),
                    cancel: cancel_tx,
                    approvals: HashMap::new(),
                },
            );
        }
        let guard = TurnGuard {
            core: self.clone(),
            conversation_id,
        };

        let set_title = r.conversation.title == DEFAULT_TITLE;
        let title = clean_title(&text);
        let user_msg = self
            .db()
            .write(move |c| {
                let tx = c.transaction()?;
                let m = insert_message(&tx, conversation_id, NewMessage::text(Role::User, text))?;
                if set_title {
                    tx.execute(
                        "UPDATE conversations SET title = ?2 WHERE id = ?1",
                        rusqlite::params![conversation_id.to_string(), title],
                    )?;
                }
                tx.commit()?;
                Ok(m)
            })
            .await?;

        let (tx, rx) = mpsc::channel(256);
        let _ = tx.send(AgentEvent::Message { message: user_msg }).await;

        // Re-read: the title may have just been set from the first message.
        let conversation = {
            let uid = ctx.user_id();
            self.db()
                .read(move |c| get_owned(c, uid, conversation_id))
                .await?
        };

        let core = self.clone();
        let ctx = ctx.clone();
        let system = system_prompt(&ctx, &display_name, &r.settings);
        tokio::spawn(async move {
            let _guard = guard;
            let run = Run {
                core: &core,
                ctx: &ctx,
                conversation_id,
                client,
                profile: &r.profile,
                model: r.model,
                settings: &r.settings,
                system,
                events: tx,
                cancel: cancel_rx,
            };
            run.execute().await;
        });

        Ok(Turn {
            conversation,
            events: rx,
        })
    }

    /// Stop the reply being generated in a conversation (the caller's own only).
    pub fn cancel_turn(&self, ctx: &UserCtx, conversation_id: Uuid) -> Result<()> {
        let turns = self.turns().lock().unwrap_or_else(|e| e.into_inner());
        match turns.get(&conversation_id) {
            Some(t) if t.user_id == ctx.user_id() => {
                let _ = t.cancel.send(true);
                Ok(())
            }
            _ => Err(Error::NotFound),
        }
    }

    /// Cancel a turn regardless of owner (used when its conversation is deleted).
    pub(crate) fn abort_turn(&self, conversation_id: Uuid) {
        if let Some(t) = self
            .turns()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&conversation_id)
        {
            let _ = t.cancel.send(true);
        }
    }

    pub fn is_turn_active(&self, conversation_id: Uuid) -> bool {
        self.turns()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&conversation_id)
    }

    /// Tool calls in this conversation waiting for the user's approval.
    pub fn pending_approvals(&self, ctx: &UserCtx, conversation_id: Uuid) -> Vec<ApprovalRequest> {
        let turns = self.turns().lock().unwrap_or_else(|e| e.into_inner());
        match turns.get(&conversation_id) {
            Some(t) if t.user_id == ctx.user_id() => {
                t.approvals.values().map(|p| p.request.clone()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Approve or deny a paused tool call. With `remember`, an approval also
    /// stops asking for this tool in future (a denial never changes settings).
    pub async fn decide_tool_call(
        &self,
        ctx: &UserCtx,
        conversation_id: Uuid,
        call_id: &str,
        approve: bool,
        remember: bool,
    ) -> Result<()> {
        let pending = {
            let mut turns = self.turns().lock().unwrap_or_else(|e| e.into_inner());
            match turns.get_mut(&conversation_id) {
                Some(t) if t.user_id == ctx.user_id() => {
                    t.approvals.remove(call_id).ok_or(Error::NotFound)?
                }
                _ => return Err(Error::NotFound),
            }
        };
        if approve && remember && pending.request.source.is_some() {
            let uid = ctx.user_id();
            let tool = pending.request.name.clone();
            self.db()
                .write(move |c| {
                    let cur = load_prefs(c, uid)?.remove(&tool).unwrap_or_default();
                    save_pref(
                        c,
                        uid,
                        &tool,
                        ToolPref {
                            confirm: Some(false),
                            ..cur
                        },
                    )
                })
                .await?;
        }
        // The turn may have ended (cancelled / timed out) in the meantime.
        let _ = pending.reply.send(approve);
        Ok(())
    }
}

struct Run<'a> {
    core: &'a Core,
    ctx: &'a UserCtx,
    conversation_id: Uuid,
    client: Arc<dyn ChatProvider>,
    profile: &'a ProviderProfile,
    model: String,
    settings: &'a ChatSettings,
    system: String,
    events: mpsc::Sender<AgentEvent>,
    cancel: watch::Receiver<bool>,
}

enum StepEnd {
    Finished(torg_providers::Finished),
    Failed(String),
    Cancelled,
}

impl Run<'_> {
    async fn emit(&self, ev: AgentEvent) {
        // The listener may have disconnected; the turn continues regardless.
        let _ = self.events.send(ev).await;
    }

    async fn save(&self, m: NewMessage) -> Result<ChatMessage> {
        let cid = self.conversation_id;
        let msg = self
            .core
            .db()
            .write(move |c| insert_message(c, cid, m))
            .await?;
        self.emit(AgentEvent::Message {
            message: msg.clone(),
        })
        .await;
        Ok(msg)
    }

    async fn execute(mut self) {
        let result = self.steps().await;
        // New messages to index.
        self.core.memory_wake();
        match result {
            Ok((usage, cancelled)) => self.emit(AgentEvent::Done { usage, cancelled }).await,
            Err(e) => {
                tracing::warn!(conversation = %self.conversation_id, error = %e, "agent turn failed");
                self.emit(AgentEvent::Error {
                    message: e.to_string(),
                })
                .await;
            }
        }
    }

    async fn steps(&mut self) -> Result<(Usage, bool)> {
        let mut usage = Usage::default();
        let cid = self.conversation_id;
        let stored = self.core.db().read(move |c| load_messages(c, cid)).await?;
        let mut history = vec![Message::system(self.system.clone())];
        history.extend(to_model_history(&stored));
        if self.profile.vision {
            self.core.attach_recent_images(self.ctx, &mut history).await;
        }
        let tools = self.core.tool_registry(self.ctx).await?;
        let tz = self.settings.tz();

        // Memory: recall relevant items for the latest message, and with many
        // tools offer only the relevant ones. Both are skipped without an embedding model.
        let tagged = tools.specs_tagged();
        let query = stored
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let wants_vec = self.settings.recall || tagged.len() > crate::memory::search_tool_limit();
        let qv = if wants_vec && !query.trim().is_empty() {
            self.core.memory_query_vec(&query).await
        } else {
            None
        };
        let mut recalled: Vec<crate::memory::RecallRef> = Vec::new();
        if self.settings.recall
            && let Some(q) = &qv
        {
            match self.core.memory_recall(self.ctx, q, cid).await {
                Ok(hits) if !hits.is_empty() => {
                    history[0]
                        .content
                        .push_str(&crate::memory::recall_block(&hits, &tz));
                    recalled = hits
                        .iter()
                        .map(|h| crate::memory::RecallRef {
                            kind: h.kind.clone(),
                            id: h.source_id.clone(),
                            title: h.title.clone(),
                            similarity: h.similarity.unwrap_or_default(),
                        })
                        .collect();
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "memory recall failed"),
            }
        }
        let used: std::collections::HashSet<String> = stored
            .iter()
            .flat_map(|m| m.tool_calls.iter().map(|c| c.name.clone()))
            .collect();
        let specs = self.core.select_tools(tagged, qv.as_deref(), &used).await;

        for step in 0..MAX_STEPS {
            let req = ChatRequest {
                model: self.model.clone(),
                messages: history.clone(),
                tools: specs.clone(),
                reasoning_effort: self.settings.reasoning_effort.clone(),
                ..Default::default()
            };
            let (text, reasoning, end) = self.stream_step(req).await;

            let mut meta = json!({ "model": self.model, "provider": self.profile.name });
            if step == 0 && !recalled.is_empty() {
                meta["recalled"] = json!(recalled);
            }
            let (tool_calls, cancelled, error) = match &end {
                StepEnd::Finished(f) => {
                    meta["finish_reason"] = json!(f.finish_reason);
                    if let Some(u) = &f.usage {
                        meta["usage"] = json!(u);
                        add_usage(&mut usage, u);
                    }
                    (f.tool_calls.clone(), false, None)
                }
                StepEnd::Cancelled => {
                    meta["cancelled"] = json!(true);
                    (Vec::new(), true, None)
                }
                StepEnd::Failed(e) => {
                    meta["error"] = json!(e);
                    (Vec::new(), false, Some(e.clone()))
                }
            };
            self.save(NewMessage {
                role: Role::Assistant,
                content: text.clone(),
                reasoning: (!reasoning.is_empty()).then_some(reasoning),
                tool_calls: tool_calls.clone(),
                tool_call_id: None,
                tool_name: None,
                meta: Some(meta),
            })
            .await?;

            if let Some(e) = error {
                return Err(Error::upstream(e));
            }
            if cancelled {
                return Ok((usage, true));
            }
            if tool_calls.is_empty() {
                return Ok((usage, false));
            }

            history.push(Message::assistant(text, tool_calls.clone()));
            let cx = ToolCx {
                core: self.core,
                user: self.ctx,
                tz: &tz,
                vision: self.profile.vision,
            };
            // Images a view_image call showed: sent as a user message after the results
            // (tool results can only carry text).
            let mut viewed: Vec<(String, String)> = Vec::new();
            for call in &tool_calls {
                let mut approval = None;
                let (ok, content) = if *self.cancel.borrow() {
                    (false, "error: cancelled by the user".to_owned())
                } else if tools.needs_confirm(&call.name) {
                    let summary = tools.describe(&cx, call).await;
                    let d = self.ask(&tools, call, summary).await;
                    approval = Some(d.as_str());
                    match d {
                        Decision::Approved => tools.run(&cx, call).await,
                        Decision::Denied => (
                            false,
                            "error: the user declined to run this tool call".to_owned(),
                        ),
                        Decision::TimedOut => (
                            false,
                            "error: the user did not approve this tool call in time".to_owned(),
                        ),
                        Decision::Cancelled => (false, "error: cancelled by the user".to_owned()),
                    }
                } else {
                    tools.run(&cx, call).await
                };
                let mut meta = json!({ "ok": ok, "arguments": call.arguments, "title": tools.title(&call.name) });
                if let Some(a) = approval {
                    meta["approval"] = json!(a);
                }
                self.save(NewMessage {
                    role: Role::Tool,
                    content: content.clone(),
                    reasoning: None,
                    tool_calls: Vec::new(),
                    tool_call_id: Some(call.id.clone()),
                    tool_name: Some(call.name.clone()),
                    meta: Some(meta),
                })
                .await?;
                history.push(Message::tool_result(call.id.clone(), content));
                if ok && self.profile.vision && call.name == crate::vision::VIEW_IMAGE {
                    match self.core.viewed_image(self.ctx, &call.arguments).await {
                        Ok(v) => viewed.push(v),
                        Err(e) => tracing::warn!(error = %e, "viewed image couldn't be prepared"),
                    }
                }
            }
            if !viewed.is_empty() {
                let names: Vec<&str> = viewed.iter().map(|(n, _)| n.as_str()).collect();
                let mut m = Message::user(format!(
                    "[The image(s) you asked to view: {}]",
                    names.join(", ")
                ));
                m.images = viewed.into_iter().map(|(_, url)| url).collect();
                history.push(m);
            }
            if *self.cancel.borrow() {
                return Ok((usage, true));
            }
        }
        Err(Error::upstream(format!(
            "stopped after {MAX_STEPS} model calls without a final answer"
        )))
    }

    /// Pause until the user approves or denies `call` (or the turn is
    /// cancelled, or nobody answers within [`APPROVAL_TIMEOUT`]).
    async fn ask(
        &mut self,
        tools: &ToolRegistry,
        call: &torg_providers::ToolCall,
        summary: Option<String>,
    ) -> Decision {
        let (reply, answer) = oneshot::channel();
        let request = ApprovalRequest {
            call_id: call.id.clone(),
            name: call.name.clone(),
            title: tools.title(&call.name),
            arguments: call.arguments.clone(),
            summary,
            source: tools.source(&call.name).cloned(),
            expires_at: jiff::Timestamp::now()
                .checked_add(jiff::SignedDuration::try_from(APPROVAL_TIMEOUT).unwrap_or_default())
                .unwrap_or_else(|_| jiff::Timestamp::now()),
        };
        {
            let mut turns = self.core.turns().lock().unwrap_or_else(|e| e.into_inner());
            match turns.get_mut(&self.conversation_id) {
                Some(t) => {
                    t.approvals.insert(
                        call.id.clone(),
                        PendingApproval {
                            request: request.clone(),
                            reply,
                        },
                    );
                }
                None => return Decision::Cancelled,
            }
        }
        // Also to the user's other devices (push), in case they're not watching this chat.
        self.core.publish(
            self.ctx.user_id(),
            crate::reminders::ServerEvent::ApprovalRequired {
                conversation_id: self.conversation_id,
                call_id: request.call_id.clone(),
                title: request.title.clone(),
            },
        );
        self.emit(AgentEvent::ApprovalRequired { request }).await;
        let decision = tokio::select! {
            r = answer => match r {
                Ok(true) => Decision::Approved,
                Ok(false) => Decision::Denied,
                Err(_) => Decision::Cancelled,
            },
            _ = cancelled(&mut self.cancel) => Decision::Cancelled,
            _ = tokio::time::sleep(APPROVAL_TIMEOUT) => Decision::TimedOut,
        };
        if let Some(t) = self
            .core
            .turns()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.conversation_id)
        {
            t.approvals.remove(&call.id);
        }
        self.emit(AgentEvent::ApprovalResolved {
            call_id: call.id.clone(),
            outcome: decision.as_str(),
        })
        .await;
        decision
    }

    /// One model call: forward deltas, return accumulated text, reasoning and outcome.
    async fn stream_step(&mut self, req: ChatRequest) -> (String, String, StepEnd) {
        let mut text = String::new();
        let mut reasoning = String::new();
        let client = self.client.clone();
        let mut stream = tokio::select! {
            r = client.chat(req) => match r {
                Ok(s) => s,
                Err(e) => return (text, reasoning, StepEnd::Failed(e.to_string())),
            },
            _ = cancelled(&mut self.cancel) => return (text, reasoning, StepEnd::Cancelled),
        };
        loop {
            let next = tokio::select! {
                n = stream.next() => n,
                _ = cancelled(&mut self.cancel) => return (text, reasoning, StepEnd::Cancelled),
            };
            match next {
                Some(Ok(ChatEvent::Text(t))) => {
                    text.push_str(&t);
                    self.emit(AgentEvent::Text { text: t }).await;
                }
                Some(Ok(ChatEvent::Reasoning(t))) => {
                    reasoning.push_str(&t);
                    self.emit(AgentEvent::Reasoning { text: t }).await;
                }
                Some(Ok(ChatEvent::ToolCallStarted { id, name, .. })) => {
                    self.emit(AgentEvent::ToolCallStarted { id, name }).await;
                }
                Some(Ok(ChatEvent::Finished(f))) => return (text, reasoning, StepEnd::Finished(f)),
                Some(Err(e)) => return (text, reasoning, StepEnd::Failed(e.to_string())),
                None => {
                    return (
                        text,
                        reasoning,
                        StepEnd::Failed("model stream ended unexpectedly".into()),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use futures::FutureExt;
    use futures::future::BoxFuture;
    use torg_providers::{ChatStream, FinishReason, Finished, ModelInfo, ProviderError, ToolCall};

    use super::*;
    use crate::chat::NewConversation;
    use crate::profiles::{NewProvider, ProviderKind};
    use crate::testutil::{self, login};
    use crate::{AdminCtx, Role as UserRole};

    pub(crate) enum Script {
        Events(Vec<ChatEvent>),
        /// Never produces anything (for cancellation tests).
        Hang,
        Fail(&'static str),
    }

    /// Replays scripted responses and records every request.
    #[derive(Default)]
    pub(crate) struct Scripted {
        replies: Mutex<VecDeque<Script>>,
        pub(crate) requests: Mutex<Vec<ChatRequest>>,
    }

    impl Scripted {
        pub(crate) fn new(replies: Vec<Script>) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies.into()),
                requests: Default::default(),
            })
        }

        /// Queue another reply (when it depends on ids created after setup).
        pub(crate) fn push(&self, reply: Script) {
            self.replies.lock().unwrap().push_back(reply);
        }
    }

    impl ChatProvider for Scripted {
        fn chat(&self, req: ChatRequest) -> BoxFuture<'_, Result<ChatStream, ProviderError>> {
            self.requests.lock().unwrap().push(req);
            let next = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model call");
            async move {
                match next {
                    Script::Events(ev) => Ok(futures::stream::iter(ev.into_iter().map(Ok)).boxed()),
                    Script::Hang => Ok(futures::stream::pending().boxed()),
                    Script::Fail(m) => Err(ProviderError::Connect(m.into())),
                }
            }
            .boxed()
        }
        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
            async { Ok(vec![]) }.boxed()
        }
    }

    pub(crate) fn answer(text: &str) -> Script {
        Script::Events(vec![
            ChatEvent::Reasoning("thinking".into()),
            ChatEvent::Text(text.into()),
            ChatEvent::Finished(Finished {
                finish_reason: FinishReason::Stop,
                tool_calls: vec![],
                usage: Some(Usage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    reasoning_tokens: None,
                }),
            }),
        ])
    }

    pub(crate) fn call_named(name: &str, args: &str) -> Script {
        Script::Events(vec![ChatEvent::Finished(Finished {
            finish_reason: FinishReason::ToolCalls,
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: name.into(),
                arguments: args.into(),
            }],
            usage: None,
        })])
    }

    /// Read events until an approval request arrives.
    async fn until_approval(rx: &mut mpsc::Receiver<AgentEvent>) -> ApprovalRequest {
        while let Some(ev) = rx.recv().await {
            if let AgentEvent::ApprovalRequired { request } = ev {
                return request;
            }
        }
        panic!("turn ended without asking for approval");
    }

    async fn note(core: &Core, ctx: &UserCtx) -> Uuid {
        core.create_note(
            ctx,
            crate::notes::NoteInput {
                title: Some("Groceries".into()),
                body: Some("eggs".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn deleting_asks_first_and_runs_only_when_approved() {
        let (core, _, alice, cid) = setup(vec![]).await;
        let id = note(&core, &alice).await;
        let args = format!(r#"{{"note_id":"{id}"}}"#);
        core.set_provider(Scripted::new(vec![
            call_named("note_delete", &args),
            answer("Deleted."),
        ]));
        let mut turn = core
            .start_turn(&alice, cid, "delete it".into())
            .await
            .unwrap();
        let req = until_approval(&mut turn.events).await;
        assert_eq!(req.name, "note_delete");
        assert_eq!(req.arguments, args);
        // Visible to the owner after a reload, not to anyone else.
        assert_eq!(core.pending_approvals(&alice, cid).len(), 1);
        let bob = login(&core, "bob", UserRole::User).await;
        assert!(core.pending_approvals(&bob, cid).is_empty());
        assert!(matches!(
            core.decide_tool_call(&bob, cid, "c1", true, false).await,
            Err(Error::NotFound)
        ));
        // Not run yet.
        assert!(core.get_note(&alice, id).await.is_ok());

        core.decide_tool_call(&alice, cid, "c1", true, false)
            .await
            .unwrap();
        drain(turn).await;
        assert!(
            core.get_note(&alice, id).await.is_err(),
            "approved delete ran"
        );
        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        assert_eq!(msgs[2].meta.as_ref().unwrap()["approval"], "approved");
        assert!(core.pending_approvals(&alice, cid).is_empty());
    }

    #[tokio::test]
    async fn denied_calls_do_not_run_and_the_model_is_told() {
        let (core, p, alice, cid) = setup(vec![]).await;
        let id = note(&core, &alice).await;
        let p2 = Scripted::new(vec![
            call_named("note_delete", &format!(r#"{{"note_id":"{id}"}}"#)),
            answer("OK, I won't."),
        ]);
        drop(p);
        core.set_provider(p2.clone());
        let mut turn = core
            .start_turn(&alice, cid, "delete it".into())
            .await
            .unwrap();
        until_approval(&mut turn.events).await;
        core.decide_tool_call(&alice, cid, "c1", false, true)
            .await
            .unwrap();
        let events = drain(turn).await;
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::ApprovalResolved {
                outcome: "denied",
                ..
            }
        )));
        assert!(
            core.get_note(&alice, id).await.is_ok(),
            "denied delete must not run"
        );
        {
            let reqs = p2.requests.lock().unwrap();
            assert!(
                reqs[1]
                    .messages
                    .last()
                    .unwrap()
                    .content
                    .contains("declined")
            );
        }
        // A denial never changes settings.
        let tools = core.list_tools(&alice).await.unwrap();
        assert!(
            tools
                .iter()
                .find(|t| t.name == "note_delete")
                .unwrap()
                .confirm
        );
    }

    #[tokio::test]
    async fn cancelling_while_waiting_ends_the_turn() {
        let (core, _, alice, cid) = setup(vec![]).await;
        core.set_provider(Scripted::new(vec![call_named(
            "note_delete",
            r#"{"id":"x"}"#,
        )]));
        let mut turn = core.start_turn(&alice, cid, "delete".into()).await.unwrap();
        until_approval(&mut turn.events).await;
        core.cancel_turn(&alice, cid).unwrap();
        let events = drain(turn).await;
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    cancelled: true,
                    ..
                })
            ),
            "{events:?}"
        );
        assert!(!core.is_turn_active(cid));
    }

    #[tokio::test]
    async fn always_allow_and_turning_tools_off() {
        let (core, _, alice, cid) = setup(vec![]).await;
        let id = note(&core, &alice).await;
        core.set_provider(Scripted::new(vec![
            call_named("note_delete", &format!(r#"{{"note_id":"{id}"}}"#)),
            answer("Done."),
        ]));
        let mut turn = core.start_turn(&alice, cid, "delete".into()).await.unwrap();
        until_approval(&mut turn.events).await;
        core.decide_tool_call(&alice, cid, "c1", true, true)
            .await
            .unwrap();
        drain(turn).await;
        let tools = core.list_tools(&alice).await.unwrap();
        let t = tools.iter().find(|t| t.name == "note_delete").unwrap();
        assert!(!t.confirm && t.enabled && t.default_confirm);

        // Turned off: hidden from the model and refused if called anyway.
        core.set_tool_pref(
            &alice,
            "get_current_time",
            ToolPref {
                enabled: Some(false),
                confirm: None,
            },
        )
        .await
        .unwrap();
        let p = Scripted::new(vec![call_tool("{}"), answer("ok")]);
        core.set_provider(p.clone());
        drain(core.start_turn(&alice, cid, "time?".into()).await.unwrap()).await;
        assert!(
            !p.requests.lock().unwrap()[0]
                .tools
                .iter()
                .any(|t| t.name == "get_current_time")
        );
        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        assert!(msgs.iter().rev().any(|m| m.content.contains("turned off")));
        // Other users are unaffected.
        let bob = login(&core, "bob", UserRole::User).await;
        assert!(
            core.list_tools(&bob)
                .await
                .unwrap()
                .iter()
                .all(|t| t.enabled)
        );
    }

    fn call_tool(args: &str) -> Script {
        Script::Events(vec![
            ChatEvent::ToolCallStarted {
                index: 0,
                id: "c1".into(),
                name: "get_current_time".into(),
            },
            ChatEvent::Finished(Finished {
                finish_reason: FinishReason::ToolCalls,
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "get_current_time".into(),
                    arguments: args.into(),
                }],
                usage: None,
            }),
        ])
    }

    /// Admin-configured shared provider with a default model + one user + a conversation.
    pub(crate) async fn setup(
        script: Vec<Script>,
    ) -> (testutil::TestCore, Arc<Scripted>, UserCtx, Uuid) {
        setup_with(script, false).await
    }

    /// [`setup`], with the provider marked as vision-capable or not.
    pub(crate) async fn setup_with(
        script: Vec<Script>,
        vision: bool,
    ) -> (testutil::TestCore, Arc<Scripted>, UserCtx, Uuid) {
        let core = testutil::core().await;
        let p = Scripted::new(script);
        core.set_provider(p.clone());
        core.create_shared_provider(
            &AdminCtx::local_operator(),
            NewProvider {
                name: "Basalt".into(),
                kind: ProviderKind::OpenaiCompat,
                base_url: "http://localhost:8080".into(),
                api_key: None,
                default_model: Some("amuse-glummer".into()),
                vision,
                shared: true,
            },
        )
        .await
        .unwrap();
        let alice = login(&core, "alice", UserRole::User).await;
        let conv = core
            .create_conversation(&alice, NewConversation::default())
            .await
            .unwrap();
        (core, p, alice, conv.id)
    }

    async fn drain(turn: Turn) -> Vec<AgentEvent> {
        let mut rx = turn.events;
        let mut out = Vec::new();
        while let Some(ev) = rx.recv().await {
            out.push(ev);
        }
        out
    }

    #[tokio::test]
    async fn simple_answer_is_streamed_and_stored() {
        let (core, p, alice, cid) = setup(vec![answer("Hello Alice!")]).await;
        let turn = core
            .start_turn(&alice, cid, "Hi there\nsecond line".into())
            .await
            .unwrap();
        assert_eq!(turn.conversation.title, "Hi there");
        let events = drain(turn).await;

        assert!(
            matches!(&events[0], AgentEvent::Message { message } if message.role == Role::User)
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::Text { text } if text == "Hello Alice!"))
        );
        assert!(
            matches!(events.last(), Some(AgentEvent::Done { cancelled: false, usage }) if usage.prompt_tokens == 10)
        );

        let req = p.requests.lock().unwrap()[0].clone();
        assert_eq!(req.model, "amuse-glummer");
        assert_eq!(req.messages[0].role, Role::System);
        assert!(req.messages[0].content.contains("alice"));
        assert_eq!(req.tools[0].name, "get_current_time");

        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].content, "Hello Alice!");
        assert_eq!(msgs[1].reasoning.as_deref(), Some("thinking"));
        assert_eq!(msgs[1].meta.as_ref().unwrap()["model"], "amuse-glummer");
        assert!(!core.is_turn_active(cid));
    }

    #[tokio::test]
    async fn tool_calls_run_and_feed_back() {
        let (core, p, alice, cid) = setup(vec![
            call_tool(r#"{"timezone":"Asia/Tokyo"}"#),
            answer("It's evening in Tokyo."),
        ])
        .await;
        let events = drain(
            core.start_turn(&alice, cid, "time in Tokyo?".into())
                .await
                .unwrap(),
        )
        .await;
        assert!(
            matches!(events.last(), Some(AgentEvent::Done { .. })),
            "{events:?}"
        );

        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        let roles: Vec<_> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant]
        );
        assert_eq!(msgs[1].tool_calls[0].name, "get_current_time");
        assert_eq!(msgs[2].tool_call_id.as_deref(), Some("c1"));
        assert!(
            msgs[2].content.contains("Asia/Tokyo"),
            "{}",
            msgs[2].content
        );
        assert_eq!(msgs[2].meta.as_ref().unwrap()["ok"], true);

        // Second model call saw the tool result.
        let reqs = p.requests.lock().unwrap();
        let last = reqs[1].messages.last().unwrap();
        assert_eq!(last.role, Role::Tool);
        assert_eq!(last.tool_call_id.as_deref(), Some("c1"));
    }

    #[tokio::test]
    async fn bad_tool_arguments_are_reported_to_the_model() {
        let (core, _, alice, cid) = setup(vec![call_tool("{not json"), answer("Sorry.")]).await;
        drain(core.start_turn(&alice, cid, "time?".into()).await.unwrap()).await;
        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        assert_eq!(msgs[2].meta.as_ref().unwrap()["ok"], false);
        assert!(
            msgs[2]
                .content
                .starts_with("error: arguments are not valid JSON")
        );
    }

    #[tokio::test]
    async fn provider_errors_end_the_turn_with_an_error_event() {
        let (core, _, alice, cid) = setup(vec![Script::Fail("connection refused")]).await;
        let events = drain(core.start_turn(&alice, cid, "hi".into()).await.unwrap()).await;
        assert!(
            matches!(events.last(), Some(AgentEvent::Error { message }) if message.contains("connection refused"))
        );
        // The failed step is stored but skipped when building the next request.
        let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
        assert!(msgs[1].meta.as_ref().unwrap()["error"].is_string());
        assert_eq!(to_model_history(&msgs).len(), 1);
    }

    #[tokio::test]
    async fn one_turn_at_a_time_and_cancellation() {
        let (core, _, alice, cid) = setup(vec![Script::Hang]).await;
        let turn = core.start_turn(&alice, cid, "hi".into()).await.unwrap();
        assert!(matches!(
            core.start_turn(&alice, cid, "again".into()).await,
            Err(Error::Conflict(_))
        ));

        let bob = login(&core, "bob", UserRole::User).await;
        assert!(matches!(core.cancel_turn(&bob, cid), Err(Error::NotFound)));

        core.cancel_turn(&alice, cid).unwrap();
        let events = drain(turn).await;
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Done {
                    cancelled: true,
                    ..
                })
            ),
            "{events:?}"
        );
        assert!(!core.is_turn_active(cid));
    }

    #[tokio::test]
    async fn other_users_cannot_chat_in_or_read_a_conversation() {
        let (core, _, _alice, cid) = setup(vec![]).await;
        let bob = login(&core, "bob", UserRole::User).await;
        assert!(matches!(
            core.start_turn(&bob, cid, "hi".into()).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.get_conversation(&bob, cid).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            core.delete_conversation(&bob, cid).await,
            Err(Error::NotFound)
        ));
        assert!(core.list_conversations(&bob).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_provider_configured_fails_fast() {
        let core = testutil::core().await;
        let alice = login(&core, "alice", UserRole::User).await;
        let conv = core
            .create_conversation(&alice, NewConversation::default())
            .await
            .unwrap();
        let err = core
            .start_turn(&alice, conv.id, "hi".into())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Error::Invalid(m) if m.contains("no model configured")));
    }

    #[test]
    fn history_repairs_interrupted_tool_calls() {
        let msg = |role, content: &str, calls: Vec<ToolCall>, call_id: Option<&str>| ChatMessage {
            id: Uuid::now_v7(),
            role,
            content: content.into(),
            reasoning: None,
            tool_calls: calls,
            tool_call_id: call_id.map(Into::into),
            tool_name: None,
            meta: None,
            created_at: jiff::Timestamp::now(),
        };
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "t".into(),
            arguments: "{}".into(),
        };
        let stored = vec![
            msg(Role::Tool, "orphan", vec![], Some("zz")),
            msg(Role::User, "q1", vec![], None),
            msg(Role::Assistant, "", vec![call("a"), call("b")], None),
            msg(Role::Tool, "ra", vec![], Some("a")),
            // "b" never got a result (crash)
            msg(Role::User, "q2", vec![], None),
        ];
        let h = to_model_history(&stored);
        let summary: Vec<_> = h.iter().map(|m| (m.role, m.tool_call_id.clone())).collect();
        assert_eq!(
            summary,
            vec![
                (Role::User, None),
                (Role::Assistant, None),
                (Role::Tool, Some("a".into())),
                (Role::Tool, Some("b".into())),
                (Role::User, None),
            ]
        );
        assert!(h[3].content.contains("interrupted"));
    }
}
