# Phones

Two ways to use t-org on a phone, both talking to a t-org server (a home server,
or the desktop app with "Let other devices on my network connect").

## Away from home (remote access)

With remote access on (Admin → Server), pair the phone from Settings → Devices →
Pair a device: scan the QR code with the phone's camera. It opens the t-org web
app (GitHub Pages) and connects to your server from anywhere, with no router
setup or VPN. See [remote.md](remote.md).

## Web app (iPhone, iPad, Android)

Open the server's address in the browser and add it to the Home Screen
(Safari: Share → Add to Home Screen; Chrome: menu → Install app). It runs full
screen and works offline for the app shell.

### Push notifications

Settings → Profile → **Push notifications** → *Turn on for this device*. Reminders
and tool calls waiting for approval then arrive as system notifications even when
t-org is closed. Each device is listed with its push service; *Send a test
notification* checks delivery. Signing out of a device stops its pushes.

Requirements:
- **HTTPS** (browsers only allow push on secure origins; `localhost` is the
  exception). Put a reverse proxy with a certificate in front of the server.
- **iPhone/iPad**: iOS 16.4 or later, and only from the Home Screen app.

How it works: the server has a VAPID key pair (created on first use, stored
encrypted). Browsers subscribe at their vendor's push service (Google, Apple,
Mozilla); t-org encrypts each message for the subscription (RFC 8291) and signs
the request (RFC 8292). Push services see only the encrypted payload and the
endpoint. Endpoints must be https and public; expired ones (HTTP 404/410) are
removed, and ones that fail 10 times in a row are dropped. Tested against the
RFC 8291 test vector, an independent Python implementation, and Google's push
service through Chromium (`ui/e2e/push.mjs`).

## Android app

The desktop app's code also builds for Android (Tauri). On a phone it only
connects to a server: enter the address once, then it opens straight into
t-org. Notifications are shown natively while the app runs (Android 13+ asks for
permission the first time). Plain `http://` LAN servers are allowed.

Build: `.github/workflows/release.yml` (job `android`) builds a signed APK on a
`v*` tag or by hand (Actions → Release → Run workflow). Signing uses the
repository secrets `ANDROID_KEYSTORE_B64` (base64 of a `.jks`),
`ANDROID_KEYSTORE_PASSWORD` and `ANDROID_KEY_ALIAS`; without them the APK is
signed with a temporary key (installs fine, but each update needs an uninstall).

To create a key once:

```sh
keytool -genkeypair -keystore t-org.jks -alias t-org -keyalg RSA -keysize 3072 -validity 10000
base64 -w0 t-org.jks   # → ANDROID_KEYSTORE_B64
```

Local builds need the Android SDK + NDK, JDK 17, the Rust Android targets and the
Tauri CLI:

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install tauri-cli --version '^2'
export ANDROID_HOME=… NDK_HOME=$ANDROID_HOME/ndk/<version>
cd bins/t-org-desktop && cargo tauri android init && cargo tauri android build --apk
```

Limits: the Android app's notifications need it running (in the background is
fine until Android stops it). Notifications while it's fully closed would need
Firebase Cloud Messaging; use the web app's push for that meanwhile.
