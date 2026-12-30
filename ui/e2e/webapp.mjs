// The web app for remote devices (the GitHub Pages build) served from another
// origin with no t-org server behind it: pairing by scanning the QR code with
// a (fake) camera and by opening the link, approval, using the app through the
// tunnel, the connection indicator, the server going away and coming back,
// and forgetting the server.
// Needs: npm run build:pages, and the dev relay (see remote.mjs).
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { chromium } from "playwright-core";
import { BASE, OUT, check, shot } from "./lib.mjs";

const ROOT = new URL("../../target/e2e-pages/", import.meta.url).pathname;
const APP = "http://127.0.0.1:7746/t-org/";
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
const remoteOn = (enabled) => api("PUT", "/api/admin/remote", admin, { enabled, relays: ["ws://127.0.0.1:7745"], web_app_url: APP });
const approveNext = async () => {
  for (let i = 0; i < 50; i++) {
    const [req] = await api("GET", "/api/remote/pairings/pending", bob);
    if (req) return api("POST", `/api/remote/pairings/${req.id}/decide`, bob, { allow: true });
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error("no pairing request arrived");
};

// The published app, under /t-org/ like on GitHub Pages. Build with local relays
// enabled so the test CSP allows ws://127.0.0.1:7745 while production stays wss:-only.
rmSync(ROOT, { recursive: true, force: true });
mkdirSync(ROOT, { recursive: true });
execFileSync("npx", ["vite", "build", "--mode", "pages", "--outDir", `${ROOT}t-org`], {
  cwd: new URL("..", import.meta.url).pathname,
  env: { ...process.env, T_ORG_LOCAL_RELAYS: "1" },
  stdio: "inherit",
});
const web = spawn("python3", ["-m", "http.server", "7746", "--bind", "127.0.0.1", "--directory", ROOT], { stdio: "ignore" });
await new Promise((r) => setTimeout(r, 600));

await remoteOn(true);
await new Promise((r) => setTimeout(r, 800));

// A pairing QR code, as a "camera" video for Chromium.
const invite1 = await api("POST", "/api/remote/pairings", bob);
writeFileSync(`${OUT}pair-qr.svg`, invite1.qr_svg);
execFileSync("rsvg-convert", ["-w", "480", "-b", "white", `${OUT}pair-qr.svg`, "-o", `${OUT}pair-qr.png`]);
execFileSync("ffmpeg", ["-y", "-loglevel", "error", "-loop", "1", "-i", `${OUT}pair-qr.png`, "-t", "3", "-vf", "pad=640:640:80:80:white,format=yuv420p", `${OUT}pair-qr.y4m`]);

const browser = await chromium.launch({
  executablePath: process.env.CHROMIUM ?? "/usr/bin/chromium",
  headless: true,
  args: ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream", `--use-file-for-fake-video-capture=${OUT}pair-qr.y4m`],
});
const problems = [];
const newPage = async () => {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 820 }, permissions: ["camera"] });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  page.on("console", (m) => m.type() === "error" && !/WebSocket connection to|net::ERR|404/.test(m.text()) && problems.push(m.text()));
  page.on("dialog", (d) => d.accept());
  return page;
};
const signIn = async (page) => {
  await page.getByLabel("Username").fill("bob");
  await page.getByLabel("Password").fill("bobpass1234");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("navigation", { name: "Main" }).waitFor({ timeout: 30_000 });
};

try {
  console.log("first visit: the Connect screen");
  const page = await newPage();
  await page.goto(APP);
  await page.getByRole("heading", { name: "Connect to your t-org" }).waitFor();
  check(true, "an unpaired device sees the Connect screen");
  await shot(page, "97-connect");

  console.log("scanning the QR code with the camera");
  await page.getByRole("button", { name: "Scan the QR code" }).click();
  await page.getByText("Pair this device with").waitFor({ timeout: 20_000 });
  check(true, "the QR code was read from the camera");
  check((await page.getByLabel("Name for this device").inputValue()).length > 0, `a device name is suggested ("${await page.getByLabel("Name for this device").inputValue()}")`);
  await page.getByLabel("Name for this device").fill("Bob's test phone");
  await page.getByRole("button", { name: "Connect" }).click();
  await page.getByText("Almost there").waitFor({ timeout: 15_000 });
  check(true, "it asks bob to allow the device");
  await shot(page, "98-waiting");
  await approveNext();
  await page.getByRole("heading", { name: "Sign in" }).waitFor({ timeout: 15_000 });
  check(true, "once allowed, the sign-in page shows");
  await signIn(page);
  check(true, "signed in through relay + WebRTC (no server behind this origin)");
  await page.locator(".indicator", { hasText: "direct" }).waitFor({ timeout: 10_000 });
  check(true, `the indicator shows the connection: "${(await page.locator(".indicator").textContent()).trim()}"`);
  await page.goto(`${APP}#/notes`);
  await page.getByRole("button", { name: "New", exact: true }).click();
  await page.getByLabel("Title").fill("From the web app");
  await page.getByLabel("Title").press("Tab");
  await page.waitForTimeout(1200);
  check((await api("GET", "/api/notes", bob)).some((n) => n.title === "From the web app"), "notes saved through the tunnel");
  await page.goto(`${APP}#/settings/devices`);
  await page.getByRole("heading", { name: "This device" }).waitFor();
  check((await api("GET", "/api/remote/devices", bob)).some((d) => d.name === "Bob's test phone"), "the device is listed under its name");
  await shot(page, "99-webapp-devices");
  const reg = await page.evaluate(async () => (await navigator.serviceWorker.getRegistration())?.scope ?? "");
  check(reg.endsWith("/t-org/"), `the service worker lives in the app's folder (${reg})`);

  console.log("the server goes away and comes back");
  await remoteOn(false);
  await page.waitForTimeout(500);
  await page.reload();
  await page.getByRole("heading", { name: /Can't reach/ }).waitFor({ timeout: 40_000 });
  check(true, "with the server unreachable, a clear screen offers to retry (still signed in)");
  await remoteOn(true);
  await page.waitForTimeout(1000);
  await page.getByRole("button", { name: "Try again" }).click();
  await page.getByRole("navigation", { name: "Main" }).waitFor({ timeout: 40_000 });
  check(true, "after it's back, Try again goes straight into the app");

  console.log("opening a pairing link instead");
  const page2 = await newPage();
  const invite2 = await api("POST", "/api/remote/pairings", bob);
  await page2.goto(invite2.link);
  await page2.getByText("Pair this device with").waitFor();
  check(!page2.url().includes("pair="), `the code was taken out of the address bar (${page2.url()})`);
  await page2.getByRole("button", { name: "Connect" }).click();
  await approveNext();
  await page2.getByRole("heading", { name: "Sign in" }).waitFor({ timeout: 15_000 });
  check(true, "paired from the link");

  console.log("forgetting the server");
  await page.goto(`${APP}#/settings/devices`);
  await page.getByRole("button", { name: "Forget this server" }).click();
  await page.getByRole("heading", { name: "Connect to your t-org" }).waitFor({ timeout: 10_000 });
  check(true, "after forgetting, the device is back at the Connect screen");

  check(problems.length === 0, `no console/page errors${problems.length ? ": " + problems.join(" | ") : ""}`);
} finally {
  await browser.close();
  web.kill();
  await remoteOn(false);
}
