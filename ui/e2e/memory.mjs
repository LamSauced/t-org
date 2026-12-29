// Memory (M6) against e2e/server.sh with live models: Basalt (chat) and, by
// default, the built-in embedding model (downloaded into target/models once).
// EMBED_MODE=server uses an embedding server instead (EMBED_URL, default :8081).
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const EMBED_MODE = process.env.EMBED_MODE ?? "builtin";
const EMBED_URL = process.env.EMBED_URL ?? "http://127.0.0.1:8081";
const token = async (u, p) =>
  (await (await fetch(`${BASE}/api/auth/login`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ username: u, password: p }) })).json()).token;
async function api(tok, method, path, body) {
  const r = await fetch(`${BASE}${path}`, { method, headers: { "content-type": "application/json", authorization: `Bearer ${tok}` }, body: body && JSON.stringify(body) });
  if (!r.ok) throw new Error(`${method} ${path}: ${r.status} ${await r.text()}`);
  return r.status === 204 || r.status === 202 ? null : r.json();
}

const browser = await launch();
try {
  const bob = await token("bob", "bobpass1234");
  const admin = await token("admin", "adminpass123");
  await api(bob, "POST", "/api/notes", { title: "Wifi", body: "Home network password: tangerine-42" });
  await api(bob, "POST", "/api/notes", { title: "Japan trip", body: "Flights booked for April 12. Renew passport before then." });
  await api(bob, "POST", "/api/notes", { title: "Groceries", body: "eggs, bread, oat milk" });
  await api(admin, "POST", "/api/notes", { title: "Admin wifi", body: "Office network password: walnut-99" });

  // ---------------------------------------------------------------- admin setup
  console.log("admin");
  const ap = await newPage(browser);
  ap.on("dialog", (d) => d.accept());
  await login(ap, "admin", "adminpass123");
  await ap.goto(`${BASE}/#/admin/memory`);
  await ap.getByRole("heading", { name: "Memory", exact: true }).waitFor();
  check(await ap.getByLabel(/Built-in/).isChecked(), "the built-in model is the default");
  if (EMBED_MODE === "server") {
    await ap.getByLabel(/Embedding server/).check();
    await ap.getByLabel("Server URL").fill(EMBED_URL);
    await ap.getByRole("button", { name: "Qwen3-Embedding" }).click();
    await ap.getByRole("button", { name: "Save" }).click();
    await ap.locator(".toast", { hasText: "Saved" }).waitFor({ timeout: 30_000 });
  } else {
    // Downloads on first start (cached in target/models afterwards).
    await ap.getByText(/ready/).first().waitFor({ timeout: 900_000 });
  }
  await ap.getByRole("button", { name: "Test" }).waitFor({ timeout: 60_000 });
  await ap.getByRole("button", { name: "Test" }).click();
  await ap.locator(".toast", { hasText: /answers: \d+ dimensions/ }).waitFor({ timeout: 30_000 });
  check(true, `embedding model (${EMBED_MODE}) answers`);
  // Wait for the index to catch up.
  let st;
  for (let i = 0; i < 120; i++) {
    st = await api(admin, "GET", "/api/admin/memory");
    if (st.chunks >= 4 && st.pending === 0) break;
    await new Promise((r) => setTimeout(r, 1000));
  }
  check(st.pending === 0 && st.embedded >= 4, `index built (${st.embedded} embedded, ${st.dims} dims)`);
  await ap.reload();
  await ap.getByText(/embedded/).waitFor();
  await shot(ap, "50-admin-memory");

  // ---------------------------------------------------------------- search API
  const hits = await api(bob, "GET", `/api/memory/search?q=${encodeURIComponent("what is the internet code at home")}`);
  check(hits[0]?.title === 'Note "Wifi"', `search by meaning finds the wifi note (similarity ${hits[0]?.similarity?.toFixed(2)})`);
  check(!hits.some((h) => h.text.includes("walnut")), "another user's notes never show up");

  // ---------------------------------------------------------------- chat recall
  console.log("chat");
  const page = await newPage(browser);
  await login(page, "bob", "bobpass1234");
  const ask = async (t) => {
    await page.goto(`${BASE}/#/chat/new`);
    await page.getByLabel("Message").fill(t);
    await page.getByLabel("Message").press("Enter");
    // The reply runs while the Stop button shows; it's done when Send comes back.
    await page.getByRole("button", { name: "Stop" }).waitFor({ timeout: 30_000 });
    await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 300_000 });
  };
  await ask("What's the password for my home wifi?");
  const answer = await page.locator(".msg.assistant").last().textContent();
  check(answer.includes("tangerine-42"), "the reply uses the recalled note");
  check(await page.getByText(/Remembered \d+ item/).first().isVisible(), "the reply shows what it remembered");
  await page.getByText(/Remembered \d+ item/).first().click();
  check(await page.getByRole("link", { name: 'Note "Wifi"' }).isVisible(), "remembered items link to the note");
  await shot(page, "51-recall");

  // Later chats find earlier ones.
  await ask("Remember this: my sister's birthday is March 3rd and she loves orchids.");
  for (let i = 0; i < 60; i++) {
    const s = await api(admin, "GET", "/api/admin/memory");
    if (s.pending === 0 && s.chunks > st.chunks) break;
    await new Promise((r) => setTimeout(r, 1000));
  }
  await ask("What flowers should I get for my sister's birthday?");
  const a2 = await page.locator(".msg.assistant").last().textContent();
  check(/orchid/i.test(a2), "a new chat recalls what was said in an earlier one");
  await shot(page, "52-recall-chat");

  // Recall off: nothing added automatically.
  await page.goto(`${BASE}/#/settings/assistant`);
  await page.getByLabel(/Remember: bring up/).uncheck();
  await page.getByRole("button", { name: "Save" }).click();
  await page.locator(".toast", { hasText: "Assistant settings saved" }).waitFor();
  await ask("Hi! What's on my grocery list?");
  check((await page.locator(".msg.assistant").last().getByText(/Remembered/).count()) === 0, "with recall off, nothing is brought up automatically");
  const used = await page.locator(".tool", { hasText: /memory search/i }).count();
  console.log(`    (model ${used ? "searched memory itself" : "answered without searching"})`);
  await shot(page, "53-recall-off");

  const bad = [...problems(ap), ...problems(page)];
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} catch (e) {
  for (const [i, p] of browser.contexts().flatMap((c) => c.pages()).entries()) {
    await p.screenshot({ path: `${new URL("./out/", import.meta.url).pathname}FAIL-memory-${i}.png` }).catch(() => {});
  }
  throw e;
} finally {
  await browser.close();
}
