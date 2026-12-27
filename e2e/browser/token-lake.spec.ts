import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI Wave 4: typed token lake panel in the workflow inspector —
// seeded claim/feature tokens render with tier, point-in-time
// query filters, Qlib export shows its manifest (parquet not
// produced, labelled).
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-lake-"));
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
  const put = async (body: unknown) => {
    const res = await fetch(BASE + "/api/v1/token-lake/tokens", {
      method: "POST",
      headers: {
        authorization: `Bearer ${token}`,
        "content-type": "application/json",
      },
      body: JSON.stringify(body),
    });
    expect(res.status).toBe(201);
    return res.json();
  };
  const claim = await put({
    color: "Claim",
    payload: {
      claim_id: "c1", entity_id: "NVDA", tier: "tier2_llm",
      known_at: "2026-12-01T00:00:00Z", quote: "words",
    },
    producer: { kind: "human", tier_raise_by: "li" },
  });
  await put({
    color: "FeatureRow",
    payload: {
      entity_id: "NVDA", ticker: "NVDA", feature: "sent",
      as_of: "2026-12-02", value: 0.5, tier: "tier2_llm",
      known_at: "2026-12-02T00:00:00Z",
    },
    links: [{ to_id: claim.id, rel: "derived_from" }],
  });
});

test.afterAll(() => proc?.kill());

test("token lake panel: tokens, as_of filter, qlib manifest",
  async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.getByRole("button",
      { name: "Create workflow…", exact: true }).click();
    const dialog = page.getByRole("dialog",
      { name: "Run workflow", exact: true });
    await expect(dialog).toBeVisible();

    const panel = dialog.locator('[data-slot="token-lake-panel"]');
    // Inspector section may start collapsed; open it.
    const summary = dialog.locator("summary", { hasText: "Token lake" });
    await summary.scrollIntoViewIfNeeded();
    await summary.click();
    await expect(panel).toBeVisible({ timeout: 10_000 });
    await expect(panel.locator('[data-slot="token-lake-tokens"]'))
      .toContainText("Claim c1 · tier2_llm", { timeout: 10_000 });
    await expect(panel.locator('[data-slot="token-lake-tokens"]'))
      .toContainText("sent=0.5");

    // Point-in-time: as_of before the feature hides it.
    await panel.getByLabel("Token lake as of")
      .fill("2026-12-01T12:00:00Z");
    await panel.getByRole("button", { name: "Query" }).click();
    await expect(panel.locator('[data-slot="token-lake-tokens"]'))
      .toContainText("Claim c1", { timeout: 10_000 });
    await expect(panel.locator('[data-slot="token-lake-tokens"]'))
      .not.toContainText("sent=0.5");

    await panel.getByLabel("Token lake as of").fill("");
    await panel.locator('[data-slot="token-lake-export-qlib"]').click();
    await expect(panel.locator('[data-slot="token-lake-manifest"]'))
      .toContainText("qlib narr feature frame", { timeout: 10_000 });
    await expect(panel.locator('[data-slot="token-lake-manifest"]'))
      .toContainText("1 row(s)");
  });
