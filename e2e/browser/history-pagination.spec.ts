import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Long-chat reload perf (LI 2026-12-28 "Page Unresponsive" +
// lazy loading mandatory): server-paginated history, latest page
// first, scroll-up loads older; closed tool/reasoning details do
// not mount heavy children on load.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const TOTAL = 90;

let proc: ChildProcess | undefined;
let token = "";
let conversationId = "";

async function api(path: string, body?: unknown) {
  const res = await fetch(BASE + path, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`${path} -> ${res.status}`);
  return res.json();
}

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-hist-"));
  proc = spawn(serverBin, [], {
    env: {
      ...process.env,
      RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: fakeBin,
    },
  });
  for (let i = 0; i < 100; i++) {
    try {
      if ((await fetch(BASE + "/api/v1/health")).ok) break;
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();

  const conv = await api("/api/v1/conversations",
    { title: "Long chat perf" });
  conversationId = conv.id;
  const bigResult = "grep hit line with some content\n".repeat(600);
  for (let i = 1; i <= TOTAL; i++) {
    const assistant = i % 2 === 0;
    const parts = assistant
      ? [
          { type: "reasoning",
            text: `Reasoning for turn ${i}. `.repeat(120) },
          ...[1, 2, 3, 4].map((n) => ({
            type: "tool-call",
            toolCallId: `tc-${i}-${n}`,
            toolName: "bash",
            args: { title: "bash", kind: "execute",
              input: { command: `grep -rn handle${n} node_modules/lib-${i}` } },
            argsText: JSON.stringify(
              { command: `grep -rn handle${n} node_modules/lib-${i}` }),
            result: bigResult,
          })),
          { type: "data", name: "raxor.approval.auto_granted",
            data: { capability: "shell.exec", toolTitle: "bash" } },
          { type: "text",
            text: `Answer ${i} with a table:\n\n| Item | Qty |\n| --- | ---: |\n| Apples | ${i} |\n\n\`\`\`ts\nconst answer${i} = ${i};\n\`\`\`` },
        ]
      : [{ type: "text", text: `Prompt ${i}: study the library again` }];
    await api("/api/v1/messages", {
      id: `hist-m${i}`,
      conversation_id: conversationId,
      role: assistant ? "assistant" : "user",
      sequence: i,
      content_json: { text: assistant ? `Answer ${i}` : `Prompt ${i}` },
      parts_json: parts,
      branch_id: "main",
      parent_message_id: i > 1 ? `hist-m${i - 1}` : null,
      created_at: new Date(Date.UTC(2026, 11, 28, 0, 0, i)).toISOString(),
    });
  }
});

test.afterAll(() => proc?.kill());

test("long chat reload: latest page only, scroll-up loads older, lazy details",
  async ({ page }) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(String(err)));
    page.on("console", (msg) => {
      if (msg.type() === "error") pageErrors.push(msg.text());
    });
    const historyRequests: string[] = [];
    page.on("request", (req) => {
      const url = req.url();
      if (url.includes("/messages")) historyRequests.push(url);
    });
    await page.addInitScript(() => {
      (window as any).__longtasks = [];
      try {
        new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) {
            (window as any).__longtasks.push(entry.duration);
          }
        }).observe({ entryTypes: ["longtask"] });
      } catch { /* longtask unsupported */ }
    });
    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    await page.evaluate((cid) => {
      localStorage.setItem("raxor-conversation", cid);
    }, conversationId);

    // Reload into the long chat (the LI freeze path).
    historyRequests.length = 0;
    const started = Date.now();
    await page.reload();
    await expect(page.getByText(`Answer ${TOTAL}`, { exact: false })
      .first()).toBeVisible({ timeout: 20_000 });
    const reloadMs = Date.now() - started;
    const longtasks: number[] = await page.evaluate(
      () => (window as any).__longtasks ?? []);
    const maxLongtask = Math.max(0, ...longtasks);
    console.log(
      `long-chat reload: ${reloadMs}ms to latest answer, `
      + `max longtask ${Math.round(maxLongtask)}ms, `
      + `${longtasks.length} longtasks`);
    expect(reloadMs).toBeLessThan(20_000);
    expect(maxLongtask).toBeLessThan(2_000);

    // Latest page only: 30 messages rendered, older not in DOM.
    const bar = page.locator('[data-slot="history-page-bar"]');
    await expect(bar).toContainText(
      `Showing latest 30 of ${TOTAL} messages`, { timeout: 15_000 });
    await expect(page.locator(".rx-msg")).toHaveCount(30);
    await expect(page.getByText("Prompt 1:", { exact: false }))
      .toHaveCount(0);
    // Chat used the paginated endpoint, never the full list.
    expect(historyRequests.some((u) =>
      u.includes(`/conversations/${conversationId}/messages?limit=30`)))
      .toBe(true);
    expect(historyRequests.some((u) =>
      /\/api\/v1\/messages\?conversation_id=/.test(u))).toBe(false);

    // Lazy heavy parts: closed tool details + reasoning children
    // are not mounted on load. Each message's 4 calls fold into a
    // closed tool group (auto-granted note folded in as badge).
    await expect(page.locator('[data-slot="tool-group"]').first())
      .toBeVisible();
    await expect(page.locator("details.rx-tool-step").first())
      .toBeHidden();
    await expect(page.locator(".rx-tool-detail")).toHaveCount(0);
    await expect(page.locator('[data-slot="reasoning-text"]'))
      .toHaveCount(0);
    // Opening one group + one tool step mounts only its detail.
    await page.locator('[data-slot="tool-group"]').last()
      .locator("> summary").click();
    const step = page.locator("details.rx-tool-step").last();
    await expect(step).toBeVisible();
    await step.locator("> summary").click();
    await expect(step.locator(".rx-tool-detail"))
      .toContainText("grep hit line", { timeout: 15_000 });
    await step.locator("> summary").click();

    // Scroll up: older page loads (armed after mount).
    await page.waitForTimeout(1_000);
    await page.locator(".rx-viewport").evaluate((el) => {
      el.scrollTop = 0;
      el.dispatchEvent(new Event("scroll"));
    });
    await expect(bar).toContainText(
      `Showing latest 60 of ${TOTAL} messages`, { timeout: 20_000 });
    await expect(page.locator(".rx-msg")).toHaveCount(60);

    // Button loads the rest; end state labelled.
    await page.getByRole("button", { name: "Load earlier messages" })
      .click();
    await expect(bar).toContainText(
      `All ${TOTAL} messages loaded`, { timeout: 20_000 });
    await expect(page.locator(".rx-msg")).toHaveCount(TOTAL);
    await expect(page.getByText("Prompt 1:", { exact: false }).first())
      .toBeAttached();
    expect(pageErrors, pageErrors.join("\n")).toEqual([]);
    await page.locator(".rx-viewport").evaluate((el) => {
      el.scrollTop = 0;
    });
    await expect(bar).toBeVisible({ timeout: 15_000 });
    await page.screenshot({
      path: join(root,
        "../your_files/raxor-reload-perf-2026-12-28.png"),
    });
  });
