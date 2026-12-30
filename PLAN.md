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
- Known limits / follow-ups: export writes IANA TZIDs without VTIMEZONE blocks (most clients accept; revisit for CalDAV in M3); recurring tasks can't be completed per instance; reminders are DISPLAY-only (other VALARM properties are not preserved); THISANDFUTURE edits unsupported; RDATE periods keep only their start; reminders missed during >30 min of downtime are skipped; destructive agent actions run without confirmation until M5 (done in M5).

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

**M5 – Extensibility** ✅ (2026-12-29)
- Tool registry per user and turn: built-ins + MCP + custom tools, per-user **On** / **Ask first** preferences (`tool_prefs`), defaults by risk (deletes, non-read-only MCP tools, non-GET web requests ask; shell tools always ask). `GET /api/tools`, `PUT /api/tools/{name}/prefs`.
- Approvals: the agent pauses on calls that need approval (`approval_required` / `approval_resolved` events, `pending_approvals` in the conversation, `POST /api/conversations/{id}/approvals/{call_id}` with approve/remember); deny, 30-min timeout and cancel are reported to the model. Chat UI: Allow / Always allow / Deny on the tool card, survives reloads, notification when the tab is hidden.
- MCP client (`core/src/mcp.rs`, rmcp client features only): personal + server-wide streamable HTTP servers (encrypted headers), admin stdio servers (operator switch `--allow-commands`, minimal env, stderr tail in errors); lazy connect, reconnect on change/error, 60 s failure backoff, `<server>_<tool>` names. `/api/mcp/servers` (+ refresh).
- Custom tools (`core/src/tools/custom.rs`): web requests (URL templates with fixed host, query/JSON body, secret headers, 1 MB cap) and admin shell tools (argv, no shell, no option injection, timeout). `/api/custom-tools` (+ test).
- Network policy (`crates/net`, `core/src/netpolicy.rs`): user-supplied URLs (personal providers, CalDAV, MCP, web tools) are public-internet-only unless an admin allows local addresses; enforced at DNS resolution, for IP literals and redirects. Admin can also stop users adding network tools. `/api/admin/network`, Admin → Server card. Closes the SSRF caveat from M2/M3.
- UI: Settings → Tools (switches, MCP servers, custom tools with parameter editor and test runner), admin network card.
- Tests: 125 Rust (incl. an independent Python MCP fixture over stdio + HTTP, HTTP approval round trip, shell injection), 7 UI unit, browser suite `e2e/tools.mjs` (22 checks: admin stdio server, user HTTP server with token, custom tool test, deny/allow/always-allow in chat via a scripted model, reload during approval) + M4 suites still green. Release binary 21.1 MB (rmcp adds ~4.5 MB). Docs: docs/tools.md.
- Not verified live: approval flow with a real model (Basalt was down at the end of M5; rerun `e2e/smoke.mjs` and a manual "delete my note" chat). Follow-ups: MCP resources/prompts, OAuth for remote MCP servers, MCP `tools/list_changed` notifications (refresh button for now), per-tool human-readable approval summaries.

**M6 – Memory** ✅ (2026-12-29)
- Embedding client (`crates/providers/src/embed.rs`) for any OpenAI-compatible `/v1/embeddings` server; server-wide admin setting (Admin → Memory, `config embedding`, `/api/admin/embedding` + test), encrypted API key, query prefix (Qwen3 / nomic / E5 presets), recall threshold. A model that doesn't answer isn't saved.
- Index (`core/src/memory/`, migration 0008): per-user chunks of notes, events/tasks and chat messages with FTS5 alongside; background indexer (wakes on change events, after replies, and every minute); vectors tagged with the model, so a model change re-embeds in the background; deleted sources are never returned. Status/rebuild: `/api/admin/memory`.
- Retrieval: `memory_search` built-in tool and `/api/memory/search` (vectors + FTS5, reciprocal-rank fusion); automatic recall per reply (threshold + must stand out from the median candidate, ≤4 items/2500 chars, excludes the current conversation, recorded in the reply's `meta.recalled` and shown as "Remembered N items"); per-user switch (Settings → Assistant → Remember); with >24 tools, built-ins + used + 10 most relevant are offered.
- Built-in embeddings are the default (M6.1): Qwen3-Embedding-0.6B Q8_0 in-process via fastembed's pure-Rust candle backend (feature `local-embed`, on by default; ~5 MB of binary), downloaded on first start into the models dir with pinned SHA-256 (650 MB, ~70 s here), loaded on first use, unloaded after 10 idle minutes; operator can supply local files. Modes: built-in / embedding server / off (Admin → Memory, `config embedding`). Its vectors match llama.cpp's for the same GGUF (cosine 0.997).
- Deviation: brute-force vectors in SQLite instead of `sqlite-vec`. See docs/dependencies.md and docs/memory.md.
- Tests: 136 Rust (incl. deterministic fake-embedding tests for isolation, edits/deletes, model change, recall on/off, tool selection; live Qwen3-Embedding-0.6B test), browser `e2e/memory.mjs` (11 checks, live Basalt + Qwen3: admin setup, index build, search by meaning, recall in chat incl. across conversations, recall off). Calibration on Qwen3-Embedding-0.6B: relevant 0.45–0.70, unrelated 0.25–0.40 with the instruction prefix. After M6.1: 138 Rust tests (incl. built-in model from local files, download verification), `e2e/memory.mjs` passes with the built-in model and with `EMBED_MODE=server`. Release binary 26.5 MB.

**M7 – Desktop** ✅ (2026-12-29; Linux verified, Windows/macOS built by CI only)
- `bins/t-org-desktop` (Tauri 2.13): bundled launcher (host on this computer / connect to a server, first-run admin account, start at login), embedded server (`torg_server::serve` in-process, 127.0.0.1:7700–7709 or LAN, app data dir, optional `--allow-commands` equivalent), remote mode with server check, remembered choice, tray (open, open in browser, switch server, start at login, quit), close-to-tray, single instance, start minimized at login.
- Security: app commands only for the launcher (app ACL manifest + capability); server pages get notifications only, granted at runtime per origin; navigation limited to launcher + chosen server, everything else and pop-ups to the system browser. Server CSP allows the IPC bridge.
- Web UI: native notifications through the bridge in the app (reminders, approvals), browser Notification API otherwise.
- Host mode sets the public URL to the loopback address when none is set, so Google/Microsoft sign-in (system browser) redirects back.
- CI: `.github/workflows/ci.yml` (fmt, clippy -D warnings, tests, slim build, cargo-deny, UI checks) and `release.yml` (tauri-action installers for Linux/Windows/macOS arm64+x64, server binaries for 4 targets, draft release).
- Tests: `tests/e2e.py` drives the real app via WebKitWebDriver (11 checks, debug and release builds). 140 Rust tests. Desktop release binary 35.5 MB.
- Not done: code signing/notarization, auto-update, Windows/macOS runtime testing (CI builds them; nobody has run them yet).

**M8 – Mobile** ✅ (2026-12-29; web push verified end to end, Android APK built by CI only)
- Web Push (`core/src/push.rs`, migration 0009): RFC 8291 encryption + RFC 8292 VAPID on RustCrypto (p256, hkdf, aes-gcm; no OpenSSL), VAPID key created on first use and stored encrypted, subscriptions per session (signing out removes them), https/public endpoints only, 404/410 removes, 10 consecutive failures drop. Reminders and approval requests (new `ServerEvent::ApprovalRequired`) are pushed. API: `/api/push/key`, `/api/push/subscriptions` (+ delete), `/api/push/test`.
- Web UI: Settings → Profile → Push notifications (turn on/off per device, device list, test), with clear reasons when unavailable (no HTTPS, iOS not from Home Screen, desktop app). Service worker shows pushes unless t-org is open in front; tapping opens the right page.
- Android: the Tauri crate builds for phones as connect-only (no embedded server, tray, autostart or single instance; host behind a stub), native notifications with the Android 13+ permission prompt, identifier `org.torg.app`. `release.yml` job `android`: init, allow cleartext http for LAN servers, release APK for arm64/armv7/x86_64, signed with repository secrets or a temporary key.
- Tests: 145 Rust (RFC 8291 test vector, deliveries decrypted + VAPID verified by an independent Python implementation, expiry/sign-out cleanup), `e2e/push.mjs` (Chromium subscribes at Google's push service; test push and a real reminder arrive through it and are shown; worker handler via DevTools). Desktop suite still passes. Docs: docs/mobile.md.
- Not verified: the Android build itself (no Android SDK here), iOS Safari push (needs HTTPS + a device), notifications with the Android app fully closed (would need FCM).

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

**Deployment** (2026-12-30)
- `Dockerfile` (Node UI stage → Rust build → Debian slim runtime, ~170 MB, non-root, `/data` volume, `FEATURES=slim` build arg), `deploy/compose.yaml` + `deploy/Caddyfile` (automatic HTTPS; `tls internal` for LAN), hardened `deploy/t-org.service`. Guide: docs/deploy.md.
- Verified: image build and run, admin via `docker exec`, model download in the container, the compose stack over HTTPS with live server events through Caddy (no buffering).
- Google/Microsoft sync turned off as work in progress (`CoreConfig::oauth_sync`, `--experimental-oauth-sync`; API refuses to start sign-in; UI shows "coming soon"; admin cards hidden).

**Email** (2026-12-30)
- Per-user SMTP account (`core/src/email.rs`, migration 0010, lettre over rustls; password encrypted, network policy on the host, sign-in checked before saving, test email), Settings → Email with provider presets and recent batches.
- Tools (only with an account): `email_draft_batch` (validates and stores the batch, returns a preview; no approval) and `email_send_batch` (by draft id, asks first, sends once, per-message results, drafts expire after a day).
- Approval prompts get plain-language summaries (`Tool::describe`): email batches and the built-in deletes.
- Tests: fake SMTP server with AUTH (wrong password, network policy, send once, partial failure, privacy, validation); `e2e/email.mjs` with the live model drafting, confirming and sending three personalized emails after one approval. 152 Rust tests. cargo-deny: allowed 0BSD (quoted_printable).
- Attachments and HTML (2026-12-30): chat uploads (`core/src/files.rs`, migration 0011; per-user, 15 MB/file, 250 MB quota; downloads sandboxed), attachments from uploads, notes (.md), events (.ics) or model-written text, snapshotted into the draft (`email_attachments`); Markdown bodies sent as multipart/alternative with sanitized HTML (pulldown-cmark; raw HTML escaped, images dropped, http(s)/mailto links only); binary attachments base64. `file_list` tool. Approval cards lead with the summary. Fixed: a second Enter while a new chat was being created started a second conversation. 157 Rust tests; `e2e/email.mjs` sends a PDF with bold text through the live model.

**Files** (2026-12-30)
- `file_read` / `file_list` built-ins: text out of uploads (`core/src/textract.rs`: text formats, PDF via pdf-extract with panic containment, DOCX/ODT via zip+XML, HTML stripped), paged 20k characters.
- Working folder (`core/src/workspace.rs`, migration 0012): per user, managed in the data dir or (admins with `--allow-folders`, desktop checkbox) any directory; tools list/read/create/save-upload (no approval) and edit/move/delete (approval with a coloured diff via `similar`); confinement against absolute paths, `..` and symlink escapes (checked before creating parents); atomic writes; previous versions kept in `workspace-history`. API `/api/workspace` (+ entries/file), Settings → Files (browse, upload, download, delete; uploads list moved here). Email attachments from the folder.
- Tests: 166 Rust (escapes incl. symlinks for read/create/edit, create-only, ambiguous edits, history, permissions, PDF paging); `e2e/files.mjs` with the live model: reads a PDF, saves a summary without approval, edits with a diff after approval, API refuses `..`/absolute paths. Desktop suite passes with the new launcher option.

**Files, part 2** (2026-12-30)
- Formats (`core/src/textract.rs`): spreadsheets via calamine (each sheet as CSV-like rows, 5,000 rows per sheet), PPTX/ODP slide text in order (with notes), images and scanned PDFs flagged for OCR (`Extracted::NeedsOcr`; scanned pages = largest JPEG/Flate image per page via lopdf, 30 pages).
- OCR (`core/src/ocr.rs`): ocrs + rten, pure Rust, models (~12 MB) downloaded on first use with pinned SHA-256 via the shared `download::fetch_verified` (also used for the embedding model); optimized even in debug builds (`profile.dev.package`).
- Vision (`core/src/vision.rs`, migration 0013 `providers.vision`): attached images in the last 3 user messages (≤4) sent as OpenAI content parts, scaled to 1568 px JPEG (metadata dropped); `view_image` tool (image follows the tool results as a user message; OCR text without vision); `ToolCx.vision`; CLI `provider add --vision`, Models settings checkbox.
- Versions (`core/src/workspace/versions.rs`, `workspace_versions` table): one row + copy per version (edit/delete/restore), 200 per user pruned with copies; list/preview/restore/download API + Settings → Files card; `workspace_history` / `workspace_restore` (ask first, diff).
- Memory (`core/src/memory/files.rs`, `memory_sources` rebuilt for kind `file`): folder scanned per indexer pass, changed documents re-read (no OCR), dropped when deleted or the folder is turned off; recall links to Settings → Files.
- Tests: 176 Rust (office formats, OCR of a noisy scan and a scanned PDF, vision request shape, restore/undo/pruning/isolation, memory indexing incl. hidden/link/image skipping); `e2e/media.mjs` with the live model (vision answer from a scan, OCR answer with vision off, XLSX and PPTX questions, folder file found by memory search, deleted file brought back from Settings); files/email/tools suites re-run.

**Remote access, step 1: identity and pairing** (2026-12-30)
- Design: paired devices reach the server from anywhere with no ports/VPN: Nostr relays to find each other, then direct WebRTC (TURN optional). Spike: str0m 0.26 with its pure-Rust crypto backend opened a DTLS data channel with headless Chromium (8.7 MB test binary).
- `core/src/remote.rs` + migration 0014: server identity (k256 Schnorr, encrypted in settings), settings (on/off, confirmation default on, relays, web app URL default GitHub Pages, name, optional TURN with encrypted credential), one-time pairing codes (128-bit, hashed, 10 min, single use), device keys proven by a BIP-340 signature over a domain-separated digest, pending requests with Allow/Deny (event + push), pre-approved operator codes, device list/rename/revoke, lookup by key for the transport (disabled users excluded).
- API: `/api/admin/remote`, `/api/remote{,/pairings,/pairings/pending,/pairings/{id}/decide,/devices}`, unauthenticated `/api/remote/pair` (rate-limited) and `/api/remote/pair/{id}`. CLI: `pair --user`, `config remote`. UI: Admin → Server → Remote access; Settings → Devices → Paired devices with the pairing dialog (QR, link, countdown, Allow/Deny inline); global toast. `ui/src/lib/pairing.ts` (noble curves) is the device side.
- Also: dialogs now have accessible names (Dialog sets aria-label); a bare `t-org-server` (no `serve`) now honours `T_ORG_BIND`.
- Tests: 182 Rust (pairing flows, forgeries, expiry, reuse, isolation, revoke, disabled users, settings validation, a digest vector shared with the TS tests); `e2e/pairing.mjs` (admin switch, dialog, simulated phone using pairing.ts, Allow, reuse refused, Deny, remove); QR verified by decoding with zbar.

**Remote access, step 2: the connection** (2026-12-30)
- `crates/server/src/remote/`: `nostr.rs` (NIP-01 events, verification, relay pool with reconnects), `signal.rs` (ECDH → HKDF → AES-256-GCM envelope; config/offer/pair/pair_status messages), `stun.rs` (binding request; `T_ORG_STUN_SERVERS`), `session.rs` (str0m peer on LAN + loopback sockets, srflx candidate, flow control by buffered amount), `tunnel.rs` (binary frames, requests dispatched through the API router with a `RemoteOrigin` extension, chunked bodies, cancel), `mod.rs` (host: follows the settings, answers paired keys only, rate-limits pairing, ends sessions of removed devices, publishes status), `dev_relay.rs` + example.
- `Auth` refuses tokens of other users on a device's connection; login as another user and registration are refused over it. Core: `RemoteIdentity` (sign/ECDH without exposing the key), connection config, status, change watch, `remote_device_active`.
- Browser client `ui/src/lib/remote/` (nostr, signal, client = fetch-compatible tunnel with streaming, uploads, abort, reconnect; remote = stored pairing + pairing over relays); `transport.ts` `apiFetch` used by the API layer, the event stream and calendar export. UI code is now erasable-syntax-only so Node runs it directly in tests.
- Tests: 188 Rust incl. `tests/remote.rs` (pair over a relay, config, WebRTC, API calls, 90 kB response, user binding, /api-only, forged events ignored, removal cuts the open session, switching off); `e2e/remote.mjs` in Chromium with direct API blocked: sign-in 0.9 s (local relay) / 1.9 s (public relays, one of which was down), notes, live updates, removal; other suites re-run.

**Remote access, step 3: the web app** (2026-12-30)
- `vite build --mode pages` → `ui/dist-pages`: base `./`, CSP meta allowing `wss:` (the server's own CSP stays strict), `REMOTE_APP` flag; manifest and service worker resolve everything against their scope (works at `/` and `/t-org/`, push click URLs too).
- `views/Connect.svelte` (scan with BarcodeDetector or jsQR, paste/open link, device name, waiting for approval), `lib/remoteState.svelte.ts` (reactive state, `#pair=` captured and removed from history), `components/RemoteIndicator.svelte` (sidebar + failure banner; hidden in the phone tab bar), offline screen that keeps the sign-in, This device card with Forget, API version check (`/api/health` gains `api`, `torg_server::API_VERSION`, `ui/src/lib/version.ts`).
- `.github/workflows/pages.yml` publishes it (check + test + build:pages).
- Tests: `e2e/webapp.mjs` serves the Pages build from a static server on another origin: Connect screen, QR scanned from Chromium's fake camera (a y4m made from the real pairing QR), approval, sign-in, notes, indicator "direct", service worker scope, server off → retry screen → back, pairing by opening the link (code removed from the URL), forget. Remote, pairing, push, tools, files, email and desktop suites re-run.

