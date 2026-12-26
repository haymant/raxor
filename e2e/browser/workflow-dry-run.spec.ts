import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Wave B dry-run sandbox, user path: convert a prompt unit ->
// Dry run beside Publish (before publishing) -> sandbox result
// panel names mocked/recorded effects + approval needed, proposal
// still NOT executable -> publish -> exit proposal mode -> toolbar
// Dry run beside Run -> inspector Run details dry-run panel.
// Server runs with RAXOR_WORKFLOWS=1.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wfdry-"));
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

test("dry run: proposal sandbox before publish, toolbar dry run after",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");

    await page.getByPlaceholder("Send a message…").fill("hi tool");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake ACP agent"))
      .toBeVisible({ timeout: 15_000 });

    await page.keyboard.press("Control+k");
    await page.getByRole("button", {
      name: "Create workflow from this conversation…", exact: true,
    }).click();
    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Converted workflow name").fill("Hi tool dry");
    await dialog.getByRole("button", { name: "Propose workflow" }).click();
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("validated", { timeout: 10_000 });
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("NOT executable");

    // Dry run beside Publish, before any publish: agent effect is
    // mocked/recorded, never executed; panel + chat mapping show it.
    const proposalDry = dialog.locator(
      '[data-slot="workflow-proposal-dry-run"]');
    await expect(proposalDry).toBeVisible();
    await expect(dialog.getByLabel("Dry run agent task policy"))
      .toHaveValue("mock");
    await proposalDry.click();
    const panel = dialog.locator(
      '[data-slot="workflow-dry-run-panel"]').first();
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await expect(panel.locator('[data-slot="workflow-dry-run-summary"]'))
      .toContainText("Dry run completed", { timeout: 15_000 });
    await expect(panel).toContainText("mocked/recorded");
    await expect(panel).toContainText("approval needed");
    await expect(panel).toContainText("original workspace untouched");
    await expect(panel).toContainText("pinned input");
    await expect(panel.locator(
      '[data-slot="workflow-dry-run-transitions"]'))
      .toContainText("raxor.agent_task");
    await expect(panel.locator('[data-slot="workflow-dry-run-diff"]'))
      .toContainText("Workspace diff (sandbox only): +0 ~0 -0");
    // Dry-running did not publish or make the proposal executable.
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("NOT executable");

    const shotDir = join(root, "..", "your_files");
    mkdirSync(shotDir, { recursive: true });
    await page.screenshot({
      path: join(shotDir, "raxor-dry-run-ux-2026-12-26.png"),
    });

    // Publish, exit proposal mode, toolbar Dry run beside Run.
    const ack = dialog.getByLabel("Acknowledge review flags");
    if (await ack.isVisible().catch(() => false)) await ack.check();
    await dialog.getByRole("button", { name: "Publish immutable revision" })
      .click();
    await expect(dialog.locator('[data-slot="workflow-proposal-published"]'))
      .toContainText("Published as immutable revision", { timeout: 10_000 });
    await dialog.locator('[data-slot="workflow-exit-proposal"]').click();
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toHaveCount(0);

    const select = dialog.getByLabel("Workflow template");
    const dryValue = await select.locator("option")
      .filter({ hasText: "Hi tool dry" }).first().getAttribute("value");
    expect(dryValue).toBeTruthy();
    await select.selectOption(dryValue!);
    const toolbarDry = dialog.locator('[data-slot="workflow-dry-run"]');
    await expect(toolbarDry).toBeVisible();
    await expect(toolbarDry).toBeEnabled();
    await toolbarDry.click();
    const details = dialog.locator('[data-slot="workflow-run-details"]');
    await expect(details).toBeVisible({ timeout: 15_000 });
    await expect(details.locator('[data-slot="workflow-run-status"]'))
      .toContainText("Dry run completed", { timeout: 15_000 });
    await expect(details.locator('[data-slot="workflow-dry-run-panel"]'))
      .toContainText("approval needed");
    await expect(details.locator('[data-slot="workflow-dry-run-panel"]'))
      .toContainText("original workspace untouched");
  });
