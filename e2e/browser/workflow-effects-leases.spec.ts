import { test, expect, type Page } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, mkdirSync, readFileSync, existsSync, writeFileSync,
  utimesSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Effects/leases ledger (ADR §12): a normal live workflow run
// populates the Effects & leases panel — one succeeded effect and
// one released lease per transition — with no ops-API writes.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const FIRST_LINE = "new-header,cols";

let proc: ChildProcess | undefined;
let token = "";
let workspaceRoot = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-ledger-"));
  workspaceRoot = mkdtempSync(join(tmpdir(), "raxor-pw-ledger-ws-"));
  mkdirSync(join(workspaceRoot, "sub"), { recursive: true });
  writeFileSync(join(workspaceRoot, "old.csv"), "old-header\n1\n");
  writeFileSync(join(workspaceRoot, "new.csv"), `${FIRST_LINE}\n2\n`);
  const past = new Date(Date.now() - 60_000);
  utimesSync(join(workspaceRoot, "old.csv"), past, past);
  proc = spawn(serverBin, [], {
    env: {
      ...process.env,
      RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: fakeBin,
      RAXOR_WORKFLOWS: "1",
    },
  });
  for (let i = 0; i < 100; i++) {
    try {
      const health = await fetch(BASE + "/api/v1/health");
      if (health.ok) {
        const body = await health.json();
        expect(body.workflows_enabled).toBe(true);
        break;
      }
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});

test.afterAll(() => proc?.kill());

async function login(page: Page) {
  await page.setViewportSize({ width: 1280, height: 860 });
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
  await expect(page.getByRole("status").first()).toContainText("Connected");
}

async function registerWorkspace(page: Page) {
  await page.getByRole("button", { name: "Workspace", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Workspace", exact: true });
  await expect(dialog).toBeVisible();
  const select = dialog.getByLabel("Workspace", { exact: true });
  const already = await expect(select.locator("option"))
    .toHaveCount(2, { timeout: 2_000 }).then(() => true, () => false);
  if (already) {
    await select.selectOption({ index: 1 });
  } else {
    await dialog.getByLabel("Workspace root path").fill(workspaceRoot);
    await dialog.getByRole("button", { name: "Register workspace" }).click();
  }
  await expect(select).not.toHaveValue("");
  await page.getByRole("button", { name: "Close Workspace" }).click();
  await expect(dialog).toBeHidden();
}


async function openDialog(page: Page, name: string) {
  const dlg = page.getByRole("dialog", { name, exact: true });
  if (await dlg.isVisible().catch(() => false)) return dlg;
  const btn = page.getByRole("button", { name, exact: true });
  if (await btn.isVisible().catch(() => false)) {
    await btn.click();
  } else {
    await page.getByRole("button", { name: "Expand ribbon" }).click();
    await btn.click();
  }
  await expect(dlg).toBeVisible();
  return dlg;
}

test("workflow run populates effects + leases panel",
  async ({ page }) => {
    await login(page);
    await registerWorkspace(page);

    // Empty state explains how records appear.
    let ops = await openDialog(page, "Effects & leases");
    await expect(ops).toContainText("No workflow effects recorded yet");
    await expect(ops).toContainText("No workflow leases recorded yet");
    await page.getByRole("button", { name: "Close Effects & leases" }).click();
    await expect(ops).toBeHidden();

    const input = page.getByPlaceholder(/Send a message/);
    await input.fill("/r[Latest file · first row] show the first row");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(`First line: ${FIRST_LINE}`))
      .toBeVisible({ timeout: 15_000 });

    ops = await openDialog(page, "Effects & leases");
    const effects = ops.locator('[data-slot="effect-row"]');
    await expect(effects).toHaveCount(2, { timeout: 15_000 });
    await expect(ops).toContainText("2 recorded");
    await expect(effects.filter({ hasText: "builtin.latest_file" }))
      .toContainText("succeeded");
    await expect(effects.filter({ hasText: "builtin.latest_file" }))
      .toContainText("local_idempotent");
    await expect(effects.filter({ hasText: "builtin.read_first_line" }))
      .toContainText("succeeded");
    const leases = ops.locator('[data-slot="lease-row"]');
    await expect(leases).toHaveCount(2, { timeout: 15_000 });
    await expect(leases.first()).toContainText("released");
    await expect(leases.first()).toContainText("owner raxor-server:");
    await expect(leases.first()).toContainText("fencing");
    await page.getByRole("button", { name: "Maximise Effects & leases" })
      .click();
    await page.screenshot({
      path: "../../your_files/raxor-effects-leases-2026-12-26.png",
    });
  });
