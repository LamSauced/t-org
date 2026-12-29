# t-org — Architecture & Roadmap

A lightweight, self-hostable organizer/assistant. A **main model** (chat + tool use) and an **embedding model** (memory/recall, tool selection), both pluggable as local or API backends.

## Goals

- Lightweight: Rust backend, single binary, SQLite, no external services required.
- Runs everywhere: desktop (Win/macOS/Linux), headless server, iOS (browser/PWA), Android (APK).
- One backend + one UI codebase; platform shells are thin wrappers.
- Extensible: MCP servers and user-defined custom tools available to the agent.

## Stack

| Layer | Choice | Why |
|---|---|---|
| Backend | Rust, `tokio`, `axum` | Fast, small, one static binary |
| Storage | `rusqlite` (bundled SQLite) + `sqlite-vec`; own small pool (1 writer + readers, WAL) | Single file for data + vectors; no pool crate lagging rusqlite versions |
| Time | `jiff` | `chrono` is flagged unmaintained (RUSTSEC-2026-0543); jiff has a proper tz database |
| UI | Svelte 5 + Vite SPA, PWA manifest | One UI for all clients, tiny bundle |
| HTTP client / TLS | `reqwest` 0.13 + rustls with `aws-lc-rs` (OS trust store via platform verifier) | rustls deprecated its `ring` backend (no post-quantum); aws-lc builds with plain `cc` here |
| Desktop | Tauri 2 | OS webview → ~5–15 MB installers |
| Android | Tauri 2 mobile target | Same UI, produces APK |
| iOS | PWA served by the server | No App Store needed |
| MCP | `rmcp` (official Rust SDK) | stdio + streamable HTTP transports |
| Auth | `argon2` passwords, opaque session tokens | Multi-user, per-device revocation |
| Secrets | `chacha20poly1305` envelope encryption | API keys / OAuth tokens encrypted at rest |
| Local embeddings | `fastembed` (ONNX Runtime), feature `local-embed` | Optional; model downloaded on first use |
| Calendar | own iCalendar parser (`crates/calendar`), `occur` =0.2.1 for RRULE expansion | Chosen after differential testing vs python-dateutil (docs/dependencies.md) |
| Calendar sync | `reqwest` + `quick-xml` (CalDAV) | Google / Microsoft / generic CalDAV |

## Repository layout

```
t-org/
├── Cargo.toml              # workspace
├── crates/
│   ├── core/               # domain + agent loop (no HTTP, no UI)
│   │   ├── agent/          # conversation loop, tool-call dispatch, streaming
│   │   ├── tools/          # Tool trait, registry, built-in tools (calendar, tasks, notes, memory)
│   │   ├── calendar/       # events, recurrence (RRULE), reminders
│   │   ├── memory/         # embedding store, chunking, semantic search
│   │   ├── users/          # users, roles, sessions, per-user scoping
│   │   └── db/             # migrations, repositories
│   ├── sync/               # calendar sync engine + connectors (caldav, google, microsoft)
│   ├── providers/          # LLM + embedding backends
│   │   ├── openai_compat   # covers OpenAI, Ollama, llama.cpp, LM Studio, vLLM, OpenRouter
│   │   ├── anthropic       # native Messages API
│   │   ├── embed_remote    # OpenAI-compat /embeddings (Ollama, OpenAI, TEI, ...)
│   │   └── embed_local     # fastembed in-process, behind `local-embed` feature
│   ├── mcp/                # MCP client manager: spawn/connect servers, list tools, proxy calls
│   └── server/             # axum: REST + WebSocket, auth, static UI serving
├── bins/
│   ├── t-org-server/       # headless binary
│   └── t-org-desktop/      # Tauri app (src-tauri)
├── ui/                     # Svelte SPA (also built into desktop + APK)
└── docs/
```

`core` knows nothing about HTTP; `server` knows nothing about Tauri. The desktop app in "host" mode starts the `server` in-process on `127.0.0.1`; in "client" mode the UI simply points at a remote URL. **Same API either way.**

## Runtime modes

1. **Desktop – Host:** Tauri window + embedded server on localhost (optionally exposed on LAN).
2. **Desktop – Client:** Tauri window connects to a remote `t-org-server` URL + token.
3. **Headless:** `t-org-server --bind 0.0.0.0:7700 --data ~/.local/share/t-org`. Serves API + web UI. systemd unit / Windows service / launchd plist provided.
4. **Mobile:** iOS opens server URL in Safari → "Add to Home Screen" (PWA). Android APK is the Tauri client-mode shell (APK can't host realistically; client only).

## Core concepts

### Users & multi-tenancy
- Several users per server. Roles: **admin** (manages server, shared providers, global MCP servers, shell tools, users) and **user**.
- First run creates the admin (CLI `t-org-server user add --admin` or setup screen on first visit). Admin creates users or issues invite links; open registration off by default.
- Every user-owned row carries `user_id`; repository layer requires a `UserCtx` so cross-user access can't happen by accident. One SQLite DB, scoped queries (per-user vector tables partitioned by `user_id`).
- Sessions: opaque tokens per device (desktop, phone, APK), listed + revocable in Settings. Optional TOTP later.
- Desktop host mode on a personal machine: auto-login local admin over `127.0.0.1` (configurable).
- Sharing (later): shared calendars between users on the same server.

### Providers
```rust
trait ChatProvider { async fn chat(&self, req: ChatRequest) -> Result<BoxStream<ChatEvent>>; }
trait EmbedProvider { async fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>>; fn dims(&self) -> usize; }
```
Configured in the UI as profiles: `{ kind, base_url, api_key, model, ... }`.
- **Shared profiles** (admin-defined, usable by all or selected users) and **personal profiles** (user's own API keys).
- Admin can set per-user defaults, allowed profiles, and optional usage limits (tokens/day) for shared API keys.
- Each user picks an active main model + embedding model; per-conversation override optional.
- Secrets encrypted in the DB with a master key (OS keychain on desktop, `T_ORG_MASTER_KEY` env or key file on headless).

### Embeddings: local and remote
- **Remote:** any OpenAI-compatible `/embeddings` endpoint (Ollama `nomic-embed-text`, OpenAI, HF TEI, LM Studio).
- **Local:** `fastembed` in-process (ONNX), compiled with `--features local-embed`. Models (e.g. `bge-small-en-v1.5` ~35 MB, `multilingual-e5-small`) are **downloaded on first use** into the data dir, so the binary stays small. Release builds ship both variants: `t-org-server` and `t-org-server-full`.
- Embedding model is effectively **server-wide** for shared memory features but each vector row records `model_id` + `dims`; switching models triggers a background re-embed job, with search falling back to keyword (SQLite FTS5) until done.

### Tools
```rust
trait Tool { fn spec(&self) -> ToolSpec /* name, description, JSON schema */; async fn call(&self, args: Value, ctx: &Ctx) -> Result<Value>; }
```
Sources merged into one registry:
- **Built-in:** `calendar.*`, `tasks.*`, `notes.*`, `memory.search`, `time.now`.
- **MCP:** each configured server's tools, namespaced `mcp__<server>__<tool>` (OpenAI-compatible APIs only allow `[a-zA-Z0-9_-]` in tool names, so no dots; built-ins use names like `calendar_create_event`).
  - *Global* MCP servers (admin): may be stdio (spawned on the host) or HTTP; admin chooses which users get them.
  - *Personal* MCP servers (user): **HTTP/remote only** — users can't spawn processes on the host. Per-user credentials/headers.
- **Custom:** user-defined in the GUI — types: `http` (method/url/headers templated from args; any user), `shell` (command template; **admin only**, off by default), `script` (later: WASM sandbox, safe for all users).

Per-tool settings: enabled, requires-confirmation (UI prompts before execution), allowed on remote clients.

**Tool selection via embeddings:** when >N tools are enabled, embed tool descriptions once; per turn, embed the user message and pass only top-k relevant tools + always-on built-ins. Keeps prompts small for local models.

### Memory (embedding model's job)
- Chunk + embed: chat messages (summaries), notes, event descriptions.
- `memory.search` tool + automatic retrieval (top-k injected into context).
- Stored in `sqlite-vec` virtual table; re-embed job when the embedding model changes (dims mismatch detected).

### Calendar / schedule
- Per-user calendars; events (RRULE recurrence, exceptions, timezones), tasks (VTODO: due, priority, status), reminders (VALARM).
- Internal model maps 1:1 onto iCalendar so sync is lossless; raw ICS kept per item to preserve unknown properties.
- ICS import/export + read-only ICS subscription URLs (holidays, team calendars).
- Scheduler task in the server fires reminders → WebSocket push + web push (PWA) + desktop notifications.
- Agent can create/modify events via tools; UI shows a diff/confirm for destructive changes.

### Calendar sync (`sync` crate)
Two-way sync, per user, per account. Each user can link several accounts.

| Connector | Protocol | Auth | Covers |
|---|---|---|---|
| **CalDAV** | RFC 4791 + `sync-collection` (RFC 6578), ctag/etag fallback | Basic / app password | iCloud, Fastmail, Nextcloud, Radicale, Baïkal, Synology, Zoho |
| **Google** | Calendar API v3, `syncToken` incremental | OAuth 2.0 (PKCE) | Google / Workspace |
| **Microsoft** | Graph `calendarView/delta` | OAuth 2.0 (PKCE) | Outlook.com / Microsoft 365 |

Engine design:
```rust
trait CalendarConnector {
    async fn list_calendars(&self) -> Result<Vec<RemoteCalendar>>;
    async fn pull(&self, cal: &RemoteCalendar, cursor: Option<SyncCursor>) -> Result<PullResult>; // changed + deleted + new cursor
    async fn push(&self, cal: &RemoteCalendar, change: LocalChange) -> Result<PushResult>;          // returns new etag/remote id
}
```
- Each local item tracks `remote_id`, `etag`, `local_rev`, `synced_rev`. Local edits go to an outbox; pushes use `If-Match` etags.
- **Conflict policy:** if both sides changed since last sync → configurable (default: remote wins, local version saved as a conflict copy surfaced in UI). Field-level merge for simple cases (e.g. only description changed locally, only time remotely).
- Schedule: incremental pull every 5 min (configurable) + on-demand; Google/Microsoft push webhooks used when the server has a public HTTPS URL, polling otherwise.
- Expired cursors (Google 410 / CalDAV invalid token) → full resync with etag diffing.
- Choose per calendar: two-way, pull-only, or disabled. Agent tools operate on local data; sync propagates.

OAuth for a self-hosted app:
- Admin registers their own Google Cloud / Azure app client ID once (documented step-by-step); stored server-wide, used by all users.
- Redirect flow: `https://<server>/api/sync/oauth/callback` when the server has HTTPS; otherwise the **desktop app** performs the OAuth with a loopback redirect (`http://127.0.0.1:<port>`) and hands the refresh token to the server over the authenticated API. Mobile users on a LAN-only server link accounts from desktop or via the server's localhost.
- Note: Google's device-code flow does not allow calendar scopes, so it isn't an option.
- Refresh tokens encrypted at rest; revoked/expired tokens flag the account as "needs re-auth" in the UI.

## API (server crate)

- `POST /api/auth/login` → token; all other routes bearer-auth. `GET/DELETE /api/auth/sessions` (own devices).
- `CRUD /api/admin/users`, `/api/admin/invites`, `/api/admin/settings` (admin only).
- `CRUD /api/sync/accounts`, `POST /api/sync/accounts/:id/run`, `GET /api/sync/oauth/start|callback`, `GET /api/sync/conflicts`.
- `GET/POST /api/conversations`, `GET /api/conversations/:id/messages`
- `POST /api/conversations/:id/messages` — SSE stream of agent events (text, reasoning, tool calls, stored messages, done/error). Chose SSE-over-POST over WebSocket: works with normal bearer auth, through proxies, and with `fetch` streaming on iOS Safari/Tauri. `GET /api/stream` (SSE) carries reminders and change notifications.
- `CRUD /api/events`, `/api/tasks`, `/api/notes`
- `CRUD /api/providers`, `/api/tools/custom`, `/api/mcp/servers` (+ `/restart`, `/tools`)
- `GET /api/health`, `GET /` → embedded UI (`rust-embed`).

Remote security: tokens per device (revocable), login rate limiting, TLS via reverse proxy or Tailscale (documented); `shell` tools and stdio MCP servers are admin-only. Every repository call is user-scoped; integration tests assert user A can't read/modify user B's data through any endpoint or tool.

## UI (Svelte)

Views: **Chat** (streaming, tool-call cards, confirmations) · **Calendar** (day/week/month, task list, sync status, conflicts) · **Accounts** (linked Google/Microsoft/CalDAV accounts) · **Tools** (MCP servers, custom tools, toggles) · **Models** (provider profiles, local/remote embedding, test button) · **Settings** (server connection, devices/sessions, data export) · **Admin** (users, invites, shared providers, global tools, OAuth client IDs).

Responsive from the start (mobile layout = same app). Connection layer abstracts "embedded host" vs "remote URL".

## Size budget

- Headless binary: < 20 MB (without local-embedding feature). Currently 12.4 MB (M1).
- Desktop installer: < 20 MB.
- UI bundle: < 300 KB gzipped.
- Idle RAM (server): < 50 MB (excluding local models).

## Roadmap

**M0 – Skeleton** ✅ done (2026-12-28)
- Cargo workspace, `core`/`server` crates + `t-org-server` binary, SQLite migrations, config file + CLI flags.
- Users, roles, sessions, invites, `UserCtx`/`AdminCtx`-scoped operations, secret encryption, admin CLI, login rate limiting.
- 22 tests (incl. cross-user isolation over the API), clippy + cargo-deny clean, release binary 5.9 MB.

**M1 – Headless chat** ✅ done (2026-12-29)
- `crates/providers`: OpenAI-compatible streaming client (own SSE parser, tool-call reassembly, `reasoning_content`/`reasoning` split out), tested against a captured Basalt stream.
- Provider profiles (shared/personal, encrypted keys), per-user chat settings (model, reasoning effort, system prompt, timezone), conversations + messages, agent loop (max 10 model calls/turn), tool registry with `get_current_time`.
- Chat streams as SSE from `POST /api/conversations/{id}/messages`; turns keep running and saving if the client disconnects; `POST .../cancel`; one turn per conversation at a time.
- CLI `provider add/list`. Verified live against Basalt (tool call, multi-turn history, cancel, disconnect). 47 tests; release binary 12.4 MB.
- Follow-ups: per-user access lists and usage limits for shared providers; admin switch to disable personal providers (a user-supplied base URL makes the server issue requests to that address — SSRF risk on shared servers); context-window-aware history trimming (M6).

**M2 – Organizer** ✅ done (2026-12-29)
- New `crates/calendar`: own iCalendar parser/writer (lossless for unknown properties, bounded input), `When` time model (all-day / zoned / floating; RFC 9557-style strings), Windows→IANA TZIDs via vendored CLDR data, recurrence via `occur` (pinned, wrapped, libical preset, step budget; see docs/dependencies.md), VEVENT/VTODO model.
- Core: calendars, events (series + single-instance edits/deletes as RECURRENCE-ID overrides / EXDATEs), tasks, notes, ICS import (idempotent by UID) / export, reminder scheduler (fires once per instance, survives restarts, 30-min catch-up), per-user event bus.
- API: `/api/calendars` (+ `/ics` import/export), `/api/events` (`?from&to`, `?occurrence=`), `/api/tasks`, `/api/notes`, `GET /api/stream` (SSE: reminders + change notifications). Agent tools: 12 calendar/task/note tools.
- Tests: 77 (incl. 440-case recurrence conformance vs python-dateutil). Verified live with Basalt: agent created events/series, moved one instance, created task + note; reminder delivered on the stream 6 s after trigger. Release binary 14.4 MB.
- Known limits / follow-ups: export writes IANA TZIDs without VTIMEZONE blocks (most clients accept; revisit for CalDAV in M3); recurring tasks can't be completed per instance; reminders are DISPLAY-only (other VALARM properties are not preserved); THISANDFUTURE edits unsupported; RDATE periods keep only their start; reminders missed during >30 min of downtime are skipped; destructive agent actions run without confirmation until M5.

**M3 – Calendar sync** ✅ (2026-12-29) — CalDAV (Radicale-tested), Google (CalDAV + OAuth) and Microsoft (Graph + OAuth), the latter two mock-tested
- `crates/sync`: CalDAV client (RFC 6764 discovery, RFC 6578 sync-collection with full-listing fallback, calendar-multiget, ETag-conditional PUT/DELETE, MKCALENDAR) on a bounded XML reader (DOCTYPE rejected, no custom entities, depth/size caps).
- Core engine: links (local calendar ↔ remote collection, two-way or pull-only), per-UID resources with ETag + synced revision, local change tracking (revision counter + tombstones), remote-wins conflicts saved for restore, read-only pull-only calendars, `needs_auth` status on rejected credentials, 5-minute background sync, encrypted credentials.
- API: `/api/sync/accounts` (+ `/{id}/calendars`, `/{id}/links`, `/{id}/sync`), `/api/sync/links/{id}`, `/api/sync/conflicts` (+ restore/dismiss).
- Tests: 84 total, incl. client + engine suites against real Radicale (round trip, idempotent re-sync, conflict + restore, recurring series with override/EXDATE through the server, pull-only, credentials, isolation). Verified live: Radicale ↔ t-org ↔ agent (muse-glimmer). Release binary 15.3 MB.
- Google: OAuth 2.0 auth code + PKCE (`crates/sync/src/oauth.rs`), Google CalDAV with bearer tokens (auto-refresh, one retry on 401, revoked → `needs_auth`, re-connect repairs the same account), primary-calendar fallback when the principal can't list calendars. Admin config (`config google`, `config public-url`, `/api/admin/oauth/google`, `/api/admin/server`), user flow (`/api/sync/oauth/google/start|finish`, `/api/sync/oauth/callback`). Tested against a mock of Google's token endpoint + a bearer→Radicale CalDAV proxy (`torg-sync` feature `test-support`). Setup guide: docs/google-sync.md. Still to verify against real Google once a client is registered.
- Engine hardening found on the way: CalDAV URLs are canonicalized (servers differ on encoding `@` etc.); migrations run with FK enforcement off + `foreign_key_check` (table rebuilds no longer cascade).
- Microsoft: Graph v1.0 connector (`crates/sync/src/graph/`): Outlook patterned recurrence ↔ RRULE (round-trip checked by expansion; unrepresentable rules are explicit errors → kept local and reported), Windows zones via CLDR, all-day, reminders, categories, edited/cancelled occurrences via the instances API (window −180 d…+2 y; composite ETag so occurrence edits are detected), conditional PATCH/DELETE, paging with nextLink pinned to the Graph host. OAuth with tenant setting and rotating refresh tokens. Engine refactored onto a connector layer (`core/src/sync_remote.rs`: CalDAV + Graph behind the same pull/push/conflict logic). Mock: in-memory Graph + token endpoint (`torg-sync` `test-support`). Setup guide: docs/microsoft-sync.md.
- Generic OAuth routes `/api/sync/oauth/{google|microsoft}/start|finish`; `config microsoft`; `/api/admin/oauth/microsoft`.
- Tests: 103. Release binary 16.3 MB.
- Notes: Radicale adds VTIMEZONE blocks to our uploads itself; other servers to be checked. Follow-ups: Graph delta queries; verify both OAuth providers against the real services once clients are registered; CalDAV URLs are user-supplied (same SSRF caveat as personal providers). Google allows one redirect style per client (Web = server callback over HTTPS, Desktop = loopback); see docs/google-sync.md.

**M4 – Web UI** ✅ done (2026-12-29)
- `ui/`: Svelte 5 + Vite + TypeScript, no UI framework; 86 KB gzipped JS + 5 KB CSS. Light/dark, desktop sidebar / phone bottom tabs (safe-area aware).
- Views: login / invite registration / first-run notice; chat (streaming, collapsible reasoning, tool-call cards, stop, follows replies still running after a reload); calendar (month / week time grid / agenda, editor with repeat + reminders, "this event / all events" for series, calendars with colors, visibility, ICS import/export); tasks; notes (autosave, search, Markdown preview); settings (profile, assistant model/effort/timezone/instructions, providers, sync accounts incl. CalDAV + Google/Microsoft sign-in + calendar linking + conflicts, devices); admin (users, invites with link, public URL, OAuth clients).
- Live updates and reminders via `/api/stream` (toasts + system notifications when allowed). PWA: manifest, icons, service worker caching only the app shell.
- Server: embeds `ui/dist` (rust-embed; release builds) with SPA fallback, strict CSP + security headers, immutable caching for hashed assets, ETag/304; occurrences now carry `starts_at`/`ends_at` instants.
- Tests: 6 unit tests (SSE, date math, sanitizer), svelte-check clean, browser suites against the real server: smoke (8 checks incl. chat with Basalt muse-glimmer) and full (25 checks incl. CalDAV sync to Radicale and invite registration). Release binary with UI: 16.6 MB.
- Follow-ups: web push for reminders when the app is closed (iOS needs it; M8), drag-to-move in the calendar, per-conversation model picker, offline editing.

**M5 – Extensibility**
- MCP client manager (global stdio/HTTP, personal HTTP), custom HTTP/shell tools, permission model, confirmation flow, tools UI.

**M6 – Memory**
- Remote embedding provider + `local-embed` fastembed feature, sqlite-vec store, FTS5 fallback, re-embed job, auto-retrieval, tool selection by relevance.

**M7 – Desktop**
- Tauri 2 shell with host/client modes, tray icon, native notifications, auto-start, OAuth loopback helper; CI builds for Win/macOS/Linux.

**M8 – Mobile**
- Android APK (Tauri mobile, client mode), web push for PWA on iOS (16.4+ supports it for home-screen apps).

**Later:** Anthropic native provider, shared calendars between users, TOTP, WASM sandboxed custom tools, push webhooks for sync, voice input.

## Prerequisites (dev)

- Rust stable via rustup; Node 20+ (for UI build).
- Desktop: platform webview deps (Linux: `webkit2gtk-4.1`).
- Android: Android SDK + NDK, Java 17 (`cargo tauri android init`).

## Decisions

- **Multi-user:** several users per server, admin + user roles. ✅
- **Embeddings:** both local (`fastembed`, optional feature, model downloaded on demand) and remote (OpenAI-compatible). ✅
- **Calendar sync:** two-way sync with CalDAV, Google, Microsoft. ✅

## Open questions

- Should users be able to share calendars/notes with each other on the same server, or strict isolation only for now?
- Is a Microsoft 365 / Outlook connector needed, or is Google + CalDAV enough for v1?
