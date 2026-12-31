import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-panels-"));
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

async function areaStyles(page: any) {
  return page.evaluate(() => {
    const cs = (sel: string) => {
      const el = document.querySelector(sel)!;
      const s = getComputedStyle(el);
      return { bg: s.backgroundColor, border: s.borderBottomColor,
        borderLeft: s.borderLeftColor, borderRight: s.borderRightColor };
    };
    return { header: cs(".topbar"), main: cs(".rx-workspace-main"),
      panel: cs(".rx-dock-panel-right"),
      titlebar: cs(".rx-docked-section .rx-popup-titlebar") };
  });
}

test("panel/header areas differentiated by bg step, soft dividers", async ({ page }) => {
  await page.setViewportSize({ width: 1600, height: 900 });
  await page.goto("/?theme=light");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: /Connect/ }).first().click();
  await expect(page.getByText(/Connected/)).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /MCP App/ }).click();
  await expect(page.locator(".rx-dock-panel-right")).toBeVisible();
  const light = await areaStyles(page);
  // Chat main is plain bg; header + docked panel step off it.
  expect(light.main.bg).toBe("rgb(255, 255, 255)");
  expect(light.panel.bg).not.toBe(light.main.bg);
  expect(light.header.bg).not.toBe(light.main.bg);
  expect(light.titlebar.bg).toBe(light.panel.bg);
  // Hairline dividers: #edeef2, softer than control border #e4e6ec.
  expect(light.header.border).toBe("rgb(237, 238, 242)");
  expect(light.panel.borderLeft).toBe("rgb(237, 238, 242)");
  await page.screenshot({ path: join(root,
    "../your_files/raxor-panels-soft-light-2027-01-01.png") });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: /Toggle theme/ }).click();
  await expect.poll(async () => (await areaStyles(page)).main.bg)
    .toBe("rgb(18, 20, 25)");
  const dark = await areaStyles(page);
  expect(dark.panel.bg).not.toBe(dark.main.bg);
  expect(dark.header.bg).not.toBe(dark.main.bg);
  expect(dark.header.border).toBe("rgb(33, 37, 45)");
  expect(dark.panel.borderLeft).toBe("rgb(33, 37, 45)");
  await page.screenshot({ path: join(root,
    "../your_files/raxor-panels-soft-dark-2027-01-01.png") });
});
