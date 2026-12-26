import { test, expect } from "@playwright/test";
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, mkdirSync, readFileSync, writeFileSync, existsSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// Git handler registry: add a local handler repo -> review the
// pending diff -> confirm registration -> browse/search -> spec
// view -> run a template whose transition uses the script handler
// (server auto-pins it at publish). Ends with the Handlers dialog
// open on the browser (screenshot-ready state).
//
// Backend contract (docs/HANDLER-REGISTRY.md): one directory per
// handler, handlers/<namespace...>/<name>/handler.toml + entry
// source (main.py|main.ts|main.sh) + optional README.md. The key
// is the path segments joined with "." (demo/echo -> demo.echo).
// Scripts read the stdin envelope {input, args, params, inputs,
// context} and write one JSON value to stdout.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";
let handlerRepo = "";

function makeHandlerRepo(): string {
  const dir = mkdtempSync(join(tmpdir(), "raxor-pw-handlers-"));
  const handlerDir = join(dir, "handlers", "demo", "echo");
  mkdirSync(handlerDir, { recursive: true });
  writeFileSync(join(handlerDir, "handler.toml"), [
    'version = "0.1.0"',
    "schema_version = 1",
    'language = "python"',
    'entry = "main.py"',
    'description = "Echo a greeting back as JSON"',
    'effect_class = "pure"',
    "mutating = false",
    'tags = ["demo", "echo"]',
    "input_schema = '''",
    '{"type":"object","properties":{"name":{"type":"string"}}}',
    "'''",
    "output_schema = '''",
    '{"type":"object","required":["greeting"],"properties":'
      + '{"greeting":{"type":"string"},"echo":{"type":"object"}}}',
    "'''",
    "",
    "[permissions]",
    "network = false",
    'workspace = "none"',
    "env = []",
    "",
  ].join("\n"));
  writeFileSync(join(handlerDir, "main.py"), [
    '"""demo.echo — envelope JSON on stdin, JSON on stdout."""',
    "import json",
    "import sys",
    "",
    "",
    "def main() -> None:",
    "    raw = sys.stdin.read()",
    "    envelope = json.loads(raw) if raw.strip() else {}",
    '    input_data = envelope.get("input") or {}',
    '    name = input_data.get("name") or "world"',
    '    json.dump({"greeting": f"hello {name}", "echo": input_data}, sys.stdout)',
    "",
    "",
    'if __name__ == "__main__":',
    "    main()",
    "",
  ].join("\n"));
  writeFileSync(join(handlerDir, "README.md"),
    "# demo.echo\n\nEcho a greeting back as JSON.\n");
  writeFileSync(join(dir, "README.md"), "# Demo handlers\n");
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: dir, stdio: "pipe" });
  git("init", "-b", "main");
  git("config", "user.email", "handlers@example.invalid");
  git("config", "user.name", "Handler Fixture");
  git("add", "-A");
  git("commit", "-m", "demo.echo handler");
  return dir;
}

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  handlerRepo = makeHandlerRepo();
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-hr-"));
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
});

test.afterAll(() => proc?.kill());

test("handler registry: add repo, review, confirm, browse, run", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
    .toBeVisible();
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Send a message…")).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Connected");

  // Palette launch (distinct Blocks icon) -> Handlers dialog.
  await page.keyboard.press("Control+k");
  await expect(page.locator(
    '[data-action-id="handler-registry"] svg.lucide-blocks')).toBeVisible();
  await page.locator('.rx-palette [data-action-id="handler-registry"]')
    .click();
  const dialog = page.getByRole("dialog", { name: "Handlers", exact: true });
  await expect(dialog).toBeVisible();

  // The auto-initialised local registry is registered by default:
  // Local badge + lake path shown, draft export defaults to it.
  await dialog.getByRole("button", { name: "Repositories", exact: true })
    .click();
  await expect(dialog.locator('[data-slot="handler-repo-local-badge"]'))
    .toBeVisible({ timeout: 10_000 });
  await expect(dialog.locator('[data-slot="handler-repo-path"]'))
    .toContainText("Local path:");
  // Local merge UI: git status line; push/merge wait for a remote
  // (explicit only, never automatic/forced).
  await expect(dialog.locator('[data-slot="handler-repo-git-status"]'))
    .toContainText("Git status:");
  await expect(dialog.locator('[data-slot="handler-repo-git-status"]'))
    .toContainText("ahead");
  await expect(dialog.getByRole("button", { name: /^Push / }))
    .toBeDisabled();
  await expect(dialog.getByRole("button", { name: /^Merge from remote/ }))
    .toBeDisabled();
  await dialog.getByRole("button", { name: "Draft handler", exact: true })
    .click();
  await expect(dialog.getByLabel("Draft repository"))
    .toHaveValue(/.+/, { timeout: 10_000 });
  await expect(dialog.getByLabel("Draft effect class"))
    .toHaveValue("pure");
  await expect(dialog.getByLabel("Draft workspace permission"))
    .toHaveValue("none");
  await dialog.getByRole("button", { name: "Repositories", exact: true })
    .click();

  // Add the local git repo; registration waits for diff review.
  await dialog.getByLabel("Handler repository source").fill(handlerRepo);
  await dialog.getByLabel("Handler repository name").fill("Demo handlers");
  await dialog.getByRole("button", { name: "Add repository" }).click();
  const diff = dialog.locator('[data-slot="handler-pending-diff"]');
  await expect(diff).toBeVisible({ timeout: 15_000 });
  await expect(diff).toContainText("Pending review");
  await expect(diff).toContainText("1 added");
  await expect(diff).toContainText("demo.echo");
  await expect(diff).toContainText("python");
  await expect(diff).toContainText("pure");

  await diff.getByRole("button", { name: "Confirm registration" }).click();
  await expect(dialog.getByRole("status").filter({ hasText: "Registered" }))
    .toBeVisible({ timeout: 15_000 });
  await expect(diff).toHaveCount(0);
  await expect(dialog.locator('[data-slot="handler-repo-list"]'))
    .toContainText("Demo handlers");

  // Browse + search + spec view.
  await dialog.getByRole("button", { name: "Browse handlers", exact: true })
    .click();
  await dialog.getByLabel("Search handlers").fill("echo");
  const row = dialog.getByRole("button", { name: "Handler demo.echo" });
  await expect(row).toBeVisible({ timeout: 10_000 });
  await row.click();
  const spec = dialog.locator('[data-slot="handler-spec"]');
  await expect(spec).toBeVisible({ timeout: 10_000 });
  await expect(spec).toContainText("demo.echo");
  await expect(spec).toContainText("python");
  await expect(spec).toContainText("Echo a greeting back as JSON");
  await expect(spec).toContainText("Input schema");
  await expect(spec).toContainText("Output schema");

  // Template using the registered handler: import, publish, run.
  await dialog.getByRole("button", { name: "Close Handlers" }).click();
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Create workflow…", exact: true })
    .click();
  const wf = page.getByRole("dialog", { name: "Run workflow", exact: true });
  await wf.getByRole("button", { name: "Import workflow JSON" }).click();
  await expect(wf).toBeVisible();
  await wf.getByLabel("Template name").fill("Handler echo demo");
  await wf.getByLabel("Template JSON").click();
  await page.keyboard.press("Control+a");
  await page.keyboard.insertText(JSON.stringify({
    schema_version: "raxor.workflow-template.v1",
    params: [],
    places: [
      { key: "start", is_start: true },
      { key: "done", is_end: true },
    ],
    // No handler_pin: publishing auto-pins demo.echo from the
    // current registry. Args become the script's envelope input.
    transitions: [{
      key: "echo", handler_key: "demo.echo", args: { name: "raxor" },
    }],
    arcs: [
      { from: "start", to: "echo" },
      { from: "echo", to: "done" },
    ],
  }, null, 2));
  await wf.getByRole("button", { name: "Import and publish" }).click();
  await expect(wf.getByRole("status").filter({ hasText: "Published" }))
    .toBeVisible({ timeout: 15_000 });
  await expect(wf.getByLabel("Workflow template"))
    .toContainText("Handler echo demo");
  // One click beside the dropdown (no params): output in chat.
  await wf.getByRole("button", { name: "Run workflow now" }).click();
  await expect(wf).toBeHidden({ timeout: 10_000 });
  await expect(page.getByText(/hello raxor/).last())
    .toBeVisible({ timeout: 20_000 });

  // Diagram-centric editor: the transition box shows only key +
  // handler key; the script itself is edited in the inspector.
  await page.keyboard.press("Control+k");
  await page.getByRole("button", { name: "Run workflow…", exact: true }).click();
  await expect(wf).toBeVisible();
  await wf.locator(".react-flow__node", { hasText: "demo.echo" }).click();
  const scriptEditor = wf.locator('[data-slot="workflow-script-editor"]');
  await expect(scriptEditor).toBeVisible({ timeout: 10_000 });
  await expect(wf.getByLabel("Script source for demo.echo"))
    .toContainText(/hello|echo/i);
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.waitForTimeout(500);
  await page.screenshot({
    path: "../../your_files/raxor-workflow-editor-2026-12-25.png",
  });

  // Screenshot-ready end state: Handlers dialog open on the browser,
  // search applied, spec selected.
  await wf.getByRole("button", { name: "Close Run workflow" }).click();
  await page.keyboard.press("Control+k");
  await page.locator('.rx-palette [data-action-id="handler-registry"]')
    .click();
  await expect(dialog).toBeVisible();
  await dialog.getByLabel("Search handlers").fill("echo");
  await dialog.getByRole("button", { name: "Handler demo.echo" }).click();
  await expect(dialog.locator('[data-slot="handler-spec"]'))
    .toContainText("demo.echo", { timeout: 10_000 });
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.waitForTimeout(500);
  await page.screenshot({
    path: "../../your_files/raxor-handler-registry-2026-12-25.png",
  });

  // Ribbon: grouped blocks open, then collapsed to the slim header.
  await dialog.getByRole("button", { name: "Close Handlers" }).click();
  await expect(page.locator('[data-slot="ribbon"]')).toBeVisible();
  await page.screenshot({
    path: "../../your_files/raxor-ribbon-2026-12-25.png",
  });
  await page.getByRole("button", { name: "Collapse ribbon" }).click();
  await expect(page.locator('[data-slot="ribbon"]')).toHaveCount(0);
  await page.screenshot({
    path: "../../your_files/raxor-ribbon-closed-2026-12-25.png",
  });
});
