// Shell + chat smoke test (needs a running server with users and a provider).
import { BASE, check, launch, login, newPage, problems, shot } from "./lib.mjs";

const browser = await launch();
try {
  const page = await newPage(browser);
  await page.goto(BASE);
  check(await page.getByRole("heading", { name: "Sign in" }).isVisible(), "login screen shown");
  await page.getByLabel("Username").fill("bob");
  await page.getByLabel("Password").fill("wrong-password");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("alert").waitFor();
  check((await page.getByRole("alert").textContent()).includes("invalid credentials"), "bad password rejected with a message");
  await shot(page, "01-login");

  await login(page, "bob", "bobpass1234");
  check(page.url().includes("#/chat"), "lands on chat after sign-in");
  await shot(page, "02-chat-empty");

  await page.getByLabel("Message").fill("What time is it in Tokyo right now? Use the tool.");
  await page.getByLabel("Message").press("Enter");
  await page.locator(".typing, .md").first().waitFor({ timeout: 20000 });
  // Wait for the reply to finish (Send button comes back).
  await page.getByRole("button", { name: "Send" }).waitFor({ timeout: 240000 });
  await page.waitForTimeout(300);
  const tool = page.locator("details.tool");
  check((await tool.count()) >= 1, "tool call card rendered");
  check((await page.locator(".msg.assistant .md").count()) >= 1, "assistant answer rendered");
  await tool.first().click();
  await shot(page, "03-chat-reply");
  check(/#\/chat\/[0-9a-f-]{36}$/.test(page.url()), "new conversation got its own URL");

  // Reload keeps the conversation.
  await page.reload();
  await page.locator(".msg.assistant .md").first().waitFor();
  check((await page.locator(".list li a").count()) === 1, "conversation listed after reload");

  // Phone layout.
  const phone = await newPage(browser, { mobile: true });
  await login(phone, "bob", "bobpass1234");
  await phone.waitForTimeout(300);
  await shot(phone, "04-phone-list");
  await phone.locator(".list li a").first().click();
  await phone.locator(".msg.assistant").first().waitFor();
  await shot(phone, "05-phone-thread");

  const bad = [...problems(page, ["401", "invalid credentials"]), ...problems(phone)];
  check(bad.length === 0, `no console/page errors (${bad.join(" | ")})`);
} finally {
  await browser.close();
}
