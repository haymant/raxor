import React, { useCallback, useContext, useEffect, useId, useRef, useState } from "react";
import {
  ArrowRight, Check, ChevronLeft, Download, Eye, FileText, Lightbulb,
  ShieldAlert, X,
} from "lucide-react";
import { ThreadPrimitive } from "@assistant-ui/react";
import {
  useAgUiInterrupts, useAgUiSubmitInterruptResponses,
} from "@assistant-ui/react-ag-ui";
import { useAcpState } from "./elements.js";
import { CodeBlock } from "./highlight.js";

/**
 * Agents section of assistant-ui /elements (57–65), RAXOR-bound:
 * 57 Agent plan + 58 Subagent list + 59 Task card + 60 Agent status
 * live in elements.tsx (plan/subagents/status); 61 Approval card,
 * 62 Option list, 63 Question flow, 64 Recommendation card and
 * 65 Artifact card live here. See docs/ASSISTANT-UI-ELEMENTS.md.
 */


// ---------- C6 read-only per-file diff expansion ----------
// The approval gate is unchanged (one durable decision for the whole
// tool call); this only lets the human inspect WHAT would change,
// per file, before deciding. Per-hunk/per-file accept would need
// agent protocol support and is deliberately not faked.
export interface ApprovalDiff {
  path: string;
  oldText?: string | null;
  newText?: string | null;
  /** Pre-rendered unified diff (rawInput fallback), if any. */
  unified?: string;
  /** new = created (oldText null / --- /dev/null), deleted =
   *  removed (newText null / +++ /dev/null), else modified. */
  kind?: "new" | "modified" | "deleted";
}

/** Syntax-highlight language for a path, by extension (element
 *  123). Only languages highlight.tsx registers; unknown -> plain. */
export function languageForPath(path?: string): string | undefined {
  const base = (path ?? "").split("/").pop() ?? "";
  if (/^Dockerfile/i.test(base)) return "bash";
  const ext = base.includes(".") ? base.split(".").pop()!.toLowerCase() : "";
  const map: Record<string, string> = {
    rs: "rust", ts: "typescript", tsx: "typescript",
    js: "javascript", jsx: "javascript", mjs: "javascript",
    cjs: "javascript", py: "python", sh: "bash", bash: "bash",
    zsh: "bash", json: "json", yaml: "yaml", yml: "yaml",
    md: "markdown", markdown: "markdown", css: "css",
    html: "xml", htm: "xml", svg: "xml", xml: "xml",
    sql: "sql", go: "go",
  };
  return map[ext];
}

/** Lines in file content: "" -> 0, "a\n" -> 1 (no phantom line). */
export function countLines(text: string): number {
  if (text === "") return 0;
  const lines = text.split("\n");
  return text.endsWith("\n") ? lines.length - 1 : lines.length;
}

const rawPath = (raw: any): string | undefined => {
  const p = raw?.path ?? raw?.file_path ?? raw?.filePath;
  return typeof p === "string" && p ? p : undefined;
};

/** ACP toolCall.content diff blocks first; then rawInput shapes:
 *  edit (old_text/new_text, oldText/newText, old_string/new_string,
 *  edits[]), patch/diff unified-diff string split per file on
 *  `diff --git` or bare `---`/`+++` headers (--- /dev/null = new,
 *  +++ /dev/null = deleted). */
export function extractApprovalDiffs(toolCall: any,
  rawInputArg?: any): ApprovalDiff[] {
  const content = Array.isArray(toolCall?.content) ? toolCall.content : [];
  const diffs = content
    .filter((c: any) => c?.type === "diff" && c?.path)
    .map((c: any) => ({
      path: String(c.path),
      oldText: c.oldText ?? null,
      newText: c.newText ?? null,
      kind: (c.oldText == null ? "new"
        : c.newText == null ? "deleted" : "modified") as ApprovalDiff["kind"],
    }));
  if (diffs.length) return diffs;
  const raw = (rawInputArg && typeof rawInputArg === "object")
    ? rawInputArg : toolCall?.rawInput;
  if (!raw || typeof raw !== "object") return [];
  const path = rawPath(raw)
    ?? toolCall?.locations?.[0]?.path ?? "file";
  const editPairs: [string, string][] = [];
  const pair = (o: any, n: any) => {
    if (typeof o === "string" && typeof n === "string")
      editPairs.push([o, n]);
  };
  pair(raw.old_text ?? raw.oldText ?? raw.old_string,
    raw.new_text ?? raw.newText ?? raw.new_string);
  if (Array.isArray(raw.edits))
    for (const e of raw.edits)
      pair(e?.old_text ?? e?.oldText ?? e?.old_string,
        e?.new_text ?? e?.newText ?? e?.new_string);
  if (editPairs.length) {
    return [{
      path: String(path), kind: "modified",
      oldText: editPairs.map(([o]) => o).join("\n"),
      newText: editPairs.map(([, n]) => n).join("\n"),
    }];
  }
  const unified = typeof raw.diff === "string" ? raw.diff
    : typeof raw.patch === "string" ? raw.patch : "";
  if (!unified.trim()) return [];
  const strip = (h: string) => h.trim().replace(/^[ab]\//, "");
  const sections: ApprovalDiff[] = [];
  let current: string[] = [];
  let curPath = rawPath(raw) ?? "diff";
  let kind: ApprovalDiff["kind"] = "modified";
  const flush = () => {
    if (current.some((l) => l.trim()))
      sections.push({ path: curPath, unified: current.join("\n"), kind });
    current = []; kind = "modified";
  };
  const lines = unified.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const git = line.match(/^diff --git a\/(.+?) b\/(.+)$/);
    if (git) { flush(); curPath = git[2]; current.push(line); continue; }
    if (/^--- /.test(line) && /^\+\+\+ /.test(lines[i + 1] ?? "")) {
      // Bare ---/+++ header starts a new file section (unless it is
      // the header of the section just opened by diff --git).
      if (current.some((l) => /^[+\- ]/.test(l)
          && !/^diff --git/.test(l))) flush();
      const oldH = strip(line.slice(4));
      const newH = strip(lines[i + 1].slice(4));
      kind = oldH === "/dev/null" ? "new"
        : newH === "/dev/null" ? "deleted" : "modified";
      curPath = newH !== "/dev/null" ? newH : oldH;
    }
    current.push(line);
  }
  flush();
  return sections;
}

/** Line diff old->new as unified text (LCS; capped, with a plain
 *  remove/add fallback for very large inputs). */
export function unifiedDiffText(diff: ApprovalDiff, maxLines = 400): string {
  if (diff.unified) return diff.unified;
  const oldLines = (diff.oldText ?? "").split("\n");
  const newLines = (diff.newText ?? "").split("\n");
  const out: string[] = [`--- ${diff.path}`, `+++ ${diff.path}`];
  const push = (prefix: string, lines: string[]) => {
    for (const l of lines) {
      if (out.length >= maxLines) return;
      out.push(`${prefix}${l}`);
    }
  };
  if (diff.oldText == null) { push("+", newLines); }
  else if (diff.newText == null) { push("-", oldLines); }
  else if (oldLines.length * newLines.length > 200_000) {
    push("-", oldLines); push("+", newLines);
  } else {
    const dp = Array.from({ length: oldLines.length + 1 },
      () => new Uint32Array(newLines.length + 1));
    for (let i = oldLines.length - 1; i >= 0; i--)
      for (let j = newLines.length - 1; j >= 0; j--)
        dp[i][j] = oldLines[i] === newLines[j]
          ? dp[i + 1][j + 1] + 1
          : Math.max(dp[i + 1][j], dp[i][j + 1]);
    let i = 0, j = 0;
    while (i < oldLines.length && j < newLines.length
        && out.length < maxLines) {
      if (oldLines[i] === newLines[j]) { out.push(` ${oldLines[i]}`); i++; j++; }
      else if (dp[i + 1][j] >= dp[i][j + 1]) out.push(`-${oldLines[i++]}`);
      else out.push(`+${newLines[j++]}`);
    }
    push("-", oldLines.slice(i));
    push("+", newLines.slice(j));
  }
  if (out.length >= maxLines) out.push("… (diff truncated)");
  return out.join("\n");
}

export function diffStats(diff: ApprovalDiff): { added: number; removed: number } {
  const text = unifiedDiffText(diff, Number.MAX_SAFE_INTEGER);
  let added = 0, removed = 0;
  for (const line of text.split("\n")) {
    if (line.startsWith("+") && !line.startsWith("+++")) added++;
    else if (line.startsWith("-") && !line.startsWith("---")) removed++;
  }
  return { added, removed };
}

/** What the approval card previews (elements 23/24/123):
 *  write(content) -> syntax-highlighted code (123); edit/patch/
 *  ACP diff blocks -> per-file tinted code diff (23) in a capped,
 *  expandable review surface (24). Null for shell/other tools. */
export type ApprovalPreviewData =
  | { kind: "write"; path: string; content: string;
      language?: string; lines: number;
      mode: "new" | "modified" | "write" }
  | { kind: "diff"; files: ApprovalDiff[] };

export function approvalPreview(input: {
  targetPath?: string; rawInput?: any; toolCall?: any;
}): ApprovalPreviewData | null {
  const raw = (input.rawInput && typeof input.rawInput === "object")
    ? input.rawInput : input.toolCall?.rawInput;
  const files = extractApprovalDiffs(input.toolCall, raw);
  if (files.length) return { kind: "diff", files };
  const content = typeof raw?.content === "string" ? raw.content
    : typeof raw?.text === "string" && rawPath(raw) ? raw.text : null;
  if (content == null) return null;
  // Prefer the tool's own (usually workspace-relative) path over
  // the server's absolute targetPath for the preview header.
  const path = rawPath(raw) ?? input.targetPath
    ?? input.toolCall?.locations?.[0]?.path ?? "file";
  const mode = raw?.isNew === true || raw?.newFile === true
      || raw?.createOnly === true ? "new"
    : raw?.existing === true || raw?.overwrite === true
      || raw?.modified === true ? "modified" : "write";
  return { kind: "write", path: String(path), content,
    language: languageForPath(String(path)),
    lines: countLines(content), mode };
}

const PREVIEW_CAP_LINES = 10;

/** Capped preview body (~180px) with Expand/Collapse when tall. */
function CappedPreview({ totalLines, children }: {
  totalLines: number; children: React.ReactNode;
}) {
  const [expanded, setExpanded] = useState(false);
  const tall = totalLines > PREVIEW_CAP_LINES;
  return (
    <>
      <div className={`rx-approval-preview-body${
          tall && !expanded ? " rx-approval-preview-capped" : ""}${
          expanded ? " rx-approval-preview-expanded" : ""}`}
        data-slot="approval-preview-body"
        data-expanded={expanded || undefined}>
        {children}
      </div>
      {tall ? (
        <button type="button" className="rx-approval-expand"
          data-slot="approval-preview-expand"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}>
          {expanded ? "Collapse" : `Expand (${totalLines} lines)`}
        </button>
      ) : null}
    </>
  );
}

/** Reviewable preview (24): summary header per file (path,
 *  new/modified/deleted, +n −n), tinted diff (23) or syntax-
 *  highlighted write content (123), capped with expand. */
export function ApprovalPreview({ preview }: {
  preview: ApprovalPreviewData;
}) {
  if (preview.kind === "write") {
    return (
      <div className="rx-approval-preview" data-slot="approval-preview"
        data-kind="write">
        <div className="rx-approval-preview-head"
          data-slot="approval-preview-head">
          <code>{preview.path}</code>
          <span className="rx-approval-badge">{preview.mode}</span>
          <span className="rx-diff-added">+{preview.lines} lines</span>
          {preview.language
            ? <span className="rx-approval-lang">{preview.language}</span>
            : null}
        </div>
        <CappedPreview totalLines={preview.lines}>
          <CodeBlock code={preview.content}
            language={preview.language} />
        </CappedPreview>
      </div>
    );
  }
  const totalLines = preview.files.reduce(
    (n, d) => n + countLines(unifiedDiffText(d)), 0);
  return (
    <div className="rx-approval-preview" data-slot="approval-preview"
      data-kind="diff">
      <CappedPreview totalLines={totalLines}>
        <div className="rx-approval-diffs" data-slot="approval-diffs">
          {preview.files.map((d, i) => {
            const { added, removed } = diffStats(d);
            return (
              <section key={`${d.path}-${i}`}
                className="rx-approval-diff"
                data-slot="approval-diff-file">
                <div className="rx-approval-preview-head"
                  data-slot="approval-preview-head">
                  <code>{d.path}</code>
                  <span className="rx-approval-badge">
                    {d.kind ?? "modified"}</span>
                  <span className="rx-diff-added">+{added}</span>
                  <span className="rx-diff-removed">−{removed}</span>
                </div>
                <CodeBlock code={unifiedDiffText(d)} language="diff"
                  className="rx-diff" />
              </section>
            );
          })}
        </div>
      </CappedPreview>
    </div>
  );
}

/** Per-file diffs inside an approval surface (read-only); kept
 *  for queue surfaces that only have a toolCall. */
export function ApprovalDiffs({ toolCall, rawInput }: {
  toolCall: any; rawInput?: any;
}) {
  const preview = approvalPreview({ toolCall, rawInput });
  if (!preview || preview.kind !== "diff") return null;
  return <ApprovalPreview preview={preview} />;
}

// ---------- 61 Approval card ----------

/** Compact one-line summary of what is being approved, shown
 *  while the full details stay collapsed: capability · path ·
 *  content size/lines, a truncated command, or diff totals.
 *  The full rawInput (e.g. an entire file write) is never
 *  rendered until the human expands the details. */
export function approvalSummary(input: {
  capability?: string; targetPath?: string;
  rawInput?: any; toolCall?: any;
}): string {
  const raw = (input.rawInput && typeof input.rawInput === "object")
    ? input.rawInput : {};
  const parts: string[] = [];
  if (input.capability) parts.push(input.capability);
  const path = input.targetPath ?? raw.path ?? raw.file_path
    ?? raw.filePath ?? input.toolCall?.locations?.[0]?.path;
  if (typeof path === "string" && path) parts.push(path);
  const command = typeof raw.command === "string" ? raw.command
    : Array.isArray(raw.command) ? raw.command.join(" ") : "";
  if (command.trim()) {
    const flat = command.replace(/\s+/g, " ").trim();
    parts.push(flat.length > 120 ? `${flat.slice(0, 117)}…` : flat);
  }
  const diffs = extractApprovalDiffs(input.toolCall, input.rawInput);
  const content = typeof raw.content === "string" ? raw.content
    : typeof raw.text === "string" ? raw.text : null;
  if (content != null && !diffs.length) {
    const bytes = new TextEncoder().encode(content).length;
    const size = bytes < 1024 ? `${bytes} B`
      : `${(bytes / 1024).toFixed(1)} KB`;
    const lines = countLines(content);
    parts.push(`content ${size} · ${lines} line${lines === 1 ? "" : "s"}`);
  }
  if (diffs.length) {
    let added = 0, removed = 0;
    for (const d of diffs) {
      const s = diffStats(d);
      added += s.added; removed += s.removed;
    }
    parts.push(`${diffs.length} file${diffs.length === 1 ? "" : "s"}`
      + ` +${added} −${removed}`);
  }
  return parts.join(" · ");
}

/** Scoped Always-Allow grant ladder (LI 2026-12-27,
 *  OpenCode/Copilot style, no yolo): every tool gets the same
 *  narrow -> wide ladder and the human picks how much future
 *  matching calls are remembered. The choice rides the decision
 *  body as {decision:"always_allow", grant_scope, grant_pattern}
 *  with the server's scope names (bridge::GRANT_SCOPES):
 *    exact     — this file / this exact command
 *    directory — "<dir>/*" for files; for shell the command
 *                prefix pattern ("git status *")
 *    workspace — "*" / "<root>/*": this workspace only
 *  The server's capability-wide rung is deliberately NOT offered
 *  (no yolo): workspace is the widest choice in the UI.
 *  Defaults: read -> workspace, write -> directory,
 *  shell -> command prefix (exact when no safe prefix). */
export type ApprovalGrantScope = "exact" | "directory" | "workspace";
export interface ApprovalGrant {
  grant_scope: ApprovalGrantScope;
  grant_pattern: string;
}
export interface ApprovalScopeOption extends ApprovalGrant {
  /** Pill label in the selector. */
  label: string;
  /** Always-Allow button suffix: `Always Allow (${buttonLabel})`. */
  buttonLabel: string;
  isDefault?: boolean;
}

/** Decision POST body. The grant fields are sent only for
 *  always_allow — allow_once/deny must never create a grant. */
export function approvalDecisionBody(decision: string,
  grant?: ApprovalGrant): Record<string, string> {
  return decision === "always_allow" && grant
    ? { decision, grant_scope: grant.grant_scope,
        grant_pattern: grant.grant_pattern }
    : { decision };
}

const shellCommandOf = (raw: any, toolCall?: any): string => {
  const c = raw?.command ?? raw?.cmd ?? raw?.script
    ?? toolCall?.rawInput?.command ?? toolCall?.rawInput?.cmd
    ?? toolCall?.rawInput?.script;
  return (Array.isArray(c) ? c.join(" ")
    : typeof c === "string" ? c : "").trim();
};

export const isShellCapability = (capability?: string): boolean =>
  capability === "shell" || capability === "shell.exec"
  || !!capability?.endsWith(".shell");

/** Read-like capabilities default to workspace; write-like to
 *  directory. Unknown tools default to workspace (their ladder
 *  is usually workspace-only). */
const isWriteCapability = (capability?: string): boolean =>
  !!capability && /(^|\.)(write|edit|delete|move|patch)$/
    .test(capability);

/** Shell prefix pattern from the first two tokens, e.g.
 *  "git status --short" -> "git status *", "ls -la" -> "ls *"
 *  (second token only when it is a subcommand word, not a flag
 *  or path). Null when a prefix would be unsafe or meaningless:
 *  compound/redirection/substitution commands (the pattern could
 *  bless the tail), env-assignment heads, quoted heads, and
 *  destructive/privilege/interpreter heads (rm, sudo, bash -c,
 *  python, npx, …) — those get Exact / Workspace only. */
export function shellCommandPrefix(command: string): string | null {
  const cmd = command.trim().replace(/\s+/g, " ");
  if (!cmd || /[|&;<>`\n]|\$\(/.test(cmd)) return null;
  const tokens = cmd.split(" ");
  const head = tokens[0];
  if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(head)) return null;
  if (/["'*?[\]]/.test(head)) return null;
  const base = head.split("/").pop()!.toLowerCase();
  const noPrefix = new Set([
    "rm", "rmdir", "sudo", "su", "doas", "bash", "sh", "zsh",
    "fish", "eval", "exec", "source", ".", "dd", "shred", "chmod",
    "chown", "kill", "killall", "reboot", "shutdown", "npx",
    "bunx", "node", "deno", "bun", "ruby", "perl", "php",
  ]);
  if (noPrefix.has(base) || /^mkfs/.test(base)
      || /^python[0-9.]*$/.test(base)) return null;
  const second = tokens[1];
  // Package-runner subcommands execute arbitrary packages.
  if (second && ["dlx", "exec", "x"].includes(second)
      && ["npm", "pnpm", "yarn", "bun"].includes(base)) return null;
  const sub = second && /^[a-z][a-z0-9_-]*$/i.test(second)
    ? second : null;
  const prefix = sub ? `${head} ${sub} *` : `${head} *`;
  return prefix === cmd ? null : prefix;
}

/** Prefixes that stay offered but are not the default choice:
 *  network/remote heads and destructive subcommands default to
 *  Exact command instead of the prefix. */
function shellPrefixIsRisky(pattern: string): boolean {
  const [head, sub] = pattern.split(" ");
  const base = head.split("/").pop()!.toLowerCase();
  if (["curl", "wget", "ssh", "scp", "sftp", "rsync", "ftp",
    "telnet", "nc", "netcat"].includes(base)) return true;
  return !!sub && ["rm", "delete", "destroy", "drop", "prune",
    "push", "reset", "clean", "publish", "deploy", "kill",
    "stop", "remove", "uninstall"].includes(sub.toLowerCase());
}

const directoryPattern = (path: string): string => {
  const norm = path.replace(/\\/g, "/").replace(/\/+$/, "");
  const i = norm.lastIndexOf("/");
  if (i < 0) return "./*";
  return i === 0 ? "/*" : `${norm.slice(0, i)}/*`;
};

/** Compact pill/button labels per rung; the pattern itself is
 *  shown in the selector hint. */
function scopeLabels(scope: ApprovalGrantScope, pattern: string,
  shell: boolean): { label: string; buttonLabel: string } {
  if (scope === "exact") return shell
    ? { label: "Exact command", buttonLabel: "exact command" }
    : { label: "Exact file", buttonLabel: "exact file" };
  if (scope === "directory") return shell
    ? { label: `Command prefix ${pattern}`, buttonLabel: pattern }
    : { label: "This directory /*",
        buttonLabel: "this directory /*" };
  return shell
    ? { label: "Any command in this workspace *",
        buttonLabel: "any command in this workspace" }
    : { label: "This workspace *", buttonLabel: "this workspace" };
}

/** The LI default rung for a capability, before availability:
 *  shell -> directory (command prefix), write -> directory,
 *  read/other -> workspace. */
function preferredScope(capability?: string): ApprovalGrantScope {
  return isShellCapability(capability) || isWriteCapability(capability)
    ? "directory" : "workspace";
}

/** Scope ladder for one approval, narrow -> wide, exactly one
 *  isDefault, never capability-wide (no yolo).
 *
 *  Server `scopeOptions` (target_json, when the surface has
 *  them) are honoured for which rungs exist — e.g. workspace is
 *  only offered when a root is bound — with the capability rung
 *  filtered out and defaults recomputed to the LI defaults
 *  above. Without them the ladder is derived locally:
 *  shell: Exact command / Command prefix / Any command in this
 *  workspace; path tools (fs read/write/edit/patch and any tool
 *  with a target path): Exact file / This directory /* / This
 *  workspace * (exact+directory dropped for multi-file patches
 *  — one pattern cannot name them honestly); path-less tools
 *  (net, MCP, …): This workspace * only.
 *  An empty result means no scoped grant can be offered (server
 *  offered only capability-wide): Always Allow stays disabled
 *  rather than silently granting yolo. */
export function approvalScopeOptions(input: {
  capability?: string; targetPath?: string;
  rawInput?: any; toolCall?: any;
  /** Server scopeOptions: [{scope,label,pattern,default}]. */
  serverOptions?: any;
}): ApprovalScopeOption[] {
  const capability = input.capability;
  const shell = isShellCapability(capability);
  const raw = (input.rawInput && typeof input.rawInput === "object")
    ? input.rawInput : input.toolCall?.rawInput;
  const diffPaths = [...new Set(extractApprovalDiffs(
    input.toolCall, raw).map((d) => d.path))];
  const multiFile = diffPaths.length > 1;
  const command = shellCommandOf(raw, input.toolCall);
  const finish = (options: ApprovalScopeOption[]) => {
    // Default: preferred rung when offered (shell prefix only
    // when not risky), else the narrowest sensible fallback —
    // exact for shell, workspace for the rest.
    const preferred = preferredScope(capability);
    let def = options.find((o) => o.grant_scope === preferred);
    if (shell && def?.grant_scope === "directory"
        && shellPrefixIsRisky(def.grant_pattern)) def = undefined;
    def ??= options.find((o) => o.grant_scope
      === (shell ? "exact" : "workspace")) ?? options[0];
    return options.map((o) => ({ ...o, isDefault: o === def }));
  };
  if (Array.isArray(input.serverOptions)
      && input.serverOptions.length) {
    const seen = new Set<string>();
    const options: ApprovalScopeOption[] = [];
    for (const o of input.serverOptions) {
      const scope = o?.scope;
      if (scope !== "exact" && scope !== "directory"
          && scope !== "workspace") continue; // no yolo rung
      if (seen.has(scope)) continue;
      if (multiFile && scope !== "workspace") continue;
      // A server-suggested shell prefix still passes the local
      // safety check (compound/destructive commands: no prefix).
      if (shell && scope === "directory" && command
          && !shellCommandPrefix(command)) continue;
      seen.add(scope);
      const pattern = typeof o.pattern === "string" && o.pattern
        ? o.pattern : "*";
      options.push({ grant_scope: scope, grant_pattern: pattern,
        ...scopeLabels(scope, pattern, shell) });
    }
    const order = { exact: 0, directory: 1, workspace: 2 };
    options.sort((a, b) => order[a.grant_scope] - order[b.grant_scope]);
    return finish(options);
  }
  const workspace: ApprovalScopeOption = {
    grant_scope: "workspace", grant_pattern: "*",
    ...scopeLabels("workspace", "*", shell),
  };
  if (shell) {
    const prefix = command ? shellCommandPrefix(command) : null;
    const options: ApprovalScopeOption[] = [];
    if (command) options.push({
      grant_scope: "exact", grant_pattern: command,
      ...scopeLabels("exact", command, true),
    });
    if (prefix) options.push({
      grant_scope: "directory", grant_pattern: prefix,
      ...scopeLabels("directory", prefix, true),
    });
    options.push(workspace);
    return finish(options);
  }
  const path = multiFile ? undefined
    : input.targetPath ?? rawPath(raw)
      ?? input.toolCall?.locations?.[0]?.path
      ?? diffPaths[0];
  if (!path) return finish([workspace]);
  return finish([
    { grant_scope: "exact", grant_pattern: String(path),
      ...scopeLabels("exact", String(path), false) },
    { grant_scope: "directory",
      grant_pattern: directoryPattern(String(path)),
      ...scopeLabels("directory", directoryPattern(String(path)),
        false) },
    workspace,
  ]);
}

export const defaultScopeOption = (
  options: ApprovalScopeOption[]): ApprovalScopeOption =>
  options.find((o) => o.isDefault) ?? options[0];

/** Scope pills + the exact pattern Always Allow will remember.
 *  Shared by the approval card and the approvals queue. */
export function ApprovalScopeSelector({ options, value, onChange,
  disabled }: {
  options: ApprovalScopeOption[];
  value: ApprovalGrantScope;
  onChange: (scope: ApprovalGrantScope) => void;
  disabled?: boolean;
}) {
  const name = useId();
  const selected = options.find((o) => o.grant_scope === value)
    ?? defaultScopeOption(options);
  if (!selected) return null;
  if (options.length < 2) return (
    <div className="rx-approval-scope"
      data-slot="approval-scope-selector">
      <span className="rx-approval-scope-label">Always Allow scope</span>
      <span className="rx-approval-scope-hint"
        data-slot="approval-scope-hint">
        {selected.label} · remembers <code>{selected.grant_pattern}</code>
      </span>
    </div>
  );
  return (
    <div className="rx-approval-scope"
      data-slot="approval-scope-selector">
      <span className="rx-approval-scope-label"
        id={`${name}-label`}>Always Allow scope</span>
      <div className="rx-approval-scope-options" role="radiogroup"
        aria-labelledby={`${name}-label`}>
        {options.map((o) => (
          <label key={o.grant_scope}
            className={`rx-approval-scope-option${
              o.grant_scope === selected.grant_scope
                ? " rx-approval-scope-selected" : ""}`}
            data-scope={o.grant_scope}
            data-pattern={o.grant_pattern}
            title={o.grant_pattern}>
            <input type="radio" name={name} value={o.grant_scope}
              checked={o.grant_scope === selected.grant_scope}
              disabled={disabled}
              onChange={() => onChange(o.grant_scope)} />
            {o.label}
          </label>
        ))}
      </div>
      <span className="rx-approval-scope-hint"
        data-slot="approval-scope-hint">
        remembers <code>{selected.grant_pattern}</code>
      </span>
    </div>
  );
}

/** Tooltip spelling out the chosen always_allow grant scope.
 *  Without an option it describes the workspace default. */
export function alwaysAllowTitle(capability?: string,
  targetPath?: string, option?: ApprovalScopeOption): string {
  if (option) {
    return `Always allow ${capability ?? "this tool"}`
      + ` — remembers ${option.grant_pattern}`
      + ` (${option.grant_scope} scope) in this conversation;`
      + " matching future calls won't prompt. Revoke in Grants.";
  }
  return `Always allow ${capability ?? "this tool"} in this`
    + ` workspace`
    + (targetPath ? ` for ${targetPath}` : "")
    + " — matching future calls won't prompt. Revoke in Grants.";
}

export function ApprovalCard({ title, subtitle, capability, targetPath,
  rawInput, toolCall, serverScopeOptions, destructive, decided, busy,
  onDecide, autoFocus = true, anchorId }: {
  title: string; subtitle?: string; capability?: string;
  targetPath?: string; rawInput?: any; toolCall?: any;
  /** Server target_json scopeOptions, when the surface has them. */
  serverScopeOptions?: any;
  destructive?: boolean;
  decided?: string; busy?: boolean;
  /** grant is set only for always_allow (the chosen scope);
   *  existing (decision) => void callers keep working. */
  onDecide: (decision: string, grant?: ApprovalGrant) => void;
  autoFocus?: boolean;
  /** History anchor (approval:<id>) for diagram scroll-to-element. */
  anchorId?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => { if (autoFocus) ref.current?.focus(); }, [autoFocus]);
  // Deciding auto-collapses to a one-line receipt; the preview +
  // raw details stay expandable from the receipt.
  const [detailsOpen, setDetailsOpen] = useState(false);
  useEffect(() => { if (decided) setDetailsOpen(false); }, [decided]);
  const scopeOptions = approvalScopeOptions(
    { capability, targetPath, rawInput, toolCall,
      serverOptions: serverScopeOptions });
  const [scope, setScope] = useState<ApprovalGrantScope | "">(
    () => defaultScopeOption(scopeOptions)?.grant_scope ?? "");
  // A reused card for a new approval (or server options arriving
  // after mount) starts from that approval's default scope,
  // never the previous card's choice.
  const scopeKey = `${anchorId ?? ""}|${capability ?? ""}|${
    targetPath ?? ""}|${shellCommandOf(rawInput, toolCall)}|${
    scopeOptions.map((o) => o.grant_scope).join(",")}`;
  const scopeKeyRef = useRef(scopeKey);
  if (scopeKeyRef.current !== scopeKey) {
    scopeKeyRef.current = scopeKey;
    setScope(defaultScopeOption(scopeOptions)?.grant_scope ?? "");
  }
  const selectedScope = scopeOptions.find(
    (o) => o.grant_scope === scope) ?? defaultScopeOption(scopeOptions);
  // Pattern actually sent from this mount, for the receipt;
  // a receipt restored after reload does not claim a scope.
  const [sentGrant, setSentGrant] = useState<ApprovalGrant | null>(null);
  const summary = approvalSummary(
    { capability, targetPath, rawInput, toolCall });
  const preview = approvalPreview({ targetPath, rawInput, toolCall });
  const hasDetails = !!(capability || targetPath || rawInput || toolCall);
  const details = hasDetails ? (
    <details className="rx-approval-more" data-slot="approval-details"
      open={detailsOpen}
      onToggle={(e) => setDetailsOpen(e.currentTarget.open)}>
      <summary>{decided ? "Details" : "Review details"}</summary>
      {decided && preview ? <ApprovalPreview preview={preview} /> : null}
      <dl className="rx-spec rx-approval-details">
        {capability ? <><dt>Capability</dt><dd><code>{capability}</code></dd></> : null}
        {targetPath ? <><dt>Target</dt><dd><code>{targetPath}</code></dd></> : null}
      </dl>
      {rawInput ? (
        <pre className="rx-code rx-approval-raw">
          {JSON.stringify(rawInput, null, 2)}</pre>
      ) : null}
    </details>
  ) : null;
  return (
    <div ref={ref} tabIndex={-1}
      className={`rx-approval${destructive ? " rx-approval-destructive" : ""}`}
      role="alertdialog" aria-label="Approval required"
      data-slot="approval-card"
      data-state={decided ? "decided" : "pending"}
      data-rx-anchor={anchorId ? `approval:${anchorId}` : undefined}
      data-variant={destructive ? "destructive" : "default"}
      onKeyDown={(e) => {
        if (busy || decided || e.metaKey || e.ctrlKey || e.altKey) return;
        // Don't decide while interacting with a control or text
        // field inside the card (expand toggle, details, buttons).
        if ((e.target as HTMLElement).closest(
          "summary, button, input, textarea, select")) return;
        if (e.key === "a" || e.key === "A") onDecide("allow_once");
        if (e.key === "Escape") onDecide("deny");
      }}>
      {decided ? (
        <>
          <div className="rx-approval-receipt" role="status"
            data-slot="approval-receipt">
            <Check size={14} aria-hidden />
            <span className="rx-approval-receipt-text">
              Decided: {decided.replace("_", " ")}
              {sentGrant && decided === "always_allow"
                ? ` · remembers ${sentGrant.grant_pattern}` : ""}
              {summary ? ` · ${summary}` : ` · ${title}`}
            </span>
          </div>
          {details}
        </>
      ) : (
        <>
          <div className="rx-approval-head">
            <span className="rx-approval-icon" aria-hidden>
              <ShieldAlert size={16} />
            </span>
            <span>
              <span className="rx-approval-title">{title}</span>
              {subtitle ? <span className="rx-approval-subtitle">{subtitle}</span> : null}
              {summary ? (
                <span className="rx-approval-summary"
                  data-slot="approval-summary">{summary}</span>
              ) : null}
            </span>
          </div>
          {preview ? <ApprovalPreview preview={preview} /> : null}
          {details}
          {/* Sticky action bar: scope choice + approve/deny stay
              reachable at the card bottom while scrolling a
              long preview. */}
          <div className="rx-approval-actions"
            data-slot="approval-actions">
            {selectedScope ? (
              <ApprovalScopeSelector options={scopeOptions}
                value={selectedScope.grant_scope} onChange={setScope}
                disabled={busy} />
            ) : (
              <span className="rx-approval-scope-hint"
                data-slot="approval-scope-unavailable">
                No scoped Always Allow available (no workspace
                bound) — Allow Once or bind a workspace.
              </span>
            )}
            <div className="rx-approval-action-buttons">
              <button disabled={busy}
                onClick={() => onDecide("allow_once")}
                title="Allow once (A)">Allow Once</button>
              <button disabled={busy || !selectedScope}
                onClick={() => {
                  if (!selectedScope) return;
                  const grant = {
                    grant_scope: selectedScope.grant_scope,
                    grant_pattern: selectedScope.grant_pattern,
                  };
                  setSentGrant(grant);
                  onDecide("always_allow", grant);
                }}
                title={selectedScope
                  ? alwaysAllowTitle(capability, targetPath,
                      selectedScope)
                  : "No scoped grant available for this approval"
                    + " (capability-wide grants are not offered)"}>
                Always Allow ({selectedScope?.buttonLabel
                  ?? "unavailable"})
              </button>
              <button className="rx-danger" disabled={busy}
                onClick={() => onDecide("deny")}
                title="Deny (Esc)">Deny</button>
            </div>
          </div>
        </>
      )}
    </div>
  );
}

/**
 * Wave A LLM tool approval: the direct LLM executor's loop stays
 * open on the same run while this card decides via the durable
 * REST gate (no AG-UI interrupt/resume — that is the ACP shape).
 * On reload the persisted requested part re-renders; the row is
 * re-read so a settled approval shows its receipt, not buttons.
 */
export function LlmToolApprovalCard({ agent, data }: {
  agent: any; data: any;
}) {
  const approvalId = data?.approvalId as string | undefined;
  const [decided, setDecided] = useState<string>("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [serverScopeOptions, setServerScopeOptions] = useState<any>(
    data?.scopeOptions);
  useEffect(() => {
    if (!approvalId || !agent?.rest) return;
    let live = true;
    void agent.rest(`/approvals/${approvalId}`)
      .then(async (r: Response) => {
        if (!r.ok) return;
        const row = await r.json().catch(() => null);
        if (!live || !row) return;
        if (row.status !== "pending")
          setDecided(row.scope || row.status);
        // Server ladder (which rungs exist, e.g. workspace only
        // when a root is bound) from target_json.scopeOptions.
        const target = typeof row.target_json === "string"
          ? (() => { try { return JSON.parse(row.target_json); }
                     catch { return null; } })()
          : row.target_json;
        if (Array.isArray(target?.scopeOptions))
          setServerScopeOptions(target.scopeOptions);
      })
      .catch(() => undefined);
    return () => { live = false; };
  }, [agent, approvalId]);
  if (!approvalId) return null;
  const decide = async (decision: string, grant?: ApprovalGrant) => {
    setBusy(true);
    setError("");
    try {
      const res = await agent.rest(`/approvals/${approvalId}/decision`, {
        method: "POST",
        body: JSON.stringify(approvalDecisionBody(decision, grant)),
      });
      if (!res.ok) throw new Error(`decision failed (${res.status})`);
      setDecided(decision);
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div data-slot="llm-tool-approval">
      <ApprovalCard anchorId={approvalId}
        title="Approval required"
        subtitle={data.toolTitle ?? data.toolName
          ?? "The LLM agent wants to run a tool."}
        capability={data.capability}
        targetPath={data.targetPath ?? undefined}
        rawInput={data.rawInput}
        serverScopeOptions={serverScopeOptions}
        destructive={data.capability === "shell.exec"
          || data.capability === "fs.write"}
        decided={decided || undefined}
        busy={busy}
        autoFocus={false}
        onDecide={(d, g) => void decide(d, g)} />
      {error ? <div className="rx-error" role="alert">{error}</div> : null}
    </div>
  );
}

// ---------- 62 Option list ----------
export interface OptionItem { id: string; label: string; description?: string; disabled?: boolean }
export function OptionList({ options, selectionMode = "single", choice,
  minSelections = 1, maxSelections, onConfirm, ariaLabel }: {
  options: OptionItem[];
  selectionMode?: "single" | "multiple";
  choice?: string[];
  minSelections?: number;
  maxSelections?: number;
  onConfirm?: (ids: string[]) => void;
  ariaLabel?: string;
}) {
  const [picked, setPicked] = useState<string[]>([]);
  if (choice) {
    const chosen = options.filter((o) => choice.includes(o.id));
    return (
      <div className="rx-option-list" data-slot="option-list" data-state="receipt"
        role="group" aria-label={ariaLabel}>
        {chosen.length ? chosen.map((o) => (
          <div key={o.id} className="rx-option-row rx-option-chosen">
            <Check size={14} aria-hidden /> {o.label}
          </div>
        )) : <div className="rx-option-row muted">Nothing selected.</div>}
      </div>
    );
  }
  const toggle = (id: string) => setPicked((p) =>
    p.includes(id) ? p.filter((x) => x !== id)
      : maxSelections && p.length >= maxSelections ? p : [...p, id]);
  return (
    <div className="rx-option-list" data-slot="option-list" data-state="open"
      role="group" aria-label={ariaLabel}>
      {options.map((o) => selectionMode === "single" ? (
        <button key={o.id} type="button" className="rx-option-row"
          disabled={o.disabled || !onConfirm}
          onClick={() => onConfirm?.([o.id])}>
          <span className="rx-option-label">{o.label}</span>
          {o.description ? <span className="muted">{o.description}</span> : null}
        </button>
      ) : (
        <label key={o.id} className="rx-option-row">
          <input type="checkbox" checked={picked.includes(o.id)}
            disabled={o.disabled || !onConfirm
              || (!picked.includes(o.id) && !!maxSelections
                && picked.length >= maxSelections)}
            onChange={() => toggle(o.id)} />
          <span className="rx-option-label">{o.label}</span>
          {o.description ? <span className="muted">{o.description}</span> : null}
        </label>
      ))}
      {selectionMode === "multiple" && onConfirm ? (
        <div className="rx-option-foot">
          <span className="muted">{picked.length}
            {maxSelections ? ` of ${maxSelections}` : ""} selected</span>
          <button type="button" className="btn btn-primary"
            disabled={picked.length < minSelections}
            onClick={() => onConfirm(
              options.filter((o) => picked.includes(o.id)).map((o) => o.id))}>
            Confirm
          </button>
        </div>
      ) : null}
    </div>
  );
}

// ---------- 63 Question flow ----------
export interface QuestionStep {
  id: string; question: string; description?: string;
  options: OptionItem[]; selectionMode?: "single" | "multiple";
  minSelections?: number; maxSelections?: number;
}
export function QuestionFlow({ steps, choice, onComplete, completeLabel }: {
  steps: QuestionStep[];
  choice?: Record<string, string[]>;
  onComplete?: (answers: Record<string, string[]>) => void;
  completeLabel?: string;
}) {
  const [index, setIndex] = useState(0);
  const [answers, setAnswers] = useState<Record<string, string[]>>({});
  const rootRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    rootRef.current?.querySelector<HTMLElement>(
      ".rx-option-row:not([disabled]), .rx-option-row input:not([disabled])")
      ?.focus();
  }, [index]);
  if (choice) {
    return (
      <div className="rx-question-flow" data-slot="question-flow" data-state="receipt">
        {steps.map((s) => (
          <div key={s.id}>
            <div className="rx-question-text">{s.question}</div>
            <OptionList options={s.options} choice={choice[s.id] ?? []}
              ariaLabel={s.question} />
          </div>
        ))}
      </div>
    );
  }
  const step = steps[index];
  if (!step) return null;
  const answer = (ids: string[]) => {
    const next = { ...answers, [step.id]: ids };
    setAnswers(next);
    if (index + 1 < steps.length) setIndex(index + 1);
    else onComplete?.(next);
  };
  return (
    <div ref={rootRef} className="rx-question-flow" data-slot="question-flow"
      data-state="open">
      <div className="rx-question-head">
        <span className="muted">{index + 1} of {steps.length}</span>
        <span className="rx-progress" role="progressbar"
          aria-valuenow={index + 1} aria-valuemin={0} aria-valuemax={steps.length}
          aria-label={`Question ${index + 1} of ${steps.length}`}>
          <i style={{ width: `${((index + 1) / steps.length) * 100}%` }} />
        </span>
      </div>
      <div className="rx-question-text">{step.question}</div>
      {step.description ? <p className="muted">{step.description}</p> : null}
      <OptionList key={step.id} options={step.options}
        selectionMode={step.selectionMode}
        minSelections={step.minSelections}
        maxSelections={step.maxSelections}
        ariaLabel={step.question}
        onConfirm={onComplete ? answer : undefined} />
      <div className="rx-question-foot">
        {index > 0 ? (
          <button type="button" className="ghost-btn"
            onClick={() => setIndex(index - 1)}>
            <ChevronLeft size={14} aria-hidden /> Back
          </button>
        ) : <span />}
        {index + 1 === steps.length && step.selectionMode === "multiple"
          ? <span className="muted">{completeLabel ?? "Submit"}</span> : null}
      </div>
    </div>
  );
}

/** ACP elicitation schema -> question steps. Enum properties become
 *  option lists (one step each = Question flow when >1); other
 *  property types render as a simple form in ElicitationCards. */
export function schemaToSteps(schema: any): QuestionStep[] | null {
  const props = schema?.properties;
  if (!props || typeof props !== "object") return null;
  const steps: QuestionStep[] = [];
  for (const [id, prop] of Object.entries<any>(props)) {
    const oneOf = Array.isArray(prop?.oneOf) ? prop.oneOf : null;
    const enumVals = Array.isArray(prop?.enum) ? prop.enum : null;
    const items = prop?.type === "array" ? prop?.items : null;
    const multiOneOf = Array.isArray(items?.oneOf) ? items.oneOf : null;
    const multiEnum = Array.isArray(items?.enum) ? items.enum : null;
    const toOptions = (list: any[]): OptionItem[] => list.map((o) =>
      typeof o === "string"
        ? { id: o, label: o }
        : { id: String(o.const ?? o.value), label: o.title ?? String(o.const ?? o.value),
            description: o.description });
    if (oneOf || enumVals) {
      steps.push({ id, question: prop.title ?? id, description: prop.description,
        options: toOptions(oneOf ?? enumVals) });
    } else if (multiOneOf || multiEnum) {
      steps.push({ id, question: prop.title ?? id, description: prop.description,
        options: toOptions(multiOneOf ?? multiEnum), selectionMode: "multiple",
        minSelections: prop.minItems ?? 0, maxSelections: prop.maxItems });
    } else {
      return null; // non-enum property: form fallback
    }
  }
  return steps.length ? steps : null;
}

/** Elicitation interrupts -> Option list / Question flow / form.
 *  REST answer first (authoritative), then AG-UI resume covering
 *  every open interrupt — same contract as approvals. */
export function ElicitationCards({ agent }: { agent: any }) {
  const interrupts = useAgUiInterrupts()
    .filter((i: any) => i.reason === "elicitation"
      || i.metadata?.elicitationId);
  const submit = useAgUiSubmitInterruptResponses();
  const [answers, setAnswers] = useState<Record<string, any>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  if (!interrupts.length) return null;

  const answer = async (id: string, action: string, content?: any) => {
    setBusy(true); setError("");
    try {
      const res = await agent.rest(`/elicitations/${id}/answer`, {
        method: "POST",
        body: JSON.stringify({ action, content: content ?? {} }),
      });
      if (!res.ok) throw new Error(`answer failed (${res.status})`);
      const next = { ...answers, [id]: { action, content } };
      setAnswers(next);
      if (interrupts.every((i: any) => next[i.id])) {
        await submit(interrupts.map((i: any) => ({
          interruptId: i.id, status: "resolved" as const,
          payload: { elicitationId: i.id, action: next[i.id].action,
                     content: next[i.id].content ?? {} },
        })));
        setAnswers({});
      }
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally { setBusy(false); }
  };

  return (
    <div className="rx-approvals">
      {interrupts.map((i: any) => {
        const schema = i.metadata?.requestedSchema;
        const steps = schemaToSteps(schema);
        const done = answers[i.id];
        return (
          <div key={i.id} className="rx-elicitation" role="alertdialog"
            data-rx-anchor={`elicitation:${i.id}`}
            aria-label="Agent question">
            <div className="rx-approval-title">{i.message ?? "The agent has a question"}</div>
            {done ? (
              <div className="rx-approval-receipt" role="status">
                <Check size={14} aria-hidden /> Answered: {done.action}
              </div>
            ) : steps && steps.length === 1 ? (
              <OptionList options={steps[0].options}
                selectionMode={steps[0].selectionMode}
                minSelections={steps[0].minSelections}
                maxSelections={steps[0].maxSelections}
                ariaLabel={steps[0].question}
                onConfirm={(ids) => void answer(i.id, "accept",
                  { [steps[0].id]: steps[0].selectionMode === "multiple"
                      ? ids : ids[0] })} />
            ) : steps ? (
              <QuestionFlow steps={steps}
                onComplete={(a) => void answer(i.id, "accept",
                  Object.fromEntries(Object.entries(a).map(([k, v]) => [
                    k, steps.find((s) => s.id === k)?.selectionMode === "multiple"
                      ? v : v[0]])))} />
            ) : i.metadata?.url ? (
              <p><a href={i.metadata.url} target="_blank" rel="noreferrer">
                Open the requested page</a>, then confirm.</p>
            ) : (
              <ElicitationForm schema={schema} busy={busy}
                onSubmit={(content) => void answer(i.id, "accept", content)} />
            )}
            {!done ? (
              <div className="rx-approval-actions">
                <button className="rx-danger" disabled={busy}
                  onClick={() => void answer(i.id, "decline")}>Decline</button>
                <button disabled={busy}
                  onClick={() => void answer(i.id, "cancel")}>Cancel</button>
              </div>
            ) : null}
          </div>
        );
      })}
      {error ? <div className="rx-error" role="alert">{error}</div> : null}
    </div>
  );
}

function ElicitationForm({ schema, busy, onSubmit }: {
  schema: any; busy?: boolean; onSubmit: (content: any) => void;
}) {
  const props: [string, any][] = Object.entries(schema?.properties ?? {});
  const [values, setValues] = useState<Record<string, any>>({});
  if (!props.length) {
    return <button disabled={busy} onClick={() => onSubmit({})}>Continue</button>;
  }
  return (
    <form className="rx-elicitation-form" onSubmit={(e) => {
      e.preventDefault();
      const content: Record<string, any> = {};
      for (const [id, prop] of props) {
        const v = values[id] ?? prop.default;
        if (v === undefined || v === "") continue;
        content[id] = prop.type === "number" || prop.type === "integer"
          ? Number(v) : v;
      }
      onSubmit(content);
    }}>
      {props.map(([id, prop]) => (
        <label key={id} className="field">
          <span>{prop.title ?? id}
            {(schema.required ?? []).includes(id) ? " *" : ""}</span>
          {prop.type === "boolean" ? (
            <input type="checkbox" aria-label={prop.title ?? id}
              checked={!!values[id]}
              onChange={(e) => setValues({ ...values, [id]: e.target.checked })} />
          ) : (
            <input aria-label={prop.title ?? id}
              type={prop.type === "number" || prop.type === "integer"
                ? "number" : prop.format === "email" ? "email" : "text"}
              required={(schema.required ?? []).includes(id)}
              value={values[id] ?? ""}
              onChange={(e) => setValues({ ...values, [id]: e.target.value })} />
          )}
          {prop.description ? <span className="hint">{prop.description}</span> : null}
        </label>
      ))}
      <button type="submit" className="btn btn-primary" disabled={busy}>
        Submit answer
      </button>
    </form>
  );
}

// ---------- 64 Recommendation card ----------
export function RecommendationCards() {
  const acp = useAcpState();
  const suggestions: any[] = Array.isArray(acp?.promptSuggestions)
    ? acp.promptSuggestions : [];
  const [dismissed, setDismissed] = useState<Record<string, boolean>>({});
  const [accepted, setAccepted] = useState<Record<string, boolean>>({});
  const shown = suggestions.filter((s) => s?.prompt && !dismissed[s.prompt]);
  if (!shown.length) return null;
  return (
    <section className="rx-recommendations" aria-label="Recommendations">
      {shown.map((s) => (
        <div key={s.prompt} className="rx-recommendation"
          data-slot="recommendation-card">
          <div className="rx-recommendation-q">
            <Lightbulb size={15} aria-hidden />
            {s.title ?? s.prompt}
          </div>
          {s.description ? <p className="muted">{s.description}</p> : null}
          {accepted[s.prompt] ? (
            <div className="rx-approval-receipt" role="status">
              <Check size={14} aria-hidden /> Accepted — sent to the agent
            </div>
          ) : (
            <div className="rx-recommendation-foot">
              <span className="rx-confidence" aria-hidden><i /><i /><i /></span>
              <span className="rx-confidence-label">
                {s.confidence ? `${s.confidence} confidence` : "suggested"}
              </span>
              <span className="rx-composer-spacer" />
              <button type="button" className="ghost-btn"
                aria-label={`Dismiss recommendation ${s.title ?? s.prompt}`}
                onClick={() => setDismissed({ ...dismissed, [s.prompt]: true })}>
                <X size={13} aria-hidden /> Alternatives
              </button>
              <ThreadPrimitive.Suggestion prompt={s.prompt} send
                className="btn btn-primary rx-recommendation-accept"
                onClick={() => setAccepted({ ...accepted, [s.prompt]: true })}>
                Accept <ArrowRight size={14} aria-hidden />
              </ThreadPrimitive.Suggestion>
            </div>
          )}
        </div>
      ))}
    </section>
  );
}

// ---------- 65 Artifact card ----------
export function ArtifactCard({ data, onDownload, onPreview }: {
  data: any;
  onDownload?: (artifactId: string, name: string) => void;
  onPreview?: (artifactId: string, name: string) => void;
}) {
  const name = data?.name ?? "artifact";
  const meta = [
    data?.words ? `${data.words} words` : null,
    typeof data?.byteSize === "number" ? `${data.byteSize} B` : null,
    data?.path && data.path !== name ? data.path : null,
  ].filter(Boolean).join(" · ");
  return (
    <div className="rx-artifact-card" data-slot="artifact-card"
      data-rx-anchor={data?.artifactId ? `artifact:${data.artifactId}` : undefined}
      aria-label={`Artifact ${name}`}>
      <FileText size={18} aria-hidden className="rx-artifact-icon" />
      <span className="rx-artifact-main">
        <span className="rx-artifact-title">{name}</span>
        <span className="rx-artifact-meta">{meta || "artifact"}</span>
      </span>
      {onPreview && data?.artifactId ? (
        <button type="button" className="ghost-btn"
          aria-label={`Preview ${name}`}
          onClick={() => onPreview(data.artifactId, name)}>
          <Eye size={14} aria-hidden /> Preview
        </button>
      ) : null}
      {onDownload && data?.artifactId ? (
        <button type="button" className="ghost-btn"
          aria-label={`Download ${name}`}
          onClick={() => onDownload(data.artifactId, name)}>
          <Download size={14} aria-hidden /> Download
        </button>
      ) : null}
    </div>
  );
}

// ---------- A6/A7 shared approval decision + queue ----------

/** One decision state for every approval surface (main thread,
 *  subagent task card A7, cross-conversation queue A6): REST decision
 *  is authoritative and lands before the AG-UI resume, which must
 *  answer every open approval interrupt. */
interface ApprovalDecisionState {
  interrupts: any[];
  decisions: Record<string, string>;
  busy: boolean;
  error: string;
  decide: (approvalId: string, decision: string,
    grant?: ApprovalGrant) => Promise<void>;
}
const ApprovalDecisionCtx = React.createContext<ApprovalDecisionState | null>(null);

export function ApprovalDecisionProvider({ agent, onRegister, children }: {
  agent: any;
  onRegister?: (decide: ((id: string, d: string,
    grant?: ApprovalGrant) => Promise<void>) | null) => void;
  children: React.ReactNode;
}) {
  const interrupts = useAgUiInterrupts()
    .filter((i: any) => i.reason !== "elicitation" && !i.metadata?.elicitationId);
  const submit = useAgUiSubmitInterruptResponses();
  const [decisions, setDecisions] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const interruptsRef = useRef(interrupts);
  interruptsRef.current = interrupts;
  const decisionsRef = useRef(decisions);
  decisionsRef.current = decisions;
  const grantsRef = useRef<Record<string, ApprovalGrant>>({});

  const decide = useCallback(async (approvalId: string,
    decision: string, grant?: ApprovalGrant) => {
    setBusy(true);
    setError("");
    try {
      const res = await agent.rest(`/approvals/${approvalId}/decision`, {
        method: "POST",
        body: JSON.stringify(approvalDecisionBody(decision, grant)),
      });
      if (!res.ok) throw new Error(`decision failed (${res.status})`);
      if (decision === "always_allow" && grant)
        grantsRef.current[approvalId] = grant;
      const next = { ...decisionsRef.current, [approvalId]: decision };
      setDecisions(next);
      const open = interruptsRef.current;
      if (open.length && open.every((i: any) => next[i.id])) {
        await submit(open.map((i: any) => ({
          interruptId: i.id,
          status: "resolved" as const,
          payload: { approvalId: i.id, decision: next[i.id],
            ...(grantsRef.current[i.id] ?? {}) },
        })));
        grantsRef.current = {};
        setDecisions({});
      }
    } catch (e: any) {
      setError(e?.message ?? String(e));
      throw e;
    } finally {
      setBusy(false);
    }
  }, [agent, submit]);

  useEffect(() => {
    onRegister?.(decide);
    return () => onRegister?.(null);
  }, [decide, onRegister]);

  return (
    <ApprovalDecisionCtx.Provider
      value={{ interrupts, decisions, busy, error, decide }}>
      {children}
    </ApprovalDecisionCtx.Provider>
  );
}

/** Approval cards for the interrupts matching `filter` (main thread
 *  excludes known-subagent ones; task cards include only theirs). */
export function ApprovalInterruptCards({ filter }: {
  filter: (interrupt: any) => boolean;
}) {
  const ctx = useContext(ApprovalDecisionCtx);
  if (!ctx) return null;
  const shown = ctx.interrupts.filter(filter);
  if (!shown.length) return null;
  return (
    <div className="rx-approvals">
      {shown.map((i: any) => {
        const meta = i.metadata ?? {};
        const capability = meta.capability as string | undefined;
        return (
          <ApprovalCard key={i.id} anchorId={i.id}
            title="Approval required"
            subtitle={meta.toolCall?.title ?? i.message
              ?? "The agent is requesting permission to continue."}
            capability={capability}
            targetPath={meta.targetPath
              ?? meta.toolCall?.locations?.[0]?.path
              ?? meta.toolCall?.rawInput?.path}
            rawInput={meta.toolCall?.rawInput}
            toolCall={meta.toolCall}
            serverScopeOptions={meta.scopeOptions}
            destructive={capability === "shell.exec" || capability === "fs.write"}
            decided={ctx.decisions[i.id]}
            busy={ctx.busy}
            onDecide={(d, g) => void ctx.decide(i.id, d, g)
              .catch(() => undefined)} />
        );
      })}
      {ctx.error ? <div className="rx-error" role="alert">{ctx.error}</div> : null}
    </div>
  );
}

/** A7: answer a subagent's approval inside its task card. */
export function SubagentApprovalCards({ sessionId }: { sessionId: string }) {
  const ctx = useContext(ApprovalDecisionCtx);
  const mine = ctx?.interrupts.filter(
    (i: any) => i.metadata?.subagentSessionId === sessionId) ?? [];
  if (!mine.length) return null;
  return (
    <div className="rx-subagent-approval" data-slot="subagent-approval">
      <ApprovalInterruptCards
        filter={(i) => i.metadata?.subagentSessionId === sessionId} />
    </div>
  );
}

const queueItems = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

/** A6: pending approvals + elicitations across all conversations.
 *  Current-conversation approvals decide through the mounted runtime
 *  (same durable gate + resume); other conversations decide via REST
 *  + a drained resume stream (agent.resumeGate), so only that run
 *  resumes. Current-conversation elicitations answer in-thread. */
export function ApprovalsQueue({ agent, rest, conversationId, threads,
  onDecideCurrent, onClose, onOpenConversation }: {
  agent: any;
  rest: (path: string, init?: RequestInit) => Promise<Response>;
  conversationId: string;
  threads: { id: string; title?: string }[];
  onDecideCurrent?: ((id: string, d: string,
    grant?: ApprovalGrant) => Promise<void>) | null;
  onClose: () => void;
  onOpenConversation: (id: string) => void;
}) {
  const [approvals, setApprovals] = useState<any[]>([]);
  const [elicitations, setElicitations] = useState<any[]>([]);
  const [busyId, setBusyId] = useState("");
  const [error, setError] = useState("");
  const [choices, setChoices] = useState<Record<string, string>>({});
  const [scopes, setScopes] = useState<
    Record<string, ApprovalGrantScope>>({});

  const refresh = useCallback(async () => {
    try {
      const [a, e] = await Promise.all([
        rest("/approvals?status=pending"),
        rest("/elicitations?status=pending"),
      ]);
      if (a.ok) setApprovals(queueItems(await a.json()));
      if (e.ok) setElicitations(queueItems(await e.json()));
    } catch { /* keep last list */ }
  }, [rest]);

  useEffect(() => {
    void refresh();
    const t = setInterval(() => void refresh(), 3000);
    return () => clearInterval(t);
  }, [refresh]);

  const titleOf = (convId?: string) =>
    threads.find((t) => t.id === convId)?.title
    ?? (convId ? convId.slice(0, 8) : "—");

  const decideApproval = async (row: any, decision: string,
    grant?: ApprovalGrant) => {
    setBusyId(row.id);
    setError("");
    try {
      // Wave A LLM tool gate: the loop is still running server-side
      // and polls the durable row — decide via REST only, never an
      // interrupt resume (which would start a duplicate run).
      const target = typeof row.target_json === "string"
        ? JSON.parse(row.target_json) : row.target_json;
      if (target?.llmTool) {
        const res = await agent.rest(`/approvals/${row.id}/decision`, {
          method: "POST",
          body: JSON.stringify(approvalDecisionBody(decision, grant)),
        });
        if (!res.ok) throw new Error(`decision failed (${res.status})`);
      } else if (row.conversation_id === conversationId && onDecideCurrent) {
        await onDecideCurrent(row.id, decision, grant);
      } else {
        const res = await agent.rest(`/approvals/${row.id}/decision`, {
          method: "POST",
          body: JSON.stringify(approvalDecisionBody(decision, grant)),
        });
        if (!res.ok) throw new Error(`decision failed (${res.status})`);
        await agent.resumeGate(row.conversation_id, [{
          interruptId: row.id, status: "resolved",
          payload: { approvalId: row.id, decision,
            ...(decision === "always_allow" && grant ? grant : {}) },
        }]);
      }
      await refresh();
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusyId("");
    }
  };

  const answerElicitation = async (row: any, action: string, content?: any) => {
    setBusyId(row.id);
    setError("");
    try {
      const res = await agent.rest(`/elicitations/${row.id}/answer`, {
        method: "POST",
        body: JSON.stringify({ action, content: content ?? {} }),
      });
      if (!res.ok) throw new Error(`answer failed (${res.status})`);
      await agent.resumeGate(row.conversation_id, [{
        interruptId: row.id, status: "resolved",
        payload: { elicitationId: row.id, action, content: content ?? {} },
      }]);
      await refresh();
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusyId("");
    }
  };

  if (!approvals.length && !elicitations.length) {
    return (
      <div className="rx-dialog-content" aria-label="Approvals queue">
        <p className="hint">No pending approvals or questions across
          your conversations.</p>
        {error ? <div className="rx-error" role="alert">{error}</div> : null}
      </div>
    );
  }
  return (
    <div className="rx-dialog-content rx-approvals-queue"
      aria-label="Approvals queue">
      {approvals.map((row) => {
        const target = (typeof row.target_json === "string"
          ? (() => { try { return JSON.parse(row.target_json); }
                     catch { return {}; } })()
          : row.target_json) ?? {};
        const current = row.conversation_id === conversationId;
        const scopeOptions = approvalScopeOptions({
          capability: row.capability,
          targetPath: target.path ?? target.targetPath
            ?? target.toolCall?.locations?.[0]?.path,
          rawInput: target.toolCall?.rawInput ?? target.rawInput
            ?? (target.command ? { command: target.command }
              : undefined),
          toolCall: target.toolCall,
          serverOptions: target.scopeOptions,
        });
        const selectedScope = scopeOptions.find(
          (o) => o.grant_scope === scopes[row.id])
          ?? defaultScopeOption(scopeOptions);
        return (
          <div key={row.id} className="rx-queue-row" data-slot="queue-approval">
            <div className="rx-queue-head">
              <ShieldAlert size={14} aria-hidden />
              <span className="rx-queue-title">
                {target.toolCall?.title ?? row.capability}
              </span>
              {target.subagentSessionId
                ? <span className="rx-tool-chip">subagent</span> : null}
              <span className="muted">{titleOf(row.conversation_id)}</span>
            </div>
            <div className="rx-queue-meta muted">
              <code>{row.capability}</code>
              {target.path ? <> · <code>{target.path}</code></> : null}
              {current ? " · this conversation" : ""}
            </div>
            <ApprovalDiffs toolCall={target.toolCall} />
            <div className="rx-approval-actions">
              {selectedScope ? (
                <ApprovalScopeSelector options={scopeOptions}
                  value={selectedScope.grant_scope}
                  disabled={busyId === row.id}
                  onChange={(scope) => setScopes(
                    { ...scopes, [row.id]: scope })} />
              ) : (
                <span className="rx-approval-scope-hint"
                  data-slot="approval-scope-unavailable">
                  No scoped Always Allow available (no workspace
                  bound) — Allow Once or bind a workspace.
                </span>
              )}
              <div className="rx-approval-action-buttons">
                <button disabled={busyId === row.id}
                  onClick={() => void decideApproval(row, "allow_once")}>
                  Allow Once</button>
                <button disabled={busyId === row.id || !selectedScope}
                  title={selectedScope
                    ? alwaysAllowTitle(row.capability, target.path,
                        selectedScope)
                    : "No scoped grant available for this approval"
                      + " (capability-wide grants are not offered)"}
                  onClick={() => selectedScope
                    && void decideApproval(row, "always_allow", {
                      grant_scope: selectedScope.grant_scope,
                      grant_pattern: selectedScope.grant_pattern,
                    })}>
                  Always Allow ({selectedScope?.buttonLabel
                    ?? "unavailable"})</button>
                <button className="rx-danger" disabled={busyId === row.id}
                  onClick={() => void decideApproval(row, "deny")}>
                  Deny</button>
                {!current ? (
                  <button className="ghost-btn"
                    onClick={() => onOpenConversation(
                      row.conversation_id)}>
                    Open</button>
                ) : null}
              </div>
            </div>
          </div>
        );
      })}
      {elicitations.map((row) => {
        const current = row.conversation_id === conversationId;
        const schema = typeof row.schema_json === "string"
          ? (() => { try { return JSON.parse(row.schema_json); }
                     catch { return null; } })()
          : row.schema_json;
        const steps = schemaToSteps(schema);
        return (
          <div key={row.id} className="rx-queue-row" data-slot="queue-elicitation">
            <div className="rx-queue-head">
              <Lightbulb size={14} aria-hidden />
              <span className="rx-queue-title">{row.message}</span>
              <span className="muted">{titleOf(row.conversation_id)}</span>
            </div>
            {current ? (
              <div className="rx-approval-actions">
                <button onClick={onClose}>Answer in thread</button>
              </div>
            ) : steps ? (
              <>
                {steps.map((step) => (
                  <label key={step.id} className="field">
                    <span>{step.question}</span>
                    <select aria-label={step.question}
                      value={choices[`${row.id}:${step.id}`]
                        ?? step.options[0]?.id ?? ""}
                      onChange={(e) => setChoices({
                        ...choices,
                        [`${row.id}:${step.id}`]: e.target.value,
                      })}>
                      {step.options.map((o) => (
                        <option key={o.id} value={o.id}>{o.label}</option>
                      ))}
                    </select>
                  </label>
                ))}
                <div className="rx-approval-actions">
                  <button disabled={busyId === row.id}
                    onClick={() => void answerElicitation(row, "accept",
                      Object.fromEntries(steps.map((step) => [
                        step.id,
                        step.selectionMode === "multiple"
                          ? [choices[`${row.id}:${step.id}`]
                              ?? step.options[0]?.id]
                          : choices[`${row.id}:${step.id}`]
                            ?? step.options[0]?.id,
                      ])))}>
                    Submit answer</button>
                  <button className="rx-danger" disabled={busyId === row.id}
                    onClick={() => void answerElicitation(row, "decline")}>
                    Decline</button>
                  <button className="ghost-btn"
                    onClick={() => onOpenConversation(row.conversation_id)}>
                    Open</button>
                </div>
              </>
            ) : (
              <div className="rx-approval-actions">
                <button className="ghost-btn"
                  onClick={() => onOpenConversation(row.conversation_id)}>
                  Open to answer</button>
              </div>
            )}
          </div>
        );
      })}
      {error ? <div className="rx-error" role="alert">{error}</div> : null}
    </div>
  );
}
