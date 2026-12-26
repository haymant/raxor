import { test, expect, type Page } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Unwired-audit fixes (2026-12-26): publishing a draft that came
// from your own template adds a revision instead of a same-name
// duplicate (which broke `/r` as ambiguous); rename/archive/
// unarchive are reachable from the workflow dialog toolbar; a
// direct-LLM conversation shows its per-request usage deltas in
// Session activity (no ACP events to gate on) and populates the
// Petri Workflow dialog (run projection stamped like ACP runs).
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const MODEL = "fake-llm-usage";

let proc: ChildProcess | undefined;
let provider: Server | undefined;
let providerBaseUrl = "";
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");

  // Fake OpenAI-compatible provider reporting usage on the final
  // (empty-choices) SSE chunk, like real providers do.
  provider = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (req.method === "GET" && url.pathname === "/v1/models") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        object: "list",
        data: [{ id: MODEL, object: "model", owned_by: "fake" }],
      }));
      return;
    }
    if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
      req.resume();
      req.on("end", () => {
        res.writeHead(200, {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
          connection: "keep-alive",
        });
        const frame = (payload: any) =>
          `data: ${JSON.stringify({ model: MODEL, ...payload })}\n\n`;
        res.write(frame({ choices: [{ delta: {
          role: "assistant", content: "Hello from fake LLM provider" } }] }));
        res.write(frame({ choices: [{ delta: {}, finish_reason: "stop" }] }));
        res.write(frame({ choices: [], usage: {
          prompt_tokens: 123, completion_tokens: 45,
          prompt_tokens_details: { cached_tokens: 10 } } }));
        res.write("data: [DONE]\n\n");
        res.end();
      });
      return;
    }
    res.writeHead(404, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: { message: "not found" } }));
  });
  await new Promise<void>((resolve) =>
    provider!.listen(0, "127.0.0.1", resolve));
  const address = provider.address();
  if (!address || typeof address === "string")
    throw new Error("fake provider did not bind");
  providerBaseUrl = `http://127.0.0.1:${address.port}/v1`;

  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-unwired-"));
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

test.afterAll(async () => {
  proc?.kill();
  await new Promise<void>((resolve) => provider?.close(() => resolve()));
});

async function api(path: string, init: RequestInit = {}) {
  const res = await fetch(BASE + path, {
    ...init,
    headers: { authorization: `Bearer ${token}`,
      "content-type": "application/json", ...(init.headers ?? {}) },
  });
  const body = await res.json().catch(() => null);
  return { status: res.status, ok: res.ok, body };
}

async function templatesNamed(name: string) {
  const { ok, body } = await api(
    "/api/v1/workflow-templates?include_archived=true");
  expect(ok).toBeTruthy();
  return (body.items ?? []).filter((t: any) => t.name === name);
}

async function login(page: Page) {
  await page.setViewportSize({ width: 1600, height: 1000 });
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
  await expect(page.getByRole("status").first()).toContainText("Connected");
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

async function openRunWorkflow(page: Page) {
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true })
    .click();
  const dialog = page.getByRole("dialog",
    { name: "Run workflow", exact: true });
  await expect(dialog).toBeVisible();
  return dialog;
}

test("publish-as-revision: no duplicate, rename/archive/unarchive in dialog",
  async ({ page }) => {
    await login(page);
    await page.keyboard.press("Control+k");
    await page.getByRole("button", { name: "Create workflow…", exact: true })
      .click();
    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog.locator('[data-slot="workflow-editor"]'))
      .toBeVisible();

    // First publish creates the template (sample net draft).
    await dialog.getByRole("button", { name: "Publish workflow" }).click();
    await dialog.getByLabel("Template name").fill("Unwired demo");
    await expect(dialog.locator('[data-slot="workflow-publish-target"]'))
      .toContainText("Creates a new workflow template.");
    await dialog.getByRole("button", { name: "Publish", exact: true })
      .click();
    await expect(dialog.getByRole("status")
      .filter({ hasText: "Published Unwired demo revision 1" }))
      .toBeVisible({ timeout: 10_000 });
    expect(await templatesNamed("Unwired demo")).toHaveLength(1);

    // Second publish of the same draft: a new revision of the
    // existing template, never a same-name duplicate.
    await dialog.getByRole("button", { name: "Publish workflow" }).click();
    await expect(dialog.getByLabel("Template name"))
      .toHaveValue("Unwired demo");
    await expect(dialog.locator('[data-slot="workflow-publish-target"]'))
      .toContainText("Publishes as a new revision of your existing "
        + "workflow “Unwired demo”.");
    await dialog.getByRole("button", { name: "Publish", exact: true })
      .click();
    await expect(dialog.getByRole("status")
      .filter({ hasText: "Published Unwired demo revision 2" }))
      .toBeVisible({ timeout: 10_000 });
    const afterSecond = await templatesNamed("Unwired demo");
    expect(afterSecond).toHaveLength(1);
    expect(afterSecond[0].latest_published_revision.revision).toBe(2);
    await expect(dialog.getByLabel("Workflow template"))
      .toContainText("Unwired demo · rev 2");

    // Rename from the toolbar (owner templates only).
    await dialog.getByRole("button",
      { name: "Rename workflow Unwired demo" }).click();
    await dialog.getByLabel("New workflow name").fill("Unwired renamed");
    await dialog.getByRole("button", { name: "Rename", exact: true })
      .click();
    await expect(dialog.getByRole("status")
      .filter({ hasText: "Renamed workflow to “Unwired renamed”" }))
      .toBeVisible({ timeout: 10_000 });
    expect(await templatesNamed("Unwired demo")).toHaveLength(0);
    expect(await templatesNamed("Unwired renamed")).toHaveLength(1);

    // Archive hides it from the dropdown; unarchive brings it back.
    await dialog.getByRole("button",
      { name: "Archive workflow Unwired renamed" }).click();
    await expect(dialog.getByText(/Archive “Unwired renamed”\?/))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Archive workflow",
      exact: true }).click();
    await expect(dialog.getByRole("status")
      .filter({ hasText: "Archived “Unwired renamed”" }))
      .toBeVisible({ timeout: 10_000 });
    await expect(dialog.getByLabel("Workflow template"))
      .not.toContainText("Unwired renamed");
    const archived = await templatesNamed("Unwired renamed");
    expect(archived).toHaveLength(1);
    expect(archived[0].archived_at).toBeTruthy();

    await dialog.getByRole("button",
      { name: /Archived workflows \(1\)/ }).click();
    await expect(dialog.getByText("Unwired renamed · rev 2"))
      .toBeVisible();
    await dialog.getByRole("button",
      { name: "Unarchive workflow Unwired renamed" }).click();
    await expect(dialog.getByRole("status")
      .filter({ hasText: "Unarchived “Unwired renamed”" }))
      .toBeVisible({ timeout: 10_000 });
    await expect(dialog.getByLabel("Workflow template"))
      .toContainText("Unwired renamed · rev 2");
    expect((await templatesNamed("Unwired renamed"))[0].archived_at)
      .toBeFalsy();

    // `/r` menu lists it exactly once (no duplicate ambiguity).
    await page.getByRole("button", { name: "Close Run workflow" }).click();
    await expect(dialog).toBeHidden();
    const input = page.getByPlaceholder(/Send a message/);
    await input.click();
    await input.pressSequentially("/");
    const entry = page.locator(".rx-trigger-item")
      .filter({ hasText: "/r[Unwired renamed]" });
    await expect(entry).toHaveCount(1, { timeout: 10_000 });
    await expect(entry).toContainText("workflow rev 2");
    await page.keyboard.press("Escape");
  });

test("LLM usage panel: request deltas shown, Petri dialog populated",
  async ({ page }) => {
    const created = await api("/api/v1/profiles", {
      method: "POST",
      body: JSON.stringify({
        id: "llm-unwired-e2e", name: "Fake LLM usage",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
      }),
    });
    expect(created.ok).toBeTruthy();

    await login(page);
    await page.getByRole("button", { name: "New conversation", exact: true })
      .click();
    const acp = await openDialog(page, "ACP service");
    await acp.getByLabel("Profile", { exact: true })
      .selectOption("llm-unwired-e2e");
    await page.getByRole("button", { name: "Close ACP service", exact: true })
      .click();

    await page.getByPlaceholder(/Send a message/).fill("hello usage");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake LLM provider"))
      .toBeVisible({ timeout: 20_000 });
    await expect(page.getByText(/Invalid input/)).toHaveCount(0);

    // Usage panel: request-delta ledger (no ACP snapshots here).
    const activity = await openDialog(page, "Session activity");
    const totals = activity.locator('[data-slot="usage-totals"]');
    const deltas = activity.locator('[data-slot="usage-request-deltas"]');
    await expect(deltas).toBeVisible({ timeout: 15_000 });
    await expect(deltas).toContainText(
      "Input 123 · output 45 · cached 10 tokens over 1 request");
    await expect(deltas).toContainText("provider-reported 1");
    await expect(deltas).toContainText(MODEL);
    await expect(totals).not.toContainText("No usage reported yet");
    await page.getByRole("button",
      { name: "Close Session activity", exact: true }).click();
    await expect(activity).toBeHidden();

    // Petri Workflow dialog populates for the LLM run.
    const wf = await openDialog(page, "Workflow");
    const diagram = page.locator('[data-slot="workflow-diagram"]');
    await expect(diagram).toBeVisible({ timeout: 15_000 });
    await expect(diagram.locator('[data-node="p:done"]'))
      .toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "Close Workflow", exact: true })
      .click();
    await expect(wf).toBeHidden();

    // Populated screenshot: workflow dialog (renamed template,
    // archive overlay open) beside the usage panel.
    const dialog = await openRunWorkflow(page);
    const renamed = await templatesNamed("Unwired renamed");
    expect(renamed).toHaveLength(1);
    await dialog.getByLabel("Workflow template")
      .selectOption(renamed[0].id);
    await expect(dialog.getByRole("button",
      { name: "Rename workflow Unwired renamed" })).toBeVisible();
    await dialog.getByRole("button",
      { name: "Archive workflow Unwired renamed" }).click();
    await expect(dialog.getByText(/Archive “Unwired renamed”\?/))
      .toBeVisible();

    // Arrange: workflow dialog left, usage panel right.
    const drag = async (dlg: typeof dialog, toX: number, toY: number) => {
      const box = await dlg.boundingBox();
      if (!box) return;
      await page.mouse.move(box.x + 90, box.y + 16);
      await page.mouse.down();
      await page.mouse.move(toX + 90, toY + 16, { steps: 16 });
      await page.mouse.up();
    };
    await drag(dialog, 16, 120);
    // Reopen Session activity last so it stacks on top, then drag
    // it right of the workflow dialog (dragging an occluded dialog
    // would just select text in the one above it).
    await openDialog(page, "Session activity");
    await expect(deltas).toBeVisible({ timeout: 15_000 });
    await drag(activity, 1120, 120);
    await page.evaluate(() => window.getSelection()?.removeAllRanges());
    await expect(deltas).toBeVisible();
    await expect(dialog.getByText(/Archive “Unwired renamed”\?/))
      .toBeVisible();
    await page.screenshot({
      path: "../../your_files/raxor-unwired-fixes-2026-12-26.png",
    });
    // Leave the template unarchived for any later spec.
    await dialog.getByRole("button", { name: "Cancel", exact: true })
      .click();
  });
