import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-max-card-"));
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

async function openCard(page: any, name: RegExp) {
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name }).click();
}

test("maximised cards: header tab, dropdown switch, tear-off popup", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  // No maximised card -> no header tab.
  await expect(page.locator('[data-slot="max-card-tab"]')).toHaveCount(0);

  await openCard(page, /Editor/);
  const editor = page.getByRole("dialog", { name: "Editor", exact: true });
  await expect(editor).toBeVisible();
  // Dock/popup menu gains Max.
  await editor.getByRole("button", { name: "Change placement for Editor" }).click();
  await page.getByRole("menuitemradio", { name: "Max Editor" }).click();
  await expect(editor).toHaveAttribute("data-maximised", "true");
  await expect(editor).toHaveAttribute("data-placement", "max");
  // Full-screen app: no card title bar, no border, workspace hidden.
  await expect(editor.locator(".rx-popup-titlebar")).toHaveCount(0);
  const border = await editor.evaluate(
    (el: HTMLElement) => getComputedStyle(el).borderTopWidth);
  expect(border).toBe("0px");
  await expect(page.locator(".rx-workspace")).toBeHidden();
  // Header tab shows title, left of connection status.
  const tab = page.locator('[data-slot="max-card-tab"]');
  await expect(tab).toContainText("Editor");
  const tabBox = (await tab.boundingBox())!;
  const statusBox = (await page.locator(".status-text").boundingBox())!;
  expect(tabBox.x + tabBox.width).toBeLessThanOrEqual(statusBox.x + 1);
  await page.screenshot({ path: join(root,
    "../your_files/raxor-max-card-2027-01-01.png") });

  // Second card opened while maximised becomes maximised too.
  await openCard(page, /Prompt library/);
  const prompts = page.getByRole("dialog",
    { name: "Prompt library", exact: true });
  await expect(prompts).toHaveAttribute("data-maximised", "true");
  await expect(tab).toContainText("Prompt library");
  await expect(editor).toBeHidden();
  await expect(prompts).toBeVisible();

  // Dropdown lists maximised cards; selecting switches.
  await page.locator('[data-slot="max-cards-dropdown"]').click();
  await page.getByRole("menuitemradio", { name: /Editor/ }).click();
  await expect(tab).toContainText("Editor");
  await expect(editor).toBeVisible();
  await expect(prompts).toBeHidden();

  // Drag tab out (tear-off) -> popup with title bar back; the
  // other maximised card takes over the tab.
  const box = (await tab.boundingBox())!;
  await page.mouse.move(box.x + 40, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + 240, box.y + 260, { steps: 12 });
  await page.mouse.up();
  await expect(editor).toHaveAttribute("data-placement", "popup");
  await expect(editor.locator(".rx-popup-titlebar")).toBeVisible();
  await expect(tab).toContainText("Prompt library");

  // Accessible alternative: dropdown Popup action.
  await page.locator('[data-slot="max-cards-dropdown"]').click();
  await page.getByRole("menuitem", { name: "Pop up Prompt library" }).click();
  await expect(prompts).toHaveAttribute("data-placement", "popup");
  await expect(page.locator('[data-slot="max-card-tab"]')).toHaveCount(0);
  await expect(page.locator(".rx-workspace")).toBeVisible();

  // Restore returns to remembered dock placement.
  await editor.getByRole("button", { name: "Maximise Editor" }).click();
  await expect(editor).toHaveAttribute("data-maximised", "true");
  await page.getByRole("button", { name: "Restore Editor" }).click();
  await expect(editor).not.toHaveAttribute("data-maximised", "true");
  await expect(page.locator('[data-slot="max-card-tab"]')).toHaveCount(0);
});
