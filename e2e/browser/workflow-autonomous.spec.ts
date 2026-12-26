import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type Server } from "node:http";
import { mkdtempSync, mkdirSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Wave C autonomous conversion, user path: fake ACP chat with a
// tool call -> convert -> Verify & publish with a fake direct-LLM
// judge/reviser profile + readonly agent policy. Attempt 1 mocks
// the ACP agent task (not proven), deterministic repair repoints
// it at the designated LLM profile, attempt 2 executes it in the
// sandbox and the judge passes the final output, so the proposal
// publishes — evidence panel + chat steps visible. Server runs
// with RAXOR_WORKFLOWS=1.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let provider: Server | undefined;
let token = "";
let providerBase = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  // Scripted fake OpenAI-compatible provider: judge verdicts and
  // agent-task answers, routed by the system prompt.
  provider = createServer((req, res) => {
    let raw = "";
    req.on("data", (chunk) => { raw += chunk; });
    req.on("end", () => {
      const body = JSON.parse(raw || "{}");
      const system = (body.messages ?? [])
        .filter((m: any) => m.role === "system")
        .map((m: any) => m.content)
        .join("\n");
      const text = system.includes("equivalence judge")
        ? JSON.stringify({
            score: 0.95, equivalent: true,
            rationale: "same substantive answer",
          })
        : "Hello from fake ACP agent";
      const model = body.model ?? "judge-model";
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.end(
        `data: ${JSON.stringify({ model, choices: [{ delta: { content: text } }] })}\n\n`
        + `data: ${JSON.stringify({ model, choices: [{ delta: {}, finish_reason: "stop" }] })}\n\n`
        + `data: ${JSON.stringify({ model, choices: [], usage: { prompt_tokens: 10, completion_tokens: 5 } })}\n\n`
        + "data: [DONE]\n\n");
    });
  });
  await new Promise<void>((resolve) => provider!.listen(0, "127.0.0.1", resolve));
  const address = provider.address() as { port: number };
  providerBase = `http://127.0.0.1:${address.port}/v1`;

  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-wfauto-"));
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
  // Designated judge/reviser/agent direct-LLM profile (fake provider).
  const created = await fetch(BASE + "/api/v1/profiles", {
    method: "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
    },
    body: JSON.stringify({
      id: "auto-judge", name: "Auto judge", executor_kind: "llm",
      llm_preset: "generic", llm_base_url: providerBase,
      llm_model: "judge-model",
      llm_tools_json: { builtin: "all", mcp_servers: [] },
    }),
  });
  expect(created.status).toBe(201);
});

test.afterAll(() => {
  proc?.kill();
  provider?.close();
});

test("autonomous conversion: verify, repair, publish only on pass",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");

    await page.getByPlaceholder("Send a message…").fill("hi tool");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake ACP agent"))
      .toBeVisible({ timeout: 15_000 });

    await page.keyboard.press("Control+k");
    await page.getByRole("button", {
      name: "Create workflow from this conversation…", exact: true,
    }).click();
    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Converted workflow name").fill("Hi tool auto");
    await dialog.getByRole("button", { name: "Propose workflow" }).click();
    await expect(dialog.locator('[data-slot="workflow-proposal-status"]'))
      .toContainText("validated", { timeout: 10_000 });

    // Verify & publish controls: judge profile, readonly agent
    // policy, bounded repairs, threshold, ack review flags.
    await dialog.getByLabel("Autonomous judge profile")
      .selectOption("auto-judge");
    await dialog.getByLabel("Dry run agent task policy")
      .selectOption("readonly");
    await expect(dialog.getByLabel("Max repair iterations"))
      .toHaveValue("3");
    await expect(dialog.getByLabel("Judge threshold")).toHaveValue("0.8");
    await dialog.getByLabel(
      "Ack review flags on autonomous publish").check();
    const verify = dialog.locator(
      '[data-slot="workflow-autonomous-convert"]');
    await expect(verify).toBeVisible();
    await verify.click();

    const panel = dialog.locator(
      '[data-slot="workflow-autonomous-panel"]');
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await expect(panel.locator(
      '[data-slot="workflow-autonomous-summary"]'))
      .toContainText("published", { timeout: 30_000 });
    await expect(panel).toContainText("equivalence pass");
    await expect(panel).toContainText("published only on equivalence pass");
    await expect(panel.locator(
      '[data-slot="workflow-autonomous-steps"]'))
      .toContainText("Publish");
    await expect(panel).toContainText("judge auto-judge");
    await expect(dialog.locator(
      '[data-slot="workflow-proposal-published"]'))
      .toContainText("Published as immutable revision",
        { timeout: 10_000 });

    await panel.scrollIntoViewIfNeeded();
    const shotDir = join(root, "..", "your_files");
    mkdirSync(shotDir, { recursive: true });
    await page.screenshot({
      path: join(shotDir, "raxor-agent-loop-2026-12-26.png"),
    });

    // Chat-mapped progress steps survive closing the dialog.
    await dialog.getByRole("button", { name: "Close Run workflow" })
      .click();
    await expect(page.getByText("Autonomous conversion published"))
      .toBeVisible({ timeout: 15_000 });
  });
