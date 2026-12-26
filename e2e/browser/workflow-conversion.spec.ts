import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// WORKFLOW-ADR §15.13 conversion, proposal-mode UX: chat prompt
// unit -> palette "Create workflow from this conversation…" ->
// MAIN editor proposal mode (Conversion panel in the right
// inspector, proposal graph in the main canvas as a readonly
// review — no "From conversation" overlay, no second diagram) ->
// revise (rename; unedited prefilled JSON must not self-reject)
// -> explicit publish of an immutable revision -> exit proposal
// mode back to the template draft. Then LI's smallest-file
// prompt unit proposed through the same path. Server runs with
// RAXOR_WORKFLOWS=1.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wfc-"));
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

test("conversion: proposal mode in main editor, revise, publish",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 900 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");

    // LI's smallest-file prompt (fake agent echoes; no tool call),
    // then a real prompt unit with a tool call ("tool" trigger).
    const smallest =
      "find the smallest file in the workspace and show its first row";
    await page.getByPlaceholder("Send a message…").fill(smallest);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(`You said: ${smallest}`))
      .toBeVisible({ timeout: 15_000 });
    await page.getByPlaceholder("Send a message…").fill("hi tool");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake ACP agent"))
      .toBeVisible({ timeout: 15_000 });

    await page.keyboard.press("Control+k");
    await expect(page.getByRole("button", {
      name: "Create workflow from this conversation…", exact: true,
    })).toBeVisible();
    await page.getByRole("button", {
      name: "Create workflow from this conversation…", exact: true,
    }).click();

    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();
    // Proposal mode, not an overlay card with its own diagram.
    await expect(dialog.getByRole("dialog",
      { name: "From conversation" })).toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-overlay"]'))
      .toHaveCount(0);
    const inspector = dialog.locator('[data-slot="workflow-inspector"]');
    const convert = inspector.locator('[data-slot="workflow-convert"]');
    await expect(convert).toBeVisible();
    const canvas = dialog.locator('[data-slot="workflow-editor-canvas"]');
    await expect(canvas).toBeVisible();
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toContainText("Conversion");
    // Editing is disabled while in proposal mode.
    await expect(dialog.getByRole("button", { name: "Add place" }))
      .toBeDisabled();
    await expect(dialog.getByRole("button", { name: "Add transition" }))
      .toBeDisabled();

    await expect(dialog.getByLabel("Conversion scope"))
      .toHaveValue("prompt_unit");
    // Default prompt unit is the first user prompt; pick "hi tool".
    const promptSelect = dialog.getByLabel("Prompt message");
    const hiToolValue = await promptSelect.locator("option")
      .filter({ hasText: "hi tool" }).first().getAttribute("value");
    await promptSelect.selectOption(hiToolValue!);
    await dialog.getByLabel("Converted workflow name").fill("Hi tool flow");
    await dialog.getByRole("button", { name: "Propose workflow" }).click();

    const review = dialog.locator('[data-slot="workflow-proposal-review"]');
    await expect(review).toBeVisible({ timeout: 10_000 });
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("validated");
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("NOT executable");
    await expect(dialog.locator('[data-slot="workflow-proposal-scope"]'))
      .toContainText("prompt_unit scope");
    await expect(dialog.locator('[data-slot="workflow-proposal-scope"]'))
      .toContainText("source hash");
    await expect(dialog.locator('[data-slot="workflow-proposal-params"]'))
      .toContainText("prompt (string, required");
    await expect(
      dialog.locator('[data-slot="workflow-proposal-classifications"]'))
      .toContainText("external_non_idempotent");
    // The proposal graph is in the MAIN canvas (key + handler
    // boxes), bannered readonly; no embedded second diagram.
    await expect(canvas).toContainText("raxor.agent_task");
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toContainText("Proposal — readonly review, not executable");
    await expect(dialog.locator('[data-slot="executable-workflow-viewer"]'))
      .toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-convert-notice"]'))
      .toContainText("Proposal validated");

    // Clicking a proposal transition shows readonly selection info
    // (instruction/args) in the inspector; no delete affordance.
    await canvas.locator(".react-flow__node")
      .filter({ hasText: "raxor.agent_task" }).first().click();
    const selection = dialog.locator(
      '[data-slot="workflow-proposal-selection"]');
    await expect(selection).toContainText("raxor.agent_task");
    await expect(selection.locator(
      '[data-slot="workflow-transition-args"]')).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Delete selected" }))
      .toBeDisabled();

    // Revise with an edited name and UNEDITED prefilled JSON:
    // must re-propose deterministically (no llm_draft self-
    // rejection), with visible feedback beside the button.
    await dialog.getByLabel("Converted workflow name")
      .fill("Hi tool flow revised");
    await dialog.getByRole("button", { name: "Revise proposal" }).click();
    await expect(dialog.locator('[data-slot="workflow-convert-notice"]'))
      .toContainText("Proposal revised", { timeout: 10_000 });
    await expect(dialog.locator('[data-slot="workflow-convert-notice"]'))
      .toContainText("Hi tool flow revised");
    await expect(dialog.locator('[data-slot="workflow-convert-error"]'))
      .toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("validated");
    await expect(canvas).toContainText("raxor.agent_task");

    // Screenshot: proposal mode (main canvas + Conversion panel).
    const shotDir = join(root, "..", "your_files");
    mkdirSync(shotDir, { recursive: true });
    await page.screenshot({
      path: join(shotDir, "raxor-conversion-ux-2026-12-26.png"),
    });

    // Advanced converted JSON: collapsed, prefilled (not empty),
    // CodeMirror themed with the global (dark) theme.
    const advanced = dialog.locator('[data-slot="workflow-llm-draft"]');
    await expect(advanced).toBeVisible();
    await expect(advanced.locator('[data-slot="code-editor"]')).toBeHidden();
    await advanced.getByText("Advanced: converted template JSON").click();
    const editor = advanced.locator('[data-slot="code-editor"] .cm-content');
    await expect(editor).toBeVisible();
    await expect(editor).toContainText('"definition"');
    await expect(editor).toContainText("raxor.workflow-template.v1");
    const bg = await advanced.locator(".cm-editor").evaluate(
      (el) => getComputedStyle(el).backgroundColor);
    expect(bg).not.toBe("rgb(255, 255, 255)");
    await expect(advanced.getByRole("button",
      { name: "Re-validate edited JSON" })).toBeVisible();

    const ack = dialog.getByLabel("Acknowledge review flags");
    if (await ack.isVisible().catch(() => false)) await ack.check();
    await dialog.getByRole("button", { name: "Publish immutable revision" })
      .click();
    await expect(dialog.locator('[data-slot="workflow-proposal-published"]'))
      .toContainText("Published as immutable revision", { timeout: 10_000 });

    // Exit proposal mode returns to the template draft editor.
    await dialog.locator('[data-slot="workflow-exit-proposal"]').click();
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toHaveCount(0);
    await expect(convert).toBeHidden();
    await expect(dialog.getByRole("button", { name: "Add place" }))
      .toBeEnabled();
    await expect(canvas).toContainText("builtin.validate");

    // LI smallest-file scenario through the same proposal path:
    // re-enter conversion, pick that prompt unit, propose.
    await dialog.getByRole("button",
      { name: "Create from conversation" }).click();
    await expect(convert).toBeVisible();
    const smallestValue = await promptSelect.locator("option")
      .filter({ hasText: "smallest" }).first().getAttribute("value");
    await promptSelect.selectOption(smallestValue!);
    await dialog.getByLabel("Converted workflow name")
      .fill("Smallest file flow");
    await dialog.getByRole("button", { name: "Propose workflow" }).click();
    await expect(dialog.locator('[data-slot="workflow-convert-notice"]'))
      .toContainText("Proposal validated", { timeout: 10_000 });
    await expect(dialog.locator('[data-slot="workflow-convert-error"]'))
      .toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toContainText("Proposal — readonly review, not executable");
    // Deterministic smallest-file steps when the compiler knows
    // the pattern, else a generic agent transition — either way
    // the graph is the main canvas, key + handler only.
    await expect(canvas).toContainText(
      /smallest|read_first_line|raxor\.agent_task/);
    await expect(
      dialog.locator('[data-slot="workflow-proposal-classifications"]'))
      .toContainText(/smallest|read_first_line|raxor\.agent_task/);
  });
