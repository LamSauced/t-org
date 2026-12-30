#!/bin/bash
# Start a throwaway t-org server for browser tests (port 7730, data in target/e2e).
# Users: admin/adminpass123 (admin), bob/bobpass1234. Provider: local Basalt (muse-glimmer);
# override with MODEL_URL/MODEL (e.g. MODEL_URL=http://127.0.0.1:7733 MODEL=fake for the scripted model).
# Started with --allow-commands; users may reach local addresses (for Radicale and the MCP fixture).
# MCP fixture (HTTP, token t0k) on 7732: crates/core/tests/fixtures/mcp_server.py; fake model on 7733; fake SMTP on 7734;
# Nostr relay on 7745 (remote access).
set -e
cd "$(dirname "$0")/../.."
D=target/e2e
[ -f $D/pid ] && kill "$(cat $D/pid)" 2>/dev/null || true
[ -f $D/radicale.pid ] && kill "$(cat $D/radicale.pid)" 2>/dev/null || true
[ -f $D/mcp.pid ] && kill "$(cat $D/mcp.pid)" 2>/dev/null || true
[ -f $D/fake.pid ] && kill "$(cat $D/fake.pid)" 2>/dev/null || true
[ -f $D/smtp.pid ] && kill "$(cat $D/smtp.pid)" 2>/dev/null || true
[ -f $D/relay.pid ] && kill "$(cat $D/relay.pid)" 2>/dev/null || true
sleep 0.3
rm -rf $D; mkdir -p $D
# Throwaway CalDAV server for sync tests (user lam / davpass123) on port 7731.
printf 'lam:davpass123\n' > $D/users
radicale --server-hosts 127.0.0.1:7731 --storage-filesystem-folder $D/radicale --auth-type htpasswd \
  --auth-htpasswd-filename $D/users --auth-htpasswd-encryption plain --rights-type owner_only --logging-level warning --config "" > $D/radicale.log 2>&1 &
echo $! > $D/radicale.pid
python3 crates/core/tests/fixtures/mcp_server.py --http 7732 > $D/mcp.log 2>&1 &
echo $! > $D/mcp.pid
# Scripted model (ui/e2e/fake_model.py) on 7733 for deterministic tool-call tests.
python3 ui/e2e/fake_model.py 7733 > $D/fake.log 2>&1 &
echo $! > $D/fake.pid
# Fake SMTP server (password app-pass) on 7734; received mail in $D/mail.jsonl.
python3 ui/e2e/fake_smtp.py 7734 "$D/mail.jsonl" > $D/smtp.log 2>&1 &
echo $! > $D/smtp.pid
# Local Nostr relay for remote access (cargo build -p torg-remote --example dev_relay) on 7745.
if [ -x target/debug/examples/dev_relay ]; then
  target/debug/examples/dev_relay 127.0.0.1:7745 > $D/relay.log 2>&1 &
  echo $! > $D/relay.pid
fi
# Remote access in tests: no public STUN servers.
export T_ORG_STUN_SERVERS=""
B=(./target/debug/t-org-server --data-dir "$D")
export RUST_LOG=warn
# Downloaded models are shared between runs.
export T_ORG_MODELS_DIR="$PWD/target/models"
echo 'adminpass123' | "${B[@]}" user add admin --admin --password-stdin >/dev/null
echo 'bobpass1234' | "${B[@]}" user add bob --display-name "Bob Example" --password-stdin >/dev/null
"${B[@]}" provider add --name Basalt --base-url "${MODEL_URL:-http://localhost:8080}" --model "${MODEL:-muse-glimmer}" >/dev/null
RUST_LOG=info "${B[@]}" --allow-commands serve --bind 127.0.0.1:7730 > $D/server.log 2>&1 &
echo $! > $D/pid
for i in $(seq 1 100); do curl -s -o /dev/null 127.0.0.1:7730/api/health && break; sleep 0.1; done
TOK=$(curl -s 127.0.0.1:7730/api/auth/login -H 'content-type: application/json' -d '{"username":"bob","password":"bobpass1234"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
ATOK=$(curl -s 127.0.0.1:7730/api/auth/login -H 'content-type: application/json' -d '{"username":"admin","password":"adminpass123"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
curl -s -o /dev/null -X PUT 127.0.0.1:7730/api/admin/network -H "authorization: Bearer $ATOK" -H 'content-type: application/json' \
  -d '{"allow_user_private_urls":true,"allow_user_network_tools":true}'
curl -s -o /dev/null -X PUT 127.0.0.1:7730/api/me/chat-settings -H "authorization: Bearer $TOK" -H 'content-type: application/json' -d '{"reasoning_effort":"low"}'
for i in $(seq 1 100); do curl -s -o /dev/null 127.0.0.1:7731 && break; sleep 0.1; done
curl -s -o /dev/null -u lam:davpass123 -X PROPFIND -H 'Depth: 0' 127.0.0.1:7731/lam/
curl -s -o /dev/null -u lam:davpass123 -X MKCALENDAR 127.0.0.1:7731/lam/work/ -H 'content-type: application/xml' \
  --data '<c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop><d:displayname>Work</d:displayname></d:prop></d:set></c:mkcalendar>'
echo "server pid $(cat $D/pid) on http://127.0.0.1:7730"
