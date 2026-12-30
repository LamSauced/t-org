# Desktop app

`bins/t-org-desktop` is a Tauri 2 app for Windows, macOS and Linux. It shows the
same web UI as the browser, either from a t-org server it runs itself or from
one elsewhere.

## Using it

On first start a launcher asks where t-org should run:

- **On this computer**: a full t-org server runs inside the app (data in the
  app's data folder, `server/` inside it, e.g. `~/.local/share/org.torg.app/server`
  on Linux). It listens on `127.0.0.1:7700` (next free port up to 7709), or on
  all interfaces with "Let other devices on my network connect", so phones and
  other computers can use it too. The first start creates the admin account and
  downloads the built-in search model (~650 MB) in the background. (Google and
  Microsoft sync, a work in progress, would redirect to `http://127.0.0.1:<port>`.)
- **Connect to a t-org server**: enter its address (`192.168.1.20:7700`,
  `https://org.example.com`); the app checks it answers like a t-org server.

The choice is remembered (`desktop.json` in the app's config folder). Tray menu:
Open, Open in browser, Switch server…, Start at login, Quit. Closing the window
keeps t-org running in the tray (the hosted server stays up and reminders keep
arriving as system notifications); Quit stops it. Starting it again focuses the
running instance. "Start at login" starts it minimized to the tray.

## Security

- App commands (start the server, create the first account, choose a server)
  are allowed only for the bundled launcher page (`capabilities/launcher.json`).
- Server pages get one native ability: showing notifications, granted at runtime
  for that server's origin only (checked: calling app commands from a server page
  is refused).
- The window navigates only within the launcher and the chosen server; other
  links and pop-ups (including Google/Microsoft sign-in) open in the system browser.

## Building

Linux needs `webkit2gtk-4.1`, `libsoup-3.0`, `librsvg` and `ayatana-appindicator3`
(development packages). Build the web UI first; the hosted server serves it.

```sh
cd ui && npm ci && npm run build && cd ..
cargo build --release -p t-org-desktop        # target/release/t-org-desktop (~36 MB)
```

Installers (`.deb`, `.rpm`, AppImage, `.msi`/NSIS, `.dmg`) need the Tauri CLI:
`cargo install tauri-cli --version '^2'` then `cargo tauri build` in
`bins/t-org-desktop`, or push a `v*` tag: `.github/workflows/release.yml` builds
all platforms with `tauri-action` (plus the headless server binaries) into a draft
release. Installers are unsigned for now (see docs/deploy.md → Clients for opening them).

## Tests

`bins/t-org-desktop/tests/e2e.py` drives the real app through `WebKitWebDriver`
(Linux), with isolated config/data folders in `target/desktop-test`:

```sh
cargo build -p t-org-desktop
bash ui/e2e/server.sh                                          # optional: a remote server to switch to
python3 bins/t-org-desktop/tests/e2e.py http://127.0.0.1:7730  # APP=… to test a release build
```

It checks first-run hosting and account setup, sign-in, notifications from the
server page, that server pages can't call app commands, that other sites don't
load in the window, resuming signed in after a restart, and switching to a
remote server. The window appears on screen while it runs.
