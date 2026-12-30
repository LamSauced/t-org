// Images, scans, spreadsheets, slides, working-folder memory and restoring
// earlier versions, with the live model (Basalt; muse-glimmer accepts images).
import { readFileSync } from "node:fs";
import { crc32 } from "node:zlib";
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const SCAN = readFileSync(new URL("../../crates/core/tests/fixtures/scanned-invoice.png", import.meta.url));

/** A zip archive (stored, no compression) of `{ name: text }`. */
function zip(files) {
  const parts = [];
  const central = [];
  let offset = 0;
  for (const [name, text] of Object.entries(files)) {
    const n = Buffer.from(name);
    const data = Buffer.from(text);
    const crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(n.length, 26);
    parts.push(local, n, data);
    const c = Buffer.alloc(46);
    c.writeUInt32LE(0x02014b50, 0);
    c.writeUInt16LE(20, 4);
    c.writeUInt16LE(20, 6);
    c.writeUInt32LE(crc, 16);
    c.writeUInt32LE(data.length, 20);
    c.writeUInt32LE(data.length, 24);
    c.writeUInt16LE(n.length, 28);
    c.writeUInt32LE(offset, 42);
    central.push(c, n);
    offset += local.length + n.length + data.length;
  }
  const cd = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(Object.keys(files).length, 8);
  end.writeUInt16LE(Object.keys(files).length, 10);
  end.writeUInt32LE(cd.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...parts, cd, end]);
}

const ct = "http://schemas.openxmlformats.org/package/2006/content-types";
const rel = "http://schemas.openxmlformats.org/package/2006/relationships";
const odoc = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const cell = (r, v) => (typeof v === "number" ? `<c r="${r}"><v>${v}</v></c>` : `<c r="${r}" t="inlineStr"><is><t>${v}</t></is></c>`);
const XLSX = zip({
  "[Content_Types].xml": `<?xml version="1.0"?><Types xmlns="${ct}"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>`,
  "_rels/.rels": `<?xml version="1.0"?><Relationships xmlns="${rel}"><Relationship Id="rId1" Type="${odoc}/officeDocument" Target="xl/workbook.xml"/></Relationships>`,
  "xl/workbook.xml": `<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="${odoc}"><sheets><sheet name="Party budget" sheetId="1" r:id="rId1"/></sheets></workbook>`,
  "xl/_rels/workbook.xml.rels": `<?xml version="1.0"?><Relationships xmlns="${rel}"><Relationship Id="rId1" Type="${odoc}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>`,
  "xl/worksheets/sheet1.xml": `<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>${[
    ["Item", "Cost"],
    ["Venue", 450],
    ["Catering", 830],
    ["Balloons", 37],
  ]
    .map((row, i) => `<row r="${i + 1}">${row.map((v, j) => cell(`${"AB"[j]}${i + 1}`, v)).join("")}</row>`)
    .join("")}</sheetData></worksheet>`,
});
const slide = (t) => `<p:sld><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>${t}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>`;
const PPTX = zip({
  "ppt/slides/slide1.xml": slide("Garden club kickoff"),
  "ppt/slides/slide2.xml": slide("Plant the tomatoes on April 18"),
  "ppt/slides/slide3.xml": slide("Questions?"),
});

async function replyDone(page) {
  await page.getByRole("button", { name: "Stop" }).waitFor({ timeout: 60_000 });
  await page.getByRole("button", { name: "Stop" }).waitFor({ state: "detached", timeout: 300_000 });
}
async function attachAndAsk(page, file, text) {
  await page.goto(`${BASE}/#/chat/new`);
  await page.locator('input[type="file"]').setInputFiles(file);
  await page.locator(".pending .chip", { hasText: file.name }).waitFor({ timeout: 30_000 });
  await page.getByLabel("Message").fill(text);
  await page.getByLabel("Message").press("Enter");
  await replyDone(page);
  return (await page.locator(".msg.assistant").last().textContent()) ?? "";
}
const tools = (page) => page.locator(".tool").allTextContents();

async function setVision(page, on) {
  await page.goto(`${BASE}/#/settings/models`);
  await page.getByRole("button", { name: "Edit Basalt" }).click();
  const box = page.getByLabel("The model can see images");
  if (on) await box.check();
  else await box.uncheck();
  await page.getByRole("button", { name: "Save" }).click();
  await page.getByRole("button", { name: "Save" }).waitFor({ state: "detached" });
}

const browser = await launch();
try {
  const admin = await newPage(browser);
  await login(admin, "admin", "adminpass123");
  console.log("vision on (admin, Settings → Models)");
  await setVision(admin, true);
  check(await admin.getByText("sees images").isVisible(), "Basalt is marked as seeing images");

  const page = await newPage(browser);
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");
  const token = await page.evaluate(() => localStorage.getItem("t-org.token"));
  const get = (path) => fetch(`${BASE}${path}`, { headers: { authorization: `Bearer ${token}` } });
  const scan = { name: "invoice-scan.png", mimeType: "image/png", buffer: SCAN };

  console.log("an attached scan, seen by the model");
  let a = await attachAndAsk(page, scan, "What is the total due on this invoice, and the invoice number? Answer from the image.");
  check(/1,?284\.50/.test(a) && /2027-0412/.test(a), `answered from the image: "${a.trim().slice(0, 120)}"`);
  await shot(page, "92-vision-answer");

  console.log("vision off: the same scan via OCR");
  await setVision(admin, false);
  a = await attachAndAsk(page, scan, "What is the total due on the attached invoice? Read the file.");
  const used = await tools(page);
  check(used.some((t) => /File read|View image/i.test(t)), `the model read the file (${used.map((t) => t.trim().split("\n")[0]).join(", ")})`);
  check(/1,?284\.50/.test(a), `answered from the OCR text: "${a.trim().slice(0, 120)}"`);

  console.log("a spreadsheet and slides");
  a = await attachAndAsk(page, { name: "party-budget.xlsx", mimeType: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", buffer: XLSX }, "What's the most expensive item in the attached budget, and what's the total? Read the file.");
  check(/Catering/i.test(a) && /1,?317/.test(a), `spreadsheet answer: "${a.trim().slice(0, 140)}"`);
  a = await attachAndAsk(page, { name: "garden.pptx", mimeType: "application/vnd.openxmlformats-officedocument.presentationml.presentation", buffer: PPTX }, "How many slides does the attached deck have, and when do we plant the tomatoes? Read the file.");
  check(/\b3\b|three/i.test(a) && /April 18|18 April/i.test(a), `slides answer: "${a.trim().slice(0, 140)}"`);

  console.log("working-folder files in memory");
  await page.goto(`${BASE}/#/settings/files`);
  await page.getByRole("heading", { name: "Working folder" }).waitFor();
  const on = page.getByLabel("On", { exact: true });
  if (!(await on.isChecked())) {
    await on.check();
    await page.locator(".toast", { hasText: "Working folder on" }).waitFor();
  }
  await page.locator('.browse-bar input[type="file"]').setInputFiles({ name: "allotment.md", mimeType: "text/markdown", buffer: Buffer.from("# Allotment\nPlot 14B: the shed key is under the blue watering can.\n") });
  await page.getByText("allotment.md").waitFor();
  let hits = [];
  // Indexed at once (keywords); embedding on the CPU can take a while after the chats above.
  for (let i = 0; i < 120 && hits[0]?.kind !== "file"; i++) {
    await new Promise((r) => setTimeout(r, 500));
    hits = await (await get("/api/memory/search?q=" + encodeURIComponent("shed key watering can"))).json();
  }
  check(hits[0]?.kind === "file" && hits[0].title === 'File "allotment.md"', `memory search finds the file (${hits[0]?.title})`);

  console.log("restoring a deleted file");
  await page.getByRole("button", { name: "Delete allotment.md" }).click();
  await page.locator(".versions li", { hasText: "allotment.md" }).waitFor();
  const row = page.locator(".versions li", { hasText: "allotment.md" }).first();
  check(/deleted/.test(await row.textContent()), "the deleted file is listed under Earlier versions");
  await row.getByRole("button", { name: "Preview" }).click();
  await row.locator(".summary").waitFor();
  check(/Bring back deleted allotment\.md/.test(await row.locator(".summary").textContent()), "preview says what restoring does");
  await shot(page, "93-earlier-versions");
  await row.getByRole("button", { name: "Bring back" }).click();
  await page.locator(".toast", { hasText: "Restored allotment.md" }).waitFor();
  const back = await (await get("/api/workspace/file?path=allotment.md")).text();
  check(/blue watering can/.test(back), "the file is back with its content");

  const bad = [...problems(page), ...problems(admin)];
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
}
