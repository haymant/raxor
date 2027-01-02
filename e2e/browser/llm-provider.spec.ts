import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Direct LLM executor profiles (executor_kind="llm"): a fake
// OpenAI-compatible provider (node:http, /v1/models +
// /v1/chat/completions SSE) stands in for oMLX/Ollama/OpenAI/etc.
// UI flow: ACP service dialog -> Add LLM profile -> preset fills
// base_url -> point at the fake provider -> Test connection (health
// + model list) -> create+select -> composer Model pill / direct-LLM
// hint, no ACP mode/effort -> send a prompt -> streamed reply.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";
const MODEL = "fake-llm-1";

let proc: ChildProcess | undefined;
let provider: Server | undefined;
let providerBaseUrl = "";
let token = "";
const chatRequests: any[] = [];
const modelRequests: string[] = [];
let compactReadsIssued = 0;

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");

  // Fake OpenAI-compatible provider on an ephemeral port.
  provider = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (req.method === "GET" && url.pathname === "/v1/models") {
      modelRequests.push(url.pathname);
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({
        object: "list",
        // oMLX-style context metadata (LI 2026-12-27: 65536).
        data: [{ id: MODEL, object: "model", owned_by: "fake",
          context: 65536 }],
      }));
      return;
    }
    if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
      let raw = "";
      req.on("data", (chunk) => { raw += chunk; });
      req.on("end", () => {
        const body = JSON.parse(raw || "{}");
        chatRequests.push(body);
        // Wave A tool-loop scripting: prompts containing "tooltest"
        // get a streamed tool_call first, then a final answer that
        // echoes the tool result the loop sent back.
        const messages = body.messages ?? [];
        const lastUser = [...messages].reverse()
          .find((m: any) => m.role === "user")?.content ?? "";
        const toolResult = [...messages].reverse()
          .find((m: any) => m.role === "tool");
        const isSummarizer = String(messages[0]?.content ?? "")
          .includes("structured context-compaction");
        if (isSummarizer || String(lastUser).includes("compacttest")
            || JSON.stringify(messages).includes("raxor compaction")) {
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive",
          });
          const frame = (delta: any, finish: string | null = null) =>
            `data: ${JSON.stringify({
              id: "chatcmpl-fake-compact", object: "chat.completion.chunk",
              created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: 10, completion_tokens: 5 },
            })}\n\n`;
          const toolResults = messages.filter((m: any) => m.role === "tool");
          if (isSummarizer) {
            res.write(frame({ role: "assistant", content:
              "Objective\n- read big.txt\nRequirements\n- compact context\n"
              + "Decisions\n- (none)\nWork State\nCompleted\n- big reads\n"
              + "Active\n- finishing\nBlocked\n- (none)\nNext Move\n"
              + "1. answer\nRelevant Files\n- big.txt\nImportant Context\n"
              + "- fake e2e summary" }));
            res.write(frame({}, "stop"));
          } else if (compactReadsIssued < 3) {
            compactReadsIssued += 1;
            res.write(frame({ role: "assistant", tool_calls: [{
              index: 0, id: `call_big_${toolResults.length}`, type: "function",
              function: { name: "read", arguments: JSON.stringify(
                { path: "big.txt", limit: 5000 + toolResults.length }) },
            }] }));
            res.write(frame({}, "tool_calls"));
          } else {
            res.write(frame({ role: "assistant",
              content: "Compaction e2e done" }));
            res.write(frame({}, "stop"));
          }
          res.write("data: [DONE]\n\n");
          res.end();
          return;
        }
        if (String(lastUser).includes("malformedtest")) {
          // Tool call as text, finish_reason=stop (oMLX Qwen shape).
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive",
          });
          const frame = (delta: any, finish: string | null = null) =>
            `data: ${JSON.stringify({
              id: "chatcmpl-fake-malformed", object: "chat.completion.chunk",
              created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: 10, completion_tokens: 5 },
            })}\n\n`;
          if (!toolResult) {
            res.write(frame({ role: "assistant", content:
              "Let me read it. <function=read>"
              + "<parameter=path>note.txt</parameter></function>"
              + "</tool_call>" }));
            res.write(frame({}, "stop"));
          } else {
            res.write(frame({ role: "assistant",
              content: `Recovered tool result: ${String(toolResult.content).slice(0, 80)}` }));
            res.write(frame({}, "stop"));
          }
          res.write("data: [DONE]\n\n");
          res.end();
          return;
        }
        if (String(lastUser).includes("slowprefilltest")) {
          // oMLX memory-guard shape: the request is accepted but
          // the first token is ~3s away (silent KV prefill). With
          // heartbeat_secs=1 the server must emit transient
          // raxor.prefill CUSTOM heartbeats meanwhile.
          // Headers immediately (request accepted), first token
          // delayed: the prefill phase, not a connection hang.
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive",
          });
          res.flushHeaders();
          setTimeout(() => {
            const frame = (content: string, finish: string | null = null) =>
              `data: ${JSON.stringify({
                id: "chatcmpl-fake-slow-prefill",
                object: "chat.completion.chunk", created: 0, model: MODEL,
                choices: [{ index: 0,
                  delta: { role: "assistant", content },
                  finish_reason: finish }],
                usage: { prompt_tokens: 10, completion_tokens: 5 },
              })}\n\n`;
            res.write(frame("Slow prefill reply done"));
            res.write(frame("", "stop"));
            res.write("data: [DONE]\n\n");
            res.end();
          }, 3000);
          return;
        }
        if (String(lastUser).includes("contextringtest")) {
          // LI 2026-12-28: provider reports 9,435 input tokens on
          // turn 1; turn 2 prefills slowly so the ring can be
          // checked mid-run — it must show the live projected
          // count, not a thread-text estimate.
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive",
          });
          res.flushHeaders();
          const frame = (delta: any, finish: string | null,
              promptTokens: number) =>
            `data: ${JSON.stringify({
              id: "chatcmpl-fake-context-ring", object: "chat.completion.chunk",
              created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: promptTokens, completion_tokens: 5 },
            })}\n\n`;
          if (!toolResult) {
            res.write(frame({ role: "assistant", tool_calls: [{
              index: 0, id: "call_ring", type: "function",
              function: { name: "read",
                arguments: JSON.stringify({ path: "note.txt" }) },
            }] }, null, 9435));
            res.write(frame({}, "tool_calls", 9435));
            res.write("data: [DONE]\n\n");
            res.end();
          } else {
            setTimeout(() => {
              res.write(frame({ role: "assistant",
                content: "Context ring reply done" }, null, 9800));
              res.write(frame({}, "stop", 9800));
              res.write("data: [DONE]\n\n");
              res.end();
            }, 4000);
          }
          return;
        }
        if (JSON.stringify(messages).includes("steertest")
            || JSON.stringify(messages).includes("steering message")) {
          // Steer v1: turn1 tool_call, turn2 slow final (steer
          // lands during it), turn3 sees the steering user turn.
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive",
          });
          const frame = (delta: any, finish: string | null = null) =>
            `data: ${JSON.stringify({
              id: "chatcmpl-fake-steer", object: "chat.completion.chunk",
              created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: 10, completion_tokens: 5 },
            })}\n\n`;
          const steerMsg = messages.find((m: any) =>
            String(m.content ?? "").includes("steering message"));
          if (steerMsg) {
            res.write(frame({ role: "assistant", content:
              `Steer applied, final answer incorporates: ${
                String(steerMsg.content).split("\n").pop()}` }));
            res.write(frame({}, "stop"));
            res.write("data: [DONE]\n\n");
            res.end();
          } else if (!toolResult) {
            res.write(frame({ role: "assistant", tool_calls: [{
              index: 0, id: "call_steer", type: "function",
              function: { name: "read",
                arguments: JSON.stringify({ path: "note.txt" }) },
            }] }));
            res.write(frame({}, "tool_calls"));
            res.write("data: [DONE]\n\n");
            res.end();
          } else {
            // Slow would-be-final turn: steer arrives during it.
            setTimeout(() => {
              res.write(frame({ role: "assistant",
                content: "Initial answer before steering." }));
              res.write(frame({}, "stop"));
              res.write("data: [DONE]\n\n");
              res.end();
            }, 6000);
          }
          return;
        }
        if (String(lastUser).includes("narrationtest")) {
          // Real Qwen4 shape (2026-12-30): reasoning_content +
          // short narration content before each tool call.
          res.writeHead(200, { "content-type": "text/event-stream",
            "cache-control": "no-cache", connection: "keep-alive" });
          const frame = (delta: any, finish: string | null = null) =>
            `data: ${JSON.stringify({ id: "chatcmpl-fake-narration",
              object: "chat.completion.chunk", created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: 10, completion_tokens: 5 } })}\n\n`;
          const rounds = messages.filter((m: any) => m.role === "tool").length;
          if (rounds < 2) {
            res.write(frame({ role: "assistant",
              reasoning_content: `Thinking about round ${rounds + 1}.`,
              content: "" }));
            res.write(frame({ role: "assistant",
              content: rounds === 0
                ? "Let me check the first file."
                : "Now let me check it again." }));
            res.write(frame({ role: "assistant", tool_calls: [{
              index: 0, id: `call_narr_${rounds}`, type: "function",
              function: { name: "read",
                arguments: JSON.stringify({ path: "note.txt" }) } }] }));
            res.write(frame({}, "tool_calls"));
          } else {
            res.write(frame({ role: "assistant",
              content: "Narration rounds done." }));
            res.write(frame({}, "stop"));
          }
          res.write("data: [DONE]\n\n"); res.end(); return;
        }
        if (String(lastUser).includes("tooltest")) {
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "cache-control": "no-cache",
            connection: "keep-alive",
          });
          const frame = (delta: any, finish: string | null = null) =>
            `data: ${JSON.stringify({
              id: "chatcmpl-fake-tool", object: "chat.completion.chunk",
              created: 0, model: MODEL,
              choices: [{ index: 0, delta, finish_reason: finish }],
              usage: { prompt_tokens: 10, completion_tokens: 5 },
            })}\n\n`;
          if (!toolResult) {
            const edit = String(lastUser).includes("edit");
            const write = String(lastUser).includes("write");
            const patch = String(lastUser).includes("patch");
            const name = patch ? "patch" : write ? "write"
              : edit ? "edit" : "read";
            const args = patch
              ? { patch: "--- a/note.txt\n+++ b/note.txt\n"
                  + "@@ -1 +1 @@\n-hello edited tool loop\n"
                  + "+hello patched tool loop\n"
                  + "--- /dev/null\n+++ b/src/patched.py\n"
                  + "@@ -0,0 +1,2 @@\n+def patched():\n"
                  + "+    return True\n" }
              : write
              ? { path: "src/hello.rs", content:
                  "// generated by the fake provider\n"
                  + "fn greeting(name: &str) -> String {\n"
                  + "    format!(\"hello {name}\")\n}\n\n"
                  + Array.from({ length: 24 }, (_, i) =>
                      `// padding line ${i + 1}`).join("\n")
                  + "\nfn main() { println!(\"{}\", greeting(\"raxor\")); }\n" }
              : edit
              ? { path: "note.txt", old_text: "hello",
                  new_text: "hello edited" }
              : { path: "note.txt" };
            res.write(frame({ role: "assistant", tool_calls: [{
              index: 0, id: "call_e2e", type: "function",
              function: { name, arguments: JSON.stringify(args) },
            }] }));
            res.write(frame({}, "tool_calls"));
          } else {
            res.write(frame({ role: "assistant",
              content: `Tool result seen: ${String(toolResult.content).slice(0, 120)}` }));
            res.write(frame({}, "stop"));
          }
          res.write("data: [DONE]\n\n");
          res.end();
          return;
        }
        res.writeHead(200, {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
          connection: "keep-alive",
        });
        const chunk = (content: string, finish: string | null = null) =>
          `data: ${JSON.stringify({
            id: "chatcmpl-fake-1", object: "chat.completion.chunk",
            created: 0, model: MODEL,
            choices: [{ index: 0, delta: { role: "assistant", content },
              finish_reason: finish }],
          })}\n\n`;
        res.write(chunk("Hello from "));
        setTimeout(() => {
          res.write(chunk("fake LLM provider"));
          res.write(chunk("", "stop"));
          res.write("data: [DONE]\n\n");
          res.end();
        }, 50);
      });
      return;
    }
    res.writeHead(404, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: { message: "not found" } }));
  });
  await new Promise<void>((resolve) =>
    provider!.listen(0, "127.0.0.1", resolve));
  const address = provider.address();
  if (!address || typeof address === "string")
    throw new Error("fake provider did not bind");
  providerBaseUrl = `http://127.0.0.1:${address.port}/v1`;

  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-llm-"));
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
});

test.afterAll(async () => {
  proc?.kill();
  await new Promise<void>((resolve) => provider?.close(() => resolve()));
});

/** Open a popup card dialog from the header/ribbon icon. */
async function openDialog(page: import("@playwright/test").Page, name: string) {
  const dlg = page.getByRole("dialog", { name, exact: true });
  if (await dlg.isVisible().catch(() => false)) return dlg;
  const btn = page.getByRole("button", { name, exact: true });
  if (await btn.isVisible().catch(() => false)) {
    await btn.click();
  } else {
    // Ribbon collapsed (persisted): expand it, then click.
    await page.getByRole("button", { name: "Expand ribbon" }).click();
    await btn.click();
  }
  await expect(dlg).toBeVisible();
  return dlg;
}

test("direct LLM profile: add, test connection, streamed chat reply",
  async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    await expect(page.getByRole("status")).toContainText("Connected");

    const dlg = await openDialog(page, "ACP service");
    const addLlm = dlg.getByRole("button",
      { name: "Add LLM profile", exact: true });
    await expect(addLlm).toBeVisible();
    // Distinct icon (brain-circuit), not the workflow FilePlay.
    await expect(addLlm.locator("svg.lucide-brain-circuit")).toBeVisible();
    await addLlm.click();

    // Preset select fills base_url; then point it at the fake provider.
    await dlg.getByLabel("LLM preset").selectOption("ollama");
    await expect(dlg.getByLabel("LLM base URL")).toHaveValue(/https?:\/\//);
    await dlg.getByLabel("LLM preset").selectOption("generic");
    await dlg.getByLabel("LLM profile name").fill("Fake LLM");
    await dlg.getByLabel("LLM base URL").fill(providerBaseUrl);
    // Secret reference only: placeholder advertises env: refs, and
    // the field is a plain text reference input (never a key entry).
    const secretRef = dlg.getByLabel("LLM API key secret reference");
    await expect(secretRef)
      .toHaveAttribute("placeholder", "env:OPENAI_API_KEY");
    await expect(secretRef).toHaveValue("");

    // Test connection -> health result + model list (datalist source);
    // the first reported model fills the blank model field.
    await dlg.getByRole("button",
      { name: "Test connection", exact: true }).click();
    const health = dlg.locator('[data-slot="llm-health-result"]');
    await expect(health).toContainText("Connected", { timeout: 15_000 });
    await expect(health.locator('[data-slot="llm-health-models"]'))
      .toContainText(MODEL);
    await expect(dlg.getByLabel("LLM model")).toHaveValue(MODEL);
    expect(modelRequests).toContain("/v1/models");

    // Create + select. (exact: "Profile" substring-matches the
    // still-open form's "LLM profile name" field.)
    await dlg.getByRole("button",
      { name: "Create and select LLM profile", exact: true }).click();
    await expect(dlg.getByLabel("Profile", { exact: true }))
      .toHaveValue(/^llm-generic-/, { timeout: 15_000 });
    await expect(dlg.getByLabel("Profile", { exact: true }).locator("option:checked"))
      .toContainText(`· llm (`);
    await expect(dlg.getByLabel("Profile", { exact: true }).locator("option:checked"))
      .toContainText(MODEL);

    // Profile editor round-trips the llm fields.
    const agentDlg = await openDialog(page, "Agent");
    await expect(agentDlg.getByLabel("Profile executor kind"))
      .toHaveValue("llm", { timeout: 15_000 });
    await expect(agentDlg.getByLabel("LLM base URL"))
      .toHaveValue(providerBaseUrl);
    await expect(agentDlg.getByLabel("LLM model")).toHaveValue(MODEL);
    await page.getByRole("button", { name: "Close Agent", exact: true })
      .click();
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Composer: no profile paragraph over the composer; the
    // explanation is the brain-icon tooltip by the session name.
    // Model pill (model + preset label), no ACP mode/effort controls.
    await expect(page.locator('[data-slot="llm-profile-composer"]'))
      .toHaveCount(0);
    await expect(page.locator('[data-slot="profile-note"]'))
      .toHaveAttribute("aria-label", /Direct LLM profile/);
    const pill = page.locator('[data-slot="llm-model-pill"]');
    await expect(pill).toBeVisible();
    await expect(pill).toContainText("Model");
    await expect(pill).toContainText(MODEL);
    await expect(page.locator('[data-slot="mode-fallback"]'))
      .toHaveCount(0);
    await expect(page.locator('[data-slot="effort-fallback"]'))
      .toHaveCount(0);
    await expect(page.getByLabel("Agent mode")).toHaveCount(0);

    // Send a prompt; the streamed provider reply renders.
    await page.getByPlaceholder(/Send a message/)
      .fill("hello direct llm");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Hello from fake LLM provider"))
      .toBeVisible({ timeout: 20_000 });

    // The provider saw an OpenAI chat-completions call for our model
    // carrying the prompt.
    expect(chatRequests.length).toBeGreaterThan(0);
    const last = chatRequests[chatRequests.length - 1];
    expect(last.model).toBe(MODEL);
    expect(JSON.stringify(last.messages)).toContain("hello direct llm");
  });

test("direct LLM tool loop: read step, edit approval card, reload",
  async ({ page }) => {
    // Profile + workspace via API/UI; provider scripts tool_calls.
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-llm-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "hello tool loop\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-tool-e2e", name: "Fake LLM tools",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true,
          builtin: ["read", "write", "edit", "patch", "grep", "glob", "bash"],
          mcp_servers: [] },
      }),
    });
    expect(created.ok).toBeTruthy();

    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();

    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-tool-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Bind the workspace (builtin tools need the binding).
    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    // Read: no approval, tool step renders, answer echoes result.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest read note.txt");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/Tool result seen:.*hello tool loop/))
      .toBeVisible({ timeout: 20_000 });
    const step = page.locator("details.rx-tool-step").first();
    await expect(step).toBeVisible();
    await expect(step).toHaveAttribute("data-status", "complete");

    // Capture approval decision bodies (scoped grant fields).
    const decisionBodies: any[] = [];
    page.on("request", (req) => {
      if (req.method() === "POST"
          && /\/approvals\/[^/]+\/decision$/.test(req.url())) {
        try { decisionBodies.push(req.postDataJSON()); }
        catch { /* non-JSON body */ }
      }
    });

    // Edit denied: inline approval card, file unchanged.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest edit note.txt");
    await page.getByRole("button", { name: "Send" }).click();
    const card = page.locator('[data-slot="llm-tool-approval"]');
    await expect(card).toBeVisible({ timeout: 20_000 });
    await expect(card).toContainText("fs.write");
    // Scoped ladder (no yolo): exact / directory / workspace,
    // write defaults to directory, button labelled with scope.
    const scopeSel = card.locator(
      '[data-slot="approval-scope-selector"]');
    await expect(scopeSel).toBeVisible();
    await expect(scopeSel.getByRole("radio",
      { name: "Exact file" })).toBeVisible();
    await expect(scopeSel.getByRole("radio",
      { name: "This directory /*" })).toBeChecked();
    await expect(scopeSel.getByRole("radio",
      { name: "This workspace *" })).toBeVisible();
    await expect(scopeSel.getByText(/All fs\.write|capability/))
      .toHaveCount(0);
    await expect(card.getByRole("button",
      { name: "Always Allow (this directory /*)" })).toBeVisible();
    await scopeSel.getByRole("radio", { name: "Exact file" }).click();
    await expect(card.getByRole("button",
      { name: "Always Allow (exact file)" })).toBeVisible();
    await expect(card.locator('[data-slot="approval-scope-hint"]'))
      .toContainText("note.txt");
    await card.getByRole("button", { name: "Deny" }).click();
    // Deny carries no grant fields.
    await expect.poll(() => decisionBodies.length)
      .toBeGreaterThan(0);
    expect(decisionBodies[decisionBodies.length - 1])
      .toEqual({ decision: "deny" });
    await expect(page.getByText(/Tool result seen:.*denied/))
      .toBeVisible({ timeout: 20_000 });
    expect(readFileSync(join(wsRoot, "note.txt"), "utf8"))
      .toBe("hello tool loop\n");

    // Edit approved: same run continues, file changes.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest edit note.txt");
    await page.getByRole("button", { name: "Send" }).click();
    const card2 = page.locator('[data-slot="llm-tool-approval"]').last();
    await expect(card2.getByRole("button", { name: "Allow Once" }))
      .toBeVisible({ timeout: 20_000 });
    await card2.getByRole("button", { name: "Allow Once" }).click();
    await expect(page.getByText(/Tool result seen:.*edited note\.txt/))
      .toBeVisible({ timeout: 20_000 });
    expect(readFileSync(join(wsRoot, "note.txt"), "utf8"))
      .toBe("hello edited tool loop\n");

    // Write approval (element 123): syntax-highlighted preview
    // with path/mode/+N header, capped with Expand, sticky actions.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest write src/hello.rs");
    await page.getByRole("button", { name: "Send" }).click();
    const writeCard = page.locator('[data-slot="llm-tool-approval"]').last();
    const writePreview = writeCard.locator('[data-slot="approval-preview"]');
    await expect(writePreview).toBeVisible({ timeout: 20_000 });
    await expect(writePreview).toHaveAttribute("data-kind", "write");
    await expect(writePreview.locator(
      '[data-slot="approval-preview-head"]'))
      .toContainText("src/hello.rs");
    await expect(writePreview).toContainText("+30 lines");
    await expect(writePreview).toContainText("rust");
    // Write default scope is the directory, pattern shown.
    await expect(writeCard.locator(
      '[data-slot="approval-scope-selector"]')
      .getByRole("radio", { name: "This directory /*" }))
      .toBeChecked();
    await expect(writeCard.locator(
      '[data-slot="approval-scope-hint"]')).toContainText("src/*");
    await expect(writeCard.getByRole("button",
      { name: "Always Allow (this directory /*)" })).toBeVisible();
    const writeCode = writePreview.locator(".rx-code-block");
    await expect(writeCode).toHaveAttribute("data-language", "rust");
    await expect(writeCode).toHaveAttribute("data-highlighted", "true",
      { timeout: 15_000 });
    await expect(writePreview.locator(
      '[data-slot="approval-preview-body"]'))
      .toHaveClass(/rx-approval-preview-capped/);
    await writePreview.getByRole("button", { name: /Expand/ }).click();
    await expect(writePreview.locator(
      '[data-slot="approval-preview-body"]'))
      .toHaveAttribute("data-expanded", "true");
    const sticky = await writeCard.locator(
      '[data-slot="approval-actions"]')
      .evaluate((el) => getComputedStyle(el).position);
    expect(sticky).toBe("sticky");
    await writeCard.getByRole("button", { name: "Allow Once" }).click();
    await expect(page.getByText(/Tool result seen:.*hello\.rs/))
      .toBeVisible({ timeout: 20_000 });
    await expect.poll(() => existsSync(join(wsRoot, "src/hello.rs")),
      { timeout: 20_000 }).toBe(true);
    expect(readFileSync(join(wsRoot, "src/hello.rs"), "utf8"))
      .toContain("fn main()");
    // Decided: one-line receipt, preview collapsed into Details.
    await expect(writeCard.locator('[data-slot="approval-receipt"]'))
      .toContainText("Decided: allow once");
    await expect(writeCard.locator('[data-slot="approval-preview"]'))
      .toBeHidden();

    // Patch approval (elements 23/24): per-file tinted diff with
    // path/kind/+n −n headers; screenshot write receipt (expanded)
    // + patch preview together.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest patch note.txt");
    await page.getByRole("button", { name: "Send" }).click();
    const patchCard = page.locator('[data-slot="llm-tool-approval"]').last();
    const patchPreview = patchCard.locator('[data-slot="approval-preview"]');
    await expect(patchPreview).toBeVisible({ timeout: 20_000 });
    await expect(patchPreview).toHaveAttribute("data-kind", "diff");
    await expect(patchPreview).toContainText("note.txt");
    await expect(patchPreview).toContainText("modified");
    await expect(patchPreview).toContainText("src/patched.py");
    await expect(patchPreview).toContainText("new");
    await expect(patchPreview.locator(".hljs-addition").first())
      .toContainText("hello patched tool loop", { timeout: 15_000 });
    await expect(patchPreview.locator(".hljs-deletion").first())
      .toContainText("hello edited tool loop");
    // Multi-file patch: workspace is the only honest rung.
    await expect(patchCard.locator(
      '[data-slot="approval-scope-hint"]'))
      .toContainText("This workspace *");
    await expect(patchCard.getByRole("button",
      { name: "Always Allow (this workspace)" })).toBeVisible();
    // writeCard locator is lazy (last()); re-pin by content now
    // that the patch card exists. Expand its receipt details so
    // the screenshot shows write preview + patch preview together.
    const writeReceipt = page.locator('[data-slot="llm-tool-approval"]')
      .filter({ hasText: "src/hello.rs" }).last();
    await writeReceipt.locator('[data-slot="approval-details"] summary')
      .click();
    await expect(writeReceipt.locator('[data-slot="approval-preview"]'))
      .toBeVisible();
    await page.setViewportSize({ width: 1280, height: 1750 });
    await writeReceipt.scrollIntoViewIfNeeded();
    await page.waitForTimeout(400);
    await page.screenshot({
      path: join(root,
        "../your_files/raxor-approval-patch-2026-12-27.png"),
    });
    await patchCard.getByRole("button", { name: "Allow Once" }).click();
    await expect(patchCard.locator('[data-slot="approval-receipt"]'))
      .toContainText("Decided: allow once", { timeout: 20_000 });
    await expect(page.getByText(/Tool result seen:/).last())
      .toBeVisible({ timeout: 20_000 });
    await expect.poll(() =>
      readFileSync(join(wsRoot, "note.txt"), "utf8"),
      { timeout: 15_000 }).toBe("hello patched tool loop\n");
    expect(readFileSync(join(wsRoot, "src/patched.py"), "utf8"))
      .toContain("def patched():");

    // Always Allow with exact-file scope: decision body carries
    // grant_scope/grant_pattern, receipt names the pattern, and
    // the Grants dialog lists scope/pattern/expiry with Revoke.
    await page.getByPlaceholder(/Send a message/)
      .fill("tooltest write src/hello.rs");
    await page.getByRole("button", { name: "Send" }).click();
    const grantCard = page.locator(
      '[data-slot="llm-tool-approval"]').last();
    await expect(grantCard.getByRole("button",
      { name: "Allow Once" })).toBeVisible({ timeout: 20_000 });
    await grantCard.locator('[data-slot="approval-scope-selector"]')
      .getByRole("radio", { name: "Exact file" }).click();
    await grantCard.getByRole("button",
      { name: "Always Allow (exact file)" }).click();
    await expect(grantCard.locator(
      '[data-slot="approval-receipt"]'))
      .toContainText("Decided: always allow", { timeout: 20_000 });
    await expect(grantCard.locator(
      '[data-slot="approval-receipt"]')).toContainText("hello.rs");
    const alwaysBody = decisionBodies[decisionBodies.length - 1];
    expect(alwaysBody.decision).toBe("always_allow");
    expect(alwaysBody.grant_scope).toBe("exact");
    expect(alwaysBody.grant_pattern).toContain("src/hello.rs");
    const grantsDlg = await openDialog(page, "Capability grants");
    const grantRow = grantsDlg.locator('[data-slot="grant-row"]')
      .filter({ hasText: "hello.rs" }).first();
    await expect(grantRow).toBeVisible({ timeout: 15_000 });
    await expect(grantRow.locator('[data-slot="grant-scope"]'))
      .toHaveText("exact");
    await expect(grantRow.locator('[data-slot="grant-pattern"]'))
      .toContainText("hello.rs");
    await expect(grantRow.locator('[data-slot="grant-expiry"]'))
      .toContainText(/no expiry|expires/);
    await expect(grantRow.getByRole("button", { name: /Revoke/ }))
      .toBeVisible();
    await page.getByRole("button",
      { name: "Close Capability grants", exact: true }).click()
      .catch(() => undefined);

    // Reload: auto-reconnects (no ACP dialog), persisted tool
    // steps + approval receipts restore.
    await page.reload();
    await expect(page.getByPlaceholder(/Send a message/))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toHaveCount(0);
    await expect(page.locator("details.rx-tool-step").first())
      .toBeVisible({ timeout: 15_000 });
    await expect(page.getByText(/Tool result seen:/).first())
      .toBeVisible({ timeout: 15_000 });
  });

test("direct LLM narration+reasoning fold into segment, live+reload",
  async ({ page }) => {
    // Qwen4 real shape: reasoning_content + short narration
    // before each tool call must fold into one Thought segment,
    // not accumulate as a paragraph above the tool group live
    // and interleaved rows after reload (LI 2026-12-30).
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-narr-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "hello narration\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-narration-e2e", name: "Fake LLM narration",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [] },
      }),
    });
    expect(created.ok).toBeTruthy();
    await page.goto("/");
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-narration-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);
    await page.getByPlaceholder(/Send a message/)
      .fill("narrationtest read note.txt twice");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Narration rounds done."))
      .toBeVisible({ timeout: 20_000 });
    const assertFolded = async (shot: string) => {
      const seg = page.locator("[data-slot=\"segment-group\"]").first();
      await expect(seg).toBeVisible();
      await expect(seg).not.toHaveAttribute("open", "");
      await expect(seg.locator("> summary")).toContainText("Thought");
      await expect(seg.locator("> summary"))
        .toContainText("2 tool calls");
      // Narration rounds are inside the fold, not paragraphs
      // above it; expanded they are separate paragraphs.
      await expect(page.getByText("Let me check the first file."))
        .toBeHidden();
      await seg.locator("> summary").click();
      const nested = seg.locator("details.rx-segment-group > summary")
        .filter({ hasNotText: "tool calls" });
      for (let i = 0; i < await nested.count(); i++)
        await nested.nth(i).click();
      await expect(seg).toContainText("Let me check the first file.");
      await expect(seg).toContainText("Now let me check it again.");
      await expect(seg).not.toContainText("file.Now");
      await page.screenshot({ path: shot });
    };
    await assertFolded(
      "../../your_files/raxor-narration-segment-live-2026-12-30.png");
    await page.reload();
    await expect(page.getByText("Narration rounds done."))
      .toBeVisible({ timeout: 15_000 });
    await assertFolded(
      "../../your_files/raxor-narration-segment-reload-2026-12-30.png");
  });

test("structured compaction note + profile limit fields + screenshot",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-compact-ws-"));
    writeFileSync(join(wsRoot, "big.txt"),
      Array.from({ length: 3000 }, (_, i) =>
        `line ${i} padding padding`).join("\n"));
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-compact-e2e", name: "Fake LLM compaction",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true,
          builtin: ["read"], mcp_servers: [],
          max_turns: 60, execution_deadline_secs: 1800,
          per_turn_timeout_secs: 600, context_window_tokens: 4000,
          compaction_trigger_percent: 50, tool_result_max_chars: 20000 },
      }),
    });
    expect(created.ok).toBeTruthy();

    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-compact-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Profile editor shows the configurable limits.
    const agentDlg = await openDialog(page, "Agent");
    await expect(agentDlg.getByLabel("LLM max tool turns"))
      .toHaveValue("60", { timeout: 15_000 });
    await expect(agentDlg.getByLabel("LLM execution deadline seconds"))
      .toHaveValue("1800");
    await expect(agentDlg.getByLabel("LLM context window tokens"))
      .toHaveValue("4000");
    await page.getByRole("button", { name: "Close Agent", exact: true })
      .click();

    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("compacttest read big.txt");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText("Compaction e2e done"))
      .toBeVisible({ timeout: 30_000 });
    const note = page.locator('[data-slot="compaction-note"]')
      .filter({ hasText: "llm_summary" }).first();
    await expect(note).toBeVisible();
    await expect(note).toContainText("llm_summary");
    await note.locator('[data-slot="compaction-summary"] summary').click();
    await expect(note).toContainText("Objective");
    await expect(note).toContainText("Next Move");
    await page.screenshot({
      path: join(root, "../your_files/raxor-compaction-2026-12-27.png"),
      fullPage: true,
    });
  });

test("context ring uses provider metadata; malformed tool call recovered",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-malformed-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "malformed recovery works\n");
    // No context_window_tokens on the profile: ring must resolve
    // 65536 from provider /models metadata, not hardcoded 128k.
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-malformed-e2e", name: "Fake LLM malformed",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [] },
      }),
    });
    expect(created.ok).toBeTruthy();

    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-malformed-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    const ring = page.locator('[data-slot="context-display"] button');
    await ring.click();
    const breakdown = page.locator(".rx-context-breakdown");
    await expect(breakdown).toContainText("65,536", { timeout: 15_000 });
    await expect(breakdown).toContainText("provider model metadata");
    await expect(breakdown).not.toContainText("128,000");
    await ring.click();

    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("malformedtest read note.txt");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.getByText(/Recovered tool result:.*malformed recovery/))
      .toBeVisible({ timeout: 20_000 });
    await expect(page.getByText(/recovered 1 structured call/))
      .toBeVisible();
    await page.screenshot({
      path: join(root, "../your_files/raxor-context-malformed-2026-12-27.png"),
      fullPage: true,
    });
  });

test("context ring: both windows edited to 128k in UI, ring shows 128k",
  async ({ page }) => {
    // LI 2026-12-29: context_window + effective both 128k, ring
    // stuck at 64,000. Create at defaults, edit via profile UI.
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-ring128-e2e", name: "Fake LLM ring 128k",
        executor_kind: "llm", agent_id: "", llm_preset: "omlx",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [] },
      }),
    });
    expect(created.ok).toBeTruthy();
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-ring128-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    const agentDlg = await openDialog(page, "Agent");
    await agentDlg.getByLabel("LLM context window tokens")
      .fill("128000");
    await agentDlg.getByLabel("LLM effective context window tokens")
      .fill("128000");
    await agentDlg.getByRole("button",
      { name: "Save profile (new revision)" }).click();
    await expect(agentDlg.getByText(/Profile saved as revision/))
      .toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "Close Agent", exact: true })
      .click();
    const ring = page.locator('[data-slot="context-display"] button');
    await ring.click();
    const breakdown = page.locator(".rx-context-breakdown");
    await expect(breakdown).toContainText("128,000", { timeout: 15_000 });
    await expect(breakdown).toContainText("effective window");
    await expect(breakdown).not.toContainText("64,000");
    await page.screenshot({
      path: join(root, "../your_files/raxor-context-ring-128k-2026-12-29.png"),
    });
  });

test("slow local prefill: transient heartbeat status, then reply",
  async ({ page }) => {
    // oMLX preset + explicit local-mode knobs via API: 1s heartbeat
    // so the ~3s fake prefill produces visible status updates.
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-slow-prefill-e2e", name: "Fake oMLX slow prefill",
        executor_kind: "llm", agent_id: "", llm_preset: "omlx",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: [], mcp_servers: [],
          local_mode: true, prefill_watchdog_secs: 30,
          heartbeat_secs: 1, adaptive_context: true },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();

    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-slow-prefill-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Profile editor round-trips the local-mode fields.
    const agentDlg = await openDialog(page, "Agent");
    await expect(agentDlg.getByLabel("LLM local mode"))
      .toBeChecked({ timeout: 15_000 });
    await expect(agentDlg.getByLabel("LLM prefill watchdog seconds"))
      .toHaveValue("30");
    await expect(agentDlg.getByLabel("LLM heartbeat seconds"))
      .toHaveValue("1");
    await expect(agentDlg.getByLabel("LLM adaptive context"))
      .toBeChecked();
    await expect(agentDlg.getByLabel("LLM max tokens"))
      .toHaveAttribute("placeholder", "4096");
    await page.getByRole("button", { name: "Close Agent", exact: true })
      .click();

    await page.getByPlaceholder(/Send a message/)
      .fill("slowprefilltest hello");
    await page.getByRole("button", { name: "Send" }).click();

    // While the provider is still prefilling (first token ~3s
    // out), exactly one transient status line is visible.
    const status = page.locator('[data-slot="prefill-status"]');
    await expect(status).toBeVisible({ timeout: 10_000 });
    await expect(status).toHaveCount(1);
    await expect(status).toContainText(/Prefilling/, { timeout: 10_000 });
    await page.screenshot({
      path: join(root,
        "../your_files/raxor-omlx-robust-2026-12-27.png"),
    });

    // Reply lands and the heartbeat status clears (transient only:
    // nothing persisted, reload shows no prefill note).
    await expect(page.getByText("Slow prefill reply done"))
      .toBeVisible({ timeout: 20_000 });
    await expect(status).toHaveCount(0);
    await page.reload();
    await expect(page.getByText("Slow prefill reply done"))
      .toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-slot="prefill-status"]'))
      .toHaveCount(0);
  });

test("context ring live during run: provider count, not thread estimate",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-ring-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "ring note\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-context-ring-e2e", name: "Fake LLM context ring",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [], context_window_tokens: 32000,
          heartbeat_secs: 1 },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-context-ring-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("contextringtest read note.txt");
    await page.getByRole("button", { name: "Send" }).click();

    // Mid-run (turn 2 prefilling): ring shows live projected
    // >= 9,435 of 32,000 with labelled source + trigger.
    const ring = page.locator('[data-slot="context-display"] button');
    await expect(ring).toContainText(/9\.\dk\/32k/, { timeout: 15_000 });
    await ring.click();
    const breakdown = page.locator(".rx-context-breakdown");
    await expect(breakdown).toContainText(/9,[4-9]\d\d \/ 32,000 tokens/);
    await expect(breakdown)
      .toContainText("Projected from provider-reported input_tokens");
    await expect(breakdown).toContainText(/Compaction triggers at [\d,]+ tokens/);
    await expect(breakdown).not.toContainText("Estimate from thread text");
    await page.screenshot({
      path: join(root, "../your_files/raxor-context-ring-2026-12-28.png"),
    });
    await ring.click();

    await expect(page.getByText("Context ring reply done"))
      .toBeVisible({ timeout: 20_000 });
    await ring.click();
    await expect(breakdown).toContainText("9,800 / 32,000 tokens");
    await expect(breakdown)
      .toContainText("Provider-reported input_tokens (last turn).");
    await ring.click();

    // Reload: live /context state is gone, so the ring must be
    // restored from the persisted last provider count
    // (last_context on GET /conversations/{id}/usage) — never
    // back to a thread-text estimate (LI 2026-12-28: 4,643/32,000
    // shown while 13,311 prefilled).
    await page.reload();
    await expect(page.getByText("Context ring reply done"))
      .toBeVisible({ timeout: 15_000 });
    await expect(ring).toContainText(/9\.8k\/32k/, { timeout: 15_000 });
    await ring.click();
    await expect(breakdown).toContainText("9,800 / 32,000 tokens");
    await expect(breakdown).toContainText(
      "Provider-reported input_tokens from the last completed "
      + "provider request (persisted");
    await expect(breakdown).not.toContainText("Estimate from thread text");
  });

test("steer v1: inject at turn boundary, queue still offered",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-steer-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "steer note\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-steer-e2e", name: "Fake LLM steer",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [], heartbeat_secs: 1 },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-steer-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("steertest read note.txt then answer");
    await page.getByRole("button", { name: "Send" }).click();

    // While running: both Queue and Steer offered (direct LLM).
    await expect(page.getByRole("button", { name: "Queue message" }))
      .toBeVisible({ timeout: 15_000 });
    const steerBtn = page.getByRole("button", { name: "Steer message" });
    await expect(steerBtn).toBeVisible();
    await page.getByPlaceholder(/Queue or Steer/)
      .fill("also mention beta in the final answer");
    await expect(steerBtn).toBeEnabled();
    await steerBtn.click();
    await expect(page.locator('[data-slot="steer-chip"]'))
      .toContainText("also mention beta");
    await expect(page.locator('[data-slot="steer-chip"]'))
      .toContainText("applies at next turn boundary");
    await page.screenshot({
      path: join(root, "../your_files/raxor-steer-2026-12-28.png"),
    });

    // Applied at the boundary after the slow final turn; the
    // loop continues instead of finishing, final reflects steer.
    await expect(page.locator('[data-slot="steer-note"]'))
      .toContainText(/Steered at turn \d+: also mention beta/,
        { timeout: 25_000 });
    await expect(page.getByText(
      /Steer applied, final answer incorporates: also mention beta/))
      .toBeVisible({ timeout: 25_000 });

    // Reload: steer note + final persist (labelled user message).
    await page.reload();
    await expect(page.locator('[data-slot="steer-note"]'))
      .toContainText(/also mention beta/, { timeout: 15_000 });
    await expect(page.getByText(/Steer applied, final answer/))
      .toBeVisible({ timeout: 15_000 });
  });

test("steer fallback: 409/no channel auto-queues, labelled not failed",
  async ({ page }) => {
    const wsRoot = mkdtempSync(join(tmpdir(), "raxor-pw-steerfb-ws-"));
    writeFileSync(join(wsRoot, "note.txt"), "steer note\n");
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-steer-fallback-e2e", name: "Fake LLM steer fallback",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: ["read"],
          mcp_servers: [], heartbeat_secs: 1 },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();
    // Old server / run without inbox: steer answers 409.
    await page.route("**/conversations/*/steer", (route) =>
      route.fulfill({
        status: 409, contentType: "application/json",
        body: JSON.stringify({ error:
          "no direct-LLM run is active for this conversation" }),
      }));
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-steer-fallback-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    await openDialog(page, "Workspace");
    await page.getByLabel("Workspace root path").fill(wsRoot);
    await page.getByRole("button", { name: "Register workspace" }).click();
    await page.getByRole("button", { name: "Close Workspace", exact: true })
      .click().catch(() => undefined);

    await page.getByPlaceholder(/Send a message/)
      .fill("steertest read note.txt then answer");
    await page.getByRole("button", { name: "Send" }).click();
    const steerBtn = page.getByRole("button", { name: "Steer message" });
    await expect(steerBtn).toBeVisible({ timeout: 15_000 });
    await page.getByPlaceholder(/Queue or Steer/)
      .fill("fallback queued follow-up");
    await steerBtn.click();
    // Labelled queued chip, not STEER FAILED.
    const chip = page.locator('[data-slot="steer-chip"]');
    await expect(chip).toHaveAttribute("data-status", "queued",
      { timeout: 15_000 });
    await expect(chip).toContainText("Queued");
    await expect(chip).toContainText("steer unavailable");
    await expect(page.getByText("Steer failed")).toHaveCount(0);
    // The queued prompt dispatches when the run settles.
    await expect(page.getByText("Initial answer before steering.")
      .first()).toBeVisible({ timeout: 25_000 });
    await expect(page.locator(".rx-bubble-user")
      .filter({ hasText: "fallback queued follow-up" }).first())
      .toBeVisible({ timeout: 25_000 });
  });

test("cancelled turn: static cancelled icon, no animated dots",
  async ({ page }) => {
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-cancel-e2e", name: "Fake LLM cancel",
        executor_kind: "llm", agent_id: "", llm_preset: "omlx",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: [], mcp_servers: [],
          local_mode: true, prefill_watchdog_secs: 30,
          heartbeat_secs: 1, adaptive_context: true },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-cancel-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();
    await page.getByPlaceholder(/Send a message/)
      .fill("slowprefilltest cancel me");
    await page.getByRole("button", { name: "Send" }).click();
    await expect(page.locator('[data-slot="prefill-status"]'))
      .toBeVisible({ timeout: 10_000 });
    await page.getByRole("button", { name: "Stop" }).click();
    // Static cancelled icon (indicator and/or prefill row), and
    // no animated typing dots remain anywhere in the turn.
    await expect(page.locator(
      '[data-slot="cancelled-indicator"], '
      + '[data-slot="prefill-status"][data-cancelled="true"]')
      .first()).toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".rx-typing-dots")).toHaveCount(0);
  });

test("parallel mode: Enter starts independent run, never queues",
  async ({ page }) => {
    // Owner 2027-01-02: Parallel selected, sent "hi" with Enter,
    // got a QUEUED chip — Enter bypassed DispatchControls and
    // submitted to assistant-ui's queue.
    const created = await fetch(BASE + "/api/v1/profiles", {
      method: "POST",
      headers: { authorization: `Bearer ${token}`,
        "content-type": "application/json" },
      body: JSON.stringify({
        id: "llm-parallel-enter-e2e", name: "Fake LLM parallel",
        executor_kind: "llm", agent_id: "", llm_preset: "generic",
        llm_base_url: providerBaseUrl, llm_model: MODEL,
        approval_policy_id: "default",
        llm_tools_json: { enabled: true, builtin: [], mcp_servers: [] },
      }),
    });
    expect(created.ok, await created.clone().text()).toBeTruthy();
    await page.addInitScript(() =>
      localStorage.setItem("raxor-dispatch-mode", "parallel"));
    await page.goto("/");
    await expect(page.getByRole("dialog",
      { name: "ACP service", exact: true })).toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder(/Send a message/)).toBeVisible();
    const dlg = await openDialog(page, "ACP service");
    await dlg.getByLabel("Profile", { exact: true })
      .selectOption("llm-parallel-enter-e2e");
    await page.getByRole("button",
      { name: "Close ACP service", exact: true }).click();

    // Main run stays busy ~3s (slow prefill); send "hi" by Enter.
    await page.getByPlaceholder(/Send a message/)
      .fill("slowprefilltest main run");
    await page.getByRole("button", { name: "Send" }).click();
    const input = page.getByPlaceholder(/Parallel follow-up/);
    await expect(input).toBeVisible({ timeout: 10_000 });
    await input.fill("hi");
    await input.press("Enter");
    const chip = page.locator('[data-slot="parallel-chip"]');
    await expect(chip).toBeVisible({ timeout: 10_000 });
    await expect(chip).toContainText("hi");
    await expect(page.locator('[data-slot="queued-message"]'))
      .toHaveCount(0);
  });
