// Email (batch send) against e2e/server.sh: set up the account, then ask the
// live model (Basalt) to email three people; approve the batch; check delivery
// at the fake SMTP server.
import { readFileSync, existsSync } from "node:fs";
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const MAIL = new URL("../../target/e2e/mail.jsonl", import.meta.url).pathname;
const inbox = () => (existsSync(MAIL) ? readFileSync(MAIL, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);

/** Wait until the assistant has started replying and then finished. */
async function replyDone(page) {
  await page.getByRole("button", { name: "Stop" }).waitFor({ timeout: 60_000 });
  await page.getByRole("button", { name: "Stop" }).waitFor({ state: "detached", timeout: 300_000 });
}

const browser = await launch();
try {
  const page = await newPage(browser);
  page.on("dialog", (d) => d.accept());
  await login(page, "bob", "bobpass1234");

  console.log("account");
  await page.goto(`${BASE}/#/settings/email`);
  await page.getByRole("heading", { name: "Email", exact: true }).waitFor();
  await page.getByLabel("Your email address").fill("bob@example.com");
  await page.getByLabel(/^Name/).fill("Bob Example");
  await page.getByLabel("SMTP server").fill("localhost");
  await page.getByLabel("Port", { exact: true }).fill("7734");
  await page.getByLabel("Security").selectOption("none");
  check(await page.getByText("travel unencrypted").isVisible(), "warns about sending without TLS");
  await page.getByLabel(/^Password/).fill("wrong");
  await page.getByRole("button", { name: "Save" }).click();
  await page.locator(".toast", { hasText: "couldn't sign in" }).waitFor({ timeout: 30_000 });
  check(true, "a wrong password is caught before saving");
  await page.getByLabel(/^Password/).fill("app-pass");
  await page.getByRole("button", { name: "Save" }).click();
  await page.getByText("Sending as").waitFor({ timeout: 30_000 });
  await page.getByRole("button", { name: "Send me a test email" }).click();
  await page.locator(".toast", { hasText: "Test email sent" }).waitFor({ timeout: 30_000 });
  check(inbox().some((m) => m.to.includes("<bob@example.com>") && m.data.includes("t-org test email")), "test email delivered");
  await shot(page, "80-email-settings");

  console.log("chat (live model)");
  const before = inbox().length;
  await page.goto(`${BASE}/#/chat/new`);
  await page.getByLabel("Message").fill(
    "Email ana@example.com, ben@example.com and cy@example.com, one email each, reminding them about the volunteer shift on Saturday at 9am at the community garden. Greet each by first name (Ana, Ben, Cy). Draft them and send them.",
  );
  await page.getByLabel("Message").press("Enter");
  // The model drafts (no approval), then either asks to send or calls send directly.
  const card = page.locator(".tool.pending");
  const first = await Promise.race([
    card.waitFor({ timeout: 300_000 }).then(() => "approval"),
    replyDone(page).then(() => "replied"),
  ]);
  if (first === "replied") {
    console.log("    model showed the draft and asked first; confirming");
    await page.getByLabel("Message").fill("Yes, send them.");
    await page.getByLabel("Message").press("Enter");
    await card.waitFor({ timeout: 300_000 });
  }
  check(await page.locator(".tool", { hasText: /Email draft batch/i }).count() >= 1, "the model drafted the batch first");
  const summary = await card.locator(".summary").textContent();
  console.log("    approval summary:\n      " + summary.split("\n").join("\n      "));
  check(/^Send 3 emails from bob@example.com/.test(summary), "approval shows a readable summary of the batch");
  check(["ana@example.com", "ben@example.com", "cy@example.com"].every((a) => summary.includes(a)), "every recipient is listed");
  check(inbox().length === before, "nothing sent before approval");
  await shot(page, "81-email-approval");
  await card.getByRole("button", { name: "Allow", exact: true }).click();
  await page.locator(".tool", { hasText: /Email send batch/i }).locator(".badge", { hasText: "done" }).waitFor({ timeout: 120_000 });
  await page.getByRole("button", { name: "Stop" }).waitFor({ state: "detached", timeout: 300_000 });
  const sent = inbox().slice(before);
  check(sent.length === 3, `three emails delivered (${sent.length})`);
  for (const [addr, name] of [["ana", "Ana"], ["ben", "Ben"], ["cy", "Cy"]]) {
    const m = sent.find((x) => x.to.includes(`<${addr}@example.com>`));
    check(!!m && m.data.includes("From: \"Bob Example\" <bob@example.com>") && m.data.includes(name), `${name}'s email: own copy, greeted by name`);
  }
  await shot(page, "82-email-sent");

  console.log("attachment + formatting (live model)");
  const pdf = Buffer.concat([Buffer.from("%PDF-1.4\n"), Buffer.from(Array.from({ length: 4000 }, (_, i) => i % 256))]);
  const before2 = inbox().length;
  await page.goto(`${BASE}/#/chat/new`);
  await page.locator('input[type="file"]').setInputFiles({ name: "q4-report.pdf", mimeType: "application/pdf", buffer: pdf });
  await page.locator(".pending .chip", { hasText: "q4-report.pdf" }).waitFor({ timeout: 30_000 });
  check(true, "file uploaded from the chat composer");
  await page.getByLabel("Message").fill(
    "Email the attached file to dan@example.com with the subject \"Q4 report\". In the body, greet Dan and write the words **total up 12%** in bold. Draft it and send it.",
  );
  await page.getByLabel("Message").press("Enter");
  await page.locator(".msg.user .file", { hasText: "q4-report.pdf" }).waitFor();
  check(true, "the message shows the file as a chip");
  const card2 = page.locator(".tool.pending");
  const first2 = await Promise.race([
    card2.waitFor({ timeout: 300_000 }).then(() => "approval"),
    replyDone(page).then(() => "replied"),
  ]);
  if (first2 === "replied") {
    console.log("    model asked first; confirming");
    await page.getByLabel("Message").fill("Yes, send it.");
    await page.getByLabel("Message").press("Enter");
    await card2.waitFor({ timeout: 300_000 });
  }
  const summary2 = await card2.locator(".summary").textContent();
  console.log("    approval summary:\n      " + summary2.split("\n").join("\n      "));
  check(summary2.includes("dan@example.com") && summary2.includes("Attached: q4-report.pdf"), "approval lists the attachment");
  await shot(page, "83-email-attachment-approval");
  await card2.getByRole("button", { name: "Allow", exact: true }).click();
  await page.locator(".tool", { hasText: /Email send batch/i }).last().locator(".badge", { hasText: "done" }).waitFor({ timeout: 120_000 });
  await page.getByRole("button", { name: "Stop" }).waitFor({ state: "detached", timeout: 300_000 });
  const got = inbox().slice(before2).find((m) => m.to.includes("<dan@example.com>"));
  check(!!got, "Dan's email delivered");
  check(got.data.includes("multipart/mixed") && got.data.includes("text/html"), "sent as HTML + text with an attachment");
  check(/<strong>total up 12%<\/strong>/.test(got.data.replace(/=\n/g, "")), "bold text rendered as HTML");
  const part = got.data.slice(got.data.indexOf('filename="q4-report.pdf"'));
  const b64 = part.slice(part.indexOf("\n\n") + 2).split("\n").filter((l) => /^[A-Za-z0-9+/=]+$/.test(l)).join("");
  check(Buffer.from(b64, "base64").equals(pdf), "the PDF arrived intact (base64)");

  await page.goto(`${BASE}/#/settings/files`);
  await page.getByText("Uploaded files").waitFor();
  const filesCard = page.locator(".card", { has: page.getByRole("heading", { name: "Uploaded files" }) });
  check(await filesCard.getByText("q4-report.pdf").isVisible(), "the uploaded file is listed under Settings → Files");
  await page.goto(`${BASE}/#/settings/email`);
  await page.getByText("Recent batches").waitFor();
  check(await page.locator(".badge", { hasText: "sent" }).first().isVisible(), "the batch is listed as sent");

  const bad = problems(page, ["400 (Bad Request)"]);
  check(bad.length === 0, `no console/page errors${bad.length ? ": " + bad.join(" | ") : ""}`);
} finally {
  await browser.close();
}
