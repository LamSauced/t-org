// Tools walkthrough (M5) against e2e/server.sh: MCP servers, custom tools,
// tool settings, and approving / denying tool calls in chat. Chat uses the
// scripted model (fake_model.py): "CALL <tool> <json>" makes it call a tool.
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const FIXTURE = new URL("../../crates/core/tests/fixtures/mcp_server.py", import.meta.url).pathname;

async function api(token, method, path, body) {
  const r = await fetch(`${BASE}${path}`, {
    method,
    headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${method} ${path}: ${r.status} ${await r.text()}`);
  return r.status === 204 ? null : r.json();
}
const token = async (u, p) =>
  (await (await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ username: u, password: p }) })).json()).token;

/** Send a chat message in a fresh conversation. */
async function ask(page, text) {
  await page.goto(`${BASE}/#/chat/new`);
  await page.getByLabel("Message").fill(text);
  await page.getByLabel("Message").press("Enter");
}

const browser = await launch();
try {
  // ------------------------------------------------------------ admin: MCP command server
  console.log("admin");
  const admin = await newPage(browser);
  admin.on("dialog", (d) => d.accept());
  await login(admin, "admin", "adminpass123");
  await admin.goto(`${BASE}/#/admin/server`);
  await admin.getByRole("heading", { name: "Network and tools" }).waitFor();
  check(await admin.getByText("allowed").first().isVisible(), "admin sees that commands are allowed");
  await admin.goto(`${BASE}/#/settings/tools`);
  await admin.getByRole("button", { name: "Add server" }).click();
  const dlg = admin.getByRole("dialog");
  await dlg.getByLabel("Name", { exact: true }).fill("fx");
  await dlg.getByLabel("Type").selectOption("stdio");
  await dlg.getByLabel("Command", { exact: true }).fill("python3");
  await dlg.getByLabel(/^Arguments/).fill(FIXTURE);
  await dlg.getByRole("button", { name: "Connect" }).click();
  await admin.locator(".toast", { hasText: "Connected to fx: 4 tools" }).waitFor({ timeout: 30_000 });
  check(true, "admin connected a command MCP server (4 tools)");
  await admin.getByRole("heading", { name: "MCP: fx" }).waitFor();
  await shot(admin, "30-tools-admin");

  // ------------------------------------------------------------ bob: tools settings
  console.log("bob settings");
  const page = await newPage(browser);
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");
  await page.goto(`${BASE}/#/settings/tools`);
  await page.getByRole("heading", { name: "MCP: fx" }).waitFor();
  check(!(await page.getByLabel("Ask before fx_echo").isChecked()), "read-only MCP tool runs without asking");
  check(await page.getByLabel("Ask before fx_write").isChecked(), "other MCP tools ask first");
  check(await page.getByLabel("Ask before note_delete").isChecked(), "deleting asks first by default");
  check(!(await page.getByLabel("Ask before calendar_create_event").isChecked()), "creating doesn't ask by default");
  check((await page.locator("li", { hasText: "fx" }).getByRole("button", { name: /Edit fx/ }).count()) === 0, "users can't edit the shared server");

  // Personal HTTP MCP server with a bearer token.
  await page.getByRole("button", { name: "Add server" }).click();
  const bdlg = page.getByRole("dialog");
  check((await bdlg.getByLabel("Type").count()) === 0, "users can't add command servers");
  await bdlg.getByLabel("Name", { exact: true }).fill("web");
  await bdlg.getByLabel("URL", { exact: true }).fill("http://127.0.0.1:7732/mcp");
  await bdlg.getByLabel(/^Headers/).fill("Authorization: Bearer wrong");
  await bdlg.getByRole("button", { name: "Connect" }).click();
  await page.locator(".toast", { hasText: "couldn't connect" }).waitFor({ timeout: 30_000 });
  check(true, "wrong token is reported and not saved");
  await bdlg.getByLabel(/^Headers/).fill("Authorization: Bearer t0k");
  await bdlg.getByRole("button", { name: "Connect" }).click();
  await page.locator(".toast", { hasText: "Connected to web: 4 tools" }).waitFor({ timeout: 30_000 });
  await page.getByRole("heading", { name: "MCP: web" }).waitFor();
  check(true, "personal HTTP MCP server connected");

  // Custom web-request tool (calls t-org's own health endpoint) and its test runner.
  await page.getByRole("button", { name: "New tool" }).click();
  await bdlg.getByLabel("Name", { exact: true }).fill("server_health");
  await bdlg.getByLabel("Description").fill("Check whether the t-org server is up.");
  await bdlg.getByLabel("URL", { exact: true }).fill(`${BASE}/api/health`);
  await bdlg.getByRole("button", { name: "Save" }).click();
  await page.getByRole("heading", { name: "Custom" }).waitFor();
  await page.locator("li", { hasText: "server_health" }).getByRole("button", { name: "Test" }).click();
  await bdlg.getByRole("button", { name: "Run" }).click();
  await bdlg.locator("pre.out").waitFor();
  check((await bdlg.locator("pre.out").textContent()).includes("ok"), "custom tool test run returns the response");
  await shot(page, "31-custom-test");
  await bdlg.getByRole("button", { name: "Close", exact: true }).last().click();
  await shot(page, "32-tools-bob");

  // ------------------------------------------------------------ chat: approvals
  console.log("chat approvals");
  const bob = await token("bob", "bobpass1234");
  const fake = await api(bob, "POST", "/api/providers", { name: "Scripted", base_url: "http://127.0.0.1:7733", default_model: "fake" });
  await api(bob, "PUT", "/api/me/chat-settings", { provider_id: fake.id, model: "fake" });
  const note = await api(bob, "POST", "/api/notes", { title: "Old shopping list", body: "eggs, milk" });

  await ask(page, `CALL note_delete {"note_id":"${note.id}"}`);
  const card = page.locator(".tool.pending");
  await card.waitFor({ timeout: 30_000 });
  check(await card.getByText("needs your OK").isVisible(), "the chat pauses with an approval card");
  check((await card.locator("pre").first().textContent()).includes(note.id), "the card shows the exact arguments");
  // Survives a reload.
  await page.reload();
  await page.locator(".tool.pending").waitFor({ timeout: 20_000 });
  check(true, "pending approval is still shown after a reload");
  await shot(page, "33-approval");
  await page.locator(".tool.pending").getByRole("button", { name: "Deny" }).click();
  await page.locator(".tool .badge", { hasText: "declined" }).waitFor({ timeout: 30_000 });
  await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 30_000 });
  check(!!(await api(bob, "GET", `/api/notes/${note.id}`)), "denied: the note still exists");
  await shot(page, "34-denied");

  await ask(page, `CALL note_delete {"note_id":"${note.id}"}`);
  await page.locator(".tool.pending").waitFor({ timeout: 30_000 });
  await page.locator(".tool.pending").getByRole("button", { name: "Allow", exact: true }).click();
  await page.locator(".tool .badge", { hasText: "done" }).waitFor({ timeout: 60_000 });
  await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 30_000 });
  const gone = await fetch(`${BASE}/api/notes/${note.id}`, { headers: { authorization: `Bearer ${bob}` } });
  check(gone.status === 404, "allowed: the note was deleted");

  // MCP tools from chat: read-only runs straight away; writes ask.
  await ask(page, 'CALL fx_echo {"text":"hello from chat"}');
  await page.locator(".tool", { hasText: "fx: echo" }).locator(".badge", { hasText: "done" }).waitFor({ timeout: 30_000 });
  await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 30_000 });
  check((await page.locator(".tool.pending").count()) === 0, "read-only MCP tool ran without asking");
  await page.locator(".tool", { hasText: "fx: echo" }).locator("summary").click();
  check((await page.locator(".tool", { hasText: "fx: echo" }).textContent()).includes("echo: hello from chat"), "MCP result shown in the tool card");

  await ask(page, 'CALL web_write {"text":"buy bread"}');
  await page.locator(".tool.pending", { hasText: "web: write" }).waitFor({ timeout: 30_000 });
  await page.locator(".tool.pending").getByRole("button", { name: "Always allow" }).click();
  await page.locator(".tool", { hasText: "web: write" }).locator(".badge", { hasText: "done" }).waitFor({ timeout: 60_000 });
  await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 30_000 });
  const tools = await api(bob, "GET", "/api/tools");
  check(tools.find((t) => t.name === "web_write")?.confirm === false, '"Always allow" turned off asking for that tool');

  // ------------------------------------------------------------ turning a tool off
  await api(bob, "PUT", "/api/tools/get_current_time/prefs", { enabled: false, confirm: null });
  await page.goto(`${BASE}/#/settings/tools`);
  await page.getByLabel("Use get_current_time").waitFor();
  check(!(await page.getByLabel("Use get_current_time").isChecked()), "turned-off tool shows as off");
  await page.getByLabel("Use get_current_time").check();
  await page.waitForTimeout(400);
  check((await api(bob, "GET", "/api/tools")).find((t) => t.name === "get_current_time").enabled, "turned back on from settings");

  // ------------------------------------------------------------ phone
  const phone = await newPage(browser, { mobile: true });
  await login(phone, "bob", "bobpass1234");
  await phone.goto(`${BASE}/#/settings/tools`);
  await phone.getByRole("heading", { name: "MCP: fx" }).waitFor();
  await shot(phone, "35-phone-tools");

  const bad = [...problems(admin, ["400 (Bad Request)"]), ...problems(page, ["400 (Bad Request)"]), ...problems(phone)];
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} catch (e) {
  for (const [i, p] of browser.contexts().flatMap((c) => c.pages()).entries()) {
    await p.screenshot({ path: `${new URL("./out/", import.meta.url).pathname}FAIL-tools-${i}.png` }).catch(() => {});
  }
  throw e;
} finally {
  await browser.close();
}
