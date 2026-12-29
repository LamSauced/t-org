#!/usr/bin/env python3
"""Scripted OpenAI-compatible model for browser tests: fake_model.py PORT

A user message "CALL <tool> <json args>" makes the model call that tool; after
a tool result it answers "Tool result: ..."; anything else gets "OK.".
"""
import json
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def chunk(delta, finish=None):
    return "data: " + json.dumps({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}) + "\n\n"


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        body = json.dumps({"data": [{"id": "fake"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        last = req["messages"][-1]
        m = re.match(r"CALL (\S+) (\{.*\})\s*$", last.get("content") or "", re.S) if last["role"] == "user" else None
        if m:
            out = chunk({"tool_calls": [{"index": 0, "id": "call_" + str(abs(hash(last["content"])) % 10**8),
                                         "type": "function", "function": {"name": m.group(1), "arguments": m.group(2)}}]})
            out += chunk({}, "tool_calls")
        elif last["role"] == "tool":
            out = chunk({"content": "Tool result: " + last["content"]}, "stop")
        else:
            out = chunk({"content": "OK."}, "stop")
        out += "data: [DONE]\n\n"
        data = out.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
