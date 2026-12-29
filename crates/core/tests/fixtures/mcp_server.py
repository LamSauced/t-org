#!/usr/bin/env python3
"""Minimal MCP server for tests, written from the spec (no SDK).

    mcp_server.py                 # stdio (newline-delimited JSON-RPC)
    mcp_server.py --http PORT     # streamable HTTP on 127.0.0.1:PORT, path /mcp,
                                  # requires "Authorization: Bearer t0k"

Tools: echo (read-only), write (records its argument; `notes` lists them), fail.
"""
import json
import sys
import uuid

NOTES = []
TOOLS = [
    {"name": "echo", "description": "Echo the text back.",
     "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
     "annotations": {"readOnlyHint": True}},
    {"name": "write", "description": "Store a line of text.",
     "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
    {"name": "notes", "description": "List stored lines.", "inputSchema": {"type": "object"},
     "annotations": {"readOnlyHint": True}},
    {"name": "fail", "description": "Always fails.", "inputSchema": {"type": "object"}},
]


def handle(msg):
    """Return a response dict, or None for notifications."""
    method = msg.get("method")
    mid = msg.get("id")
    if mid is None:
        return None
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18",
                  "capabilities": {"tools": {}},
                  "serverInfo": {"name": "fixture", "version": "1.0"}}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        p = msg.get("params", {})
        name, args = p.get("name"), p.get("arguments") or {}
        if name == "echo":
            result = {"content": [{"type": "text", "text": "echo: " + str(args.get("text"))}]}
        elif name == "write":
            NOTES.append(str(args.get("text")))
            result = {"content": [{"type": "text", "text": "stored"}]}
        elif name == "notes":
            result = {"content": [{"type": "text", "text": json.dumps(NOTES)}]}
        elif name == "fail":
            result = {"content": [{"type": "text", "text": "it broke"}], "isError": True}
        else:
            return {"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": "unknown tool"}}
    else:
        return {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}}
    return {"jsonrpc": "2.0", "id": mid, "result": result}


def stdio():
    print("fixture MCP server starting", file=sys.stderr, flush=True)
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        resp = handle(json.loads(line))
        if resp is not None:
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()


def http(port):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    sessions = set()

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def reply(self, code, body=None, headers=()):
            data = b"" if body is None else json.dumps(body).encode()
            self.send_response(code)
            if body is not None:
                self.send_header("Content-Type", "application/json")
            for k, v in headers:
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def authorized(self):
            if self.path != "/mcp":
                self.reply(404)
                return False
            if self.headers.get("Authorization") != "Bearer t0k":
                self.reply(401, {"error": "unauthorized"})
                return False
            return True

        def do_POST(self):
            if not self.authorized():
                return
            msg = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
            headers = []
            if msg.get("method") == "initialize":
                sid = uuid.uuid4().hex
                sessions.add(sid)
                headers.append(("Mcp-Session-Id", sid))
            elif self.headers.get("Mcp-Session-Id") not in sessions:
                self.reply(404, {"error": "unknown session"})
                return
            resp = handle(msg)
            if resp is None:
                self.reply(202)
            else:
                self.reply(200, resp, headers)

        def do_GET(self):
            self.reply(405)

        def do_DELETE(self):
            sessions.discard(self.headers.get("Mcp-Session-Id"))
            self.reply(200)

    srv = ThreadingHTTPServer(("127.0.0.1", port), H)
    print("listening", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--http":
        http(int(sys.argv[2]))
    else:
        stdio()
