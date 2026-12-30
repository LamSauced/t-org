#!/usr/bin/env python3
"""Fake SMTP server for browser tests: fake_smtp.py PORT OUTFILE

Plain SMTP (no TLS) with AUTH PLAIN/LOGIN; any username, password "app-pass".
Each received message is appended to OUTFILE as one JSON line {from, to, data}.
"""
import base64, json, socketserver, sys

PORT, OUT = int(sys.argv[1]), sys.argv[2]


class H(socketserver.StreamRequestHandler):
    def say(self, s):
        self.wfile.write((s + "\r\n").encode())

    def handle(self):
        self.say("220 fake ESMTP")
        mail, rcpts, login = None, [], 0
        while True:
            raw = self.rfile.readline()
            if not raw:
                return
            line = raw.decode(errors="replace").rstrip("\r\n")
            up = line.upper()
            if login == 1:
                login = 2
                self.say("334 UGFzc3dvcmQ6")
            elif login == 2:
                login = 0
                ok = base64.b64decode(line.strip() or "=").decode(errors="replace") == "app-pass"
                self.say("235 ok" if ok else "535 bad credentials")
            elif up.startswith(("EHLO", "HELO")):
                self.wfile.write(b"250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 OK\r\n")
            elif up.startswith("AUTH PLAIN"):
                parts = base64.b64decode(line.split()[2]).split(b"\0")
                self.say("235 ok" if len(parts) == 3 and parts[2] == b"app-pass" else "535 bad credentials")
            elif up.startswith("AUTH LOGIN"):
                login = 1
                self.say("334 VXNlcm5hbWU6")
            elif up.startswith("MAIL FROM"):
                mail, rcpts = line[10:].strip(), []
                self.say("250 ok")
            elif up.startswith("RCPT TO"):
                rcpts.append(line[8:].strip())
                self.say("250 ok")
            elif up == "DATA":
                self.say("354 go")
                data = []
                while True:
                    l = self.rfile.readline().decode(errors="replace").rstrip("\r\n")
                    if l == ".":
                        break
                    data.append(l)
                with open(OUT, "a") as f:
                    f.write(json.dumps({"from": mail, "to": rcpts, "data": "\n".join(data)}) + "\n")
                self.say("250 queued")
            elif up == "QUIT":
                self.say("221 bye")
                return
            else:
                self.say("250 ok")


class S(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


S(("127.0.0.1", PORT), H).serve_forever()
