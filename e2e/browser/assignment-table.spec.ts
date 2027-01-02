import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, chmodSync, readFileSync, existsSync } from "node:fs";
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
  // Simulate the owner host: only opencode+copilot installed.
  // npx is present (Node ships it) but the kilo package is
  // not — kilo must stay catalog-only, never assignable.
  const stubBin = join(lake, "bin");
  const home = join(lake, "home");
  mkdirSync(stubBin, { recursive: true });
  mkdirSync(home, { recursive: true });
  for (const name of ["copilot", "opencode", "npx"]) {
    const f = join(stubBin, name);
    writeFileSync(f, "#!/bin/sh\nexit 0\n");
    chmodSync(f, 0o755);
  }
  proc = spawn(serverBin, [], {
    env: { ...process.env, RAXOR_LAKE_DIR: lake, HOME: home,
      PATH: `${stubBin}:/usr/bin:/bin`,
      RAXOR_LLM_PROXY_URL: "http://127.0.0.1:8888",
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
      transport: "acp", effort: "high", context_tokens: 128000,
      status: "completed", duration_ms: 9000 + i * 400,
      output_tokens: 800, quality_score: 0.97, cost_amount: 0.1,
      cost_currency: "USD",
      dimensions: dims("extraction", "l", "en", "high"),
      task_specific: { quote_precision: 0.98, quote_recall_proxy: 0.9,
        user_rating: 5, context_fit: 0.9, chars: 4000 } });
    seed.push({ id: `seed-ext-loc-${i}`, task_kind: "extraction",
      provider_kind: "llm", provider_id: "local_llm", model: "Qwen3-VL-8B",
      transport: "local", effort: "unknown", context_tokens: 32000,
      status: "completed", duration_ms: 2200 + i * 100,
      output_tokens: 800, quality_score: 0.82,
      dimensions: dims("extraction", "l", "en", "high"),
      task_specific: { quote_precision: 0.84, quote_recall_proxy: 0.8,
        user_rating: 4, context_fit: 0.7, chars: 4000 } });
    seed.push({ id: `seed-script-zh-${i}`, task_kind: "script",
      provider_kind: "acp", provider_id: "copilot", model: "copilot-cli",
      transport: "acp", effort: "high", context_tokens: 128000,
      status: "completed", duration_ms: 12000, output_tokens: 2000,
      quality_score: 0.93, dimensions: dims("script", "m", "zh", "high"),
      task_specific: { coherence: 0.92, citation_coverage: 0.88 } });
    seed.push({ id: `seed-tts-${i}`, task_kind: "tts",
      provider_kind: "handler", provider_id: "media_local",
      transport: "local", effort: "unknown",
      status: "completed", duration_ms: 30000, quality_score: 0.95,
      dimensions: dims("tts", "s", "zh", "high", "text_to_tts"),
      task_specific: { pace_syllables_per_min: 258, pace_deviation: 0.01,
        f0_cv: 0.066, timbre_similarity: 0.91, cer: 0.014,
        audio_seconds: 240 } });
  }
  // Capability annotation declares copilot model + effort
  // levels and the local model, so discovered assignable
  // targets carry full assignment granularity.
  const polRes = await fetch(BASE + "/api/v1/routing-policy", {
    headers: { authorization: `Bearer ${token}` } });
  const pol = (await polRes.json()).policy;
  for (const c of pol.capabilities) {
    if (c.provider_id === "copilot") {
      c.model = "copilot-cli";
      c.effort_levels = ["low", "high"];
      c.default_effort = "high";
    }
    if (c.provider_id === "local_llm") c.model = "Qwen3-VL-8B";
  }
  const putRes = await fetch(BASE + "/api/v1/routing-policy", {
    method: "PUT",
    headers: { authorization: `Bearer ${token}`,
      "content-type": "application/json" },
    body: JSON.stringify({ policy: pol }) });
  if (!putRes.ok) throw new Error(`policy PUT: ${putRes.status}`);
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
  await page.setViewportSize({ width: 1500, height: 1400 });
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
  await expect(panel.getByText(
    "Assignable — installed + enabled + healthy only")).toBeVisible();
  await expect(panel.getByText(/copilot/).first()).toBeVisible();
  // Owner-host regression: opencode+copilot assignable, kilo
  // catalog-only (npx present, package not installed).
  const assignableRows = panel.locator('[data-slot="assignable-provider"]');
  await expect(assignableRows.filter({ hasText: "acp · copilot" })
    .filter({ hasText: "effort high" }).first()).toBeVisible();
  await expect(assignableRows.filter({ hasText: "acp · opencode" })
    .first()).toBeVisible();
  await expect(assignableRows.filter({ hasText: "kilo" })).toHaveCount(0);
  const catalog = panel.locator('[data-slot="preset-catalog"]');
  await expect(panel.getByText(
    "Preset catalog — not assignable until installed")).toBeVisible();
  const kiloRow = catalog.locator('[data-preset="kilo"]');
  await expect(kiloRow).toBeVisible();
  await expect(kiloRow).toContainText("catalog only");
  await expect(kiloRow).toContainText("package_missing");
  await expect(kiloRow).toHaveAttribute("data-assignable", "false");
  // No assignment select offers kilo.
  const firstSelect = panel.locator("select").first();
  await expect(firstSelect.locator("option", { hasText: "kilo" }))
    .toHaveCount(0);
  await expect(firstSelect.locator("option", { hasText: "effort high" })
    .first()).toBeAttached();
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
  // Screenshot evidence: assignable list + preset catalog
  // (kilo catalog-only) at the top of the panel.
  await panel.getByText("Assignable — installed + enabled + healthy only")
    .scrollIntoViewIfNeeded();
  await page.screenshot({ path: shot, fullPage: false });
  // Pin the assignable local target for this bucket from the
  // provider table (historical unavailable rows have no Pin).
  await detail.locator('[data-slot="provider-model-row"]')
    .filter({ hasText: "local_llm" }).getByRole("button", { name: "Pin" })
    .click();
  await expect(row.getByText(/pinned/)).toBeVisible({ timeout: 10_000 });
});
