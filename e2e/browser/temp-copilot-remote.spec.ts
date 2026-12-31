import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
let proc: ChildProcess | undefined; let token = "";
test.beforeAll(async () => {
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-"));
  proc = spawn(join(root, "target/debug/raxor-server"), [], { env: { ...process.env,
    RAXOR_LAKE_DIR: lake, RAXOR_BIND: "127.0.0.1:18788",
    RAXOR_FAKE_AGENT_BIN: join(root, "target/debug/raxor-fake-agent") } });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:18788/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
  const H = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
  await fetch("http://127.0.0.1:18788/api/v1/agents", { method: "POST", headers: H,
    body: JSON.stringify({ id: "copilotremote", name: "CopilotRemote", transport: "remote-http",
      endpoint_ref: "http://127.0.0.1:19099/acp/v1/copilot", env_refs_json: "{}", enabled: 1 }) });
  await fetch("http://127.0.0.1:18788/api/v1/profiles", { method: "POST", headers: H,
    body: JSON.stringify({ id: "copilotremote", name: "CopilotRemote", executor_kind: "acp", agent_id: "copilotremote" }) });
});
test.afterAll(() => proc?.kill());
test("send message to copilot remote profile", async ({ page }) => {
  test.setTimeout(180_000);
  await page.setViewportSize({ width: 1600, height: 900 });
  page.on("console", (m) => console.log("CONSOLE", m.type(), m.text().slice(0, 300)));
  await page.goto("/");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible({ timeout: 15000 });
  await page.locator('[data-slot="profile-pill"] select').selectOption("copilotremote");
  await page.getByPlaceholder("Send a message…").fill("Reply with exactly: playwright-remote-ok");
  const t0 = Date.now();
  await page.getByRole("button", { name: "Send" }).click();
  try {
    await expect(page.getByText("playwright-remote-ok", { exact: true })).toBeVisible({ timeout: 120_000 });
    console.log("REPLY_MS", Date.now() - t0);
  } catch (e) {
    console.log("TIMEOUT_MS", Date.now() - t0);
    console.log("BODY", (await page.locator("body").innerText()).slice(-2000));
    throw e;
  }
  await page.screenshot({ path: "/home/hatch/workspace/your_files/raxor-copilot-remote-pw.png" });
});
