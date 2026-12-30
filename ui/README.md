# t-org web UI

Svelte 5 + Vite + TypeScript single-page app. The same UI is served by the
server (browser / iOS home-screen app) and will be wrapped by the desktop and
Android shells.

## Develop

```sh
npm ci
cargo run -p t-org-server -- serve      # API on :7700 (in another terminal)
npm run dev                             # UI on :5173, proxies /api to :7700
```

## Build into the server

The server embeds `ui/dist` in **release** builds (debug builds read it from
disk at runtime). Build the UI first:

```sh
npm ci && npm run build
cargo build --release -p t-org-server
```

Without `ui/dist` the server still runs and shows a short "UI not built" page.

## Checks

```sh
npm run check     # svelte-check (TypeScript), warnings fail
npm test          # unit tests (SSE parser, date math, markdown sanitizer)
```

Each suite expects a fresh server: run `e2e/server.sh` before each one.

Browser tests drive the system Chromium (`/usr/bin/chromium`, override with
`CHROMIUM=`) through `playwright-core` against a throwaway server:

```sh
cargo build -p t-org-server && npm run build
bash e2e/server.sh          # server on :7730, Radicale :7731, MCP fixture :7732, scripted model :7733
                            # (needs radicale; chat uses Basalt on :8080 unless MODEL_URL/MODEL are set)
node e2e/smoke.mjs          # login, streamed chat with a tool call, phone layout (live model)
node e2e/full.mjs           # calendar, tasks, notes, reminders, settings, CalDAV sync, admin invites
node e2e/tools.mjs          # MCP servers, custom tools, approve/deny in chat (scripted model)
node e2e/files.mjs          # read an uploaded PDF, working folder: create freely, edit with a diff after approval (live model)
node e2e/webapp.mjs         # the GitHub Pages build on another origin: scan the QR (fake camera), approve, use, offline, forget (npm run build:pages + dev_relay)
node e2e/remote.mjs         # remote access in Chromium with direct /api blocked: pair over a relay, app over WebRTC (needs dev_relay)
node e2e/pairing.mjs        # remote access: pairing dialog, a simulated phone, Allow/Deny, one-time codes, removing
node e2e/media.mjs          # vision on/off (image vs OCR), spreadsheet, slides, folder files in memory, restore (live vision model)
node e2e/email.mjs          # email account, draft → approve → send batch with the live model (fake SMTP on :7734)
node e2e/push.mjs           # web push: subscribe at Google's push service, test push + real reminder arrive (needs internet)
node e2e/memory.mjs         # built-in embeddings (downloads ~650 MB into target/models once), index, recall in chat
                            # (live Basalt); EMBED_MODE=server EMBED_URL=… for an embedding server
```

Screenshots land in `e2e/out/`. `node e2e/icons.mjs` re-renders the PNG icons
from `public/icon.svg`.

## Notes

- Auth is a bearer token in `localStorage`; streams (chat replies, `/api/stream`)
  use `fetch` because `EventSource` can't send headers.
- Model output and notes are rendered with `marked` and sanitized with DOMPurify.
- Times are shown in the user's time zone (Settings → Assistant), not
  necessarily the browser's; the server sends instants (`starts_at`) for that.
- The service worker caches only the app shell, never `/api` responses.
