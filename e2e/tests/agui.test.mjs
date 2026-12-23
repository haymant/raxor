// Deterministic E2E: real raxor-server + fake ACP agent over HTTP/SSE.
// Playwright browser E2E is documented in README (needs browser download);
// this harness covers the protocol path headlessly in any CI.
import { test, before, after } from "node:test";
import assert from "node:assert";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
let proc, base, token;

before(async () => {
  if (!existsSync(serverBin) || !existsSync(fakeBin)) return;
  const lake = mkdtempSync(join(tmpdir(), "raxor-e2e-"));
  proc = spawn(serverBin, [], { env: { ...process.env,
    RAXOR_LAKE_DIR: lake, RAXOR_BIND: "127.0.0.1:18787",
    RAXOR_FAKE_AGENT_BIN: fakeBin } });
  base = "http://127.0.0.1:18787";
  for (let i = 0; i < 50; i++) {
    try { if ((await fetch(base + "/api/v1/health")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  token = readFileSync(join(lake, "bootstrap-api-key.txt"), "utf8").trim();
});
after(() => proc?.kill());

async function agui(body) {
  const res = await fetch(base + "/ag-ui", { method: "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json",
      accept: "text/event-stream" }, body: JSON.stringify(body) });
  assert.equal(res.status, 200);
  const text = await res.text();
  return text.split("\n").filter((l) => l.startsWith("data:"))
    .map((l) => JSON.parse(l.slice(5)));
}

test("chat + permission interrupt/resume end to end", async (t) => {
  if (!proc) return t.skip("server/fake binaries not built");
  const ev = await agui({ threadId: "e2e-1", runId: "e2e-r1",
    messages: [{ id: "m1", role: "user", content: "permission please" }],
    forwardedProps: {} });
  const fin = ev.find((e) => e.type === "RUN_FINISHED");
  assert.equal(fin.outcome.type, "interrupt");
  const approvalId = fin.outcome.interrupts[0].id;
  const dec = await fetch(`${base}/api/v1/approvals/${approvalId}/decision`,
    { method: "POST", headers: { authorization: `Bearer ${token}`,
      "content-type": "application/json" },
      body: JSON.stringify({ decision: "allow_once" }) });
  assert.equal(dec.status, 200);
  const ev2 = await agui({ threadId: "e2e-1", runId: "e2e-r2", messages: [],
    resume: [{ interruptId: approvalId, status: "resolved",
      payload: { approvalId, decision: "allow_once" } }] });
  const text = ev2.filter((e) => e.type === "TEXT_MESSAGE_CONTENT")
    .map((e) => e.delta).join("");
  assert.match(text, /Permission granted/);
});
