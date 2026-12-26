import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

// RSI R5 user path (VM-verifiable part): export a signed package,
// install it through the Packages dialog grant review (declared
// vs granted, approve), see provenance in the installed list,
// and prove a tampered bundle is rejected in the review and a
// grant exceeding the signed manifest is rejected by the API.
// Runtime grant enforcement is covered by the Rust acceptance
// tests; sandbox escape evidence inherits the R4 L4 gate.
const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const serverBin = join(root, "target/debug/raxor-server");
const fakeBin = join(root, "target/debug/raxor-fake-agent");
const BASE = "http://127.0.0.1:18788";

let proc: ChildProcess | undefined;
let token = "";
let bundle: any;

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

test.beforeAll(async () => {
  test.skip(!existsSync(serverBin) || !existsSync(fakeBin),
    "server/fake binaries not built: cargo build -p raxor-server -p raxor-fake-agent");
  const lake = mkdtempSync(join(tmpdir(), "raxor-pw-r5-"));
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

  // Author + export a signed package through the API.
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
  const exported = await api("/api/v1/packages/export", {
    name: "com.example.greet",
    version: "1.0.0",
    description: "greeting pack",
    template_ids: [tpl.body.id],
    skills: [{ name: "greet-skill", description: "", body: "Greet warmly." }],
  });
  expect(exported.status).toBe(200);
  expect(exported.body.signature_status).toBe("valid");
  bundle = exported.body.bundle;
});

test.afterAll(() => {
  proc?.kill();
});

test("R5 install flow: grant review approve, provenance, tamper + excess rejection",
  async ({ page }) => {
    // Exceed-effects rejection at the API: granting workspace
    // write when the signed manifest declares only effect:pure.
    const excess = await api("/api/v1/packages/install", {
      bundle,
      decision: "approve",
      granted_capabilities: ["effect:pure", "workspace:write"],
    });
    expect(excess.status).toBe(400);
    expect(excess.body.error).toContain("exceed");

    await page.setViewportSize({ width: 1400, height: 950 });
    await page.goto("/?theme=dark");
    await expect(page.getByRole("dialog", { name: "ACP service", exact: true }))
      .toBeVisible();
    await page.getByLabel("API key").fill(token);
    await page.getByRole("button", { name: "Connect" }).click();
    await expect(page.getByPlaceholder("Send a message…")).toBeVisible();

    await page.keyboard.press("Control+k");
    await page.locator('.rx-palette [data-action-id="packages"]').click();
    const dialog = page.getByRole("dialog",
      { name: "Packages", exact: true });
    await expect(dialog).toBeVisible();
    await expect(dialog.locator('[data-slot="package-signing-key"]'))
      .toContainText("fingerprint", { timeout: 15_000 });

    // Paste the bundle and preview the grant review.
    await dialog.getByLabel("Package bundle JSON")
      .fill(JSON.stringify(bundle));
    await dialog.getByRole("button", { name: "Preview grant review" }).click();
    const preview = dialog.locator('[data-slot="package-preview"]');
    await expect(preview).toContainText("com.example.greet 1.0.0",
      { timeout: 15_000 });
    await expect(preview).toContainText("this server's key");
    await expect(preview).toContainText("Declared capabilities:");
    await expect(preview.getByLabel("Grant effect:pure")).toBeChecked();

    // Approve with the declared grant.
    await preview.getByRole("button",
      { name: "Approve install with selected grants" }).click();
    await expect(dialog).toContainText(
      "Installed com.example.greet 1.0.0", { timeout: 15_000 });
    const installed = dialog.locator('[data-slot="package-install"]');
    await expect(installed).toContainText("installed");
    await expect(installed).toContainText("fingerprint");
    await expect(installed).toContainText("granted: effect:pure");
    await expect(installed).toContainText("skill:greet-skill");

    // Tamper with the bundle: review flags the invalid signature
    // and approve is disabled.
    const tampered = JSON.parse(JSON.stringify(bundle));
    tampered.manifest.description = "tampered";
    await dialog.getByLabel("Package bundle JSON")
      .fill(JSON.stringify(tampered));
    await dialog.getByRole("button", { name: "Preview grant review" }).click();
    await expect(preview).toContainText("SIGNATURE INVALID",
      { timeout: 15_000 });
    await expect(preview.getByRole("button",
      { name: "Approve install with selected grants" })).toBeDisabled();

    // Deny records the denial without touching the install.
    await preview.getByRole("button", { name: "Deny" }).click();
    await expect(dialog).toContainText("Denied com.example.greet",
      { timeout: 15_000 });
    await expect(installed).toContainText("installed");

    // Remove revokes and archives.
    await dialog.getByRole("button",
      { name: "Remove com.example.greet" }).click();
    await expect(dialog).toContainText("Removed com.example.greet",
      { timeout: 15_000 });
    await expect(installed).toContainText("removed");
  });
