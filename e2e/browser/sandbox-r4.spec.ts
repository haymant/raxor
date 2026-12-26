import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R4 user path (VM-verifiable part): the Workspace dialog
// shows the sandbox executor backend + policy the server
// resolved — explicit `none` is labelled unsandboxed, quotas
// and the BLOCKED-ON-MAC escape gate are visible. Escape
// behaviour itself is the L4 Mac gate (docs/VERIFY.md R4) and
// is not claimed here.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-r4-"));
  proc = spawn(serverBin, [], {
    env: {
      ...process.env,
      RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: fakeBin,
      RAXOR_WORKFLOWS: "1",
      // Explicit default: no sandbox backend configured.
      RAXOR_SANDBOX_BACKEND: "none",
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
});

test.afterAll(() => {
  proc?.kill();
});

test("R4 sandbox status: explicit none labelled unsandboxed in Workspace dialog",
  async ({ page }) => {
    // API contract first.
    const res = await fetch(BASE + "/api/v1/sandbox/status", {
      headers: { authorization: `Bearer ${token}` },
    });
    expect(res.ok).toBe(true);
    const status = await res.json();
    expect(status.configured_backend).toBe("none");
    expect(status.resolved_backend).toBe("none");
    expect(status.network_policy).toBe("deny");
    expect(status.escape_gate).toContain("BLOCKED-ON-MAC");

    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.locator('.rx-palette [data-action-id="dlg-workspace"]')
      .click();
    const dialog = page.getByRole("dialog",
      { name: "Workspace", exact: true });
    await expect(dialog).toBeVisible();
    const summary = dialog.locator('[data-slot="sandbox-summary"]');
    await expect(summary).toContainText("backend none", { timeout: 15_000 });
    await expect(summary).toContainText("unsandboxed");
    await expect(dialog).toContainText("Sandbox executor");
    await expect(dialog).toContainText("network policy:");
    await expect(dialog).toContainText("quotas: cpu 300s");
    await expect(dialog).toContainText("BLOCKED-ON-MAC");
    await expect(dialog).toContainText("script_handler, bash, mcp_server");
  });
