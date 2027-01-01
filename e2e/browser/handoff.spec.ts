import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-handoff-e2e-"));
  proc = spawn(join(root, "target/debug/raxor-server"), [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent") } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});
test.afterAll(() => proc?.kill());

test("handoff create, invalid paste rejected, valid paste accepted", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 1000 });
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Agent handoff/ }).click();
  await expect(page.locator('[data-slot="handoff-panel"]'))
    .toBeVisible({ timeout: 10000 });

  await page.getByLabel("Handoff kind").fill("extract_claims");
  await page.getByLabel("Handoff instructions")
    .fill("Extract claims with exact quotes.");
  await page.getByLabel("Handoff transcript").fill(
    "Vanguard cut fees again. Index funds now hold most assets.");
  await page.locator('[data-slot="handoff-create"]').click();
  await expect(page.locator('[data-slot="handoff-detail"]'))
    .toBeVisible({ timeout: 15000 });

  // Invalid quote: fail closed with line-level error.
  await page.getByLabel("Handoff result").fill(JSON.stringify({
    claims: [{ text: "Fees fell", entity: "Vanguard",
      quote: "not in the transcript" }] }));
  await page.getByLabel("Result provenance agent").fill("Muse");
  await page.getByLabel("Result provenance model").fill("Muse Spark");
  await page.locator('[data-slot="handoff-submit-result"]').click();
  await expect(page.locator('[data-slot="handoff-error"]'))
    .toContainText(/quote/i, { timeout: 15000 });

  // Valid exact quote: submitted preview, then accept ingests.
  await page.getByLabel("Handoff result").fill("```json\n" + JSON.stringify({
    claims: [{ text: "Vanguard cut fees", entity: "Vanguard",
      quote: "Vanguard cut fees again" }] }) + "\n```");
  await page.locator('[data-slot="handoff-submit-result"]').click();
  await expect(page.locator('[data-slot="handoff-validation"]'))
    .toContainText(/1 claims/i, { timeout: 15000 });
  await page.locator('[data-slot="handoff-accept"]').click();
  await expect(page.locator('[data-slot="handoff-detail"]'))
    .toContainText(/accepted/i, { timeout: 15000 });
  await page.screenshot({ path: join(root,
    "../your_files/raxor-handoff-2027-01-01.png") });
});
