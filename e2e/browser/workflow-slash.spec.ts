import { test, expect, type Page } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, mkdirSync, readFileSync, existsSync, writeFileSync,
  utimesSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R1 `/r` slash workflows: slash menu shows the generic /r
// entry plus one entry per published template; selecting inserts
// template text without sending; sending runs the workflow with
// steps+output in chat (from the default fake-agent profile);
// unknown-param errors are human-readable in chat.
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
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-slash-"));
  workspaceRoot = mkdtempSync(join(tmpdir(), "raxor-pw-slash-ws-"));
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

test("slash menu: /r + workflow entries, autocomplete inserts, run shows steps+output",
  async ({ page }) => {
    await login(page);
    await registerWorkspace(page);

    const input = page.getByPlaceholder(/Send a message/);
    await input.click();
    await input.pressSequentially("/");
    // Generic /r entry with syntax, plus the seeded published
    // workflow with revision + params hint; agent/local commands
    // still present.
    const generic = page.locator(".rx-trigger-item")
      .filter({ hasText: "Run a workflow:" });
    await expect(generic).toBeVisible({ timeout: 10_000 });
    await expect(generic).toContainText("/r[workflow name](param=value)");
    const entry = page.locator(".rx-trigger-item")
      .filter({ hasText: "/r[Latest file · first row]" });
    await expect(entry).toBeVisible({ timeout: 10_000 });
    await expect(entry).toContainText("workflow rev 1");
    await expect(entry).toContainText("directory");
    await expect(page.getByText("/Dark theme")).toBeVisible();

    // Selecting inserts template text; it must not send.
    await entry.click();
    await expect(input).toHaveValue("/r[Latest file · first row] ",
      { timeout: 10_000 });
    await expect(page.getByText("Latest file: new.csv")).toHaveCount(0);

    await input.pressSequentially("show the first row");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Latest file: new.csv"))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(`First line: ${FIRST_LINE}`))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-slot="tool-timeline-step"]')
      .filter({ hasText: "Latest file" }).first())
      .toBeVisible({ timeout: 15_000 });
  });

test("slash errors: unknown param and unknown workflow are human in chat",
  async ({ page }) => {
    await login(page);
    await registerWorkspace(page);

    const input = page.getByPlaceholder(/Send a message/);
    await input.fill("/r[Latest file · first row](bogus=1) hi");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/Unknown parameter `bogus`/).first())
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(/Declared parameters: directory, recursive/)
      .first()).toBeVisible({ timeout: 15_000 });
    // Nothing ran: no workflow output.
    await expect(page.getByText("Latest file: new.csv")).toHaveCount(0);

    await input.fill("/r[Nope] hi");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/Unknown workflow/).first())
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(/Available workflows:/).first())
      .toBeVisible({ timeout: 15_000 });
  });
