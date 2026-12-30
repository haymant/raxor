import { test, expect, type Page } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, mkdirSync, readFileSync, existsSync, writeFileSync,
  utimesSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Quick convert + workflow profile: fake conversation prompt
// "find last file in the workspace and show first row of it" with a
// registered workspace (latest file known) -> header Convert to
// workflow (one click, latest prompt) -> review -> Publish -> Run
// now (prefilled params, workspace bound) -> first line shown.
// Then the seeded workflow profile: select -> composer hint ->
// send prompt -> workflow result streamed via AG-UI.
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
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-quick-"));
  // Workspace with a known latest file: new.csv (newer) wins over
  // old.csv; mtimes pinned so the outcome is deterministic.
  workspaceRoot = mkdtempSync(join(tmpdir(), "raxor-pw-quick-ws-"));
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
  // Second test reuses the server: the workspace is already
  // registered, so select it instead of registering the same root.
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

test("quick convert: latest prompt -> publish -> run now -> first line",
  async ({ page }) => {
    await login(page);
    await registerWorkspace(page);

    const prompt = "find last file in the workspace and show first row of it";
    await page.getByPlaceholder(/Send a message/).fill(prompt);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(`You said: ${prompt}`))
      .toBeVisible({ timeout: 15_000 });

    // Palette entry exists too (WandSparkles, distinct from the
    // Workflow/FilePlay icons).
    await page.keyboard.press("Control+k");
    const paletteEntry = page.locator(
      '.rx-palette [data-action-id="quick-convert-workflow"]');
    await expect(paletteEntry).toBeVisible();
    await expect(paletteEntry.locator("svg.lucide-wand-sparkles"))
      .toHaveCount(1);
    await page.keyboard.press("Escape");

    // One click from the header icon: auto-proposes from the
    // latest prompt, no scope picking.
    const headerBtn = page.locator(".topbar")
      .getByRole("button", { name: "Convert to workflow", exact: true });
    await expect(headerBtn.locator("svg.lucide-wand-sparkles"))
      .toHaveCount(1);
    await headerBtn.click();

    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog.locator('[data-slot="workflow-quick-convert"]'))
      .toContainText(prompt);
    // Manual scope picker is hidden in quick mode.
    await expect(dialog.getByLabel("Conversion scope")).toHaveCount(0);
    await expect(dialog.getByRole("button",
      { name: "Choose scope manually…" })).toBeVisible();

    const review = dialog.locator('[data-slot="workflow-proposal-review"]');
    await expect(review).toBeVisible({ timeout: 10_000 });
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("validated");
    // Proposal mode: graph in the MAIN canvas, Conversion panel in
    // the inspector, no overlay card / second diagram.
    await expect(dialog.getByRole("dialog",
      { name: "From conversation" })).toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-overlay"]'))
      .toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-proposal-banner"]'))
      .toContainText("Proposal — readonly review, not executable");
    await expect(dialog.locator('[data-slot="workflow-editor-canvas"]'))
      .toContainText("builtin.latest_file");
    await expect(dialog.locator('[data-slot="workflow-editor-canvas"]'))
      .toContainText("builtin.read_first_line");
    await expect(dialog.locator('[data-slot="executable-workflow-viewer"]'))
      .toHaveCount(0);
    await expect(dialog.locator('[data-slot="workflow-proposal-params"]'))
      .toContainText("directory");
    await expect(dialog.locator('[data-slot="workflow-proposal-params"]'))
      .toContainText("recursive");
    await expect(
      dialog.locator('[data-slot="workflow-proposal-classifications"]'))
      .toContainText("builtin.latest_file");
    await expect(
      dialog.locator('[data-slot="workflow-proposal-classifications"]'))
      .toContainText("builtin.read_first_line");
    // Read-only pattern: no review flags, so no ack checkbox.
    await expect(dialog.getByLabel("Acknowledge review flags"))
      .toHaveCount(0);

    await dialog.getByRole("button", { name: "Publish", exact: true })
      .click();
    const runNow = dialog.locator('[data-slot="workflow-run-now"]');
    await expect(runNow).toBeVisible({ timeout: 10_000 });
    // Params form prefilled from inferred defaults.
    await expect(dialog.getByLabel("Run parameter prompt"))
      .toHaveValue(prompt);
    await expect(dialog.getByLabel("Run parameter directory"))
      .toHaveValue(".");
    await expect(dialog.getByLabel("Run parameter recursive"))
      .toHaveValue("false");

    await dialog.getByRole("button", { name: "Run now", exact: true })
      .click();
    // Output lands in the chat history, dialog closed.
    await expect(dialog).toBeHidden({ timeout: 10_000 });
    await expect(page.getByText("Latest file: new.csv"))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(`First line: ${FIRST_LINE}`))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-slot="tool-timeline-step"]')
      .filter({ hasText: "Latest file" }).first())
      .toBeVisible({ timeout: 15_000 });
    await page.screenshot({
      path: "../../your_files/raxor-quick-convert-2026-12-25.png",
    });
  });

test("workflow profile: select seeded, send prompt, result; editor roundtrip",
  async ({ page }) => {
    await login(page);
    await registerWorkspace(page);

    // Connection dialog: workflow profile sits alongside
    // Copilot/OpenCode, labelled as a workflow template.
    await page.getByRole("button", { name: "ACP service", exact: true })
      .click();
    const conn = page.getByRole("dialog",
      { name: "ACP service", exact: true });
    await expect(conn).toBeVisible();
    await expect(conn.getByLabel("Profile"))
      .toContainText("workflow (latest-file-first-row)");
    await expect(conn.getByRole("button",
      { name: "Add Copilot profile" })).toBeVisible();
    await expect(conn.getByRole("button",
      { name: "Add OpenCode profile" })).toBeVisible();
    const addWorkflow = conn.getByRole("button",
      { name: "Add workflow profile" });
    await expect(addWorkflow.locator("svg.lucide-file-play"))
      .toHaveCount(1);
    await addWorkflow.click();
    await expect(conn.getByLabel("Profile"))
      .toHaveValue("workflow-latest-file");
    await page.getByRole("button", { name: "Close ACP service" }).click();
    await expect(conn).toBeHidden();

    // Profile explanation is the brain-icon tooltip by the session
    // name; composer keeps only the params form + Workflow pill.
    await expect(page.locator('[data-slot="profile-note"]'))
      .toHaveAttribute("aria-label", /latest-file-first-row/);
    const hint = page.locator('[data-slot="workflow-profile-composer"]');
    await expect(hint).toBeVisible();
    await expect(page.locator('[data-slot="workflow-pill"]'))
      .toBeVisible();
    await expect(page.getByLabel("Model", { exact: true })).toHaveCount(0);
    await expect(page.getByPlaceholder("Send a prompt to run the workflow…"))
      .toBeVisible();
    // Seeded defaults: params form present but collapsed; expanding
    // shows the prefilled defaults and stays open while editing.
    await expect(page.getByLabel("Workflow parameter directory"))
      .toBeHidden();
    await hint.getByText("Workflow parameters").click();
    await expect(page.getByLabel("Workflow parameter directory"))
      .toHaveValue(".");
    await expect(page.getByLabel("Workflow parameter recursive"))
      .toHaveValue("false");

    await page.getByPlaceholder("Send a prompt to run the workflow…")
      .fill("show first row of the latest file");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(`First line: ${FIRST_LINE}`))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("Latest file: new.csv")).toBeVisible();

    // Profile editor: executor fields round-trip on save.
    await page.getByRole("button", { name: "Agent", exact: true }).click();
    const agentDlg = page.getByRole("dialog",
      { name: "Agent", exact: true });
    await expect(agentDlg).toBeVisible();
    await expect(agentDlg.getByLabel("Profile executor kind"))
      .toHaveValue("workflow");
    await expect(agentDlg.getByLabel("Profile workflow template"))
      .toHaveValue("latest-file-first-row");
    await expect(agentDlg.getByLabel("Profile workflow revision policy"))
      .toHaveValue("latest");
    await expect(agentDlg.getByLabel("Profile agent")).toHaveCount(0);
    await agentDlg.getByRole("button",
      { name: "Save profile (new revision)" }).click();
    await expect(agentDlg.getByText(/Profile saved as revision/))
      .toBeVisible({ timeout: 10_000 });
    await expect(agentDlg.getByLabel("Profile executor kind"))
      .toHaveValue("workflow");
  });
