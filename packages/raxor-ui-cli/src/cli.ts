#!/usr/bin/env node
// @raxor.ai/cli — launch raxor-server locally and open the RAXOR UI.
// Usage: npx @raxor.ai/cli [--port 8787] [--lake DIR] [--no-open]
//        [--server-bin PATH] [--ui-url URL]
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, createWriteStream, chmodSync } from "node:fs";
import { homedir, platform, arch } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export interface CliOptions {
  port: number;
  lakeDir: string;
  open: boolean;
  serverBin?: string;
  uiUrl: string;
}

export function parseArgs(argv: string[]): CliOptions {
  const opts: CliOptions = {
    port: 8787,
    lakeDir: join(homedir(), ".raxor"),
    open: true,
    uiUrl: process.env.RAXOR_UI_URL ?? "http://127.0.0.1:5173",
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--port") opts.port = Number(argv[++i]);
    else if (a === "--lake") opts.lakeDir = argv[++i];
    else if (a === "--no-open") opts.open = false;
    else if (a === "--server-bin") opts.serverBin = argv[++i];
    else if (a === "--ui-url") opts.uiUrl = argv[++i];
    else if (a === "--help" || a === "-h") {
      console.log("Usage: npx @raxor.ai/cli [--port 8787] [--lake DIR] [--no-open] [--server-bin PATH] [--ui-url URL]");
      process.exit(0);
    } else {
      throw new Error(`unknown argument: ${a}`);
    }
  }
  if (!Number.isInteger(opts.port) || opts.port < 1 || opts.port > 65535) {
    throw new Error(`invalid port: ${opts.port}`);
  }
  return opts;
}

export function releaseAsset(): string {
  const os = platform() === "darwin" ? "macos" : platform() === "win32" ? "windows" : "linux";
  const cpu = arch() === "arm64" ? "arm64" : "x64";
  return `raxor-server-${os}-${cpu}${os === "windows" ? ".exe" : ""}`;
}

async function findOrDownloadServer(opts: CliOptions): Promise<string> {
  const candidates = [
    opts.serverBin,
    process.env.RAXOR_SERVER_BIN,
    join(opts.lakeDir, "bin", "raxor-server"),
    "raxor-server",
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (c === "raxor-server") {
      if (spawnSync(c, ["--help"], { stdio: "ignore" }).status !== null) return c;
    } else if (existsSync(c)) return c;
  }
  // Download from GitHub Releases (haymant/raxor).
  const asset = releaseAsset();
  const url = `https://github.com/haymant/raxor/releases/latest/download/${asset}`;
  const dest = join(opts.lakeDir, "bin", "raxor-server");
  mkdirSync(join(opts.lakeDir, "bin"), { recursive: true });
  console.log(`Downloading raxor-server from ${url}`);
  const res = await fetch(url);
  if (!res.ok || !res.body) {
    throw new Error(
      `download failed (${res.status}). Build from source: cargo build -p raxor-server, ` +
      `then pass --server-bin target/debug/raxor-server`);
  }
  const file = createWriteStream(dest);
  for await (const chunk of res.body as AsyncIterable<Uint8Array>) file.write(chunk);
  file.end();
  chmodSync(dest, 0o755);
  return dest;
}

async function waitHealth(port: number): Promise<void> {
  for (let i = 0; i < 100; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/api/v1/health`);
      if (r.ok) return;
    } catch { /* retry */ }
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error("raxor-server did not become healthy");
}

export async function main(argv: string[]): Promise<void> {
  const opts = parseArgs(argv);
  mkdirSync(opts.lakeDir, { recursive: true });
  const bin = await findOrDownloadServer(opts);
  const child = spawn(bin, [], {
    stdio: "inherit",
    env: {
      ...process.env,
      RAXOR_LAKE_DIR: opts.lakeDir,
      RAXOR_BIND: `127.0.0.1:${opts.port}`,
    },
  });
  await waitHealth(opts.port);
  console.log(`raxor-server on http://127.0.0.1:${opts.port}`);
  console.log(`Bootstrap API key: ${join(opts.lakeDir, "bootstrap-api-key.txt")}`);
  console.log(`UI: ${opts.uiUrl} (set VITE_RAXOR_SERVER=http://127.0.0.1:${opts.port})`);
  if (opts.open) {
    const cmd = platform() === "darwin" ? "open"
      : platform() === "win32" ? "cmd" : "xdg-open";
    const args = platform() === "win32" ? ["/c", "start", opts.uiUrl] : [opts.uiUrl];
    spawn(cmd, args, { stdio: "ignore", detached: true }).unref();
  }
  child.on("exit", (code) => process.exit(code ?? 0));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}
