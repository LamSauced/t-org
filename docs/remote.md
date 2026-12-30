# Remote access

Reach your t-org from anywhere with internet access (mobile data, another
Wi-Fi, abroad) without opening ports, configuring the router, or installing a
VPN. Only devices you pair can connect, and they still sign in.

> **Status:** pairing, the connection, the web app for phones, and paired
> mode in the desktop/Android launcher are built and tested. Still to come:
> TURN support in the native desktop/Android paired client (see TODO.md).

## How it works

- **Identity.** The server has a key pair (secp256k1 / BIP-340 Schnorr, the
  type Nostr uses), created on first use and stored encrypted in the database.
  Its public key is shown under Admin → Server → Remote access → Advanced.
  Devices only accept a server that proves it holds the private key.
- **Paired devices.** Each device makes its own key pair when pairing. The
  server only talks to registered device keys, so unpaired devices can't even
  reach the sign-in page. Removing a device makes its key stop working at once.
- **Finding each other:** through public Nostr relays (defaults:
  `relay.damus.io`, `nos.lol`, `relay.primal.net`; any can be swapped; one
  being down doesn't matter). Messages are ephemeral events (kind 25050,
  relays don't store them) signed by the sender's key and encrypted for the
  recipient (ECDH → HKDF-SHA256 → AES-256-GCM). The server only answers paired
  device keys (plus pairing requests with a valid code); the device only
  accepts answers signed by the server key from its QR code.
- **The connection:** WebRTC (the server side is str0m, pure Rust). The
  server's signed answer pins the connection's DTLS fingerprint, so nobody in
  between (relay, network) can intercept it. Through NATs via STUN (defaults:
  Google's and Cloudflare's public STUN servers; `T_ORG_STUN_SERVERS` overrides,
  empty = none). An optional TURN relay (Cloudflare and metered.ca have free
  tiers) helps on networks that block direct connections for browser clients
  (the native desktop/Android paired client currently uses STUN only); traffic
  stays encrypted end to end.
- **Inside the connection:** the app's normal API requests and live event
  stream, carried in frames over the data channel and handled by the same
  routes as HTTP, so sign-in, permissions and limits are unchanged. A device
  may only act as the user it was paired for (signing in as anyone else is
  refused), and only `/api/` is reachable. Removing a device (or disabling its
  user) also closes its open connections.
- **Status:** Admin → Server → Remote access shows the relays connected, open
  connections and the server's public address (`GET /api/admin/remote`).

## Turning it on

Admin → Server → **Remote access** → On, or:

```sh
t-org-server config remote --state on        # --confirm on|off, --relays, --web-app-url, --name
t-org-server config show                     # includes the remote settings and server key
```

**New devices must be allowed from a signed-in device** is on by default:
someone who gets hold of a pairing link still can't pair without your OK.

## The web app (phones, any browser)

Remote devices open t-org from **GitHub Pages**
(`https://lamsauced.github.io/t-org/` by default; Admin → Server → Remote
access → Advanced to use another copy). It's the same app, built with
`npm run build:pages` and published by `.github/workflows/pages.yml`
(one-time: repository Settings → Pages → Source: "GitHub Actions"). It has no
server behind it: everything goes to your server through the relays and the
encrypted connection, and its security policy only allows those connections.

- First visit: **Connect to your t-org**: scan the pairing QR code with the
  camera, or paste the link (opening the link directly works too; the code is
  removed from the address bar). After you allow the device, sign in as usual.
- It can be added to the Home Screen like the normal web app, and push
  notifications work (the server sends them to the browser's push service).
- The sidebar shows the connection (`<server> · direct` or `· relayed`); if the
  server can't be reached, a screen or banner offers to retry. Settings →
  Devices → This device → **Forget this server** unpairs it on the device.
- The app checks the server's API version (`/api/health` → `api`) and says
  which side to update if they don't match.

Anyone can host their own copy (any static host with HTTPS): build with
`npm run build:pages`, publish `ui/dist-pages`, and set the address in the
remote access settings. Whoever hosts the app's files could change them, so use
a copy you trust; the desktop and Android apps carry the app inside.

## Pairing a device

Settings → Devices → **Pair a device** shows a QR code and a link, valid for 10
minutes and for one device. Scan it with the phone's camera or open the link on
it. With confirmation on, the dialog then asks "<device> wants to connect" with
**Allow** / **Deny** (a notice and a push notification appear too). Any user
can pair their own devices.

On a server without a screen, the operator can pair from the terminal (no
confirmation needed, since they're at the server):

```sh
t-org-server pair --user yourname            # prints a QR code and the link
```

Paired devices are listed under Settings → Devices with when they last
connected; rename or remove them there.

## What's in the QR code / link

`https://<web app>/#pair=<base64url JSON>` with the server's public key, the
one-time code, the relays and the server name. The part after `#` is never sent
to the web host. The code is 128 random bits, stored only as a hash, and used
up by the first device that presents it (even if that device is then denied).

The device sends `{code, device_key, device_name, signature}` to
`POST /api/remote/pair`, where the signature is BIP-340 Schnorr over
SHA-256(`t-org/pair/v1\n<server key>\n<code>\n<device key>\n<device name>`)
(`ui/src/lib/pairing.ts`, `crates/core/src/remote.rs`; both test the same
vector). Failed codes count against the login rate limiter. The device polls
`GET /api/remote/pair/<request id>?device_key=…` for the decision. Remote
devices do the same through the relays (`pair` / `pair_status` messages).

## Trying it locally

```sh
cargo build -p torg-remote --example dev_relay && target/debug/examples/dev_relay 127.0.0.1:7745
t-org-server config remote --state on --relays ws://127.0.0.1:7745
```

Tests: `cargo test -p torg-server --test remote` (a str0m client plays the
phone, through a local relay) and `ui/e2e/remote.mjs` (headless Chromium with
all direct API requests blocked; `RELAYS=wss://…` tries public relays).
