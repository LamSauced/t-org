// Pairing devices for remote access: admin switch, the pairing dialog (QR +
// link), a simulated phone signing its request with the web app's own code,
// Allow/Deny, one-time codes and removing a device.
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";
import { newDeviceKey, pairRequest, parsePairing } from "../src/lib/pairing.ts";

const post = (path, body) =>
  fetch(`${BASE}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });

/** A "phone": reads the link, makes a key, sends a signed pairing request. */
async function phonePairs(link, name) {
  const p = parsePairing(link);
  const device = newDeviceKey();
  const res = await post("/api/remote/pair", pairRequest(p, device, name));
  return { p, device, res, body: await res.json() };
}

async function openPairDialog(page) {
  await page.goto(`${BASE}/#/settings/devices`);
  await page.reload();
  await page.getByRole("button", { name: "Pair a device" }).click();
  const dialog = page.getByRole("dialog", { name: "Pair a device" });
  await dialog.getByLabel("Pairing QR code").waitFor();
  return { dialog, link: await dialog.getByLabel("Pairing link").inputValue() };
}

const browser = await launch();
try {
  const admin = await newPage(browser);
  await login(admin, "admin", "adminpass123");
  const adminToken = await admin.evaluate(() => localStorage.getItem("t-org.token"));

  const page = await newPage(browser);
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");

  console.log("off by default");
  await page.goto(`${BASE}/#/settings/devices`);
  await page.getByText("Remote access is off").waitFor();
  check((await page.getByRole("button", { name: "Pair a device" }).count()) === 0, "no pairing while remote access is off");

  console.log("admin turns remote access on");
  await admin.goto(`${BASE}/#/admin/server`);
  const card = admin.locator("form.card", { has: admin.getByRole("heading", { name: "Remote access" }) });
  await card.getByLabel("On", { exact: true }).check();
  await admin.locator(".toast", { hasText: "Remote access on" }).waitFor();
  check(await card.getByLabel("New devices must be allowed from a signed-in device").isChecked(), "confirmation is on by default");
  const settings = await (await fetch(`${BASE}/api/admin/remote`, { headers: { authorization: `Bearer ${adminToken}` } })).json();

  console.log("bob pairs a phone; it waits for his OK");
  const { dialog, link } = await openPairDialog(page);
  check(/#pair=/.test(link), "the dialog shows a pairing link");
  await shot(page, "94-pair-dialog");
  const phone = await phonePairs(link, "Pixel 8");
  check(phone.p.s === settings.server_key, "the link carries this server's key");
  check(phone.res.ok && phone.body.status === "pending", `the phone's request waits for approval (${JSON.stringify(phone.body)})`);
  await dialog.getByText("Pixel 8 wants to connect.").waitFor({ timeout: 10_000 });
  check(true, "the dialog asks bob right away");
  await shot(page, "95-pair-allow");
  const statusUrl = `/api/remote/pair/${phone.body.request_id}?device_key=${phone.device.public}`;
  check((await (await fetch(BASE + statusUrl)).json()).status === "pending", "still pending before bob answers");
  await dialog.getByRole("button", { name: "Allow" }).click();
  await page.locator(".toast", { hasText: "Pixel 8 can connect now" }).waitFor();
  await page.locator(".card li", { hasText: "Pixel 8" }).waitFor();
  check((await (await fetch(BASE + statusUrl)).json()).status === "approved", "the phone learns it was allowed");

  console.log("codes work once");
  const reuse = await phonePairs(link, "Thief");
  check(reuse.res.status === 401, `reusing the code is refused (${reuse.res.status})`);

  console.log("a request bob denies");
  const second = await openPairDialog(page);
  await page.keyboard.press("Escape");
  const laptop = await phonePairs(second.link, "Unknown laptop");
  await page.locator(".toast", { hasText: "Unknown laptop wants to connect" }).waitFor({ timeout: 10_000 });
  check(true, "a pairing request shows a notice anywhere in the app");
  const row = page.locator(".pending-row", { hasText: "Unknown laptop" });
  await row.waitFor();
  await row.getByRole("button", { name: "Deny" }).click();
  await page.locator(".toast", { hasText: "Unknown laptop was turned away" }).waitFor();
  const denied = await (await fetch(`${BASE}/api/remote/pair/${laptop.body.request_id}?device_key=${laptop.device.public}`)).json();
  check(denied.status === "denied", "the laptop learns it was denied");
  check((await page.locator(".card li", { hasText: "Unknown laptop" }).count()) === 0, "it isn't listed as paired");

  console.log("removing the phone");
  await page.getByRole("button", { name: "Remove Pixel 8" }).click();
  await page.getByText("No paired devices yet.").waitFor();
  check(true, "the phone was removed");

  const bad = [...problems(page), ...problems(admin)];
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
}
