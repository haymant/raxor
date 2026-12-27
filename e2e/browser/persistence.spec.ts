import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Reload persistence (LI 2026-12-27): explicit profile
// context_window_tokens=65536 must drive the composer ring (not a
// stale 128,000), existing profiles are editable from a
// discoverable Edit entry with storage location shown, reload
// auto-reconnects without reopening the ACP service dialog, and
// the conversation's profile+workspace selection is restored.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const MODEL = "fake-llm-1";

let proc: ChildProcess | undefined;
let provider: Server | undefined;
let providerBaseUrl = "";
let token = "";
let lake = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  provider = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (req.method === "GET" && url.pathname === "/v1/models") {
      res.writeHead(200, { "content-type": "application/json" });
      // Provider metadata deliberately differs (32768): the
      // explicit profile value 65536 must win.
      res.end(JSON.stringify({ object: "list",
        data: [{ id: MODEL, object: "model", context: 32768 }] }));
      return;
    }
    if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
      let raw = "";
      req.on("data", (c) => { raw += c; });
      req.on("end", () => {
        const body = JSON.parse(raw || "{}");
        const messages = body.messages ?? [];
        const toolResult = [...messages].reverse()
          .find((m: any) => m.role === "tool");
        res.writeHead(200, { "content-type": "text/event-stream",
          "cache-control": "no-cache", connection: "keep-alive" });
        const frame = (delta: any, finish: string | null = null) =>
          `data: ${JSON.stringify({ id: "x", object: "chat.completion.chunk",
            created: 0, model: MODEL,
            choices: [{ index: 0, delta, finish_reason: finish }],
            usage: { prompt_tokens: 10, completion_tokens: 5 } })}\n\n`;
        if (!toolResult) {
          res.write(frame({ role: "assistant", tool_calls: [{
            index: 0, id: "call_bg", type: "function",
            function: { name: "bash", arguments: JSON.stringify({
              command: "echo 'Local: http://127.0.0.1:9/' && sleep 60",
              background: true, ready_timeout_ms: 1500 }) },
          }] }));
          res.write(frame({}, "tool_calls"));
        } else {
          res.write(frame({ role: "assistant",
            content: `Background started: ${String(toolResult.content).slice(0, 120)}` }));
          res.write(frame({}, "stop"));
        }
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

  lake = mkdtempSync(join(tmpdir(), "raxor-pw-persist-"));
  proc = spawn(serverBin, [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788", RAXOR_FAKE_AGENT_BIN: fakeBin },
  });
  for (let i = 0; i < 100; i++) {
    try {
      if ((await fetch(BASE + "/api/v1/health")).ok) break;
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});

test.afterAll(async () => {
  proc?.kill();
  await new Promise<void>((resolve) => provider?.close(() => resolve()));
});

async function openDialog(page: import("@playwright/test").Page, name: string) {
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

test("reload: auto-connect, profile+workspace restored, ring 65,536, edit profile",
  async ({ page, browser }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-persist-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "persist\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-persist-e2e", name: "Fake LLM persist",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [], context_window_tokens: 65536 },
      }),
    });
    expect(created.ok).toBeTruthy();

    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    // Remember-connection defaults on: token goes to
    // localStorage so a new tab / browser restart reconnects
    // (sessionStorage alone lost it — LI's reload failure).
    await expect(page.getByLabel("Remember connection on this device"))
      .toBeChecked();
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");
    expect(await page.evaluate(
      () => !!localStorage.getItem("raxor-token"))).toBe(true);

    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-persist-e2e");

    // Discoverable Edit for the existing profile + storage location.
    await dlg.getByRole("button",
      { name: "Edit selected profile", exact: true }).click();
    const agentDlg = page.getByRole("dialog",
      { name: "Agent", exact: true });
    await expect(agentDlg).toBeVisible();
    // Storage explanation lives behind the Profiles info icon.
    await agentDlg.getByRole("button", { name: "About Profiles" }).click();
    await expect(page.locator('[data-slot="profile-storage"]'))
      .toContainText("profiles table", { timeout: 15_000 });
    await expect(page.locator('[data-slot="profile-storage"]'))
      .toContainText(lake);
    await agentDlg.getByRole("button", { name: "About Profiles" }).click();
    await expect(agentDlg.getByRole("button",
      { name: "Edit profile Fake LLM persist" })).toBeVisible();
    await expect(agentDlg.getByLabel("LLM context window tokens"))
      .toHaveValue("65536", { timeout: 15_000 });
    await page.getByRole("button", { name: "Close Agent", exact: true })
      .click();
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Bind a workspace for this conversation.
    const wsDlg = await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await expect(wsDlg.getByLabel("Workspace", { exact: true }))
      .not.toHaveValue("", { timeout: 15_000 });
    const workspaceId = await wsDlg
      .getByLabel("Workspace", { exact: true }).inputValue();
    expect(workspaceId).toBeTruthy();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    // Ring: explicit profile 65,536 wins over provider 32,768.
    const ring = page.locator('[data-slot="context-display"] button');
    await ring.click();
    const breakdown = page.locator(".rx-context-breakdown");
    await expect(breakdown).toContainText("65,536", { timeout: 15_000 });
    await expect(breakdown)
      .toContainText("profile context_window_tokens");
    await expect(breakdown).not.toContainText("128,000");
    await ring.click();

    // Reload: auto-reconnect, no ACP dialog, same profile+workspace.
    await page.reload();
    await expect(page.getByPlaceholder(/Send a message/))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".status-text"))
      .toContainText("Connected · llm-persist-e2e", { timeout: 15_000 });
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toHaveCount(0);
    await expect(page.locator('[data-slot="llm-model-pill"]'))
      .toContainText(MODEL, { timeout: 15_000 });

    const dlg2 = await openDialog(page, "ACP service");
    await expect(dlg2.getByLabel("Profile", { exact: true }))
      .toHaveValue("llm-persist-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    const wsDlg2 = await openDialog(page, "Workspace");
    await expect(wsDlg2.getByLabel("Workspace", { exact: true }))
      .toHaveValue(workspaceId, { timeout: 15_000 });
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    // Ring still 65,536 after reload.
    await ring.click();
    await expect(breakdown).toContainText("65,536", { timeout: 15_000 });
    await expect(breakdown).not.toContainText("128,000");

    // New tab (same context: shared localStorage, empty
    // sessionStorage): auto-connects, no ACP dialog, same
    // profile+workspace restored.
    const page2 = await page.context().newPage();
    await page2.goto("/");
    await expect(page2.getByPlaceholder(/Send a message/))
      .toBeVisible({ timeout: 15_000 });
    await expect(page2.locator(".status-text"))
      .toContainText("Connected · llm-persist-e2e", { timeout: 15_000 });
    await expect(page2.getByRole("dialog",
      { name: "ACP service", exact: true })).toHaveCount(0);
    const dlg3 = await openDialog(page2, "ACP service");
    await expect(dlg3.getByLabel("Profile", { exact: true }))
      .toHaveValue("llm-persist-e2e");
    await page2.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    const wsDlg3 = await openDialog(page2, "Workspace");
    await expect(wsDlg3.getByLabel("Workspace", { exact: true }))
      .toHaveValue(workspaceId, { timeout: 15_000 });
    await page2.close();

    // Browser restart: a fresh context carrying only
    // localStorage (storageState has no sessionStorage) must
    // also auto-connect with the selection restored.
    const state = await page.context().storageState();
    const ctx2 = await browser.newContext({ storageState: state });
    const page3 = await ctx2.newPage();
    await page3.goto("/");
    await expect(page3.getByPlaceholder(/Send a message/))
      .toBeVisible({ timeout: 15_000 });
    await expect(page3.locator(".status-text"))
      .toContainText("Connected · llm-persist-e2e", { timeout: 15_000 });
    await expect(page3.getByRole("dialog",
      { name: "ACP service", exact: true })).toHaveCount(0);
    await ctx2.close();

    await page.screenshot({
      path: join(root, "../your_files/raxor-persistence-2026-12-27.png"),
      fullPage: true,
    });
  });

test("background bash: detached, running bar, stop, no hang",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-bg-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "bg\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-bg-e2e", name: "Fake LLM bg",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["bash"],
          mcp_servers: [], context_window_tokens: 65536 },
      }),
    });
    expect(created.ok).toBeTruthy();
    await page.goto("/");
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-bg-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    const wsDlg = await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await expect(wsDlg.getByLabel("Workspace", { exact: true }))
      .not.toHaveValue("", { timeout: 15_000 });
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("bgtest start dev server");
    await page.getByRole("button", { name: "Send" }).click();
    const card = page.locator('[data-slot="llm-tool-approval"]');
    await expect(card).toBeVisible({ timeout: 20_000 });
    // Collapsed by default: one-line summary, raw input hidden
    // behind Review details. Shell ladder: this is a compound
    // command (&&), so no command-prefix rung is offered and
    // Exact command is the default (no yolo / any-command rung).
    await expect(card.locator('[data-slot="approval-summary"]'))
      .toContainText("shell.exec");
    const details = card.locator('[data-slot="approval-details"]');
    expect(await details.evaluate((el: HTMLDetailsElement) => el.open))
      .toBe(false);
    await expect(card.locator(".rx-approval-raw")).toBeHidden();
    const scopeSel = card.locator(
      '[data-slot="approval-scope-selector"]');
    await expect(scopeSel.getByRole("radio",
      { name: "Exact command" })).toBeChecked();
    await expect(scopeSel.getByRole("radio",
      { name: /Command prefix/ })).toHaveCount(0);
    await expect(scopeSel.getByRole("radio",
      { name: "Any command in this workspace *" })).toBeVisible();
    await expect(card.getByRole("button",
      { name: "Always Allow (exact command)" })).toBeVisible();
    await scopeSel.getByRole("radio",
      { name: "Any command in this workspace *" }).click();
    await expect(card.getByRole("button",
      { name: "Always Allow (any command in this workspace)" }))
      .toBeVisible();
    await details.locator("summary").click();
    expect(await details.evaluate((el: HTMLDetailsElement) => el.open))
      .toBe(true);
    await expect(card.locator(".rx-approval-raw"))
      .toContainText("background");
    await card.getByRole("button", { name: "Allow Once" }).click();
    // Decided: compact receipt, details auto-collapsed again.
    await expect(card.locator(".rx-approval-receipt"))
      .toContainText("Decided: allow once", { timeout: 15_000 });
    expect(await details.evaluate((el: HTMLDetailsElement) => el.open))
      .toBe(false);
    // Conversation completes promptly despite sleep 60.
    await expect(page.getByText(/Background started: \[background process\] pid=/))
      .toBeVisible({ timeout: 20_000 });
    const step = page.locator("details.rx-tool-step").last();
    await step.locator("summary").click();
    const bar = page.locator('[data-slot="background-process"]');
    await expect(bar).toContainText("Background process running");
    await bar.getByRole("button", { name: /Stop background process/ })
      .click();
    await expect(bar).toContainText("Background process stopped",
      { timeout: 15_000 });
  });
