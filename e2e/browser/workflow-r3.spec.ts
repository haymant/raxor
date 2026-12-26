import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R3 user path: seed recurring tool sequences via the API,
// open Improve workflows, mine patterns (stats visible, nothing
// auto-published), convert one to a proposal opt-in, collect
// outcome signals, and adapt a heredoc script to a tested draft
// handler that stays uncommitted/unpinned until explicit confirm.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

async function api(path: string, body?: unknown) {
  const res = await fetch(BASE + path, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
      "idempotency-key": Math.random().toString(36).slice(2),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const parsed = await res.json().catch(() => null);
  expect(res.ok, `${path}: ${JSON.stringify(parsed)}`).toBe(true);
  return parsed;
}

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-r3-"));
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
      if (health.ok) break;
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
  // Three conversations with the same grep -> read -> edit sequence.
  for (let n = 0; n < 3; n++) {
    const conv = await api("/api/v1/conversations", { title: `r3 seed ${n}` });
    await api("/api/v1/messages", {
      id: `${conv.id}-m1`, conversation_id: conv.id, role: "user",
      sequence: 1, content_json: { text: "fix it" }, parts_json: [],
      branch_id: "main",
    });
    await api("/api/v1/messages", {
      id: `${conv.id}-m2`, conversation_id: conv.id, role: "assistant",
      sequence: 2, content_json: { text: "done" }, branch_id: "main",
      parts_json: [
        { type: "tool-call", toolCallId: "t1", toolName: "grep",
          args: {}, result: { matches: 3 } },
        { type: "tool-call", toolCallId: "t2", toolName: "read",
          args: {}, result: { text: "x" } },
        { type: "tool-call", toolCallId: "t3", toolName: "edit",
          args: {}, result: { ok: true } },
        { type: "text", text: "done" },
      ],
    });
  }
});

test.afterAll(() => {
  proc?.kill();
});

test("R3 improve panel: mine, opt-in proposal, signals, adapt draft",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");

    await page.keyboard.press("Control+k");
    await page.locator('.rx-palette [data-action-id="improve-workflows"]')
      .click();
    const dialog = page.getByRole("dialog",
      { name: "Improve workflows", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("never auto-published");

    // Mine: candidate with stats, nothing published.
    await dialog.getByRole("button", {
      name: "Mine recurring tool/handler sequences",
    }).click();
    await expect(dialog).toContainText("grep → read → edit",
      { timeout: 15_000 });
    await expect(dialog).toContainText("3×");
    await expect(dialog).toContainText("step success");

    // Opt-in conversion to a proposal.
    await dialog.getByRole("button", {
      name: "Convert to proposal (opt-in)",
    }).click();
    await expect(dialog).toContainText("Proposal created",
      { timeout: 15_000 });
    await expect(dialog).toContainText("converted");

    // Outcome signals collect (may be zero on a fresh lake; the
    // control and its honest summary are the contract here).
    await dialog.getByRole("button", {
      name: "Collect signals from failed/edited runs",
    }).click();
    await expect(dialog).toContainText("repair signal(s)",
      { timeout: 15_000 });

    // Adapt the prefilled heredoc: tested draft, uncommitted.
    await dialog.getByLabel("Handler name").fill("greet-r3");
    await dialog.getByRole("button", {
      name: "Adapt + test as draft handler",
    }).click();
    await expect(dialog).toContainText("tested", { timeout: 20_000 });
    await expect(dialog).toContainText("not pinned, not pushed");
    // Commit+pin stays disabled until the review checkbox is ticked.
    const pin = dialog.getByRole("button", { name: "Commit + pin" });
    await expect(pin).toBeDisabled();
    await dialog.getByLabel(/I reviewed this draft/).check();
    await expect(pin).toBeEnabled();
    await pin.click();
    await expect(dialog).toContainText("Committed + pinned",
      { timeout: 20_000 });
    await expect(dialog).toContainText("not pushed");
  });
