// Full UI walkthrough against a server started with e2e/server.sh.
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const TZ = "America/Los_Angeles";
const pad = (n) => String(n).padStart(2, "0");
const ymdIn = (d) => new Intl.DateTimeFormat("en-CA", { timeZone: TZ, year: "numeric", month: "2-digit", day: "2-digit" }).format(d);
const addDays = (s, n) => {
  const [y, m, d] = s.split("-").map(Number);
  const t = new Date(Date.UTC(y, m - 1, d + n));
  return `${t.getUTCFullYear()}-${pad(t.getUTCMonth() + 1)}-${pad(t.getUTCDate())}`;
};
const today = ymdIn(new Date());
// Next Monday at least 1 day ahead (inside the 30-day agenda).
let mon = addDays(today, 1);
while (new Date(`${mon}T12:00:00Z`).getUTCDay() !== 1) mon = addDays(mon, 1);
const tue = addDays(mon, 1);
const wed = addDays(mon, 2);
const longDay = (s) => new Intl.DateTimeFormat("en-US", { weekday: "long", month: "long", day: "numeric", timeZone: "UTC" }).format(new Date(`${s}T12:00:00Z`));

async function apiLogin(user, pass) {
  const r = await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ username: user, password: pass }) });
  return (await r.json()).token;
}
async function apiPost(token, path, body) {
  const r = await fetch(`${BASE}${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify(body) });
  if (!r.ok) throw new Error(`${path}: ${r.status} ${await r.text()}`);
  return r.json();
}
/** Agenda section (one day) located by its heading. */
const daySection = (page, s) => page.locator("section", { has: page.getByRole("heading", { name: new RegExp(longDay(s)) }) });

const browser = await launch();
try {
  const page = await newPage(browser, { tz: TZ });
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");

  // ---------------------------------------------------------------- calendar
  console.log("calendar");
  await page.goto(`${BASE}/#/calendar`);
  await page.getByRole("button", { name: "Agenda" }).click();
  await page.getByRole("button", { name: "Event" }).click();
  const dlg = page.getByRole("dialog");
  await dlg.getByLabel("Title").fill("Dentist");
  await dlg.getByLabel("Starts").fill(`${mon}T15:00`);
  await dlg.getByLabel("Ends").fill(`${mon}T15:45`);
  await dlg.getByLabel("Location").fill("Main St Dental");
  await dlg.getByLabel("Reminder").selectOption({ label: "30 minutes before" });
  await dlg.getByRole("button", { name: "Save" }).click();
  await daySection(page, mon).getByText("Dentist").waitFor();
  check(await daySection(page, mon).getByText("3:00 PM").isVisible(), "new event shows at 3:00 PM on Monday");

  await page.getByRole("button", { name: "Event" }).click();
  await dlg.getByLabel("Title").fill("Standup");
  await dlg.getByLabel("Starts").fill(`${mon}T09:00`);
  await dlg.getByLabel("Ends").fill(`${mon}T09:15`);
  await dlg.getByLabel("Repeats").selectOption({ label: "Every weekday" });
  await dlg.getByRole("button", { name: "Save" }).click();
  await daySection(page, wed).getByText("Standup").waitFor();
  check((await page.locator(".row-ev", { hasText: "Standup" }).count()) >= 15, "weekday series expanded across the agenda");

  // Move only Tuesday's standup.
  await daySection(page, tue).locator(".row-ev", { hasText: "Standup" }).click();
  check(await dlg.getByText("Only this event").isVisible(), "repeating event asks which occurrences to change");
  await dlg.getByLabel("Starts").fill(`${tue}T11:00`);
  await dlg.getByLabel("Ends").fill(`${tue}T11:15`);
  await dlg.getByRole("button", { name: "Save" }).click();
  await daySection(page, tue).getByText("11:00 AM").waitFor();
  check(await daySection(page, mon).getByText("9:00 AM").isVisible(), "other occurrences unchanged");

  // Delete only Wednesday's.
  await daySection(page, wed).locator(".row-ev", { hasText: "Standup" }).click();
  await dlg.getByRole("button", { name: "Delete" }).click();
  await page.waitForTimeout(500);
  check((await daySection(page, wed).locator(".row-ev", { hasText: "Standup" }).count()) === 0, "single occurrence deleted");
  check((await daySection(page, addDays(mon, 3)).locator(".row-ev", { hasText: "Standup" }).count()) === 1, "Thursday still has standup");
  await shot(page, "10-agenda");

  // Edit the whole series from a later occurrence: time shifts, start date doesn't.
  await daySection(page, addDays(mon, 3)).locator(".row-ev", { hasText: "Standup" }).click();
  await dlg.getByLabel("All events in the series").check();
  await dlg.getByLabel("Starts").fill(`${addDays(mon, 3)}T09:30`);
  await dlg.getByLabel("Ends").fill(`${addDays(mon, 3)}T09:45`);
  await dlg.getByRole("button", { name: "Save" }).click();
  await daySection(page, mon).getByText("9:30 AM").waitFor();
  check(await daySection(page, tue).getByText("11:00 AM").isVisible(), "series edit kept the moved Tuesday occurrence");

  await page.getByRole("button", { name: "Week" }).click();
  if (mon > addDays(today, 6 - ((new Date(`${today}T12:00:00Z`).getUTCDay() + 6) % 7))) await page.getByRole("button", { name: "Next" }).click();
  await page.locator(".block", { hasText: "Dentist" }).waitFor();
  await shot(page, "11-week");
  await page.getByRole("button", { name: "Month" }).click();
  await page.getByRole("button", { name: "Today" }).click();
  if (mon.slice(0, 7) !== today.slice(0, 7)) await page.getByRole("button", { name: "Next" }).click();
  await page.locator(".chip", { hasText: "Dentist" }).waitFor();
  await shot(page, "12-month");

  // Live update from another session (server-sent "changed" event).
  await page.getByRole("button", { name: "Agenda" }).click();
  const bobToken = await apiLogin("bob", "bobpass1234");
  await apiPost(bobToken, "/api/events", { summary: "Made elsewhere", start: `${mon}T18:00` });
  await daySection(page, mon).getByText("Made elsewhere").waitFor({ timeout: 5000 });
  check(true, "event created elsewhere appeared without reload");

  // ------------------------------------------------------------------- tasks
  console.log("tasks");
  await page.goto(`${BASE}/#/tasks`);
  await page.getByLabel("New task").fill("Buy milk");
  await page.getByLabel("Due date").fill(today);
  await page.getByRole("button", { name: "Add" }).click();
  await page.getByRole("heading", { name: /Today/ }).waitFor();
  check(await page.getByText("Buy milk").isVisible(), "task added under Today");
  await page.getByLabel('Mark "Buy milk" done').check();
  await page.getByText("Buy milk").waitFor({ state: "detached" });
  await page.getByLabel("Show completed").check();
  await page.getByRole("heading", { name: /Completed/ }).waitFor();
  check(true, "completed task moves to Completed");
  await shot(page, "13-tasks");

  // ------------------------------------------------------------------- notes
  console.log("notes");
  await page.goto(`${BASE}/#/notes`);
  await page.getByRole("button", { name: "New" }).click();
  await page.getByLabel("Title").fill("Groceries");
  await page.getByLabel("Note", { exact: true }).fill("- eggs\n- **bread**");
  await page.getByText("Saved", { exact: true }).waitFor({ timeout: 5000 });
  await page.getByLabel("Search notes").fill("bread");
  await page.waitForTimeout(500);
  check((await page.locator("aside li a", { hasText: "Groceries" }).count()) === 1, "search finds the note by its body");
  await page.getByRole("button", { name: "Preview" }).click();
  check(await page.locator(".preview strong", { hasText: "bread" }).isVisible(), "markdown preview renders");
  await shot(page, "14-notes");

  // --------------------------------------------------------------- reminders
  console.log("reminders");
  const soon = new Date(Date.now() + 75_000);
  const local = new Intl.DateTimeFormat("sv-SE", { timeZone: TZ, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(soon).replace(" ", "T");
  await apiPost(bobToken, "/api/events", { summary: "Stretch break", start: local, reminders: [{ minutes_before: 1 }] });
  await page.locator(".toast.reminder", { hasText: "Stretch break" }).waitFor({ timeout: 60_000 });
  check(true, "reminder arrived as a toast");
  await shot(page, "15-reminder");

  // ---------------------------------------------------------------- settings
  console.log("settings");
  await page.goto(`${BASE}/#/settings`);
  await page.getByLabel("Display name").fill("Bob E.");
  await page.getByRole("button", { name: "Save" }).first().click();
  await page.locator("nav .me", { hasText: "Bob E." }).waitFor();
  check(true, "display name updated in the nav");
  await page.goto(`${BASE}/#/settings/assistant`);
  await page.getByText(/models available/).waitFor({ timeout: 20_000 });
  check((await page.getByLabel("Time zone").inputValue()) === TZ, "time zone defaulted to the browser's");
  await page.goto(`${BASE}/#/settings/models`);
  await page.getByRole("button", { name: "Test" }).click();
  await page.locator(".toast", { hasText: "reachable" }).waitFor({ timeout: 20_000 });
  check(true, "provider test reports reachable");
  await page.goto(`${BASE}/#/settings/devices`);
  await page.getByText("this device").waitFor();
  check(true, "devices list marks this device");

  await page.goto(`${BASE}/#/settings/sync`);
  await page.getByRole("button", { name: "CalDAV" }).click();
  await dlg.getByLabel("Server URL").fill("http://127.0.0.1:7731/");
  await dlg.getByLabel("Username").fill("lam");
  await dlg.getByLabel("Password").fill("davpass123");
  await dlg.getByRole("button", { name: "Connect" }).click();
  await dlg.getByText("Work").waitFor();
  await dlg.getByLabel("Sync into").selectOption({ label: "Into Personal" });
  await dlg.getByRole("button", { name: "Sync", exact: true }).click();
  await page.locator(".toast", { hasText: "Synced:" }).waitFor({ timeout: 20_000 });
  check(await dlg.getByText("Syncing into").isVisible(), "remote calendar linked");
  await shot(page, "16-sync-link");
  await dlg.getByRole("button", { name: "Close" }).click();
  check(await page.getByText("two-way").isVisible(), "link listed under the account");
  const report = await fetch("http://127.0.0.1:7731/lam/work/", {
    method: "REPORT",
    headers: { authorization: `Basic ${btoa("lam:davpass123")}`, depth: "1", "content-type": "application/xml" },
    body: '<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"/></c:filter></c:calendar-query>',
  }).then((r) => r.text());
  check(report.includes("SUMMARY:Dentist") && report.includes("SUMMARY:Standup"), "events pushed to the CalDAV server");
  check(report.includes("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR") && report.includes("RECURRENCE-ID") && report.includes("EXDATE"), "series pushed with its moved and deleted occurrences");
  await shot(page, "17-sync");

  // ------------------------------------------------------------------- admin
  console.log("admin");
  const admin = await newPage(browser, { tz: TZ });
  admin.on("dialog", (d) => d.accept());
  await login(admin, "admin", "adminpass123");
  await admin.goto(`${BASE}/#/admin`);
  await admin.getByText("@bob").waitFor();
  await admin.goto(`${BASE}/#/admin/invites`);
  await admin.getByLabel("Note").fill("For Carol");
  await admin.getByRole("button", { name: "Create invite link" }).click();
  const link = await admin.getByLabel("Invite link").inputValue();
  check(link.includes("#/register?invite=toi_"), "invite link created");
  await shot(admin, "18-admin-invite");
  const carol = await newPage(browser, { tz: TZ });
  await carol.goto(link);
  await carol.getByRole("heading", { name: "Create your account" }).waitFor();
  await carol.getByLabel("Username").fill("carol");
  await carol.getByLabel("Password").fill("carolpass123");
  await carol.getByRole("button", { name: "Create account" }).click();
  await carol.getByRole("navigation", { name: "Main" }).waitFor();
  check(carol.url().includes("#/chat"), "invited user registered and signed in");
  check((await carol.getByRole("link", { name: "Admin" }).count()) === 0, "regular user sees no Admin section");
  await admin.goto(`${BASE}/#/admin/server`);
  await admin.getByRole("heading", { name: "Google and Microsoft sync" }).waitFor();
  check(await admin.getByText("Work in progress").isVisible(), "Google/Microsoft sync shown as work in progress");
  await shot(admin, "19-admin-server");

  // ------------------------------------------------------------------ phones
  console.log("phone");
  const phone = await newPage(browser, { mobile: true, tz: TZ });
  await login(phone, "bob", "bobpass1234");
  for (const [route, name] of [["calendar", "20-phone-calendar"], ["tasks", "21-phone-tasks"], ["settings/sync", "22-phone-sync"]]) {
    await phone.goto(`${BASE}/#/${route}`);
    await phone.waitForTimeout(700);
    await shot(phone, name);
  }
  await phone.goto(`${BASE}/#/calendar`);
  await phone.locator(".row-ev", { hasText: "Dentist" }).first().click();
  await phone.getByRole("dialog").getByLabel("Title").waitFor();
  await shot(phone, "23-phone-editor");

  const bad = [...problems(page), ...problems(admin), ...problems(carol), ...problems(phone)];
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} catch (e) {
  for (const p of browser.contexts().flatMap((c) => c.pages())) {
    await p.screenshot({ path: `${(await import("./lib.mjs")).OUT}FAIL-${browser.contexts().indexOf(p.context())}.png` }).catch(() => {});
    if (p.problems?.length) console.log("page problems:", p.problems);
  }
  throw e;
} finally {
  await browser.close();
}
