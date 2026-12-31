//! Outbound HTTPS long-polling loop connecting Telegram chats to t-org's agent,
//! tool approvals, and reminders.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::agent::AgentEvent;
use crate::auth::UserCtx;
use crate::chat::NewConversation;
use crate::reminders::ServerEvent;
use crate::{Core, Error};

const MAX_MESSAGE_CHARS: usize = 4000;
const LINK_RATE_LIMIT: usize = 5;
const LINK_RATE_WINDOW: Duration = Duration::from_secs(60);

struct PendingApproval {
    user_id: Uuid,
    chat_id: i64,
    conversation_id: Uuid,
    call_id: String,
    message_id: i64,
    base_text: String,
}

type ApprovalMap = Arc<Mutex<HashMap<String, PendingApproval>>>;
type LinkRateMap = HashMap<i64, VecDeque<Instant>>;

/// Abort the wrapped task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Remove the bot token from any URL/error string before logging or displaying it.
pub(crate) fn redact_token(msg: &str, token: &str) -> String {
    if token.is_empty() {
        return msg.to_owned();
    }
    msg.replace(token, "<redacted>")
}

/// Split a long message into chunks of at most `max_chars` Unicode characters,
/// preferring newline or space boundaries when practical.
pub(crate) fn split_telegram_message(text: &str, max_chars: usize) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if max_chars == 0 || text.chars().count() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.chars().count() <= max_chars {
            chunks.push(rest.trim_end().to_owned());
            break;
        }
        let hard_byte = rest
            .char_indices()
            .nth(max_chars)
            .map_or(rest.len(), |(i, _)| i);
        let window = &rest[..hard_byte];
        let min_break = hard_byte / 2;
        let split_byte = window
            .rfind('\n')
            .filter(|&i| i >= min_break)
            .or_else(|| window.rfind(' ').filter(|&i| i >= min_break))
            .unwrap_or(hard_byte);
        let part = rest[..split_byte].trim_end();
        if !part.is_empty() {
            chunks.push(part.to_owned());
        }
        rest = rest[split_byte..].trim_start_matches(['\n', ' ']);
    }
    if chunks.is_empty() {
        vec![text.to_owned()]
    } else {
        chunks
    }
}

fn new_callback_token() -> String {
    let mut b = [0u8; 8];
    rand::fill(&mut b);
    let mut s = String::with_capacity(16);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

fn truncate_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_owned();
    }
    let end = s.char_indices().nth(max).map_or(s.len(), |(i, _)| i);
    format!("{}…", &s[..end])
}

fn parse_command(text: &str) -> Option<(String, &str)> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (head, rest) = match trimmed.find(char::is_whitespace) {
        Some(i) => (&trimmed[..i], trimmed[i..].trim()),
        None => (trimmed, ""),
    };
    let cmd = head
        .strip_prefix('/')?
        .split('@')
        .next()?
        .to_ascii_lowercase();
    if cmd.is_empty() {
        return None;
    }
    Some((cmd, rest))
}

fn link_allowed(rates: &mut LinkRateMap, chat_id: i64) -> bool {
    let now = Instant::now();
    if rates.len() > 256 {
        rates.retain(|_, q| {
            while q
                .front()
                .is_some_and(|t| now.duration_since(*t) > LINK_RATE_WINDOW)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
    }
    let q = rates.entry(chat_id).or_default();
    while q
        .front()
        .is_some_and(|t| now.duration_since(*t) > LINK_RATE_WINDOW)
    {
        q.pop_front();
    }
    if q.len() >= LINK_RATE_LIMIT {
        return false;
    }
    q.push_back(now);
    true
}

// ------------------------------------------------------------------ Telegram API client

#[derive(Clone)]
struct TgClient {
    http: reqwest::Client,
    api_base: String,
    token: String,
}

#[derive(Debug, Deserialize)]
struct TgResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BotUser {
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SentMessage {
    message_id: i64,
}

#[derive(Debug, Deserialize)]
struct Update {
    update_id: i64,
    message: Option<TgMessage>,
    callback_query: Option<TgCallbackQuery>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    chat: TgChat,
    from: Option<TgUser>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    username: Option<String>,
    first_name: Option<String>,
    last_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgUser {
    username: Option<String>,
    first_name: Option<String>,
    last_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgCallbackQuery {
    id: String,
    message: Option<TgMessage>,
    data: Option<String>,
}

fn user_label(msg: &TgMessage) -> (Option<String>, String) {
    let (username, first, last) = match &msg.from {
        Some(u) => (&u.username, &u.first_name, &u.last_name),
        None => (
            &msg.chat.username,
            &msg.chat.first_name,
            &msg.chat.last_name,
        ),
    };
    let mut name = String::new();
    if let Some(f) = first {
        name.push_str(f.trim());
    }
    if let Some(l) = last {
        if !name.is_empty() && !l.trim().is_empty() {
            name.push(' ');
        }
        name.push_str(l.trim());
    }
    if name.is_empty() {
        name = username
            .as_deref()
            .map(|u| format!("@{u}"))
            .unwrap_or_else(|| "Telegram".to_owned());
    }
    (username.clone(), name)
}

impl TgClient {
    fn new(api_base: &str, token: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(35))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            api_base: api_base.trim_end_matches('/').to_owned(),
            token,
        }
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        body: Option<Value>,
    ) -> std::result::Result<T, String> {
        let req = match body {
            Some(b) => self.http.post(self.url(method)).json(&b),
            None => self.http.get(self.url(method)),
        };
        let resp = req
            .send()
            .await
            .map_err(|e| redact_token(&e.to_string(), &self.token))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| redact_token(&e.to_string(), &self.token))?;
        let parsed: TgResponse<T> = serde_json::from_str(&text)
            .map_err(|e| format!("bad Telegram API reply ({status}): {e}"))?;
        if parsed.ok
            && let Some(result) = parsed.result
        {
            Ok(result)
        } else {
            let desc = parsed
                .description
                .unwrap_or_else(|| format!("HTTP {status}"));
            Err(redact_token(&desc, &self.token))
        }
    }

    async fn get_me(&self) -> std::result::Result<BotUser, String> {
        self.call("getMe", None).await
    }

    async fn set_my_commands(&self) {
        let body = json!({
            "commands": [
                { "command": "new", "description": "Start a new conversation" },
                { "command": "cancel", "description": "Stop the current reply" },
                { "command": "status", "description": "Show active chat and reminder status" },
                { "command": "help", "description": "Show available commands" },
            ]
        });
        let _: std::result::Result<Value, String> = self.call("setMyCommands", Some(body)).await;
    }

    async fn get_updates(
        &self,
        offset: i64,
        timeout_secs: u64,
    ) -> std::result::Result<Vec<Update>, String> {
        self.call(
            "getUpdates",
            Some(json!({
                "offset": offset,
                "timeout": timeout_secs,
                "allowed_updates": ["message", "callback_query"],
            })),
        )
        .await
    }

    async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        reply_markup: Option<Value>,
    ) -> std::result::Result<i64, String> {
        let mut body = json!({
            "chat_id": chat_id,
            "text": text,
        });
        if let Some(m) = reply_markup {
            body["reply_markup"] = m;
        }
        let sent: SentMessage = self.call("sendMessage", Some(body)).await?;
        Ok(sent.message_id)
    }

    async fn send_chunked(&self, chat_id: i64, text: &str) {
        for chunk in split_telegram_message(text, MAX_MESSAGE_CHARS) {
            if let Err(e) = self.send_message(chat_id, &chunk, None).await {
                tracing::warn!(error = %e, chat_id, "failed to send Telegram message");
                break;
            }
        }
    }

    async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        clear_markup: bool,
    ) {
        let mut body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": truncate_chars(text, MAX_MESSAGE_CHARS),
        });
        if clear_markup {
            body["reply_markup"] = json!({ "inline_keyboard": [] });
        }
        let _: std::result::Result<Value, String> = self.call("editMessageText", Some(body)).await;
    }

    async fn answer_callback_query(&self, id: &str, text: &str) {
        let _: std::result::Result<Value, String> = self
            .call(
                "answerCallbackQuery",
                Some(json!({ "callback_query_id": id, "text": text })),
            )
            .await;
    }

    async fn send_chat_action(&self, chat_id: i64, action: &str) {
        let _: std::result::Result<Value, String> = self
            .call(
                "sendChatAction",
                Some(json!({ "chat_id": chat_id, "action": action })),
            )
            .await;
    }
}

// ------------------------------------------------------------------ bridge loop

const HELP_TEXT: &str = "\
Commands:
/new [title] — Start a new conversation
/cancel — Stop the current reply
/status — Show active conversation & reminder status
/help — Show this message";

const UNLINKED_TEXT: &str = "\
This Telegram chat isn't linked to a t-org account yet.
In t-org, open Settings → Devices → Telegram and tap \"Link Telegram\", then tap the link or send /link <code> here.";

impl Core {
    /// Run the Telegram bot bridge for as long as the server runs, following settings changes.
    pub async fn run_telegram_bridge(self) {
        self.run_telegram_bridge_at(super::DEFAULT_API_BASE.to_owned())
            .await;
    }

    pub(crate) async fn run_telegram_bridge_at(self, api_base: String) {
        let mut changes = self.telegram_changes();
        loop {
            match self.telegram_bot_token().await {
                Ok(Some(token)) => {
                    let tg = TgClient::new(&api_base, token);
                    let is_local = api_base.contains("127.0.0.1") || api_base.contains("localhost");
                    self.run_telegram_enabled(&tg, &mut changes, is_local).await;
                }
                Ok(None) => {
                    self.update_telegram_status(|s| {
                        s.connected = false;
                        s.last_error = None;
                    });
                    if changes.changed().await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reading Telegram settings failed");
                    self.update_telegram_status(|s| {
                        s.connected = false;
                        s.last_error = Some(e.to_string());
                    });
                    tokio::select! {
                        r = changes.changed() => if r.is_err() { return; },
                        _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                    }
                }
            }
        }
    }

    async fn run_telegram_enabled(
        &self,
        tg: &TgClient,
        changes: &mut watch::Receiver<u64>,
        is_local: bool,
    ) {
        let me = match tg.get_me().await {
            Ok(me) => me,
            Err(e) => {
                tracing::warn!(error = %e, "Telegram getMe failed");
                self.update_telegram_status(|s| {
                    s.connected = false;
                    s.last_error = Some(e);
                });
                let wait = if is_local {
                    Duration::from_millis(200)
                } else {
                    Duration::from_secs(10)
                };
                tokio::select! {
                    r = changes.changed() => { let _ = r; },
                    _ = tokio::time::sleep(wait) => {}
                }
                return;
            }
        };
        let bot_username = me.username;
        let _ = self.telegram_set_bot_username(bot_username.clone()).await;
        self.update_telegram_status(|s| {
            s.connected = true;
            s.bot_username = bot_username.clone();
            s.last_error = None;
        });
        tracing::info!(bot = ?bot_username, "Telegram bridge connected");
        tg.set_my_commands().await;

        let _reminders = AbortOnDrop(tokio::spawn(run_reminder_forwarder(
            self.clone(),
            tg.clone(),
        )));

        let approvals: ApprovalMap = Arc::default();
        let mut link_rates = LinkRateMap::new();
        let mut offset: i64 = 0;
        let poll_timeout = if is_local { 1 } else { 25 };

        loop {
            let updates = tokio::select! {
                r = changes.changed() => {
                    let _ = r;
                    return;
                }
                u = tg.get_updates(offset, poll_timeout) => u,
            };
            match updates {
                Ok(list) => {
                    self.update_telegram_status(|s| {
                        s.connected = true;
                        s.last_error = None;
                    });
                    for u in list {
                        offset = offset.max(u.update_id + 1);
                        if let Some(msg) = u.message {
                            self.handle_tg_message(tg, &approvals, &mut link_rates, msg)
                                .await;
                        } else if let Some(cb) = u.callback_query {
                            self.handle_tg_callback(tg, &approvals, cb).await;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Telegram getUpdates failed");
                    self.update_telegram_status(|s| {
                        s.connected = false;
                        s.last_error = Some(e);
                    });
                    let wait = if is_local {
                        Duration::from_millis(200)
                    } else {
                        Duration::from_secs(5)
                    };
                    tokio::select! {
                        r = changes.changed() => { let _ = r; return; },
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }

    async fn handle_tg_message(
        &self,
        tg: &TgClient,
        approvals: &ApprovalMap,
        link_rates: &mut LinkRateMap,
        msg: TgMessage,
    ) {
        if msg.chat.kind != "private" {
            return;
        }
        let chat_id = msg.chat.id;
        let Some(text) = msg.text.as_deref() else {
            tg.send_chunked(chat_id, "Only text messages are supported right now.")
                .await;
            return;
        };
        let (username, label) = user_label(&msg);

        if let Some((cmd, args)) = parse_command(text) {
            if matches!(cmd.as_str(), "link" | "start") && !args.is_empty() {
                if !link_allowed(link_rates, chat_id) {
                    tg.send_chunked(
                        chat_id,
                        "Too many link attempts; please wait a minute and try again.",
                    )
                    .await;
                    return;
                }
                match self
                    .telegram_redeem_link_code(args, chat_id, username.as_deref(), &label)
                    .await
                {
                    Ok(display_name) => {
                        tg.send_chunked(
                            chat_id,
                            &format!(
                                "Linked to {display_name}'s t-org account! Send any message to chat.\n\n{HELP_TEXT}"
                            ),
                        )
                        .await;
                    }
                    Err(e) => {
                        tg.send_chunked(chat_id, &format!("Couldn't link: {e}"))
                            .await;
                    }
                }
                return;
            }
            if cmd == "start" {
                let linked = self.telegram_resolve_chat(chat_id).await.ok().flatten();
                let reply = if linked.is_some() {
                    format!("Already linked to t-org. Send any message to chat.\n\n{HELP_TEXT}")
                } else {
                    UNLINKED_TEXT.to_owned()
                };
                tg.send_chunked(chat_id, &reply).await;
                return;
            }
            if cmd == "help" {
                let linked = self.telegram_resolve_chat(chat_id).await.ok().flatten();
                let reply = if linked.is_some() {
                    HELP_TEXT.to_owned()
                } else {
                    UNLINKED_TEXT.to_owned()
                };
                tg.send_chunked(chat_id, &reply).await;
                return;
            }
        }

        let Some((ctx, active_conv, notify_reminders)) =
            self.telegram_resolve_chat(chat_id).await.ok().flatten()
        else {
            tg.send_chunked(chat_id, UNLINKED_TEXT).await;
            return;
        };

        if let Some((cmd, args)) = parse_command(text) {
            match cmd.as_str() {
                "new" => {
                    let title = Some(args.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    match self
                        .create_conversation(
                            &ctx,
                            NewConversation {
                                title,
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        Ok(conv) => {
                            let _ = self
                                .telegram_set_active_conversation(ctx.user_id(), Some(conv.id))
                                .await;
                            tg.send_chunked(
                                chat_id,
                                &format!("Started a new conversation: {}", conv.title),
                            )
                            .await;
                        }
                        Err(e) => {
                            tg.send_chunked(chat_id, &format!("Couldn't start a new chat: {e}"))
                                .await;
                        }
                    }
                    return;
                }
                "cancel" => {
                    let msg = match active_conv {
                        Some(id) if self.cancel_turn(&ctx, id).is_ok() => "Cancelling…",
                        _ => "Nothing is running right now.",
                    };
                    tg.send_chunked(chat_id, msg).await;
                    return;
                }
                "status" => {
                    let (conv_line, running) = match active_conv {
                        Some(id) => {
                            let title = self
                                .get_conversation(&ctx, id)
                                .await
                                .map(|(c, _)| c.title)
                                .unwrap_or_else(|_| "(deleted)".into());
                            (title, self.is_turn_active(id))
                        }
                        None => ("(none yet — send a message to start)".into(), false),
                    };
                    let rem = if notify_reminders { "on" } else { "off" };
                    let state = if running { "running" } else { "idle" };
                    tg.send_chunked(
                        chat_id,
                        &format!("Active chat: {conv_line}\nStatus: {state}\nReminders: {rem}"),
                    )
                    .await;
                    return;
                }
                "link" => {
                    tg.send_chunked(chat_id, "Usage: /link <code>").await;
                    return;
                }
                _ => {
                    tg.send_chunked(chat_id, &format!("Unknown command /{cmd}.\n\n{HELP_TEXT}"))
                        .await;
                    return;
                }
            }
        }

        // Regular chat message: run on a separate task so polling stays responsive
        // for /cancel and approval button taps.
        let core = self.clone();
        let tg = tg.clone();
        let approvals = approvals.clone();
        let prompt = text.to_owned();
        tokio::spawn(async move {
            run_chat_turn(core, tg, approvals, ctx, chat_id, active_conv, prompt).await;
        });
    }

    async fn handle_tg_callback(
        &self,
        tg: &TgClient,
        approvals: &ApprovalMap,
        cb: TgCallbackQuery,
    ) {
        let Some(data) = cb.data.as_deref() else {
            return;
        };
        let (approve, remember, tok) = if let Some(t) = data.strip_prefix("a:") {
            (true, false, t)
        } else if let Some(t) = data.strip_prefix("r:") {
            (true, true, t)
        } else if let Some(t) = data.strip_prefix("d:") {
            (false, false, t)
        } else {
            tg.answer_callback_query(&cb.id, "Unknown action").await;
            return;
        };
        let Some((chat_id, entry)) = ({
            let map = approvals.lock().unwrap_or_else(|e| e.into_inner());
            map.get(tok).map(|p| {
                (
                    cb.message.as_ref().map(|m| m.chat.id).unwrap_or(0),
                    (p.user_id, p.chat_id, p.conversation_id, p.call_id.clone()),
                )
            })
        }) else {
            tg.answer_callback_query(&cb.id, "This approval has already been handled.")
                .await;
            return;
        };
        let (user_id, expected_chat, conv_id, call_id) = entry;
        if chat_id != expected_chat {
            tg.answer_callback_query(&cb.id, "Not allowed").await;
            return;
        }
        let Some((ctx, _, _)) = self.telegram_resolve_chat(chat_id).await.ok().flatten() else {
            tg.answer_callback_query(&cb.id, "Account not linked").await;
            return;
        };
        if ctx.user_id() != user_id {
            tg.answer_callback_query(&cb.id, "Not allowed").await;
            return;
        }
        match self
            .decide_tool_call(&ctx, conv_id, &call_id, approve, remember)
            .await
        {
            Ok(()) => {
                let note = if approve {
                    if remember {
                        "Approved (always)"
                    } else {
                        "Approved"
                    }
                } else {
                    "Denied"
                };
                tg.answer_callback_query(&cb.id, note).await;
            }
            Err(_) => {
                tg.answer_callback_query(&cb.id, "This request is no longer pending.")
                    .await;
            }
        }
    }
}

async fn run_reminder_forwarder(core: Core, tg: TgClient) {
    let mut events = core.subscribe();
    loop {
        let ev = match events.recv().await {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(n, "Telegram reminder forwarder lagged");
                continue;
            }
            Err(_) => return,
        };
        let ServerEvent::Reminder {
            summary,
            location,
            at,
            ..
        } = &ev.event
        else {
            continue;
        };
        let Ok(Some(chat_id)) = core.telegram_chat_for_reminders(ev.user_id).await else {
            continue;
        };
        let text = core
            .format_reminder_for_telegram(ev.user_id, summary, location.as_deref(), *at)
            .await;
        tg.send_chunked(chat_id, &text).await;
    }
}

async fn ensure_and_start_turn(
    core: &Core,
    ctx: &UserCtx,
    active_conv: Option<Uuid>,
    text: String,
) -> crate::Result<crate::agent::Turn> {
    let conv_id = match active_conv {
        Some(id) => id,
        None => {
            let conv = core
                .create_conversation(ctx, NewConversation::default())
                .await?;
            core.telegram_set_active_conversation(ctx.user_id(), Some(conv.id))
                .await?;
            conv.id
        }
    };
    match core.start_turn(ctx, conv_id, text.clone()).await {
        Ok(turn) => Ok(turn),
        Err(Error::NotFound) if active_conv.is_some() => {
            let conv = core
                .create_conversation(ctx, NewConversation::default())
                .await?;
            core.telegram_set_active_conversation(ctx.user_id(), Some(conv.id))
                .await?;
            core.start_turn(ctx, conv.id, text).await
        }
        Err(e) => Err(e),
    }
}

async fn run_chat_turn(
    core: Core,
    tg: TgClient,
    approvals: ApprovalMap,
    ctx: UserCtx,
    chat_id: i64,
    active_conv: Option<Uuid>,
    prompt: String,
) {
    let mut turn = match ensure_and_start_turn(&core, &ctx, active_conv, prompt).await {
        Ok(t) => t,
        Err(Error::Conflict(_)) => {
            tg.send_chunked(
                chat_id,
                "Still working on the previous message. Wait for it to finish or send /cancel.",
            )
            .await;
            return;
        }
        Err(e) => {
            tg.send_chunked(chat_id, &format!("Error: {e}")).await;
            return;
        }
    };
    let conv_id = turn.conversation.id;
    let mut buf = String::new();
    let mut sent_any = false;
    let mut local_tokens: HashMap<String, String> = HashMap::new();
    let mut typing = tokio::time::interval(Duration::from_secs(4));
    typing.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = typing.tick() => {
                if local_tokens.is_empty() {
                    tg.send_chat_action(chat_id, "typing").await;
                }
            }
            ev = turn.events.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    AgentEvent::Text { text } => buf.push_str(&text),
                    AgentEvent::ToolCallStarted { .. } => {
                        if !buf.trim().is_empty() {
                            tg.send_chunked(chat_id, &buf).await;
                            buf.clear();
                            sent_any = true;
                        }
                    }
                    AgentEvent::ApprovalRequired { request } => {
                        if !buf.trim().is_empty() {
                            tg.send_chunked(chat_id, &buf).await;
                            buf.clear();
                            sent_any = true;
                        }
                        let detail = request
                            .summary
                            .clone()
                            .unwrap_or_else(|| truncate_chars(&request.arguments, 500));
                        let base_text = if detail.trim().is_empty() {
                            format!("🔐 Approval needed: {}", request.title)
                        } else {
                            format!("🔐 Approval needed: {}\n{detail}", request.title)
                        };
                        let tok = new_callback_token();
                        let mut buttons = vec![json!({ "text": "✅ Approve", "callback_data": format!("a:{tok}") })];
                        if request.source.is_some() {
                            buttons.push(json!({ "text": "✅ Always", "callback_data": format!("r:{tok}") }));
                        }
                        buttons.push(json!({ "text": "❌ Deny", "callback_data": format!("d:{tok}") }));
                        let markup = json!({ "inline_keyboard": [buttons] });
                        match tg.send_message(chat_id, &base_text, Some(markup)).await {
                            Ok(message_id) => {
                                sent_any = true;
                                approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(
                                    tok.clone(),
                                    PendingApproval {
                                        user_id: ctx.user_id(),
                                        chat_id,
                                        conversation_id: conv_id,
                                        call_id: request.call_id.clone(),
                                        message_id,
                                        base_text,
                                    },
                                );
                                local_tokens.insert(request.call_id, tok);
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "failed to send Telegram approval prompt");
                            }
                        }
                    }
                    AgentEvent::ApprovalResolved { call_id, outcome } => {
                        let pending = local_tokens.remove(&call_id).and_then(|tok| {
                            approvals
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&tok)
                        });
                        if let Some(p) = pending {
                            let badge = match outcome {
                                "approved" => "✅ Approved",
                                "denied" => "❌ Denied",
                                "timed_out" => "⏱ Timed out",
                                "cancelled" => "🚫 Cancelled",
                                other => other,
                            };
                            tg.edit_message_text(
                                p.chat_id,
                                p.message_id,
                                &format!("{}\n\n{badge}", p.base_text),
                                true,
                            )
                            .await;
                        }
                    }
                    AgentEvent::Done { cancelled, .. } => {
                        if !buf.trim().is_empty() {
                            tg.send_chunked(chat_id, &buf).await;
                            buf.clear();
                        } else if cancelled && !sent_any {
                            tg.send_chunked(chat_id, "Stopped.").await;
                        }
                        break;
                    }
                    AgentEvent::Error { message } => {
                        if !buf.trim().is_empty() {
                            tg.send_chunked(chat_id, &buf).await;
                            buf.clear();
                        }
                        tg.send_chunked(chat_id, &format!("Error: {message}")).await;
                        break;
                    }
                    AgentEvent::Message { .. } | AgentEvent::Reasoning { .. } => {}
                }
            }
        }
    }

    // Clean up any leftover approval tokens if the turn channel ended abruptly.
    if !local_tokens.is_empty() {
        let mut map = approvals.lock().unwrap_or_else(|e| e.into_inner());
        for (_, tok) in local_tokens {
            map.remove(&tok);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AdminCtx;
    use crate::agent::tests::{answer, call_named, setup};
    use crate::telegram::{TelegramLinkPatch, TelegramSettingsInput};
    use crate::tools::ToolPref;

    #[test]
    fn splits_long_messages_and_redacts_tokens() {
        assert!(split_telegram_message("   ", 10).is_empty());
        assert_eq!(split_telegram_message("short", 10), vec!["short"]);
        let long = "first paragraph\nsecond paragraph\nthird paragraph";
        let chunks = split_telegram_message(long, 20);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 20));
        assert_eq!(chunks.join("\n"), long);
        assert_eq!(
            redact_token(
                "GET https://api.telegram.org/bot123:SECRET/getMe",
                "123:SECRET"
            ),
            "GET https://api.telegram.org/bot<redacted>/getMe"
        );
    }

    #[derive(Default)]
    struct FakeTgState {
        next_update_id: i64,
        next_message_id: i64,
        incoming: VecDeque<Value>,
        sent: Vec<Value>,
        edited: Vec<Value>,
        answered: Vec<Value>,
    }

    #[tokio::test]
    async fn end_to_end_link_approval_chat_commands_and_reminders() {
        use axum::extract::State;
        use axum::routing::{get, post};
        use axum::{Json, Router};

        let state = Arc::new(Mutex::new(FakeTgState {
            next_update_id: 1,
            next_message_id: 100,
            ..Default::default()
        }));
        let app = Router::new()
            .route(
                "/bot123456:testsecret/getMe",
                get(|| async {
                    Json(json!({ "ok": true, "result": { "id": 1, "username": "torg_test_bot" } }))
                }),
            )
            .route(
                "/bot123456:testsecret/setMyCommands",
                post(|| async { Json(json!({ "ok": true, "result": true })) }),
            )
            .route(
                "/bot123456:testsecret/sendChatAction",
                post(|| async { Json(json!({ "ok": true, "result": true })) }),
            )
            .route(
                "/bot123456:testsecret/getUpdates",
                post(|State(st): State<Arc<Mutex<FakeTgState>>>, Json(_body): Json<Value>| async move {
                    let batch: Vec<Value> = {
                        let mut s = st.lock().unwrap();
                        s.incoming.drain(..).collect()
                    };
                    if batch.is_empty() {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    Json(json!({ "ok": true, "result": batch }))
                }),
            )
            .route(
                "/bot123456:testsecret/sendMessage",
                post(|State(st): State<Arc<Mutex<FakeTgState>>>, Json(body): Json<Value>| async move {
                    let mut s = st.lock().unwrap();
                    let mid = s.next_message_id;
                    s.next_message_id += 1;
                    s.sent.push(body);
                    Json(json!({ "ok": true, "result": { "message_id": mid } }))
                }),
            )
            .route(
                "/bot123456:testsecret/editMessageText",
                post(|State(st): State<Arc<Mutex<FakeTgState>>>, Json(body): Json<Value>| async move {
                    st.lock().unwrap().edited.push(body);
                    Json(json!({ "ok": true, "result": true }))
                }),
            )
            .route(
                "/bot123456:testsecret/answerCallbackQuery",
                post(|State(st): State<Arc<Mutex<FakeTgState>>>, Json(body): Json<Value>| async move {
                    st.lock().unwrap().answered.push(body);
                    Json(json!({ "ok": true, "result": true }))
                }),
            )
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (core, _p, alice, _cid) = setup(vec![
            call_named("calendar_list_events", "{}"),
            answer("Your calendar is clear today!"),
        ])
        .await;
        // Require confirmation on calendar_list_events so the approval button flow runs.
        core.set_tool_pref(
            &alice,
            "calendar_list_events",
            ToolPref {
                enabled: Some(true),
                confirm: Some(true),
            },
        )
        .await
        .unwrap();

        let admin = AdminCtx::local_operator();
        core.set_telegram_settings(
            &admin,
            TelegramSettingsInput {
                enabled: Some(true),
                bot_token: Some("123456:testsecret".into()),
            },
        )
        .await
        .unwrap();

        let bridge = tokio::spawn(
            core.clone()
                .run_telegram_bridge_at(format!("http://{addr}")),
        );

        let wait_until = async |pred: &dyn Fn() -> bool| {
            for _ in 0..100 {
                if pred() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("condition timed out");
        };

        // 1. Bridge connects via getMe.
        wait_until(&|| {
            let st = core.telegram_status();
            st.connected && st.bot_username.as_deref() == Some("torg_test_bot")
        })
        .await;

        let push_msg = |text: &str| {
            let mut s = state.lock().unwrap();
            let uid = s.next_update_id;
            s.next_update_id += 1;
            s.incoming.push_back(json!({
                "update_id": uid,
                "message": {
                    "message_id": uid,
                    "chat": { "id": 4242, "type": "private", "username": "alice_tg", "first_name": "Alice" },
                    "from": { "username": "alice_tg", "first_name": "Alice" },
                    "text": text,
                }
            }));
        };

        // 2. Link via /start <code>.
        let link = core.create_telegram_link_code(&alice).await.unwrap();
        assert_eq!(
            link.deep_link.as_deref(),
            Some(format!("https://t.me/torg_test_bot?start={}", link.code).as_str())
        );
        push_msg(&format!("/start {}", link.code));
        wait_until(&|| {
            state
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m["text"].as_str().is_some_and(|t| t.contains("Linked to")))
        })
        .await;
        let status = core.telegram_user_status(&alice).await.unwrap();
        assert!(status.link.is_some());

        // 3. Chat triggers tool approval -> inline keyboard -> approve callback -> reply + edit.
        push_msg("What's on my calendar?");
        wait_until(&|| {
            state
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m.get("reply_markup").is_some())
        })
        .await;
        let callback_data = {
            let s = state.lock().unwrap();
            let approval_msg = s
                .sent
                .iter()
                .find(|m| m.get("reply_markup").is_some())
                .unwrap();
            approval_msg["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(callback_data.starts_with("a:"));
        assert!(callback_data.len() <= 64);

        {
            let mut s = state.lock().unwrap();
            let uid = s.next_update_id;
            s.next_update_id += 1;
            s.incoming.push_back(json!({
                "update_id": uid,
                "callback_query": {
                    "id": "cb1",
                    "data": callback_data,
                    "message": {
                        "message_id": 101,
                        "chat": { "id": 4242, "type": "private" },
                    }
                }
            }));
        }
        wait_until(&|| {
            let s = state.lock().unwrap();
            s.sent
                .iter()
                .any(|m| m["text"].as_str() == Some("Your calendar is clear today!"))
                && s.edited
                    .iter()
                    .any(|e| e["text"].as_str().is_some_and(|t| t.contains("Approved")))
                && !s.answered.is_empty()
        })
        .await;

        // 4. /new and /cancel commands.
        let prev_conv = core
            .telegram_user_status(&alice)
            .await
            .unwrap()
            .link
            .unwrap()
            .active_conversation_id;
        push_msg("/new Errands");
        wait_until(&|| {
            state.lock().unwrap().sent.iter().any(|m| {
                m["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("Started a new conversation: Errands"))
            })
        })
        .await;
        let new_conv = core
            .telegram_user_status(&alice)
            .await
            .unwrap()
            .link
            .unwrap()
            .active_conversation_id;
        assert_ne!(prev_conv, new_conv);

        push_msg("/cancel");
        wait_until(&|| {
            state
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m["text"].as_str() == Some("Nothing is running right now."))
        })
        .await;

        // 5. Reminder forwarding honors notify_reminders.
        core.publish(
            alice.user_id(),
            ServerEvent::Reminder {
                item_id: Uuid::now_v7(),
                kind: torg_calendar::ItemKind::Event,
                summary: "Dentist".into(),
                location: Some("Main St".into()),
                occurrence: torg_calendar::When::parse_input("2026-12-30T15:00:00Z", "UTC")
                    .unwrap(),
                at: "2026-12-30T15:00:00Z".parse().unwrap(),
            },
        );
        wait_until(&|| {
            state
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m["text"].as_str().is_some_and(|t| t.contains("Dentist")))
        })
        .await;

        core.update_telegram_link(
            &alice,
            TelegramLinkPatch {
                notify_reminders: Some(false),
            },
        )
        .await
        .unwrap();
        core.publish(
            alice.user_id(),
            ServerEvent::Reminder {
                item_id: Uuid::now_v7(),
                kind: torg_calendar::ItemKind::Event,
                summary: "MutedReminder".into(),
                location: None,
                occurrence: torg_calendar::When::parse_input("2026-12-30T16:00:00Z", "UTC")
                    .unwrap(),
                at: "2026-12-30T16:00:00Z".parse().unwrap(),
            },
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!state.lock().unwrap().sent.iter().any(|m| {
            m["text"]
                .as_str()
                .is_some_and(|t| t.contains("MutedReminder"))
        }));

        bridge.abort();
        server_task.abort();
    }
}
