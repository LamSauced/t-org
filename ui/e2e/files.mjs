// Reading uploaded files and the working folder, with the live model (Basalt).
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

/** A tiny valid one-page PDF showing `text`. */
function pdf(text) {
  const stream = `BT /F1 18 Tf 72 720 Td (${text}) Tj ET`;
  const objs = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  let out = "%PDF-1.4\n";
  const offsets = [];
  objs.forEach((o, i) => {
    offsets.push(out.length);
    out += `${i + 1} 0 obj\n${o}\nendobj\n`;
  });
  const xref = out.length;
  out += `xref\n0 ${objs.length + 1}\n0000000000 65535 f \n` + offsets.map((o) => `${String(o).padStart(10, "0")} 00000 n \n`).join("");
  out += `trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return Buffer.from(out, "latin1");
}

async function replyDone(page) {
  await page.getByRole("button", { name: "Stop" }).waitFor({ timeout: 60_000 });
  await page.getByRole("button", { name: "Stop" }).waitFor({ state: "detached", timeout: 300_000 });
}
async function ask(page, text, { newChat = false } = {}) {
  if (newChat) await page.goto(`${BASE}/#/chat/new`);
  await page.getByLabel("Message").fill(text);
  await page.getByLabel("Message").press("Enter");
}
const lastAnswer = (page) => page.locator(".msg.assistant").last().textContent();

const browser = await launch();
try {
  const page = await newPage(browser);
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");
  const token = await page.evaluate(() => localStorage.getItem("t-org.token"));
  const get = (path) => fetch(`${BASE}${path}`, { headers: { authorization: `Bearer ${token}` } });

  console.log("working folder");
  await page.goto(`${BASE}/#/settings/files`);
  await page.getByRole("heading", { name: "Working folder" }).waitFor();
  await page.getByLabel("On", { exact: true }).check();
  await page.locator(".toast", { hasText: "Working folder on" }).waitFor();
  check(await page.getByText("Empty. Ask the assistant").isVisible(), "working folder turned on (empty)");

  console.log("reading an uploaded PDF (live model)");
  await page.goto(`${BASE}/#/chat/new`);
  await page.locator('input[type="file"]').setInputFiles({ name: "q4-report.pdf", mimeType: "application/pdf", buffer: pdf("Q4 revenue rose 12 percent to 4.2 million dollars") });
  await page.locator(".pending .chip", { hasText: "q4-report.pdf" }).waitFor({ timeout: 30_000 });
  await ask(page, "What does the attached report say about revenue? Read the file.");
  await replyDone(page);
  check(await page.locator(".tool", { hasText: /File read/i }).count() >= 1, "the model read the file (file_read)");
  const a1 = await lastAnswer(page);
  check(/12/.test(a1) && /4\.2/.test(a1), `the answer uses the PDF's content: "${a1.trim().slice(0, 120)}"`);

  console.log("saving into the working folder");
  await ask(page, "Save a two-line summary of that report as reports/q4-summary.md in my working folder. Include the phrase \"12 percent\".");
  await replyDone(page);
  check((await page.locator(".tool.pending").count()) === 0, "creating a file didn't need approval");
  const r = await get("/api/workspace/file?path=reports/q4-summary.md");
  const saved = await r.text();
  check(r.ok && /12 percent/.test(saved), `reports/q4-summary.md created: ${JSON.stringify(saved.slice(0, 100))}`);

  console.log("editing asks first, with a diff");
  await ask(page, "In reports/q4-summary.md, change \"12 percent\" to \"13 percent\". Edit the file.");
  const card = page.locator(".tool.pending");
  await card.waitFor({ timeout: 300_000 });
  const summary = await card.locator(".summary").textContent();
  console.log("    approval summary:\n      " + summary.split("\n").join("\n      "));
  check(/Change reports\/q4-summary\.md/.test(summary) && /-.*12 percent/.test(summary) && /\+.*13 percent/.test(summary), "the approval shows the change as a diff");
  check(/12 percent/.test(await (await get("/api/workspace/file?path=reports/q4-summary.md")).text()), "nothing changed before approval");
  await shot(page, "90-workspace-diff");
  await card.getByRole("button", { name: "Allow", exact: true }).click();
  await replyDone(page);
  const edited = await (await get("/api/workspace/file?path=reports/q4-summary.md")).text();
  check(/13 percent/.test(edited) && !/12 percent/.test(edited), "the file was edited after approval");

  console.log("folder view and confinement");
  await page.goto(`${BASE}/#/settings/files`);
  await page.getByRole("button", { name: "📁 reports" }).click();
  await page.getByText("q4-summary.md").waitFor();
  check(true, "the file shows in Settings → Files");
  await shot(page, "91-files-settings");
  for (const bad of ["../t-org.db", "/etc/passwd", "reports/../../master.key"]) {
    const res = await get(`/api/workspace/file?path=${encodeURIComponent(bad)}`);
    check(res.status === 400, `refused to read ${bad} (${res.status})`);
  }

  const bad = problems(page, ["400 (Bad Request)"]);
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
}
