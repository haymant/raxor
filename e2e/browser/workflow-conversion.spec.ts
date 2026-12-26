import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// WORKFLOW-ADR §15.13 conversion: chat prompt unit -> palette
// "Create workflow from this conversation…" -> explicit scope ->
// non-executable proposal with classifications -> explicit publish
// of an immutable revision. Server runs with RAXOR_WORKFLOWS=1.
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

test("conversion: prompt unit proposal, review, publish", async ({ page }) => {
  await page.goto("/?theme=dark");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Connected");

  // One real prompt unit with a tool call, persisted by the server.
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

  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("Conversion scope"))
    .toHaveValue("prompt_unit");
  await expect(dialog.getByLabel("Prompt message")).toContainText("hi tool");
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
  await expect(dialog.locator('[data-slot="workflow-proposal-classifications"]'))
    .toContainText("external_non_idempotent");
  await expect(dialog.locator('[data-slot="executable-workflow-viewer"]'))
    .toContainText("not executable");

  // Advanced converted JSON: collapsed, prefilled (not empty),
  // CodeMirror themed with the global (dark) theme.
  const advanced = dialog.locator('[data-slot="workflow-llm-draft"]');
  await expect(advanced).toBeVisible();
  await expect(advanced.locator('[data-slot="code-editor"]')).toBeHidden();
  await advanced.getByText("Advanced: converted template JSON").click();
  const editor = advanced.locator('[data-slot="code-editor"] .cm-content');
  await expect(editor).toBeVisible();
  await expect(editor).toContainText('"definition"');
  await expect(editor).toContainText('raxor.workflow-template.v1');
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
});
