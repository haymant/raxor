import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * Git handler registry: register handler repositories (review the
 * pending diff, then explicitly confirm — nothing is registered
 * silently), browse builtin + script handlers grouped by namespace,
 * inspect a handler spec, export a draft handler into a repo
 * branch, and explicitly commit / push / merge the local registry
 * with its remote (never automatic, never forced; conflicts are
 * resolved per path). RestFn base already includes /api/v1.
 * Backend contract: docs/HANDLER-REGISTRY.md.
 */

export type EffectClass =
  | "pure" | "local_idempotent" | "external_non_idempotent";
export const EFFECT_CLASSES: EffectClass[] = [
  "pure", "local_idempotent", "external_non_idempotent",
];

export type WorkspacePermission = "none" | "read" | "write";
export const WORKSPACE_PERMISSIONS: WorkspacePermission[] = [
  "none", "read", "write",
];

export interface HandlerPermissions {
  network?: boolean;
  workspace?: WorkspacePermission | string;
  env?: string[];
  [key: string]: unknown;
}

export interface HandlerSummary {
  handler_key: string;
  schema_version?: string;
  input_schema?: unknown;
  output_schema?: unknown;
  effect_class?: string;
  version?: string;
  language?: string;
  namespace?: string;
  name?: string;
  description?: string;
  repo_id?: string | null;
  repo_name?: string | null;
  commit_sha?: string | null;
  source_hash?: string | null;
  path?: string | null;
  mutating?: boolean;
  permissions?: HandlerPermissions | string[] | null;
  tags?: string[];
  readme?: string | null;
  source?: string | null;
  /** Tolerated legacy spelling; the backend marks the local
   *  registry by repo_id "local" on handler items. */
  local?: boolean;
  is_local?: boolean;
  [key: string]: unknown;
}

export interface HandlerDiffChange {
  handler_key: string;
  before?: HandlerSummary | null;
  after?: HandlerSummary | null;
}

export interface HandlerPendingDiff {
  added?: HandlerSummary[];
  changed?: HandlerDiffChange[];
  removed?: HandlerSummary[];
  unchanged_count?: number;
}

export interface HandlerRepo {
  id: string;
  name?: string;
  source?: string;
  branch?: string | null;
  status?: string;
  current_commit?: string | null;
  pending_commit?: string | null;
  pending_diff?: HandlerPendingDiff | null;
  last_sync_at?: string | null;
  last_error?: string | null;
  handler_count?: number;
  /** Auto-initialised local registry in the lake (id "local",
   *  registered by default on first start). The backend field is
   *  `local`; `is_local` is tolerated from older backends. */
  local?: boolean;
  is_local?: boolean;
  local_path?: string | null;
  remote_url?: string | null;
  remote?: string | null;
  /** Live git status vs origin/<branch> (null until a remote
   *  branch exists to compare against). */
  ahead?: number | null;
  behind?: number | null;
  dirty?: boolean;
  conflict?: boolean;
  remote_empty?: boolean;
  unrelated?: boolean;
  created_at?: string;
  updated_at?: string;
  [key: string]: unknown;
}

export type MergeChoice = "local" | "remote" | "both";

export interface MergeConflictSide {
  version?: string | null;
  hash?: string | null;
  language?: string | null;
  present?: boolean;
  invalid?: boolean;
  [key: string]: unknown;
}

export interface MergeConflict {
  path: string;
  handler_key?: string | null;
  kind?: "handler" | "file" | string;
  local?: MergeConflictSide | null;
  remote?: MergeConflictSide | null;
}

export interface HandlerDraftResult {
  branch?: string;
  path?: string;
  files?: string[];
  git_status?: string;
  [key: string]: unknown;
}

export type HandlerLanguage = "python" | "typescript" | "bash";

/** Script (registered) handler keys are namespaced `ns.name` and are
 *  not builtin/raxor-internal keys. */
export function isScriptHandlerKey(key: unknown): boolean {
  return typeof key === "string" && key.includes(".")
    && !key.startsWith("builtin.") && !key.startsWith("raxor.");
}

export function handlerNamespace(h: HandlerSummary): string {
  if (h.namespace) return h.namespace;
  const key = h.handler_key ?? "";
  const dot = key.lastIndexOf(".");
  return dot > 0 ? key.slice(0, dot) : "(no namespace)";
}

export function builtinHandlers(items: HandlerSummary[]): HandlerSummary[] {
  return items.filter((h) => !h.repo_id);
}

export function scriptHandlers(items: HandlerSummary[]): HandlerSummary[] {
  return items.filter((h) => !!h.repo_id);
}

export function handlerNamespaces(items: HandlerSummary[]): string[] {
  return [...new Set(items.map(handlerNamespace))].sort();
}

/** Client-side search + namespace filter (the per-repo endpoint does
 *  the same server-side; this covers the all-repos view). */
export function filterHandlers(
  items: HandlerSummary[], search: string, namespace: string,
): HandlerSummary[] {
  const q = search.trim().toLowerCase();
  return items.filter((h) => {
    if (namespace && handlerNamespace(h) !== namespace) return false;
    if (!q) return true;
    const haystack = [
      h.handler_key, h.namespace, h.name, h.description, h.language,
      h.effect_class, h.repo_name, ...(h.tags ?? []),
    ].filter(Boolean).join(" ").toLowerCase();
    return q.split(/\s+/).every((word) => haystack.includes(word));
  });
}

export interface HandlerGroup {
  namespace: string;
  items: HandlerSummary[];
}

export function groupHandlersByNamespace(
  items: HandlerSummary[],
): HandlerGroup[] {
  const groups = new Map<string, HandlerSummary[]>();
  for (const h of items) {
    const ns = handlerNamespace(h);
    groups.set(ns, [...(groups.get(ns) ?? []), h]);
  }
  return [...groups.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([namespace, group]) => ({
      namespace,
      items: [...group].sort((a, b) =>
        a.handler_key.localeCompare(b.handler_key)),
    }));
}

export function shortCommit(sha: unknown): string {
  return typeof sha === "string" && sha ? sha.slice(0, 7) : "—";
}

/** The auto-initialised local registry: backend `local: true` /
 *  id "local" (legacy `is_local` tolerated). */
export function isLocalRepo(repo: HandlerRepo): boolean {
  return repo.local === true || repo.id === "local"
    || repo.is_local === true;
}

export function isLocalHandler(handler: HandlerSummary): boolean {
  return handler.repo_id === "local" || handler.local === true
    || handler.is_local === true;
}

/** One-line git status for the local registry card:
 *  ahead/behind vs the remote branch, dirty/clean, and the
 *  remote_empty / unrelated / conflict flags when set. */
export function repoGitStatusLine(repo: HandlerRepo): string {
  const count = (n: number | null | undefined) =>
    typeof n === "number" ? String(n) : "—";
  const parts = [
    `ahead ${count(repo.ahead)}`,
    `behind ${count(repo.behind)}`,
    repo.dirty ? "dirty (uncommitted changes)" : "clean",
  ];
  if (repo.remote_empty) parts.push("remote empty");
  if (repo.unrelated) parts.push("unrelated histories");
  if (repo.conflict) parts.push("merge conflict in progress");
  return parts.join(" · ");
}

/** Why Push is unavailable, or null when it can run. Push is
 *  explicit-only and never forced, so a dirty tree, a merge in
 *  progress, or being behind the remote all block it. */
export function pushDisabledReason(repo: HandlerRepo): string | null {
  if (!repoRemoteUrl(repo)) return "Set a remote URL first";
  if (repo.conflict) return "Resolve or abort the merge in progress first";
  if (repo.dirty) return "Commit local changes first";
  if ((repo.behind ?? 0) > 0) {
    return "Behind the remote — merge from remote first (push is never forced)";
  }
  return null;
}

/** Why Merge / sync-from-remote is unavailable, or null. A merge
 *  already in progress stays enabled: re-running it re-reports the
 *  conflicts to resolve. */
export function mergeDisabledReason(repo: HandlerRepo): string | null {
  if (!repoRemoteUrl(repo)) return "Set a remote URL first";
  if (repo.dirty && !repo.conflict) return "Commit local changes first";
  if (repo.remote_empty && !repo.conflict) {
    return "Remote is empty — push first";
  }
  return null;
}

export function conflictKind(
  conflict: MergeConflict,
): "handler" | "file" {
  if (conflict.kind === "handler" || conflict.kind === "file") {
    return conflict.kind;
  }
  return conflict.handler_key ? "handler" : "file";
}

/** "both" (keep local, land remote under a -remote suffix) only
 *  applies to handler conflicts; plain files take local/remote. */
export function resolutionChoices(
  conflict: MergeConflict,
): MergeChoice[] {
  return conflictKind(conflict) === "handler"
    ? ["local", "remote", "both"] : ["local", "remote"];
}

/** Parse a 409 merge-conflict body
 *  ({status:"conflict", conflicts:[...]}); null otherwise. */
export function parseMergeConflicts(body: any): MergeConflict[] | null {
  if (!body || body.status !== "conflict"
    || !Array.isArray(body.conflicts)) return null;
  const conflicts = body.conflicts.filter(
    (c: any) => c && typeof c.path === "string" && c.path);
  return conflicts.length ? conflicts as MergeConflict[] : null;
}

export function missingResolutions(
  conflicts: MergeConflict[],
  resolutions: Record<string, MergeChoice>,
): string[] {
  return conflicts
    .filter((c) => !resolutionChoices(c).includes(resolutions[c.path]))
    .map((c) => c.path);
}

/** {resolutions:{path:choice}} payload, restricted to the known
 *  conflict paths with a valid choice for each. */
export function buildResolutionsPayload(
  conflicts: MergeConflict[],
  resolutions: Record<string, MergeChoice>,
): { resolutions: Record<string, MergeChoice> } {
  const picked: Record<string, MergeChoice> = {};
  for (const c of conflicts) {
    const choice = resolutions[c.path];
    if (resolutionChoices(c).includes(choice)) picked[c.path] = choice;
  }
  return { resolutions: picked };
}

/** Short label for one side of a conflict (version + source hash
 *  for handlers, present/absent for files). */
export function conflictSideLabel(
  side: MergeConflictSide | null | undefined,
): string {
  if (!side) return "absent";
  if (side.invalid) return "invalid handler spec";
  const parts: string[] = [];
  if (side.version) parts.push(`v${side.version}`);
  if (side.language) parts.push(side.language);
  if (side.hash) parts.push(`hash ${String(side.hash).slice(0, 12)}…`);
  if (parts.length) return parts.join(" · ");
  if (side.present === true) return "present";
  if (side.present === false) return "absent";
  return "present";
}

export function localRepo(repos: HandlerRepo[]): HandlerRepo | null {
  return repos.find(isLocalRepo) ?? null;
}

/** Local registry first, then the rest in server order — it is the
 *  default registry shown in lists and selects. */
export function sortReposLocalFirst(repos: HandlerRepo[]): HandlerRepo[] {
  return [...repos].sort((a, b) =>
    Number(isLocalRepo(b)) - Number(isLocalRepo(a)));
}

/** Path to show for a repo: the local registry's lake path when
 *  reported, else its source. */
export function repoDisplayPath(repo: HandlerRepo): string | null {
  return repo.local_path ?? (isLocalRepo(repo) ? repo.source ?? null : null);
}

export function repoRemoteUrl(repo: HandlerRepo): string {
  return repo.remote_url ?? repo.remote ?? "";
}

export function repoOptionLabel(repo: HandlerRepo): string {
  return `${repo.name ?? repo.id}${isLocalRepo(repo) ? " (local)" : ""}`;
}

/** Pin label for a definition transition's handler_pin (string sha,
 *  or an object carrying commit_sha / commit / sha). */
export function handlerPinLabel(pin: unknown): string | null {
  if (typeof pin === "string" && pin) return shortCommit(pin);
  if (pin && typeof pin === "object") {
    const p = pin as Record<string, unknown>;
    const sha = p.commit_sha ?? p.commit ?? p.sha;
    if (typeof sha === "string" && sha) return shortCommit(sha);
  }
  return null;
}

const permissionValue = (v: unknown): string | null => {
  if (v === true) return "yes";
  // workspace "none" (and false/absent) grants nothing.
  if (v === false || v == null || v === "" || v === "none") return null;
  if (Array.isArray(v)) return v.length ? v.join(", ") : null;
  return String(v);
};

/** One-line permissions summary; "none" when nothing is granted. */
export function permissionsSummary(
  permissions: HandlerSummary["permissions"],
): string {
  if (Array.isArray(permissions)) {
    return permissions.length ? permissions.join(", ") : "none";
  }
  if (!permissions || typeof permissions !== "object") return "none";
  const parts: string[] = [];
  for (const key of ["network", "workspace", "env"]) {
    const value = permissionValue(permissions[key]);
    if (value) parts.push(value === "yes" ? key : `${key}: ${value}`);
  }
  for (const [key, value] of Object.entries(permissions)) {
    if (["network", "workspace", "env"].includes(key)) continue;
    const v = permissionValue(value);
    if (v) parts.push(v === "yes" ? key : `${key}: ${v}`);
  }
  return parts.length ? parts.join(" · ") : "none";
}

/** Compact meta line used in lists and diff rows. */
export function handlerMetaLine(h: HandlerSummary): string {
  return [
    h.language,
    h.version ? `v${h.version}` : null,
    h.effect_class,
    h.mutating ? "mutating" : "non-mutating",
    `permissions: ${permissionsSummary(h.permissions)}`,
  ].filter(Boolean).join(" · ");
}

export interface DiffSummary {
  added: number;
  changed: number;
  removed: number;
  unchanged: number;
  text: string;
}

export function diffSummary(
  diff: HandlerPendingDiff | null | undefined,
): DiffSummary {
  const added = diff?.added?.length ?? 0;
  const changed = diff?.changed?.length ?? 0;
  const removed = diff?.removed?.length ?? 0;
  const unchanged = diff?.unchanged_count ?? 0;
  return {
    added, changed, removed, unchanged,
    text: `${added} added · ${changed} changed · ${removed} removed`
      + ` · ${unchanged} unchanged`,
  };
}

/** Repo/draft responses may be the object itself or wrapped. */
export function unwrapItem<T>(body: any): T | null {
  if (!body || typeof body !== "object") return null;
  if (body.id || body.branch || body.path) return body as T;
  return (body.repo ?? body.item ?? body.handler_repo ?? null) as T | null;
}

export function formatHandlerError(body: any, fallback: string): string {
  if (typeof body?.error === "string" && body.error) return body.error;
  const missing = body?.missing_resolutions;
  if (Array.isArray(missing) && missing.length) {
    return `Choose a resolution for: ${missing.join(", ")}`;
  }
  const remaining = body?.remaining_unmerged;
  if (Array.isArray(remaining) && remaining.length) {
    return `Still unmerged: ${remaining.join(", ")}`;
  }
  if (body?.status === "conflict") {
    return "Merge conflict — choose how to resolve each path below";
  }
  return fallback;
}

export function formatJson(value: unknown): string {
  if (value === undefined || value === null) return "—";
  if (typeof value === "string") {
    try { return JSON.stringify(JSON.parse(value), null, 2); }
    catch { return value; }
  }
  return JSON.stringify(value, null, 2);
}

/** stdin/stdout JSON stub per language: stdin is the envelope
 *  {input, args, params, inputs, context}; stdout is one JSON
 *  value validated against the output schema. */
export function draftStub(
  language: HandlerLanguage, namespace = "my", name = "handler",
): string {
  const key = `${namespace || "my"}.${name || "handler"}`;
  switch (language) {
    case "typescript":
      return `// ${key} — envelope JSON on stdin, JSON on stdout.\n`
        + `const chunks: Buffer[] = [];\n`
        + `process.stdin.on("data", (c) => chunks.push(c as Buffer));\n`
        + `process.stdin.on("end", () => {\n`
        + `  const envelope = JSON.parse(Buffer.concat(chunks).toString() || "{}");\n`
        + `  const input = envelope.input ?? {};\n`
        + `  const output = { ok: true, echo: input };\n`
        + `  process.stdout.write(JSON.stringify(output));\n`
        + `});\n`;
    case "bash":
      return `#!/usr/bin/env bash\n`
        + `# ${key} — envelope JSON on stdin, JSON on stdout.\n`
        + `set -euo pipefail\n`
        + `envelope="$(cat)"\n`
        + `printf '{"ok": true, "echo": %s}' "\${envelope:-{}}"\n`;
    default:
      return `"""${key} — envelope JSON on stdin, JSON on stdout."""\n`
        + `import json\nimport sys\n\n\n`
        + `def main() -> None:\n`
        + `    envelope = json.load(sys.stdin) if not sys.stdin.isatty() else {}\n`
        + `    input_data = envelope.get("input", {})\n`
        + `    json.dump({"ok": True, "echo": input_data}, sys.stdout)\n\n\n`
        + `if __name__ == "__main__":\n    main()\n`;
  }
}

export interface DraftForm {
  repoId: string;
  namespace: string;
  name: string;
  language: HandlerLanguage;
  version: string;
  description: string;
  effectClass: EffectClass;
  mutating: boolean;
  network: boolean;
  workspace: WorkspacePermission;
  env: string;
  source: string;
  inputSchema: string;
  outputSchema: string;
  tags: string;
}

// Backend segment rule: lowercase [a-z0-9_-] starting with a
// letter or digit (namespace segments may be dotted).
const SEGMENT = /^[a-z0-9][a-z0-9_-]*$/;

export function validateDraft(form: DraftForm): string[] {
  const errors: string[] = [];
  if (!form.repoId) errors.push("Choose a repository for the draft");
  const ns = form.namespace.trim();
  if (!ns || !ns.split(".").every((s) => SEGMENT.test(s))) {
    errors.push("Namespace must be lowercase dot-separated segments "
      + "(e.g. finance.news)");
  }
  if (!SEGMENT.test(form.name.trim())) {
    errors.push("Name must be one lowercase segment (e.g. summarize)");
  }
  if (!EFFECT_CLASSES.includes(form.effectClass)) {
    errors.push("Effect class must be pure, local_idempotent, "
      + "or external_non_idempotent");
  }
  if (!WORKSPACE_PERMISSIONS.includes(form.workspace)) {
    errors.push("Workspace permission must be none, read, or write");
  }
  if (!form.source.trim()) errors.push("Source must not be empty");
  for (const [label, text] of [
    ["Input schema", form.inputSchema],
    ["Output schema", form.outputSchema],
  ] as const) {
    try {
      const value = JSON.parse(text);
      if (!value || typeof value !== "object" || Array.isArray(value)) {
        errors.push(`${label} must be a JSON object`);
      }
    } catch {
      errors.push(`${label} must be valid JSON`);
    }
  }
  return errors;
}

export function buildDraftPayload(form: DraftForm): Record<string, unknown> {
  const env = form.env.split(",").map((s) => s.trim()).filter(Boolean);
  const tags = form.tags.split(",").map((s) => s.trim()).filter(Boolean);
  return {
    namespace: form.namespace.trim(),
    name: form.name.trim(),
    language: form.language,
    ...(form.version.trim() ? { version: form.version.trim() } : {}),
    description: form.description.trim(),
    source: form.source,
    effect_class: EFFECT_CLASSES.includes(form.effectClass)
      ? form.effectClass : "pure",
    mutating: form.mutating,
    permissions: {
      network: form.network,
      workspace: WORKSPACE_PERMISSIONS.includes(form.workspace)
        ? form.workspace : "none",
      env,
    },
    input_schema: JSON.parse(form.inputSchema),
    output_schema: JSON.parse(form.outputSchema),
    ...(tags.length ? { tags } : {}),
  };
}

const DEFAULT_SCHEMA = JSON.stringify(
  { type: "object", properties: {} }, null, 2);

function HandlerPills({ handler }: { handler: HandlerSummary }) {
  return (
    <span className="rx-handler-pills">
      {handler.language ? (
        <span className="rx-handler-pill">{handler.language}</span>) : null}
      {handler.version ? (
        <span className="rx-handler-pill">v{handler.version}</span>) : null}
      {handler.effect_class ? (
        <span className="rx-handler-pill">{handler.effect_class}</span>) : null}
      <span className="rx-handler-pill">
        {handler.mutating ? "mutating" : "non-mutating"}
      </span>
    </span>
  );
}

function PendingDiffView({ repo, busy, onConfirm, onDiscard }: {
  repo: HandlerRepo;
  busy: boolean;
  onConfirm: (repo: HandlerRepo) => void;
  onDiscard: (repo: HandlerRepo) => void;
}) {
  const diff = repo.pending_diff ?? {};
  const summary = diffSummary(diff);
  return (
    <div className="rx-handler-diff" data-slot="handler-pending-diff"
      aria-label={`Pending review for ${repo.name ?? repo.id}`}>
      <p className="hint" role="status">
        <strong>Pending review</strong> — {repo.name ?? repo.id} @{" "}
        {shortCommit(repo.pending_commit)}: {summary.text}.{" "}
        {isLocalRepo(repo)
          ? "The local registry activates via Merge / sync from "
            + "remote below, not confirm."
          : "Nothing is registered until you confirm."}
      </p>
      {(diff.added ?? []).map((h) => (
        <p key={`add-${h.handler_key}`} className="hint"
          data-slot="handler-diff-added">
          <span className="rx-diff-added">+ added</span>{" "}
          <code>{h.handler_key}</code> <HandlerPills handler={h} />{" "}
          permissions: {permissionsSummary(h.permissions)}
          {h.description ? ` — ${h.description}` : ""}
        </p>
      ))}
      {(diff.changed ?? []).map((c) => (
        <div key={`chg-${c.handler_key}`} data-slot="handler-diff-changed">
          <p className="hint">
            <span className="rx-handler-changed">~ changed</span>{" "}
            <code>{c.handler_key}</code>
          </p>
          {c.before ? (
            <p className="hint rx-handler-diff-side">
              before: {handlerMetaLine(c.before)}
            </p>) : null}
          {c.after ? (
            <p className="hint rx-handler-diff-side">
              after: {handlerMetaLine(c.after)}
            </p>) : null}
        </div>
      ))}
      {(diff.removed ?? []).map((h) => (
        <p key={`rm-${h.handler_key}`} className="hint"
          data-slot="handler-diff-removed">
          <span className="rx-diff-removed">− removed</span>{" "}
          <code>{h.handler_key}</code> <HandlerPills handler={h} />
        </p>
      ))}
      <div className="rx-handler-actions">
        {isLocalRepo(repo) ? null : (
          <button type="button" className="btn btn-primary" disabled={busy}
            onClick={() => onConfirm(repo)}>
            Confirm registration
          </button>
        )}
        <button type="button" className="btn btn-ghost" disabled={busy}
          onClick={() => onDiscard(repo)}>
          Discard
        </button>
      </div>
    </div>
  );
}

function HandlerSpecView({ handler }: { handler: HandlerSummary }) {
  const rows: [string, React.ReactNode][] = [
    ["Handler key", <code>{handler.handler_key}</code>],
    ["Version", handler.version ?? "—"],
    ["Language", handler.language ?? "—"],
    ["Effect class", handler.effect_class ?? "—"],
    ["Mutating", handler.mutating ? "yes" : "no"],
    ["Permissions", permissionsSummary(handler.permissions)],
    ["Repository", handler.repo_name
      ?? (handler.repo_id ? handler.repo_id : "builtin (read-only)")],
    ["Commit", shortCommit(handler.commit_sha)],
    ["Source hash", handler.source_hash
      ? `${String(handler.source_hash).slice(0, 12)}…` : "—"],
    ["Path", handler.path ?? "—"],
    ...(handler.tags?.length
      ? [["Tags", handler.tags.join(", ")] as [string, React.ReactNode]]
      : []),
  ];
  return (
    <div className="rx-handler-spec" data-slot="handler-spec"
      aria-label={`Handler spec ${handler.handler_key}`}>
      <p className="rx-handler-spec-title">
        <code>{handler.handler_key}</code> <HandlerPills handler={handler} />
        {isLocalHandler(handler) ? (
          <span className="rx-handler-pill rx-handler-registered">
            Local</span>) : null}
      </p>
      {handler.description ? (
        <p className="hint">{handler.description}</p>) : null}
      <dl className="rx-handler-spec-grid">
        {rows.map(([label, value]) => (
          <React.Fragment key={label}>
            <dt>{label}</dt><dd>{value}</dd>
          </React.Fragment>
        ))}
      </dl>
      <p className="hint"><strong>Input schema</strong></p>
      <pre className="rx-handler-pre">{formatJson(handler.input_schema)}</pre>
      <p className="hint"><strong>Output schema</strong></p>
      <pre className="rx-handler-pre">{formatJson(handler.output_schema)}</pre>
      {handler.readme ? (<>
        <p className="hint"><strong>README</strong></p>
        <pre className="rx-handler-pre">{handler.readme}</pre>
      </>) : null}
      {handler.source ? (<>
        <p className="hint"><strong>Source</strong></p>
        <pre className="rx-handler-pre">{handler.source}</pre>
      </>) : null}
    </div>
  );
}

const CHOICE_LABELS: Record<MergeChoice, string> = {
  local: "Keep local",
  remote: "Keep remote",
  both: "Keep both (remote lands as -remote)",
};

function MergeConflictsView({ repo, conflicts, resolutions, busy,
  onChoice, onApply, onAbort }: {
  repo: HandlerRepo;
  conflicts: MergeConflict[];
  resolutions: Record<string, MergeChoice>;
  busy: boolean;
  onChoice: (path: string, choice: MergeChoice) => void;
  onApply: () => void;
  onAbort: () => void;
}) {
  const missing = missingResolutions(conflicts, resolutions);
  return (
    <div className="rx-handler-diff" data-slot="handler-merge-conflicts"
      aria-label={`Merge conflicts for ${repo.name ?? repo.id}`}>
      <p className="hint" role="status">
        <strong>Merge conflict</strong> — {conflicts.length} path(s)
        changed on both sides. Nothing was overwritten; choose how to
        resolve each path, then apply (or abort the merge).
      </p>
      {conflicts.map((conflict) => (
        <fieldset key={conflict.path} className="rx-handler-conflict"
          data-slot="handler-merge-conflict">
          <legend>
            <code>{conflict.handler_key ?? conflict.path}</code>{" "}
            <span className="rx-handler-pill">
              {conflictKind(conflict)}</span>
          </legend>
          <p className="hint">
            Path: <code>{conflict.path}</code><br />
            Local: {conflictSideLabel(conflict.local)}<br />
            Remote: {conflictSideLabel(conflict.remote)}
          </p>
          <div className="rx-handler-checks">
            {resolutionChoices(conflict).map((choice) => (
              <label key={choice} className="hint">
                <input type="radio"
                  name={`merge-${repo.id}-${conflict.path}`}
                  aria-label={`${CHOICE_LABELS[choice]} for ${conflict.path}`}
                  checked={resolutions[conflict.path] === choice}
                  onChange={() => onChoice(conflict.path, choice)} />
                {" "}{CHOICE_LABELS[choice]}
              </label>
            ))}
          </div>
        </fieldset>
      ))}
      {missing.length ? (
        <p className="hint">
          Still to choose: {missing.join(", ")}
        </p>) : null}
      <div className="rx-handler-actions">
        <button type="button" className="btn btn-primary"
          aria-label={`Apply merge resolutions for ${repo.name ?? repo.id}`}
          disabled={busy || missing.length > 0}
          onClick={onApply}>
          Apply resolutions
        </button>
        <button type="button" className="btn btn-ghost"
          aria-label={`Abort merge for ${repo.name ?? repo.id}`}
          disabled={busy}
          onClick={onAbort}>
          Abort merge
        </button>
      </div>
    </div>
  );
}

export function HandlerRegistryPanel({ rest }: { rest: RestFn }) {
  const [tab, setTab] = useState<"browse" | "repos" | "draft">("browse");
  const [repos, setRepos] = useState<HandlerRepo[]>([]);
  const [allHandlers, setAllHandlers] = useState<HandlerSummary[]>([]);
  const [repoHandlers, setRepoHandlers] =
    useState<HandlerSummary[] | null>(null);
  const [search, setSearch] = useState("");
  const [namespace, setNamespace] = useState("");
  const [repoFilter, setRepoFilter] = useState("");
  const [selected, setSelected] = useState<HandlerSummary | null>(null);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [confirmDelete, setConfirmDelete] = useState("");
  const [confirmPush, setConfirmPush] = useState("");
  const [remoteUrls, setRemoteUrls] = useState<Record<string, string>>({});
  const [commitMessages, setCommitMessages] =
    useState<Record<string, string>>({});
  const [mergeConflicts, setMergeConflicts] =
    useState<Record<string, MergeConflict[]>>({});
  const [mergeResolutions, setMergeResolutions] =
    useState<Record<string, Record<string, MergeChoice>>>({});
  // Add-repo form.
  const [source, setSource] = useState("");
  const [branch, setBranch] = useState("");
  const [repoName, setRepoName] = useState("");
  // Draft form.
  const [draft, setDraft] = useState<DraftForm>({
    repoId: "", namespace: "", name: "", language: "python",
    version: "", description: "", effectClass: "pure",
    mutating: false, network: false, workspace: "none", env: "",
    source: draftStub("python"), inputSchema: DEFAULT_SCHEMA,
    outputSchema: DEFAULT_SCHEMA, tags: "",
  });
  const [draftResult, setDraftResult] =
    useState<HandlerDraftResult | null>(null);
  const sourceTouched = useRef(false);
  const draftRepoTouched = useRef(false);

  const refresh = useCallback(async () => {
    const [reposRes, handlersRes] = await Promise.all([
      rest("/handler-repos").catch(() => null),
      rest("/workflow-handlers").catch(() => null),
    ]);
    if (reposRes?.ok) {
      const body = await reposRes.json().catch(() => null);
      setRepos(body?.items ?? []);
    } else if (reposRes) {
      setError(formatHandlerError(
        await reposRes.json().catch(() => null),
        `Handler repositories failed (${reposRes.status})`));
    }
    if (handlersRes?.ok) {
      const body = await handlersRes.json().catch(() => null);
      setAllHandlers(body?.items ?? []);
    } else if (handlersRes) {
      setError(formatHandlerError(
        await handlersRes.json().catch(() => null),
        `Handler list failed (${handlersRes.status})`));
    }
  }, [rest]);

  useEffect(() => { void refresh(); }, [refresh]);

  // Per-repo browsing goes through the repo handlers endpoint with
  // server-side search/namespace; the all-repos view filters the
  // /workflow-handlers list client-side.
  useEffect(() => {
    if (!repoFilter) { setRepoHandlers(null); return; }
    let live = true;
    const params = new URLSearchParams();
    if (search.trim()) params.set("search", search.trim());
    if (namespace) params.set("namespace", namespace);
    const query = params.toString();
    void (async () => {
      try {
        const res = await rest(
          `/handler-repos/${encodeURIComponent(repoFilter)}/handlers`
          + (query ? `?${query}` : ""));
        if (!live) return;
        if (!res.ok) {
          setError(formatHandlerError(await res.json().catch(() => null),
            `Repo handlers failed (${res.status})`));
          return;
        }
        const body = await res.json().catch(() => null);
        if (live) setRepoHandlers(body?.items ?? []);
      } catch (e: any) {
        if (live) setError(`Repo handlers failed: ${e?.message ?? e}`);
      }
    })();
    return () => { live = false; };
  }, [rest, repoFilter, search, namespace]);

  const builtins = useMemo(
    () => filterHandlers(builtinHandlers(allHandlers), search, namespace),
    [allHandlers, search, namespace]);
  const scripts = useMemo(() => repoFilter
    ? (repoHandlers ?? [])
    : filterHandlers(scriptHandlers(allHandlers), search, namespace),
  [repoFilter, repoHandlers, allHandlers, search, namespace]);
  const namespaces = useMemo(
    () => handlerNamespaces(allHandlers), [allHandlers]);
  const pendingRepos = repos.filter(
    (r) => r.pending_commit || r.pending_diff
      || r.status === "pending_review");
  const sortedRepos = useMemo(() => sortReposLocalFirst(repos), [repos]);

  // Draft export defaults to the local registry (where the example
  // handlers live) until the user picks another repository.
  useEffect(() => {
    if (draftRepoTouched.current || draft.repoId) return;
    const local = localRepo(repos);
    if (local) setDraft((d) => ({ ...d, repoId: local.id }));
  }, [repos, draft.repoId]);

  const act = useCallback(async (
    key: string, path: string, init: RequestInit,
    onOk: (body: any) => void, fallback: string,
    // Return true when the non-OK body was handled (e.g. a 409
    // merge-conflict payload rendered as resolution radios).
    onNonOk?: (body: any, status: number) => boolean,
  ) => {
    setBusy(key);
    setError("");
    try {
      const res = await rest(path, init);
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        if (onNonOk?.(body, res.status)) {
          await refresh();
          return;
        }
        setError(formatHandlerError(body, `${fallback} (${res.status})`));
        return;
      }
      onOk(body);
      await refresh();
    } catch (e: any) {
      setError(`${fallback}: ${e?.message ?? e}`);
    } finally {
      setBusy("");
    }
  }, [rest, refresh]);

  const addRepo = () => {
    if (!source.trim()) { setError("Repository source is required"); return; }
    setNotice("");
    void act("add-repo", "/handler-repos", {
      method: "POST",
      body: JSON.stringify({
        source: source.trim(),
        ...(branch.trim() ? { branch: branch.trim() } : {}),
        ...(repoName.trim() ? { name: repoName.trim() } : {}),
      }),
    }, (body) => {
      const repo = unwrapItem<HandlerRepo>(body);
      setNotice(repo?.pending_commit || repo?.status === "pending_review"
        ? `Fetched ${repo.name ?? "repository"} @ `
          + `${shortCommit(repo.pending_commit)} — review the diff `
          + "below, then confirm registration."
        : "Repository added.");
      setSource("");
      setBranch("");
      setRepoName("");
    }, "Add repository failed");
  };

  const confirmRepo = (repo: HandlerRepo) => void act(
    `confirm-${repo.id}`,
    `/handler-repos/${encodeURIComponent(repo.id)}/confirm`,
    {
      method: "POST",
      body: JSON.stringify(repo.pending_commit
        ? { commit_sha: repo.pending_commit } : {}),
    },
    () => setNotice(
      `Registered ${repo.name ?? repo.id} @ `
      + `${shortCommit(repo.pending_commit)} — handlers are now `
      + "available in the browser."),
    "Confirm registration failed");

  const discardRepo = (repo: HandlerRepo) => void act(
    `discard-${repo.id}`,
    `/handler-repos/${encodeURIComponent(repo.id)}/discard-pending`,
    { method: "POST", body: "{}" },
    () => setNotice(`Discarded pending changes for ${repo.name ?? repo.id}.`),
    "Discard failed");

  const syncRepo = (repo: HandlerRepo) => void act(
    `sync-${repo.id}`,
    `/handler-repos/${encodeURIComponent(repo.id)}/sync`,
    { method: "POST", body: "{}" },
    (body) => {
      const updated = unwrapItem<HandlerRepo>(body);
      setNotice(updated?.pending_commit
        || updated?.status === "pending_review"
        ? `Sync found changes @ ${shortCommit(updated.pending_commit)} `
          + "— review the diff below before they register."
        : `Synced ${repo.name ?? repo.id} — no pending changes.`);
    },
    "Sync failed");

  const deleteRepo = (repo: HandlerRepo) => void act(
    `delete-${repo.id}`,
    `/handler-repos/${encodeURIComponent(repo.id)}`,
    { method: "DELETE" },
    () => {
      setConfirmDelete("");
      setNotice(`Removed repository ${repo.name ?? repo.id}.`);
      if (repoFilter === repo.id) setRepoFilter("");
    },
    "Delete failed");

  const setRemote = (repo: HandlerRepo) => {
    const url = (remoteUrls[repo.id] ?? repoRemoteUrl(repo)).trim();
    if (!url) { setError("Remote URL is required"); return; }
    setNotice("");
    void act(
      `remote-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/remote`,
      { method: "POST", body: JSON.stringify({ url }) },
      (body) => {
        const updated = unwrapItem<HandlerRepo>(body);
        if (updated?.last_error) {
          setError(`Remote set for ${repo.name ?? repo.id}, but `
            + `fetching it failed: ${updated.last_error}`);
          return;
        }
        setNotice(
          `Remote set for ${repo.name ?? repo.id} and fetched — `
          + "nothing was pushed or merged. Push or merge explicitly "
          + "when ready.");
      },
      "Set remote failed");
  };

  const clearMergeState = (repoId: string) => {
    setMergeConflicts((prev) => {
      const next = { ...prev };
      delete next[repoId];
      return next;
    });
    setMergeResolutions((prev) => {
      const next = { ...prev };
      delete next[repoId];
      return next;
    });
  };

  // Shared 409 handling: render the conflict payload as per-path
  // resolution radios instead of a bare error.
  const handleMergeConflict = (repo: HandlerRepo) =>
    (body: any): boolean => {
      const conflicts = parseMergeConflicts(body);
      if (!conflicts) return false;
      setMergeConflicts((prev) => ({ ...prev, [repo.id]: conflicts }));
      setError(formatHandlerError(body,
        `Merge conflict in ${repo.name ?? repo.id} — choose how to `
        + "resolve each path below; nothing was overwritten."));
      return true;
    };

  const mergeNotice = (repo: HandlerRepo, body: any) => {
    if (body?.activated === false) {
      setError(body.error
        ?? `Merged ${repo.name ?? repo.id}, but handler validation `
          + "failed — previous handlers stay active.");
      return;
    }
    const diff = body?.diff ? ` (${diffSummary(body.diff).text})` : "";
    const kind = body?.kind ?? body?.status;
    setNotice(kind === "up_to_date"
      ? `${repo.name ?? repo.id} is already up to date with the remote.`
      : kind === "aborted"
        ? `Merge aborted for ${repo.name ?? repo.id} — local handlers `
          + "unchanged."
        : `Merged remote into ${repo.name ?? repo.id}`
          + `${body?.commit ? ` @ ${shortCommit(body.commit)}` : ""}`
          + `${diff} — handlers activated at the merged commit.`);
  };

  const pushRepo = (repo: HandlerRepo) => {
    setNotice("");
    void act(
      `push-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/push`,
      { method: "POST", body: JSON.stringify({ confirm: true }) },
      (body) => {
        setConfirmPush("");
        setNotice(`Pushed ${repo.name ?? repo.id}`
          + `${body?.branch ? ` (${body.branch})` : ""} to the remote.`);
      },
      "Push failed");
  };

  const mergeRepo = (repo: HandlerRepo) => {
    setNotice("");
    void act(
      `merge-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/merge`,
      { method: "POST", body: "{}" },
      (body) => {
        clearMergeState(repo.id);
        mergeNotice(repo, body);
      },
      "Merge from remote failed",
      handleMergeConflict(repo));
  };

  const commitRepo = (repo: HandlerRepo) => {
    const message = (commitMessages[repo.id] ?? "").trim();
    if (!message) { setError("Commit message is required"); return; }
    setNotice("");
    void act(
      `commit-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/commit`,
      { method: "POST", body: JSON.stringify({ message }) },
      (body) => {
        setCommitMessages((prev) => ({ ...prev, [repo.id]: "" }));
        if (body?.activated === false) {
          setError(`Committed ${shortCommit(body?.commit)}, but `
            + "handler validation failed — previous handlers stay "
            + "active. See the repository error below.");
          return;
        }
        const diff = body?.diff ? ` (${diffSummary(body.diff).text})` : "";
        setNotice(`Committed local changes in ${repo.name ?? repo.id}`
          + `${body?.commit ? ` @ ${shortCommit(body.commit)}` : ""}`
          + `${diff}.`);
      },
      "Commit local changes failed");
  };

  const resolveMerge = (repo: HandlerRepo) => {
    const conflicts = mergeConflicts[repo.id] ?? [];
    const resolutions = mergeResolutions[repo.id] ?? {};
    const missing = missingResolutions(conflicts, resolutions);
    if (missing.length) {
      setError(`Choose a resolution for: ${missing.join(", ")}`);
      return;
    }
    setNotice("");
    void act(
      `resolve-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/merge/resolve`,
      {
        method: "POST",
        body: JSON.stringify(
          buildResolutionsPayload(conflicts, resolutions)),
      },
      (body) => {
        clearMergeState(repo.id);
        mergeNotice(repo, body);
      },
      "Apply merge resolutions failed",
      handleMergeConflict(repo));
  };

  const abortMerge = (repo: HandlerRepo) => {
    setNotice("");
    void act(
      `abort-${repo.id}`,
      `/handler-repos/${encodeURIComponent(repo.id)}/merge/abort`,
      { method: "POST", body: "{}" },
      (body) => {
        clearMergeState(repo.id);
        mergeNotice(repo, body);
      },
      "Abort merge failed");
  };

  const selectHandler = async (handler: HandlerSummary) => {
    setSelected(handler);
    if (!handler.repo_id) return; // builtin: summary is the spec
    try {
      const res = await rest(
        `/handler-repos/${encodeURIComponent(handler.repo_id)}`
        + `/handlers/${encodeURIComponent(handler.handler_key)}`);
      if (!res.ok) {
        setError(formatHandlerError(await res.json().catch(() => null),
          `Handler detail failed (${res.status})`));
        return;
      }
      const body = await res.json().catch(() => null);
      const detail = unwrapItem<HandlerSummary>(body) ?? body;
      if (detail?.handler_key) {
        setSelected({ ...handler, ...detail });
      }
    } catch (e: any) {
      setError(`Handler detail failed: ${e?.message ?? e}`);
    }
  };

  const exportDraft = () => {
    const errors = validateDraft(draft);
    if (errors.length) { setError(errors.join("; ")); return; }
    setDraftResult(null);
    void act("draft",
      `/handler-repos/${encodeURIComponent(draft.repoId)}/drafts`, {
        method: "POST",
        body: JSON.stringify(buildDraftPayload(draft)),
      },
      (body) => {
        setDraftResult(unwrapItem<HandlerDraftResult>(body) ?? body);
        setNotice("Draft exported to a local branch — not pushed.");
      },
      "Draft export failed");
  };

  const patchDraft = (patch: Partial<DraftForm>) =>
    setDraft((d) => ({ ...d, ...patch }));

  const handlerList = (items: HandlerSummary[], slot: string) => (
    <div data-slot={slot}>
      {groupHandlersByNamespace(items).map((group) => (
        <div key={group.namespace} className="rx-handler-group">
          <p className="rx-handler-group-title">{group.namespace}</p>
          {group.items.map((h) => (
            <button key={`${h.repo_id ?? "builtin"}:${h.handler_key}`}
              type="button"
              className={`rx-handler-row${
                selected?.handler_key === h.handler_key
                && selected?.repo_id === h.repo_id
                  ? " rx-handler-row-active" : ""}`}
              aria-label={`Handler ${h.handler_key}`}
              onClick={() => void selectHandler(h)}>
              <span className="rx-handler-row-main">
                <code>{h.handler_key}</code>
                {h.description ? (
                  <span className="rx-handler-row-desc">
                    {h.description}</span>) : null}
              </span>
              <HandlerPills handler={h} />
            </button>
          ))}
        </div>
      ))}
      {!items.length ? (
        <p className="hint">No handlers match.</p>) : null}
    </div>
  );

  return (
    <div className="rx-dialog-content rx-handlers" aria-label="Handler registry">
      <div className="rx-seg" role="group" aria-label="Handler registry mode">
        {([["browse", "Browse handlers"], ["repos", "Repositories"],
          ["draft", "Draft handler"]] as const).map(([id, label]) => (
          <button key={id} type="button" aria-pressed={tab === id}
            className={tab === id ? "rx-seg-active" : undefined}
            onClick={() => setTab(id)}>{label}</button>
        ))}
      </div>

      {tab === "browse" ? (
        <div data-slot="handler-browser">
          <div className="rx-handler-filters">
            <label className="field">
              <span>Search handlers</span>
              <input value={search} aria-label="Search handlers"
                placeholder="key, description, tag…"
                onChange={(e) => setSearch(e.target.value)} />
            </label>
            <label className="field">
              <span>Namespace</span>
              <select value={namespace} aria-label="Handler namespace"
                onChange={(e) => setNamespace(e.target.value)}>
                <option value="">All namespaces</option>
                {namespaces.map((ns) => (
                  <option key={ns} value={ns}>{ns}</option>))}
              </select>
            </label>
            <label className="field">
              <span>Repository</span>
              <select value={repoFilter} aria-label="Handler repository"
                onChange={(e) => setRepoFilter(e.target.value)}>
                <option value="">All repositories</option>
                {sortedRepos.map((r) => (
                  <option key={r.id} value={r.id}>
                    {repoOptionLabel(r)}</option>))}
              </select>
            </label>
          </div>
          <div className="rx-handler-browse">
            <div className="rx-handler-lists">
              <p className="rx-handler-section">Registered handlers</p>
              {handlerList(scripts, "handler-script-list")}
              {!repoFilter ? (<>
                <p className="rx-handler-section">
                  Builtin handlers (read-only)</p>
                {handlerList(builtins, "handler-builtin-list")}
              </>) : null}
            </div>
            {selected ? <HandlerSpecView handler={selected} /> : (
              <p className="hint">
                Select a handler to see its spec — schemas, permissions,
                README and source.
              </p>
            )}
          </div>
        </div>
      ) : null}

      {tab === "repos" ? (
        <div data-slot="handler-repos">
          <div className="rx-handler-form">
            <label className="field">
              <span>Repository source (git URL or local path)</span>
              <input value={source} aria-label="Handler repository source"
                placeholder="https://github.com/org/handlers.git or /path/to/repo"
                onChange={(e) => setSource(e.target.value)} />
            </label>
            <label className="field">
              <span>Branch (optional)</span>
              <input value={branch} aria-label="Handler repository branch"
                placeholder="main"
                onChange={(e) => setBranch(e.target.value)} />
            </label>
            <label className="field">
              <span>Name (optional)</span>
              <input value={repoName} aria-label="Handler repository name"
                placeholder="My handlers"
                onChange={(e) => setRepoName(e.target.value)} />
            </label>
          </div>
          <div className="rx-handler-actions">
            <button type="button" className="btn btn-primary"
              disabled={busy === "add-repo" || !source.trim()}
              onClick={addRepo}>
              Add repository
            </button>
            <button type="button" className="btn btn-ghost"
              onClick={() => void refresh()}>
              Refresh
            </button>
          </div>
          {pendingRepos.map((repo) => (
            <PendingDiffView key={`pending-${repo.id}`} repo={repo}
              busy={busy === `confirm-${repo.id}`
                || busy === `discard-${repo.id}`}
              onConfirm={confirmRepo} onDiscard={discardRepo} />
          ))}
          <div data-slot="handler-repo-list">
            {sortedRepos.map((repo) => (
              <div key={repo.id} className="rx-handler-repo"
                data-slot="handler-repo">
                <p className="rx-handler-repo-head">
                  <strong>{repo.name ?? repo.id}</strong>{" "}
                  {isLocalRepo(repo) ? (
                    <span className="rx-handler-pill rx-handler-registered"
                      data-slot="handler-repo-local-badge">Local</span>
                  ) : null}
                  <span className="rx-handler-pill">
                    {repo.status ?? "unknown"}</span>{" "}
                  <span className="rx-handler-pill">
                    @ {shortCommit(repo.current_commit)}</span>
                  {typeof repo.handler_count === "number" ? (
                    <span className="rx-handler-pill">
                      {repo.handler_count} handler(s)</span>) : null}
                </p>
                {repoDisplayPath(repo) ? (
                  <p className="hint" data-slot="handler-repo-path">
                    Local path: <code>{repoDisplayPath(repo)}</code>
                  </p>) : null}
                <p className="hint">
                  {repo.source ?? "—"}
                  {repo.branch ? ` · branch ${repo.branch}` : ""}
                  {repo.last_sync_at
                    ? ` · synced ${repo.last_sync_at}` : ""}
                  {repo.pending_commit
                    ? ` · pending ${shortCommit(repo.pending_commit)}`
                    : ""}
                </p>
                {repo.last_error ? (
                  <p className="rx-error" role="alert">{repo.last_error}</p>
                ) : null}
                <div className="rx-handler-actions">
                  {isLocalRepo(repo) ? null : (
                    <button type="button" className="btn btn-ghost"
                      aria-label={`Sync ${repo.name ?? repo.id}`}
                      disabled={busy === `sync-${repo.id}`}
                      onClick={() => syncRepo(repo)}>
                      Sync
                    </button>
                  )}
                  {isLocalRepo(repo) ? null
                    : confirmDelete === repo.id ? (<>
                    <button type="button" className="btn btn-primary"
                      aria-label={`Confirm delete ${repo.name ?? repo.id}`}
                      disabled={busy === `delete-${repo.id}`}
                      onClick={() => deleteRepo(repo)}>
                      Confirm delete
                    </button>
                    <button type="button" className="btn btn-ghost"
                      onClick={() => setConfirmDelete("")}>
                      Keep
                    </button>
                  </>) : (
                    <button type="button" className="btn btn-ghost"
                      aria-label={`Delete ${repo.name ?? repo.id}`}
                      onClick={() => setConfirmDelete(repo.id)}>
                      Delete
                    </button>
                  )}
                </div>
                {isLocalRepo(repo) ? (
                  <div data-slot="handler-repo-local-actions">
                    <p className="hint" data-slot="handler-repo-git-status"
                      role="status">
                      Git status: {repoGitStatusLine(repo)}
                      {repoRemoteUrl(repo)
                        ? ` · remote ${repoRemoteUrl(repo)}`
                        : " · no remote configured"}
                    </p>
                    <div data-slot="handler-repo-remote">
                      <label className="field">
                        <span>Remote URL (optional)</span>
                        <input
                          value={remoteUrls[repo.id] ?? repoRemoteUrl(repo)}
                          aria-label={`Remote URL for ${repo.name ?? repo.id}`}
                          placeholder="https://github.com/you/handlers.git"
                          onChange={(e) => setRemoteUrls((prev) => ({
                            ...prev, [repo.id]: e.target.value,
                          }))} />
                      </label>
                      <div className="rx-handler-actions">
                        <button type="button" className="btn btn-ghost"
                          aria-label={`Set remote for ${repo.name ?? repo.id}`}
                          disabled={busy === `remote-${repo.id}`
                            || !(remoteUrls[repo.id]
                              ?? repoRemoteUrl(repo)).trim()}
                          onClick={() => setRemote(repo)}>
                          Set remote
                        </button>
                      </div>
                      <p className="hint">
                        Setting a remote only adds origin and fetches —
                        it never pushes and never merges. Push and
                        merge are always explicit, and push is never
                        forced.
                      </p>
                    </div>
                    {repo.dirty && !repo.conflict ? (
                      <div data-slot="handler-repo-commit">
                        <label className="field">
                          <span>Commit message</span>
                          <input
                            value={commitMessages[repo.id] ?? ""}
                            aria-label={
                              `Commit message for ${repo.name ?? repo.id}`}
                            placeholder="Update handlers"
                            onChange={(e) => setCommitMessages((prev) => ({
                              ...prev, [repo.id]: e.target.value,
                            }))} />
                        </label>
                        <div className="rx-handler-actions">
                          <button type="button" className="btn btn-ghost"
                            aria-label={
                              `Commit local changes in ${repo.name ?? repo.id}`}
                            disabled={busy === `commit-${repo.id}`
                              || !(commitMessages[repo.id] ?? "").trim()}
                            onClick={() => commitRepo(repo)}>
                            Commit local changes
                          </button>
                        </div>
                      </div>
                    ) : null}
                    <div className="rx-handler-actions"
                      data-slot="handler-repo-sync-actions">
                      {confirmPush === repo.id ? (<>
                        <button type="button" className="btn btn-primary"
                          aria-label={
                            `Confirm push ${repo.name ?? repo.id}`}
                          disabled={busy === `push-${repo.id}`
                            || pushDisabledReason(repo) !== null}
                          onClick={() => pushRepo(repo)}>
                          Confirm push
                        </button>
                        <button type="button" className="btn btn-ghost"
                          onClick={() => setConfirmPush("")}>
                          Cancel
                        </button>
                      </>) : (
                        <button type="button" className="btn btn-ghost"
                          aria-label={`Push ${repo.name ?? repo.id}`}
                          title={pushDisabledReason(repo) ?? undefined}
                          disabled={busy === `push-${repo.id}`
                            || pushDisabledReason(repo) !== null}
                          onClick={() => setConfirmPush(repo.id)}>
                          Push
                        </button>
                      )}
                      <button type="button" className="btn btn-ghost"
                        aria-label={
                          `Merge from remote for ${repo.name ?? repo.id}`}
                        title={mergeDisabledReason(repo) ?? undefined}
                        disabled={busy === `merge-${repo.id}`
                          || mergeDisabledReason(repo) !== null}
                        onClick={() => mergeRepo(repo)}>
                        Merge / sync from remote
                      </button>
                    </div>
                    {confirmPush === repo.id ? (
                      <p className="hint" role="status">
                        Push {repo.name ?? repo.id}
                        {repo.branch ? ` (${repo.branch})` : ""} to{" "}
                        {repoRemoteUrl(repo)}? This is never automatic
                        and never forced.
                      </p>) : null}
                    {pushDisabledReason(repo) ? (
                      <p className="hint"
                        data-slot="handler-repo-push-hint">
                        Push unavailable: {pushDisabledReason(repo)}.
                      </p>) : null}
                    {mergeDisabledReason(repo)
                      && mergeDisabledReason(repo)
                        !== pushDisabledReason(repo) ? (
                      <p className="hint"
                        data-slot="handler-repo-merge-hint">
                        Merge unavailable: {mergeDisabledReason(repo)}.
                      </p>) : null}
                    {(mergeConflicts[repo.id] ?? []).length ? (
                      <MergeConflictsView repo={repo}
                        conflicts={mergeConflicts[repo.id]}
                        resolutions={mergeResolutions[repo.id] ?? {}}
                        busy={busy === `resolve-${repo.id}`
                          || busy === `abort-${repo.id}`}
                        onChoice={(path, choice) =>
                          setMergeResolutions((prev) => ({
                            ...prev,
                            [repo.id]: {
                              ...(prev[repo.id] ?? {}),
                              [path]: choice,
                            },
                          }))}
                        onApply={() => resolveMerge(repo)}
                        onAbort={() => abortMerge(repo)} />
                    ) : repo.conflict ? (
                      <div className="rx-handler-diff"
                        data-slot="handler-merge-in-progress">
                        <p className="hint" role="status">
                          <strong>Merge in progress</strong> — run
                          Merge / sync from remote to load the
                          conflicts to resolve, or abort the merge.
                        </p>
                        <div className="rx-handler-actions">
                          <button type="button" className="btn btn-ghost"
                            aria-label={
                              `Abort merge for ${repo.name ?? repo.id}`}
                            disabled={busy === `abort-${repo.id}`}
                            onClick={() => abortMerge(repo)}>
                            Abort merge
                          </button>
                        </div>
                      </div>
                    ) : null}
                  </div>
                ) : null}
              </div>
            ))}
            {!repos.length ? (
              <p className="hint">
                No handler repositories yet — add one above; its handlers
                register only after you review and confirm the diff.
              </p>) : null}
          </div>
        </div>
      ) : null}

      {tab === "draft" ? (
        <div data-slot="handler-draft">
          <p className="hint">
            Export a draft handler into a repository branch for review.
            The branch is created locally by the server and is{" "}
            <strong>not pushed</strong>.
          </p>
          <div className="rx-handler-form">
            <label className="field">
              <span>Repository</span>
              <select value={draft.repoId} aria-label="Draft repository"
                onChange={(e) => {
                  draftRepoTouched.current = true;
                  patchDraft({ repoId: e.target.value });
                }}>
                <option value="">Choose a repository…</option>
                {sortedRepos.map((r) => (
                  <option key={r.id} value={r.id}>
                    {repoOptionLabel(r)}</option>))}
              </select>
            </label>
            <label className="field">
              <span>Namespace</span>
              <input value={draft.namespace} aria-label="Draft namespace"
                placeholder="finance.news"
                onChange={(e) => patchDraft({ namespace: e.target.value })} />
            </label>
            <label className="field">
              <span>Name</span>
              <input value={draft.name} aria-label="Draft name"
                placeholder="summarize"
                onChange={(e) => patchDraft({ name: e.target.value })} />
            </label>
            <label className="field">
              <span>Language</span>
              <select value={draft.language} aria-label="Draft language"
                onChange={(e) => {
                  const language = e.target.value as HandlerLanguage;
                  patchDraft({
                    language,
                    ...(sourceTouched.current ? {} : {
                      source: draftStub(
                        language, draft.namespace, draft.name),
                    }),
                  });
                }}>
                <option value="python">python</option>
                <option value="typescript">typescript</option>
                <option value="bash">bash</option>
              </select>
            </label>
            <label className="field">
              <span>Version (optional)</span>
              <input value={draft.version} aria-label="Draft version"
                placeholder="0.1.0"
                onChange={(e) => patchDraft({ version: e.target.value })} />
            </label>
            <label className="field">
              <span>Effect class</span>
              <select value={draft.effectClass}
                aria-label="Draft effect class"
                onChange={(e) => patchDraft({
                  effectClass: e.target.value as EffectClass,
                })}>
                <option value="pure">pure</option>
                <option value="local_idempotent">
                  local_idempotent</option>
                <option value="external_non_idempotent">
                  external_non_idempotent</option>
              </select>
            </label>
            <label className="field">
              <span>Workspace permission</span>
              <select value={draft.workspace}
                aria-label="Draft workspace permission"
                onChange={(e) => patchDraft({
                  workspace: e.target.value as WorkspacePermission,
                })}>
                <option value="none">none</option>
                <option value="read">read</option>
                <option value="write">write</option>
              </select>
            </label>
          </div>
          <label className="field">
            <span>Description</span>
            <input value={draft.description}
              aria-label="Draft description"
              onChange={(e) =>
                patchDraft({ description: e.target.value })} />
          </label>
          <div className="rx-handler-checks">
            <label className="hint">
              <input type="checkbox" aria-label="Draft mutating"
                checked={draft.mutating}
                onChange={(e) =>
                  patchDraft({ mutating: e.target.checked })} />
              {" "}Mutating
            </label>
            <label className="hint">
              <input type="checkbox" aria-label="Draft network permission"
                checked={draft.network}
                onChange={(e) =>
                  patchDraft({ network: e.target.checked })} />
              {" "}Network permission
            </label>
          </div>
          <div className="rx-handler-form">
            <label className="field">
              <span>Env vars (comma-separated, optional)</span>
              <input value={draft.env} aria-label="Draft env vars"
                placeholder="API_KEY"
                onChange={(e) => patchDraft({ env: e.target.value })} />
            </label>
            <label className="field">
              <span>Tags (comma-separated, optional)</span>
              <input value={draft.tags} aria-label="Draft tags"
                onChange={(e) => patchDraft({ tags: e.target.value })} />
            </label>
          </div>
          <label className="field">
            <span>Source (stdin envelope {"{input, …}"} → stdout JSON)</span>
            <textarea value={draft.source} aria-label="Draft source"
              rows={10} className="rx-handler-code"
              onChange={(e) => {
                sourceTouched.current = true;
                patchDraft({ source: e.target.value });
              }} />
          </label>
          <div className="rx-handler-form">
            <label className="field">
              <span>Input schema (JSON)</span>
              <textarea value={draft.inputSchema}
                aria-label="Draft input schema" rows={6}
                className="rx-handler-code"
                onChange={(e) =>
                  patchDraft({ inputSchema: e.target.value })} />
            </label>
            <label className="field">
              <span>Output schema (JSON)</span>
              <textarea value={draft.outputSchema}
                aria-label="Draft output schema" rows={6}
                className="rx-handler-code"
                onChange={(e) =>
                  patchDraft({ outputSchema: e.target.value })} />
            </label>
          </div>
          <div className="rx-handler-actions">
            <button type="button" className="btn btn-primary"
              disabled={busy === "draft"} onClick={exportDraft}>
              Export draft
            </button>
          </div>
          {draftResult ? (
            <div className="rx-handler-diff" data-slot="handler-draft-result"
              role="status">
              <p className="hint">
                Draft exported — branch{" "}
                <code>{draftResult.branch ?? "—"}</code>, path{" "}
                <code>{draftResult.path ?? "—"}</code>.{" "}
                <strong>Not pushed</strong> — review and push it yourself.
              </p>
              {draftResult.files?.length ? (
                <p className="hint">
                  Files: {draftResult.files.join(", ")}</p>) : null}
              {draftResult.git_status ? (
                <pre className="rx-handler-pre">
                  {draftResult.git_status}</pre>) : null}
            </div>
          ) : null}
        </div>
      ) : null}

      {notice ? <p className="hint" role="status">{notice}</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}
