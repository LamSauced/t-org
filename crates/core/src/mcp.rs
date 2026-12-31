//! MCP (Model Context Protocol) servers whose tools the assistant can use.
//!
//! Two transports:
//! - **Streamable HTTP**: any user may add one for themselves (unless an admin
//!   turned that off); URLs follow the network policy ([`crate::netpolicy`]).
//! - **stdio**: a program started on this machine. Admins only, server-wide,
//!   and only when the operator started the server with `--allow-commands`.
//!
//! Connections are opened lazily (when a turn or the settings page needs the
//! tool list), kept open, and reopened after the configuration changes or the
//! connection breaks. A server that fails to connect is not retried for a
//! minute, so an offline server doesn't slow every reply.
//!
//! The protocol types are read through `serde_json` rather than rmcp's Rust
//! structs: the wire format is the stable contract, the SDK's types change
//! between releases.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use rmcp::ServiceExt;
use rmcp::service::{RoleClient, RunningService};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use torg_net::Access;
use torg_providers::ToolSpec;
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{now_ms, opt_uuid_at, uuid_at};
use crate::tools::{Tool, ToolCx, ToolDef, ToolSource, valid_tool_name};
use crate::{Core, Error, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(60);
const MAX_TOOLS_PER_SERVER: usize = 128;
const STDERR_LINES: usize = 20;

type Service = RunningService<RoleClient, ()>;

// ------------------------------------------------------------------ storage

#[derive(Debug, Clone)]
struct ServerRow {
    id: Uuid,
    owner_id: Option<Uuid>,
    name: String,
    transport: String,
    url: Option<String>,
    command: Option<String>,
    args: Vec<String>,
    secrets_enc: Option<Vec<u8>>,
    secret_keys: Vec<String>,
    enabled: bool,
    updated_at: i64,
}

const COLS: &str = "id, owner_id, name, transport, url, command, args, secrets_enc, secret_keys, enabled, updated_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ServerRow> {
    let json_list = |s: String| serde_json::from_str::<Vec<String>>(&s).unwrap_or_default();
    Ok(ServerRow {
        id: uuid_at(r, 0)?,
        owner_id: opt_uuid_at(r, 1)?,
        name: r.get(2)?,
        transport: r.get(3)?,
        url: r.get(4)?,
        command: r.get(5)?,
        args: json_list(r.get(6)?),
        secrets_enc: r.get(7)?,
        secret_keys: json_list(r.get(8)?),
        enabled: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

/// Servers this user can use: server-wide ones plus their own.
fn visible(conn: &Connection, user: Uuid) -> Result<Vec<ServerRow>> {
    let mut st = conn.prepare(&format!(
        "SELECT {COLS} FROM mcp_servers WHERE owner_id IS NULL OR owner_id = ?1
         ORDER BY owner_id IS NOT NULL, name"
    ))?;
    let rows = st.query_map([user.to_string()], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn get_row(conn: &Connection, id: Uuid) -> Result<Option<ServerRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLS} FROM mcp_servers WHERE id = ?1"),
            [id.to_string()],
            row,
        )
        .optional()?)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Secrets {
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    env: HashMap<String, String>,
}

fn secret_context(id: Uuid) -> String {
    format!("mcp:{id}")
}

// ------------------------------------------------------------------ API types

/// What settings show (secret values are never returned, only their names).
#[derive(Debug, Clone, Serialize)]
pub struct McpServer {
    pub id: Uuid,
    pub name: String,
    pub transport: String,
    /// Hidden from users who can't edit the server (it may embed a key).
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    /// Names of stored headers (http) or environment variables (stdio).
    pub secret_keys: Vec<String>,
    pub enabled: bool,
    /// Available to every user (added by an admin).
    pub shared: bool,
    pub can_edit: bool,
    pub status: McpStatus,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct McpStatus {
    /// "connected", "error", "not_connected" or "disabled".
    pub state: &'static str,
    pub error: Option<String>,
    pub tools: Vec<String>,
}

/// Create or replace a server's settings.
#[derive(Debug, Clone, Deserialize)]
pub struct McpServerInput {
    pub name: String,
    /// "http" or "stdio".
    pub transport: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// HTTP headers (e.g. `Authorization`) or stdio environment variables.
    /// `None` keeps what is stored (on update).
    #[serde(default)]
    pub secrets: Option<HashMap<String, String>>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Server-wide (admins only). stdio servers are always server-wide.
    #[serde(default)]
    pub shared: bool,
}

fn yes() -> bool {
    true
}

// ------------------------------------------------------------------ connections

struct Conn {
    service: Service,
    tools: Vec<RemoteTool>,
    /// `updated_at` of the configuration this connection was made with.
    rev: i64,
    /// Set when a call fails at the transport level; reconnect next time.
    broken: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Clone)]
struct RemoteTool {
    name: String,
    title: Option<String>,
    description: String,
    input_schema: Value,
    read_only: bool,
}

enum SlotState {
    Idle,
    Connected(Arc<Conn>),
    Failed {
        at: Instant,
        rev: i64,
        error: String,
    },
}

#[derive(Default)]
pub(crate) struct McpManager {
    slots: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<SlotState>>>>,
}

impl McpManager {
    fn slot(&self, id: Uuid) -> Arc<tokio::sync::Mutex<SlotState>> {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(SlotState::Idle)))
            .clone()
    }

    /// Close a server's connection (config changed, disabled or deleted).
    async fn drop_conn(&self, id: Uuid) {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(slot) = slot
            && let SlotState::Connected(c) =
                std::mem::replace(&mut *slot.lock().await, SlotState::Idle)
        {
            c.service.cancellation_token().cancel();
        }
    }

    fn status_now(state: &SlotState, row: &ServerRow) -> McpStatus {
        if !row.enabled {
            return McpStatus {
                state: "disabled",
                ..Default::default()
            };
        }
        match state {
            SlotState::Connected(c) if c.rev == row.updated_at && !c.is_broken() => McpStatus {
                state: "connected",
                error: None,
                tools: c.tools.iter().map(|t| t.name.clone()).collect(),
            },
            SlotState::Failed { rev, error, .. } if *rev == row.updated_at => McpStatus {
                state: "error",
                error: Some(error.clone()),
                tools: Vec::new(),
            },
            _ => McpStatus {
                state: "not_connected",
                ..Default::default()
            },
        }
    }
}

impl Conn {
    fn is_broken(&self) -> bool {
        self.broken.load(std::sync::atomic::Ordering::Relaxed) || self.service.is_closed()
    }
}

impl Core {
    fn mcp(&self) -> &McpManager {
        &self.inner.mcp
    }

    /// Connected session for a server, connecting if needed. `force` ignores
    /// the retry delay after a failure.
    async fn mcp_conn(
        &self,
        row: &ServerRow,
        force: bool,
    ) -> std::result::Result<Arc<Conn>, String> {
        let slot = self.mcp().slot(row.id);
        let mut state = slot.lock().await;
        match &*state {
            SlotState::Connected(c) if c.rev == row.updated_at && !c.is_broken() => {
                return Ok(c.clone());
            }
            SlotState::Failed { at, rev, error }
                if !force && *rev == row.updated_at && at.elapsed() < RETRY_AFTER_FAILURE =>
            {
                return Err(error.clone());
            }
            SlotState::Connected(old) => old.service.cancellation_token().cancel(),
            _ => {}
        }
        let result = tokio::time::timeout(CONNECT_TIMEOUT, self.mcp_connect(row))
            .await
            .unwrap_or_else(|_| Err(format!("no answer within {}s", CONNECT_TIMEOUT.as_secs())));
        match result {
            Ok(conn) => {
                let conn = Arc::new(conn);
                *state = SlotState::Connected(conn.clone());
                Ok(conn)
            }
            Err(error) => {
                tracing::warn!(server = %row.name, %error, "MCP server connection failed");
                *state = SlotState::Failed {
                    at: Instant::now(),
                    rev: row.updated_at,
                    error: error.clone(),
                };
                Err(error)
            }
        }
    }

    async fn mcp_connect(&self, row: &ServerRow) -> std::result::Result<Conn, String> {
        let secrets: Secrets = match &row.secrets_enc {
            Some(enc) => {
                let plain = self
                    .secrets()
                    .decrypt_str(&secret_context(row.id), enc)
                    .map_err(|e| e.to_string())?;
                serde_json::from_str(&plain).unwrap_or_default()
            }
            None => Secrets::default(),
        };
        let service = match row.transport.as_str() {
            "stdio" => {
                if !self.config().allow_commands {
                    return Err("running commands is turned off on this server (start it with --allow-commands)".into());
                }
                connect_stdio(row, &secrets).await?
            }
            _ => {
                let access = self
                    .access_for(row.owner_id)
                    .await
                    .map_err(|e| e.to_string())?;
                connect_http(row, &secrets, access).await?
            }
        };
        let tools = service
            .peer()
            .list_all_tools()
            .await
            .map_err(|e| format!("listing tools failed: {e}"))?;
        let tools = tools
            .iter()
            .filter_map(|t| parse_tool(&serde_json::to_value(t).ok()?))
            .take(MAX_TOOLS_PER_SERVER)
            .collect();
        Ok(Conn {
            service,
            tools,
            rev: row.updated_at,
            broken: Default::default(),
        })
    }

    /// Tool definitions from every enabled server this user can use.
    pub(crate) async fn mcp_tool_defs(&self, ctx: &UserCtx) -> Result<Vec<ToolDef>> {
        let uid = ctx.user_id();
        let rows = self.db().read(move |c| visible(c, uid)).await?;
        let conns = futures::future::join_all(
            rows.iter()
                .filter(|r| r.enabled)
                .map(|r| async move { (r, self.mcp_conn(r, false).await) }),
        )
        .await;
        let mut defs = Vec::new();
        for (row, conn) in conns {
            let Ok(conn) = conn else { continue };
            for t in &conn.tools {
                defs.push(tool_def(row, &conn, t));
            }
        }
        Ok(defs)
    }

    // -------------------------------------------------------------- CRUD

    fn mcp_view(&self, ctx: &UserCtx, r: &ServerRow, status: McpStatus) -> McpServer {
        let can_edit = match r.owner_id {
            Some(o) => o == ctx.user_id(),
            None => ctx.is_admin(),
        };
        McpServer {
            id: r.id,
            name: r.name.clone(),
            transport: r.transport.clone(),
            url: r.url.clone().filter(|_| can_edit),
            command: r.command.clone().filter(|_| can_edit),
            args: if can_edit { r.args.clone() } else { Vec::new() },
            secret_keys: if can_edit {
                r.secret_keys.clone()
            } else {
                Vec::new()
            },
            enabled: r.enabled,
            shared: r.owner_id.is_none(),
            can_edit,
            status,
        }
    }

    async fn mcp_status(&self, r: &ServerRow) -> McpStatus {
        let slot = self.mcp().slot(r.id);
        let state = slot.lock().await;
        McpManager::status_now(&state, r)
    }

    pub async fn list_mcp_servers(&self, ctx: &UserCtx) -> Result<Vec<McpServer>> {
        let uid = ctx.user_id();
        let rows = self.db().read(move |c| visible(c, uid)).await?;
        let mut out = Vec::new();
        for r in &rows {
            out.push(self.mcp_view(ctx, r, self.mcp_status(r).await));
        }
        Ok(out)
    }

    /// Load a server the user may edit.
    async fn editable_mcp(&self, ctx: &UserCtx, id: Uuid) -> Result<ServerRow> {
        let r = self
            .db()
            .read(move |c| get_row(c, id))
            .await?
            .ok_or(Error::NotFound)?;
        match r.owner_id {
            Some(o) if o == ctx.user_id() => Ok(r),
            None if ctx.is_admin() => Ok(r),
            None => Err(Error::Forbidden),
            Some(_) => Err(Error::NotFound),
        }
    }

    /// Add a server. It is connected first; a server that can't be reached
    /// (or offers no usable tools) is not saved.
    pub async fn create_mcp_server(
        &self,
        ctx: &UserCtx,
        input: McpServerInput,
    ) -> Result<McpServer> {
        self.save_mcp(ctx, None, input).await
    }

    pub async fn update_mcp_server(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        input: McpServerInput,
    ) -> Result<McpServer> {
        let existing = self.editable_mcp(ctx, id).await?;
        self.save_mcp(ctx, Some(existing), input).await
    }

    async fn save_mcp(
        &self,
        ctx: &UserCtx,
        existing: Option<ServerRow>,
        input: McpServerInput,
    ) -> Result<McpServer> {
        let name = input.name.trim().to_ascii_lowercase();
        if !valid_server_name(&name) {
            return Err(Error::invalid(
                "name must be 1-24 characters: lowercase letters, digits, - or _, starting with a letter or digit",
            ));
        }
        let shared = match input.transport.as_str() {
            "stdio" => {
                ctx.require_admin()?;
                if !self.config().allow_commands {
                    return Err(Error::invalid(
                        "running commands is turned off on this server; the operator must start it with --allow-commands",
                    ));
                }
                true
            }
            "http" => {
                if input.shared {
                    ctx.require_admin()?;
                } else {
                    self.require_network_tools(ctx).await?;
                }
                input.shared
            }
            _ => return Err(Error::invalid("transport must be \"http\" or \"stdio\"")),
        };
        // Keep ownership on update (an admin's personal server stays personal).
        let owner = match &existing {
            Some(e) => e.owner_id,
            None if shared => None,
            None => Some(ctx.user_id()),
        };
        if input.transport == "stdio" && owner.is_some() {
            return Err(Error::invalid("command MCP servers must be server-wide"));
        }
        let (url, command, args) = if input.transport == "http" {
            let raw = input.url.as_deref().map(str::trim).unwrap_or_default();
            let url = reqwest::Url::parse(raw)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
                .ok_or_else(|| Error::invalid("url must be an http(s) URL"))?;
            let access = self.access_for(owner).await?;
            torg_net::check_url(&url, access).map_err(|e| Error::invalid(e.to_string()))?;
            (Some(url.to_string()), None, Vec::new())
        } else {
            let cmd = input.command.as_deref().map(str::trim).unwrap_or_default();
            if cmd.is_empty() {
                return Err(Error::invalid("command is required"));
            }
            if input.args.len() > 64 || input.args.iter().any(|a| a.len() > 4096) {
                return Err(Error::invalid("too many or too long arguments"));
            }
            (None, Some(cmd.to_owned()), input.args.clone())
        };
        let id = existing.as_ref().map(|e| e.id).unwrap_or_else(Uuid::now_v7);
        // Secrets: replace if given, otherwise keep (the kind of secret follows the transport).
        let (secrets_enc, secret_keys) = match input.secrets {
            Some(map) => {
                let mut map: HashMap<String, String> = map
                    .into_iter()
                    .map(|(k, v)| (k.trim().to_owned(), v))
                    .filter(|(k, _)| !k.is_empty())
                    .collect();
                for k in map.keys() {
                    let ok = if input.transport == "http" {
                        reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_ok()
                    } else {
                        k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    };
                    if !ok {
                        return Err(Error::invalid(format!("{k:?} is not a valid name")));
                    }
                }
                let s = if input.transport == "http" {
                    Secrets {
                        headers: std::mem::take(&mut map),
                        env: HashMap::new(),
                    }
                } else {
                    Secrets {
                        headers: HashMap::new(),
                        env: std::mem::take(&mut map),
                    }
                };
                let mut keys: Vec<String> = s.headers.keys().chain(s.env.keys()).cloned().collect();
                keys.sort();
                let enc = if keys.is_empty() {
                    None
                } else {
                    let json = serde_json::to_string(&s).map_err(|e| Error::Internal(e.into()))?;
                    Some(self.secrets().encrypt_str(&secret_context(id), &json)?)
                };
                (enc, keys)
            }
            None => existing
                .as_ref()
                .map(|e| (e.secrets_enc.clone(), e.secret_keys.clone()))
                .unwrap_or_default(),
        };
        let row = ServerRow {
            id,
            owner_id: owner,
            name,
            transport: input.transport.clone(),
            url,
            command,
            args,
            secrets_enc,
            secret_keys,
            enabled: input.enabled,
            updated_at: now_ms().max(existing.as_ref().map_or(0, |e| e.updated_at + 1)),
        };
        // Name clash with another server visible to the same users?
        let (rid, rname, rowner) = (row.id, row.name.clone(), row.owner_id);
        let clash = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM mcp_servers WHERE name = ?1 AND id != ?2
                     AND (owner_id IS NULL OR ?3 IS NULL OR owner_id = ?3)",
                    params![rname, rid.to_string(), rowner.map(|o| o.to_string())],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await?;
        if clash > 0 {
            return Err(Error::conflict(
                "an MCP server with this name already exists",
            ));
        }

        let status = if row.enabled {
            match self.mcp_test(&row).await {
                Ok(s) => s,
                Err(e) => return Err(Error::invalid(format!("couldn't connect: {e}"))),
            }
        } else {
            self.mcp().drop_conn(row.id).await;
            McpStatus {
                state: "disabled",
                ..Default::default()
            }
        };

        let r = row.clone();
        let is_new = existing.is_none();
        let write_res = self
            .db()
            .write(move |c| {
                let args = serde_json::to_string(&r.args).expect("strings serialize");
                let keys = serde_json::to_string(&r.secret_keys).expect("strings serialize");
                if is_new {
                    c.execute(
                        &format!("INSERT INTO mcp_servers ({COLS}, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)"),
                        params![r.id.to_string(), r.owner_id.map(|o| o.to_string()), r.name, r.transport, r.url, r.command, args, r.secrets_enc, keys, r.enabled, r.updated_at],
                    )?;
                } else {
                    c.execute(
                        "UPDATE mcp_servers SET name = ?2, transport = ?3, url = ?4, command = ?5, args = ?6,
                         secrets_enc = ?7, secret_keys = ?8, enabled = ?9, updated_at = ?10 WHERE id = ?1",
                        params![r.id.to_string(), r.name, r.transport, r.url, r.command, args, r.secrets_enc, keys, r.enabled, r.updated_at],
                    )?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = write_res {
            self.mcp().drop_conn(row.id).await;
            return Err(e);
        }
        Ok(self.mcp_view(ctx, &row, status))
    }

    /// Connect with this configuration and keep the connection on success.
    async fn mcp_test(&self, row: &ServerRow) -> std::result::Result<McpStatus, String> {
        let conn = self.mcp_conn(row, true).await;
        // Forget a failure: the row may not be saved.
        if conn.is_err() {
            self.mcp().drop_conn(row.id).await;
        }
        let conn = conn?;
        Ok(McpStatus {
            state: "connected",
            error: None,
            tools: conn.tools.iter().map(|t| t.name.clone()).collect(),
        })
    }

    pub async fn delete_mcp_server(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        self.editable_mcp(ctx, id).await?;
        self.db()
            .write(move |c| {
                c.execute("DELETE FROM mcp_servers WHERE id = ?1", [id.to_string()])?;
                Ok(())
            })
            .await?;
        self.mcp().drop_conn(id).await;
        Ok(())
    }

    /// Reconnect now (re-reads the tool list). Any user who can see the server may.
    pub async fn refresh_mcp_server(&self, ctx: &UserCtx, id: Uuid) -> Result<McpServer> {
        let uid = ctx.user_id();
        let row = self
            .db()
            .read(move |c| Ok(visible(c, uid)?.into_iter().find(|r| r.id == id)))
            .await?
            .ok_or(Error::NotFound)?;
        self.mcp().drop_conn(id).await;
        if row.enabled {
            let _ = self.mcp_conn(&row, true).await;
        }
        Ok(self.mcp_view(ctx, &row, self.mcp_status(&row).await))
    }
}

pub(crate) fn valid_server_name(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

// ------------------------------------------------------------------ transports

async fn connect_http(
    row: &ServerRow,
    secrets: &Secrets,
    access: Access,
) -> std::result::Result<Service, String> {
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

    let url = row.url.clone().ok_or("missing url")?;
    let parsed = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
    torg_net::check_url(&parsed, access).map_err(|e| e.to_string())?;
    // Headers go on the client (rmcp refuses some names, e.g. Authorization, in its own header map).
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &secrets.headers {
        let name =
            reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|e| e.to_string())?;
        let mut value = reqwest::header::HeaderValue::from_str(v)
            .map_err(|_| format!("invalid value for header {k}"))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    let builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")))
        .default_headers(headers);
    let client = if secrets.headers.is_empty() {
        torg_net::configure(builder, access, 5)
    } else {
        torg_net::configure_same_origin(builder, access, 5)
    }
    .build()
    .map_err(|e| e.to_string())?;
    let transport = StreamableHttpClientTransport::with_client(
        client,
        StreamableHttpClientTransportConfig::with_uri(url),
    );
    ().serve(transport)
        .await
        .map_err(|e| describe_init_error(&e))
}

/// A short, readable reason (rmcp's errors embed full generic type names).
fn describe_init_error(e: &(dyn std::error::Error + 'static)) -> String {
    if let Some(b) = torg_net::find_blocked(e) {
        return b.to_string();
    }
    let mut chain = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        chain.push_str(": ");
        chain.push_str(&s.to_string());
        cur = s.source();
    }
    // An HTTP status from the server says the most.
    if let Some(i) = chain.find("HTTP ")
        && chain[i + 5..].bytes().take(3).all(|b| b.is_ascii_digit())
    {
        let status: String = chain[i..]
            .chars()
            .take_while(|c| !matches!(c, ':' | '"' | ')' | '\\'))
            .collect();
        return format!("the server answered {}", status.trim());
    }
    if chain.contains("Connection refused") || chain.contains("tcp connect error") {
        return "connection refused (is the server running?)".into();
    }
    // Drop generic parameters: "Transport [a::B<c::D>]" → "Transport".
    let mut out = String::new();
    let mut depth = 0usize;
    for c in chain.chars() {
        match c {
            '[' | '<' => depth += 1,
            ']' | '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    out.chars().take(300).collect()
}

async fn connect_stdio(row: &ServerRow, secrets: &Secrets) -> std::result::Result<Service, String> {
    use rmcp::transport::TokioChildProcess;
    use tokio::io::AsyncBufReadExt;

    let command = row.command.clone().ok_or("missing command")?;
    let mut cmd = tokio::process::Command::new(&command);
    cmd.args(&row.args);
    // A minimal environment: the server's own secrets don't leak into tools.
    cmd.env_clear();
    for k in [
        "PATH",
        "HOME",
        "LANG",
        "TMPDIR",
        "USER",
        "SYSTEMROOT",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    cmd.envs(&secrets.env);
    let (proc, stderr) = TokioChildProcess::builder(cmd)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start {command:?}: {e}"))?;
    // Keep the last lines of stderr for error messages and the log.
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        let name = row.name.clone();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(server = %name, "mcp stderr: {line}");
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                if t.len() == STDERR_LINES {
                    t.pop_front();
                }
                t.push_back(line.chars().take(500).collect());
            }
        });
    }
    match ().serve(proc).await {
        Ok(s) => Ok(s),
        Err(e) => {
            // Give stderr a moment to arrive.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let t = tail.lock().unwrap_or_else(|e| e.into_inner());
            let mut msg = describe_init_error(&e);
            if let Some(last) = t.iter().rev().find(|l| !l.trim().is_empty()) {
                msg.push_str(&format!(" (stderr: {last})"));
            }
            Err(msg)
        }
    }
}

// ------------------------------------------------------------------ tools

fn parse_tool(v: &Value) -> Option<RemoteTool> {
    let name = v.get("name")?.as_str()?.to_owned();
    let mut schema = v.get("inputSchema").cloned().unwrap_or_else(|| json!({}));
    if !schema.is_object() {
        schema = json!({});
    }
    if schema.get("type").is_none() {
        schema["type"] = json!("object");
    }
    if schema.get("properties").is_none() {
        schema["properties"] = json!({});
    }
    let ann = v.get("annotations");
    Some(RemoteTool {
        title: v
            .get("title")
            .or_else(|| ann.and_then(|a| a.get("title")))
            .and_then(Value::as_str)
            .map(str::to_owned),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(2000)
            .collect(),
        read_only: ann
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        input_schema: schema,
        name,
    })
}

/// `{server}_{tool}`, made safe for model APIs; long names get a hash suffix.
fn local_name(server: &str, tool: &str) -> String {
    let clean: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let full = format!("{server}_{clean}");
    if valid_tool_name(&full) {
        return full;
    }
    let hash = Sha256::digest(tool.as_bytes());
    let suffix: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
    let keep = 64 - suffix.len() - 1;
    format!("{}_{suffix}", &full[..keep.min(full.len())])
}

fn tool_def(row: &ServerRow, conn: &Arc<Conn>, t: &RemoteTool) -> ToolDef {
    let spec = ToolSpec {
        name: local_name(&row.name, &t.name),
        description: format!("[{} MCP server] {}", row.name, t.description),
        parameters: t.input_schema.clone(),
    };
    let tool = Arc::new(McpTool {
        conn: conn.clone(),
        server_name: row.name.clone(),
        remote_name: t.name.clone(),
        spec: spec.clone(),
    });
    ToolDef {
        title: format!(
            "{}: {}",
            row.name,
            t.title.clone().unwrap_or_else(|| t.name.clone())
        ),
        spec,
        tool,
        source: ToolSource::Mcp {
            server_id: row.id,
            server: row.name.clone(),
        },
        // Read-only tools (by the server's own description) run without asking.
        default_confirm: !t.read_only,
        confirm_locked: false,
    }
}

struct McpTool {
    conn: Arc<Conn>,
    server_name: String,
    remote_name: String,
    spec: ToolSpec,
}

fn summarize_mcp_args(args: &Value) -> String {
    let Some(map) = args.as_object() else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    for (k, v) in map {
        let mut s = match v {
            Value::String(s) => format!("{s:?}"),
            other => other.to_string(),
        };
        if s.chars().count() > 60 {
            s = format!("{}…", s.chars().take(60).collect::<String>());
        }
        parts.push(format!("{k}={s}"));
    }
    let mut out = parts.join(", ");
    if out.chars().count() > 240 {
        out = format!("{}…", out.chars().take(240).collect::<String>());
    }
    out
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn describe<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        let args_summary = summarize_mcp_args(args);
        let summary = if args_summary.is_empty() {
            format!("{} · {}", self.server_name, self.remote_name)
        } else {
            format!(
                "{} · {}({args_summary})",
                self.server_name, self.remote_name
            )
        };
        Box::pin(async move { Some(summary) })
    }

    fn call<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let params =
                serde_json::from_value(json!({ "name": self.remote_name, "arguments": args }))
                    .map_err(|e| e.to_string())?;
            let result = match self.conn.service.peer().call_tool(params).await {
                Ok(r) => r,
                Err(e) => {
                    self.conn
                        .broken
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    return Err(format!("MCP server error: {e}"));
                }
            };
            let v = serde_json::to_value(&result).map_err(|e| e.to_string())?;
            let text = render_result(&v);
            if v.get("isError").and_then(Value::as_bool) == Some(true) {
                Err(text)
            } else {
                Ok(Value::String(text))
            }
        }
        .boxed()
    }
}

/// Text for the model: text blocks joined; other content summarized.
fn render_result(v: &Value) -> String {
    let mut parts = Vec::new();
    for block in v
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            ),
            Some("resource") => {
                let r = block.get("resource");
                match r.and_then(|r| r.get("text")).and_then(Value::as_str) {
                    Some(t) => parts.push(t.to_owned()),
                    None => parts.push(format!(
                        "[resource {}]",
                        r.and_then(|r| r.get("uri"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    )),
                }
            }
            Some("resource_link") => parts.push(format!(
                "[link {}]",
                block.get("uri").and_then(Value::as_str).unwrap_or("")
            )),
            Some(other) => parts.push(format!("[{other} content omitted]")),
            None => {}
        }
    }
    if parts.is_empty()
        && let Some(s) = v.get("structuredContent")
    {
        return s.to_string();
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names_are_valid_and_stable() {
        assert_eq!(local_name("files", "read_file"), "files_read_file");
        assert_eq!(local_name("gh", "repo.search"), "gh_repo_search");
        let long = local_name("server", &"x".repeat(100));
        assert!(valid_tool_name(&long) && long.len() == 64, "{long}");
        assert_eq!(long, local_name("server", &"x".repeat(100)));
        assert_ne!(
            local_name("s", &"x".repeat(100)),
            local_name("s", &format!("{}y", "x".repeat(99)))
        );
    }

    #[test]
    fn server_names() {
        assert!(valid_server_name("files"));
        assert!(valid_server_name("my-tools_2"));
        assert!(!valid_server_name("-x"));
        assert!(!valid_server_name("Files"));
        assert!(!valid_server_name(""));
        assert!(!valid_server_name(&"a".repeat(25)));
    }

    #[test]
    fn results_are_rendered_as_text() {
        let v = json!({ "content": [
            { "type": "text", "text": "hello" },
            { "type": "image", "data": "...", "mimeType": "image/png" },
            { "type": "resource", "resource": { "uri": "file:///a", "text": "body" } }
        ]});
        assert_eq!(render_result(&v), "hello\n[image content omitted]\nbody");
        assert_eq!(
            render_result(&json!({ "content": [], "structuredContent": { "a": 1 } })),
            r#"{"a":1}"#
        );
    }

    #[test]
    fn tool_schemas_are_normalized() {
        let t =
            parse_tool(&json!({ "name": "x", "annotations": { "readOnlyHint": true } })).unwrap();
        assert!(t.read_only);
        assert_eq!(
            t.input_schema,
            json!({ "type": "object", "properties": {} })
        );
        assert!(!parse_tool(&json!({ "name": "y" })).unwrap().read_only);
    }

    // ---- against the independent fixture server (tests/fixtures/mcp_server.py)

    use crate::testutil::{self, login};
    use crate::{AdminCtx, CoreConfig, Role};

    fn fixture() -> String {
        format!(
            "{}/tests/fixtures/mcp_server.py",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    fn have_python() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok()
    }

    fn stdio_input(name: &str) -> McpServerInput {
        McpServerInput {
            name: name.into(),
            transport: "stdio".into(),
            url: None,
            command: Some("python3".into()),
            args: vec![fixture()],
            secrets: Some(HashMap::from([("FIXTURE_TOKEN".into(), "x".into())])),
            enabled: true,
            shared: true,
        }
    }

    async fn run(core: &Core, ctx: &UserCtx, name: &str, args: &str) -> (bool, String) {
        let reg = core.tool_registry(ctx).await.unwrap();
        let tz = jiff::tz::TimeZone::UTC;
        let cx = ToolCx {
            core,
            user: ctx,
            tz: &tz,
            vision: false,
        };
        reg.run(
            &cx,
            &torg_providers::ToolCall {
                id: "1".into(),
                name: name.into(),
                arguments: args.into(),
            },
        )
        .await
    }

    #[tokio::test]
    async fn stdio_servers_need_the_operator_switch_and_an_admin() {
        let core = testutil::core().await;
        let admin = login(&core, "root", Role::Admin).await;
        let err = core
            .create_mcp_server(&admin, stdio_input("fx"))
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("--allow-commands"), "{err}");

        let core = testutil::core_with(CoreConfig {
            allow_commands: true,
            ..Default::default()
        })
        .await;
        let alice = login(&core, "alice", Role::User).await;
        assert!(matches!(
            core.create_mcp_server(&alice, stdio_input("fx")).await,
            Err(Error::Forbidden)
        ));
    }

    #[tokio::test]
    async fn stdio_server_tools_work_for_every_user() {
        if !have_python() {
            return;
        }
        let core = testutil::core_with(CoreConfig {
            allow_commands: true,
            ..Default::default()
        })
        .await;
        let admin = login(&core, "root", Role::Admin).await;
        let s = core
            .create_mcp_server(&admin, stdio_input("fx"))
            .await
            .unwrap();
        assert_eq!(s.status.state, "connected", "{:?}", s.status);
        assert_eq!(s.status.tools, ["echo", "write", "notes", "fail"]);
        assert_eq!(s.secret_keys, ["FIXTURE_TOKEN"]);

        let alice = login(&core, "alice", Role::User).await;
        let tools = core.list_tools(&alice).await.unwrap();
        let get = |n: &str| {
            tools
                .iter()
                .find(|t| t.name == n)
                .unwrap_or_else(|| panic!("{n} missing"))
        };
        assert!(
            !get("fx_echo").confirm,
            "read-only tools run without asking"
        );
        assert!(get("fx_write").confirm, "other MCP tools ask first");
        assert_eq!(get("fx_echo").title, "fx: echo");

        assert_eq!(
            run(&core, &alice, "fx_echo", r#"{"text":"hi"}"#).await,
            (true, "echo: hi".into())
        );
        let (ok, msg) = run(&core, &alice, "fx_fail", "{}").await;
        assert!(!ok && msg.contains("it broke"), "{msg}");

        // Users see the server but not its command or secrets, and can't edit it.
        let seen = core.list_mcp_servers(&alice).await.unwrap();
        assert!(
            seen[0].shared
                && !seen[0].can_edit
                && seen[0].command.is_none()
                && seen[0].secret_keys.is_empty()
        );
        assert!(matches!(
            core.delete_mcp_server(&alice, s.id).await,
            Err(Error::Forbidden)
        ));

        // Disabling removes the tools.
        let mut input = stdio_input("fx");
        input.enabled = false;
        input.secrets = None;
        core.update_mcp_server(&admin, s.id, input).await.unwrap();
        assert!(
            !core
                .list_tools(&alice)
                .await
                .unwrap()
                .iter()
                .any(|t| t.name.starts_with("fx_"))
        );
        core.delete_mcp_server(&admin, s.id).await.unwrap();
        assert!(core.list_mcp_servers(&alice).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn broken_commands_are_reported_and_not_saved() {
        let core = testutil::core_with(CoreConfig {
            allow_commands: true,
            ..Default::default()
        })
        .await;
        let admin = login(&core, "root", Role::Admin).await;
        let mut input = stdio_input("bad");
        input.command = Some("/nonexistent/mcp-server".into());
        let err = core.create_mcp_server(&admin, input).await.err().unwrap();
        assert!(err.to_string().contains("couldn't start"), "{err}");
        assert!(core.list_mcp_servers(&admin).await.unwrap().is_empty());
    }

    struct HttpFixture(std::process::Child, u16);

    impl Drop for HttpFixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    async fn http_fixture() -> Option<HttpFixture> {
        if !have_python() {
            return None;
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .ok()?
            .local_addr()
            .ok()?
            .port();
        let child = std::process::Command::new("python3")
            .args([fixture(), "--http".into(), port.to_string()])
            .stdout(std::process::Stdio::null())
            .spawn()
            .ok()?;
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                return Some(HttpFixture(child, port));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        None
    }

    fn http_input(port: u16, token: &str) -> McpServerInput {
        McpServerInput {
            name: "web".into(),
            transport: "http".into(),
            url: Some(format!("http://127.0.0.1:{port}/mcp")),
            command: None,
            args: vec![],
            secrets: Some(HashMap::from([(
                "Authorization".into(),
                format!("Bearer {token}"),
            )])),
            enabled: true,
            shared: false,
        }
    }

    #[tokio::test]
    async fn personal_http_servers() {
        let Some(fx) = http_fixture().await else {
            eprintln!("SKIPPED: fixture unavailable");
            return;
        };
        eprintln!("fixture on port {}", fx.1);
        let core = testutil::core().await;
        let alice = login(&core, "alice", Role::User).await;
        let bob = login(&core, "bob", Role::User).await;

        // Loopback is off-limits to regular users until an admin allows it.
        let err = core
            .create_mcp_server(&alice, http_input(fx.1, "t0k"))
            .await
            .err()
            .unwrap();
        assert!(
            err.to_string().contains("private or local network"),
            "{err}"
        );
        core.set_network_policy(
            &AdminCtx::local_operator(),
            crate::netpolicy::NetworkPolicy {
                allow_user_private_urls: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Wrong token: refused, not saved.
        let err = core
            .create_mcp_server(&alice, http_input(fx.1, "nope"))
            .await
            .err()
            .unwrap();
        assert!(
            err.to_string()
                .contains("couldn't connect: the server answered HTTP 401"),
            "{err}"
        );

        let s = core
            .create_mcp_server(&alice, http_input(fx.1, "t0k"))
            .await
            .unwrap();
        assert_eq!(s.status.state, "connected");
        assert!(!s.shared && s.can_edit);
        assert_eq!(s.secret_keys, ["Authorization"]);

        assert_eq!(
            run(&core, &alice, "web_write", r#"{"text":"milk"}"#).await,
            (true, "stored".into())
        );
        assert_eq!(
            run(&core, &alice, "web_notes", "{}").await,
            (true, r#"["milk"]"#.into())
        );
        // Bob neither sees the server nor gets its tools.
        assert!(core.list_mcp_servers(&bob).await.unwrap().is_empty());
        assert!(
            !core
                .list_tools(&bob)
                .await
                .unwrap()
                .iter()
                .any(|t| t.name.starts_with("web_"))
        );
        assert!(matches!(
            core.delete_mcp_server(&bob, s.id).await,
            Err(Error::NotFound)
        ));

        // Admin can stop users adding network tools.
        core.set_network_policy(
            &AdminCtx::local_operator(),
            crate::netpolicy::NetworkPolicy {
                allow_user_private_urls: true,
                allow_user_network_tools: false,
            },
        )
        .await
        .unwrap();
        let mut again = http_input(fx.1, "t0k");
        again.name = "web2".into();
        assert!(matches!(
            core.create_mcp_server(&bob, again).await,
            Err(Error::Forbidden)
        ));

        // The server going away: the call fails, the next turn reconnects (and fails cleanly).
        drop(fx);
        let (ok, _) = run(&core, &alice, "web_notes", "{}").await;
        assert!(!ok);
        let s = core.refresh_mcp_server(&alice, s.id).await.unwrap();
        assert_eq!(s.status.state, "error", "{:?}", s.status);
    }

    #[test]
    fn summarizes_mcp_arguments_compactly() {
        assert_eq!(summarize_mcp_args(&json!({})), "");
        assert_eq!(
            summarize_mcp_args(&json!({ "query": "flights", "limit": 5 })),
            "limit=5, query=\"flights\""
        );
        let long = "x".repeat(120);
        let s = summarize_mcp_args(&json!({ "text": long }));
        assert!(s.ends_with('…') && s.len() < 80, "{s}");
    }
}
