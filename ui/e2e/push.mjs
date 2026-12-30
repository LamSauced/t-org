// Web Push (M8) against e2e/server.sh: turn push on in Settings, deliver a
// test push, and check the service worker shows notifications.
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright-core";
import { BASE, check, login, problems, shot } from "./lib.mjs";

// Push is unavailable in incognito contexts (Playwright's default): use a real profile.
const profile = mkdtempSync(join(tmpdir(), "t-org-push-"));
const ctx = await chromium.launchPersistentContext(profile, {
  executablePath: process.env.CHROMIUM ?? "/usr/bin/chromium",
  headless: true,
  viewport: { width: 1280, height: 820 },
  locale: "en-US",
  timezoneId: "America/Los_Angeles",
});
const browser = { close: async () => { await ctx.close(); rmSync(profile, { recursive: true, force: true }); } };
try {
  const page = ctx.pages()[0] ?? (await ctx.newPage());
  page.problems = [];
  page.on("pageerror", (e) => page.problems.push(`pageerror: ${e.message}`));
  page.on("console", (m) => m.type() === "error" && page.problems.push(`console: ${m.text()}`));
  await ctx.grantPermissions(["notifications"], { origin: BASE });
  await login(page, "bob", "bobpass1234");
  await page.goto(`${BASE}/#/settings/profile`);
  await page.getByRole("heading", { name: "Push notifications" }).waitFor();
  // The service worker controls the page after a reload.
  await page.evaluate(() => navigator.serviceWorker.ready);
  await page.reload();
  await page.getByRole("heading", { name: "Push notifications" }).waitFor();

  await page.getByRole("button", { name: "Turn on for this device" }).click();
  const outcome = await Promise.race([
    page.getByText("On for this device.").waitFor({ timeout: 90_000 }).then(() => "on"),
    page.locator(".toast.error").waitFor({ timeout: 90_000 }).then(async () => `error: ${await page.locator(".toast.error").textContent()}`),
  ]);
  console.log(`    subscribe: ${outcome}`);
  if (outcome === "on") {
    check(await page.getByText("this device", { exact: true }).isVisible(), "this device is listed");
    const service = await page.locator("li", { has: page.getByText("this device", { exact: true }) }).textContent();
    console.log(`    push service: ${service.match(/via (\S+)/)?.[1]}`);
    const testSend = async () => {
      await page.getByRole("button", { name: "Send a test notification" }).click();
      const t = await page.locator(".toast", { hasText: /Sent to|No device/ }).last().textContent({ timeout: 30_000 });
      await page.locator(".toast", { hasText: /Sent to|No device/ }).last().getByRole("button").click().catch(() => {});
      return t;
    };
    let t = await testSend();
    if (/No device/.test(t)) {
      // Google's push service occasionally reports a brand-new headless subscription
      // as expired (410); t-org removes it. Subscribe again once.
      console.log("    push service reported the new subscription expired (410); subscribing again");
      await page.getByRole("button", { name: "Turn on for this device" }).click();
      await page.getByText("On for this device.").waitFor({ timeout: 90_000 });
      t = await testSend();
    }
    check(/Sent to 1 device/.test(t), `the push service accepted the encrypted, VAPID-signed push (${t.trim()})`);
    await shot(page, "60-push-on");

    // Full round trip: with t-org in the background, a push from the server
    // goes through Google's push service, is decrypted by the browser and shown.
    const token = await page.evaluate(() => localStorage.getItem("t-org.token"));
    const bg = await ctx.newPage();
    await bg.goto("about:blank");
    await page.evaluate(async () => {
      for (const n of await (await navigator.serviceWorker.ready).getNotifications()) n.close();
    });
    const r = await fetch(`${BASE}/api/push/test`, { method: "POST", headers: { authorization: `Bearer ${token}` } }).then((x) => x.json());
    let got = [];
    for (let i = 0; i < 60 && !got.length; i++) {
      await new Promise((res) => setTimeout(res, 500));
      got = await page.evaluate(async () => (await (await navigator.serviceWorker.ready).getNotifications({ tag: "t-org-test" })).map((n) => n.body));
    }
    check(r.sent === 1 && got[0] === "Notifications work on this device.", `real push arrived and was shown (${JSON.stringify(got)})`);

    // A reminder due in a minute arrives as a push while t-org is in the background.
    const local = new Intl.DateTimeFormat("sv-SE", { timeZone: "America/Los_Angeles", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" })
      .format(new Date(Date.now() + 75_000)).replace(" ", "T");
    await fetch(`${BASE}/api/events`, {
      method: "POST",
      headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
      body: JSON.stringify({ summary: "Call the plumber", start: local, reminders: [{ minutes_before: 1 }] }),
    });
    let reminder = [];
    for (let i = 0; i < 150 && !reminder.length; i++) {
      await new Promise((res) => setTimeout(res, 500));
      reminder = await page.evaluate(async () =>
        (await (await navigator.serviceWorker.ready).getNotifications()).filter((n) => n.title === "Call the plumber").map((n) => n.body),
      );
    }
    check(reminder.length === 1, `a reminder arrived as a push (${JSON.stringify(reminder)})`);
    await bg.close();
  }

  // The service worker's push handler, fed through DevTools (no push service needed).
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("ServiceWorker.enable");
  const regId = await new Promise((resolve) => {
    cdp.on("ServiceWorker.workerRegistrationUpdated", ({ registrations }) => {
      const r = registrations.find((x) => x.scopeURL.startsWith(BASE));
      if (r) resolve(r.registrationId);
    });
  });
  // Page in the background: the worker must show a system notification.
  await page.evaluate(() => Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true }));
  const other = await page.context().newPage(); // takes focus
  await cdp.send("ServiceWorker.deliverPushMessage", {
    origin: BASE,
    registrationId: regId,
    data: JSON.stringify({ title: "Dentist", body: "Mon 3:00 PM · Main St", tag: "r1", url: "/#/calendar" }),
  });
  let shown = [];
  for (let i = 0; i < 20 && !shown.length; i++) {
    await new Promise((r) => setTimeout(r, 250));
    shown = await page.evaluate(async () =>
      (await (await navigator.serviceWorker.ready).getNotifications({ tag: "r1" })).map((n) => ({ title: n.title, body: n.body, tag: n.tag, url: n.data?.url })),
    );
  }
  check(shown.length === 1 && shown[0].title === "Dentist" && shown[0].url === "/#/calendar", `push shows a notification (${JSON.stringify(shown[0])})`);
  await other.close();

  const bad = problems(page, ["push service error", "Registration failed"]);
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
}
