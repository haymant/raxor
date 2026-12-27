import { describe, expect, it } from "vitest";
import { diffStats, extractApprovalDiffs, unifiedDiffText } from "./agents";

describe("C6 approval diffs", () => {
  it("extracts ACP content diff blocks per file", () => {
    const diffs = extractApprovalDiffs({ content: [
      { type: "diff", path: "a.txt", oldText: "x\n", newText: "y\n" },
      { type: "content", content: { type: "text", text: "note" } },
      { type: "diff", path: "b.md", oldText: null, newText: "# B\n" },
    ] });
    expect(diffs.map((d) => d.path)).toEqual(["a.txt", "b.md"]);
  });
  it("no diffs, no expansion; rawInput unified fallback splits files", () => {
    expect(extractApprovalDiffs({ rawInput: { command: "ls" } })).toEqual([]);
    expect(extractApprovalDiffs(undefined)).toEqual([]);
    const diffs = extractApprovalDiffs({ rawInput: { diff:
      "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n-x\n+y\n"
      + "diff --git a/b.txt b/b.txt\n--- a/b.txt\n+++ b/b.txt\n-p\n+q\n" } });
    expect(diffs.map((d) => d.path)).toEqual(["a.txt", "b.txt"]);
  });
  it("unified text + stats from old/new", () => {
    const d = { path: "g.txt", oldText: "hello\nsame\n",
      newText: "hello RAXOR\nsame\nextra\n" };
    const text = unifiedDiffText(d);
    expect(text).toContain("-hello");
    expect(text).toContain("+hello RAXOR");
    expect(text).toContain(" same");
    expect(diffStats(d)).toEqual({ added: 2, removed: 1 });
    expect(diffStats({ path: "n", oldText: null, newText: "a\nb" }))
      .toEqual({ added: 2, removed: 0 });
  });
});

import { approvalSummary, alwaysAllowTitle } from "./agents";

describe("approval card collapsed summary", () => {
  it("file write: capability, path, content size/lines — no content", () => {
    const content = "secret line\n".repeat(200);
    const s = approvalSummary({
      capability: "fs.write", targetPath: "/ws/notes.md",
      rawInput: { path: "/ws/notes.md", content },
    });
    expect(s).toContain("fs.write");
    expect(s).toContain("/ws/notes.md");
    expect(s).toContain("KB");
    expect(s).toContain("200 lines");
    expect(s).not.toContain("secret line");
  });

  it("shell: command truncated to one line", () => {
    const s = approvalSummary({
      capability: "shell.exec",
      rawInput: { command: `echo ${"x".repeat(300)}\nrm -rf /tmp/y` },
    });
    expect(s.startsWith("shell.exec · echo xxx")).toBe(true);
    expect(s.length).toBeLessThan(160);
    expect(s).toContain("…");
    expect(s).not.toContain("\n");
  });

  it("diff totals from toolCall content blocks", () => {
    const s = approvalSummary({
      capability: "fs.write",
      toolCall: { content: [
        { type: "diff", path: "a.txt", oldText: "x\n", newText: "y\nz\n" },
      ] },
    });
    expect(s).toContain("1 file +2 −1");
  });

  it("empty when nothing known; always-allow scope spelled out", () => {
    expect(approvalSummary({})).toBe("");
    const t = alwaysAllowTitle("fs.write", "/ws/a.txt");
    expect(t).toContain("fs.write");
    expect(t).toContain("in this workspace");
    expect(t).toContain("/ws/a.txt");
  });
});

import { approvalPreview, countLines, languageForPath } from "./agents";

describe("approval preview (elements 23/24/123)", () => {
  it("write: syntax language by extension, +N lines, mode", () => {
    const pv = approvalPreview({ targetPath: "src/main.rs",
      rawInput: { path: "src/main.rs",
        content: "fn main() {}\n// hi\n" } });
    expect(pv).toMatchObject({ kind: "write", path: "src/main.rs",
      language: "rust", lines: 2, mode: "write" });
    expect(approvalPreview({ rawInput: { path: "a.ts",
      content: "x", isNew: true } }))
      .toMatchObject({ mode: "new", language: "typescript" });
    expect(approvalPreview({ rawInput: { command: "ls" } })).toBeNull();
    expect(languageForPath("x.unknown")).toBeUndefined();
    expect(languageForPath("Dockerfile")).toBe("bash");
    expect(countLines("")).toBe(0);
    expect(countLines("a\n")).toBe(1);
  });

  it("edit old_text/new_text -> modified per-file diff", () => {
    const pv = approvalPreview({ rawInput: { path: "note.txt",
      old_text: "hello", new_text: "hello edited\nextra" } });
    expect(pv?.kind).toBe("diff");
    if (pv?.kind === "diff") {
      expect(pv.files).toHaveLength(1);
      expect(pv.files[0]).toMatchObject(
        { path: "note.txt", kind: "modified" });
      expect(diffStats(pv.files[0])).toEqual({ added: 2, removed: 1 });
    }
    // Summary shows diff totals, not duplicated content size.
    const s = approvalSummary({ capability: "fs.write",
      rawInput: { path: "note.txt", old_text: "hello",
        new_text: "hello edited" } });
    expect(s).toContain("1 file +1 −1");
    expect(s).not.toContain("content");
  });

  it("patch: bare ---/+++ splits files, /dev/null marks new/deleted", () => {
    const patch = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n"
      + "--- /dev/null\n+++ b/src/b.py\n@@ -0,0 +1 @@\n+print(1)\n"
      + "--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
    const diffs = extractApprovalDiffs(undefined, { patch });
    expect(diffs.map((d) => [d.path, d.kind])).toEqual([
      ["src/a.rs", "modified"], ["src/b.py", "new"],
      ["gone.txt", "deleted"]]);
    expect(diffStats(diffs[0])).toEqual({ added: 1, removed: 1 });
    const pv = approvalPreview({ rawInput: { patch } });
    expect(pv?.kind).toBe("diff");
  });

  it("ACP diff blocks carry new/modified kind", () => {
    const diffs = extractApprovalDiffs({ content: [
      { type: "diff", path: "n.md", oldText: null, newText: "# N\n" },
      { type: "diff", path: "m.md", oldText: "a", newText: "b" },
    ] });
    expect(diffs.map((d) => d.kind)).toEqual(["new", "modified"]);
  });
});

import {
  approvalDecisionBody, approvalScopeOptions, defaultScopeOption,
  shellCommandPrefix,
} from "./agents";

describe("scoped Always Allow ladder (no yolo)", () => {
  it("fs.write: exact / directory /* (default) / workspace *", () => {
    const opts = approvalScopeOptions({
      capability: "fs.write", targetPath: "/ws/src/hello.rs",
      rawInput: { path: "src/hello.rs", content: "fn main() {}" },
    });
    expect(opts.map((o) => [o.grant_scope, o.grant_pattern, o.label]))
      .toEqual([
        ["exact", "/ws/src/hello.rs", "Exact file"],
        ["directory", "/ws/src/*", "This directory /*"],
        ["workspace", "*", "This workspace *"],
      ]);
    // Write defaults to directory, not workspace.
    expect(defaultScopeOption(opts)?.grant_scope).toBe("directory");
    expect(opts.filter((o) => o.isDefault)).toHaveLength(1);
  });

  it("fs.read defaults to workspace; edit relative paths", () => {
    const read = approvalScopeOptions({ capability: "fs.read",
      targetPath: "/ws/src/note.txt" });
    expect(read.map((o) => o.grant_scope))
      .toEqual(["exact", "directory", "workspace"]);
    expect(defaultScopeOption(read)?.grant_scope).toBe("workspace");
    const edit = approvalScopeOptions({ capability: "fs.write",
      rawInput: { path: "src/note.txt", old_text: "a", new_text: "b" } });
    expect(edit.map((o) => o.grant_pattern)).toEqual(
      ["src/note.txt", "src/*", "*"]);
    expect(defaultScopeOption(edit)?.grant_scope).toBe("directory");
    const root = approvalScopeOptions({ capability: "fs.write",
      rawInput: { path: "note.txt", content: "x" } });
    expect(root[1].grant_pattern).toBe("./*");
  });

  it("multi-file patch / no path: workspace only", () => {
    const patch = approvalScopeOptions({ capability: "fs.write",
      targetPath: "/ws/note.txt",
      rawInput: { patch: "--- a/note.txt\n+++ b/note.txt\n@@\n-a\n+b\n"
        + "--- /dev/null\n+++ b/src/new.py\n@@\n+x\n" } });
    expect(patch.map((o) => o.grant_scope)).toEqual(["workspace"]);
    expect(defaultScopeOption(patch)?.grant_scope).toBe("workspace");
    const noPath = approvalScopeOptions({ capability: "fs.read" });
    expect(noPath.map((o) => o.grant_scope)).toEqual(["workspace"]);
  });

  it("shell: exact / prefix (directory scope, default) / workspace", () => {
    const opts = approvalScopeOptions({ capability: "shell.exec",
      rawInput: { command: "git status --short" } });
    expect(opts.map((o) => [o.grant_scope, o.grant_pattern, o.label]))
      .toEqual([
        ["exact", "git status --short", "Exact command"],
        ["directory", "git status *", "Command prefix git status *"],
        ["workspace", "*", "Any command in this workspace *"],
      ]);
    expect(defaultScopeOption(opts)?.grant_scope).toBe("directory");
    expect(shellCommandPrefix("npm run build")).toBe("npm run *");
    expect(shellCommandPrefix("cargo test --release"))
      .toBe("cargo test *");
    // Second token is a flag/path, not a subcommand.
    expect(shellCommandPrefix("ls -la src")).toBe("ls *");
    expect(shellCommandPrefix("cat notes.md")).toBe("cat *");
    expect(shellCommandPrefix("ls")).toBe("ls *");
  });

  it("shell prefix withheld when unsafe; risky prefix not default", () => {
    for (const cmd of [
      "echo hi && rm -rf /tmp/x", "git status | head", "make > out.log",
      "echo $(whoami)", "rm -rf build", "sudo apt install x",
      "bash -c 'ls'", "python script.py", "python3 -m pytest",
      "npx some-tool", "pnpm dlx some-tool", "CI=1 npm test",
    ]) expect(shellCommandPrefix(cmd), cmd).toBeNull();
    const compound = approvalScopeOptions({ capability: "shell.exec",
      rawInput: { command: "echo hi && sleep 60" } });
    expect(compound.map((o) => o.grant_scope))
      .toEqual(["exact", "workspace"]);
    expect(defaultScopeOption(compound)?.grant_scope).toBe("exact");
    // Offered, but Exact stays the default for destructive/network.
    for (const cmd of ["git push origin main", "curl https://x.test"]) {
      const opts = approvalScopeOptions({ capability: "shell.exec",
        rawInput: { command: cmd } });
      expect(opts.map((o) => o.grant_scope))
        .toEqual(["exact", "directory", "workspace"]);
      expect(defaultScopeOption(opts)?.grant_scope).toBe("exact");
    }
  });

  it("general ladder: path-less tools workspace-only, path tools full", () => {
    for (const capability of ["net.access", "mcp.github.search",
      "tool.think"]) {
      const opts = approvalScopeOptions({ capability });
      expect(opts.map((o) => [o.grant_scope, o.grant_pattern]))
        .toEqual([["workspace", "*"]]);
      expect(defaultScopeOption(opts)?.grant_scope).toBe("workspace");
    }
    const withPath = approvalScopeOptions({
      capability: "mcp.fs.write", targetPath: "/ws/a/b.txt" });
    expect(withPath.map((o) => o.grant_scope))
      .toEqual(["exact", "directory", "workspace"]);
    expect(defaultScopeOption(withPath)?.grant_scope).toBe("directory");
    expect(approvalScopeOptions({}).map((o) => o.grant_scope))
      .toEqual(["workspace"]);
  });

  it("server scopeOptions honoured, capability rung filtered (no yolo)", () => {
    const server = [
      { scope: "exact", label: "This file only: /ws/src/a.rs",
        pattern: "/ws/src/a.rs", default: false },
      { scope: "directory", label: "Directory /ws/src/*",
        pattern: "/ws/src/*", default: false },
      { scope: "workspace", label: "Workspace /ws/*",
        pattern: "/ws/*", default: true },
      { scope: "capability", label: "All fs.write",
        pattern: "*", default: false },
    ];
    const write = approvalScopeOptions({ capability: "fs.write",
      targetPath: "/ws/src/a.rs", serverOptions: server });
    expect(write.map((o) => [o.grant_scope, o.grant_pattern]))
      .toEqual([["exact", "/ws/src/a.rs"],
        ["directory", "/ws/src/*"], ["workspace", "/ws/*"]]);
    // LI default (write -> directory) beats the server default.
    expect(defaultScopeOption(write)?.grant_scope).toBe("directory");
    const read = approvalScopeOptions({ capability: "fs.read",
      targetPath: "/ws/src/a.rs", serverOptions: server });
    expect(defaultScopeOption(read)?.grant_scope).toBe("workspace");
    // Only capability-wide offered (no root bound): no options,
    // Always Allow disabled rather than yolo.
    expect(approvalScopeOptions({ capability: "net.access",
      serverOptions: [{ scope: "capability", pattern: "*",
        default: true }] })).toEqual([]);
    // Server shell prefix still safety-checked locally.
    const shell = approvalScopeOptions({ capability: "shell.exec",
      rawInput: { command: "rm -rf build" },
      serverOptions: [
        { scope: "exact", pattern: "rm -rf build" },
        { scope: "directory", pattern: "rm -rf *" },
        { scope: "workspace", pattern: "*" },
        { scope: "capability", pattern: "*" },
      ] });
    expect(shell.map((o) => o.grant_scope))
      .toEqual(["exact", "workspace"]);
  });

  it("decision body carries grant only for always_allow", () => {
    const grant = { grant_scope: "directory" as const,
      grant_pattern: "/ws/src/*" };
    expect(approvalDecisionBody("always_allow", grant)).toEqual({
      decision: "always_allow", grant_scope: "directory",
      grant_pattern: "/ws/src/*",
    });
    expect(approvalDecisionBody("allow_once", grant))
      .toEqual({ decision: "allow_once" });
    expect(approvalDecisionBody("deny", grant))
      .toEqual({ decision: "deny" });
    expect(approvalDecisionBody("always_allow"))
      .toEqual({ decision: "always_allow" });
    const t = alwaysAllowTitle("fs.write", "/ws/src/a.rs",
      approvalScopeOptions({ capability: "fs.write",
        targetPath: "/ws/src/a.rs" })[1]);
    expect(t).toContain("/ws/src/*");
    expect(t).toContain("directory scope");
  });
});
