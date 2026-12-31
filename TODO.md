# TODO

Open work as of 2026-12-30 (all planned milestones done; deployment docs + Docker in place). Milestone detail lives in PLAN.md.

## Milestones
- [x] **M6 – Memory** (2026-12-29): see PLAN.md / docs/memory.md.
- [x] **M6.1 – Built-in embeddings by default** (2026-12-29): Qwen3-Embedding-0.6B in-process; server/off as options.
- [x] **M7 – Desktop** (2026-12-29): see PLAN.md / docs/desktop.md. Verified on Linux only.
- [x] **M8 – Mobile** (2026-12-29): web push + Android app; see PLAN.md / docs/mobile.md.
- [ ] **HTTPS** (deferred): needed for phone PWA install/offline/notifications, Google/Microsoft sign-in,
      and to keep tokens off the LAN in clear text. Short term: reverse proxy (e.g. Caddy) in front.

## Deployment
- [x] `docs/deploy.md`: Docker Compose + Caddy (HTTPS), Docker alone, binary + systemd, LAN HTTPS, config, backups, upgrades.
- [x] `Dockerfile` (+ `deploy/compose.yaml`, `deploy/Caddyfile`, `deploy/t-org.service`); image tested (build, run,
      admin via `docker exec`, HTTPS + live events through Caddy).
- [ ] Publish images (e.g. GHCR from `release.yml`) and multi-arch (arm64) builds.

## Desktop
- [ ] Run the Windows and macOS builds (CI produces them; untested on real machines).
- [ ] Later: code signing (Windows Authenticode, macOS Developer ID + notarization). Unsigned while testing.
- [ ] Auto-update (tauri-plugin-updater + signed update manifests).
- [ ] CI: first `ci.yml` run hit a full runner disk while linking tests (lld SIGBUS); fixed by smaller debug
      info (deps without it; CI line-tables-only), freeing ~20 GB of unused runner toolchains and checking the
      slim build instead of building it (simulated: 4.1 GB total). Re-run and confirm; `release.yml` not run yet.

## Mobile
- [ ] Run the Android CI job and install the APK on a phone (no Android SDK on the dev machine).
- [ ] Later: a permanent signing key as repository secrets (`ANDROID_KEYSTORE_B64`, …). Until then CI signs
      with a temporary key (Android can't install unsigned APKs; updates need an uninstall).
- [ ] Verify push on iPhone (iOS 16.4+, Home Screen app) once the server is behind HTTPS.
- [ ] Notifications with the Android app fully closed: Firebase Cloud Messaging (needs a Firebase project).
- [ ] iOS app (Tauri iOS) if wanted; the Home Screen web app covers it for now.

## Needs outside setup
- [ ] **Google Calendar REST API v3 sync** (enabled by default; tested against mocks): verify with a real Google Cloud OAuth client (see `docs/google-sync.md`).
- [ ] **Microsoft (Outlook) sync (work in progress, turned off)**: verify against a real Entra app (`--experimental-oauth-sync`), then enable by default and drop the "coming soon" UI.
- [ ] Try other CalDAV servers (Fastmail, iCloud, Nextcloud); only Radicale is tested.

## Telegram bot bridge (built 2026-12-30)
- [x] Outbound HTTPS long-polling bridge (`getUpdates`): encrypted bot token in Admin → Server, one-time `/link` / `?start=` deep-link codes in Settings → Devices.
- [x] One active conversation per linked chat (`/new`, `/cancel`, `/status`, `/help`), inline tool approval buttons (`Approve` / `Always` / `Deny`), calendar & task reminder forwarding.
- [ ] Verify live with a real `@BotFather` token.

## Email (built 2026-12-30)
- [x] SMTP account per user, draft → approve → send batches (docs/email.md).
- [x] Attachments (uploaded files, notes, events as .ics, text files) and HTML (Markdown → safe HTML).
- [x] Inline CID image attachments in Markdown HTML email (`inline: true`, `cid`).
- [ ] Reading the inbox (IMAP) if wanted; Gmail/Outlook sign-in instead of app passwords once verified.

## Files (built 2026-12-30)
- [x] Assistant reads uploads (text, PDF, DOCX, ODT) and works in a per-user folder (docs/files.md).
- [x] Spreadsheets (XLSX/XLS/ODS), slides (PPTX/ODP), OCR for images and scanned PDFs (ocrs, in-process).
- [x] Images for vision models (per-provider switch, `view_image`); OCR text for the others.
- [x] Working-folder files and uploaded files indexed in memory; earlier versions listed and restorable (UI + assistant, ask first).
- [x] Image thumbnails with lightbox preview in chat (and composer pending thumbnails).
- [x] Vision auto-detection from provider `/models` metadata (`capabilities.vision`, `input_modalities`, `meta.multimodal`).
- [ ] Follow-ups: CCITT/JBIG2 scans (fax-style PDFs); OCR languages beyond Latin script; watching a custom folder for changes instead of rescanning.

## Remote access (started 2026-12-30; design in docs/remote.md)
- [x] Step 1: server identity, pairing (QR/link, one-time codes, Allow/Deny on by default, users pair their own
      devices), paired devices list (rename/remove), Admin → Server settings, `t-org-server pair`, `config remote`.
- [x] Step 2: the connection: Nostr signaling (signed + encrypted, paired keys only), WebRTC via str0m with STUN,
      API + live events over the data channel through the existing routes (device acts only as its user), flow
      control, removal closes open sessions, admin status; browser client (`ui/src/lib/remote/`); dev relay.
      Tested with Rust (str0m client) and Chromium, through a local relay and the public ones.
- [x] Step 3: web app on GitHub Pages: `build:pages` (relative paths, own CSP allowing wss:), Connect screen
      (camera QR scan via BarcodeDetector/jsQR, paste or open the link), waiting-for-approval, indicator (direct /
      relayed / can't reach + retry), offline screen, Forget this server, API version check, Pages workflow,
      subfolder-safe manifest + service worker.
- [x] Step 4: desktop and Android: "connect to a paired server" in the launcher.
- [ ] Step 5: tests across two simulated NATs, relay-only (TURN), tampered server key, revoked device, relays down.
- [ ] Later: passkeys / TOTP for remote sign-in; limits on what remote sessions may do (commands/folders);
      trickle ICE (faster connects on slow networks); a reconnect test that drops the connection mid-stream;
      TURN on the server side (today TURN is used by the device only, which covers most networks).

## Follow-ups
- MCP: resources and prompts, OAuth for remote servers, `tools/list_changed` (manual reconnect for now).
- [x] Approvals: human-readable summaries for deletes, email, MCP tools, and custom HTTP/shell tools.
- Calendar: complete one instance of a recurring task, "this and following" edits, Graph delta queries,
  drag-to-move, VTIMEZONE blocks in exports.
- Chat: context-window-aware history trimming, offline editing.
- [x] Chat: per-conversation model picker.
- Providers: per-user access lists and usage limits for shared providers.
- Memory: a smaller built-in model option for low-memory machines (e.g. a BERT-size model); summaries of long conversations instead of per-message chunks;
  a vector index if anyone's data outgrows brute force.
- [x] Memory: "search everything" modal in the UI (`Ctrl+K` / `⌘K` and nav Search button).

