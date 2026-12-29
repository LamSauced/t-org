# TODO

Open work as of 2026-12-29 (after M6). Milestone detail lives in PLAN.md.

## Milestones
- [x] **M6 – Memory** (2026-12-29): see PLAN.md / docs/memory.md.
- [ ] **M7 – Desktop**: Tauri app (connect to a server or host locally), tray, native notifications,
      start on login, CI builds for Windows/macOS/Linux.
- [ ] **M8 – Mobile**: Android APK; web push so reminders reach phones (incl. iOS home-screen app) while closed.
- [ ] **HTTPS** (deferred): needed for phone PWA install/offline/notifications, Google/Microsoft sign-in,
      and to keep tokens off the LAN in clear text. Short term: reverse proxy (e.g. Caddy) in front.

## Deployment
- [ ] `docs/deploy.md`: build, install, systemd unit, reverse proxy (Caddy) example, backups
      (`t-org.db` + `master.key`).
- [ ] Packaging: Dockerfile and/or release artifacts (part of M7 CI).

## Needs outside setup
- [ ] Verify Google sync against real Google (register an OAuth client; needs an HTTPS public URL).
- [ ] Verify Microsoft sync against real Outlook (register an Entra app).
- [ ] Try other CalDAV servers (Fastmail, iCloud, Nextcloud); only Radicale is tested.

## Follow-ups
- MCP: resources and prompts, OAuth for remote servers, `tools/list_changed` (manual reconnect for now).
- Approvals: human-readable summaries ("Delete note 'Old shopping list'") instead of raw JSON.
- Calendar: complete one instance of a recurring task, "this and following" edits, Graph delta queries,
  drag-to-move, VTIMEZONE blocks in exports.
- Chat: per-conversation model picker, context-window-aware history trimming, offline editing.
- Providers: per-user access lists and usage limits for shared providers.
- Memory: in-process embeddings (`fastembed`) as an optional build feature; a "search everything" box in the
  UI (the API exists: `/api/memory/search`); summaries of long conversations instead of per-message chunks;
  a vector index if anyone's data outgrows brute force.

