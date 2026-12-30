# Deploying t-org

t-org is one server program (`t-org-server`) with the web UI built in. Everything
it stores lives in one data directory. Pick one of:

| Setup | When |
|---|---|
| [Docker Compose with Caddy](#docker-compose-with-https) | A home server or VPS, reachable over HTTPS (recommended: phones get push notifications and the installable app) |
| [Docker alone](#docker-alone) | Try it out, or you already run a reverse proxy |
| [Binary + systemd](#binary-and-systemd) | No Docker |
| [Desktop app](desktop.md) | One computer hosts it for the household ("On this computer", optionally open to the LAN) |

After any of them: [first steps](#first-steps).

## Docker Compose with HTTPS

Needs a domain name pointing at the machine and ports 80 and 443 reachable
(Caddy gets and renews a Let's Encrypt certificate by itself).

```sh
git clone <this repo> t-org && cd t-org/deploy
T_ORG_DOMAIN=org.example.com docker compose up -d --build
docker compose exec t-org t-org-server user add yourname --admin   # prints a password
```

Open `https://org.example.com` and sign in. Put `T_ORG_DOMAIN=…` in a `.env` file
next to `compose.yaml` so later `docker compose` commands pick it up.

Files: `deploy/compose.yaml`, `deploy/Caddyfile`, `Dockerfile` (multi-stage build;
the runtime image is Debian slim, ~170 MB, runs as uid 10001, data in the
`t-org-data` volume).

### HTTPS on a LAN without a public domain

Caddy can act as its own certificate authority. In `deploy/Caddyfile`, replace
the site block with the commented `tls internal` one (list the names/addresses
you'll use, e.g. `t-org.lan, 192.168.1.20`), then install Caddy's root
certificate on each device once:

```sh
docker compose exec caddy cat /data/caddy/pki/authorities/local/root.crt > t-org-root.crt
```

- Android: Settings → Security → Encryption & credentials → Install a certificate → CA certificate.
- iPhone/iPad: open the file, install the profile (Settings → General → VPN & Device
  Management), then enable it under Settings → General → About → Certificate Trust Settings.
- Windows/macOS/Linux: add it to the system's trusted roots.

## Docker alone

```sh
docker build -t t-org .
docker run -d --name t-org --restart unless-stopped -p 7700:7700 -v t-org-data:/data t-org
docker exec -it t-org t-org-server user add yourname --admin
```

Then open `http://<machine>:7700`. Plain HTTP works for browsers on a computer;
phones need HTTPS for push and for installing the app (see above).

Build options: `--build-arg FEATURES=slim` leaves out the built-in embedding model
(no ~650 MB download, memory search uses an embedding server or keywords).

## Binary and systemd

Build (or download from a release: `t-org-server-linux-x86_64` etc.):

```sh
cd ui && npm ci && npm run build && cd ..
cargo build --release -p t-org-server        # target/release/t-org-server
```

Install with the unit in `deploy/t-org.service` (hardened: no new privileges,
read-only system, only the data directory writable):

```sh
sudo install -m755 target/release/t-org-server /usr/local/bin/
sudo useradd --system --home-dir /var/lib/t-org --create-home --shell /usr/sbin/nologin t-org
sudo cp deploy/t-org.service /etc/systemd/system/ && sudo systemctl daemon-reload
sudo -u t-org t-org-server --data-dir /var/lib/t-org user add yourname --admin
sudo systemctl enable --now t-org
journalctl -u t-org -f
```

The unit binds `127.0.0.1:7700` for a reverse proxy on the same machine. Without
one, set `T_ORG_BIND=0.0.0.0:7700`. A minimal Caddy config for the systemd setup:

```
org.example.com {
	reverse_proxy 127.0.0.1:7700
}
```

Any proxy works if it passes Server-Sent Events through unbuffered
(`/api/stream`, `/api/conversations/*/messages`). Caddy does by default; for
nginx use `proxy_buffering off;` and a long `proxy_read_timeout` on those paths.

## First steps

1. **Sign in** as the admin you created.
2. **Add a chat model**: Settings → Models (any OpenAI-compatible server:
   llama.cpp, Ollama, LM Studio, vLLM, OpenAI…), or from the command line:
   `t-org-server provider add --name Local --base-url http://host:8080 --model <model>`.
   From the Docker container, a server on the Docker host is `http://host.docker.internal:<port>`.
   For a vision model add `--vision` (or tick "The model can see images") so attached images are sent to it.
3. **Memory**: the built-in embedding model (Qwen3-Embedding-0.6B) downloads in the
   background on first start (~650 MB into `<data dir>/models`); Admin → Memory shows
   progress. Alternatives there: an embedding server, or off (keywords only).
4. **Invite people**: Admin → Invites creates single-use links.
5. **Network policy**: Admin → Server. Regular users can't point providers, CalDAV,
   MCP servers or web tools at your local network unless you allow it there.
6. **Phones**: open the HTTPS address, add to the Home Screen, then Settings →
   Profile → Push notifications ([docs/mobile.md](mobile.md)).

## Configuration

Command-line flags, environment variables, or a TOML file (`--config`, default
`<config dir>/t-org/config.toml`, e.g. `~/.config/t-org/config.toml`):

| Setting | Flag / environment | Config file | Default |
|---|---|---|---|
| Listen address | `--bind` / `T_ORG_BIND` | `bind` | `127.0.0.1:7700` |
| Data directory | `--data-dir` / `T_ORG_DATA_DIR` | `data_dir` | `~/.local/share/t-org` (Linux) |
| Models directory | `--models-dir` / `T_ORG_MODELS_DIR` | `models_dir` | `<data dir>/models` |
| Commands (stdio MCP servers, shell tools) | `--allow-commands` / `T_ORG_ALLOW_COMMANDS` | `allow_commands` | off |
| Admins choose a working folder on this machine | `--allow-folders` / `T_ORG_ALLOW_FOLDERS` | `allow_folders` | off |
| Remote access (paired devices from anywhere) | `t-org-server config remote --state on` | Admin → Server | off ([remote.md](remote.md)) |
| STUN servers for remote access | `T_ORG_STUN_SERVERS` (comma-separated, empty = none) | | Google, Cloudflare |
| Google/Microsoft sync (work in progress) | `--experimental-oauth-sync` / `T_ORG_EXPERIMENTAL_OAUTH_SYNC` | `experimental_oauth_sync` | off |
| Session lifetime (days, sliding) | | `session_ttl_days` | 90 |
| Invite validity (hours) | | `invite_ttl_hours` | 168 |
| Master key (instead of `<data dir>/master.key`) | `T_ORG_MASTER_KEY` (base64) | | |
| Log level | `RUST_LOG` | | `info` |

Other admin settings (public URL, network policy, embedding model) live in the
database: Admin pages or `t-org-server config …` (`config show` prints them).

### Google and Microsoft calendar sync

Work in progress: built and tested against mocks, not yet verified with the real
services, so it's off and the app shows it as "coming soon". Use CalDAV (iCloud,
Fastmail, Nextcloud, Radicale…) meanwhile. To experiment anyway, start the server
with `--experimental-oauth-sync` and follow docs/google-sync.md /
docs/microsoft-sync.md.

## Backups

Back up the data directory. What matters:

- `t-org.db` (+ `-wal`, `-shm` while running): all data.
- `master.key`: encrypts stored passwords, API keys and tokens. **Without it those
  are unreadable**; keep a copy somewhere other than the database backup.
- `models/` can be skipped (downloaded again: the embedding model and the OCR models).
- `workspaces/` and `workspace-history/`: managed working folders and earlier versions of their files.

Consistent copy while running (systemd install, needs `sqlite3`):

```sh
sudo -u t-org sqlite3 /var/lib/t-org/t-org.db ".backup '/var/backups/t-org-$(date +%F).db'"
```

Docker (stops t-org briefly):

```sh
docker compose stop t-org
docker run --rm -v deploy_t-org-data:/data:ro -v "$PWD":/backup debian:bookworm-slim \
  tar czf /backup/t-org-$(date +%F).tgz --exclude=./models -C /data .
docker compose start t-org
```

(The volume is named `<project>_t-org-data`; `docker volume ls` shows it.)
Restore by putting the files back into an empty data directory before starting.

## Upgrades

Back up, then replace the binary or rebuild the image
(`docker compose up -d --build`) and restart. Database migrations run on start and
are forward-only: an older t-org refuses a database from a newer one.

## Clients

- **Browser / Home Screen app**: just the server's address.
- **Desktop app** ([desktop.md](desktop.md)) and **Android app** ([mobile.md](mobile.md)):
  release builds are unsigned for now. Windows SmartScreen: *More info → Run anyway*.
  macOS: right-click the app → *Open* (or `xattr -d com.apple.quarantine /Applications/t-org.app`).
  Android: allow "Install unknown apps" for the browser or file manager you open the APK with.
