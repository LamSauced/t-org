# TODO

Open work as of 2026-12-29 (after M7; next: M8). Milestone detail lives in PLAN.md.

## Milestones
- [x] **M6 – Memory** (2026-12-29): see PLAN.md / docs/memory.md.
- [x] **M6.1 – Built-in embeddings by default** (2026-12-29): Qwen3-Embedding-0.6B in-process; server/off as options.
- [x] **M7 – Desktop** (2026-12-29): see PLAN.md / docs/desktop.md. Verified on Linux only.
- [ ] **M8 – Mobile**: Android APK; web push so reminders reach phones (incl. iOS home-screen app) while closed.
- [ ] **HTTPS** (deferred): needed for phone PWA install/offline/notifications, Google/Microsoft sign-in,
      and to keep tokens off the LAN in clear text. Short term: reverse proxy (e.g. Caddy) in front.

## Deployment
- [ ] `docs/deploy.md`: build, install, systemd unit, reverse proxy (Caddy) example, backups
      (`t-org.db` + `master.key`).
- [ ] Packaging: Dockerfile; release artifacts exist via `.github/workflows/release.yml` (draft releases).

## Desktop
- [ ] Run the Windows and macOS builds (CI produces them; untested on real machines).
- [ ] Code signing (Windows Authenticode, macOS Developer ID + notarization) so installers don't warn.
- [ ] Auto-update (tauri-plugin-updater + signed update manifests).
- [ ] First push of the workflows to GitHub (never run yet): check `ci.yml` and `release.yml` pass.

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
- Memory: a smaller built-in model option for low-memory machines (e.g. a BERT-size model); a "search everything" box in the
  UI (the API exists: `/api/memory/search`); summaries of long conversations instead of per-message chunks;
  a vector index if anyone's data outgrows brute force.

