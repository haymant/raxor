import { test, expect } from "@playwright/test";
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import {
  mkdtempSync, readFileSync, existsSync, mkdirSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R7 user path (VM-verifiable part): publish a federated
// index in a local bare git repo, add it as a discovery source
// in the Marketplace dialog, search/filter entries with trust
// labels + provenance, preview the grant review, and install
// through the R5 review. An unsigned entry is listed but its
// approve button stays disabled. A real external package is
// the L5 gate; central hosting (X7) is not built.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";
let bareRepo = "";

async function api(path: string, body?: any) {
  const res = await fetch(BASE + path, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}

function git(cwd: string, args: string[]) {
  execFileSync("git", args, {
    cwd,
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "R7 E2E",
      GIT_AUTHOR_EMAIL: "r7@example.invalid",
      GIT_COMMITTER_NAME: "R7 E2E",
      GIT_COMMITTER_EMAIL: "r7@example.invalid",
    },
    stdio: "pipe",
  });
}

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-r7-"));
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

  // Export two signed packages; strip one's signature to make
  // the unsigned discovery entry.
  const tpl = await api("/api/v1/workflow-templates", {
    name: "Greet",
    publish: true,
    definition: {
      schema_version: "raxor.workflow-template.v1",
      params: [{ name: "prompt", type: "string", required: false,
                 default: "hi" }],
      places: [{ key: "start", is_start: true },
               { key: "done", is_end: true }],
      transitions: [{ key: "map", handler_key: "builtin.map",
                      args: { set: { text: "hello" } } }],
      arcs: [{ from: "start", to: "map" }, { from: "map", to: "done" }],
    },
  });
  expect(tpl.status).toBe(201);
  const greet = await api("/api/v1/packages/export", {
    name: "com.example.greet",
    version: "1.0.0",
    description: "greeting pack",
    template_ids: [tpl.body.id],
    skills: [{ name: "greet-skill", description: "", body: "Greet warmly." }],
  });
  expect(greet.status).toBe(200);
  const unsigned = await api("/api/v1/packages/export", {
    name: "com.example.unsigned",
    version: "1.0.0",
    description: "unsigned pack",
    skills: [{ name: "u-skill", description: "", body: "No signature." }],
  });
  expect(unsigned.status).toBe(200);
  const unsignedBundle = { ...unsigned.body.bundle };
  delete unsignedBundle.signature;

  // Publish index + bundles in a bare git repo (the federated
  // source; no central hosting involved).
  const work = mkdtempSync(join(tmpdir(), "raxor-pw-r7-pub-"));
  mkdirSync(join(work, "packages"));
  writeFileSync(join(work, "packages/greet.json"),
    JSON.stringify(greet.body.bundle));
  writeFileSync(join(work, "packages/unsigned.json"),
    JSON.stringify(unsignedBundle));
  writeFileSync(join(work, "raxor-index.json"), JSON.stringify({
    schema: "raxor.marketplace-index.v1",
    name: "e2e index",
    packages: [
      { name: "com.example.greet", version: "1.0.0",
        description: "greeting pack", author: "alice",
        tags: ["greeting", "demo"], license: "MIT",
        digest: greet.body.digest,
        bundle: { path: "packages/greet.json" } },
      { name: "com.example.unsigned", version: "1.0.0",
        description: "unsigned pack", tags: ["demo"],
        bundle: { path: "packages/unsigned.json" } },
    ],
  }, null, 2));
  git(work, ["init", "-b", "main"]);
  git(work, ["add", "-A"]);
  git(work, ["commit", "-m", "publish index"]);
  bareRepo = join(mkdtempSync(join(tmpdir(), "raxor-pw-r7-bare-")), "index.git");
  git(work, ["clone", "--bare", work, bareRepo]);
});

test.afterAll(() => {
  proc?.kill();
});

test("R7 discovery -> preview -> install via grant review; unsigned refused",
  async ({ page }) => {
    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.locator('.rx-palette [data-action-id="marketplace"]').click();
    const dialog = page.getByRole("dialog",
      { name: "Marketplace", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("no central marketplace host");

    // Add the bare git repo as a discovery source.
    await dialog.getByLabel("Source name").fill("e2e index");
    await dialog.getByLabel("Source location").fill(bareRepo);
    await dialog.getByRole("button", { name: "Add source and refresh" }).click();
    await expect(dialog).toContainText("2 entries discovered",
      { timeout: 20_000 });
    const source = dialog.locator('[data-slot="marketplace-source"]');
    await expect(source).toContainText("e2e index (git)");
    await expect(source).toContainText("status ok");

    // Entries carry trust labels + provenance; nothing installed yet.
    const entries = dialog.locator('[data-slot="marketplace-entry"]');
    await expect(entries).toHaveCount(2);
    await expect(dialog).toContainText("com.example.greet 1.0.0");
    await expect(dialog).toContainText("this server's key");
    await expect(dialog).toContainText("UNSIGNED — install refused");
    await expect(dialog).toContainText("not installed");
    const pkgs = await api("/api/v1/packages");
    expect(pkgs.body.items).toHaveLength(0);

    // Search/filter narrows discovery.
    await dialog.getByLabel("Search packages").fill("unsigned");
    await dialog.getByRole("button", { name: "Search discovery cache" }).click();
    await expect(entries).toHaveCount(1, { timeout: 15_000 });
    await expect(entries.first()).toContainText("com.example.unsigned");

    // Unsigned preview: approve disabled in the grant review.
    await dialog.getByRole("button",
      { name: "Preview com.example.unsigned 1.0.0" }).click();
    const preview = dialog.locator('[data-slot="marketplace-preview"]');
    await expect(preview).toContainText("UNSIGNED", { timeout: 15_000 });
    await expect(preview.getByRole("button",
      { name: "Approve install with selected grants" })).toBeDisabled();
    await preview.getByRole("button", { name: "Deny" }).click();
    await expect(dialog).toContainText("Denied com.example.unsigned",
      { timeout: 15_000 });

    // Back to all entries; install greet through the review.
    await dialog.getByLabel("Search packages").fill("");
    await dialog.getByRole("button", { name: "Search discovery cache" }).click();
    await expect(entries).toHaveCount(2, { timeout: 15_000 });
    await dialog.getByRole("button",
      { name: "Preview com.example.greet 1.0.0" }).click();
    await expect(preview).toContainText("com.example.greet 1.0.0",
      { timeout: 15_000 });
    await expect(preview).toContainText("Declared capabilities:");
    await expect(preview.getByLabel("Grant effect:pure")).toBeChecked();
    await preview.getByRole("button",
      { name: "Approve install with selected grants" }).click();
    await expect(dialog).toContainText(
      "Installed com.example.greet 1.0.0", { timeout: 15_000 });
    await expect(dialog).toContainText("installed (this version)");
    const after = await api("/api/v1/packages");
    // One installed (greet) + one recorded denial (unsigned).
    expect(after.body.items).toHaveLength(2);
    expect(after.body.items.filter((i: any) => i.status === "installed"))
      .toHaveLength(1);
    expect(after.body.items.find((i: any) => i.name === "com.example.greet")
      .status).toBe("installed");
  });
