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

Browser tests drive the system Chromium (`/usr/bin/chromium`, override with
`CHROMIUM=`) through `playwright-core` against a throwaway server:

```sh
cargo build -p t-org-server && npm run build
bash e2e/server.sh          # server on :7730 + Radicale on :7731 (needs radicale, and Basalt on :8080 for chat)
node e2e/smoke.mjs          # login, streamed chat with a tool call, phone layout
node e2e/full.mjs           # calendar, tasks, notes, reminders, settings, CalDAV sync, admin invites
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
