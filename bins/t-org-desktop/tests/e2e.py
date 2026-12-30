#!/usr/bin/env python3
"""Drive the real desktop app through WebKitWebDriver (Linux), the way
tauri-driver does. Uses isolated config/data dirs under target/desktop-test.

    cargo build -p t-org-desktop
    python3 bins/t-org-desktop/tests/e2e.py [remote-server-url]

With PAIR_SERVER=http://127.0.0.1:7730 (ui/e2e/server.sh, with the dev relay)
it also pairs the app with that server through remote access.

Screenshots: target/desktop-test/shots/.
"""
import base64, json, os, shutil, subprocess, sys, time, urllib.request

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
APP = os.environ.get("APP") or os.path.join(ROOT, "target/debug/t-org-desktop")
TEST = os.path.join(ROOT, "target/desktop-test")
SHOTS = os.path.join(TEST, "shots")
PORT = 4445
REMOTE = sys.argv[1] if len(sys.argv) > 1 else None
PAIR_SERVER = os.environ.get("PAIR_SERVER")


def server_api(method, path, token=None, body=None):
    """The t-org server being paired with (as the other, signed-in device)."""
    data = None if body is None else json.dumps(body).encode()
    headers = {"content-type": "application/json"}
    if token:
        headers["authorization"] = f"Bearer {token}"
    r = urllib.request.Request(PAIR_SERVER + path, data=data, method=method, headers=headers)
    with urllib.request.urlopen(r, timeout=30) as resp:
        raw = resp.read()
        return json.loads(raw) if raw else None


def req(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    r = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", data=data, method=method,
                               headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(r, timeout=120) as resp:
            return json.load(resp)["value"]
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"{method} {path}: {e.read().decode()[:400]}")


class App:
    def __init__(self, args=()):
        caps = {"capabilities": {"alwaysMatch": {"webkitgtk:browserOptions": {"binary": APP, "args": list(args)}}}}
        self.sid = req("POST", "/session", caps)["sessionId"]

    def s(self, method, path, body=None):
        return req(method, f"/session/{self.sid}{path}", body)

    def js(self, script, *args):
        return self.s("POST", "/execute/sync", {"script": script, "args": list(args)})

    def js_async(self, script, *args):
        return self.s("POST", "/execute/async", {"script": script, "args": list(args)})

    def url(self):
        return self.s("GET", "/url")

    def wait(self, script, timeout=60, what="condition"):
        end = time.time() + timeout
        while time.time() < end:
            try:
                v = self.js(script)
                if v:
                    return v
            except RuntimeError:
                pass
            time.sleep(0.3)
        self.shot("FAIL")
        raise AssertionError(f"timed out waiting for {what}; url={self.url()}")

    def fill(self, selector, text):
        self.js("const e=document.querySelector(arguments[0]); e.value=arguments[1]; e.dispatchEvent(new Event('input',{bubbles:true}));", selector, text)

    def click(self, selector):
        self.js("document.querySelector(arguments[0]).click()", selector)

    def shot(self, name):
        os.makedirs(SHOTS, exist_ok=True)
        with open(os.path.join(SHOTS, f"{name}.png"), "wb") as f:
            f.write(base64.b64decode(self.s("GET", "/screenshot")))

    def quit(self):
        try:
            req("DELETE", f"/session/{self.sid}")
        except Exception:
            pass


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)
    print("  ✓", msg)


def main():
    shutil.rmtree(TEST, ignore_errors=True)
    os.makedirs(TEST)
    env = dict(os.environ,
               XDG_CONFIG_HOME=os.path.join(TEST, "config"),
               XDG_DATA_HOME=os.path.join(TEST, "data"),
               T_ORG_MODELS_DIR=os.path.join(ROOT, "target/models"),
               TAURI_WEBVIEW_AUTOMATION="true", TAURI_AUTOMATION="true",
               T_ORG_DESKTOP_NO_EXTERNAL="1",
               RUST_LOG="warn")
    driver = subprocess.Popen(["WebKitWebDriver", f"--port={PORT}"], env=env,
                              stdout=subprocess.DEVNULL, stderr=open(os.path.join(TEST, "driver.log"), "w"))
    time.sleep(1)
    try:
        run()
    finally:
        driver.terminate()


def run():
    print("first start: launcher")
    app = App()
    try:
        app.wait("return document.querySelector('#choose') && !document.querySelector('#choose').hidden", what="launcher")
        check(app.url().startswith(("tauri://", "http://tauri.localhost")), "opens on the bundled launcher")
        app.shot("01-launcher")

        print("host on this computer")
        app.click("#host-form button")
        app.wait("return !document.querySelector('#setup').hidden", what="first-run account form")
        app.shot("02-setup")
        app.fill("#username", "owner")
        app.fill("#password", "desktop-pass-1")
        app.click("#admin-form button")
        app.wait("return location.href.startsWith('http://127.0.0.1:77')", what="server UI")
        check(True, f"admin created; window shows the hosted server ({app.url()})")
        app.wait("return !!document.querySelector('input[autocomplete=username], #username, input')", what="login form")
        app.shot("03-login")
        # Sign in through the web UI.
        app.js("""
          const [u, p] = document.querySelectorAll('input');
          const set = (el, v) => { el.value = v; el.dispatchEvent(new Event('input', {bubbles: true})); };
          set(u, 'owner'); set(p, 'desktop-pass-1');
          [...document.querySelectorAll('button')].find(b => /sign in/i.test(b.textContent)).click();""")
        app.wait("return !!document.querySelector('nav[aria-label=Main]')", what="signed in")
        check(True, "signed in to the hosted server")
        app.shot("04-app")

        print("security")
        has_ipc = app.js("return typeof window.__TAURI_INTERNALS__ === 'object'")
        check(has_ipc, "server page has the Tauri bridge (for notifications)")
        res = app.js_async("""const done = arguments[arguments.length - 1];
          window.__TAURI_INTERNALS__.invoke('plugin:notification|notify', {options: {title: 't-org test', body: 'desktop notification'}})
            .then(() => done('ok'), (e) => done('err:' + e));""")
        check(res == "ok", f"server page may show notifications ({res})")
        res = app.js_async("""const done = arguments[arguments.length - 1];
          window.__TAURI_INTERNALS__.invoke('start_host', {lan: true, allowCommands: true})
            .then(() => done('ALLOWED'), (e) => done('denied: ' + e));""")
        check(res.startswith("denied"), f"server page can't call app commands ({res[:90]})")
        res = app.js_async("""const done = arguments[arguments.length - 1];
          window.__TAURI_INTERNALS__.invoke('create_admin', {username: 'x', password: 'yyyyyyyy'})
            .then(() => done('ALLOWED'), (e) => done('denied: ' + e));""")
        check(res.startswith("denied"), "server page can't create accounts")
        before = app.url()
        app.js("location.href = 'https://example.com/'")
        time.sleep(2)
        check(app.url().startswith("http://127.0.0.1:77"), "navigating to another site stays in the app (opens in the browser instead)")
    finally:
        app.quit()

    print("second start: resumes")
    app = App()
    try:
        app.wait("return location.href.startsWith('http://127.0.0.1:77') && !!document.querySelector('nav[aria-label=Main]')", timeout=60,
                 what="resume into the hosted server, still signed in")
        check(True, "reopens straight into the hosted server, still signed in")
        app.shot("05-resumed")
        if REMOTE:
            print("switch to a remote server")
            app.s("POST", "/url", {"url": ("http://tauri.localhost" if os.name == "nt" else "tauri://localhost") + "/index.html?switch=1"})
            app.wait("return !document.querySelector('#choose').hidden", what="launcher (switch)")
            app.fill("#url", "not-a-server.invalid")
            app.click("#remote-form button")
            app.wait("return !document.querySelector('#error').hidden", what="connection error")
            check("couldn't reach" in app.js("return document.querySelector('#error').textContent"), "unreachable server is reported")
            app.fill("#url", REMOTE)
            app.click("#remote-form button")
            app.wait(f"return location.href.startsWith({json.dumps(REMOTE)})", what="remote server UI")
            check(True, f"connected to {REMOTE}")
            app.wait("return !!document.querySelector('input')", what="remote login")
            app.shot("06-remote")
        if PAIR_SERVER:
            pair(app)
    finally:
        app.quit()
    if PAIR_SERVER:
        print("third start: resumes the paired server")
        app = App()
        try:
            app.wait("return /^http:\\/\\/127\\.0\\.0\\.1:\\d+/.test(location.href) && !location.href.includes(':77') && !!document.querySelector('nav[aria-label=Main]')",
                     timeout=60, what="resume into the paired server")
            check(True, f"reopens straight into the paired server through remote access ({app.url()})")
        finally:
            app.quit()
    print("all desktop checks passed")


def pair(app):
    import threading
    print("pair with a server through remote access")
    admin = server_api("POST", "/api/auth/login", body={"username": "admin", "password": "adminpass123"})["token"]
    bob = server_api("POST", "/api/auth/login", body={"username": "bob", "password": "bobpass1234"})["token"]
    server_api("PUT", "/api/admin/remote", admin, {"enabled": True, "relays": ["ws://127.0.0.1:7745"]})
    time.sleep(1)
    link = server_api("POST", "/api/remote/pairings", bob)["link"]

    def approve():
        for _ in range(100):
            pending = server_api("GET", "/api/remote/pairings/pending", bob)
            if pending:
                server_api("POST", f"/api/remote/pairings/{pending[0]['id']}/decide", bob, {"allow": True})
                return
            time.sleep(0.2)
    threading.Thread(target=approve, daemon=True).start()

    app.s("POST", "/url", {"url": ("http://tauri.localhost" if os.name == "nt" else "tauri://localhost") + "/index.html?switch=1"})
    app.wait("return !document.querySelector('#choose').hidden", what="launcher (switch)")
    check(len(app.js("return document.querySelector('#device-name').value")) > 0, "a device name is suggested")
    app.fill("#pair-link", link)
    app.fill("#device-name", "Desktop e2e")
    app.shot("07-pair")
    app.click("#pair-form button")
    app.wait("return !location.href.startsWith('tauri') && !location.href.includes(':77') && location.href.startsWith('http://127.0.0.1:')",
             timeout=60, what="the paired server's UI (local proxy)")
    check(True, f"paired; the window shows the server through the local proxy ({app.url()})")
    app.wait("return !!document.querySelector('input')", what="login form over remote access")
    app.js("""
      const [u, p] = document.querySelectorAll('input');
      const set = (el, v) => { el.value = v; el.dispatchEvent(new Event('input', {bubbles: true})); };
      set(u, 'bob'); set(p, 'bobpass1234');
      [...document.querySelectorAll('button')].find(b => /sign in/i.test(b.textContent)).click();""")
    app.wait("return !!document.querySelector('nav[aria-label=Main]')", what="signed in over remote access")
    check(True, "signed in to the paired server through the encrypted connection")
    devices = server_api("GET", "/api/remote/devices", bob)
    check(any(d["name"] == "Desktop e2e" for d in devices), "the server lists the desktop as a paired device")
    app.shot("08-paired-app")


if __name__ == "__main__":
    main()
