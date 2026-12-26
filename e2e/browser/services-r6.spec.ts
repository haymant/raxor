import { test, expect } from "@playwright/test";
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, mkdirSync, readFileSync, writeFileSync, existsSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R6 user path (VM-verifiable part): a fake long-running
// service handler is registered, created + started from the
// Services dialog, reaches running/healthy on its allocated
// loopback port, shows bounded logs and artifacts, previews
// index.html locally, restarts, stops, and deletes. Port
// conflict + preview traversal are refused at the API.
// Quotas ride the R4 sandbox policy (partial); L4 Mac
// port/process evidence is still required for green.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";

async function api(path: string, body?: any, method?: string) {
  const res = await fetch(BASE + path, {
    method: method ?? (body === undefined ? "GET" : "POST"),
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}

function makeHandlerRepo(): string {
  const dir = mkdtempSync(join(tmpdir(), "raxor-pw-r6-handlers-"));
  const handlerDir = join(dir, "handlers", "demo", "web");
  mkdirSync(handlerDir, { recursive: true });
  writeFileSync(join(handlerDir, "handler.toml"), [
    'version = "1.0.0"',
    "schema_version = 1",
    'language = "python"',
    'entry = "main.py"',
    'description = "Fake long-running web service"',
    'effect_class = "pure"',
    "mutating = false",
    "tags = []",
    "input_schema = '''",
    '{"type":"object"}',
    "'''",
    "output_schema = '''",
    '{"type":"object"}',
    "'''",
    "",
    "[permissions]",
    "network = true",
    'workspace = "none"',
    "env = []",
    "",
  ].join("\n"));
  writeFileSync(join(handlerDir, "main.py"), [
    "import json, os, sys",
    "from http.server import BaseHTTPRequestHandler, HTTPServer",
    "sys.stdin.read()",
    'port = int(os.environ["PORT"])',
    'artifact = os.environ["RAXOR_ARTIFACT_DIR"]',
    "os.makedirs(artifact, exist_ok=True)",
    'with open(os.path.join(artifact, "index.html"), "w") as f:',
    '    f.write("<h1>fake service preview</h1>")',
    'print(f"listening on {port}", flush=True)',
    "class H(BaseHTTPRequestHandler):",
    "    def do_GET(self):",
    '        body = b"ok" if self.path == "/healthz" else b"hello service"',
    "        self.send_response(200)",
    '        self.send_header("content-type", "text/plain")',
    "        self.end_headers()",
    "        self.wfile.write(body)",
    "    def log_message(self, *a):",
    '        print("request", self.path, flush=True)',
    'HTTPServer(("127.0.0.1", port), H).serve_forever()',
    "",
  ].join("\n"));
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: dir, stdio: "pipe" });
  git("init", "-b", "main");
  git("config", "user.email", "r6@example.invalid");
  git("config", "user.name", "R6 Fixture");
  git("add", "-A");
  git("commit", "-m", "demo.web service handler");
  return dir;
}

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-r6-"));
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

  const repo = await api("/api/v1/handler-repos",
    { name: "r6", source: makeHandlerRepo() });
  expect(repo.status).toBe(201);
  const confirmed = await api(
    `/api/v1/handler-repos/${repo.body.id}/confirm`,
    { commit_sha: repo.body.pending_commit });
  expect(confirmed.status).toBe(200);
});

test.afterAll(() => {
  proc?.kill();
});

test("R6 lifecycle: create/start/health/logs/preview/restart/stop/delete",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.locator('.rx-palette [data-action-id="services"]').click();
    const dialog = page.getByRole("dialog",
      { name: "Services", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("Long-running service instances");

    // Create + auto-start from the handler.
    await dialog.getByLabel("Service name").fill("web");
    await dialog.getByLabel("Service handler key").fill("demo.web");
    await dialog.getByRole("button", { name: "Create service" }).click();
    const instance = dialog.locator('[data-slot="service-instance"]');
    await expect(instance).toContainText("web — running · health healthy",
      { timeout: 20_000 });
    await expect(instance).toContainText("127.0.0.1:");
    await expect(instance).toContainText("demo.web");

    // The service really serves on its allocated port; API
    // refuses port conflicts and preview traversal.
    const listed = await api("/api/v1/services");
    const svc = listed.body.items[0];
    const direct = await fetch(svc.url);
    expect(await direct.text()).toContain("hello service");
    const conflict = await api("/api/v1/services", {
      name: "dup",
      source: { kind: "handler", handler_key: "demo.web" },
      port: svc.port,
    });
    expect(conflict.status).toBe(409);
    expect(conflict.body.error).toContain("port_conflict");
    const traversal = await fetch(
      `${BASE}/api/v1/services/${svc.id}/preview/%2e%2e%2fbootstrap-api-key.txt`,
      { headers: { authorization: `Bearer ${token}` } });
    expect([400, 404]).toContain(traversal.status);

    // Logs + artifacts + local preview in the dialog.
    await dialog.getByRole("button", { name: "Logs web" }).click();
    const detail = dialog.locator('[data-slot="service-detail"]');
    await expect(detail).toContainText("listening on", { timeout: 15_000 });
    await expect(detail).toContainText("index.html");
    await detail.getByRole("button", { name: "Preview index.html" }).click();
    await expect(dialog).toContainText("Previewing index.html",
      { timeout: 15_000 });
    const frame = dialog.frameLocator('iframe[title="Artifact preview"]');
    await expect(frame.locator("h1")).toContainText("fake service preview");

    // Restart keeps the port and returns to healthy.
    await dialog.getByRole("button", { name: "Restart web" }).click();
    await expect(instance).toContainText("running · health healthy",
      { timeout: 20_000 });
    await expect(instance).toContainText("restarts 1/0");

    // Stop, then delete frees the allocation.
    await dialog.getByRole("button", { name: "Stop web" }).click();
    await expect(instance).toContainText("stopped", { timeout: 15_000 });
    await dialog.getByRole("button", { name: "Delete web" }).click();
    await expect(dialog).toContainText("No service instances.",
      { timeout: 15_000 });
  });
