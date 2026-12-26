import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// WORKFLOW-ADR Pilot (§15.8-12): validate -> transform -> ACP agent
// task (fake agent, tool + artifact) -> copy artifact -> complete,
// plus an approval gate decided from the workflow viewer. Server
// runs with RAXOR_WORKFLOWS=1 like workflow-slice1.spec.ts.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wfp-"));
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

async function connect(page: any) {
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Connected");
}

async function importTemplate(page: any, name: string, definition: any) {
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Create workflow…", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  // Diagram-centric editor: import is a tiny toolbar icon opening an overlay.
  await expect(dialog.locator('[data-slot="workflow-editor"]')).toBeVisible();
  await expect(dialog.locator('[data-slot="workflow-inspector"]')).toBeVisible();
  await dialog.getByRole("button", { name: "Import workflow JSON" }).click();
  await dialog.getByLabel("Template name").fill(name);
  await dialog.getByLabel("Template JSON").click();
  await page.keyboard.press("Control+a");
  await page.keyboard.insertText(JSON.stringify(definition, null, 2));
  await dialog.getByRole("button", { name: "Import and publish" }).click();
  await expect(dialog.getByRole("status").filter({ hasText: "Published" }))
    .toBeVisible({ timeout: 10_000 });
  return dialog;
}

async function reopenRunDetails(page: any) {
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  await dialog.getByText("Run details", { exact: true }).click();
  return dialog;
}

test("pilot: agent task with artifact completes in viewer", async ({ page }) => {
  await connect(page);
  const dialog = await importTemplate(page, "Pilot agent demo", {
    schema_version: "raxor.workflow-template.v1",
    params: [{ name: "name", type: "string", required: true }],
    places: [
      { key: "start", is_start: true },
      { key: "checked" },
      { key: "transformed" },
      { key: "agent_done" },
      { key: "done", is_end: true },
    ],
    transitions: [
      {
        key: "validate", handler_key: "builtin.validate",
        args: { required_pointers: ["/params/name"] },
      },
      {
        key: "transform", handler_key: "builtin.map",
        args: { set: { stage: "transformed" } },
      },
      {
        key: "agent", handler_key: "raxor.agent_task",
        args: {
          profile_id: "default",
          instruction: "use tool and write artifact",
          context_policy: {
            include_params: ["name"],
            include_tokens: ["transformed"],
            max_bytes: 8192,
            history: { mode: "none" },
          },
        },
      },
      { key: "copy", handler_key: "builtin.copy_artifact" },
    ],
    arcs: [
      { from: "start", to: "validate" },
      { from: "validate", to: "checked" },
      { from: "checked", to: "transform" },
      { from: "transform", to: "transformed" },
      { from: "transformed", to: "agent" },
      { from: "agent", to: "agent_done" },
      { from: "agent_done", to: "copy" },
      { from: "copy", to: "done" },
    ],
  });
  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await dialog.getByLabel("Parameter name").fill("li");
  await dialog.getByRole("button", { name: "Start run" }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText("Run workflow: Pilot agent demo"))
    .toBeVisible({ timeout: 20_000 });
  const dialog2 = await reopenRunDetails(page);
  await expect(dialog2.locator('[data-slot="workflow-run-status"]'))
    .toContainText("completed", { timeout: 20_000 });
  const panel = dialog2.locator('[data-slot="workflow-agent-tasks"]');
  await expect(panel).toContainText("Agent task");
  await expect(panel).toContainText("profile default rev 1");
  await expect(panel).toContainText("Artifacts:");
  await expect(panel).toContainText("Cancellation: none");
  await expect(dialog2.locator('[data-slot="workflow-run-events"]'))
    .toContainText("AgentTaskStarted", { timeout: 10_000 });
});

test("pilot: approval gate decided from viewer resumes attempt", async ({ page }) => {
  await connect(page);
  const dialog = await importTemplate(page, "Pilot approval demo", {
    schema_version: "raxor.workflow-template.v1",
    places: [
      { key: "start", is_start: true },
      { key: "done", is_end: true },
    ],
    transitions: [
      {
        key: "agent", handler_key: "raxor.agent_task",
        args: { instruction: "permission please" },
      },
    ],
    arcs: [
      { from: "start", to: "agent" },
      { from: "agent", to: "done" },
    ],
  });
  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText(/waiting for your approval/))
    .toBeVisible({ timeout: 20_000 });
  const dialog2 = await reopenRunDetails(page);
  const gate = dialog2.locator('[data-slot="workflow-gate"]');
  await expect(gate).toContainText("Approval required", { timeout: 20_000 });
  await expect(dialog2.locator('[data-slot="workflow-run-status"]'))
    .toContainText("waiting_gate");
  await gate.getByRole("button", { name: "Approve" }).click();
  await expect(dialog2.locator('[data-slot="workflow-run-status"]'))
    .toContainText("completed", { timeout: 20_000 });
});

test("r2: subagent dispatch children with task/transition anchors", async ({ page }) => {
  await connect(page);
  const dialog = await importTemplate(page, "R2 dispatch demo", {
    schema_version: "raxor.workflow-template.v1",
    places: [
      { key: "start", is_start: true },
      { key: "done", is_end: true },
    ],
    transitions: [
      {
        key: "fanout", handler_key: "raxor.subagent_dispatch",
        args: {
          join_policy: "collect_all",
          max_concurrent: 2,
          children: [
            { key: "scout", subagent_profile: "explore",
              instruction: "look around the repo" },
            { key: "worker", subagent_profile: "build",
              instruction: "implement the thing" },
          ],
        },
      },
    ],
    arcs: [
      { from: "start", to: "fanout" },
      { from: "fanout", to: "done" },
    ],
  });
  await dialog.getByRole("button", { name: "Run workflow now" }).click();
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  const dialog2 = await reopenRunDetails(page);
  await expect(dialog2.locator('[data-slot="workflow-run-status"]'))
    .toContainText("completed", { timeout: 20_000 });
  const panel = dialog2.locator('[data-slot="workflow-agent-tasks"]');
  await expect(panel).toContainText("Subagent dispatch");
  // Parent + 2 children, each with a stable task anchor id, and a
  // transition anchor cross-linking back to the tasks (§15.15).
  await expect(panel.locator('[data-slot="workflow-agent-task"]'))
    .toHaveCount(3);
  const taskAnchors = panel.locator('[id^="workflow-task-"]');
  await expect(taskAnchors).toHaveCount(3);
  const transitionAnchors = panel.locator(
    '[data-slot="workflow-transition-anchors"] [id^="workflow-transition-"]');
  await expect(transitionAnchors.first()).toContainText("Transition fanout");
  await expect(panel.getByRole("link", { name: "transition" }).first())
    .toBeVisible();
  await expect(dialog2.locator('[data-slot="workflow-run-events"]'))
    .toContainText("SubagentDispatchCompleted", { timeout: 10_000 });
});
