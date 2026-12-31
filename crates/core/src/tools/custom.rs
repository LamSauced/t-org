//! Custom tools defined in settings.
//!
//! - **HTTP tools** (any user, unless an admin turned that off): a request
//!   template. `{param}` placeholders in the URL path or query are replaced by
//!   the percent-encoded argument; arguments not used in the URL go in the
//!   query string (GET, DELETE) or a JSON body (POST, PUT, PATCH). URLs follow
//!   the network policy. GET tools run without asking by default; others ask.
//! - **Shell tools** (admins only, server-wide, needs `--allow-commands`): a
//!   program and its argument list. No shell is involved: each `{param}` is
//!   substituted inside its own argument, so a value can't add arguments or
//!   chain commands. Values starting with `-` are refused (no option
//!   injection). Shell tools always ask before running.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_net::Access;
use torg_providers::ToolSpec;
use uuid::Uuid;

use super::{Tool, ToolCx, ToolDef, ToolRegistry, ToolSource, valid_tool_name};
use crate::auth::UserCtx;
use crate::db::{now_ms, opt_uuid_at, uuid_at};
use crate::{Core, Error, Result};

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_SHELL_OUTPUT: usize = 64 * 1024;
const MAX_PARAMS: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    /// "string", "number", "integer" or "boolean".
    #[serde(rename = "type", default = "string_type")]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

fn string_type() -> String {
    "string".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HttpSpec {
    #[serde(default = "get")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub params: Vec<Param>,
    /// Non-secret headers (secret ones are stored encrypted separately).
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

fn get() -> String {
    "GET".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShellSpec {
    /// Program followed by its arguments; `{param}` placeholders allowed in arguments.
    pub argv: Vec<String>,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default = "thirty")]
    pub timeout_secs: u64,
}

fn thirty() -> u64 {
    30
}

#[derive(Debug, Clone, Deserialize)]
pub struct CustomToolInput {
    pub name: String,
    pub description: String,
    /// "http" or "shell".
    pub kind: String,
    #[serde(default)]
    pub http: Option<HttpSpec>,
    #[serde(default)]
    pub shell: Option<ShellSpec>,
    /// Secret headers for HTTP tools; `None` keeps what is stored.
    #[serde(default)]
    pub secret_headers: Option<HashMap<String, String>>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Server-wide (admins only). Shell tools always are.
    #[serde(default)]
    pub shared: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomTool {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub kind: String,
    /// The definition; hidden from users who can't edit the tool.
    pub spec: Option<Value>,
    pub secret_keys: Vec<String>,
    pub enabled: bool,
    pub shared: bool,
    pub can_edit: bool,
}

// ------------------------------------------------------------------ storage

#[derive(Debug, Clone)]
struct Row {
    id: Uuid,
    owner_id: Option<Uuid>,
    name: String,
    kind: String,
    description: String,
    spec: Value,
    secrets_enc: Option<Vec<u8>>,
    secret_keys: Vec<String>,
    enabled: bool,
}

const COLS: &str = "id, owner_id, name, kind, description, spec, secrets_enc, secret_keys, enabled";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: uuid_at(r, 0)?,
        owner_id: opt_uuid_at(r, 1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        description: r.get(4)?,
        spec: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or(Value::Null),
        secrets_enc: r.get(6)?,
        secret_keys: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
        enabled: r.get(8)?,
    })
}

fn visible(conn: &Connection, user: Uuid) -> Result<Vec<Row>> {
    let mut st = conn.prepare(&format!(
        "SELECT {COLS} FROM custom_tools WHERE owner_id IS NULL OR owner_id = ?1
         ORDER BY owner_id IS NOT NULL, name"
    ))?;
    let rows = st.query_map([user.to_string()], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn secret_context(id: Uuid) -> String {
    format!("custom-tool:{id}")
}

// ------------------------------------------------------------------ validation

fn check_params(params: &[Param]) -> Result<()> {
    if params.len() > MAX_PARAMS {
        return Err(Error::invalid(format!("at most {MAX_PARAMS} parameters")));
    }
    let mut seen = std::collections::HashSet::new();
    for p in params {
        let ok = (1..=64).contains(&p.name.len())
            && p.name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !p.name.as_bytes()[0].is_ascii_digit();
        if !ok {
            return Err(Error::invalid(format!(
                "parameter name {:?} must be letters, digits and _",
                p.name
            )));
        }
        if !matches!(p.kind.as_str(), "string" | "number" | "integer" | "boolean") {
            return Err(Error::invalid(format!(
                "parameter {:?}: unknown type {:?}",
                p.name, p.kind
            )));
        }
        if !seen.insert(&p.name) {
            return Err(Error::invalid(format!(
                "parameter {:?} is listed twice",
                p.name
            )));
        }
    }
    Ok(())
}

/// Placeholders used in a template string.
fn placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                out.push(after[..j].to_owned());
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

fn check_placeholders(template: &str, params: &[Param]) -> Result<()> {
    for ph in placeholders(template) {
        if !params.iter().any(|p| p.name == ph) {
            return Err(Error::invalid(format!("{{{ph}}} is not a parameter")));
        }
    }
    Ok(())
}

fn check_http(spec: &mut HttpSpec, access: Access) -> Result<()> {
    spec.method = spec.method.trim().to_ascii_uppercase();
    if !matches!(
        spec.method.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(Error::invalid(
            "method must be GET, POST, PUT, PATCH or DELETE",
        ));
    }
    check_params(&spec.params)?;
    spec.url = spec.url.trim().to_owned();
    // The scheme and host are fixed: placeholders only after them.
    let (scheme, rest) = spec
        .url
        .split_once("://")
        .ok_or_else(|| Error::invalid("url must be an http(s) URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('{') || !matches!(scheme, "http" | "https") {
        return Err(Error::invalid(
            "url must be http(s) with a fixed host (placeholders only in the path or query)",
        ));
    }
    check_placeholders(&spec.url, &spec.params)?;
    let sample = fill_url(&spec.url, &HashMap::new());
    let url = reqwest::Url::parse(&sample).map_err(|e| Error::invalid(format!("url: {e}")))?;
    torg_net::check_url(&url, access).map_err(|e| Error::invalid(e.to_string()))?;
    for (k, v) in &spec.headers {
        reqwest::header::HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| Error::invalid(format!("{k:?} is not a valid header name")))?;
        reqwest::header::HeaderValue::from_str(v)
            .map_err(|_| Error::invalid(format!("invalid value for header {k}")))?;
    }
    Ok(())
}

fn check_shell(spec: &ShellSpec) -> Result<()> {
    check_params(&spec.params)?;
    let Some(program) = spec.argv.first() else {
        return Err(Error::invalid("argv needs at least the program"));
    };
    if program.trim().is_empty() || program.contains('{') {
        return Err(Error::invalid(
            "the program must be fixed (no placeholders)",
        ));
    }
    if spec.argv.len() > 64 {
        return Err(Error::invalid("too many arguments"));
    }
    for a in &spec.argv[1..] {
        check_placeholders(a, &spec.params)?;
    }
    if !(1..=300).contains(&spec.timeout_secs) {
        return Err(Error::invalid("timeout_secs must be 1-300"));
    }
    Ok(())
}

// ------------------------------------------------------------------ running

/// Argument values as strings, checked against the parameter list.
fn arg_values(
    params: &[Param],
    args: &Value,
) -> std::result::Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    for p in params {
        match args.get(&p.name) {
            None | Some(Value::Null) => {
                if p.required {
                    return Err(format!("{} is required", p.name));
                }
            }
            Some(v) => {
                let s = match (p.kind.as_str(), v) {
                    ("string", Value::String(s)) => s.clone(),
                    ("number", Value::Number(n)) => n.to_string(),
                    ("integer", Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
                    ("boolean", Value::Bool(b)) => b.to_string(),
                    _ => return Err(format!("{} must be a {}", p.name, p.kind)),
                };
                if s.contains('\0') {
                    return Err(format!("{} contains a NUL character", p.name));
                }
                out.insert(p.name.clone(), s);
            }
        }
    }
    Ok(out)
}

/// Replace `{name}` with the percent-encoded value ("" when absent).
fn fill_url(template: &str, values: &HashMap<String, String>) -> String {
    fill(template, values, percent_encode)
}

/// One pass, so a value containing `{other}` is never substituted again.
fn fill(template: &str, values: &HashMap<String, String>, enc: fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                let v = values.get(&after[..j]).map(String::as_str).unwrap_or("");
                out.push_str(&enc(v));
                rest = &after[j + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn fill_arg(template: &str, values: &HashMap<String, String>) -> String {
    fill(template, values, str::to_owned)
}

fn http_client(access: Access, same_origin: bool) -> &'static reqwest::Client {
    use std::sync::OnceLock;
    static OPEN: OnceLock<reqwest::Client> = OnceLock::new();
    static PUBLIC: OnceLock<reqwest::Client> = OnceLock::new();
    static OPEN_SAME_ORIGIN: OnceLock<reqwest::Client> = OnceLock::new();
    static PUBLIC_SAME_ORIGIN: OnceLock<reqwest::Client> = OnceLock::new();
    let cell = match (access, same_origin) {
        (Access::Any, false) => &OPEN,
        (Access::PublicOnly, false) => &PUBLIC,
        (Access::Any, true) => &OPEN_SAME_ORIGIN,
        (Access::PublicOnly, true) => &PUBLIC_SAME_ORIGIN,
    };
    cell.get_or_init(|| {
        let b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(HTTP_TIMEOUT)
            .user_agent(concat!("t-org/", env!("CARGO_PKG_VERSION")));
        let b = if same_origin {
            torg_net::configure_same_origin(b, access, 5)
        } else {
            torg_net::configure(b, access, 5)
        };
        b.build().expect("HTTP client configuration is valid")
    })
}

struct HttpTool {
    spec: ToolSpec,
    http: HttpSpec,
    secret_headers: HashMap<String, String>,
    access: Access,
}

impl HttpTool {
    async fn run(&self, args: Value) -> std::result::Result<Value, String> {
        let values = arg_values(&self.http.params, &args)?;
        let used = placeholders(&self.http.url);
        let rest: serde_json::Map<String, Value> = self
            .http
            .params
            .iter()
            .filter(|p| !used.contains(&p.name))
            .filter_map(|p| {
                args.get(&p.name)
                    .filter(|v| !v.is_null())
                    .map(|v| (p.name.clone(), v.clone()))
            })
            .collect();
        let mut url =
            reqwest::Url::parse(&fill_url(&self.http.url, &values)).map_err(|e| e.to_string())?;
        torg_net::check_url(&url, self.access).map_err(|e| e.to_string())?;
        let method =
            reqwest::Method::from_bytes(self.http.method.as_bytes()).map_err(|e| e.to_string())?;
        let body_method = matches!(self.http.method.as_str(), "POST" | "PUT" | "PATCH");
        if !body_method && !rest.is_empty() {
            let mut q = url.query_pairs_mut();
            for (k, v) in &rest {
                q.append_pair(k, &values.get(k).cloned().unwrap_or_else(|| v.to_string()));
            }
        }
        let mut req =
            http_client(self.access, !self.secret_headers.is_empty()).request(method, url);
        for (k, v) in self.http.headers.iter().chain(&self.secret_headers) {
            req = req.header(k, v);
        }
        if body_method {
            req = req.json(&Value::Object(rest));
        }
        let mut resp = req
            .send()
            .await
            .map_err(|e| match torg_net::find_blocked(&e) {
                Some(b) => b.to_string(),
                None => format!("request failed: {e}"),
            })?;
        let status = resp.status();
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_RESPONSE_BYTES {
                body.truncate(MAX_RESPONSE_BYTES);
                break;
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        if status.is_success() {
            Ok(Value::String(if text.is_empty() {
                format!("HTTP {}", status.as_u16())
            } else {
                text
            }))
        } else {
            Err(format!(
                "HTTP {}: {}",
                status.as_u16(),
                text.chars().take(2000).collect::<String>()
            ))
        }
    }
}

impl Tool for HttpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }
    fn describe<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        let url = match arg_values(&self.http.params, args) {
            Ok(values) => fill_url(&self.http.url, &values),
            Err(_) => self.http.url.clone(),
        };
        let summary = format!("{} {url}", self.http.method);
        Box::pin(async move { Some(summary) })
    }
    fn call<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        self.run(args).boxed()
    }
}

struct ShellTool {
    spec: ToolSpec,
    shell: ShellSpec,
}

impl ShellTool {
    async fn run(&self, args: Value) -> std::result::Result<Value, String> {
        let values = arg_values(&self.shell.params, &args)?;
        if let Some((k, _)) = values.iter().find(|(_, v)| v.starts_with('-')) {
            return Err(format!("{k} may not start with \"-\""));
        }
        let mut cmd = tokio::process::Command::new(&self.shell.argv[0]);
        cmd.args(self.shell.argv[1..].iter().map(|a| fill_arg(a, &values)));
        cmd.env_clear();
        for k in ["PATH", "HOME", "LANG", "TMPDIR", "SYSTEMROOT"] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("couldn't run {:?}: {e}", self.shell.argv[0]))?;
        let limit = (MAX_SHELL_OUTPUT + 1) as u64;
        async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(
            pipe: Option<R>,
            limit: u64,
        ) -> Vec<u8> {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::new();
            if let Some(p) = pipe {
                let _ = p.take(limit).read_to_end(&mut buf).await;
            }
            buf
        }
        let (stdout_raw, stderr_raw, status) =
            tokio::time::timeout(Duration::from_secs(self.shell.timeout_secs), async {
                let (out_buf, err_buf, status) = tokio::join!(
                    read_pipe(child.stdout.take(), limit),
                    read_pipe(child.stderr.take(), limit),
                    child.wait(),
                );
                status.map(|st| (out_buf, err_buf, st))
            })
            .await
            .map_err(|_| {
                let _ = child.start_kill();
                format!("timed out after {}s", self.shell.timeout_secs)
            })?
            .map_err(|e| format!("couldn't run {:?}: {e}", self.shell.argv[0]))?;
        let cap = |b: &[u8]| {
            let s = String::from_utf8_lossy(&b[..b.len().min(MAX_SHELL_OUTPUT)]).into_owned();
            if b.len() > MAX_SHELL_OUTPUT {
                format!("{s}\n…(truncated)")
            } else {
                s
            }
        };
        let (stdout, stderr) = (cap(&stdout_raw), cap(&stderr_raw));
        let code = status.code();
        if status.success() {
            Ok(Value::String(if stderr.trim().is_empty() {
                stdout
            } else {
                format!("{stdout}\n[stderr]\n{stderr}")
            }))
        } else {
            Err(format!(
                "exit status {}\n{stdout}\n[stderr]\n{stderr}",
                code.map_or("unknown (signal)".into(), |c| c.to_string())
            ))
        }
    }
}

impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }
    fn describe<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        let parts: Vec<String> = match arg_values(&self.shell.params, args) {
            Ok(values) => self
                .shell
                .argv
                .iter()
                .map(|a| fill_arg(a, &values))
                .collect(),
            Err(_) => self.shell.argv.clone(),
        };
        let mut cmd = parts.join(" ");
        if cmd.chars().count() > 200 {
            cmd = format!("{}…", cmd.chars().take(200).collect::<String>());
        }
        Box::pin(async move { Some(format!("Run `{cmd}`")) })
    }
    fn call<'a>(
        &'a self,
        _cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        self.run(args).boxed()
    }
}

fn schema(params: &[Param]) -> Value {
    let props: serde_json::Map<String, Value> = params
        .iter()
        .map(|p| {
            let mut v = json!({ "type": p.kind });
            if !p.description.is_empty() {
                v["description"] = json!(p.description);
            }
            (p.name.clone(), v)
        })
        .collect();
    let required: Vec<&str> = params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name.as_str())
        .collect();
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

// ------------------------------------------------------------------ registry

impl Core {
    /// Build a runnable tool from a stored row.
    async fn build_custom(&self, r: &Row) -> Result<Option<ToolDef>> {
        let source = ToolSource::Custom {
            id: r.id,
            tool_kind: r.kind.clone(),
        };
        match r.kind.as_str() {
            "http" => {
                let Ok(http) = serde_json::from_value::<HttpSpec>(r.spec.clone()) else {
                    return Ok(None);
                };
                let secret_headers = match &r.secrets_enc {
                    Some(enc) => serde_json::from_str(
                        &self.secrets().decrypt_str(&secret_context(r.id), enc)?,
                    )
                    .unwrap_or_default(),
                    None => HashMap::new(),
                };
                let spec = ToolSpec {
                    name: r.name.clone(),
                    description: r.description.clone(),
                    parameters: schema(&http.params),
                };
                let confirm = http.method != "GET";
                let tool = HttpTool {
                    spec,
                    access: self.access_for(r.owner_id).await?,
                    http,
                    secret_headers,
                };
                Ok(Some(ToolDef::new(Arc::new(tool), source, confirm)))
            }
            "shell" if self.config().allow_commands => {
                let Ok(shell) = serde_json::from_value::<ShellSpec>(r.spec.clone()) else {
                    return Ok(None);
                };
                let spec = ToolSpec {
                    name: r.name.clone(),
                    description: r.description.clone(),
                    parameters: schema(&shell.params),
                };
                let mut def = ToolDef::new(Arc::new(ShellTool { spec, shell }), source, true);
                def.confirm_locked = true;
                Ok(Some(def))
            }
            _ => Ok(None),
        }
    }

    fn custom_view(&self, ctx: &UserCtx, r: &Row) -> CustomTool {
        let can_edit = match r.owner_id {
            Some(o) => o == ctx.user_id(),
            None => ctx.is_admin(),
        };
        CustomTool {
            id: r.id,
            name: r.name.clone(),
            description: r.description.clone(),
            kind: r.kind.clone(),
            spec: can_edit.then(|| r.spec.clone()),
            secret_keys: if can_edit {
                r.secret_keys.clone()
            } else {
                Vec::new()
            },
            enabled: r.enabled,
            shared: r.owner_id.is_none(),
            can_edit,
        }
    }

    pub async fn list_custom_tools(&self, ctx: &UserCtx) -> Result<Vec<CustomTool>> {
        let uid = ctx.user_id();
        let rows = self.db().read(move |c| visible(c, uid)).await?;
        Ok(rows.iter().map(|r| self.custom_view(ctx, r)).collect())
    }

    async fn editable_custom(&self, ctx: &UserCtx, id: Uuid) -> Result<Row> {
        let r = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    &format!("SELECT {COLS} FROM custom_tools WHERE id = ?1"),
                    [id.to_string()],
                    row,
                )
                .optional()?)
            })
            .await?
            .ok_or(Error::NotFound)?;
        match r.owner_id {
            Some(o) if o == ctx.user_id() => Ok(r),
            None if ctx.is_admin() => Ok(r),
            None => Err(Error::Forbidden),
            Some(_) => Err(Error::NotFound),
        }
    }

    pub async fn create_custom_tool(
        &self,
        ctx: &UserCtx,
        input: CustomToolInput,
    ) -> Result<CustomTool> {
        self.save_custom(ctx, None, input).await
    }

    pub async fn update_custom_tool(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        input: CustomToolInput,
    ) -> Result<CustomTool> {
        let existing = self.editable_custom(ctx, id).await?;
        self.save_custom(ctx, Some(existing), input).await
    }

    async fn save_custom(
        &self,
        ctx: &UserCtx,
        existing: Option<Row>,
        input: CustomToolInput,
    ) -> Result<CustomTool> {
        let name = input.name.trim().to_owned();
        if !valid_tool_name(&name) {
            return Err(Error::invalid("name must be 1-64 letters, digits, - or _"));
        }
        if ToolRegistry::builtin()
            .specs()
            .iter()
            .any(|s| s.name == name)
            || name.starts_with("workspace_")
            || name.starts_with("email_")
        {
            return Err(Error::conflict("a built-in tool already has this name"));
        }
        let description = input.description.trim().to_owned();
        if description.is_empty() || description.chars().count() > 2000 {
            return Err(Error::invalid(
                "a description (up to 2000 characters) is required: it tells the assistant when to use the tool",
            ));
        }
        let (shared, spec) = match input.kind.as_str() {
            "shell" => {
                ctx.require_admin()?;
                if existing.as_ref().is_some_and(|e| e.owner_id.is_some()) {
                    return Err(Error::invalid("shell tools must be shared"));
                }
                if !self.config().allow_commands {
                    return Err(Error::invalid(
                        "running commands is turned off on this server; the operator must start it with --allow-commands",
                    ));
                }
                let shell = input
                    .shell
                    .ok_or_else(|| Error::invalid("shell settings are required"))?;
                check_shell(&shell)?;
                (true, serde_json::to_value(shell).expect("serializes"))
            }
            "http" => {
                if input.shared {
                    ctx.require_admin()?;
                } else {
                    self.require_network_tools(ctx).await?;
                }
                let owner = match &existing {
                    Some(e) => e.owner_id,
                    None if input.shared => None,
                    None => Some(ctx.user_id()),
                };
                let mut http = input
                    .http
                    .ok_or_else(|| Error::invalid("http settings are required"))?;
                check_http(&mut http, self.access_for(owner).await?)?;
                (
                    input.shared,
                    serde_json::to_value(http).expect("serializes"),
                )
            }
            _ => return Err(Error::invalid("kind must be \"http\" or \"shell\"")),
        };
        let owner = match &existing {
            Some(e) => e.owner_id,
            None if shared => None,
            None => Some(ctx.user_id()),
        };
        let id = existing.as_ref().map(|e| e.id).unwrap_or_else(Uuid::now_v7);
        let (secrets_enc, secret_keys) = match input.secret_headers {
            Some(h) if input.kind == "http" => {
                let h: HashMap<String, String> = h
                    .into_iter()
                    .map(|(k, v)| (k.trim().to_owned(), v))
                    .filter(|(k, _)| !k.is_empty())
                    .collect();
                for (k, v) in &h {
                    reqwest::header::HeaderName::from_bytes(k.as_bytes())
                        .map_err(|_| Error::invalid(format!("{k:?} is not a valid header name")))?;
                    reqwest::header::HeaderValue::from_str(v)
                        .map_err(|_| Error::invalid(format!("invalid value for header {k}")))?;
                }
                let mut keys: Vec<String> = h.keys().cloned().collect();
                keys.sort();
                let enc = if h.is_empty() {
                    None
                } else {
                    let json = serde_json::to_string(&h).map_err(|e| Error::Internal(e.into()))?;
                    Some(self.secrets().encrypt_str(&secret_context(id), &json)?)
                };
                (enc, keys)
            }
            Some(_) => (None, Vec::new()),
            None => existing
                .as_ref()
                .map(|e| (e.secrets_enc.clone(), e.secret_keys.clone()))
                .unwrap_or_default(),
        };
        let r = Row {
            id,
            owner_id: owner,
            name,
            kind: input.kind,
            description,
            spec,
            secrets_enc,
            secret_keys,
            enabled: input.enabled,
        };
        let w = r.clone();
        let is_new = existing.is_none();
        self.db()
            .write(move |c| {
                // Names must be unique among the tools any one user sees.
                let clash: i64 = c.query_row(
                    "SELECT COUNT(*) FROM custom_tools WHERE name = ?1 AND id != ?2
                     AND (owner_id IS NULL OR ?3 IS NULL OR owner_id = ?3)",
                    params![w.name, w.id.to_string(), w.owner_id.map(|o| o.to_string())],
                    |r| r.get(0),
                )?;
                if clash > 0 {
                    return Err(Error::conflict("a custom tool with this name already exists"));
                }
                let spec = w.spec.to_string();
                let keys = serde_json::to_string(&w.secret_keys).expect("strings serialize");
                let now = now_ms();
                if is_new {
                    c.execute(
                        &format!("INSERT INTO custom_tools ({COLS}, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)"),
                        params![w.id.to_string(), w.owner_id.map(|o| o.to_string()), w.name, w.kind, w.description, spec, w.secrets_enc, keys, w.enabled, now],
                    )?;
                } else {
                    c.execute(
                        "UPDATE custom_tools SET name = ?2, description = ?3, spec = ?4, secrets_enc = ?5,
                         secret_keys = ?6, enabled = ?7, updated_at = ?8, kind = ?9 WHERE id = ?1",
                        params![w.id.to_string(), w.name, w.description, spec, w.secrets_enc, keys, w.enabled, now, w.kind],
                    )?;
                }
                Ok(())
            })
            .await?;
        Ok(self.custom_view(ctx, &r))
    }

    pub async fn delete_custom_tool(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        self.editable_custom(ctx, id).await?;
        self.db()
            .write(move |c| {
                c.execute("DELETE FROM custom_tools WHERE id = ?1", [id.to_string()])?;
                Ok(())
            })
            .await
    }

    /// Run a tool directly from settings (the click is the approval).
    /// Returns `(ok, output)`.
    pub async fn test_custom_tool(
        &self,
        ctx: &UserCtx,
        id: Uuid,
        args: Value,
    ) -> Result<(bool, String)> {
        let r = self.editable_custom(ctx, id).await?;
        let def = self
            .build_custom(&r)
            .await?
            .ok_or_else(|| Error::invalid("this tool can't run on this server"))?;
        let tz = jiff::tz::TimeZone::UTC;
        let cx = ToolCx {
            core: self,
            user: ctx,
            tz: &tz,
            vision: false,
        };
        let mut reg = ToolRegistry::default();
        reg.add(def);
        let call = torg_providers::ToolCall {
            id: "test".into(),
            name: r.name.clone(),
            arguments: args.to_string(),
        };
        Ok(reg.run(&cx, &call).await)
    }
}

/// Enabled custom tools this user can use.
pub(crate) async fn defs_for(core: &Core, ctx: &UserCtx) -> Result<Vec<ToolDef>> {
    let uid = ctx.user_id();
    let rows = core.db().read(move |c| visible(c, uid)).await?;
    let mut out = Vec::new();
    for r in rows.iter().filter(|r| r.enabled) {
        match core.build_custom(r).await {
            Ok(Some(d)) => out.push(d),
            Ok(None) => {}
            Err(e) => tracing::warn!(tool = %r.name, error = %e, "custom tool skipped"),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, login};
    use crate::{AdminCtx, CoreConfig, Role};

    #[test]
    fn urls_are_filled_safely() {
        let v = HashMap::from([("q".to_owned(), "a b/../c?x=1&y".to_owned())]);
        assert_eq!(
            fill_url("https://api.example.com/search/{q}?lang=en", &v),
            "https://api.example.com/search/a%20b%2F..%2Fc%3Fx%3D1%26y?lang=en"
        );
        assert_eq!(placeholders("https://x/{a}/{b}?c={c}"), ["a", "b", "c"]);
    }

    #[test]
    fn hosts_must_be_fixed() {
        let mut spec = HttpSpec {
            method: "get".into(),
            url: "https://{host}/x".into(),
            params: vec![Param {
                name: "host".into(),
                kind: "string".into(),
                description: String::new(),
                required: true,
            }],
            headers: HashMap::new(),
        };
        assert!(check_http(&mut spec, Access::Any).is_err());
        spec.url = "https://api.example.com/{host}".into();
        check_http(&mut spec, Access::Any).unwrap();
        assert_eq!(spec.method, "GET");
        spec.url = "https://api.example.com/{nope}".into();
        assert!(check_http(&mut spec, Access::Any).is_err());
        spec.url = "http://192.168.1.10/{host}".into();
        assert!(check_http(&mut spec, Access::PublicOnly).is_err());
    }

    #[test]
    fn argument_types_are_checked() {
        let params = vec![
            Param {
                name: "n".into(),
                kind: "integer".into(),
                description: String::new(),
                required: true,
            },
            Param {
                name: "b".into(),
                kind: "boolean".into(),
                description: String::new(),
                required: false,
            },
        ];
        assert!(arg_values(&params, &json!({})).is_err());
        assert!(arg_values(&params, &json!({ "n": "3" })).is_err());
        assert!(arg_values(&params, &json!({ "n": 1.5 })).is_err());
        let v = arg_values(&params, &json!({ "n": 3, "b": true })).unwrap();
        assert_eq!((v["n"].as_str(), v["b"].as_str()), ("3", "true"));
    }

    /// A tiny HTTP endpoint that echoes the request back as JSON.
    async fn echo_server() -> String {
        use axum::routing::any;
        let app = axum::Router::new().route(
            "/{*path}",
            any(|req: axum::extract::Request| async move {
                let (parts, body) = req.into_parts();
                let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                let auth = parts
                    .headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap().to_owned());
                if parts.uri.path() == "/fail" {
                    return (
                        axum::http::StatusCode::BAD_GATEWAY,
                        "upstream down".to_owned(),
                    );
                }
                (
                    axum::http::StatusCode::OK,
                    json!({
                        "method": parts.method.as_str(),
                        "uri": parts.uri.to_string(),
                        "auth": auth,
                        "body": String::from_utf8_lossy(&body),
                    })
                    .to_string(),
                )
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn weather(base: &str, method: &str) -> CustomToolInput {
        CustomToolInput {
            name: "weather".into(),
            description: "Weather for a city".into(),
            kind: "http".into(),
            http: Some(HttpSpec {
                method: method.into(),
                url: format!("{base}/v1/{{city}}"),
                params: vec![
                    Param {
                        name: "city".into(),
                        kind: "string".into(),
                        description: "City".into(),
                        required: true,
                    },
                    Param {
                        name: "days".into(),
                        kind: "integer".into(),
                        description: String::new(),
                        required: false,
                    },
                ],
                headers: HashMap::from([("Accept".into(), "application/json".into())]),
            }),
            shell: None,
            secret_headers: Some(HashMap::from([(
                "Authorization".into(),
                "Bearer s3cret".into(),
            )])),
            enabled: true,
            shared: false,
        }
    }

    async fn run(core: &Core, ctx: &UserCtx, name: &str, args: Value) -> (bool, String) {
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
                arguments: args.to_string(),
            },
        )
        .await
    }

    #[tokio::test]
    async fn http_tools_end_to_end() {
        let base = echo_server().await;
        let core = testutil::core().await;
        let alice = login(&core, "alice", Role::User).await;
        // Loopback blocked for regular users by default.
        let err = core
            .create_custom_tool(&alice, weather(&base, "GET"))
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
        let t = core
            .create_custom_tool(&alice, weather(&base, "GET"))
            .await
            .unwrap();
        assert_eq!(t.secret_keys, ["Authorization"]);
        assert!(
            !t.spec.as_ref().unwrap().to_string().contains("s3cret"),
            "secrets are not in the spec"
        );

        let info = core.list_tools(&alice).await.unwrap();
        let w = info.iter().find(|i| i.name == "weather").unwrap();
        assert!(!w.confirm, "GET tools run without asking");

        let (ok, out) = run(
            &core,
            &alice,
            "weather",
            json!({ "city": "São Paulo/x", "days": 3 }),
        )
        .await;
        assert!(ok, "{out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["method"], "GET");
        assert_eq!(v["uri"], "/v1/S%C3%A3o%20Paulo%2Fx?days=3");
        assert_eq!(v["auth"], "Bearer s3cret");

        // POST: unused arguments go in a JSON body; asks first by default.
        let mut post = weather(&base, "POST");
        post.secret_headers = None;
        let t = core.update_custom_tool(&alice, t.id, post).await.unwrap();
        assert_eq!(
            t.secret_keys,
            ["Authorization"],
            "secrets kept when omitted"
        );
        assert!(
            core.list_tools(&alice)
                .await
                .unwrap()
                .iter()
                .find(|i| i.name == "weather")
                .unwrap()
                .confirm
        );
        let (ok, out) = core
            .test_custom_tool(&alice, t.id, json!({ "city": "Oslo", "days": 2 }))
            .await
            .unwrap();
        assert!(ok, "{out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["body"], r#"{"days":2}"#);

        // Errors come back as tool errors.
        let mut bad = weather(&base, "GET");
        bad.name = "broken".into();
        bad.http.as_mut().unwrap().url = format!("{base}/fail");
        bad.http.as_mut().unwrap().params.clear();
        core.create_custom_tool(&alice, bad).await.unwrap();
        let (ok, out) = run(&core, &alice, "broken", json!({})).await;
        assert!(
            !ok && out.contains("HTTP 502") && out.contains("upstream down"),
            "{out}"
        );

        // Private to alice; names can't shadow built-ins.
        let bob = login(&core, "bob", Role::User).await;
        assert!(core.list_custom_tools(&bob).await.unwrap().is_empty());
        let mut clash = weather(&base, "GET");
        clash.name = "note_delete".into();
        assert!(matches!(
            core.create_custom_tool(&bob, clash).await,
            Err(Error::Conflict(_))
        ));
    }

    fn echo_shell() -> CustomToolInput {
        CustomToolInput {
            name: "say".into(),
            description: "Print text".into(),
            kind: "shell".into(),
            http: None,
            shell: Some(ShellSpec {
                argv: vec!["echo".into(), "hello {who}".into()],
                params: vec![Param {
                    name: "who".into(),
                    kind: "string".into(),
                    description: String::new(),
                    required: true,
                }],
                timeout_secs: 5,
            }),
            secret_headers: None,
            enabled: true,
            shared: true,
        }
    }

    #[tokio::test]
    async fn shell_tools_are_admin_only_and_always_ask() {
        let core = testutil::core().await;
        let admin = login(&core, "root", Role::Admin).await;
        assert!(
            core.create_custom_tool(&admin, echo_shell()).await.is_err(),
            "needs --allow-commands"
        );

        let core = testutil::core_with(CoreConfig {
            allow_commands: true,
            ..Default::default()
        })
        .await;
        let admin = login(&core, "root", Role::Admin).await;
        let alice = login(&core, "alice", Role::User).await;
        assert!(matches!(
            core.create_custom_tool(&alice, echo_shell()).await,
            Err(Error::Forbidden)
        ));
        core.create_custom_tool(&admin, echo_shell()).await.unwrap();

        let info = core.list_tools(&alice).await.unwrap();
        let t = info.iter().find(|i| i.name == "say").unwrap();
        assert!(t.confirm && t.confirm_locked);
        core.set_tool_pref(
            &alice,
            "say",
            crate::tools::ToolPref {
                enabled: None,
                confirm: Some(false),
            },
        )
        .await
        .unwrap();
        assert!(
            core.tool_registry(&alice)
                .await
                .unwrap()
                .needs_confirm("say"),
            "can't turn off asking"
        );

        // One value stays one argument: no shell, no injection.
        let (ok, out) = run(
            &core,
            &alice,
            "say",
            json!({ "who": "world; rm -rf / $(id)" }),
        )
        .await;
        assert!(ok, "{out}");
        assert_eq!(out.trim(), "hello world; rm -rf / $(id)");
        let (ok, out) = run(&core, &alice, "say", json!({ "who": "--help" })).await;
        assert!(!ok && out.contains("may not start with"), "{out}");

        // Approval summaries are human-readable and never leak headers.
        let reg = core.tool_registry(&alice).await.unwrap();
        let tz = jiff::tz::TimeZone::UTC;
        let cx = ToolCx {
            core: &core,
            user: &alice,
            tz: &tz,
            vision: false,
        };
        let shell_summary = reg
            .get("say")
            .unwrap()
            .def
            .tool
            .describe(&cx, &json!({ "who": "Alice" }))
            .await
            .unwrap();
        assert_eq!(shell_summary, "Run `echo hello Alice`");
    }
}
