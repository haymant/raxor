import { test, expect } from "@playwright/test";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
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

async function login(page: import("@playwright/test").Page) {
  await page.goto("/");
  await page.getByLabel("API key").fill(token);
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByPlaceholder("Message the agent…")).toBeVisible();
}

test("chat UI streams agent text and tool call", async ({ page }) => {
  await login(page);
  await expect(page.getByText("Ask the agent to work in your workspace.")).toBeVisible();
  await page.getByPlaceholder("Message the agent…").fill("hi tool");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByText("Hello from fake ACP agent.")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Run shell command").first()).toBeVisible();
});

test("approval card: Allow Once resumes the run", async ({ page }) => {
  await login(page);
  await page.getByPlaceholder("Message the agent…").fill("permission please");
  await page.getByRole("button", { name: "Send" }).click();
  await expect(page.getByRole("alertdialog", { name: "Approval required" }))
    .toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Allow Once" }).click();
  await expect(page.getByText(/Permission granted/)).toBeVisible({ timeout: 15_000 });
});
