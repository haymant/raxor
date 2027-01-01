import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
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
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-"));
  proc = spawn(serverBin, [], {
    env: {
      ...process.env,
      RAXOR_LAKE_DIR: lake,
      RAXOR_BIND: "127.0.0.1:18788",
      RAXOR_FAKE_AGENT_BIN: fakeBin,
      // Workflows are on by default since Wave R6; this spec pins
      // the flag off to keep testing flag-off behavior (§14.5).
      RAXOR_WORKFLOWS: "0",
    },
  });
  for (let i = 0; i < 100; i++) {
    try {
      if ((await fetch(BASE + "/api/v1/health")).ok) break;
    } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});

test.afterAll(() => proc?.kill());

async function login(page: import("@playwright/test").Page, path = "/") {
  await page.goto(path);
  // No sidebar: connection is a popup dialog, open by default,
  // server URL prefilled; chat is full-width.
  await expect(page.locator(".sidebar")).toHaveCount(0);
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await expect(page.getByLabel("Server URL")).toHaveValue("http://127.0.0.1:18788");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Connected");
}


/** Open a card from the title-bar "..." cards menu (ribbon
 *  removed LI 2026-12-30; cards dock by default). */
async function openDialog(page: import("@playwright/test").Page, name: string) {
  const dlg = page.getByRole("dialog", { name, exact: true });
  if (await dlg.isVisible().catch(() => false)) return dlg;
  const item = page.getByRole("menuitemcheckbox", { name, exact: true });
  if (!(await item.isVisible().catch(() => false))) {
    await page.locator('[data-slot="cards-menu-toggle"]').click();
  }
  await item.click();
  await expect(dlg).toBeVisible();
  return dlg;
}
async function closeDialog(page: import("@playwright/test").Page, name: string) {
  await page.getByRole("button", { name: `Close ${name}`, exact: true }).click();
  await expect(page.getByRole("dialog", { name, exact: true })).toBeHidden();
}

test("chat UI streams agent text and tool call", async ({ page }) => {
  await login(page);
  await expect(page.getByText("Ask the agent to work in your workspace.")).toBeVisible();
  // Suggested prompts are clickable and send.
  await expect(page.getByRole("button", { name: "Summarize this workspace" })).toBeVisible();
  await page.getByPlaceholder("Send a message…").fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Hello from fake ACP agent")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Run shell command").first()).toBeVisible();
  // Regression: ACP metadata updates never render as tool cards.
  await expect(page.getByText("acp.session_update")).toHaveCount(0);
  // Tool timeline steps (thought+tool precede text, so groups may split
  // around the text chunk): one-line disclosures expanding to detail.
  await expect(page.locator(".rx-tool-timeline").first()).toBeVisible();
  const steps = page.locator("details.rx-tool-step");
  await expect(steps).toHaveCount(2);
  await expect(steps.first()).toHaveAttribute("data-status", "complete");
  // Primary-arg chip is on the summary line; detail stays collapsed.
  await expect(steps.first().locator(".rx-tool-chip")).toContainText("echo hello");
  await expect(steps.first()).not.toHaveAttribute("open", "");
  await steps.first().locator("> summary").click();
  await expect(steps.first().locator(".rx-tool-detail")).toContainText("hello");
  await steps.first().locator("> summary").click();
  // Reasoning is a quiet collapsible.
  await expect(page.locator("details.rx-reasoning-group")).toHaveCount(1);
  // Action bar + scroll-to-bottom affordances exist.
  // Two assistant segments each carry an action bar.
  await expect(page.getByRole("button", { name: "Copy message" })
    .last()).toBeVisible();
  await expect(page.getByRole("button", { name: "Regenerate response" })
    .last()).toBeVisible();
  await expect(page.locator(".rx-scroll-bottom")).toBeAttached();
  await expect(page.getByRole("button", { name: "Attach file" })).toBeVisible();
});

test("tool group: 24 calls fold closed, expand scrolls, table standalone", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("many tools please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Many tools finished.")).toBeVisible({ timeout: 15_000 });
  const group = page.locator('[data-slot="tool-group"]');
  await expect(group).toHaveCount(1);
  await expect(group).toHaveAttribute("data-count", "24");
  await expect(group).not.toHaveAttribute("open", "");
  await expect(group.locator("> summary")).toContainText("24 tool calls");
  await expect(group.locator("> summary")).toContainText("24 done");
  const steps = group.locator("details.rx-tool-step");
  await expect(steps).toHaveCount(24);
  await expect(steps.first()).toBeHidden();
  // Standalone generative table + folded TaskGroup stay readable.
  await expect(page.getByText("Standalone result")).toBeVisible();
  const tasks = page.locator('[data-slot="task-group"]');
  await expect(tasks).toHaveCount(1);
  await expect(tasks).not.toHaveAttribute("open", "");
  await expect(tasks.locator("> summary")).toContainText("3 sub-agents");
  await page.screenshot({
    path: "../../your_files/raxor-tool-group-2026-12-29.png" });
  // Expand: plain-English labels, internal scroll caps height.
  await group.locator("> summary").click();
  await expect(steps.first()).toBeVisible();
  await expect(steps.first()).toContainText("Searched records");
  await expect(steps.nth(1)).toContainText("Searched code");
  const body = group.locator(".rx-tool-group-body");
  const dims = await body.evaluate((el) => ({
    client: el.clientHeight, scroll: el.scrollHeight,
    overflowY: getComputedStyle(el).overflowY,
  }));
  expect(dims.overflowY).toBe("auto");
  expect(dims.client).toBeLessThanOrEqual(340);
  expect(dims.scroll).toBeGreaterThan(dims.client);
  await page.screenshot({
    path: "../../your_files/raxor-tool-group-expanded-2026-12-29.png" });
});

test("reasoning+tools fold into one segment, live and reload", async ({ page }) => {
  // LI 2026-12-29: accumulated reasoning rounds filled the chat
  // expanded. Consecutive reasoning+tools now fold into one
  // closed segment, latest thought line in the summary.
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder("Send a message…")
    .fill("parallel batch please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Parallel batch complete."))
    .toBeVisible({ timeout: 15_000 });
  const seg = page.locator('[data-slot="segment-group"]');
  await expect(seg).toHaveCount(1);
  await expect(seg).not.toHaveAttribute("open", "");
  await expect(seg.locator("> summary")).toContainText("Thought");
  await expect(seg.locator("> summary")).toContainText("2 steps");
  await expect(seg.locator("> summary")).toContainText("2 steps");
  await expect(seg.locator("> summary")).toContainText("4 tool calls");
  await expect(seg.locator("> summary"))
    .not.toContainText("Fan out three reads");
  await expect(seg.locator("> summary"))
    .toContainText("Results in; now verify sequentially.");
  await expect(page.getByText("Fan out three reads in parallel."))
    .toBeHidden();
  await page.screenshot({
    path: "../../your_files/raxor-reasoning-segment-2026-12-29.png" });
  // Expand reveals tool rows + nested thought fold; expand
  // that to read the full reasoning. Rounds separated by tool
  // calls are separate paragraphs, never one merged block
  // ("...parallel.Results in...") — live and reload alike
  // (LI 2026-12-29).
  const assertRounds = async (shot: string) => {
    const outer = seg.first();
    await outer.locator("> summary").click();
    // Live merges rounds into one nested thought fold; reload
    // keeps one fold per round. Expand however many exist.
    const nested = outer.locator("details.rx-segment-group > summary")
      .filter({ hasNotText: "tool calls" });
    await expect.poll(async () => nested.count()).toBeGreaterThan(0);
    for (let i = 0; i < await nested.count(); i++)
      await nested.nth(i).click();
    const paras = outer.locator('[data-slot="reasoning-text"] p');
    await expect(paras).toHaveCount(2);
    await expect(paras.nth(0))
      .toHaveText("Fan out three reads in parallel.");
    await expect(paras.nth(1))
      .toHaveText("Results in; now verify sequentially.");
    await expect(outer).not.toContainText("parallel.Results");
    await page.screenshot({ path: shot });
  };
  await assertRounds(
    "../../your_files/raxor-reasoning-rounds-live-2026-12-29.png");
  // Reload: same single closed segment (parity), summary
  // still latest sentence only, expanded rounds identical.
  await page.reload();
  await expect(page.getByText("Parallel batch complete."))
    .toBeVisible({ timeout: 15_000 });
  await expect(seg).toHaveCount(1);
  await expect(seg).not.toHaveAttribute("open", "");
  await expect(seg.locator("> summary")).toContainText("4 tool calls");
  await expect(seg.locator("> summary"))
    .not.toContainText("Fan out three reads");
  await expect(seg.locator("> summary"))
    .toContainText("Results in; now verify sequentially.");
  await assertRounds(
    "../../your_files/raxor-reasoning-rounds-reload-2026-12-29.png");
});

test("auto-granted notes fold into tool group, live and reload identical", async ({ page }) => {
  // LI 2026-12-29 screenshots: live, 24 folded calls + a separate
  // long auto-granted shield list; after reload, interleaved
  // notes broke the group into separate rows. Both must now show
  // one folded group with an auto-granted badge, no shield list.
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByRole("button", { name: "New conversation", exact: true }).click();
  // Grant first: Always Allow on the same shell command.
  await page.getByPlaceholder("Send a message…").fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Always Allow" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });

  await page.getByPlaceholder("Send a message…").fill("granted calls please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Granted calls finished."))
    .toBeVisible({ timeout: 15_000 });

  const assertParity = async (shot: string) => {
    const group = page.locator('[data-slot="tool-group"]');
    await expect(group).toHaveCount(1);
    await expect(group).toHaveAttribute("data-count", "8");
    await expect(group).toHaveAttribute("data-auto-granted", "8");
    await expect(group).not.toHaveAttribute("open", "");
    await expect(group.locator("> summary")).toContainText("8 tool calls");
    await expect(group.locator("> summary")).toContainText("8 done");
    await expect(group.locator('[data-slot="auto-granted-badge"]'))
      .toContainText("8 auto-granted");
    await expect(group.locator("details.rx-tool-step")).toHaveCount(8);
    // No separate shield-note list, live or reload.
    await expect(page.getByText(/auto-granted by policy/)).toHaveCount(0);
    await expect(page.locator('[data-slot="auto-granted-summary"]'))
      .toHaveCount(0);
    await page.screenshot({ path: shot });
  };
  await assertParity(
    "../../your_files/raxor-tool-group-live-parity-2026-12-29.png");

  await page.reload();
  await expect(page.getByPlaceholder(/Send a message/))
    .toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Granted calls finished."))
    .toBeVisible({ timeout: 15_000 });
  await assertParity(
    "../../your_files/raxor-tool-group-reload-parity-2026-12-29.png");
});

test("status notices stack into tool group, both part orders identical", async ({ page }) => {
  // Adaptive prefill notices (raxor.retry) + compaction + auto-
  // granted notes: live order appends CUSTOM notes after calls,
  // reload interleaves them. Seed both orders plus a notices-only
  // message; all must fold with latest notice visible.
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  const convId = `notices-${Date.now()}`;
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  await fetch(`${BASE}/api/v1/conversations`, { method: "POST", headers,
    body: JSON.stringify({ id: convId, title: "Notice stacking" }) });
  const tool = (i: number) => ({ type: "tool-call",
    toolCallId: `tc-notice-${i}`, toolName: "bash",
    args: { title: "bash", kind: "execute", status: "completed",
      input: { command: `echo ${i}` } },
    argsText: JSON.stringify({ command: `echo ${i}` }),
    result: "hello\n" });
  const auto = { type: "data", name: "raxor.approval.auto_granted",
    data: { capability: "shell.exec", toolTitle: "bash" } };
  const adaptive = (secs: number, from: number, to: number) => ({
    type: "data", name: "raxor.retry", data: { detail:
      `prefill took ${secs.toFixed(1)}s for ~9000 tokens; adaptive `
      + `context budget lowers the compaction trigger ${from}% -> ${to}%` } });
  const notices = [adaptive(88, 50, 40), adaptive(64, 40, 35),
    { type: "data", name: "raxor.compaction",
      data: { detail: "Context compacted", summary: "Objective: notices" } }];
  const tools = [0, 1, 2, 3].map(tool);
  const messages: Array<[number, string, unknown[]]> = [
    [1, "user", [{ type: "text", text: "notice stacking probe" }]],
    // Live order: calls first, CUSTOM notes appended after.
    [2, "assistant", [...tools, auto, auto, auto, auto, ...notices,
      { type: "text", text: "Live order done." }]],
    // Reload order: notes interleaved with calls.
    [3, "assistant", [notices[0], tools[0], auto, notices[1], tools[1],
      auto, tools[2], auto, notices[2], tools[3], auto,
      { type: "text", text: "Reload order done." }]],
    // Notices only: latest is the summary, expand for history.
    [4, "assistant", [...notices,
      { type: "text", text: "Notices only done." }]],
  ];
  for (const [seq, role, parts] of messages) {
    const r = await fetch(`${BASE}/api/v1/messages`, { method: "POST",
      headers, body: JSON.stringify({ conversation_id: convId, role,
        sequence: seq, content: { text: `m${seq}` }, parts }) });
    expect(r.ok).toBe(true);
  }
  await page.evaluate((id) =>
    localStorage.setItem("raxor-conversation", id), convId);
  await page.reload();
  await expect(page.getByText("Notices only done."))
    .toBeVisible({ timeout: 15_000 });

  const groups = page.locator('[data-slot="tool-group"]');
  await expect(groups).toHaveCount(3);
  for (const i of [0, 1]) {
    const group = groups.nth(i);
    await expect(group).toHaveAttribute("data-count", "4");
    await expect(group).toHaveAttribute("data-auto-granted", "4");
    await expect(group).toHaveAttribute("data-notices", "3");
    await expect(group).not.toHaveAttribute("open", "");
    await expect(group.locator("> summary")).toContainText("4 tool calls");
    await expect(group.locator("> summary")).toContainText("4 done");
    await expect(group.locator('[data-slot="auto-granted-badge"]'))
      .toContainText("4 auto-granted");
    await expect(group.locator('[data-slot="notices-badge"]'))
      .toContainText("3 notices");
    await expect(page.locator('[data-slot="latest-notice"]').nth(i))
      .toBeVisible();
    await expect(page.locator('[data-slot="latest-notice"]').nth(i))
      .toContainText("Context compacted");
    // Notice history is inside the drawer, not a visible list.
    await expect(group.getByText(/prefill took 88/)).toBeHidden();
  }
  const noticesOnly = groups.nth(2);
  await expect(noticesOnly).toHaveAttribute("data-count", "0");
  await expect(noticesOnly).toHaveAttribute("data-notices", "3");
  await expect(noticesOnly.locator("> summary"))
    .toContainText("Context compacted");
  await expect(noticesOnly.locator('[data-slot="notices-badge"]'))
    .toContainText("3 notices");
  await page.screenshot({
    path: "../../your_files/raxor-notice-group-parity-2026-12-29.png" });
  // Expand: full notice history in order.
  await noticesOnly.locator("> summary").click();
  await expect(noticesOnly.getByText(/prefill took 88/)).toBeVisible();
  await expect(noticesOnly.getByText(/prefill took 64/)).toBeVisible();
  await expect(noticesOnly.getByText("Context compacted").last())
    .toBeVisible();
});

test("approval card: Allow Once resumes the run", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});

test("connection panel lists profiles incl. Copilot, theme param switches", async ({ page }) => {
  await page.goto("/?theme=dark");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  // Self-contained: fresh browser context = fresh conversation, so send first
  // (previously this relied on history from an earlier test).
  await page.getByPlaceholder(/Send a message/).fill("theme probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).first())
    .toBeVisible({ timeout: 15_000 });
  const darkBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  await page.getByRole("button", { name: "Toggle theme" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page).toHaveURL(/theme=light/);
  const lightBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  expect(lightBg).not.toBe(darkBg);

  // Still connected after theme toggle; profile select is in the
  // ACP service dialog.
  await openDialog(page, "ACP service");
  const profile = page.getByLabel("Profile");
  await expect(profile).toBeVisible();
  await expect(profile.locator("option", { hasText: "Copilot" })).toHaveCount(1);
  await expect(profile.locator("option", { hasText: "fake" })).toHaveCount(1);
});

test("suggestion chip sends, attachment chip renders, regenerate reruns", async ({ page }) => {
  await login(page);
  await page.getByRole("button", { name: "Run the tests" }).click();
  await expect(page.getByText("Hello from fake ACP agent")).toBeVisible({ timeout: 15_000 });

  const fileChooserPromise = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach file" }).click();
  const chooser = await fileChooserPromise;
  await chooser.setFiles({
    name: "notes.txt", mimeType: "text/plain", buffer: Buffer.from("hello attachment"),
  });
  await expect(page.locator(".rx-attachment")).toContainText("notes.txt");
  await page.getByPlaceholder("Send a message…").fill("with attachment");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Hello from fake ACP agent").last())
    .toBeVisible({ timeout: 15_000 });

  const before = await page.getByText("Hello from fake ACP agent").count();
  await page.getByRole("button", { name: "Regenerate response" }).last().click();
  await expect.poll(async () => page.getByText("Hello from fake ACP agent").count(),
    { timeout: 15_000 }).toBeGreaterThanOrEqual(before);
  await page.screenshot({ path: "test-results/chat-ui.png", fullPage: true });
});

test("history hydrates, feedback persists, attachment uploads to lake", async ({ page }) => {
  await login(page);
  await page.getByRole("button", { name: "New conversation", exact: true }).click();
  await page.getByPlaceholder(/Send a message/).fill("history probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });

  // Feedback button -> durable row via REST.
  await page.getByRole("button", { name: "Good response" }).last().click();
  await expect.poll(async () => {
    const res = await fetch(`${BASE}/api/v1/messages?limit=50`, {
      headers: { authorization: `Bearer ${token}` },
    });
    const rows = (await res.json()).items ?? [];
    return rows.some((r: any) => r.role === "assistant"
      && String((r.content_json ?? r.content)?.text ?? "").includes("Hello from fake"));
  }, { timeout: 10_000 }).toBe(true);

  // Attachment uploads to artifact lake on send.
  const chooserPromise = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Attach file" }).click();
  (await chooserPromise).setFiles({
    name: "lake.txt", mimeType: "text/plain", buffer: Buffer.from("lake payload"),
  });
  await page.getByPlaceholder(/Send a message/).fill("store this");
  await page.getByRole("button", { name: "Send" }).click();
  await expect.poll(async () => {
    const res = await fetch(`${BASE}/api/v1/artifacts`, {
      headers: { authorization: `Bearer ${token}` },
    });
    const rows = (await res.json()).items ?? [];
    return rows.some((r: any) => r.name === "lake.txt");
  }, { timeout: 15_000 }).toBe(true);

  // Reload + reconnect: history adapter hydrates persisted messages.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByText("history probe", { exact: true })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/Hello from fake ACP agent/).first())
    .toBeVisible({ timeout: 15_000 });
});

test("slash commands, mentions, workspace panel", async ({ page }) => {
  await login(page);
  const input = page.getByPlaceholder(/Send a message/);
  await input.click(); await input.pressSequentially("/");
  await expect(page.getByText("/Dark theme")).toBeVisible({ timeout: 10_000 });
  await page.getByText("/Dark theme").click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");

  await input.fill(""); await input.pressSequentially("@");
  await expect(page.getByText("Profiles")).toBeVisible({ timeout: 10_000 });

  // Register this repo as a workspace; files become mentionable.
  await openDialog(page, "Workspace");
  await page.getByLabel("Workspace root path").fill(process.cwd().replace(/\/e2e$/, ""));
  await page.getByRole("button", { name: "Register workspace" }).click();
  await expect(page.getByText(/files available via @-mention/))
    .toBeVisible({ timeout: 15_000 });
});

test("assistant-ui default composer style, dark+light screenshots", async ({ page }) => {
  await login(page);
  const composer = page.locator(".rx-composer");
  const radius = await composer.evaluate((el) => getComputedStyle(el).borderTopLeftRadius);
  expect(parseFloat(radius)).toBeGreaterThanOrEqual(20);
  const send = page.getByRole("button", { name: "Send" });
  const box = await send.boundingBox();
  expect(box).not.toBeNull();
  expect(Math.abs(box!.width - box!.height)).toBeLessThan(2); // circular
  const sendRadius = await send.evaluate((el) => getComputedStyle(el).borderTopLeftRadius);
  expect(parseFloat(sendRadius)).toBeGreaterThanOrEqual(16);
  const input = page.getByPlaceholder(/Send a message/);
  expect(await input.evaluate((el) => el.tagName)).toBe("TEXTAREA");
  // Toolbar is inside the container, below the textarea.
  const toolbar = page.locator(".rx-composer-toolbar");
  await expect(toolbar).toBeVisible();
  const inputBox = await input.boundingBox();
  const toolbarBox = await toolbar.boundingBox();
  expect(toolbarBox!.y).toBeGreaterThan(inputBox!.y);
  await input.fill("style probe");
  await send.click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });
  await page.screenshot({ path: "test-results/composer-light.png" });
  await page.goto("/?theme=dark");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await page.screenshot({ path: "test-results/composer-dark.png" });
});

test("elements: draft restore, command palette, feedback dialog, panels", async ({ page }) => {
  await login(page);
  await page.getByRole("button", { name: "New conversation", exact: true }).click();
  const input = page.getByPlaceholder(/Send a message/);
  // Draft restore: type, reload, reconnect -> draft still waiting.
  await input.fill("Add a regression test for draft restore");
  await page.waitForTimeout(300);
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/))
    .toHaveValue("Add a regression test for draft restore", { timeout: 15_000 });
  await page.screenshot({ path: "test-results/elements-composer.png" });
  // Context ring present in composer rail.
  await expect(page.getByLabel(/Context approximately/)).toBeVisible();
  // Command palette via Ctrl+K.
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("dialog", { name: "Command palette" })).toBeVisible();
  await page.getByLabel("Command search").fill("dark");
  await page.getByRole("button", { name: "Dark theme" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  // Send, then feedback dialog asks why.
  await page.getByPlaceholder(/Send a message/).fill("elements probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Bad response" }).last().click();
  await expect(page.getByRole("dialog", { name: "Feedback" })).toBeVisible();
  await page.getByRole("button", { name: "Incomplete" }).click();
  await page.getByRole("button", { name: "Send feedback" }).click();
  // Card dialogs: agent, grants, conversations (multiple open at once).
  await openDialog(page, "Agent");
  await openDialog(page, "Capability grants");
  await openDialog(page, "Conversations");
  await expect(page.getByLabel("Agent details")).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Capability grants", exact: true })).toBeVisible();
  await expect(page.getByLabel("Search conversations")).toBeVisible();
  await expect(page.locator(".rx-popup-dialog")).toHaveCount(3);
  await page.screenshot({ path: "test-results/elements-dark.png" });
  await page.goto("/?theme=light");
  // Auto-reconnect (session token); no ACP dialog.
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await page.screenshot({ path: "test-results/elements-light.png" });
});

test("narrow viewport: no sidebar, dialogs from header, chat full width", async ({ page }) => {
  await page.setViewportSize({ width: 480, height: 800 });
  await page.goto("/?theme=dark");
  await expect(page.locator(".sidebar")).toHaveCount(0);
  // Connection dialog is open by default; connect from it.
  const conn = page.getByRole("dialog", { name: "ACP service", exact: true });
  await expect(conn).toBeVisible();
  const connBox = (await conn.boundingBox())!;
  expect(connBox.x).toBeGreaterThanOrEqual(0);
  expect(connBox.x + connBox.width).toBeLessThanOrEqual(480);
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await expect(conn).toBeHidden(); // auto-closes on connect
  // Chat body is full-width and usable.
  const input = page.getByPlaceholder(/Send a message/);
  await input.fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("acp.session_update")).toHaveCount(0);
  await expect(page.locator("details.rx-tool-step")).toHaveCount(2);
  await page.screenshot({ path: "../../your_files/raxor-dialogs-narrow-dark-2026-12-24.png" });
  // Conversations dialog opens from header/overflow; Esc closes it.
  const conv = await openDialog(page, "Conversations");
  await expect(conv.getByLabel("Search conversations")).toBeVisible();
  await expect(conv).toBeHidden();
  // New conversation from the dialog closes it.
  const conv2 = await openDialog(page, "Conversations");
  await conv2.getByRole("button", { name: "+ New" }).click();
  await expect(conv2).toBeHidden();
});

test("desktop conversation: message pair, actions, timeline screenshot", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 860 });
  await page.goto("/?theme=dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  // Desktop: tiny header with dialog icons, no sidebar, chat full width.
  await expect(page.locator(".sidebar")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Conversations", exact: true }))
    .toBeVisible();
  await expect(page.getByRole("button", { name: "Workflow", exact: true }))
    .toBeVisible();
  await page.getByPlaceholder(/Send a message/).fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Tool finished/)).toBeVisible({ timeout: 15_000 });
  // Action icons are SVG (Lucide), not emoji/glyphs.
  const copy = page.getByRole("button", { name: "Copy message" }).last();
  await expect(copy.locator("svg")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Good response" }).last()
    .locator("svg")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "More response actions" }).last())
    .toBeAttached();
  // User bubble: rounded-2xl (16px), right-aligned within the column.
  const bubble = page.locator(".rx-bubble-user").last();
  const radius = await bubble.evaluate((el) => getComputedStyle(el).borderTopLeftRadius);
  expect(parseFloat(radius)).toBe(16);
  await page.locator(".rx-msg").last().hover();
  await page.screenshot({ path: "../../your_files/raxor-messages-desktop-dark-2026-12-24.png" });
});

test("ACP mapping: plan/notice/subagent/usage/mode/slash/title, no spec-sheet", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/?theme=dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "New conversation", exact: true }).click();

  // Mode + config selectors seeded from session/new before first prompt.
  // Every composer select carries a VISIBLE purpose label; the fake
  // agent's mode-mirror config option is deduped against session modes,
  // Mode/Model/Effort (C5) sit inline and Permissions overflows into
  // "More settings" (LI: three mystery dropdowns "Agent/Agent/Manual").
  const mode = page.getByLabel("Agent mode");
  await expect(mode).toBeVisible({ timeout: 15_000 });
  await expect(mode).toHaveValue("agent");
  await expect(page.getByLabel("Model")).toBeVisible();
  const selects = page.locator(".rx-mode-selects");
  await expect(selects.locator(".rx-select-label")).toHaveText(["Mode", "Model", "Effort"]);
  await expect(selects.locator(":scope > .rx-select-wrap select")).toHaveCount(3);
  // Overflow trigger: compact single-line "+1" pill (not "1 more"
  // wrapping to two rows, LI 2026-12-25), same height as the
  // labelled pills, tooltip names the hidden control.
  const overflowBtn = page.getByRole("button", { name: "More session settings" });
  await expect(overflowBtn).toHaveText("+1");
  await expect(overflowBtn).toHaveAttribute("title", /Permissions/);
  const pillHeights = await page.locator(
    ".rx-mode-selects > .rx-select-wrap, .rx-more-settings-btn")
    .evaluateAll((els) => els.map((el) =>
      Math.round(el.getBoundingClientRect().height)));
  expect(new Set(pillHeights).size).toBe(1);
  const wideBox = await page.locator(".rx-composer").boundingBox();
  if (wideBox) {
    await page.screenshot({
      path: "../../your_files/raxor-overflow-wide-tmp.png",
      clip: { x: wideBox.x, y: wideBox.y, width: wideBox.width,
        height: wideBox.height } });
  }
  await page.setViewportSize({ width: 420, height: 800 });
  await page.waitForTimeout(300);
  const narrowTops = await page.locator(
    ".rx-mode-selects > .rx-select-wrap, .rx-more-settings-btn")
    .evaluateAll((els) => els.map((el) =>
      Math.round(el.getBoundingClientRect().top)));
  expect(Math.max(...narrowTops) - Math.min(...narrowTops)).toBeLessThan(4);
  // Overflow pill must be actually visible inside the composer at
  // narrow width, not scrolled/clipped out of the pill row.
  const narrowBox0 = await page.locator(".rx-composer").boundingBox();
  const overflowBox = await overflowBtn.boundingBox();
  expect(narrowBox0 && overflowBox).toBeTruthy();
  expect(overflowBox!.x).toBeGreaterThanOrEqual(narrowBox0!.x);
  expect(overflowBox!.x + overflowBox!.width)
    .toBeLessThanOrEqual(narrowBox0!.x + narrowBox0!.width);
  const narrowBox = await page.locator(".rx-composer").boundingBox();
  if (narrowBox) {
    await page.screenshot({
      path: "../../your_files/raxor-overflow-narrow-tmp.png",
      clip: { x: narrowBox.x, y: narrowBox.y, width: narrowBox.width,
        height: narrowBox.height } });
  }
  await page.setViewportSize({ width: 1280, height: 900 });
  await overflowBtn.click();
  const permissions = page.getByLabel("Permissions");
  await expect(permissions).toBeVisible();
  await expect(permissions).toHaveValue("manual");
  await expect(page.locator(".rx-more-settings-pop .rx-select-label"))
    .toHaveText(["Permissions"]);
  const composerBox = await page.locator(".rx-composer").boundingBox();
  if (composerBox) {
    await page.screenshot({
      path: "../../your_files/raxor-composer-selects-2026-12-24.png",
      clip: { x: composerBox.x, y: composerBox.y - 72,
        width: composerBox.width, height: composerBox.height + 72 } });
  }
  await permissions.selectOption("auto");
  await expect(permissions).toHaveValue("auto", { timeout: 10_000 });
  await expect(permissions).toBeHidden();
  await mode.selectOption("ask");
  await expect(mode).toHaveValue("ask", { timeout: 10_000 });
  await mode.selectOption("agent");

  // Thought + tool arrive before text; plan/notice/subagent alongside.
  await page.getByPlaceholder(/Send a message/).fill("hi tool mapping");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Tool finished/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("acp.session_update")).toHaveCount(0);
  await expect(page.locator(".rx-data-card")).toHaveCount(0);

  // plan -> AgentPlan list with step states.
  const plan = page.getByLabel("Agent plan");
  await expect(plan).toBeVisible();
  await expect(plan).toContainText("Inspect workspace");
  await expect(plan.locator('[data-status="completed"]')).toHaveCount(1);
  await expect(plan.locator('[data-status="in_progress"]')).toHaveCount(1);
  // subagent_update -> TaskCard; notice -> toast outside message flow.
  await expect(page.getByLabel("Subagents")).toContainText("Research helper");
  await expect(page.locator(".rx-toast")).toContainText("Fake agent notice");
  // usage_update -> real context ring (42k/200k), not chars/4 estimate.
  await expect(page.getByLabel("Context 42000 of 200000 tokens")).toBeVisible();
  // session_info_update -> thread title without polling.
  const convDlg = await openDialog(page, "Conversations");
  await expect(convDlg.getByText("Fake: hi tool mapping"))
    .toBeVisible({ timeout: 10_000 });
  await closeDialog(page, "Conversations");
  // Reasoning collapsed after run; timeline intact.
  await expect(page.locator("details.rx-reasoning-group")).not.toHaveAttribute("open", "");
  await expect(page.locator("details.rx-tool-step")).toHaveCount(2);
  // Thin themed scrollbar on the viewport.
  const sb = await page.locator(".rx-viewport").evaluate((el) => {
    const cs = getComputedStyle(el);
    return { width: (cs as any).scrollbarWidth, color: (cs as any).scrollbarColor };
  });
  expect(sb.width).toBe("thin");
  await page.screenshot({
    path: "../../your_files/raxor-acp-map-dark-2026-12-24.png" });

  // available_commands_update -> slash palette with description + hint.
  const input = page.getByPlaceholder(/Send a message/);
  await input.click();
  await input.pressSequentially("/");
  await expect(page.getByText("/compact")).toBeVisible({ timeout: 10_000 });
  await expect(page.getByText(/focus instructions/)).toBeVisible();
  await expect(page.getByText("/Dark theme")).toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-acp-map-slash-dark-2026-12-24.png" });
  await page.getByText("/compact").click();
  // B10: hint prefilled as selected placeholder, typing replaces it.
  await expect(input).toHaveValue("/compact <focus instructions>",
    { timeout: 10_000 });
  await expect.poll(() => input.evaluate((el: HTMLTextAreaElement) =>
    el.value.slice(el.selectionStart ?? 0, el.selectionEnd ?? 0)))
    .toBe("<focus instructions>");
});

test("reload + switch restore reasoning/tools/plan/approval/title/usage", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/?theme=dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "New conversation", exact: true }).click();

  // Thought + tools + plan + notice + approval in one run.
  await page.getByPlaceholder(/Send a message/).fill("tool permission persist probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Always Allow" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
  // Approval renders as muted notes, never spec-sheet cards.
  await expect(page.locator(".rx-approval-note").first()).toBeVisible();
  await expect(page.locator(".rx-data-card")).toHaveCount(0);
  await expect(page.getByText("raxor.approval")).toHaveCount(0);

  // Second run: grant auto-approves -> shield note, no card.
  await page.getByPlaceholder(/Send a message/).fill("permission again");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/auto-granted by policy/)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(".rx-data-card")).toHaveCount(0);

  const assertRestored = async () => {
    // Reasoning + tool timeline from persisted parts.
    await expect(page.locator("details.rx-reasoning-group").first())
      .toBeVisible({ timeout: 15_000 });
    // Lazy reasoning (2026-12-28 long-chat perf): children mount
    // on first open, not on history load.
    await page.locator("details.rx-reasoning-group").first()
      .locator("summary").click();
    await expect(page.getByText("Planning the tool calls."))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.locator("details.rx-tool-step").first()).toBeVisible();
    await expect(page.getByText("Run shell command").first()).toBeVisible();
    // Approval notes persisted.
    await expect(page.locator(".rx-approval-note").first()).toBeVisible();
    await expect(page.getByText(/auto-granted by policy/)).toBeVisible();
    await expect(page.locator(".rx-data-card")).toHaveCount(0);
    // Plan + subagent + notice from durable folded session state.
    await expect(page.getByLabel("Agent plan")).toContainText("Inspect workspace");
    await expect(page.getByLabel("Subagents")).toContainText("Research helper");
    await expect(page.locator(".rx-toast")).toContainText("Fake agent notice");
    // session_info title in conversations dialog + status strip.
    const convDlg = await openDialog(page, "Conversations");
    await expect(convDlg.getByText(/Fake: permission again/))
      .toBeVisible({ timeout: 10_000 });
    await closeDialog(page, "Conversations");
    const strip = page.getByLabel("Session status");
    await expect(strip).toBeVisible();
    await expect(strip).toContainText("21%");
    await expect(strip).toContainText("42k/200k");
    await expect(page.getByLabel(/Context 42000 of 200000 tokens/)).toBeVisible();
    await expect(page.locator(".rx-context-label")).toContainText("21%");
  };

  // Reload + reconnect: everything restored without a new run.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await assertRestored();
  await page.screenshot({
    path: "../../your_files/raxor-persist-after-reload-dark-2026-12-24.png" });

  // Switch away and back: same restoration.
  await page.getByRole("button", { name: "New conversation", exact: true }).click();
  await expect(page.locator("details.rx-tool-step")).toHaveCount(0);
  const switchDlg = await openDialog(page, "Conversations");
  await switchDlg.getByText(/Fake: permission again/).click();
  await assertRestored();
});

test("workspace binding sets agent cwd; outside permission HITL; activity log persists", async ({ page }) => {
  await login(page);
  // Register a fresh workspace root (like LI's ~/Downloads/test3) AFTER
  // connect seeded a session in the lake dir.
  const wsRoot = mkdtempSync(join(tmpdir(), "raxor-ws-test3-"));
  await openDialog(page, "Workspace");
  await page.getByLabel("Workspace root path").fill(wsRoot);
  await page.getByRole("button", { name: "Register workspace" }).click();
  await expect(page.getByText(/Agent session will \(re\)start in/))
    .toBeVisible({ timeout: 15_000 });

  await page.getByPlaceholder(/Send a message/).fill("outside permission please");
  await page.getByRole("button", { name: "Send" }).click();
  // Approval card surfaces with capability + target path (no silent reject).
  const card = page.getByRole("alertdialog", { name: "Approval required" });
  await expect(card).toBeVisible({ timeout: 15_000 });
  await expect(card).toContainText("fs.read");
  await expect(card).toContainText("outside.txt");
  // Agent cwd is the bound workspace.
  await expect(page.getByText(new RegExp(`cwd: ${wsRoot.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`)))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Always Allow" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/host policy/)).toHaveCount(0);
  const step = page.locator("details.rx-tool-step").first();
  await expect(step).toHaveAttribute("data-status", "complete");

  // Session-activity log dialog: mapped updates visible as a record.
  const activity = await openDialog(page, "Session activity");
  await expect(activity).toBeVisible();
  await activity.locator(".rx-session-activity > summary").click();
  await expect(activity).toContainText("commands available");
  await expect(activity).toContainText("Usage 42k/200k (21%)");
  await expect(activity).toContainText("Title updated:");
  await expect(page.getByText("acp.session_update")).toHaveCount(0);
  await expect(page.locator(".rx-data-card")).toHaveCount(0);

  // Reload: activity log + mapped elements persist without a new run.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  const activity2 = await openDialog(page, "Session activity");
  await expect(activity2).toBeVisible({ timeout: 15_000 });
  await activity2.locator(".rx-session-activity > summary").click();
  await expect(activity2).toContainText("commands available");
  await expect(activity2).toContainText("Usage 42k/200k (21%)");
  await expect(page.getByLabel("Session status")).toContainText("21%");
});

test("approval resumes same prompt automatically, single user message", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/)
    .fill("slow outside permission summarize this workspace");
  await page.getByRole("button", { name: "Send" }).click();
  const card = page.getByRole("alertdialog", { name: "Approval required" });
  await expect(card).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Allow Once" }).click();
  // Summary continuation arrives WITHOUT a second prompt, even though
  // the agent takes >1.5s after approval (old idle-break lost it).
  await expect(page.getByText(/Permission granted; command ran/))
    .toBeVisible({ timeout: 20_000 });
  await expect(page.locator(".rx-bubble-user")).toHaveCount(1);
});

test("agents 57-65: plan/subagent/task, option+question flow, recommendation, artifact, workflow diagram", async ({ page }) => {
  await login(page);
  const send = async (text: string) => {
    await page.getByPlaceholder(/Send a message/).fill(text);
    await page.getByRole("button", { name: "Send" }).click();
  };
  // 57 plan + 58 subagent list + 59 task card transcript
  await send("hi tool agents");
  await expect(page.getByText(/Tool finished/)).toBeVisible({ timeout: 15_000 });
  const plan = page.locator('[data-slot="agent-plan"]');
  await expect(plan).toBeVisible();
  await expect(plan.getByRole("progressbar")).toBeVisible();
  await expect(plan).toContainText("1 of 3");
  const task = page.locator('[data-slot="task-card"]');
  await expect(task).toContainText("Research helper");
  await task.locator(".rx-task-head").click();
  await expect(task).toContainText("Child: scanned 3 files");

  // 62 Option list via ACP elicitation/create, resumes same prompt
  await send("question please");
  const dialog = page.getByRole("alertdialog", { name: "Agent question" });
  await expect(dialog).toBeVisible({ timeout: 15_000 });
  await expect(dialog.locator('[data-slot="option-list"]')).toBeVisible();
  await dialog.getByRole("button", { name: /Changed files only/ }).click();
  await expect(page.getByText(/proceeding with accept/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/"scope":"changed"/).first()).toBeVisible();

  // 63 Question flow: two steps, back preserves, submit together
  await send("question flow please");
  await expect(dialog).toBeVisible({ timeout: 15_000 });
  await expect(dialog.locator('[data-slot="question-flow"]')).toContainText("1 of 2");
  await dialog.getByRole("button", { name: /Whole workspace/ }).click();
  await expect(dialog).toContainText("2 of 2");
  await dialog.getByRole("button", { name: /Back/ }).click();
  await expect(dialog).toContainText("1 of 2");
  await dialog.getByRole("button", { name: /Whole workspace/ }).click();
  await dialog.getByRole("button", { name: "Detailed" }).click();
  await expect(page.getByText(/"format":"detailed"/).first()).toBeVisible({ timeout: 15_000 });

  // 64 Recommendation card from prompt_suggestions_update
  await send("recommend next");
  const rec = page.locator('[data-slot="recommendation-card"]').first();
  await expect(rec).toBeVisible({ timeout: 15_000 });
  await expect(rec).toContainText("Run the test suite");
  await expect(rec).toContainText("high confidence");

  // 65 Artifact card from tool diff captured into the lake
  await send("artifact please");
  const card = page.locator('[data-slot="artifact-card"]');
  await expect(card).toBeVisible({ timeout: 15_000 });
  await expect(card).toContainText("summary.md");
  await expect(card.getByRole("button", { name: /Download/ })).toBeVisible();

  await page.getByRole("button", { name: "Toggle theme" }).click();
  await page.screenshot({ path: "test-results/agents-dark.png", fullPage: true });

  // Approval so the tool-level net has a HITL guard transition
  await send("permission please");
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });

  // Workflow diagram dialog: Petri + DAG from latest run snapshot.
  // Controls live in the dialog title bar; net meta in its tooltip.
  const wfDlg = await openDialog(page, "Workflow");
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await expect(diagram).toBeVisible({ timeout: 15_000 });
  await expect(diagram.locator('[data-node="p:done"]')).toBeVisible();
  await expect(diagram.locator('[data-node="t:prompt"]')).toBeVisible();
  // xyflow canvas + edges rendered
  await expect(diagram.locator(".react-flow__edge").first()).toBeVisible();
  await expect(wfDlg.locator(".rx-popup-title"))
    .toHaveAttribute("title", /color sets: run/);
  await expect(wfDlg.locator(".rx-popup-titlebar")
    .getByRole("button", { name: "Petri net" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Hide diagram" }))
    .toHaveCount(0);
  await expect(page.getByRole("button", { name: "Reset layout" }))
    .toHaveCount(0);
  // Hover tooltip card: transition guard/action/retry/timeout
  await diagram.locator('[data-node="t:prompt"]').hover();
  const tip = diagram.locator('.rx-wf-tooltip [data-slot="workflow-tooltip"]');
  await expect(tip).toBeVisible({ timeout: 10_000 });
  await expect(tip).toContainText("guard");
  await expect(tip).toContainText("agent");
  await expect(tip).toContainText("retry");
  await page.screenshot({ path: "test-results/xyflow-tooltip.png", fullPage: true });
  // Click scrolls history to the mapped element + highlights it;
  // no bottom detail panel duplicating history (LI refinement).
  await diagram.locator('[data-node="t:prompt"]').click();
  await expect(diagram.locator(".rx-workflow-detail")).toHaveCount(0);
  await expect(diagram.locator('[data-slot="workflow-nav-status"]'))
    .toContainText("highlighted");
  await expect(page.locator(".rx-viewport .rx-anchor-highlight").first())
    .toBeAttached();
  // Place tooltip: token value/timestamps
  await diagram.locator('[data-node="p:done"]').hover();
  await expect(tip).toContainText("Place done");
  await page.getByRole("button", { name: "DAG", exact: true }).click();
  await expect.poll(async () =>
    wfDlg.locator(".rx-popup-title").getAttribute("title"))
    .toContain("DAG · rev");
  await expect(diagram.locator('[data-node="t:complete"]')).toBeVisible();
  await page.getByRole("button", { name: "Petri net" }).click();
  // Tool-level granularity, concise by default: diagram is an index
  // over chat history — aggregated transitions, ONE collapsed context
  // place, bounded node count; detail renders the same elements.
  await page.getByRole("button", { name: "Tool level" }).click();
  await expect.poll(async () =>
    wfDlg.locator(".rx-popup-title").getAttribute("title"),
    { timeout: 15_000 }).toContain("color sets: context");
  await expect(diagram.locator('[data-node^="p:context v0…v"]')).toBeVisible();
  // Classified source places with dashed readonly arcs
  await expect(diagram.locator('[data-source="worktree"]')).toBeVisible();
  // Latest prompt's user arc is now the Human-thinking link.
  await expect(diagram.locator(".rx-wf-edge-human").first()).toBeVisible();
  await expect(diagram.locator('[data-node^="t:Human thinking"]'))
    .toBeVisible();
  await expect(diagram).toContainText("side-effect");
  // Latest prompt (permission) has no readonly enrich; forest shows
  // earlier prompts' enrich transitions, then back to latest.
  await wfDlg.getByLabel("Prompt filter").selectOption("all");
  await expect(diagram).toContainText("enrich-context", { timeout: 15_000 });
  await expect(diagram.locator(".rx-wf-edge-readonly").first()).toBeVisible();
  await expect(diagram).toContainText("version unchanged");
  await wfDlg.getByLabel("Prompt filter").selectOption("latest");
  await expect(diagram.locator('[data-node^="t:Prompt: permission"]'))
    .toBeVisible({ timeout: 15_000 });
  const nodeCount = await diagram.locator("[data-node]").count();
  // +3 human-thinking stub nodes (prev answer/prompt ready/human)
  expect(nodeCount).toBeLessThanOrEqual(27);
  const guardNode = diagram.locator('[data-node^="t:approve:"]').first();
  await expect(guardNode).toBeVisible();
  await guardNode.hover();
  await expect(tip).toContainText("guard.predicate", { timeout: 10_000 });
  await expect(tip).toContainText("guard.decision");
  // Guard click highlights the approval element in linear history
  await guardNode.click();
  await expect(diagram.locator('[data-slot="workflow-nav-status"]'))
    .toContainText("highlighted");
  await expect(page.locator(
    '.rx-viewport [data-rx-anchor^="approval:"].rx-anchor-highlight').first())
    .toBeAttached();
  // Aggregated tool transition highlights its timeline steps
  await diagram.locator('[data-node^="t:"]').filter({ hasText: "side-effect" })
    .first().click();
  await expect(page.locator(
    '.rx-viewport [data-slot="tool-timeline-step"].rx-anchor-highlight').first())
    .toBeAttached();
  // Context place highlights grouped history; hover card shows versions
  await diagram.locator('[data-node^="p:context v0…v"]').hover();
  await expect(tip).toContainText("state-changing writes");
  await diagram.locator('[data-node^="p:context v0…v"]').click();
  await expect(diagram.locator('[data-slot="workflow-nav-status"]'))
    .toContainText("highlighted");
  // Source place click highlights calls from that source
  await diagram.locator('[data-source="worktree"]').click();
  await expect(page.locator(
    '.rx-viewport [data-slot="tool-timeline-step"].rx-anchor-highlight').first())
    .toBeAttached();
  await expect(diagram.locator(".rx-workflow-detail")).toHaveCount(0);
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  await expect(wfDlg).toHaveAttribute("data-maximised", "true");
  const maxBox = (await wfDlg.boundingBox())!;
  expect(maxBox.width).toBeGreaterThan(1200);
  await page.screenshot({ path: "test-results/petri-concise.png" });
  await wfDlg.locator('[data-node^="t:approve:"]').first().click();
  await expect(page.locator(
    '.rx-viewport [data-rx-anchor^="approval:"].rx-anchor-highlight').first())
    .toBeAttached();
  await page.screenshot({ path: "test-results/petri-concise-detail.png" });
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  await expect(wfDlg).not.toHaveAttribute("data-maximised", "true");
  // Detailed expands the full version chain on demand
  await page.getByRole("button", { name: "Detailed" }).click();
  await expect(diagram.locator('[data-node="p:context v0"]')).toBeVisible();
  await page.getByRole("button", { name: "Concise" }).click();
  await expect(diagram.locator('[data-node^="p:context v0…v"]')).toBeVisible();
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  await expect(wfDlg).toHaveAttribute("data-maximised", "true");
  await page.screenshot({ path: "test-results/petri-refine-tool-level.png", fullPage: true });
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  await page.getByRole("button", { name: "Run level" }).click();
  await expect.poll(async () =>
    wfDlg.locator(".rx-popup-title").getAttribute("title"))
    .toContain("color sets: run");
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  await expect(wfDlg).toHaveAttribute("data-maximised", "true");
  await page.screenshot({ path: "test-results/agents-workflow.png", fullPage: true });
});

test("workflow completeness: prompt/reasoning/final, filter + forest", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await login(page);
  const send = async (text: string) => {
    await page.getByPlaceholder("Send a message…").fill(text);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake ACP agent").last())
      .toBeVisible({ timeout: 15_000 });
  };
  await send("first summarize tool please");
  await send("second check tool please");
  const wfDlg = await openDialog(page, "Workflow");
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await page.getByRole("button", { name: "Tool level" }).click();
  const filter = wfDlg.getByLabel("Prompt filter");
  await expect(filter).toHaveValue("latest");
  // Default latest: prompt start, reasoning, final answer mapped;
  // readonly reads do not bump context version (fake also runs a
  // shell write, so exactly the write versions show).
  await expect(diagram.locator('[data-node^="t:Prompt: second"]'))
    .toBeVisible({ timeout: 15_000 });
  await expect(diagram.locator('[data-node="t:Reasoning"]')).toBeVisible();
  await expect(diagram.locator('[data-node="t:Final response"]')).toBeVisible();
  await expect(diagram.locator('[data-node="p:done · answer"]')).toBeVisible();
  await expect(diagram).toContainText("readonly · enrich");
  await expect(diagram).toContainText("version unchanged");
  // Click prompt / reasoning / final scroll+highlight history.
  await diagram.locator('[data-node^="t:Prompt: second"]').click();
  await expect(page.locator(
    '.rx-viewport [data-rx-anchor^="message:"].rx-anchor-highlight').first())
    .toBeAttached();
  await diagram.locator('[data-node="t:Reasoning"]').click();
  await expect(page.locator(
    '.rx-viewport [data-rx-anchor*=":reasoning:"].rx-anchor-highlight').first())
    .toBeAttached();
  await diagram.locator('[data-node="t:Final response"]').click();
  await expect(page.locator(
    '.rx-viewport .rx-anchor-highlight').first()).toBeAttached();
  await expect(diagram.locator('[data-slot="workflow-nav-status"]'))
    .toContainText("highlighted");
  // Specific prompt #1.
  const opts = await filter.locator("option").allTextContents();
  expect(opts.some((o) => o.startsWith("#1 first summarize"))).toBe(true);
  expect(opts.some((o) => o.startsWith("#2 second check"))).toBe(true);
  const firstValue = await filter.locator("option")
    .filter({ hasText: "#1 first summarize" }).getAttribute("value");
  await filter.selectOption(firstValue!);
  await expect(diagram.locator('[data-node^="t:Prompt: first"]'))
    .toBeVisible({ timeout: 15_000 });
  await expect(diagram.locator('[data-node^="t:Prompt: second"]'))
    .toHaveCount(0);
  // Forest: both subnets, shared worktree source place.
  await filter.selectOption("all");
  await expect(diagram.locator('[data-node^="t:Prompt:"]'))
    .toHaveCount(2, { timeout: 15_000 });
  await expect(diagram.locator('[data-node="t:Final response"]'))
    .toHaveCount(2);
  await expect(diagram.locator('[data-source="worktree"]')).toHaveCount(1);
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  await expect(wfDlg).toHaveAttribute("data-maximised", "true");
  await diagram.getByRole("button", { name: /fit view/i }).click()
    .catch(() => diagram.locator(".react-flow__controls-fitview").click());
  await page.waitForTimeout(600);
  await page.screenshot({
    path: "../../your_files/raxor-petri-complete-2026-12-24.png" });
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  // Selection persists across reload + reconnect.
  await page.reload();
  await expect(page.getByPlaceholder("Send a message…"))
    .toBeVisible({ timeout: 15_000 }).catch(async () => {
      await page.getByLabel("API key").fill(token);
      await page.getByRole("button", { name: "Connect" }).click();
      await expect(page.getByPlaceholder("Send a message…"))
        .toBeVisible({ timeout: 15_000 });
    });
  const wf2 = await openDialog(page, "Workflow");
  await expect(wf2.getByLabel("Prompt filter")).toHaveValue("all",
    { timeout: 15_000 });
});

test("petri causal: concurrent batch fork/join, order, human thinking", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await login(page);
  const send = async (text: string, done: string) => {
    await page.getByPlaceholder("Send a message…").fill(text);
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(done).last())
      .toBeVisible({ timeout: 15_000 });
  };
  await send("first parallel batch please", "Parallel batch complete.");
  await send("second parallel batch please", "Parallel batch complete.");
  const wfDlg = await openDialog(page, "Workflow");
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await page.getByRole("button", { name: "Tool level" }).click();
  // Latest prompt, concise: concurrent group + human-before stub.
  await expect(diagram.locator('[data-node^="t:Viewing"]'))
    .toBeVisible({ timeout: 15_000 });
  await expect(diagram).toContainText("∥");
  await expect(diagram).toContainText("plan ∥ fork");
  await expect(diagram.locator('[data-node^="t:Human thinking"]'))
    .toBeVisible();
  await expect(diagram.locator('[data-node="p:prev answer"]')).toBeVisible();
  // Detailed: true stream order, result join place, causal arc.
  await page.getByRole("button", { name: "Detailed" }).click();
  await expect(diagram.locator('[data-node="p:result ∥×3"]'))
    .toBeVisible({ timeout: 15_000 });
  await expect(diagram).toContainText("result ∥ join");
  await expect(diagram).toContainText("observed order");
  await expect(diagram.locator(".rx-wf-seq").first()).toBeVisible();
  await expect(diagram.locator(".rx-wf-concurrent")).toHaveCount(3);
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  await diagram.locator(".react-flow__controls-fitview").click()
    .catch(() => {});
  await page.waitForTimeout(600);
  await page.screenshot({
    path: "../../your_files/raxor-petri-causal-2026-12-24.png" });
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  // Forest: subnets linked by Human thinking transition.
  await wfDlg.getByLabel("Prompt filter").selectOption("all");
  await expect(diagram.locator('[data-node^="t:Human thinking"]'))
    .toHaveCount(1, { timeout: 15_000 });
  await expect(diagram.locator('[data-node^="t:Prompt:"]')).toHaveCount(2);
});

test("shell: tiny header, popup dialogs drag/resize/persist, dblclick rename", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 860 });
  await login(page);
  // Slim header only (ribbon removed LI 2026-12-30).
  const headerH = await page.locator(".topbar").evaluate(
    (el) => el.getBoundingClientRect().height);
  expect(headerH).toBeLessThanOrEqual(40);
  await expect(page.locator('[data-slot="ribbon"]')).toHaveCount(0);
  await expect(page.locator(".sidebar")).toHaveCount(0);
  await expect(page.locator('[data-slot="cards-menu-toggle"]'))
    .toBeVisible();
  // Open two dialogs at once; drag + resize the conversations one.
  const conv = await openDialog(page, "Conversations");
  const agentDlg = await openDialog(page, "Agent");
  await expect(page.locator(".rx-popup-dialog")).toHaveCount(2);
  const before = (await conv.boundingBox())!;
  const titlebar = conv.locator(".rx-popup-titlebar");
  const tb = (await titlebar.boundingBox())!;
  await page.mouse.move(tb.x + 60, tb.y + 14);
  await page.mouse.down();
  await page.mouse.move(tb.x + 160, tb.y + 74, { steps: 10 });
  await page.mouse.up();
  await expect.poll(async () => (await conv.boundingBox())!.x)
    .toBeGreaterThan(before.x + 60);
  const handle = conv.locator(".rx-popup-resize");
  const hb = (await handle.boundingBox())!;
  await page.mouse.move(hb.x + 9, hb.y + 9);
  await page.mouse.down();
  await page.mouse.move(hb.x + 109, hb.y + 69, { steps: 10 });
  await page.mouse.up();
  await expect.poll(async () => (await conv.boundingBox())!.width)
    .toBeGreaterThan(before.width + 60);
  const moved = (await conv.boundingBox())!;
  await page.screenshot({ path: "../../your_files/raxor-dialogs-open-2026-12-24.png" });
  // Esc closes only the topmost dialog (dragging conversations
  // brought it to front, above agent).
  await expect(conv).toBeHidden();
  await expect(agentDlg).toBeVisible();
  await closeDialog(page, "Agent");
  // Geometry persists across reload.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  const conv2 = await openDialog(page, "Conversations");
  const restored = (await conv2.boundingBox())!;
  expect(Math.abs(restored.x - moved.x)).toBeLessThan(6);
  expect(Math.abs(restored.width - moved.width)).toBeLessThan(6);
  // Send so the conversation exists, then double-click rename in list.
  await closeDialog(page, "Conversations");
  await page.getByPlaceholder(/Send a message/).fill("rename probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  const conv3 = await openDialog(page, "Conversations");
  await conv3.getByRole("button", { name: "Refresh list" }).click();
  const title = conv3.locator(".rx-thread-title").first();
  await title.dblclick();
  const editor = page.getByLabel("Conversation name").last();
  await editor.fill("Renamed conversation");
  await expect(editor).toHaveValue("Renamed conversation");
  await page.keyboard.press("Enter");
  await expect(conv3.locator(".rx-thread-title").first())
    .toHaveText("Renamed conversation");
  await expect(page.locator(".rx-conv-name")).toHaveText("Renamed conversation");
  await page.screenshot({ path: "../../your_files/raxor-dialogs-shell-2026-12-24.png" });
  // Header icon toggles the dialog closed/open.
  await page.getByRole("button", { name: "Conversations", exact: true }).click();
  await expect(conv3).toBeHidden();
  await page.getByRole("button", { name: "Conversations", exact: true }).click();
  await expect(conv3).toBeVisible();
});

test("dock panels: dock left/right/bottom, section+panel dividers, persist, narrow popup fallback", async ({ page }) => {
  await page.setViewportSize({ width: 1920, height: 1080 });
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("dock probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });

  const dock = async (title: string, side: string) => {
    const dlg = await openDialog(page, title);
    await dlg.getByRole("button",
      { name: `Change placement for ${title}`, exact: true }).click();
    await page.locator(
      `button[aria-label="Dock ${title} ${side}"]`).click();
    await expect(dlg).toHaveAttribute("data-placement", side);
    return dlg;
  };

  // Two sections stacked right, one left, one bottom: the side
  // space beside the readable-width chat column is used, chat
  // stays centred between the panels.
  const conv = await dock("Conversations", "right");
  const workspace = await dock("Workspace", "right");
  await dock("Agent", "left");
  await dock("Session activity", "bottom");
  const rightPanel = page.locator('[data-slot="dock-panel-right"]');
  await expect(rightPanel.locator(".rx-popup-dialog")).toHaveCount(2);
  await expect(page.locator('[data-slot="dock-panel-left"]'))
    .toBeVisible();
  await expect(page.locator('[data-slot="dock-panel-bottom"]'))
    .toBeVisible();
  const centre = (await page.locator(".centre").boundingBox())!;
  const leftBox = (await page.locator(
    '[data-slot="dock-panel-left"]').boundingBox())!;
  const rightBox = (await rightPanel.boundingBox())!;
  expect(centre.x).toBeGreaterThanOrEqual(leftBox.x + leftBox.width - 8);
  expect(centre.x + centre.width)
    .toBeLessThanOrEqual(rightBox.x + 8);
  await page.screenshot(
    { path: "../../your_files/raxor-dock-panels-2026-12-28.png" });

  // Section divider: drag down, Conversations grows, Workspace shrinks.
  const convBefore = (await conv.boundingBox())!;
  const sectionDivider = rightPanel.locator('[data-slot="dock-divider"]');
  await expect(sectionDivider).toHaveCount(1);
  const sd = (await sectionDivider.boundingBox())!;
  await page.mouse.move(sd.x + sd.width / 2, sd.y + sd.height / 2);
  await page.mouse.down();
  await page.mouse.move(sd.x + sd.width / 2, sd.y + 140, { steps: 10 });
  await page.mouse.up();
  await expect.poll(async () => (await conv.boundingBox())!.height)
    .toBeGreaterThan(convBefore.height + 80);
  await expect.poll(async () => (await workspace.boundingBox())!.height)
    .toBeLessThan(convBefore.height - 40);

  // Panel divider: drag left, right panel widens.
  const panelDivider = page.getByRole("separator",
    { name: "Resize right dock panel" });
  const pd = (await panelDivider.boundingBox())!;
  await page.mouse.move(pd.x + pd.width / 2, pd.y + 200);
  await page.mouse.down();
  await page.mouse.move(pd.x - 110, pd.y + 200, { steps: 10 });
  await page.mouse.up();
  await expect.poll(async () => (await rightPanel.boundingBox())!.width)
    .toBeGreaterThan(rightBox.width + 70);
  const persistedWidth = (await rightPanel.boundingBox())!.width;

  // Layout persists: reload, reopen, still docked at the same width.
  await page.reload();
  await expect(page.getByPlaceholder(/Send a message/))
    .toBeVisible({ timeout: 15_000 });
  const conv2 = await openDialog(page, "Conversations");
  await expect(conv2).toHaveAttribute("data-placement", "right");
  const restoredPanel = page.locator('[data-slot="dock-panel-right"]');
  await expect(restoredPanel).toBeVisible();
  expect(Math.abs((await restoredPanel.boundingBox())!.width
    - persistedWidth)).toBeLessThan(8);

  // Narrow: docked dialog falls back to popup, dock options
  // disable, placement is remembered.
  await page.setViewportSize({ width: 760, height: 900 });
  await expect(conv2).toHaveAttribute("data-placement", "popup");
  await expect(conv2).toHaveAttribute("data-dock-placement", "right");
  await expect(page.locator('[data-slot="dock-panel-right"]'))
    .toHaveCount(0);
  await conv2.getByRole("button",
    { name: "Change placement for Conversations", exact: true }).click();
  await expect(page.locator(
    'button[aria-label="Dock Conversations left"]')).toBeDisabled();
  await conv2.getByRole("button",
    { name: "Change placement for Conversations", exact: true }).click();

  // Wide again: docks back; then undock to popup explicitly.
  await page.setViewportSize({ width: 1600, height: 1000 });
  await expect(conv2).toHaveAttribute("data-placement", "right");
  await conv2.getByRole("button",
    { name: "Change placement for Conversations", exact: true }).click();
  await page.locator(
    'button[aria-label="Show Conversations as popup"]').click();
  await expect(conv2).toHaveAttribute("data-placement", "popup");
  await expect(page.locator('[data-slot="dock-panel-right"]'))
    .toHaveCount(0);
  await closeDialog(page, "Conversations");
});

test("header: layout/bottom toggles + cards menu sections (no ribbon)", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 });
  await page.goto("/?theme=dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="ribbon"]')).toHaveCount(0);
  await expect(page.locator('[data-slot="layout-toggle"]')).toBeVisible();
  await expect(page.locator('[data-slot="bottom-panel-toggle"]')).toBeVisible();
  // Bottom toggle works even with no bottom cards open: empty
  // panel renders, toggling hides it (LI 2026-12-30).
  await page.setViewportSize({ width: 1280, height: 860 });
  const bottomPanel = page.locator('[data-slot="dock-panel-bottom"]');
  await expect(bottomPanel).toBeVisible();
  await page.locator('[data-slot="bottom-panel-toggle"]').click();
  await expect(bottomPanel).toHaveCount(0);
  await page.locator('[data-slot="bottom-panel-toggle"]').click();
  await expect(bottomPanel).toBeVisible();
  await page.setViewportSize({ width: 360, height: 740 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  for (const section of ["Chat", "Workspace", "Workflow", "Agents", "Ops", "Library", "View", "Session"]) {
    await expect(page.locator(".rx-cards-menu-heading", { hasText: section }))
      .toBeAttached();
  }
  await page.getByRole("menuitemcheckbox", { name: "Toggle theme" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  const wf = await openDialog(page, "Workflow");
  await expect(wf).toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-cards-menu-layout-2026-12-30.png" });
  await expect(wf).toBeHidden();
  // Explorer + Source Control cards open from the menu.
  await page.setViewportSize({ width: 1280, height: 860 });
  const explorer = await openDialog(page, "Explorer");
  await expect(explorer.locator('[data-slot="explorer-card"]'))
    .toBeVisible();
  const scm = await openDialog(page, "Source Control");
  await expect(scm.locator('[data-slot="source-control-card"]'))
    .toBeVisible();
  // No workspace bound in this fixture: cards prompt to select
  // one (endpoint evidence is API-level, see VERIFY.md).
  await page.screenshot({
    path: "../../your_files/raxor-explorer-scm-2026-12-30.png" });
  // Auto profile pill + Monitor card.
  const pill = page.locator('[data-slot="profile-pill"] select');
  await expect(pill).toBeVisible();
  await expect(pill.locator('option[value="auto"]')).toBeAttached();
  await pill.selectOption("auto");
  await expect(page.locator('[data-slot="auto-pill"]')).toBeVisible();
  const monitor = await openDialog(page, "Monitor");
  await expect(monitor.locator('[data-slot="monitor-card"]'))
    .toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-auto-monitor-2026-12-30.png" });
});

test("ribbon tooltip is a portal, fully visible, not clipped by ribbon overflow", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  const ribbon = page.locator('[data-slot="ribbon"]');
  await expect(ribbon).toBeVisible();
  // The ribbon clips vertically (overflow-y:hidden for horizontal
  // scroll): a CSS ::after tooltip below a button was invisible.
  // The portal tooltip must render under document.body, below the
  // ribbon, fully inside the viewport, above popup dialogs.
  const btn = ribbon.getByRole("button", { name: "Session activity" });
  await btn.hover();
  const tip = page.locator('[data-slot="rx-tooltip"]');
  await expect(tip).toBeVisible();
  await expect(tip).toHaveText("Session activity");
  const geo = await tip.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const ribbonEl = document.querySelector('[data-slot="ribbon"]')!;
    return {
      parentIsBody: el.parentElement === document.body,
      zIndex: Number(getComputedStyle(el).zIndex),
      left: r.left, top: r.top, right: r.right, bottom: r.bottom,
      // Tooltip sits below its button, extending past the ribbon's
      // clipped box (over the group-label strip / chat below).
      ribbonBottom: ribbonEl.getBoundingClientRect().bottom,
      // pointer-events:none by design, so elementFromPoint skips it
      vw: window.innerWidth, vh: window.innerHeight,
    };
  });
  expect(geo.parentIsBody).toBe(true);
  expect(geo.zIndex).toBeGreaterThan(1000); // above dialogs (60+) + menus
  expect(geo.top).toBeGreaterThanOrEqual(geo.ribbonBottom);
  expect(geo.left).toBeGreaterThanOrEqual(0);
  expect(geo.right).toBeLessThanOrEqual(geo.vw);
  expect(geo.bottom).toBeLessThanOrEqual(geo.vh);
  await page.screenshot({
    path: "../../your_files/raxor-ribbon-tooltip-2026-12-26.png",
    clip: { x: 0, y: 0, width: 1280, height: 320 },
  });
  // Moving away hides it and restores the native title fallback.
  await page.mouse.move(640, 600);
  await expect(tip).toBeHidden();
  await expect(btn).toHaveAttribute("title", "Session activity");
});

test("workflow nodes draggable, positions persist, reset restores", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });

  const openWorkflow = async () => {
    await openDialog(page, "Workflow");
    const diagram = page.locator('[data-slot="workflow-diagram"]');
    await expect(diagram.locator('[data-node="p:done"]')).toBeVisible({ timeout: 15_000 });
    return diagram;
  };
  const dragNode = async (loc: import("@playwright/test").Locator,
    dx: number, dy: number) => {
    const box = (await loc.boundingBox())!;
    const cx = box.x + box.width / 2, cy = box.y + box.height / 2;
    await page.mouse.move(cx, cy);
    await page.mouse.down();
    await page.mouse.move(cx + dx / 2, cy + dy / 2, { steps: 6 });
    await page.mouse.move(cx + dx, cy + dy, { steps: 6 });
    await page.mouse.up();
    await page.waitForTimeout(150);
    return (await loc.boundingBox())!;
  };
  const rel = async (diagram: import("@playwright/test").Locator,
    loc: import("@playwright/test").Locator) => {
    const d = (await diagram.locator(".rx-workflow-flow").boundingBox())!;
    const b = (await loc.boundingBox())!;
    return { x: b.x - d.x, y: b.y - d.y };
  };

  let diagram = await openWorkflow();
  const place = diagram.locator('[data-node="p:done"]');
  const transition = diagram.locator('[data-node="t:prompt"]');
  const place0 = await rel(diagram, place);
  const trans0 = await rel(diagram, transition);
  await expect(diagram.getByRole("button", { name: "Auto-layout" }))
    .toBeVisible();
  await expect(page.getByRole("button", { name: "Reset layout" }))
    .toHaveCount(0);
  await expect(page.getByRole("button", { name: "Hide diagram" }))
    .toHaveCount(0);

  // Drag a place and a transition; edges follow, no detail pinned.
  await dragNode(place, -70, 55);
  await dragNode(transition, 45, -40);
  const place1 = await rel(diagram, place);
  const trans1 = await rel(diagram, transition);
  expect(Math.abs(place1.x - place0.x)).toBeGreaterThan(25);
  expect(Math.abs(place1.y - place0.y)).toBeGreaterThan(20);
  expect(Math.abs(trans1.x - trans0.x) + Math.abs(trans1.y - trans0.y))
    .toBeGreaterThan(25);
  await expect(diagram.locator(".rx-workflow-detail")).toHaveCount(0);
  await expect(diagram.locator(".react-flow__edge").first()).toBeVisible();
  await expect(diagram.getByRole("button", { name: "Auto-layout" }))
    .toBeEnabled();
  // Positions persisted to localStorage under a scoped key.
  const stored = await page.evaluate(() =>
    Object.keys(localStorage).filter((k) => k.startsWith("rx-wf-layout:")));
  expect(stored.length).toBeGreaterThan(0);

  // Reload: dragged layout restored for this conversation/net/mode.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  diagram = await openWorkflow();
  const place2 = await rel(diagram, diagram.locator('[data-node="p:done"]'));
  // Still displaced from the auto-layout spot (fitView may rescale).
  expect(Math.hypot(place2.x - place0.x, place2.y - place0.y))
    .toBeGreaterThan(20);

  // Auto-layout icon restores auto-layout and clears persistence.
  await diagram.getByRole("button", { name: "Auto-layout" }).click();
  await page.waitForTimeout(300);
  const place3 = await rel(diagram, diagram.locator('[data-node="p:done"]'));
  expect(Math.hypot(place3.x - place0.x, place3.y - place0.y))
    .toBeLessThan(15);
  const storedAfter = await page.evaluate(() =>
    Object.keys(localStorage).filter((k) => k.startsWith("rx-wf-layout:")));
  expect(storedAfter.length).toBe(0);

  // DAG mode nodes draggable too.
  await page.getByRole("button", { name: "DAG", exact: true }).click();
  const dagNode = diagram.locator('[data-node="t:complete"]');
  await expect(dagNode).toBeVisible();
  const dag0 = await rel(diagram, dagNode);
  await dragNode(dagNode, -55, 45);
  const dag1 = await rel(diagram, dagNode);
  expect(Math.hypot(dag1.x - dag0.x, dag1.y - dag0.y)).toBeGreaterThan(25);
  await page.screenshot({ path: "test-results/workflow-draggable.png" });
});

test("workflow drag past edge: bounded, never blanks, fit recovers", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });
  await openDialog(page, "Workflow");
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  const done = diagram.locator('[data-node="p:done"]');
  const prompt = diagram.locator('[data-node="t:prompt"]');
  await expect(done).toBeVisible({ timeout: 15_000 });
  await expect(prompt).toBeVisible();
  await page.waitForTimeout(400); // settle initial fitView/measure

  const flow = (await diagram.locator(".rx-workflow-flow").boundingBox())!;
  const viewportTx = () => page.evaluate(() => {
    const el = document.querySelector(
      '[data-slot="workflow-diagram"] .react-flow__viewport') as HTMLElement;
    const m = /translate\(([-\d.]+)px,\s*([-\d.]+)px\)\s*scale\(([-\d.]+)\)/
      .exec(el.style.transform);
    return m ? { x: Number(m[1]), y: Number(m[2]), zoom: Number(m[3]) } : null;
  });
  const tx0 = (await viewportTx())!;

  // rAF sampler: a blank diagram = a frame with no node both
  // visibility:visible and intersecting the flow pane (poll re-render
  // / measured-reset flicker), or most nodes hidden at once.
  await page.evaluate(() => {
    const w = window as any;
    w.__wfDrag = { frames: 0, blankFrames: 0, mostlyHiddenFrames: 0,
      minVisible: Number.POSITIVE_INFINITY, stop: false };
    const tick = () => {
      const s = w.__wfDrag;
      if (s.stop) return;
      const pane = document.querySelector(
        '[data-slot="workflow-diagram"] .rx-workflow-flow');
      const nodes = document.querySelectorAll(
        '[data-slot="workflow-diagram"] .react-flow__node');
      if (pane && nodes.length) {
        const pr = pane.getBoundingClientRect();
        let visible = 0, hidden = 0;
        nodes.forEach((n) => {
          const r = n.getBoundingClientRect();
          if (getComputedStyle(n).visibility === "hidden") hidden++;
          else if (r.right > pr.left && r.left < pr.right
            && r.bottom > pr.top && r.top < pr.bottom) visible++;
        });
        s.frames++;
        if (visible === 0) s.blankFrames++;
        if (hidden > nodes.length / 2) s.mostlyHiddenFrames++;
        s.minVisible = Math.min(s.minVisible, visible);
      }
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });

  // Drag p:done to/past the right border and HOLD there across a
  // full 4s poll cycle: auto-pan must stay gentle and bounded, the
  // poll must not blank/remount the diagram mid-drag.
  const box = (await done.boundingBox())!;
  const cx = box.x + box.width / 2, cy = box.y + box.height / 2;
  await page.mouse.move(cx, cy);
  await page.waitForTimeout(300);
  await page.mouse.down();
  await page.mouse.move(flow.x + flow.width - 6, cy, { steps: 12 });
  await page.waitForTimeout(4_300);
  // Still dragging: diagram must not be blank right now either.
  await expect(prompt).toBeAttached();
  const midVisible = await page.evaluate(() => {
    const pane = document.querySelector(
      '[data-slot="workflow-diagram"] .rx-workflow-flow')!;
    const pr = pane.getBoundingClientRect();
    return [...document.querySelectorAll(
      '[data-slot="workflow-diagram"] .react-flow__node')]
      .filter((n) => {
        const r = n.getBoundingClientRect();
        return getComputedStyle(n).visibility !== "hidden"
          && r.right > pr.left && r.left < pr.right
          && r.bottom > pr.top && r.top < pr.bottom;
      }).length;
  });
  expect(midVisible).toBeGreaterThan(0);
  await page.mouse.move(flow.x + flow.width + 30, cy + 40, { steps: 4 });
  await page.waitForTimeout(300);
  await page.mouse.up();
  await page.waitForTimeout(400);

  const sample = await page.evaluate(() => {
    const w = window as any;
    w.__wfDrag.stop = true;
    return w.__wfDrag;
  });
  expect(sample.frames).toBeGreaterThan(60);
  expect(sample.blankFrames).toBe(0);
  expect(sample.mostlyHiddenFrames).toBe(0);
  expect(sample.minVisible).toBeGreaterThan(0);

  // Displacement bounded: viewport pan and dragged node stay within
  // hundreds of px, not thousands; persisted position likewise.
  const tx1 = (await viewportTx())!;
  expect(Math.abs(tx1.x - tx0.x)).toBeLessThan(1_000);
  expect(Math.abs(tx1.y - tx0.y)).toBeLessThan(1_000);
  const doneBox = (await done.boundingBox())!;
  expect(doneBox.x).toBeGreaterThan(flow.x - 700);
  expect(doneBox.x).toBeLessThan(flow.x + flow.width + 700);
  const stored = await page.evaluate(() =>
    Object.entries(localStorage)
      .filter(([k]) => k.startsWith("rx-wf-layout:"))
      .flatMap(([, v]) => Object.values(JSON.parse(v)) as any[]));
  expect(stored.length).toBeGreaterThan(0);
  for (const pos of stored) {
    expect(Math.abs(pos.x)).toBeLessThan(2_600);
    expect(Math.abs(pos.y)).toBeLessThan(2_600);
  }

  // Other nodes recoverable in one fit-view click.
  await diagram.locator(".react-flow__controls-fitview").click();
  await page.waitForTimeout(500);
  for (const loc of [done, prompt]) {
    const b = (await loc.boundingBox())!;
    expect(b.x + b.width).toBeGreaterThan(flow.x);
    expect(b.x).toBeLessThan(flow.x + flow.width);
    expect(b.y + b.height).toBeGreaterThan(flow.y);
    expect(b.y).toBeLessThan(flow.y + flow.height);
  }
  await page.screenshot({ path: "test-results/workflow-drag-stable.png" });
});

test("dialog chrome: maximise/restore, visible close, workflow controls in title bar", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/)).toBeVisible({ timeout: 15_000 });

  const wf = await openDialog(page, "Workflow");
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await expect(diagram.locator('[data-node="p:done"]')).toBeVisible({ timeout: 15_000 });
  // No wasted body rows: no Hide/Reset/Expand buttons anywhere.
  for (const name of ["Hide diagram", "Reset layout", "Expand diagram"]) {
    await expect(page.getByRole("button", { name })).toHaveCount(0);
  }
  // Toggles are compact segmented controls in the title bar,
  // left of maximise/close.
  const titlebar = wf.locator(".rx-popup-titlebar");
  for (const name of ["Petri net", "DAG", "Run level", "Tool level"]) {
    await expect(titlebar.getByRole("button", { name })).toBeVisible();
  }
  const toolBtn = titlebar.getByRole("button", { name: "Tool level" });
  const maxBtn = titlebar.getByRole("button", { name: "Maximise Workflow" });
  const closeBtn = titlebar.getByRole("button", { name: "Close Workflow" });
  expect((await toolBtn.boundingBox())!.x)
    .toBeLessThan((await maxBtn.boundingBox())!.x);
  expect((await maxBtn.boundingBox())!.x)
    .toBeLessThan((await closeBtn.boundingBox())!.x);
  // Close is plainly visible: 28px borderless icon button, same
  // size/style as header icons (LI 2026-12-25), standard on Linux.
  await expect(wf).toHaveAttribute("data-window-controls", "standard");
  const closeBox = (await closeBtn.boundingBox())!;
  expect(closeBox.width).toBeGreaterThanOrEqual(28);
  expect(closeBox.height).toBeGreaterThanOrEqual(28);
  await expect(closeBtn).toBeVisible();
  // Auto-layout tiny icon sits in the xyflow zoom toolbar.
  await expect(diagram.locator(".react-flow__controls")
    .getByRole("button", { name: "Auto-layout" })).toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-dialog-chrome-2026-12-24.png" });

  // Maximise fills below the header; restore returns prior geometry.
  const before = (await wf.boundingBox())!;
  await maxBtn.click();
  await expect(wf).toHaveAttribute("data-maximised", "true");
  const maxed = (await wf.boundingBox())!;
  expect(maxed.width).toBeGreaterThan(1200);
  expect(maxed.height).toBeGreaterThan(800);
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  await expect(wf).not.toHaveAttribute("data-maximised", "true");
  const restored = (await wf.boundingBox())!;
  expect(Math.abs(restored.width - before.width)).toBeLessThan(2);
  expect(Math.abs(restored.x - before.x)).toBeLessThan(2);

  // Narrow: title-bar controls fit without overflowing the dialog.
  await page.setViewportSize({ width: 420, height: 800 });
  await toolBtn.click();
  await expect(titlebar.getByRole("button", { name: "Concise" }))
    .toBeVisible();
  const fits = await titlebar.evaluate(
    (el) => el.scrollWidth <= el.clientWidth + 1);
  expect(fits).toBe(true);
  const wfBox = (await wf.boundingBox())!;
  expect(wfBox.x + wfBox.width).toBeLessThanOrEqual(421);
  await closeBtn.click();
  await expect(wf).toBeHidden();
});

test("window controls: mac traffic lights left, standard right", async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 800 });
  await login(page, "/?windowControls=mac");
  const dlg = page.getByRole("dialog", { name: "Conversations", exact: true });
  if (!(await dlg.isVisible().catch(() => false))) {
    await openDialog(page, "Conversations");
  }
  await expect(dlg).toHaveAttribute("data-window-controls", "mac");
  const bar = dlg.locator(".rx-popup-titlebar");
  const close = bar.getByRole("button", { name: "Close Conversations" });
  const minimise = bar.getByRole("button", { name: "Minimise Conversations" });
  const maximise = bar.getByRole("button", { name: "Maximise Conversations" });
  const title = bar.locator(".rx-popup-title");
  // Native order close/minimise/maximise, all left of the title.
  expect((await close.boundingBox())!.x)
    .toBeLessThan((await minimise.boundingBox())!.x);
  expect((await minimise.boundingBox())!.x)
    .toBeLessThan((await maximise.boundingBox())!.x);
  expect((await maximise.boundingBox())!.x)
    .toBeLessThan((await title.boundingBox())!.x);
  // Traffic-light dots carry the native colours.
  await expect(close.locator(".rx-traffic-dot")).toHaveCSS(
    "background-color", "rgb(255, 95, 87)");
  await expect(minimise.locator(".rx-traffic-dot")).toHaveCSS(
    "background-color", "rgb(254, 188, 46)");
  await expect(maximise.locator(".rx-traffic-dot")).toHaveCSS(
    "background-color", "rgb(40, 200, 64)");
  // Controls still work: maximise/restore, minimise/expand, close.
  await maximise.click();
  await expect(dlg).toHaveAttribute("data-maximised", "true");
  // Maximised: title bar hidden, restore lives in the header tab.
  await page.getByRole("button", { name: "Restore Conversations" }).click();
  await minimise.click();
  await expect(dlg).toHaveAttribute("data-minimised", "true");
  await bar.getByRole("button", { name: "Expand Conversations" }).click();
  await close.click();
  await expect(dlg).toBeHidden();
});

// ---------- Wave A ----------

async function reconnect(page: import("@playwright/test").Page) {
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder(/Send a message/))
    .toBeVisible({ timeout: 15_000 });
}

test("A1: reload mid-stream reattaches, parts complete exactly once", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("stream please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Stream part one/)).toBeVisible({ timeout: 15_000 });
  // Reload while the run is still streaming server-side.
  await reconnect(page);
  await expect(page.getByText(/Stream part two/)).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(/Stream part one/)).toHaveCount(1);
  await expect(page.getByText(/Stream part two/)).toHaveCount(1);
  await expect(page.getByText("Stream step").first()).toBeVisible();
});

test("A1: reload while parked on approval restores the card", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await reconnect(page);
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 20_000 });
  await page.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText(/Permission granted/)).toHaveCount(1);
});

test("A3: user rename wins over agent title across runs", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("title probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  const conv = await openDialog(page, "Conversations");
  await conv.getByRole("button", { name: "Refresh list" }).click();
  await conv.locator(".rx-thread-title").first().dblclick();
  const editor = page.getByLabel("Conversation name").last();
  await editor.fill("My renamed thread");
  await page.keyboard.press("Enter");
  await expect(page.locator(".rx-conv-name")).toHaveText("My renamed thread");
  await closeDialog(page, "Conversations");
  // Next run emits a fresh agent session_info title; user title stays.
  await page.getByPlaceholder(/Send a message/).fill("second prompt");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/You said: second prompt/))
    .toBeVisible({ timeout: 15_000 });
  await expect(page.locator(".rx-conv-name")).toHaveText("My renamed thread");
  const conv2 = await openDialog(page, "Conversations");
  await conv2.getByRole("button", { name: "Refresh list" }).click();
  await expect(conv2.locator(".rx-thread-title").first())
    .toHaveText("My renamed thread");
});

test("A5: image+file attachments reach agent as blocks, render back", async ({ page }) => {
  await login(page);
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=",
    "base64");
  for (const file of [
    { name: "notes.txt", mimeType: "text/plain", buffer: Buffer.from("hello attachment") },
    { name: "pic.png", mimeType: "image/png", buffer: png },
  ]) {
    const chooserPromise = page.waitForEvent("filechooser");
    await page.getByRole("button", { name: "Attach file" }).click();
    await (await chooserPromise).setFiles(file);
    await expect(page.locator(".rx-attachment", { hasText: file.name }))
      .toBeVisible();
  }
  await page.getByPlaceholder(/Send a message/).fill("look at these");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Received content blocks:/))
    .toBeVisible({ timeout: 15_000 });
  const echo = await page.getByText(/Received content blocks:/).textContent();
  expect(echo).toContain("image");
  expect(echo).toContain("resource");
  // Render back in the user bubble (live attachment chips).
  await expect(page.locator(".rx-bubble-user .rx-attachment-sent",
    { hasText: "notes.txt" })).toBeVisible();
  await expect(page.locator(".rx-bubble-user .rx-attachment-sent",
    { hasText: "pic.png" })).toBeVisible();
  // And after reload (persisted user parts).
  await reconnect(page);
  await expect(page.locator(".rx-bubble-user .rx-file-part").last())
    .toContainText("notes.txt", { timeout: 15_000 });
  await expect(page.locator(".rx-bubble-user img.rx-image-part"))
    .toHaveCount(1);
});

test("A6: approvals queue across conversations resumes only decided run", async ({ page }) => {
  await login(page);
  const conv1 = await page.evaluate(
    () => localStorage.getItem("raxor-conversation"));
  await page.getByPlaceholder(/Send a message/).fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  // Park a second conversation.
  await page.getByRole("button", { name: "New conversation", exact: true }).click();
  await page.getByPlaceholder(/Send a message/).fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  // Queue shows both; decide the older (non-current) one from queue.
  const queue = await openDialog(page, "Approvals queue");
  const rows = queue.locator('[data-slot="queue-approval"]');
  await expect(rows).toHaveCount(2, { timeout: 15_000 });
  await rows.filter({ hasNotText: "this conversation" })
    .getByRole("button", { name: "Allow Once" }).click();
  await expect(rows).toHaveCount(1, { timeout: 20_000 });
  await closeDialog(page, "Approvals queue");
  // Current conversation still parked: decide in thread.
  await page.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
  // The queue-decided conversation completed server-side and
  // hydrates with the continuation when opened.
  await page.evaluate((id) => localStorage.setItem("raxor-conversation", id!), conv1);
  await reconnect(page);
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});

test("A7: subagent approval standalone by task card, not duplicated", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/)
    .fill("subagent permission please");
  await page.getByRole("button", { name: "Send" }).click();
  const taskCard = page.locator('[data-slot="task-card"]');
  await expect(taskCard).toBeVisible({ timeout: 15_000 });
  const inCard = page.getByLabel("Subagents")
    .locator('[data-slot="subagent-approval"]');
  await expect(inCard.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  // Exactly one approval card on the page (no main-thread duplicate).
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toHaveCount(1);
  await inCard.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});

test("diagram click scrolls history to element + highlights (tool + guard)", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 760 });
  await login(page);
  const send = async (text: string) => {
    await page.getByPlaceholder(/Send a message/).fill(text);
    await page.getByRole("button", { name: "Send" }).click();
  };
  // Build a history taller than the viewport so scrolling is real.
  for (let i = 0; i < 3; i++) {
    await send("hi tool scroll probe");
    await expect(page.getByText(/Tool finished/).last())
      .toBeVisible({ timeout: 15_000 });
  }
  await send("permission please");
  const approvalCard = page.getByRole("alertdialog", { name: "Approval required" });
  await expect(approvalCard).toBeVisible({ timeout: 15_000 });
  await expect(approvalCard).toHaveAttribute("data-rx-anchor", /^approval:/);

  const wf = await openDialog(page, "Workflow");
  await page.getByRole("button", { name: "Tool level" }).click();
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await expect(diagram.locator('[data-node^="t:approve:"]').first())
    .toBeVisible({ timeout: 15_000 });
  // Scroll history to the top: the tool steps are out of view.
  await page.locator(".rx-viewport").evaluate((el) => { el.scrollTop = 0; });
  await page.waitForTimeout(200);

  const inViewport = async (loc: import("@playwright/test").Locator) =>
    loc.evaluate((el) => {
      const r = el.getBoundingClientRect();
      return r.bottom > 0 && r.top < window.innerHeight
        && r.right > 0 && r.left < window.innerWidth;
    });

  // Side-effect node (latest prompt unit by default): scrolls +
  // highlights its grouped step(s).
  await diagram.locator('[data-node^="t:"]').filter({ hasText: "side-effect" })
    .first().click();
  const highlightedSteps = page.locator(
    '.rx-viewport [data-slot="tool-timeline-step"].rx-anchor-highlight');
  await expect(highlightedSteps.first()).toBeAttached({ timeout: 10_000 });
  expect(await highlightedSteps.count()).toBeGreaterThanOrEqual(1);
  await expect.poll(() => inViewport(highlightedSteps.first()),
    { timeout: 10_000 }).toBe(true);
  await expect(diagram.locator(".rx-workflow-detail")).toHaveCount(0);
  await expect(wf).toBeVisible(); // dialog stays open

  // Guard node: approval card highlighted in history.
  await diagram.locator('[data-node^="t:approve:"]').first().click();
  await expect(approvalCard).toHaveClass(/rx-anchor-highlight/,
    { timeout: 10_000 });
  await expect.poll(() => inViewport(approvalCard),
    { timeout: 10_000 }).toBe(true);
  await expect(wf).toBeVisible();

  // Minimise collapses to title bar (history visible), expand restores.
  await page.getByRole("button", { name: "Minimise Workflow" }).click();
  await expect(wf).toHaveAttribute("data-minimised", "true");
  expect((await wf.boundingBox())!.height).toBeLessThan(80);
  await expect(approvalCard).toBeVisible();
  await page.getByRole("button", { name: "Expand Workflow" }).click();
  await expect(wf).not.toHaveAttribute("data-minimised", "true");
  await expect(diagram).toBeVisible();
  // Approval still decidable after navigation.
  await page.getByRole("button", { name: "Minimise Workflow" }).click();
  await approvalCard.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});

test("B2: syntax highlighting lazy, themed, plain fallback", async ({ page }) => {
  await page.goto("/?theme=dark");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  await page.getByPlaceholder(/Send a message/).fill("code sample please");
  await page.getByRole("button", { name: "Send" }).click();
  const rust = page.locator('.rx-code-block[data-language="rust"]');
  await expect(rust).toBeVisible({ timeout: 15_000 });
  await expect(rust).toHaveAttribute("data-highlighted", "true", { timeout: 15_000 });
  await expect(rust.locator(".hljs-keyword").first()).toBeVisible();
  await expect(rust).toContainText("fn main()");
  // Unknown language: plain-text fallback, no highlight attr.
  const unknown = page.locator('.rx-code-block[data-language="nosuchlang"]');
  await expect(unknown).toContainText("plain fallback text");
  await expect(unknown).not.toHaveAttribute("data-highlighted", "true");
  await page.screenshot({ path: "test-results/b2-highlight-dark.png" });
  await page.getByRole("button", { name: "Toggle theme" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(rust.locator(".hljs-keyword").first()).toBeVisible();
  await page.screenshot({ path: "test-results/b2-highlight-light.png" });
  // Terminal block in tool detail is highlighted as bash.
  await page.getByPlaceholder(/Send a message/).fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Tool finished/).last()).toBeVisible({ timeout: 15_000 });
  const step = page.locator("details.rx-tool-step").first();
  await step.locator("> summary").click();
  await expect(step.locator('.rx-terminal .rx-code-block[data-language="bash"]'))
    .toBeAttached();
});

test("B4: embedded half-width container contains dialogs", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 860 });
  await page.goto("/?embed=half");
  const embed = page.locator('[data-embed="half"]');
  const embedBox = (await embed.boundingBox())!;
  expect(embedBox.width).toBeLessThanOrEqual(641);
  expect(embedBox.x).toBeGreaterThanOrEqual(639);
  // Connection dialog opens inside the container, not the viewport.
  const conn = page.getByRole("dialog", { name: "ACP service", exact: true });
  await expect(conn).toBeVisible();
  const within = async (loc: import("@playwright/test").Locator) => {
    const b = (await loc.boundingBox())!;
    const c = (await embed.boundingBox())!;
    return b.x >= c.x - 1 && b.y >= c.y - 1
      && b.x + b.width <= c.x + c.width + 1
      && b.y + b.height <= c.y + c.height + 1;
  };
  expect(await within(conn)).toBe(true);
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible({ timeout: 15_000 });
  // Workflow dialog (default 780 wide) clamps to the 640 container;
  // dragging it far right/down cannot escape.
  const wf = await openDialog(page, "Workflow");
  expect(await within(wf)).toBe(true);
  const tb = (await wf.locator(".rx-popup-titlebar").boundingBox())!;
  await page.mouse.move(tb.x + 60, tb.y + 14);
  await page.mouse.down();
  await page.mouse.move(1270, 840, { steps: 12 });
  await page.mouse.up();
  await page.waitForTimeout(200);
  expect(await within(wf)).toBe(true);
  // Maximise fills the container, not the viewport.
  await page.getByRole("button", { name: "Maximise Workflow" }).click();
  const maxed = (await wf.boundingBox())!;
  expect(maxed.width).toBeLessThanOrEqual(embedBox.width);
  expect(await within(wf)).toBe(true);
  await page.getByRole("button", { name: "Restore Workflow" }).click();
  // Shrinking the window keeps it inside the (now smaller) container.
  await page.setViewportSize({ width: 900, height: 700 });
  await page.waitForTimeout(400);
  expect(await within(wf)).toBe(true);
});

test("B5/B9/B10: model selector persists, timestamps/separators, slash hint", async ({ page }) => {
  await login(page);
  // B5: model selector round-trips + persists per conversation/profile.
  const model = page.getByLabel("Model");
  await expect(model).toBeVisible({ timeout: 15_000 });
  await model.selectOption("fake-2");
  await expect(model).toHaveValue("fake-2", { timeout: 10_000 });
  const persisted = await page.evaluate(() =>
    Object.entries(localStorage).filter(([k]) => k.startsWith("raxor-model:")));
  expect(persisted.length).toBeGreaterThan(0);
  expect(persisted[0][1]).toBe("fake-2");
  await expect(page.locator('[data-slot="model-selector"]')).toBeVisible();

  // Agent commands arrive with the first prompt's session updates.
  await page.getByPlaceholder(/Send a message/).fill("seed commands");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  // B10: slash hint placeholder selected + replaceable by typing.
  const input = page.getByPlaceholder(/Send a message/);
  await input.click();
  await input.pressSequentially("/");
  await expect(page.getByText("/compact")).toBeVisible({ timeout: 10_000 });
  await page.getByText("/compact").click();
  await expect(input).toHaveValue("/compact <focus instructions>",
    { timeout: 10_000 });
  await page.keyboard.type("keep decisions");
  await expect(input).toHaveValue("/compact keep decisions");
  await input.fill("");

  // B9 seeded history: two days via REST import timestamps.
  const convId = `b9-${Date.now()}`;
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  await fetch(`${BASE}/api/v1/conversations`, { method: "POST", headers,
    body: JSON.stringify({ id: convId, title: "B9 seeded" }) });
  const yesterday = new Date(Date.now() - 86400000).toISOString();
  const today = new Date().toISOString();
  for (const [seq, role, text, at] of [
    [1, "user", "yesterday question", yesterday],
    [2, "assistant", "yesterday answer", yesterday],
    [3, "user", "today question", today],
    [4, "assistant", "today answer", today],
  ] as const) {
    const r = await fetch(`${BASE}/api/v1/messages`, { method: "POST", headers,
      body: JSON.stringify({ conversation_id: convId, role, sequence: seq,
        created_at: at, content: { text },
        parts: [{ type: "text", text }] }) });
    expect(r.ok).toBe(true);
  }
  await page.evaluate((id) => localStorage.setItem("raxor-conversation", id), convId);
  await reconnect(page);
  await expect(page.getByText("yesterday answer")).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(".rx-day-separator")).toHaveCount(2);
  await expect(page.locator(".rx-day-separator").first()).toContainText("Yesterday");
  await expect(page.locator(".rx-day-separator").last()).toContainText("Today");
  await expect(page.locator(".rx-msg-time").first()).toBeVisible();
  // Live run then reload: elapsed from run timing in footer.
  await page.getByPlaceholder(/Send a message/).fill("timing probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  await reconnect(page);
  await expect(page.locator(".rx-msg-elapsed").last())
    .toBeVisible({ timeout: 15_000 });
});

test("D1/D2: trace waterfall + run inspector replay (read-only)", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("hi tool trace probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Tool finished/).last()).toBeVisible({ timeout: 15_000 });
  const runs = await openDialog(page, "Runs");
  await runs.getByRole("button", { name: /^Inspect run/ }).first().click();
  const inspector = runs.locator('[data-slot="run-inspector"]');
  await expect(inspector).toBeVisible({ timeout: 15_000 });
  const trace = inspector.locator('[data-slot="trace-waterfall"]');
  await expect(trace).toBeVisible();
  await expect(trace.locator('[data-span-kind="run"]')).toHaveCount(1);
  await expect(trace.locator('[data-span-kind="tool"]').first()).toBeVisible();
  await expect(trace.locator('[data-span-kind="text"]').first()).toBeVisible();
  // Replay reconstructs the same parts, read-only (no send/decide).
  const replay = inspector.locator('[data-slot="run-replay"]');
  await expect(replay).toContainText("Tool finished");
  await expect(replay.locator('[data-slot="tool-timeline-step"]').first())
    .toBeVisible();
  await expect(replay.getByRole("button", { name: "Allow Once" })).toHaveCount(0);
  // Cursor to 0 empties replay; back to max restores.
  const cursor = inspector.getByLabel("Replay event cursor");
  const max = Number(await cursor.getAttribute("max"));
  expect(max).toBeGreaterThan(3);
  await cursor.fill("0");
  await expect(replay).toContainText("No replayable parts");
  await cursor.fill(String(max));
  await expect(replay).toContainText("Tool finished");
  // Event log inspectable.
  await inspector.locator(".rx-event-log > summary").click();
  await expect(inspector.locator(".rx-event-log")).toContainText("RUN_STARTED");
  await page.screenshot({ path: "test-results/d1-trace.png" });
});

test("D3: effects/leases ops panel resolves unknown effect", async ({ page }) => {
  await login(page);
  const suffix = Math.random().toString(36).slice(2, 8);
  const eff = await fetch(`${BASE}/api/v1/workflow-effects`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: JSON.stringify({ idempotency_key: `pw-${suffix}`, status: "unknown",
      transition_id: "tool" }),
  });
  expect(eff.ok).toBeTruthy();
  const lease = await fetch(`${BASE}/api/v1/workflow-leases`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: JSON.stringify({ token_id: `tok-${suffix}`, transition_id: "tool",
      owner_id: "pw-worker", lease_expires_at: "2999-01-01T00:00:00Z" }),
  });
  expect(lease.ok).toBeTruthy();
  const ops = await openDialog(page, "Effects & leases");
  // Row headline is the transition key; full idempotency key is the title.
  const row = ops.locator('[data-slot="effect-row"]')
    .filter({ has: page.locator(`code[title="pw-${suffix}"]`) });
  await expect(row).toContainText("unknown");
  await expect(ops.locator('[data-slot="lease-row"]', { hasText: `tok-${suffix}` }))
    .toContainText("pw-worker");
  await ops.getByLabel("Resolution note").fill("provider confirmed");
  await row.getByRole("button", { name: "Mark succeeded" }).click();
  await expect(row).toContainText("succeeded", { timeout: 15_000 });
  await expect(row).toContainText("provider confirmed");
  await page.screenshot({ path: "test-results/d3-ops.png" });
});

test("petri export/import: self-contained JSON renders after switch", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder(/Send a message/).fill("hi tool export probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Hello from fake ACP agent/).last())
    .toBeVisible({ timeout: 15_000 });
  const dlg = await openDialog(page, "Workflow");
  await dlg.getByRole("button", { name: "Tool level" }).click();
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  await expect(diagram.locator(".react-flow__node").first())
    .toBeVisible({ timeout: 15_000 });
  const snapshot = async () => ({
    nodes: await diagram.locator(".react-flow__node").count(),
    edges: await diagram.locator(".react-flow__edge").count(),
    labels: (await diagram.locator(
      ".rx-wf-place-label, .rx-wf-transition-label").allTextContents())
      .map((s) => s.trim()).sort(),
  });
  const before = await snapshot();
  expect(before.nodes).toBeGreaterThan(3);
  const flowBox = (await diagram.locator(".rx-workflow-flow")
    .boundingBox())!;
  const nodeBox = (await diagram.locator(".react-flow__node").first()
    .boundingBox())!;
  const relBefore = { x: nodeBox.x - flowBox.x, y: nodeBox.y - flowBox.y };

  // Export downloads versioned self-contained JSON.
  const downloadPromise = page.waitForEvent("download");
  await diagram.getByRole("button", { name: "Export diagram JSON" }).click();
  const download = await downloadPromise;
  const exportPath = "test-results/petri-export.json";
  await download.saveAs(exportPath);
  await expect(dlg.locator('[data-slot="workflow-export-status"]'))
    .toContainText("Exported");
  const exported = JSON.parse(readFileSync(exportPath, "utf8"));
  expect(exported.schema).toBe("raxor.petri-export/v1");
  expect(exported.net.places.length + exported.net.transitions.length)
    .toBe(before.nodes);
  expect(exported.history.parts.length).toBeGreaterThan(0);
  expect(exported.history.messages.length).toBeGreaterThan(0);
  expect(Object.keys(exported.positions).length).toBe(before.nodes);
  expect(JSON.stringify(exported)).not.toContain(token);

  // Switch to a fresh conversation (original no longer attached),
  // then import: same visuals from the file alone.
  await page.getByRole("button", { name: "New conversation", exact: true })
    .click();
  await page.waitForTimeout(600);
  await dlg.locator('input[type="file"]').setInputFiles(exportPath);
  await expect(dlg.locator("[data-slot=\"workflow-import-banner\"]"))
    .toContainText("Imported snapshot — conversation not attached",
      { timeout: 15_000 });
  await expect(diagram.locator(".react-flow__node"))
    .toHaveCount(before.nodes);
  const after = await snapshot();
  expect(after.edges).toBe(before.edges);
  expect(after.labels).toEqual(before.labels);
  // Flow-coordinate positions are exact (screen fit may rescale
  // when the import banner shrinks the flow height).
  const transforms = await diagram.locator(".react-flow__node")
    .evaluateAll((els) => els.map((el) => {
      const m = /translate\((-?[\d.]+)px,\s*(-?[\d.]+)px\)/
        .exec((el as HTMLElement).style.transform);
      return m ? [Number(m[1]), Number(m[2])] : null;
    }));
  for (const pos of Object.values(exported.positions) as any[]) {
    expect(transforms.some((t: any) => t
      && Math.abs(t[0] - pos.x) < 1 && Math.abs(t[1] - pos.y) < 1))
      .toBeTruthy();
  }
  void relBefore;

  // Click detail resolves from embedded history, not the chat.
  await diagram.locator(".rx-wf-transition").first().click();
  await expect(diagram.locator('[data-slot="workflow-imported-detail"]'))
    .toBeVisible();
  await page.screenshot({ path: "test-results/petri-export.png" });

  // Invalid file: human-readable error, snapshot stays.
  await dlg.locator('input[type="file"]').setInputFiles({
    name: "bad.json", mimeType: "application/json",
    buffer: Buffer.from(JSON.stringify({ schema: "nope/v9" })),
  });
  await expect(dlg.locator("[data-slot=\"workflow-import-error\"]"))
    .toContainText("Unsupported schema");
  await expect(diagram.locator(".react-flow__node"))
    .toHaveCount(before.nodes);

  // Exit import returns to the live (empty) conversation net.
  await dlg.getByRole("button", { name: "Exit import" }).click();
  await expect(dlg.locator("[data-slot=\"workflow-import-banner\"]"))
    .toHaveCount(0);
});

test("B1: queue while streaming, cancel queued, auto-send in order", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("stream please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Stream part one.")).toBeVisible({ timeout: 15_000 });
  // While streaming: Queue (not Send) + Stop both offered; no steer.
  // Discoverability (LI 2026-12-25): visible "Queue" label on the
  // pill + placeholder hint, not tooltip-only.
  const queueBtn = page.getByRole("button", { name: "Queue message" });
  await expect(queueBtn).toBeVisible();
  await expect(queueBtn).toContainText("Queue");
  await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();
  const input = page.getByPlaceholder("Queue a follow-up… (sends when run finishes)");
  await expect(input).toBeVisible();
  await input.fill("queued one");
  await input.press("Enter");
  await input.fill("queued two");
  await page.getByRole("button", { name: "Queue message" }).click();
  await input.fill("queued three");
  await page.getByRole("button", { name: "Queue message" }).click();
  const chips = page.locator('[data-slot="queued-message"]');
  await expect(chips).toHaveCount(3);
  await expect(chips.nth(0)).toContainText("queued one");
  await expect(chips.nth(1)).toContainText("queued two");
  await expect(chips.nth(2)).toContainText("queued three");
  // Draft in the box so the Queue pill renders enabled in the shot.
  await input.fill("queued four — draft");
  await expect(queueBtn).toBeEnabled();
  await page.screenshot({
    path: "../../your_files/raxor-queue-composer-2026-12-25.png",
  });
  // Cancel the middle one; the rest keep their order.
  await chips.nth(1).getByRole("button", { name: "Cancel queued message" }).click();
  await expect(chips).toHaveCount(2);
  await expect(page.getByText("Stream part two.")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("You said: queued one")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("You said: queued three")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("queued two")).toHaveCount(0);
  await expect(chips).toHaveCount(0);
  const userTexts = await page.locator(".rx-bubble-user").allTextContents();
  const oneAt = userTexts.findIndex((t) => t.includes("queued one"));
  const threeAt = userTexts.findIndex((t) => t.includes("queued three"));
  expect(oneAt).toBeGreaterThanOrEqual(0);
  expect(threeAt).toBeGreaterThan(oneAt);
});

test("B1: Stop cancels the run and drains queued messages in order", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("stream please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Stream part one.")).toBeVisible({ timeout: 15_000 });
  const input = page.getByPlaceholder("Queue a follow-up… (sends when run finishes)");
  await input.fill("after stop one");
  await page.getByRole("button", { name: "Queue message" }).click();
  await input.fill("after stop two");
  await page.getByRole("button", { name: "Queue message" }).click();
  const chips = page.locator('[data-slot="queued-message"]');
  await expect(chips).toHaveCount(2);
  // Stop must not strand the queue (upstream pauses it on cancel):
  // the head sends once the cancelled run settles, then the next,
  // and the chips clear as each dispatch happens.
  await page.getByRole("button", { name: "Stop" }).click();
  await expect(page.getByText("You said: after stop one"))
    .toBeVisible({ timeout: 20_000 });
  await expect(page.getByText("You said: after stop two"))
    .toBeVisible({ timeout: 20_000 });
  await expect(chips).toHaveCount(0);
  // No sacrificial/duplicate message was sent to re-arm the queue:
  // exactly the stream prompt + the two queued messages render.
  // (Not asserted: "Stream part two." absence — the server-side
  // cancel currently lets the cancelled ACP stream's remaining
  // events leak into the next run's message; that is server
  // cancel semantics, not the client queue drain tested here.)
  await expect(page.locator(".rx-bubble-user")).toHaveCount(3);
  const userTexts = await page.locator(".rx-bubble-user").allTextContents();
  expect(userTexts.filter((t) => t.includes("after stop one"))).toHaveLength(1);
  expect(userTexts.filter((t) => t.includes("after stop two"))).toHaveLength(1);
  const oneAt = userTexts.findIndex((t) => t.includes("after stop one"));
  const twoAt = userTexts.findIndex((t) => t.includes("after stop two"));
  expect(oneAt).toBeGreaterThanOrEqual(0);
  expect(twoAt).toBeGreaterThan(oneAt);
  await page.screenshot({
    path: "../../your_files/raxor-cancel-queue-2026-12-27.png",
  });
});

test("B3: LaTeX math lazy assistant-only, currency + raw HTML sanitized", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("math sample $y^2$");
  await page.getByRole("button", { name: "Send" }).click();
  const assistant = page.locator(".rx-bubble-assistant").last();
  // Inline + block KaTeX render (lazy chunk loads on first math).
  await expect(assistant.locator(".katex")).toHaveCount(2, { timeout: 15_000 });
  await expect(assistant.locator(".katex-display")).toHaveCount(1);
  await expect(assistant).toContainText("Costs $5 and $10 total.");
  // Raw HTML stays inert: no script/img elements from agent text.
  await expect(assistant.locator("script")).toHaveCount(0);
  await expect(assistant.locator("img")).toHaveCount(0);
  // Assistant-only: the user's own $y^2$ is not reinterpreted.
  const user = page.locator(".rx-bubble-user").last();
  await expect(user).toContainText("$y^2$");
  await expect(user.locator(".katex")).toHaveCount(0);
});

test("TeX delimiters in reasoning+text, pills + context label", async ({ page }) => {
  await login(page);
  // Composer pills present (mode/model/effort from fake config) and
  // context ring labelled, not a bare "~277".
  await expect(page.getByLabel("Agent mode")).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="model-selector"]')).toBeVisible();
  await expect(page.locator('[data-slot="config-fallback"]')).toHaveCount(0);
  await expect(page.locator(".rx-context-label")).toContainText("Context");
  await page.getByPlaceholder("Send a message…").fill("speed formula please");
  await page.getByRole("button", { name: "Send" }).click();
  const assistant = page.locator(".rx-bubble-assistant").last();
  // Reasoning (open while streaming, may collapse after) + final
  // text: \[…\] display + \(…\) inline both render via KaTeX.
  const reasoning = assistant.locator('[data-slot="reasoning-text"]');
  await expect(reasoning.locator(".katex-display")).toHaveCount(1,
    { timeout: 15_000 });
  await expect(reasoning.locator(".katex")).toHaveCount(3);
  await expect(assistant.locator(".katex-display")).toHaveCount(2);
  // Visible text only: KaTeX MathML annotations carry TeX source.
  const visible = await assistant.evaluate((el: any) => el.innerText);
  expect(visible).not.toContain("\\frac");
  expect(visible).not.toContain("\\Delta");
  // Expand reasoning for the screenshot if it collapsed.
  const details = assistant.locator(".rx-reasoning-group");
  if (!(await details.evaluate((el: any) => el.open))) {
    await details.locator("summary").click();
  }
  await page.screenshot({
    path: "../../your_files/raxor-latex-pills-2026-12-25.png",
  });
});

test("E8: dir=auto message/composer, RTL text renders rtl", async ({ page }) => {
  await login(page);
  const input = page.getByPlaceholder("Send a message…");
  await expect(input).toHaveAttribute("dir", "auto");
  // Arabic (RTL) in the composer flips its direction.
  await input.fill("مرحبا بالعالم");
  await expect.poll(() => input.evaluate(
    (el) => getComputedStyle(el).direction)).toBe("rtl");
  await page.getByRole("button", { name: "Send" }).click();
  const user = page.locator(".rx-bubble-user").last();
  await expect(user).toHaveAttribute("dir", "auto");
  await expect.poll(() => user.evaluate(
    (el) => getComputedStyle(el).direction)).toBe("rtl");
  // Assistant echo starts with Latin, so its bubble stays ltr —
  // direction is per-message, not a global flip.
  const assistant = page.locator(".rx-bubble-assistant").last();
  await expect(assistant).toContainText("You said:", { timeout: 15_000 });
  await expect(assistant).toHaveAttribute("dir", "auto");
  await expect.poll(() => assistant.evaluate(
    (el) => getComputedStyle(el).direction)).toBe("ltr");
});

test("C5: effort via agent config option + guardrail notice", async ({ page }) => {
  await login(page);
  // Effort is a first-class labelled select (agent config option),
  // round-tripping set_config_option like Model (B5 mechanism).
  const effort = page.getByLabel("Effort");
  await expect(effort).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="effort-selector"]')).toBeVisible();
  await expect(effort).toHaveValue("medium");
  await effort.selectOption("high");
  await expect(effort).toHaveValue("high", { timeout: 10_000 });
  // No guardrail notice until the agent sends one.
  await expect(page.locator('[data-slot="guardrail-notice"]')).toHaveCount(0);
  await page.getByPlaceholder("Send a message…").fill("guardrail please");
  await page.getByRole("button", { name: "Send" }).click();
  const notice = page.locator('[data-slot="guardrail-notice"]');
  await expect(notice).toBeVisible({ timeout: 15_000 });
  await expect(notice).toHaveAttribute("role", "alert");
  await expect(notice).toContainText("Guardrail: part of the response was filtered");
  await expect(page.getByText("Guardrail notice shown.")).toBeVisible();
  await notice.getByRole("button", { name: "Dismiss notice" }).click();
  await expect(notice).toHaveCount(0);
});

test("C6: approval card expands per-file diffs, gate unchanged", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("diff permission please");
  await page.getByRole("button", { name: "Send" }).click();
  const card = page.getByRole("alertdialog", { name: "Approval required" });
  await expect(card).toBeVisible({ timeout: 15_000 });
  const files = card.locator('[data-slot="approval-diff-file"]');
  await expect(files).toHaveCount(2);
  await expect(files.nth(0)).toContainText("greeting.txt");
  await expect(files.nth(0)).toContainText("+2");
  await expect(files.nth(0)).toContainText("−1");
  await expect(files.nth(1)).toContainText("notes.md");
  // Collapsed by default; expanding is read-only inspection.
  await expect(files.nth(0)).not.toHaveAttribute("open", "");
  await files.nth(0).locator("> summary").click();
  await expect(files.nth(0)).toContainText("-hello world");
  await expect(files.nth(0)).toContainText("+hello RAXOR");
  await files.nth(1).locator("> summary").click();
  await expect(files.nth(1)).toContainText("+# Notes");
  // Decision semantics unchanged: one gate for the whole tool call.
  await card.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});

test("B6: usage ledger totals in session dialog match fake agent", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("usage please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("You said: usage please")).toBeVisible({ timeout: 15_000 });
  const dlg = await openDialog(page, "Session activity");
  const totals = dlg.locator('[data-slot="usage-totals"]');
  // Fake agent reports used=42000 size=200000 cost USD 0.0123.
  await expect(totals).toContainText("42,000 / 200,000 tokens", { timeout: 15_000 });
  await expect(totals).toContainText("USD 0.0123");
  await expect(totals).toContainText("1 run");
  await closeDialog(page, "Session activity");
});

test("B7: save prompt, insert via command palette, send", async ({ page }) => {
  await login(page);
  const dlg = await openDialog(page, "Prompt library");
  await dlg.getByLabel("Prompt title").fill("Zebra review");
  await dlg.getByLabel("Prompt body").fill("zebra prompt body please");
  await dlg.getByRole("button", { name: "Save prompt" }).click();
  await expect(dlg.locator('[data-slot="saved-prompts"]'))
    .toContainText("Zebra review", { timeout: 10_000 });
  // Search narrows the library.
  await dlg.getByLabel("Search prompts").fill("nomatch-xyz");
  await expect(dlg.getByText("No prompts match your search.")).toBeVisible();
  await dlg.getByLabel("Search prompts").fill("zebra");
  await expect(dlg.locator('[data-slot="saved-prompts"]'))
    .toContainText("Zebra review");
  await closeDialog(page, "Prompt library");
  // Insert via ⌘K command palette, then send the inserted text.
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Command palette" });
  await expect(palette).toBeVisible();
  await palette.getByLabel("Command search").fill("zebra");
  await palette.getByRole("button", { name: /Insert prompt: Zebra review/ }).click();
  const input = page.getByPlaceholder("Send a message…");
  await expect(input).toHaveValue("zebra prompt body please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("You said: zebra prompt body please"))
    .toBeVisible({ timeout: 15_000 });
});

test("D4: workspace dialog shows host git-status clean then dirty", async ({ page }) => {
  const repo = mkdtempSync(join(tmpdir(), "raxor-git-"));
  const git = (...args: string[]) => execFileSync("git", ["-C", repo, ...args], {
    env: { ...process.env,
      GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@raxor.local",
      GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@raxor.local" },
  });
  git("init", "-b", "main");
  writeFileSync(join(repo, "a.txt"), "hello\n");
  git("add", "a.txt");
  git("commit", "-m", "init");
  await login(page);
  const dlg = await openDialog(page, "Workspace");
  await dlg.getByLabel("Workspace root path").fill(repo);
  await dlg.getByRole("button", { name: "Register workspace" }).click();
  const status = dlg.locator('[data-slot="git-status"]');
  await expect(status).toContainText("main", { timeout: 15_000 });
  await expect(status).toContainText("clean");
  writeFileSync(join(repo, "a.txt"), "changed\n");
  writeFileSync(join(repo, "new.txt"), "new\n");
  await status.getByRole("button", { name: "Refresh git status" }).click();
  await expect(status).toContainText("dirty (staged 0, unstaged 1, untracked 1)",
    { timeout: 10_000 });
  await closeDialog(page, "Workspace");
});

test("D6: profile/policy editor new revisions, keys read-only, no admin key in browser", async ({ page }) => {
  const apiKeyRequests: { method: string; adminHeader: boolean }[] = [];
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("d6 hello");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("You said: d6 hello")).toBeVisible({ timeout: 15_000 });
  const convId = await page.evaluate(
    () => localStorage.getItem("raxor-conversation"));
  const runsBefore = await (await fetch(
    `${BASE}/api/v1/runs?conversation_id=${convId}`,
    { headers: { authorization: `Bearer ${token}` } })).json();
  const revBefore = runsBefore.items[0].profile_revision;

  const dlg = await openDialog(page, "Agent");
  await expect(dlg.getByLabel("Agent details")).toBeVisible();
  await expect(dlg.getByLabel("Profile name")).toBeVisible({ timeout: 10_000 });
  // API keys read-only list (bootstrap key has admin scope): ids +
  // scopes shown, no admin-key input anywhere in the dialog.
  const keys = dlg.locator('[data-slot="api-keys-readonly"]');
  await expect(keys).toContainText("bootstrap", { timeout: 10_000 });
  await expect(keys).toContainText("admin");
  await expect(dlg.getByLabel(/admin key/i)).toHaveCount(0);

  // Edit profile model -> new revision; old run keeps its revision.
  await dlg.getByLabel("Profile model").fill("fake-model-d6");
  await dlg.getByRole("button", { name: "Save profile (new revision)" }).click();
  await expect(dlg.getByText(/Profile saved as revision \d+/))
    .toBeVisible({ timeout: 10_000 });
  const profile = await (await fetch(`${BASE}/api/v1/profiles/default`,
    { headers: { authorization: `Bearer ${token}` } })).json();
  expect(profile.model_id).toBe("fake-model-d6");
  expect(profile.revision).toBeGreaterThan(revBefore);
  const runsAfter = await (await fetch(
    `${BASE}/api/v1/runs?conversation_id=${convId}`,
    { headers: { authorization: `Bearer ${token}` } })).json();
  expect(runsAfter.items[0].profile_revision).toBe(revBefore);

  // Edit policy rule -> new policy revision.
  await dlg.getByLabel("Policy rule shell").selectOption("deny");
  await dlg.getByRole("button", { name: "Save policy (new revision)" }).click();
  await expect(dlg.getByText(/Approval policy .* saved as revision \d+/))
    .toBeVisible({ timeout: 10_000 });
  const policy = await (await fetch(
    `${BASE}/api/v1/approval-policies/default`,
    { headers: { authorization: `Bearer ${token}` } })).json();
  expect(policy.rules_json.shell).toBe("deny");
  // Restore shell=approval for any later approval tests.
  await dlg.getByLabel("Policy rule shell").selectOption("approval");
  await dlg.getByRole("button", { name: "Save policy (new revision)" }).click();
  await expect(dlg.getByText(/Approval policy .* saved as revision \d+/))
    .toBeVisible({ timeout: 10_000 });
  await closeDialog(page, "Agent");

  // Admin key never in browser storage or on the wire: /api-keys was
  // only ever GET without the admin header, and no storage key
  // mentions admin.
  expect(apiKeyRequests.length).toBeGreaterThan(0);
  expect(apiKeyRequests.every((r) => r.method === "GET" && !r.adminHeader))
    .toBe(true);
  const storageKeys = await page.evaluate(() => [
    ...Object.keys(localStorage), ...Object.keys(sessionStorage),
  ]);
  expect(storageKeys.some((k) => /admin/i.test(k))).toBe(false);
});

test("B8: sources part renders citations; malformed degrades state-only", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("sources sample please");
  await page.getByRole("button", { name: "Send" }).click();
  const sources = page.locator('[data-slot="sources"]');
  await expect(sources).toBeVisible({ timeout: 15_000 });
  await expect(sources).toContainText("RAXOR protocol spec");
  await expect(sources).toContainText("RAXOR summary");
  await expect(sources.getByRole("link", { name: "RAXOR protocol spec" }))
    .toHaveAttribute("href", "https://example.com/raxor-spec");
  // Inline [1]/[2] markers became citation chips linking to sources.
  const chips = page.locator('[data-slot="inline-citation"]');
  await expect(chips).toHaveCount(2);
  await expect(chips.first().getByRole("link"))
    .toHaveAttribute("href", "https://example.com/raxor-spec");
  // Persisted part survives reload + reconnect.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.locator('[data-slot="sources"]')).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="inline-citation"]')).toHaveCount(2);
  // Malformed sources (javascript: URL, no title): no card, no link.
  await page.getByPlaceholder("Send a message…").fill("malformed sources please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Malformed sources sent.")).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="sources"]')).toHaveCount(1);
  await expect(page.locator('a[href^="javascript:"]')).toHaveCount(0);
});

test("C2: host frontend tools execute client-side, mutating requires confirm, result persisted", async ({ page }) => {
  await page.goto("/?host=frontend-tools");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByTestId("host-value")).toContainText("host-value-42");
  // Read tool: agent calls get_host_value, host handler runs, result
  // returns to the agent on the follow-up run.
  await page.getByPlaceholder("Send a message…")
    .fill("please use the frontend get value");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Frontend tool result received/))
    .toBeVisible({ timeout: 20_000 });
  await expect(page.getByText(/host-value-42/).first()).toBeVisible();
  // Tool-call part with result persisted server-side.
  const convId = await page.evaluate(
    () => localStorage.getItem("raxor-conversation"));
  await expect.poll(async () => {
    const res = await fetch(
      `${BASE}/api/v1/messages?conversation_id=${convId}`,
      { headers: { authorization: `Bearer ${token}` } });
    const rows = (await res.json()).items ?? [];
    return rows.some((r: any) => (r.parts_json ?? []).some((p: any) =>
      p.type === "tool-call" && p.toolName === "get_host_value"
      && p.frontend === true
      && String(p.result ?? "").includes("host-value-42")));
  }, { timeout: 10_000 }).toBe(true);
  // Mutating tool: confirm card first; host state unchanged until
  // the user confirms.
  await page.getByPlaceholder("Send a message…")
    .fill("please use the frontend set value");
  await page.getByRole("button", { name: "Send" }).click();
  const confirm = page.locator('[data-slot="frontend-tool-confirm"]');
  await expect(confirm).toBeVisible({ timeout: 20_000 });
  await expect(confirm).toContainText("set_host_value");
  await expect(page.getByTestId("host-value")).toContainText("host-value-42");
  await confirm.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByTestId("host-value"))
    .toContainText("host-set-by-agent", { timeout: 10_000 });
  await expect(page.getByText(/Frontend tool result received/).last())
    .toBeVisible({ timeout: 20_000 });
  // Decline path: mutating call declined -> handler never runs,
  // error result returns to the agent.
  await page.getByPlaceholder("Send a message…")
    .fill("please use the frontend set value again");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(confirm).toBeVisible({ timeout: 20_000 });
  await confirm.getByRole("button", { name: "Decline" }).click();
  await expect(page.locator("p", { hasText: "declined frontend tool" }).last())
    .toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("host-value"))
    .toContainText("host-set-by-agent");
});

test("C3: generative bar-chart/table render, invalid kind state-only", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("chart sample please");
  await page.getByRole("button", { name: "Send" }).click();
  const chart = page.locator('[data-slot="generative"][data-kind="bar-chart"]');
  await expect(chart).toBeVisible({ timeout: 15_000 });
  await expect(chart).toContainText("Runs per day");
  await expect(chart).toContainText("Tue");
  await expect(chart).toContainText("7 runs");
  await page.getByPlaceholder("Send a message…").fill("table sample please");
  await page.getByRole("button", { name: "Send" }).click();
  const table = page.locator('[data-slot="generative"][data-kind="table"]');
  await expect(table).toBeVisible({ timeout: 15_000 });
  await expect(table).toContainText("alpha");
  // Unknown kind (pie-chart): state-only, no new card.
  await page.getByPlaceholder("Send a message…").fill("invalid chart please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Invalid chart sent.")).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="generative"]')).toHaveCount(2);
  // Persisted generative parts survive reload.
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.locator('[data-slot="generative"]'))
    .toHaveCount(2, { timeout: 15_000 });
});

test("C1: edit forks a branch, both branches navigable after reload", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("branch alpha original");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Hello from fake ACP agent").first())
    .toBeVisible({ timeout: 15_000 });
  await page.getByPlaceholder("Send a message…").fill("branch beta original");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.locator(".rx-bubble-assistant")).toHaveCount(2,
    { timeout: 15_000 });

  // Edit the second user message: forks, original retained.
  await page.getByRole("button", { name: "Edit message" }).last().click();
  await page.getByRole("textbox", { name: "Edit message" }).fill("branch beta edited");
  await page.getByRole("button", { name: "Save & branch" }).click();
  await expect(page.getByText("branch beta edited", { exact: true })).toBeVisible(
    { timeout: 15_000 });
  await expect(page.locator(".rx-bubble-user", { hasText: "branch beta original" })).toHaveCount(0);
  await expect(page.locator('[data-slot="branch-chip"]'))
    .toContainText("Edited · new branch");
  // Fake advertises resume: labelled session continuation.
  await expect(page.locator('[data-slot="branch-note"]'))
    .toContainText("resumed", { timeout: 15_000 });
  await expect(page.locator(".rx-bubble-assistant")).toHaveCount(2,
    { timeout: 15_000 });

  // BranchPicker navigates to the original branch and back.
  await page.getByRole("button", { name: "Previous branch" }).first().click();
  await expect(page.getByText("branch beta original", { exact: true })).toBeVisible();
  await expect(page.locator(".rx-bubble-user", { hasText: "branch beta edited" })).toHaveCount(0);
  await page.getByRole("button", { name: "Next branch" }).first().click();
  await expect(page.getByText("branch beta edited", { exact: true })).toBeVisible();

  // After reload both branches remain navigable (branchable history
  // + persisted active head).
  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByText("branch beta edited", { exact: true }))
    .toBeVisible({ timeout: 15_000 });
  await expect(page.locator('[data-slot="branch-chip"]'))
    .toContainText("Edited · new branch");
  await page.getByRole("button", { name: "Previous branch" }).first().click();
  await expect(page.getByText("branch beta original", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Next branch" }).first().click();
  await expect(page.getByText("branch beta edited", { exact: true })).toBeVisible();
});

test("retry/regenerate branch navigator works both ways, multiple, reload", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("retry branch probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.locator(".rx-bubble-assistant")).toHaveCount(1,
    { timeout: 15_000 });
  // Regenerate twice -> three assistant siblings under one prompt.
  for (let i = 0; i < 2; i++) {
    await page.getByRole("button", { name: "Regenerate response" }).last().click();
    await expect(page.locator(".rx-branch")).toContainText(`${i + 2}/${i + 2}`,
      { timeout: 15_000 });
  }
  const branch = page.locator(".rx-branch");
  await expect(branch).toContainText("3/3");
  await page.getByRole("button", { name: "Previous branch" }).click();
  await expect(branch).toContainText("2/3");
  await page.getByRole("button", { name: "Previous branch" }).click();
  await expect(branch).toContainText("1/3");
  await page.getByRole("button", { name: "Next branch" }).click();
  await expect(branch).toContainText("2/3");
  await page.getByRole("button", { name: "Next branch" }).click();
  await expect(branch).toContainText("3/3");
  // Persisted selection: go to 2/3, reload, still 2/3, navigate.
  await page.getByRole("button", { name: "Previous branch" }).click();
  await expect(branch).toContainText("2/3");
  await page.waitForTimeout(900); // BranchHeadBridge debounce
  await page.reload();
  await expect(page.locator(".rx-branch")).toContainText("2/3",
    { timeout: 15_000 });
  await page.getByRole("button", { name: "Previous branch" }).click();
  await expect(page.locator(".rx-branch")).toContainText("1/3");
  await page.getByRole("button", { name: "Next branch" }).click();
  await expect(page.locator(".rx-branch")).toContainText("2/3");
  await page.getByRole("button", { name: "Next branch" }).click();
  await expect(page.locator(".rx-branch")).toContainText("3/3");
  await page.screenshot({
    path: "../../your_files/raxor-branch-nav-2026-12-27.png" });
});

test("D5: subagent substitution renders, layout persists, export/import", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await login(page);
  await page.getByPlaceholder("Send a message…").fill("hi tool d5 probe");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText(/Tool finished/)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByLabel("Subagents")).toContainText("Research helper");

  const dlg = await openDialog(page, "Workflow");
  await dlg.getByRole("button", { name: "Tool level" }).click();
  const diagram = page.locator('[data-slot="workflow-diagram"]');
  const sub = diagram.locator('[data-substitution="true"]');
  await expect(sub).toBeVisible({ timeout: 15_000 });
  await expect(sub).toContainText("Subagent: Research helper");
  await expect(sub).toContainText("substitution · subagent");
  await expect(diagram.locator('[data-fusion="true"]')).toHaveCount(2);
  await expect(diagram.locator(".rx-wf-edge-fusion")).toHaveCount(3);

  const transformOf = async () => sub.evaluate((el) =>
    (el.closest(".react-flow__node") as HTMLElement).style.transform);
  const before = await transformOf();

  // Drag the substitution node; layout persists across reload.
  // Settle first: poll-arriving nodes refit the viewport once.
  await page.waitForTimeout(700);
  const box = (await sub.boundingBox())!;
  const cx = box.x + box.width / 2, cy = box.y + box.height / 2;
  await page.mouse.move(cx, cy);
  await page.mouse.down();
  await page.mouse.move(cx - 45, cy - 25, { steps: 6 });
  await page.mouse.move(cx - 90, cy - 50, { steps: 6 });
  await page.mouse.up();
  await page.waitForTimeout(200);
  await expect.poll(transformOf).not.toBe(before);
  const dragged = await transformOf();

  await page.reload();
  // Auto-reconnect on reload (no ACP dialog).
  await expect(page.getByPlaceholder("Send a message…"))
    .toBeVisible({ timeout: 15_000 });
  const dlg2 = await openDialog(page, "Workflow");
  await dlg2.getByRole("button", { name: "Tool level" }).click();
  await expect(sub).toBeVisible({ timeout: 15_000 });
  await expect.poll(transformOf).toBe(dragged);

  // Export carries substitution + subagent history; import renders it
  // in a fresh conversation from the file alone.
  const downloadPromise = page.waitForEvent("download");
  await diagram.getByRole("button", { name: "Export diagram JSON" }).click();
  const download = await downloadPromise;
  const exportPath = "test-results/d5-petri-export.json";
  await download.saveAs(exportPath);
  const exported = JSON.parse(readFileSync(exportPath, "utf8"));
  expect(exported.net.transitions.some(
    (t: any) => t.substitution?.sessionId === "fake-child-1")).toBeTruthy();
  expect(exported.net.places.filter((pl: any) => pl.fusion)).toHaveLength(2);
  expect(exported.net.color_sets).toContain("subagent");
  expect(exported.history.subagents.length).toBeGreaterThan(0);

  await page.getByRole("button", { name: "New conversation", exact: true })
    .click();
  await page.waitForTimeout(600);
  await dlg2.locator('input[type="file"]').setInputFiles(exportPath);
  await expect(dlg2.locator("[data-slot=\"workflow-import-banner\"]"))
    .toContainText("Imported snapshot", { timeout: 15_000 });
  await expect(sub).toBeVisible({ timeout: 15_000 });
  await expect(diagram.locator('[data-fusion="true"]')).toHaveCount(2);
  await page.screenshot({ path: "test-results/d5-substitution.png" });
});

test("OpenCode profile template + ACP shape diagnostics + model pill", async ({ page }) => {
  await login(page);
  // Model pill always present (selector here; fallback otherwise).
  await expect(page.locator('[data-slot="model-selector"]'))
    .toBeVisible({ timeout: 15_000 });
  const dlg = await openDialog(page, "ACP service");
  await expect(dlg.getByRole("button", { name: "Add OpenCode profile" }))
    .toBeVisible();
  await expect(dlg.getByRole("button", { name: "Add Copilot profile" }))
    .toBeVisible();
  await expect(dlg).toContainText("opencode acp");
  await dlg.getByRole("button", { name: "Add OpenCode profile" }).click();
  // Profile created+selected (agent seeded server-side; not run here).
  await expect(dlg.getByLabel("Profile")).toHaveValue("opencode",
    { timeout: 10_000 });
  await page.screenshot({
    path: "../../your_files/raxor-opencode-profile-2026-12-25.png",
  });
  // Diagnostics reveal received mode/config shape.
  const act = await openDialog(page, "Session activity");
  const diag = act.locator('[data-slot="acp-shape-diagnostics"]');
  await diag.locator("summary").click();
  await expect(diag).toContainText("configOptions");
  await expect(diag).toContainText("id=model");
});

test("real-agent shapes: mermaid + GFM/inline tables render, effort fallback pill", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1700 });
  // Copilot-like agent: no effort config option (fake --no-effort).
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  await fetch(`${BASE}/api/v1/agents`, { method: "POST", headers,
    body: JSON.stringify({ id: "fake-no-effort", name: "Fake (no effort)",
      transport: "stdio", command: fakeBin,
      args_json: ["--no-effort"], enabled: 1 }) });
  await fetch(`${BASE}/api/v1/profiles`, { method: "POST", headers,
    body: JSON.stringify({ id: "fake-no-effort", name: "Fake (no effort)",
      agent_id: "fake-no-effort", approval_policy_id: "default" }) });
  await login(page);
  const dlg = await openDialog(page, "ACP service");
  await dlg.getByLabel("Profile").selectOption("fake-no-effort");
  await closeDialog(page, "ACP service");
  // Effort pill always present: fallback when agent exposes none.
  const effortFallback = page.locator('[data-slot="effort-fallback"]');
  await expect(effortFallback).toBeVisible({ timeout: 15_000 });
  await expect(effortFallback).toContainText("N/A");
  await expect(effortFallback).not.toContainText("not exposed");
  await expect(effortFallback).toHaveAttribute("title", /not exposed/);
  await expect(page.locator('[data-slot="effort-selector"]')).toHaveCount(0);
  // Narrow composer: pills stay on one line (N/A, no wrap).
  await page.setViewportSize({ width: 420, height: 800 });
  await page.waitForTimeout(300);
  const pillTops = await page.locator(".rx-select-wrap:visible").evaluateAll(
    (els) => els.map((el) => Math.round(el.getBoundingClientRect().top)));
  expect(Math.max(...pillTops) - Math.min(...pillTops)).toBeLessThan(4);
  await page.screenshot({
    path: "../../your_files/raxor-pill-na-2026-12-25.png",
  });
  await page.setViewportSize({ width: 1280, height: 1700 });
  // Mermaid xychart (LI's Copilot output) renders as a diagram.
  await page.getByPlaceholder("Send a message…").fill("mermaid sample please");
  await page.getByRole("button", { name: "Send" }).click();
  const diagram = page.locator('[data-slot="mermaid-diagram"]');
  await expect(diagram).toBeVisible({ timeout: 20_000 });
  await expect(diagram.locator("svg")).toBeVisible();
  await expect(diagram).toContainText("Monthly Samples");
  // GFM markdown table renders as a table, not raw pipes.
  await page.getByPlaceholder("Send a message…").fill("markdown table please");
  await page.getByRole("button", { name: "Send" }).click();
  const table = page.locator(".rx-md table").first();
  await expect(table).toBeVisible({ timeout: 15_000 });
  await expect(table.locator("th").first()).toContainText("Item");
  await expect(table).toContainText("Apples");
  await expect(table).toContainText("$84.00");
  // Single-line collapsed table also renders.
  await page.getByPlaceholder("Send a message…").fill("inline table please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.locator(".rx-md table")).toHaveCount(2,
    { timeout: 15_000 });
  await expect(page.locator(".rx-md table").nth(1)).toContainText("Bananas");
  await page.locator(".rx-viewport").evaluate((el) => {
    el.scrollTop = 0;
  });
  await page.waitForTimeout(300);
  await page.screenshot({
    path: "../../your_files/raxor-real-agent-2026-12-25.png",
  });
});

test("workflow flag off: palette hides Run/Create workflow", async ({ page }) => {
  // This spec's server runs with RAXOR_WORKFLOWS=0 (§14.5).
  await login(page);
  await page.keyboard.press("Control+k");
  await expect(page.getByLabel("Command search")).toBeVisible();
  await expect(page.getByRole("button", { name: "Run workflow…", exact: true }))
    .toHaveCount(0);
  await expect(page.getByRole("button", { name: "Create workflow…", exact: true }))
    .toHaveCount(0);
});

// Info-icon convention + 149/150 dialog style (LI 2026-12-28):
// explanations behind InfoTip popovers, section titles, form controls.
test("info icons + dialog form style", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 1000 });
  await login(page);
  const dlg = await openDialog(page, "ACP service");
  // Explanation not visible until info icon used.
  await expect(page.getByText(/Bootstrap key/)).toHaveCount(0);
  await dlg.getByRole("button", { name: "About bootstrap key" }).click();
  const pop = page.locator('[data-slot="rx-info-popover"]');
  await expect(pop).toBeVisible();
  await expect(pop).toContainText("bootstrap-api-key.txt");
  // 149 input style, chat-aligned: 36px min-height, radius >=12px.
  const inputStyle = await dlg.getByLabel("Server URL").evaluate((el) => {
    const s = getComputedStyle(el);
    return { minHeight: s.minHeight, borderRadius: s.borderRadius };
  });
  expect(inputStyle.minHeight).toBe("36px");
  expect(parseFloat(inputStyle.borderRadius)).toBeGreaterThanOrEqual(12);
  // 150 section title present (agent prerequisites).
  await expect(dlg.locator(".rx-section-title").first()).toBeVisible();
  await page.screenshot(
    { path: "../../your_files/raxor-info-style-2026-12-28.png" });
  // Escape closes popover; labels/status stay visible.
  await expect(pop).toHaveCount(0);
  await expect(dlg.getByLabel("Server URL")).toBeVisible();
});

test("style alignment: dialog aligns to assistant-ui chat", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 1000 });
  await login(page);
  const styleOf = (loc: ReturnType<typeof page.locator>) =>
    loc.first().evaluate((el) => {
      const s = getComputedStyle(el);
      const b = el.getBoundingClientRect();
      return { w: b.width, h: b.height, r: s.borderRadius,
        fs: s.fontSize, fw: s.fontWeight, ff: s.fontFamily,
        bg: s.backgroundColor };
    });
  // Chat is canonical (LI correction 2026-12-28): suggestion
  // pills rounded-full at 13px/500 — NOT flattened to dialog 8px.
  const sugg = await styleOf(page.locator(".rx-suggestion"));
  expect(sugg.r).toBe("999px");
  expect(sugg.fs).toBe("13px");
  expect(sugg.fw).toBe("500");
  expect(sugg.h).toBeGreaterThanOrEqual(32);
  // Composer pill/select: rounded-full, smaller 12-13px font.
  const pill = await styleOf(page.locator(".rx-select-wrap:visible"));
  expect(pill.r).toBe("999px");
  expect(["12px", "13px"]).toContain(pill.fs);
  expect(pill.ff).toBe(sugg.ff);
  expect(pill.h).toBe(28);
  // Send + composer icon buttons: circular (w = h, full radius).
  for (const name of ["Send", "Attach file"]) {
    const btn = await styleOf(
      page.getByRole("button", { name, exact: true }));
    expect(Math.abs(btn.w - btn.h), name).toBeLessThan(2);
    expect(btn.r, name).toBe("999px");
  }
  const dlg = await openDialog(page, "ACP service");
  // Dialog button aligns TO chat: pill/full radius (>=12px),
  // smaller 13px/500 font, lg height.
  const btn = await styleOf(dlg.locator(".btn-ghost"));
  expect(parseFloat(btn.r)).toBeGreaterThanOrEqual(12);
  expect(btn.fs).toBe("13px");
  expect(btn.fw).toBe("500");
  expect(btn.h).toBeGreaterThanOrEqual(36);
  // Dialog input: radius >=12px, lg height.
  const input = await styleOf(dlg.getByLabel("Server URL"));
  expect(parseFloat(input.r)).toBeGreaterThanOrEqual(12);
  expect(input.h).toBeGreaterThanOrEqual(36);
  // Ribbon/header keep the compact exception: 12px, radius >=8px.
  const ribbon = await styleOf(page.locator(".rx-ribbon-btn"));
  expect(parseFloat(ribbon.r)).toBeGreaterThanOrEqual(8);
  expect(ribbon.fs).toBe("12px");
  const ribbonLabel = await styleOf(page.locator(".rx-ribbon-btn-label"));
  expect(ribbonLabel.fs).toBe("12px");
  const headerBtn = await styleOf(page.locator(".rx-header-btn"));
  expect(parseFloat(headerBtn.r)).toBeGreaterThanOrEqual(8);
  expect(headerBtn.fs).toBe("12px");
  await page.screenshot(
    { path: "../../your_files/raxor-chat-style-revert-2026-12-28.png" });
});

// Auto escalation (LI 2026-12-30): fake profile (strength 1)
// cannot answer; repeated corrections escalate to the Qwen
// profile. Qwen endpoint is a local mock unless
// RAXOR_QWEN_URL/RAXOR_QWEN_MODEL env point at the real
// devtunnel (secrets via server env QWEN_SECRET/DEVTUNNEL_TOKEN).
test("auto: fake fails, corrections escalate to qwen", async ({ page }) => {
  const { createServer } = await import("node:http");
  const mock = createServer((req, res) => {
    let body = "";
    req.on("data", (c) => { body += c; });
    req.on("end", () => {
      res.writeHead(200, { "content-type": "text/event-stream" });
      const chunk = (content: string, finish?: string) =>
        `data: ${JSON.stringify({ choices: [{ delta: { content },
          finish_reason: finish ?? null }] })}\n\n`;
      res.end(chunk("The full name of USA is the United States of America.")
        + chunk("", "stop") + "data: [DONE]\n\n");
    });
  });
  await new Promise<void>((r) => mock.listen(0, "127.0.0.1", r));
  const mockPort = (mock.address() as any).port;
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  const qwenUrl = process.env.RAXOR_QWEN_URL
    ?? `http://127.0.0.1:${mockPort}/v1`;
  // Fake = weakest coder; Qwen = stronger coder.
  await fetch(`${BASE}/api/v1/profiles/default`, {
    method: "PATCH", headers,
    body: JSON.stringify({ strength: 1, auto_role: "coder" }) });
  const created = await fetch(`${BASE}/api/v1/profiles`, {
    method: "POST", headers,
    body: JSON.stringify({
      id: "qwen", name: "Qwen4 (devtunnel)", executor_kind: "llm",
      llm_preset: "generic", llm_base_url: qwenUrl,
      llm_model: process.env.RAXOR_QWEN_MODEL
        ?? "unsloth/Qwen4-35B-A3B-GGUF",
      // Direct devtunnel URL needs secret+header env refs;
      // a localhost proxy URL already injects both.
      llm_api_key_secret_ref: process.env.RAXOR_QWEN_URL
        && !process.env.RAXOR_QWEN_URL.includes("127.0.0.1")
        ? "env:QWEN_SECRET" : null,
      llm_headers_json: process.env.RAXOR_QWEN_URL
        && !process.env.RAXOR_QWEN_URL.includes("127.0.0.1")
        ? { "X-Tunnel-Authorization": "env:DEVTUNNEL_TOKEN" } : null,
      strength: 3, auto_role: "coder",
      approval_policy_id: "default",
    }) });
  expect(created.ok).toBeTruthy();

  await login(page);
  const pill = page.locator('[data-slot="profile-pill"] select');
  await pill.selectOption("auto");
  const send = async (text: string) => {
    const input = page.getByPlaceholder(/Send a message|Queue|Steer/);
    await input.fill(text);
    await input.press("Enter");
  };
  await send("What is the full name of USA?");
  // Fake profile answers deterministically; it cannot know.
  await expect(page.locator(".rx-thread, main").first())
    .toContainText(/fake|echo/i, { timeout: 20_000 });
  await send("That's wrong. What is the full name of USA?");
  await page.waitForTimeout(3000);
  await send("Still wrong, try again. Answer directly with only the full name of USA, do not echo.");
  await expect(page.getByText(/United States of America/).first())
    .toBeVisible({ timeout: 30_000 });
  const monitor = await openDialog(page, "Monitor");
  await expect(monitor.locator('[data-slot="task-profile"]')
    .filter({ hasText: "qwen" }).first()).toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-auto-escalation-2026-12-30.png" });
  mock.close();
});

// Manual override (LI 2026-12-30): explicit profile selection
// wins over Auto routing and escalation — corrections do not
// switch away from a manually selected profile.
test("manual profile override beats auto escalation", async ({ page }) => {
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  await fetch(`${BASE}/api/v1/profiles/default`, {
    method: "PATCH", headers,
    body: JSON.stringify({ strength: 1, auto_role: "coder" }) });
  await login(page);
  const pill = page.locator('[data-slot="profile-pill"] select');
  await expect(pill.locator('option[value="auto"]')).toBeAttached();
  // Explicitly select fake (default), not Auto.
  await pill.selectOption("default");
  await expect(page.locator('[data-slot="auto-pill"]')).toHaveCount(0);
  const send = async (text: string) => {
    const input = page.getByPlaceholder(/Send a message|Queue|Steer/);
    await input.fill(text);
    await input.press("Enter");
  };
  await send("What is the full name of USA?");
  await expect(page.getByText(/Hello from fake ACP agent/).first())
    .toBeVisible({ timeout: 20_000 });
  await send("That's wrong. What is the full name of USA?");
  await page.waitForTimeout(3000);
  await send("Still wrong, try again. Answer directly.");
  await page.waitForTimeout(3000);
  // Still fake: manual selection is never overridden.
  const monitor = await openDialog(page, "Monitor");
  await expect(monitor.locator('[data-slot="task-profile"]')
    .filter({ hasText: "default" }).first()).toBeVisible();
  await expect(monitor.locator('[data-slot="task-profile"]')
    .filter({ hasText: "qwen" })).toHaveCount(0);
  // Switching back to Auto re-enables routing.
  await pill.selectOption("auto");
  await expect(page.locator('[data-slot="auto-pill"]')).toBeVisible();
});

// Concise mode (LI 2026-12-30): beside Toggle theme in View;
// prompts + final responses + HITL only.
test("concise mode hides thinking/tools, keeps prompts+answers", async ({ page }) => {
  await login(page);
  const input = page.getByPlaceholder(/Send a message/);
  await input.fill("hello concise");
  await input.press("Enter");
  await expect(page.getByText(/Hello from fake ACP agent/).first())
    .toBeVisible({ timeout: 20_000 });
  await page.locator('[data-slot="cards-menu-toggle"]').click();
  await page.getByRole("menuitemcheckbox", { name: "Concise mode" }).click();
  await expect(page.locator(".rx-root.rx-concise")).toBeVisible();
  // Prompt + final answer remain.
  await expect(page.getByText("hello concise").first()).toBeVisible();
  await expect(page.getByText(/Hello from fake ACP agent/).first())
    .toBeVisible();
  // Tool/reasoning groups hidden if present.
  const groups = page.locator('[data-slot="tool-group"]');
  if (await groups.count()) await expect(groups.first()).toBeHidden();
  await page.screenshot({
    path: "../../your_files/raxor-concise-2026-12-30.png" });
  // Toggle back to detailed (menu stays open).
  await page.getByRole("menuitemcheckbox", { name: "Detailed mode" }).click();
  await expect(page.locator(".rx-root.rx-concise")).toHaveCount(0);
});

// Editor card (LI 2026-12-30): explorer click opens editor
// with highlighting/outline; non-editable gets preview.
test("editor: open, edit, save workspace file", async ({ page }) => {
  const { mkdtempSync, writeFileSync, readFileSync } =
    await import("node:fs");
  const dir = mkdtempSync(join(tmpdir(), "raxor-editor-"));
  writeFileSync(join(dir, "main.rs"),
    "pub fn hello() -> i32 {\n    42\n}\n");
  writeFileSync(join(dir, "logo.png"),
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
  const headers = { authorization: `Bearer ${token}`,
    "content-type": "application/json" };
  const wsRes = await fetch(`${BASE}/api/v1/workspaces`, {
    method: "POST", headers,
    body: JSON.stringify({ name: "editor-ws", root_path: dir }) });
  expect(wsRes.ok).toBeTruthy();
  const ws = await wsRes.json();
  // API proof: read/write/hash conflict.
  const read = await (await fetch(
    `${BASE}/api/v1/workspaces/${ws.id}/file?path=main.rs`,
    { headers })).json();
  expect(read.content).toContain("pub fn hello");
  const conflict = await fetch(
    `${BASE}/api/v1/workspaces/${ws.id}/file`, {
      method: "PUT", headers,
      body: JSON.stringify({ path: "main.rs", content: "x",
        expected_hash: "stale" }) });
  expect(conflict.status).toBe(409);

  await login(page);
  // Bind workspace via Workspace card select if present, else
  // localStorage selection + reload.
  await page.evaluate((id) => {
    const conv = localStorage.getItem("raxor-conversation") ?? "";
    localStorage.setItem(`raxor-selection:${conv}`,
      JSON.stringify({ profileId: "default", workspaceId: id }));
  }, ws.id);
  await page.reload();
  await expect(page.getByPlaceholder(/Send a message/)).toBeVisible(
    { timeout: 20_000 });
  const explorer = await openDialog(page, "Explorer");
  await explorer.getByRole("button", { name: /main\.rs/ }).click();
  const editor = page.getByRole("dialog", { name: "Editor", exact: true });
  await expect(editor.locator('[data-slot="editor-card"]')).toBeVisible();
  await expect(editor.locator("[data-language=rust] .cm-content"))
    .toContainText("pub fn hello");
  // Syntax highlighting tokens present (CodeMirror).
  await expect(editor.locator("[data-language=rust] .cm-content span")
    .first()).toBeVisible();
  await expect(editor.getByText("rust").first()).toBeVisible();
  await editor.locator("[data-language=rust] .cm-content").focus();
  await page.keyboard.press("Control+a");
  await page.keyboard.type("pub fn hello() -> i32 {\n    43\n}\n");
  await page.keyboard.press("Control+s");
  await expect(editor.getByText("Saved")).toBeVisible();
  expect(readFileSync(join(dir, "main.rs"), "utf8")).toContain("43");
  // Preview fallback for png.
  await explorer.getByRole("button", { name: /logo\.png/ }).click();
  await expect(editor.locator('[data-slot="file-preview"] img'))
    .toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-editor-2026-12-30.png" });
});
