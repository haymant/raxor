import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R2: static Petri analysis in the workflow inspector —
// findings with node highlighting, publish gate blocks errors.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wf-"));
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


const DEADLOCK = {
  schema_version: "raxor.workflow-template.v1",
  params: [],
  places: [
    { key: "start", is_start: true },
    { key: "a" }, { key: "b" },
    { key: "done", is_end: true },
  ],
  transitions: [
    { key: "make_a", handler_key: "builtin.map" },
    { key: "make_b", handler_key: "builtin.map" },
    { key: "join", handler_key: "builtin.join" },
  ],
  arcs: [
    { from: "start", to: "make_a" },
    { from: "make_a", to: "a" },
    { from: "a", to: "make_b" },
    { from: "make_b", to: "b" },
    { from: "a", to: "join" },
    { from: "b", to: "join" },
    { from: "join", to: "done" },
  ],
};

test("static analysis: findings highlight nodes, publish blocked",
  async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.getByRole("button",
      { name: "Create workflow…", exact: true }).click();
    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();

    // Sample draft analyzes clean in the inspector.
    const section = dialog.locator(
      '[data-slot="workflow-analysis-section"]');
    await expect(section).toBeVisible();
    await expect(section.locator(
      '[data-slot="workflow-analysis-summary"]'))
      .toContainText("publishable", { timeout: 10_000 });

    // Load a statically deadlocked net into the editor.
    await dialog.getByRole("button",
      { name: "Import workflow JSON" }).click();
    await dialog.getByLabel("Template name").fill("Deadlock demo");
    await dialog.getByLabel("Template JSON").click();
    await page.keyboard.press("Control+a");
    await page.keyboard.insertText(JSON.stringify(DEADLOCK, null, 2));
    await dialog.getByRole("button",
      { name: "Load into editor" }).click();

    // Findings appear; deadlock is an error naming stranded place b.
    const finding = section.locator(
      '[data-slot="workflow-analysis-finding"][data-code="deadlock"]');
    await expect(finding).toBeVisible({ timeout: 10_000 });
    await expect(finding).toHaveAttribute("data-severity", "error");
    await expect(section.locator(
      '[data-slot="workflow-analysis-summary"]'))
      .toContainText("publish blocked");

    // Clicking the finding highlights its nodes on the diagram.
    await finding.click();
    await expect(dialog.locator(".rx-wf-node-highlighted").first())
      .toBeVisible();

    // Publish gate: server rejects with the analysis findings.
    await dialog.getByRole("button",
      { name: "Publish workflow" }).click();
    await dialog.getByRole("button",
      { name: "Publish", exact: true }).click();
    await expect(dialog.getByText(/Publish blocked by static analysis/))
      .toBeVisible({ timeout: 10_000 });
  });
