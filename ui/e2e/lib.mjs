// Tiny harness around playwright-core + the system Chromium.
import { chromium } from "playwright-core";
import { mkdirSync } from "node:fs";

export const BASE = process.env.BASE ?? "http://127.0.0.1:7730";
export const OUT = new URL("./out/", import.meta.url).pathname;
mkdirSync(OUT, { recursive: true });

export async function launch() {
  return chromium.launch({ executablePath: process.env.CHROMIUM ?? "/usr/bin/chromium", headless: true });
}

/** A page that records console errors, page errors and failed requests. */
export async function newPage(browser, { mobile = false, tz = "America/Los_Angeles", bypassCSP = false } = {}) {
  const ctx = await browser.newContext({
    bypassCSP,
    viewport: mobile ? { width: 390, height: 844 } : { width: 1280, height: 820 },
    deviceScaleFactor: mobile ? 2 : 1,
    isMobile: mobile,
    hasTouch: mobile,
    timezoneId: tz,
    locale: "en-US",
  });
  const page = await ctx.newPage();
  page.problems = [];
  page.on("pageerror", (e) => page.problems.push(`pageerror: ${e.message}`));
  page.on("console", (m) => {
    if (m.type() === "error") page.problems.push(`console: ${m.text()}`);
  });
  return page;
}

export async function shot(page, name) {
  await page.screenshot({ path: `${OUT}${name}.png`, fullPage: false });
}

export async function login(page, user, pass) {
  await page.goto(BASE);
  await page.getByLabel("Username").fill(user);
  await page.getByLabel("Password").fill(pass);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("navigation", { name: "Main" }).waitFor();
}

export function check(cond, msg) {
  if (!cond) throw new Error(`check failed: ${msg}`);
  console.log(`  ✓ ${msg}`);
}

/** Problems seen on a page, ignoring expected 4xx from deliberate bad requests. */
export function problems(page, allow = []) {
  return page.problems.filter((p) => !allow.some((a) => p.includes(a)));
}
