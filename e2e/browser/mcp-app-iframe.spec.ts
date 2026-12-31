import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-mcpapp-"));
  const data = join(lake, "nip-data.json");
  const app = join(root, "../raxor-nip-handlers/app/target/debug/raxor-nip-app");
  proc = spawn(join(root, "target/debug/raxor-server"), [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent"),
      RAXOR_MCP_APPS_JSON: JSON.stringify([{ id: "nip", name: "NIP Data",
        command: app, args: ["--stdio", "--fixture"],
        env: { NIP_APP_DATA: data,
               UNSLOTH_BASE_URL: "http://127.0.0.1:9" } }]) } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});
test.afterAll(() => proc?.kill());
test("MCP app iframe dashboard + bridge verify", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  page.on("dialog", (d) => d.accept()); // mutating-tool approval confirm
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /MCP App/ }).click();
  const frame = page.frameLocator('[data-slot="mcp-app-frame"]');
  await expect(frame.getByTestId("tab-sources")).toContainText("Sources (3)",
    { timeout: 15000 });
  await expect(frame.getByTestId("tab-claims")).toContainText("Claims (2)");
  await expect(frame.getByTestId("status-banner"))
    .toContainText("Unsloth endpoint down");
  // Theme: light initial injection, then live toggle to dark.
  const frameEl = page.locator('[data-slot="mcp-app-frame"]');
  const bg = async () => frame.locator("body").evaluate(
    (el) => getComputedStyle(el).backgroundColor);
  const themeAttr = async () => frame.locator("html").evaluate(
    (el) => el.getAttribute("data-theme"));
  await expect.poll(themeAttr).toBe("light");
  const lightBg = await bg();
  await page.screenshot({ path: join(root,
    "../your_files/raxor-mcp-app-light-2027-01-01.png") });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Toggle theme/ }).click();
  await expect.poll(themeAttr, { timeout: 5000 }).toBe("dark");
  const darkBg = await bg();
  expect(darkBg).not.toBe(lightBg);
  await page.screenshot({ path: join(root,
    "../your_files/raxor-mcp-app-dark-2027-01-01.png") });
  await frame.getByTestId("verify-claim-1").click();
  await expect(frame.getByTestId("rows"))
    .toContainText("human_verified", { timeout: 10000 });
  await page.screenshot({
    path: join(root, "../your_files/raxor-mcp-app-iframe-2027-01-01.png") });
});
