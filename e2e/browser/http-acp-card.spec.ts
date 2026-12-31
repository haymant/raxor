import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = ""; let lake = "";
test.beforeAll(async () => {
  lake = mkdtempSync(join(tmpdir(), "raxor-pw-"));
  proc = spawn(join(root, "target/debug/raxor-server"), [], { env: { ...process.env,
    RAXOR_LAKE_DIR: lake, RAXOR_BIND: "127.0.0.1:18788",
    RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent") } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});
test.afterAll(() => proc?.kill());
test("http acp form visible + hidden panel auto-reveals", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  await page.addInitScript(() => {
    localStorage.setItem("raxor-layout-mode", "chat");
    localStorage.setItem("raxor-bottom-open", "0");
  });
  await page.goto("/");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  // open Agent card via cards menu while panels hidden
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Agent/ }).first().click();
  await expect(page.locator('[data-slot="http-acp-agent-form"]')).toBeVisible({ timeout: 10000 });
  await page.getByLabel("HTTP ACP agent name").fill("CopilotRemote");
  await page.getByLabel("HTTP ACP agent URL").fill("http://127.0.0.1:18788/acp/v1/fake");
  await page.getByRole("button", { name: "Add HTTP ACP agent" }).click();
  await expect(page.locator('[data-slot="profile-pill"] option[value="agent:copilotremote"]'))
    .toHaveCount(1, { timeout: 10000 });
  await page.screenshot({ path: "/home/hatch/workspace/your_files/raxor-http-acp-form-2026-12-31.png" });
});
