import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI Wave 2+3: CodeMirror DSL editor beside the workflow diagram —
// decompiled prefill with highlighting, server lint diagnostics
// inline, fix recompiles and updates the diagram, editor↔diagram
// selection sync via source spans. Screenshot path overridable
// with RAXOR_DSL_SCREENSHOT (evidence artifact).
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-dsl-"));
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

const DSL = (step: string, handler: string) => `workflow greeting {
  param name: string required;
  seq {
    step validate = handler builtin.validate(required_pointers = ["/params/name"])
      effects [pure];
    step ${step} = handler ${handler}()
      ensures exists(output.greeting)
      effects [pure];
  }
}
`;

test("DSL editor: prefill, lint diagnostic, fix updates diagram, sync",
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

    // Split view: DSL panel prefills from the decompiled draft,
    // syntax-highlighted (StreamLanguage token spans present).
    await dialog.locator('[data-slot="workflow-view-split"]').click();
    const panel = dialog.locator('[data-slot="workflow-dsl-panel"]');
    await expect(panel).toBeVisible();
    const editor = panel.locator('[data-slot="workflow-dsl-editor"]');
    await expect(editor).toContainText("workflow", { timeout: 10_000 });
    await expect(editor).toContainText("transition validate");
    await expect(editor).toContainText("builtin.validate");
    await expect(editor.locator(".cm-line span").first()).toBeVisible();
    await expect(panel.locator('[data-slot="workflow-dsl-status"]'))
      .toContainText("compiles", { timeout: 10_000 });

    // Replace with structured DSL: diagram previews the new step.
    await editor.locator(".cm-content").click();
    await page.keyboard.press("Control+a");
    await page.keyboard.insertText(DSL("greet", "builtin.map"));
    const canvas = dialog.locator('[data-slot="workflow-editor-canvas"]');
    await expect(canvas).toContainText("greet", { timeout: 10_000 });
    await expect(panel.locator('[data-slot="workflow-dsl-status"]'))
      .toContainText("compiles", { timeout: 10_000 });

    // Introduce an unknown handler: inline lint diagnostic from
    // the server check, diagram preview retained.
    await page.keyboard.press("Control+a");
    await page.keyboard.insertText(DSL("greet", "ai.raxor.nip.nope"));
    const diagnostic = panel.locator(
      '[data-slot="workflow-dsl-diagnostic"][data-code="unknown_handler"]'
      + '[data-severity="error"]');
    await expect(diagnostic).toBeVisible({ timeout: 10_000 });
    await expect(diagnostic).toHaveAttribute("data-severity", "error");
    await expect(editor.locator(
      '.rx-dsl-diag[data-diagnostic-code="unknown_handler"]'))
      .toBeVisible();
    await expect(panel.locator('[data-slot="workflow-dsl-status"]'))
      .toContainText("error");

    // Fix it (renaming the step): diagnostic clears and the
    // diagram updates to the recompiled net.
    await editor.locator(".cm-content").click();
    await page.keyboard.press("Control+a");
    await page.keyboard.insertText(DSL("welcome", "builtin.map"));
    await expect(panel.locator('[data-slot="workflow-dsl-status"]'))
      .toContainText("compiles", { timeout: 10_000 });
    await expect(diagnostic).toHaveCount(0);
    await expect(canvas).toContainText("welcome", { timeout: 10_000 });
    await expect(canvas).not.toContainText("greet");

    // Diagram → editor sync: clicking the welcome node highlights
    // its step line in the DSL.
    await canvas.locator(".react-flow__node", { hasText: "welcome" })
      .first().click();
    await expect(editor.locator(".rx-dsl-selected-line"))
      .toContainText("step welcome", { timeout: 10_000 });

    // Editor → diagram sync: clicking the validate step line
    // selects the validate node.
    await editor.locator(".cm-line", { hasText: "step validate" })
      .first().click();
    await expect(canvas.locator(".react-flow__node.selected"))
      .toContainText("validate", { timeout: 10_000 });

    // Wave 3: publish the DSL-edited draft through the DSL
    // endpoint — contracts persist with the revision (notice
    // names the contract count + hash).
    await expect(panel.locator(
      '[data-slot="workflow-dsl-contracts-note"]'))
      .toContainText("contract(s) checked here");
    await dialog.getByRole("button",
      { name: "Publish workflow", exact: true }).click();
    const publishCard = dialog.locator(
      '[data-slot="workflow-overlay"]');
    await expect(publishCard).toBeVisible();
    await publishCard.getByRole("button",
      { name: "Publish", exact: true }).click();
    await expect(dialog).toContainText("contract(s)",
      { timeout: 10_000 });
    await expect(dialog).toContainText("contracts hash");

    const shot = process.env.RAXOR_DSL_SCREENSHOT
      ?? join(root, "e2e/test-results/workflow-dsl.png");
    mkdirSync(dirname(shot), { recursive: true });
    await page.screenshot({ path: shot, fullPage: false });
  });
