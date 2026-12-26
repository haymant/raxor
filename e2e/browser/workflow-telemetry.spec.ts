import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Waves R3-R6: workflows on by default (no RAXOR_WORKFLOWS env),
// resource-declaring template admitted, telemetry panel shows
// usage/timing/resources/admission, export button present, and a
// screenshot of the workflow viewer run is captured.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const screenshotPath = process.env.RAXOR_WORKFLOW_SCREENSHOT
  ?? join(root, "../your_files/raxor-workflow-2026-12-25.png");

const TEMPLATE = {
  schema_version: "raxor.workflow-template.v1",
  params: [{ name: "name", type: "string", required: true }],
  places: [
    { key: "start", is_start: true },
    { key: "checked" },
    { key: "done", is_end: true },
  ],
  transitions: [
    {
      key: "validate",
      handler_key: "builtin.validate",
      args: { required_pointers: ["/params/name"] },
    },
    {
      key: "map",
      handler_key: "builtin.map",
      resources: { memory_request_bytes: 10_000_000, cpu_class: "standard" },
      output_mappings: [
        { to: "/greeting", from: "/params/name" },
        { to: "/kind", literal: "telemetry-demo" },
      ],
    },
  ],
  resource_policy: { hard_memory_limit_bytes: 500_000_000 },
  arcs: [
    { from: "start", to: "validate" },
    { from: "validate", to: "checked" },
    { from: "checked", to: "map" },
    { from: "map", to: "done" },
  ],
};

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wf-telemetry-"));
  const env = { ...process.env };
  delete env.RAXOR_WORKFLOWS; // Wave R6: on by default
  proc = spawn(serverBin, [], {
    env: {
      ...env,
      RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: fakeBin,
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

test("workflow telemetry: default-on, admission + usage/timing/resources panel", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1150 });
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Create workflow…", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  // Diagram-centric editor: import is a tiny toolbar icon opening an overlay.
  await expect(dialog.locator('[data-slot="workflow-editor"]')).toBeVisible();
  await expect(dialog.locator('[data-slot="workflow-inspector"]')).toBeVisible();
  await dialog.getByRole("button", { name: "Import workflow JSON" }).click();
  await dialog.getByLabel("Template name").fill("Telemetry demo");
  await dialog.getByLabel("Template JSON").click();
  await page.keyboard.press("Control+a");
  await page.keyboard.insertText(JSON.stringify(TEMPLATE, null, 2));
  await dialog.getByRole("button", { name: "Import and publish" }).click();
  await expect(dialog.getByRole("status").filter({ hasText: "Published" }))
    .toBeVisible({ timeout: 10_000 });

  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await dialog.getByLabel("Parameter name").fill("li");
  await dialog.getByRole("button", { name: "Start run" }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText("Run workflow: Telemetry demo"))
    .toBeVisible({ timeout: 15_000 });
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  await expect(dialog).toBeVisible();
  await dialog.getByText("Run details", { exact: true }).click();
  await expect(dialog.locator('[data-slot="workflow-run-status"]'))
    .toContainText("completed", { timeout: 15_000 });

  const telemetry = dialog.locator('[data-slot="workflow-telemetry"]');
  await expect(telemetry).toBeVisible();
  await expect(telemetry.locator('[data-slot="workflow-usage"]'))
    .toContainText("Usage:");
  await expect(telemetry.locator('[data-slot="workflow-timing"]'))
    .toContainText("critical path");
  await expect(telemetry.locator('[data-slot="workflow-resources"]'))
    .toContainText("GPU/VRAM unknown");
  await expect(telemetry.locator('[data-slot="workflow-admission"]'))
    .toContainText("admit");
  await expect(dialog.getByRole("button", { name: "Export run JSON" }))
    .toBeVisible();
  await expect(dialog.getByLabel("Executable workflow diagram")).toBeVisible();

  await telemetry.scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  mkdirSync(dirname(screenshotPath), { recursive: true });
  await page.screenshot({ path: screenshotPath, fullPage: true });
});
