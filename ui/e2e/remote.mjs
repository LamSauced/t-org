// Remote access end to end in a real browser: pair a device over a (local)
// Nostr relay, then run the app with every direct /api request blocked, so
// sign-in, data and the live event stream all go through the WebRTC tunnel.
// Needs the dev relay (server.sh starts it when built:
// cargo build -p torg-remote --example dev_relay).
import { BASE, check, launch, newPage, problems, shot } from "./lib.mjs";
import { parsePairing } from "../src/lib/pairing.ts";
import { pairViaRelays } from "../src/lib/remote/remote.ts";

// RELAYS=wss://relay.damus.io,wss://nos.lol tries the public relays instead.
const RELAYS = (process.env.RELAYS ?? "ws://127.0.0.1:7745").split(",");
const api = async (method, path, token, body) => {
  const r = await fetch(`${BASE}${path}`, {
    method,
    headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  return r.status === 204 ? null : r.json();
};
const loginApi = async (u, p) => (await api("POST", "/api/auth/login", null, { username: u, password: p })).token;

const admin = await loginApi("admin", "adminpass123");
const bob = await loginApi("bob", "bobpass1234");

console.log("remote access on, with the local relay");
await api("PUT", "/api/admin/remote", admin, { enabled: true, relays: RELAYS });
let status;
for (let i = 0; i < 50; i++) {
  status = (await api("GET", "/api/admin/remote", admin)).status;
  if (status.relays_connected.length === RELAYS.length) break;
  await new Promise((r) => setTimeout(r, 200));
}
check(status.relays_connected.length > 0, `the server is listening on ${status.relays_connected.length}/${RELAYS.length} relay(s)`);

console.log("pairing a phone over the relay (bob allows it)");
const invite = await api("POST", "/api/remote/pairings", bob);
let waited = false;
const pairing = pairViaRelays(parsePairing(invite.link), "E2E phone", async () => {
  waited = true;
  const [req] = await api("GET", "/api/remote/pairings/pending", bob);
  await api("POST", `/api/remote/pairings/${req.id}/decide`, bob, { allow: true });
});
const cfg = await pairing;
check(waited, "the phone waited for bob's OK");
check(cfg.server === (await api("GET", "/api/admin/remote", admin)).server_key, "the phone stored the server's identity");

const browser = await launch();
try {
  // The server's own page allows no relay connections (its CSP stays strict);
  // the published web app (step 3) allows wss:. Bypass it for this test page.
  const page = await newPage(browser, { bypassCSP: true });
  // Nothing may reach the server's API directly: only the tunnel works.
  let direct = 0;
  await page.route("**/api/**", (route) => {
    direct++;
    return route.abort();
  });
  await page.addInitScript((c) => localStorage.setItem("t-org.remote", JSON.stringify(c)), cfg);
  if (process.env.DEBUG) page.on("console", (m) => console.log("   [page]", m.type(), m.text()));

  console.log("the app over the tunnel");
  const t0 = Date.now();
  await page.goto(BASE);
  await page.getByLabel("Username").fill("bob");
  await page.getByLabel("Password").fill("bobpass1234");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("navigation").getByText("Notes").waitFor({ timeout: 40_000 });
  check(true, `signed in through the tunnel (${((Date.now() - t0) / 1000).toFixed(1)} s including connecting)`);
  check(direct === 0, `no direct API requests got through (${direct} blocked)`);

  await page.goto(`${BASE}/#/notes`);
  await page.getByRole("button", { name: "New", exact: true }).click();
  await page.getByLabel("Title").fill("Written remotely");
  await page.getByLabel("Title").press("Tab");
  await page.waitForTimeout(1500);
  const notes = await api("GET", "/api/notes", bob);
  check(notes.some((n) => n.title === "Written remotely"), "a note made in the app reached the server");

  console.log("live updates over the tunnel");
  await api("POST", "/api/notes", bob, { title: "Made elsewhere", body: "" });
  await page.getByText("Made elsewhere").first().waitFor({ timeout: 10_000 });
  check(true, "a change made elsewhere appeared live (event stream over the tunnel)");
  const st = (await api("GET", "/api/admin/remote", admin)).status;
  check(st.sessions >= 1, `the admin page shows the connection (${st.sessions} open)`);
  await shot(page, "96-remote-app");

  console.log("removing the device cuts it off");
  const dev = (await api("GET", "/api/remote/devices", bob)).find((d) => d.name === "E2E phone");
  check(Boolean(dev), "the paired device is listed on the server");
  await api("DELETE", `/api/remote/devices/${dev.id}`, bob);
  let sessions = 1;
  for (let i = 0; i < 30 && sessions > 0; i++) {
    await new Promise((r) => setTimeout(r, 300));
    sessions = (await api("GET", "/api/admin/remote", admin)).status.sessions;
  }
  check(sessions === 0, "its open connection was closed");

  // A relay being down is logged by the browser; the others carry on.
  const bad = problems(page, ["net::ERR_FAILED", "connection lost", "Failed to fetch", "WebSocket connection to"]);
  check(bad.length === 0, `no unexpected console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
  await api("PUT", "/api/admin/remote", admin, { enabled: false });
}
