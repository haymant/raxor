import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built");
  const lake = mkdtempSync(join(tmpdir(), "raxor-assign-"));
  proc = spawn(serverBin, [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788", RAXOR_FAKE_AGENT_BIN: fakeBin },
  });
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch(BASE + "/api/v1/health")).ok) break; }
    catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
  const dims = (operation: string, input_bucket: string,
    language: string, quality_tier: string, modality = "text_to_text") => ({
    modality, operation, input_bucket, context_bucket: input_bucket,
    output_bucket: "s", language, domain: "finance",
    latency_tier: "batch", quality_tier });
  const seed: any[] = [];
  for (let i = 0; i < 8; i++) {
    seed.push({ id: `seed-ext-cop-${i}`, task_kind: "extraction",
      provider_kind: "acp", provider_id: "copilot", model: "copilot-cli",
      status: "completed", duration_ms: 9000 + i * 400,
      output_tokens: 800, quality_score: 0.97, cost_amount: 0.1,
      cost_currency: "USD",
      dimensions: dims("extraction", "l", "en", "high"),
      task_specific: { quote_precision: 0.98, quote_recall_proxy: 0.9,
        user_rating: 5, context_fit: 0.9, chars: 4000 } });
    seed.push({ id: `seed-ext-loc-${i}`, task_kind: "extraction",
      provider_kind: "llm", provider_id: "local", model: "Qwen3-VL-8B",
      status: "completed", duration_ms: 2200 + i * 100,
      output_tokens: 800, quality_score: 0.82,
      dimensions: dims("extraction", "l", "en", "high"),
      task_specific: { quote_precision: 0.84, quote_recall_proxy: 0.8,
        user_rating: 4, context_fit: 0.7, chars: 4000 } });
    seed.push({ id: `seed-script-zh-${i}`, task_kind: "script",
      provider_kind: "acp", provider_id: "copilot",
      status: "completed", duration_ms: 12000, output_tokens: 2000,
      quality_score: 0.93, dimensions: dims("script", "m", "zh", "high"),
      task_specific: { coherence: 0.92, citation_coverage: 0.88 } });
    seed.push({ id: `seed-tts-${i}`, task_kind: "tts",
      provider_kind: "handler", provider_id: "media_local",
      status: "completed", duration_ms: 30000, quality_score: 0.95,
      dimensions: dims("tts", "s", "zh", "high", "text_to_tts"),
      task_specific: { pace_syllables_per_min: 258, pace_deviation: 0.01,
        f0_cv: 0.066, timbre_similarity: 0.91, cer: 0.014,
        audio_seconds: 240 } });
  }
  for (const m of seed) {
    const r = await fetch(BASE + "/api/v1/task-metrics", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify(m) });
    if (!r.ok) throw new Error(`seed ${m.id}: ${r.status}`);
  }
});
test.afterAll(() => proc?.kill());

test("assignment table: taxonomy rows, evidence, expand, pin", async ({ page }) => {
  await page.setViewportSize({ width: 1500, height: 1000 });
  await page.goto("/");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  const item = page.getByRole("menuitemcheckbox",
    { name: "Effects & leases", exact: true });
  if (!(await item.isVisible().catch(() => false))) {
    await page.locator('[data-slot="cards-menu-toggle"]').click();
  }
  await item.click();
  await page.getByRole("button", { name: "Maximise Effects & leases" }).click();
  const panel = page.locator('[data-slot="assignment-table-panel"]');
  await expect(panel).toBeVisible({ timeout: 15_000 });
  await expect(panel.getByText("Assignment table")).toBeVisible();
  await expect(panel.locator('[data-slot="assignment-row"]')
    .first()).toBeVisible();
  await expect(panel.getByText("Discovered providers")).toBeVisible();
  await expect(panel.getByText(/copilot/).first()).toBeVisible();
  // Expand long-extraction row: sparkline + provider/model table.
  const row = panel.locator('[data-slot="assignment-row"]')
    .filter({ hasText: "text_to_text/extraction" })
    .filter({ hasText: "in l" }).filter({ hasText: "finance" }).first();
  await row.getByRole("button", { name: /expand/ }).click();
  const detail = panel.locator('[data-slot="assignment-detail"]').first();
  await expect(detail.locator('[data-slot="sparkline"]')).toBeVisible();
  await expect(detail.getByText(/priority fallback/)).toBeVisible();
  await expect(detail.locator('[data-slot="provider-model-row"]')
    .first()).toBeVisible();
  await expect(detail.getByText(/Pareto/).first()).toBeVisible();
  await expect(detail.getByText(/quote_precision/).first()).toBeVisible();
  const shot = process.env.RAXOR_ASSIGNMENT_SCREENSHOT
    ?? "test-results/assignment-table.png";
  await panel.scrollIntoViewIfNeeded();
  await page.screenshot({ path: shot, fullPage: false });
  // Pin local for this bucket from the provider table.
  await detail.locator('[data-slot="provider-model-row"]')
    .filter({ hasText: "local" }).getByRole("button", { name: "Pin" })
    .click();
  await expect(row.getByText(/pinned/)).toBeVisible({ timeout: 10_000 });
});
