import { defineConfig } from "@playwright/test";

// Browser E2E for the chat UI: Vite dev server (workspace-source alias, no
// package build needed) against a real raxor-server + fake ACP agent,
// spawned by the spec itself. Requires:
//   cargo build -p raxor-server -p raxor-fake-agent
//   pnpm --filter @raxor/e2e exec playwright install chromium
export default defineConfig({
  testDir: "./browser",
  timeout: 60_000,
  workers: 1,
  use: {
    baseURL: "http://127.0.0.1:5173",
    // Sandboxes where the Playwright CDN is blocked can point
    // at a system/puppeteer Chrome instead of downloading.
    ...(process.env.RAXOR_CHROMIUM_PATH
      ? { launchOptions: {
          executablePath: process.env.RAXOR_CHROMIUM_PATH } }
      : {}),
  },
  webServer: {
    command: "./node_modules/.bin/vite",
    cwd: "../apps/raxor-ui",
    url: "http://127.0.0.1:5173",
    reuseExistingServer: !process.env.CI,
    timeout: 60_000,
    env: { VITE_RAXOR_SERVER: "http://127.0.0.1:18788" },
  },
});
