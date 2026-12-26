import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// WORKFLOW-ADR Slice 1: palette launch -> JSON import + publish ->
// parameter form -> deterministic run -> readonly executable viewer.
// Server runs with RAXOR_WORKFLOWS=1 on the same port the Vite
// fixture targets (chat.spec.ts runs flag-off and asserts the
// palette entries are hidden there).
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

test("workflow slice1: create from JSON, publish, run deterministically", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Connected");

  // Separate palette launch (§9.2): Run workflow… / Create workflow…
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("button", { name: "Run workflow…", exact: true }))
    .toBeVisible();
  await expect(page.getByRole("button", { name: "Create workflow…", exact: true }))
    .toBeVisible();
  // Distinct icons: Workflow = lucide workflow, Run workflow = file-play
  // (header dialog buttons + palette entries must not share an icon).
  await expect(page.locator('[data-action-id="run-workflow"] svg.lucide-file-play'))
    .toBeVisible();
  await expect(page.locator('[data-action-id="dlg-workflow"] svg.lucide-workflow'))
    .toBeVisible();
  await expect(page.locator('[data-action-id="create-workflow"] svg.lucide-file-plus'))
    .toBeVisible();
  await expect(page.getByRole("button", { name: "Workflow", exact: true })
    .locator("svg.lucide-workflow")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Run workflow", exact: true })
    .locator("svg.lucide-file-play")).toHaveCount(1);
  await page.getByRole("button", { name: "Create workflow…", exact: true }).click();

  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  // Diagram-centric editor: import is a tiny toolbar icon opening an overlay.
  await expect(dialog.locator('[data-slot="workflow-editor"]')).toBeVisible();
  await expect(dialog.locator('[data-slot="workflow-inspector"]')).toBeVisible();
  await dialog.getByRole("button", { name: "Import workflow JSON" }).click();
  await dialog.getByLabel("Template name").fill("Greeting demo");
  // Template JSON is prefilled with the sample deterministic net.
  await expect(dialog.getByLabel("Template JSON"))
    .toContainText("raxor.workflow-template.v1");
  await dialog.getByRole("button", { name: "Import and publish" }).click();
  await expect(dialog.getByRole("status").filter({ hasText: "Published" }))
    .toBeVisible({ timeout: 10_000 });

  // Parameter form generated from the pinned revision schema.
  await expect(dialog.getByLabel("Workflow template")).toContainText("Greeting demo");
  // Run beside dropdown: required param -> params form only.
  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await dialog.getByLabel("Parameter name").fill("li");
  // Transition boxes show key + handler key only (no script/args).
  await expect(dialog.locator('[data-slot="workflow-editor-canvas"]'))
    .toContainText("builtin.validate");
  await dialog.getByRole("button", { name: "Start run" }).click();

  // Chat is the run presentation: steps + output in history,
  // dialog closed so the output is findable.
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText("Run workflow: Greeting demo"))
    .toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="tool-timeline-step"]')
    .filter({ hasText: "validate" }).first())
    .toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/"greeting": "li"/).last())
    .toBeVisible({ timeout: 15_000 });
  // Diagram + inspector remain the secondary view.
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  await expect(dialog).toBeVisible();
  await dialog.getByText("Run details", { exact: true }).click();
  await expect(dialog.locator('[data-slot="workflow-run-status"]'))
    .toContainText("completed", { timeout: 15_000 });
  await expect(dialog.locator('[data-slot="workflow-run-events"]'))
    .toContainText("WorkflowRunCompleted", { timeout: 10_000 });
  await expect(dialog.getByLabel("Executable workflow diagram")).toBeVisible();
});

test("workflow run UX: one-click defaults, human failure in chat", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 1500 });
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  // Seeded template: all params have defaults, no workspace bound
  // in this conversation -> one click runs, failure is human.
  await dialog.getByLabel("Workflow template")
    .selectOption("latest-file-first-row");
  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText(/Workflow failed at step/))
    .toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/no workspace\/worktree bound/).last())
    .toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/transition_failed/)).toHaveCount(0);
  // Diagram remains available as the secondary view.
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("Executable workflow diagram")).toBeVisible();
  await dialog.getByLabel("Workflow template")
    .selectOption("latest-file-first-row");
  // Drag dialog to lower half so chat steps + diagram both show.
  const box = await dialog.boundingBox();
  if (box) {
    await page.mouse.move(box.x + box.width / 2, box.y + 18);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2, box.y + 360,
      { steps: 16 });
    await page.mouse.up();
  }
  await page.screenshot({
    path: "../../your_files/raxor-workflow-chat-run-2026-12-26.png",
  });
});
