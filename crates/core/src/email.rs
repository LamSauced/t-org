//! Sending email from the user's own mailbox (SMTP), in reviewed batches.
//!
//! The assistant works in two steps:
//! 1. `email_draft_batch` saves the complete batch (recipients, subjects,
//!    bodies) on the server and returns a preview. Nothing is sent.
//! 2. `email_send_batch` sends a saved draft *by id*, after the user approves
//!    one prompt listing every message. What was approved is exactly what is
//!    sent: the model can't change a draft, and each draft is sent at most once.
//!
//! The SMTP host is user-supplied, so the network policy applies to it
//! ([`crate::netpolicy`]).

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_net::Access;
use torg_providers::ToolSpec;
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{now_ms, uuid_at};
use crate::tools::{Tool, ToolCx, ToolDef, ToolSource};
use crate::{Core, Error, Result};

pub const MAX_MESSAGES: usize = 50;
const MAX_RECIPIENTS: usize = 20;
const MAX_SUBJECT: usize = 300;
const MAX_BODY: usize = 20_000;
/// Drafts older than this can't be sent (draft again instead).
const DRAFT_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const SMTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Pause between messages, to stay clear of providers' rate limits.
const SEND_GAP: Duration = Duration::from_millis(300);

fn secret_context(user: Uuid) -> String {
    format!("email:{user}:password")
}

// ------------------------------------------------------------------ account

#[derive(Debug, Clone, Serialize)]
pub struct EmailAccount {
    pub from_address: String,
    pub from_name: Option<String>,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// "tls" (implicit TLS, usually port 465), "starttls" (usually 587) or "none".
    pub security: String,
    pub username: String,
    pub has_password: bool,
    pub updated_at: jiff::Timestamp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmailAccountInput {
    pub from_address: String,
    #[serde(default)]
    pub from_name: Option<String>,
    pub smtp_host: String,
    #[serde(default)]
    pub smtp_port: Option<u16>,
    pub security: String,
    /// Defaults to the from address.
    #[serde(default)]
    pub username: Option<String>,
    /// `None` keeps the stored password.
    #[serde(default)]
    pub password: Option<String>,
}

struct AccountRow {
    account: EmailAccount,
    password_enc: Option<Vec<u8>>,
}

fn load_account(conn: &rusqlite::Connection, user: Uuid) -> Result<Option<AccountRow>> {
    Ok(conn
        .query_row(
            "SELECT from_address, from_name, smtp_host, smtp_port, security, username, password_enc, updated_at
             FROM email_accounts WHERE user_id = ?1",
            [user.to_string()],
            |r| {
                let enc: Option<Vec<u8>> = r.get(6)?;
                Ok(AccountRow {
                    account: EmailAccount {
                        from_address: r.get(0)?,
                        from_name: r.get(1)?,
                        smtp_host: r.get(2)?,
                        smtp_port: r.get::<_, i64>(3)? as u16,
                        security: r.get(4)?,
                        username: r.get(5)?,
                        has_password: enc.is_some(),
                        updated_at: jiff::Timestamp::from_millisecond(r.get(7)?).unwrap_or_default(),
                    },
                    password_enc: enc,
                })
            },
        )
        .optional()?)
}

fn mailbox(addr: &str, field: &str) -> Result<Mailbox> {
    Mailbox::from_str(addr.trim())
        .map_err(|_| Error::invalid(format!("{field}: {addr:?} is not an email address")))
}

/// Refuse SMTP hosts on the server's private network for users who may not reach it.
async fn check_host(host: &str, port: u16, access: Access) -> Result<()> {
    if access == Access::Any {
        return Ok(());
    }
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| Error::invalid(format!("can't resolve {host}: {e}")))?
        .collect();
    if addrs.is_empty() || addrs.iter().any(|a| !torg_net::is_public(a.ip())) {
        return Err(Error::invalid(
            torg_net::Blocked(host.to_owned()).to_string(),
        ));
    }
    Ok(())
}

fn transport(
    a: &EmailAccount,
    password: Option<String>,
) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    let builder = match a.security.as_str() {
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&a.smtp_host),
        "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&a.smtp_host),
        _ => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
            &a.smtp_host,
        )),
    }
    .map_err(|e| Error::invalid(format!("SMTP server: {e}")))?;
    let mut builder = builder.port(a.smtp_port).timeout(Some(SMTP_TIMEOUT));
    if let Some(p) = password {
        builder = builder.credentials(Credentials::new(a.username.clone(), p));
    }
    Ok(builder.build())
}

fn smtp_error(e: &lettre::transport::smtp::Error) -> String {
    let mut msg = e.to_string();
    let mut cur = std::error::Error::source(e);
    while let Some(s) = cur {
        let t = s.to_string();
        if !msg.contains(&t) {
            msg.push_str(": ");
            msg.push_str(&t);
        }
        cur = s.source();
    }
    msg
}

// ------------------------------------------------------------------ batches

/// One message in a batch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Draft {
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    /// "markdown" (default: sent as formatted HTML plus the plain text) or "plain".
    #[serde(default = "markdown")]
    pub format: String,
    /// Attached files (their contents are stored with the draft).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
}

fn markdown() -> String {
    "markdown".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttachmentInfo {
    pub filename: String,
    pub content_type: String,
    pub size: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cid: Option<String>,
}

/// Where an attachment comes from, as the model asked for it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AttachmentRef {
    /// A file the user uploaded.
    File(Uuid),
    /// A note, as Markdown.
    Note(Uuid),
    /// An event or task, as an iCalendar file.
    Event(Uuid),
    /// Text the model wrote (CSV, TXT, …).
    Text { filename: String, content: String },
    /// A file in the user's working folder.
    Workspace(String),
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedAttachment {
    pub source: AttachmentRef,
    pub inline: bool,
    pub cid: Option<String>,
}

/// A message as parsed from the tool call, before attachments are resolved.
#[derive(Debug, Clone)]
pub(crate) struct ParsedMessage {
    pub draft: Draft,
    pub attachments: Vec<ParsedAttachment>,
}

const MAX_ATTACHMENTS: usize = 10;
/// Raw attachment bytes per message (providers cap whole messages at ~25 MB, base64 adds a third).
const MAX_ATTACHMENT_BYTES: usize = 15 * 1024 * 1024;
const MAX_TEXT_ATTACHMENT: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmailBatch {
    pub id: Uuid,
    /// "draft", "sending", "sent", "partial", "failed" or "discarded".
    pub status: String,
    pub messages: Vec<Draft>,
    pub results: Option<Vec<SendResult>>,
    pub created_at: jiff::Timestamp,
    pub sent_at: Option<jiff::Timestamp>,
}

fn batch_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EmailBatch> {
    let ts = |v: Option<i64>| v.and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok());
    Ok(EmailBatch {
        id: uuid_at(r, 0)?,
        status: r.get(1)?,
        messages: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        results: r
            .get::<_, Option<String>>(3)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        created_at: ts(r.get(4)?).unwrap_or_default(),
        sent_at: ts(r.get(5)?),
    })
}

const BATCH_COLS: &str = "id, status, messages, results, created_at, sent_at";

/// Accept `to` as a string ("a@x, b@y") or a list.
fn addresses(v: Option<&Value>, field: &str) -> std::result::Result<Vec<String>, String> {
    let list: Vec<String> = match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s
            .split([',', ';'])
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => return Err(format!("{field} must be an address or a list of addresses")),
    };
    for a in &list {
        Mailbox::from_str(a).map_err(|_| format!("{field}: {a:?} is not an email address"))?;
    }
    Ok(list)
}

fn clean_cid(raw: &str) -> Option<String> {
    let s: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    (!s.is_empty()).then_some(s)
}

fn attachment_refs(
    v: Option<&Value>,
    n: usize,
) -> std::result::Result<Vec<ParsedAttachment>, String> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = v
        .as_array()
        .ok_or(format!("message {n}: attachments must be a list"))?;
    if items.len() > MAX_ATTACHMENTS {
        return Err(format!(
            "message {n}: at most {MAX_ATTACHMENTS} attachments"
        ));
    }
    let id = |a: &Value, k: &str| -> Option<std::result::Result<Uuid, String>> {
        a.get(k).and_then(Value::as_str).map(|s| {
            Uuid::parse_str(s.trim())
                .map_err(|_| format!("message {n}: {k} {s:?} is not a valid id"))
        })
    };
    let mut out = Vec::new();
    for a in items {
        let source = if let Some(r) = id(a, "file_id") {
            AttachmentRef::File(r?)
        } else if let Some(r) = id(a, "note_id") {
            AttachmentRef::Note(r?)
        } else if let Some(r) = id(a, "event_id") {
            AttachmentRef::Event(r?)
        } else if let Some(p) = a.get("workspace_path").and_then(Value::as_str) {
            AttachmentRef::Workspace(p.to_owned())
        } else if let (Some(f), Some(c)) = (
            a.get("filename").and_then(Value::as_str),
            a.get("content").and_then(Value::as_str),
        ) {
            if c.len() > MAX_TEXT_ATTACHMENT {
                return Err(format!(
                    "message {n}: written attachments can be at most 1 MB"
                ));
            }
            AttachmentRef::Text {
                filename: crate::files::clean_filename(f),
                content: c.to_owned(),
            }
        } else {
            return Err(format!(
                "message {n}: each attachment needs file_id, note_id, event_id, workspace_path, or filename + content"
            ));
        };
        let inline = a.get("inline").and_then(Value::as_bool).unwrap_or(false);
        let cid = a.get("cid").and_then(Value::as_str).and_then(clean_cid);
        out.push(ParsedAttachment {
            source,
            inline,
            cid,
        });
    }
    Ok(out)
}

/// Validate the model's batch into drafts (attachments still to be resolved).
pub(crate) fn parse_batch(args: &Value) -> std::result::Result<Vec<ParsedMessage>, String> {
    let items = args
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("messages (a list) is required")?;
    if items.is_empty() {
        return Err("messages is empty".into());
    }
    if items.len() > MAX_MESSAGES {
        return Err(format!("at most {MAX_MESSAGES} messages per batch"));
    }
    let mut out = Vec::new();
    for (i, m) in items.iter().enumerate() {
        let n = i + 1;
        let to = addresses(m.get("to"), &format!("message {n} to"))?;
        if to.is_empty() {
            return Err(format!("message {n} has no recipient"));
        }
        let cc = addresses(m.get("cc"), &format!("message {n} cc"))?;
        if to.len() + cc.len() > MAX_RECIPIENTS {
            return Err(format!("message {n}: at most {MAX_RECIPIENTS} recipients"));
        }
        let subject = m
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if subject.is_empty()
            || subject.chars().count() > MAX_SUBJECT
            || subject.contains(['\r', '\n'])
        {
            return Err(format!(
                "message {n}: a one-line subject (up to {MAX_SUBJECT} characters) is required"
            ));
        }
        let body = m
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if body.trim().is_empty() || body.chars().count() > MAX_BODY {
            return Err(format!(
                "message {n}: a body (up to {MAX_BODY} characters) is required"
            ));
        }
        let format = match m
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("markdown")
        {
            f @ ("markdown" | "plain") => f.to_owned(),
            f => {
                return Err(format!(
                    "message {n}: format must be \"markdown\" or \"plain\", not {f:?}"
                ));
            }
        };
        let attachments = attachment_refs(m.get("attachments"), n)?;
        out.push(ParsedMessage {
            draft: Draft {
                to,
                cc,
                subject,
                body,
                format,
                attachments: Vec::new(),
            },
            attachments,
        });
    }
    Ok(out)
}

fn human_size(n: usize) -> String {
    match n {
        n if n >= 1024 * 1024 => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
        n if n >= 1024 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{n} bytes"),
    }
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Markdown → HTML for the email's HTML part. Raw HTML in the source is shown
/// as text (the model can't inject markup, scripts or tracking pixels). External
/// images become their alt text; `cid:` images referencing an inline attachment
/// in `inline_cids` (`(cid, filename)`) are emitted as safe `<img src="cid:...">`.
/// Links keep only http(s)/mailto targets, and single line breaks are kept.
pub(crate) fn render_html(markdown: &str, inline_cids: &[(&str, &str)]) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut bad_links = Vec::new();
    let mut active_cid: Option<String> = None;
    let mut cid_alt = String::new();
    let mut events = Vec::new();
    for ev in Parser::new_ext(markdown, opts) {
        if active_cid.is_some() {
            match ev {
                Event::Text(t) | Event::Code(t) => cid_alt.push_str(&t),
                Event::End(TagEnd::Image) => {
                    let cid = active_cid.take().unwrap();
                    let alt = escape_attr(&cid_alt);
                    cid_alt.clear();
                    events.push(Event::Html(
                        format!(
                            "<img src=\"cid:{cid}\" alt=\"{alt}\" style=\"max-width:100%;height:auto;\" />"
                        )
                        .into(),
                    ));
                }
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Html(h) | Event::InlineHtml(h) => events.push(Event::Text(h)),
            Event::SoftBreak => events.push(Event::HardBreak),
            Event::Start(Tag::Image { dest_url, .. }) => {
                if let Some(target) = dest_url
                    .strip_prefix("cid:")
                    .or_else(|| dest_url.strip_prefix("CID:"))
                    && let Some((cid, _)) = inline_cids.iter().find(|(c, name)| {
                        c.eq_ignore_ascii_case(target) || name.eq_ignore_ascii_case(target)
                    })
                {
                    active_cid = Some((*cid).to_owned());
                    cid_alt.clear();
                }
            }
            Event::End(TagEnd::Image) => {}
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let lower = dest_url.to_ascii_lowercase();
                let ok = ["http://", "https://", "mailto:"]
                    .iter()
                    .any(|p| lower.starts_with(p));
                bad_links.push(!ok);
                if ok {
                    events.push(Event::Start(Tag::Link {
                        link_type,
                        dest_url,
                        title,
                        id,
                    }));
                }
            }
            Event::End(TagEnd::Link) => {
                if !bad_links.pop().unwrap_or(false) {
                    events.push(Event::End(TagEnd::Link));
                }
            }
            e => events.push(e),
        }
    }
    let mut body = String::new();
    html::push_html(&mut body, events.into_iter());
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"></head><body style=\"font-family: -apple-system, \
         'Segoe UI', Roboto, Helvetica, Arial, sans-serif; font-size: 15px; line-height: 1.5; color: #1d2129;\">\
         {body}</body></html>"
    )
}

/// The plain-text preview shown to the model, and in approval prompts.
pub(crate) fn preview(from: &str, drafts: &[Draft], limit: usize) -> String {
    let mut s = format!(
        "{} email{} from {from}:",
        drafts.len(),
        if drafts.len() == 1 { "" } else { "s" }
    );
    for (i, d) in drafts.iter().take(limit).enumerate() {
        let first: String = d
            .body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(90)
            .collect();
        let cc = if d.cc.is_empty() {
            String::new()
        } else {
            format!(" (cc {})", d.cc.join(", "))
        };
        s.push_str(&format!(
            "\n{}. To {}{cc}: \"{}\" — {first}…",
            i + 1,
            d.to.join(", "),
            d.subject
        ));
        if !d.attachments.is_empty() {
            let list: Vec<String> = d
                .attachments
                .iter()
                .map(|a| {
                    if let Some(cid) = &a.cid {
                        format!(
                            "{} ({}, inline, cid: {cid})",
                            a.filename,
                            human_size(a.size)
                        )
                    } else {
                        format!("{} ({})", a.filename, human_size(a.size))
                    }
                })
                .collect();
            s.push_str(&format!("\n   Attached: {}", list.join(", ")));
        }
    }
    if drafts.len() > limit {
        s.push_str(&format!("\n…and {} more", drafts.len() - limit));
    }
    s
}

impl Core {
    pub async fn email_account(&self, ctx: &UserCtx) -> Result<Option<EmailAccount>> {
        let uid = ctx.user_id();
        Ok(self
            .db()
            .read(move |c| load_account(c, uid))
            .await?
            .map(|r| r.account))
    }

    /// Save the account after signing in to the SMTP server with it.
    pub async fn set_email_account(
        &self,
        ctx: &UserCtx,
        input: EmailAccountInput,
    ) -> Result<EmailAccount> {
        let from = mailbox(&input.from_address, "from address")?;
        let security = input.security.trim().to_ascii_lowercase();
        let default_port = match security.as_str() {
            "tls" => 465,
            "starttls" => 587,
            "none" => 25,
            _ => {
                return Err(Error::invalid(
                    "security must be \"tls\", \"starttls\" or \"none\"",
                ));
            }
        };
        let host = input
            .smtp_host
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host.is_empty() || host.contains(['/', ':', ' ']) {
            return Err(Error::invalid(
                "SMTP server must be a host name, e.g. smtp.example.com",
            ));
        }
        let uid = ctx.user_id();
        let existing = self.db().read(move |c| load_account(c, uid)).await?;
        let password = match input.password.filter(|p| !p.is_empty()) {
            Some(p) => Some(p),
            None => match existing.as_ref().and_then(|e| e.password_enc.clone()) {
                Some(enc) => Some(
                    self.secrets()
                        .decrypt_str(&secret_context(uid), &enc)?
                        .to_string(),
                ),
                None => None,
            },
        };
        let account = EmailAccount {
            from_address: from.email.to_string(),
            from_name: input
                .from_name
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty()),
            smtp_port: input.smtp_port.unwrap_or(default_port),
            username: input
                .username
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| from.email.to_string()),
            smtp_host: host,
            security,
            has_password: password.is_some(),
            updated_at: jiff::Timestamp::now(),
        };
        check_host(
            &account.smtp_host,
            account.smtp_port,
            self.access_for_user(ctx).await?,
        )
        .await?;
        // Sign in once to make sure the settings work.
        let t = transport(&account, password.clone())?;
        match t.test_connection().await {
            Ok(true) => {}
            Ok(false) => return Err(Error::invalid("the SMTP server didn't answer")),
            Err(e) => {
                return Err(Error::invalid(format!(
                    "couldn't sign in to the SMTP server: {}",
                    smtp_error(&e)
                )));
            }
        }
        let enc = match &password {
            Some(p) => Some(self.secrets().encrypt_str(&secret_context(uid), p)?),
            None => None,
        };
        let a = account.clone();
        self.db()
            .write(move |c| {
                c.execute(
                    "INSERT INTO email_accounts (user_id, from_address, from_name, smtp_host, smtp_port, security, username, password_enc, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT (user_id) DO UPDATE SET from_address = ?2, from_name = ?3, smtp_host = ?4, smtp_port = ?5,
                         security = ?6, username = ?7, password_enc = ?8, updated_at = ?9",
                    params![uid.to_string(), a.from_address, a.from_name, a.smtp_host, a.smtp_port, a.security, a.username, enc, now_ms()],
                )?;
                Ok(())
            })
            .await?;
        Ok(account)
    }

    pub async fn delete_email_account(&self, ctx: &UserCtx) -> Result<()> {
        let uid = ctx.user_id().to_string();
        self.db()
            .write(move |c| {
                c.execute("DELETE FROM email_accounts WHERE user_id = ?1", [&uid])?;
                c.execute("UPDATE email_batches SET status = 'discarded' WHERE user_id = ?1 AND status = 'draft'", [&uid])?;
                Ok(())
            })
            .await
    }

    async fn email_sender(
        &self,
        user: Uuid,
    ) -> Result<(EmailAccount, AsyncSmtpTransport<Tokio1Executor>, Mailbox)> {
        let row = self
            .db()
            .read(move |c| load_account(c, user))
            .await?
            .ok_or_else(|| Error::invalid("no email account is set up (Settings → Email)"))?;
        let password = match &row.password_enc {
            Some(enc) => Some(
                self.secrets()
                    .decrypt_str(&secret_context(user), enc)?
                    .to_string(),
            ),
            None => None,
        };
        let a = row.account;
        check_host(
            &a.smtp_host,
            a.smtp_port,
            self.access_for(Some(user)).await?,
        )
        .await?;
        let from = Mailbox::new(
            a.from_name.clone(),
            a.from_address
                .parse()
                .map_err(|_| Error::invalid("stored from address is invalid"))?,
        );
        let t = transport(&a, password)?;
        Ok((a, t, from))
    }

    /// Send a test message to the account's own address.
    pub async fn send_test_email(&self, ctx: &UserCtx) -> Result<()> {
        let (a, t, from) = self.email_sender(ctx.user_id()).await?;
        let msg = Message::builder()
            .from(from.clone())
            .to(from)
            .subject("t-org test email")
            .header(ContentType::TEXT_PLAIN)
            .body(format!(
                "This is a test from t-org. Sending email as {} works.",
                a.from_address
            ))
            .map_err(|e| Error::invalid(e.to_string()))?;
        t.send(msg)
            .await
            .map_err(|e| Error::upstream(smtp_error(&e)))?;
        Ok(())
    }

    /// Resolve an attachment to `(info, bytes)` from the user's own data.
    async fn resolve_attachment(
        &self,
        ctx: &UserCtx,
        r: &AttachmentRef,
    ) -> Result<(AttachmentInfo, Vec<u8>)> {
        let not_found = |what: &str| Error::invalid(format!("{what} not found"));
        let (filename, content_type, data) = match r {
            AttachmentRef::File(id) => {
                let (f, data) = self
                    .read_file(ctx, *id)
                    .await
                    .map_err(|_| not_found("file"))?;
                (f.filename, f.content_type, data)
            }
            AttachmentRef::Note(id) => {
                let n = self
                    .get_note(ctx, *id)
                    .await
                    .map_err(|_| not_found("note"))?;
                let title = if n.title.is_empty() {
                    "Note".to_owned()
                } else {
                    n.title.clone()
                };
                let text = if n.title.is_empty() {
                    n.body
                } else {
                    format!("# {}\n\n{}", n.title, n.body)
                };
                let name = crate::files::clean_filename(&format!("{title}.md"));
                (
                    name,
                    "text/markdown; charset=utf-8".to_owned(),
                    text.into_bytes(),
                )
            }
            AttachmentRef::Event(id) => {
                let (summary, ics) = self
                    .export_item_ics(ctx, *id)
                    .await
                    .map_err(|_| not_found("event"))?;
                let name = crate::files::clean_filename(&format!("{summary}.ics"));
                (
                    name,
                    "text/calendar; charset=utf-8".to_owned(),
                    ics.into_bytes(),
                )
            }
            AttachmentRef::Workspace(path) => {
                let (shown, data) = self.workspace_read_bytes(ctx, path).await?;
                let name = crate::files::clean_filename(shown.rsplit('/').next().unwrap_or(&shown));
                let t = crate::files::guess_type(&name).to_owned();
                (name, t, data)
            }
            AttachmentRef::Text { filename, content } => {
                let t = crate::files::guess_type(filename);
                let t = if t.starts_with("text/") || t == "application/json" {
                    format!("{t}; charset=utf-8")
                } else {
                    "text/plain; charset=utf-8".to_owned()
                };
                (filename.clone(), t, content.clone().into_bytes())
            }
        };
        Ok((
            AttachmentInfo {
                filename,
                content_type,
                size: data.len(),
                cid: None,
            },
            data,
        ))
    }

    pub(crate) async fn draft_email_batch(
        &self,
        ctx: &UserCtx,
        messages: Vec<ParsedMessage>,
    ) -> Result<(Uuid, String)> {
        let uid = ctx.user_id();
        let account = self
            .db()
            .read(move |c| load_account(c, uid))
            .await?
            .ok_or_else(|| Error::invalid("no email account is set up (Settings → Email)"))?
            .account;
        let mut drafts = Vec::with_capacity(messages.len());
        let mut blobs: Vec<(usize, usize, AttachmentInfo, Vec<u8>)> = Vec::new();
        for (mi, m) in messages.into_iter().enumerate() {
            let mut d = m.draft;
            let mut total = 0;
            let mut used_cids = std::collections::HashSet::new();
            for (ai, att) in m.attachments.iter().enumerate() {
                let (mut info, data) = self
                    .resolve_attachment(ctx, &att.source)
                    .await
                    .map_err(|e| Error::invalid(format!("message {}: {e}", mi + 1)))?;
                if att.inline {
                    if !info.content_type.starts_with("image/") {
                        return Err(Error::invalid(format!(
                            "message {}: only image attachments can be inline ({})",
                            mi + 1,
                            info.filename
                        )));
                    }
                    let base = att
                        .cid
                        .clone()
                        .unwrap_or_else(|| format!("img{}", used_cids.len() + 1));
                    let mut cid = base.clone();
                    let mut suffix = 2usize;
                    while !used_cids.insert(cid.to_ascii_lowercase()) {
                        cid = format!("{base}-{suffix}");
                        suffix += 1;
                    }
                    info.cid = Some(cid);
                }
                total += data.len();
                if total > MAX_ATTACHMENT_BYTES {
                    return Err(Error::invalid(format!(
                        "message {}: attachments add up to more than {} MB",
                        mi + 1,
                        MAX_ATTACHMENT_BYTES / (1024 * 1024)
                    )));
                }
                d.attachments.push(info.clone());
                blobs.push((mi, ai, info, data));
            }
            drafts.push(d);
        }
        let id = Uuid::now_v7();
        let json = serde_json::to_string(&drafts).map_err(|e| Error::Internal(e.into()))?;
        self.db()
            .write(move |c| {
                let tx = c.transaction()?;
                tx.execute(
                    "DELETE FROM email_batches WHERE status = 'draft' AND created_at < ?1",
                    [now_ms() - DRAFT_TTL_MS],
                )?;
                tx.execute(
                    "INSERT INTO email_batches (id, user_id, status, messages, created_at) VALUES (?1, ?2, 'draft', ?3, ?4)",
                    params![id.to_string(), uid.to_string(), json, now_ms()],
                )?;
                for (mi, ai, info, data) in blobs {
                    tx.execute(
                        "INSERT INTO email_attachments (batch_id, message_idx, idx, filename, content_type, data)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![id.to_string(), mi as i64, ai as i64, info.filename, info.content_type, data],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok((id, preview(&account.from_address, &drafts, MAX_MESSAGES)))
    }

    /// Delete expired email drafts (and their cascaded attachment BLOBs).
    pub async fn purge_expired_email_drafts(&self) -> Result<usize> {
        let cutoff = now_ms() - DRAFT_TTL_MS;
        self.db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM email_batches WHERE status = 'draft' AND created_at < ?1",
                    [cutoff],
                )?)
            })
            .await
    }

    pub async fn list_email_batches(&self, ctx: &UserCtx) -> Result<Vec<EmailBatch>> {
        let uid = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                let mut st = c.prepare(&format!(
                    "SELECT {BATCH_COLS} FROM email_batches WHERE user_id = ?1 ORDER BY created_at DESC LIMIT 30"
                ))?;
                Ok(st.query_map([uid], batch_row)?.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    async fn email_batch(&self, user: Uuid, id: Uuid) -> Result<EmailBatch> {
        self.db()
            .read(move |c| {
                Ok(c.query_row(
                    &format!(
                        "SELECT {BATCH_COLS} FROM email_batches WHERE id = ?1 AND user_id = ?2"
                    ),
                    params![id.to_string(), user.to_string()],
                    batch_row,
                )
                .optional()?)
            })
            .await?
            .ok_or(Error::NotFound)
    }

    pub async fn discard_email_batch(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "UPDATE email_batches SET status = 'discarded' WHERE id = ?1 AND user_id = ?2 AND status = 'draft'",
                    params![id.to_string(), uid],
                )?)
            })
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Send a draft (once). Messages go out one by one; each gets a result.
    pub async fn send_email_batch(&self, ctx: &UserCtx, id: Uuid) -> Result<EmailBatch> {
        let uid = ctx.user_id();
        let (_, t, from) = self.email_sender(uid).await?;
        // Claim the draft: only one send can win, and stale drafts are refused.
        let claimed = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "UPDATE email_batches SET status = 'sending' WHERE id = ?1 AND user_id = ?2 AND status = 'draft'
                     AND created_at > ?3",
                    params![id.to_string(), uid.to_string(), now_ms() - DRAFT_TTL_MS],
                )?)
            })
            .await?;
        let batch = self.email_batch(uid, id).await?;
        if claimed == 0 {
            return Err(Error::invalid(match batch.status.as_str() {
                "draft" => "this draft is older than a day; draft it again".to_owned(),
                s => format!("this batch was already {s}; draft a new one to send again"),
            }));
        }
        let blobs: Vec<(i64, Vec<u8>)> = self
            .db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT message_idx, data FROM email_attachments WHERE batch_id = ?1 ORDER BY message_idx, idx",
                )?;
                Ok(st
                    .query_map([id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        let mut results = Vec::with_capacity(batch.messages.len());
        for (i, d) in batch.messages.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(SEND_GAP).await;
            }
            let files: Vec<&Vec<u8>> = blobs
                .iter()
                .filter(|(mi, _)| *mi == i as i64)
                .map(|(_, b)| b)
                .collect();
            results.push(match build_message(&from, d, &files) {
                Ok(msg) => match t.send(msg).await {
                    Ok(_) => SendResult {
                        ok: true,
                        error: None,
                    },
                    Err(e) => SendResult {
                        ok: false,
                        error: Some(smtp_error(&e)),
                    },
                },
                Err(e) => SendResult {
                    ok: false,
                    error: Some(e),
                },
            });
        }
        let sent = results.iter().filter(|r| r.ok).count();
        let status = match sent {
            0 => "failed",
            n if n == results.len() => "sent",
            _ => "partial",
        };
        let json = serde_json::to_string(&results).map_err(|e| Error::Internal(e.into()))?;
        self.db()
            .write(move |c| {
                c.execute(
                    "UPDATE email_batches SET status = ?2, results = ?3, sent_at = ?4 WHERE id = ?1",
                    params![id.to_string(), status, json, now_ms()],
                )?;
                Ok(())
            })
            .await?;
        self.email_batch(uid, id).await
    }

    /// The email tools, when the user has an account.
    pub(crate) async fn email_tool_defs(&self, ctx: &UserCtx) -> Result<Vec<ToolDef>> {
        if self.email_account(ctx).await?.is_none() {
            return Ok(Vec::new());
        }
        Ok(vec![
            ToolDef::new(Arc::new(DraftBatch), ToolSource::Builtin, false),
            ToolDef::new(Arc::new(SendBatch), ToolSource::Builtin, true),
        ])
    }
}

fn attachment_part(
    info: &AttachmentInfo,
    data: &[u8],
    inline: bool,
) -> std::result::Result<lettre::message::SinglePart, String> {
    use lettre::message::Attachment;
    let ct = ContentType::parse(&info.content_type).unwrap_or(ContentType::TEXT_PLAIN);
    let text =
        info.content_type.starts_with("text/") || info.content_type.starts_with("application/json");
    let make = || {
        if inline {
            Attachment::new_inline(info.cid.clone().unwrap_or_else(|| info.filename.clone()))
        } else {
            Attachment::new(info.filename.clone())
        }
    };
    if text {
        Ok(make().body(data.to_vec(), ct))
    } else {
        let body = lettre::message::Body::new_with_encoding(
            data.to_vec(),
            lettre::message::header::ContentTransferEncoding::Base64,
        )
        .map_err(|_| "couldn't encode an attachment".to_owned())?;
        Ok(make().body(body, ct))
    }
}

fn build_message(
    from: &Mailbox,
    d: &Draft,
    files: &[&Vec<u8>],
) -> std::result::Result<Message, String> {
    use lettre::message::{MultiPart, SinglePart};
    let mut b = Message::builder()
        .from(from.clone())
        .subject(d.subject.clone());
    for a in &d.to {
        b = b.to(Mailbox::from_str(a).map_err(|e| e.to_string())?);
    }
    for a in &d.cc {
        b = b.cc(Mailbox::from_str(a).map_err(|e| e.to_string())?);
    }
    let plain = d.format == "plain";
    if d.attachments.is_empty() {
        return if plain {
            b.header(ContentType::TEXT_PLAIN)
                .body(d.body.clone())
                .map_err(|e| e.to_string())
        } else {
            b.multipart(MultiPart::alternative_plain_html(
                d.body.clone(),
                render_html(&d.body, &[]),
            ))
            .map_err(|e| e.to_string())
        };
    }
    if files.len() != d.attachments.len() {
        return Err("attachment data is missing".into());
    }
    let mut inline_parts: Vec<(&AttachmentInfo, &[u8])> = Vec::new();
    let mut regular_parts: Vec<(&AttachmentInfo, &[u8])> = Vec::new();
    for (info, data) in d.attachments.iter().zip(files) {
        if !plain && info.cid.is_some() {
            inline_parts.push((info, data.as_slice()));
        } else {
            regular_parts.push((info, data.as_slice()));
        }
    }
    if !plain && !inline_parts.is_empty() {
        let cid_pairs: Vec<(&str, &str)> = inline_parts
            .iter()
            .filter_map(|(info, _)| info.cid.as_deref().map(|c| (c, info.filename.as_str())))
            .collect();
        let mut related =
            MultiPart::related().singlepart(SinglePart::html(render_html(&d.body, &cid_pairs)));
        for (info, data) in inline_parts {
            related = related.singlepart(attachment_part(info, data, true)?);
        }
        let alt = MultiPart::alternative()
            .singlepart(SinglePart::plain(d.body.clone()))
            .multipart(related);
        if regular_parts.is_empty() {
            return b.multipart(alt).map_err(|e| e.to_string());
        }
        let mut mixed = MultiPart::mixed().multipart(alt);
        for (info, data) in regular_parts {
            mixed = mixed.singlepart(attachment_part(info, data, false)?);
        }
        return b.multipart(mixed).map_err(|e| e.to_string());
    }
    let mut m = if plain {
        MultiPart::mixed().singlepart(SinglePart::plain(d.body.clone()))
    } else {
        MultiPart::mixed().multipart(MultiPart::alternative_plain_html(
            d.body.clone(),
            render_html(&d.body, &[]),
        ))
    };
    for (info, data) in regular_parts {
        m = m.singlepart(attachment_part(info, data, false)?);
    }
    b.multipart(m).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ tools

struct DraftBatch;

impl Tool for DraftBatch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "email_draft_batch".into(),
            description: format!(
                "Prepare one or more emails to send from the user's mailbox (up to {MAX_MESSAGES}). Nothing is sent: \
                 this saves a draft and returns its id and a preview. Show the preview to the user; send it with \
                 email_send_batch only when they want it sent. To change anything, draft again."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "messages": {
                        "type": "array",
                        "description": "One entry per email. Personalize each body if needed.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "to": { "type": "array", "items": { "type": "string" }, "description": "Recipient addresses, e.g. [\"Ana <ana@example.com>\"]" },
                                "cc": { "type": "array", "items": { "type": "string" } },
                                "subject": { "type": "string" },
                                "body": { "type": "string", "description": "The message. Markdown (bold, lists, links, tables) is sent as a formatted email; plain text works as is." },
                                "format": { "type": "string", "enum": ["markdown", "plain"], "description": "Default markdown; plain sends text only" },
                                "attachments": {
                                    "type": "array",
                                    "description": "Files to attach. Each item is ONE of: {\"file_id\"} (a file the user uploaded; see file_list), {\"note_id\"} (a note, as .md), {\"event_id\"} (a calendar event, as an .ics invite), {\"workspace_path\"} (a file in the working folder), or {\"filename\", \"content\"} (a text file you write, e.g. a CSV). For inline images in Markdown HTML email, set \"inline\": true and optional \"cid\" (e.g. \"logo\") and embed as ![alt](cid:logo).",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "file_id": { "type": "string" },
                                            "note_id": { "type": "string" },
                                            "event_id": { "type": "string" },
                                            "workspace_path": { "type": "string" },
                                            "filename": { "type": "string" },
                                            "content": { "type": "string" },
                                            "inline": { "type": "boolean" },
                                            "cid": { "type": "string" }
                                        }
                                    }
                                }
                            },
                            "required": ["to", "subject", "body"]
                        }
                    }
                },
                "required": ["messages"],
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
            let drafts = parse_batch(&args)?;
            let (id, preview) = cx.core.draft_email_batch(cx.user, drafts).await.map_err(|e| e.to_string())?;
            Ok(json!({
                "draft_id": id,
                "preview": preview,
                "next": "Show this preview to the user. Call email_send_batch with this draft_id only if they confirm."
            }))
        }
        .boxed()
    }
}

struct SendBatch;

impl SendBatch {
    fn draft_id(args: &Value) -> std::result::Result<Uuid, String> {
        args.get("draft_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s.trim()).ok())
            .ok_or_else(|| "draft_id (from email_draft_batch) is required".to_owned())
    }
}

impl Tool for SendBatch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "email_send_batch".into(),
            description: "Send a batch prepared with email_draft_batch, by its draft_id. Each draft can be sent once. \
                          Reports which messages were sent and which failed."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": { "draft_id": { "type": "string" } },
                "required": ["draft_id"],
                "additionalProperties": false
            }),
        }
    }

    fn describe<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let id = Self::draft_id(args).ok()?;
            let batch = cx.core.email_batch(cx.user.user_id(), id).await.ok()?;
            let from = cx.core.email_account(cx.user).await.ok()??.from_address;
            let mut s = format!("Send {}", preview(&from, &batch.messages, 15));
            if batch.status != "draft" {
                s.push_str(&format!(
                    "\n(This batch was already {}; it won't be sent again.)",
                    batch.status
                ));
            }
            Some(s)
        }
        .boxed()
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let id = Self::draft_id(&args)?;
            let batch = cx
                .core
                .send_email_batch(cx.user, id)
                .await
                .map_err(|e| e.to_string())?;
            let results = batch.results.unwrap_or_default();
            let failed: Vec<Value> = batch
                .messages
                .iter()
                .zip(&results)
                .filter(|(_, r)| !r.ok)
                .map(|(m, r)| json!({ "to": m.to, "subject": m.subject, "error": r.error }))
                .collect();
            Ok(json!({
                "status": batch.status,
                "sent": results.iter().filter(|r| r.ok).count(),
                "failed": failed,
            }))
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests;
