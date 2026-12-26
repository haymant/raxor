import { describe, expect, it } from "vitest";
import { quotaSummary, sandboxSummary } from "./sandbox.js";

describe("RSI R4 sandbox status summaries", () => {
  it("explicit none backend is shown as unsandboxed, never as safe", () => {
    const text = sandboxSummary({
      configured_backend: "none", resolved_backend: "none",
      network_policy: "deny",
    });
    expect(text).toContain("backend none");
    expect(text).toContain("unsandboxed");
    expect(text).toContain("RAXOR_SANDBOX_BACKEND=auto");
  });

  it("sandboxed backend shows network policy and confinement", () => {
    const text = sandboxSummary({
      configured_backend: "auto", resolved_backend: "sandbox-exec",
      network_policy: "deny",
    });
    expect(text).toContain("backend sandbox-exec");
    expect(text).toContain("network deny");
    expect(text).toContain("worktree + tmp");
  });

  it("required-but-unavailable sandbox shows the refusal", () => {
    const text = sandboxSummary({
      configured_backend: "none", resolved_backend: null,
      resolution_error: "refusing to run unsandboxed",
    });
    expect(text).toContain("execution refused");
    expect(text).toContain("refusing to run unsandboxed");
    expect(sandboxSummary(null)).toContain("unavailable");
  });

  it("quota summary carries every quota", () => {
    const text = quotaSummary({
      cpu_secs: 300, memory_bytes: 2 * 1024 * 1024 * 1024,
      max_processes: 2048, max_file_bytes: 256 * 1024 * 1024,
      max_open_files: 1024, max_wall_ms: 600_000,
      max_output_bytes: 4 * 1024 * 1024,
    });
    expect(text).toContain("cpu 300s");
    expect(text).toContain("memory 2.0 GiB");
    expect(text).toContain("processes 2048");
    expect(text).toContain("wall 600s");
    expect(text).toContain("output 4 MiB");
  });
});
