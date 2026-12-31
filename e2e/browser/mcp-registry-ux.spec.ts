import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const handlers = join(root, "../raxor-nip-handlers");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-mcpreg-"));
  proc = spawn(join(root, "target/debug/raxor-server"), [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent") } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
  const r = await fetch("http://127.0.0.1:18788/api/v1/saved-prompts", {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: JSON.stringify({ title: "Review checklist",
      body: "Review {topic} against {criteria} carefully" }) });
  expect(r.ok).toBeTruthy();
});
test.afterAll(() => proc?.kill());
test("MCP registry discover/confirm/CRUD + prompt library + card titles", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  page.on("dialog", (d) => d.accept());
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /MCP App/ }).click();
  // Card title assistant-ui style: mono label + title slot
  await expect(page.locator('[data-slot="card-title"]').first()).toBeVisible();
  await expect(page.locator(".rx-card-mono").first()).toContainText(/Docked|Card/);
  // Registry: discover handlers repo -> pending -> confirm -> iframe
  await page.locator('[data-slot="mcp-registry"] button').first().click();
  await page.getByLabel("Discover repo path").fill(handlers);
  await page.getByRole("button", { name: "Discover", exact: true }).click();
  await expect(page.locator('[data-slot="mcp-registry-nip"]'))
    .toContainText("pending_review", { timeout: 10000 });
  await page.getByRole("button", { name: "Confirm MCP app nip" }).click();
  await expect(page.locator('[data-slot="mcp-registry-nip"]'))
    .toContainText("active", { timeout: 10000 });
  const frame = page.frameLocator('[data-slot="mcp-app-frame"]');
  await expect(frame.getByTestId("tab-claims")).toContainText("Claims (2)",
    { timeout: 15000 });
  await expect(frame.getByTestId("tab-claims"))
    .toHaveAttribute("aria-pressed", "true");
  await frame.getByTestId("tab-sources").click();
  await expect(frame.getByTestId("tab-sources"))
    .toHaveAttribute("aria-pressed", "true");
  await page.screenshot({ path: join(root,
    "../your_files/raxor-mcp-registry-light-2027-01-01.png") });
  // Prompt library: search, preview chips, Enter inserts to composer
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Prompt library/ }).click();
  await page.getByLabel("Search prompts").fill("Review");
  await expect(page.locator('[data-slot="prompt-preview"]'))
    .toContainText("{topic}");
  await page.getByLabel("Search prompts").press("Enter");
  await expect(page.locator(".rx-composer-input"))
    .toHaveValue(/Review \{topic\}/, { timeout: 10000 });
  await page.screenshot({ path: join(root,
    "../your_files/raxor-prompt-library-2027-01-01.png") });
  // CRUD disable + delete
  await page.getByRole("button", { name: "Disable MCP app nip" }).click();
  await expect(page.locator('[data-slot="mcp-registry-nip"]'))
    .toContainText("disabled", { timeout: 10000 });
  await page.getByRole("button", { name: "Delete MCP app nip" }).click();
  await expect(page.locator('[data-slot="mcp-registry-nip"]'))
    .toHaveCount(0, { timeout: 10000 });
  // Dark screenshot of card titles/registry
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Toggle theme/ }).click();
  await page.screenshot({ path: join(root,
    "../your_files/raxor-mcp-registry-dark-2027-01-01.png") });
});
