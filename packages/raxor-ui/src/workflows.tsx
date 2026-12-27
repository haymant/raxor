import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Background, Controls, MarkerType, Position, ReactFlow,
  type Edge, type Node,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { type RestFn } from "./elements.js";
import { CodeEditor } from "./codeEditor.js";
import {
  DslEditor, type DslCheckResult, type DslDiagnostic, type DslSpan,
} from "./workflowDsl.js";
import {
  WorkflowAnalysisPanel, type AnalysisReport,
} from "./analysis.js";
import { TokenLakePanel } from "./tokenLake.js";
import {
  Archive, ArchiveRestore, Bot, CirclePlus, CodeXml, FlaskConical,
  Import, Palette, PanelRight, PanelRightClose, Pencil, Play, Rocket,
  SlidersHorizontal, SquarePlus, Trash2, ShieldCheck, Variable,
  WandSparkles, Wrench, X,
} from "lucide-react";
import {
  buildDraftPayload, handlerPinLabel, isScriptHandlerKey,
  type DraftForm, type EffectClass, type HandlerLanguage,
  type HandlerSummary, type WorkspacePermission,
} from "./handlers.js";

/**
 * Executable workflows (WORKFLOW-ADR Slice 1 + Pilot agent tasks). This is
 * the launch surface: list published templates, import + publish a
 * template from JSON, fill the typed parameter form, start a run
 * (server-validated, idempotent), and watch the readonly xyflow
 * viewer. It is deliberately distinct from the projection panel in
 * workflow.tsx: this graph is the pinned executable template with
 * authoritative scheduler state, not an inferred history projection.
 * The UI never fires transitions; it sends commands and renders the
 * server's accepted state (poll + SSE event cursor).
 */

export interface WorkflowParamSpec {
  name: string;
  type: "string" | "number" | "integer" | "boolean" | "object" | "array" | "secret_ref";
  required?: boolean;
  default?: unknown;
  description?: string;
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  description?: string | null;
  /** `"system"` for seeded templates (readable/launchable by every
   *  owner, mutable by none); anything else is the caller's own. */
  owner_id?: string | null;
  /** Set when archived: hidden from the dropdown and `/r`, runs and
   *  revisions kept, unarchivable via PATCH `{archived: false}`. */
  archived_at?: string | null;
  latest_published_revision?: {
    id: string;
    revision: number;
    content_hash: string;
    definition_json?: any;
    contracts_json?: any[];
    contracts_hash?: string | null;
    dsl_source?: string | null;
  } | null;
  revisions?: any[];
}

/** Seeded system template: publish creates the caller's own copy
 *  (same name is fine — `/r` resolution prefers the owner's). */
export function isSystemTemplate(
  t: Pick<WorkflowTemplate, "owner_id"> | null | undefined,
): boolean {
  return t?.owner_id === "system";
}

export function isArchivedTemplate(
  t: Pick<WorkflowTemplate, "archived_at"> | null | undefined,
): boolean {
  return !!t?.archived_at;
}

/** Templates shown in the dropdown: archived ones are hidden. */
export function visibleTemplates<T extends WorkflowTemplate>(
  items: T[],
): T[] {
  return items.filter((t) => !isArchivedTemplate(t));
}

/** Where the editor draft came from. Publishing a draft that came
 *  from the caller's own template must add a revision to that
 *  template — creating a second same-name template breaks `/r`
 *  resolution as ambiguous. A draft from a system template
 *  publishes as the caller's own copy. No origin (import, sample,
 *  scratch) publishes as a new template unless the name already
 *  belongs to one of the caller's templates. */
export interface DraftOrigin {
  templateId: string;
  ownerId: string | null;
  name: string;
}

export function draftOriginOf(t: WorkflowTemplate): DraftOrigin {
  return { templateId: t.id, ownerId: t.owner_id ?? null, name: t.name };
}

export type PublishPlan =
  | { kind: "revision"; templateId: string; templateName: string;
      ownerId: string | null;
      /** Name changed in the publish dialog: PATCH-rename the
       *  template after the revision lands. */
      renameTo?: string }
  | { kind: "create"; copyOfSystemName?: string };

/** Decide publish target for a draft. Pure; `templates` is the
 *  full list (archived entries are ignored — an archived same-name
 *  template does not block a fresh one). */
export function publishPlan(
  origin: DraftOrigin | null,
  draftName: string,
  templates: WorkflowTemplate[],
): PublishPlan {
  const name = draftName.trim();
  if (origin && origin.ownerId !== "system") {
    return {
      kind: "revision",
      templateId: origin.templateId,
      templateName: origin.name,
      ownerId: origin.ownerId,
      ...(name && name !== origin.name ? { renameTo: name } : {}),
    };
  }
  // No owner origin: if the name already belongs to a visible
  // template of the caller's, publish as its next revision instead
  // of a same-name duplicate that `/r` would reject as ambiguous.
  // (System origin + an existing owner copy of the same name lands
  // here too: re-publishing the system draft revises the copy.)
  const existing = visibleTemplates(templates).find(
    (t) => !isSystemTemplate(t) && t.name === name);
  if (existing) {
    return {
      kind: "revision",
      templateId: existing.id,
      templateName: existing.name,
      ownerId: existing.owner_id ?? null,
    };
  }
  return {
    kind: "create",
    ...(origin ? { copyOfSystemName: origin.name } : {}),
  };
}

export const SAMPLE_TEMPLATE = {
  schema_version: "raxor.workflow-template.v1",
  params: [{ name: "name", type: "string", required: true }],
  places: [
    { key: "start", is_start: true },
    { key: "checked" },
    { key: "done", is_end: true },
  ],
  transitions: [
    {
      key: "validate",
      handler_key: "builtin.validate",
      args: { required_pointers: ["/params/name"] },
    },
    {
      key: "map",
      handler_key: "builtin.map",
      output_mappings: [
        { to: "/greeting", from: "/params/name" },
        { to: "/kind", literal: "demo" },
      ],
    },
  ],
  arcs: [
    { from: "start", to: "validate" },
    { from: "validate", to: "checked" },
    { from: "checked", to: "map" },
    { from: "map", to: "done" },
  ],
};

/** Parse the JSON-import textarea; server re-validates everything. */
export function parseTemplateImport(text: string):
  | { ok: true; value: any }
  | { ok: false; error: string } {
  try {
    const value = JSON.parse(text);
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return { ok: false, error: "Template JSON must be an object" };
    }
    return { ok: true, value };
  } catch (e: any) {
    return { ok: false, error: `Invalid JSON: ${e?.message ?? e}` };
  }
}

/** Coerce param-form string values to the declared types. Secret
 * params become {"secret_ref": "..."} references, never plaintext. */
export function coerceParams(
  specs: WorkflowParamSpec[],
  values: Record<string, string>,
): { ok: true; params: Record<string, unknown> } | { ok: false; error: string } {
  const params: Record<string, unknown> = {};
  for (const spec of specs) {
    const raw = (values[spec.name] ?? "").trim();
    if (!raw) {
      if (spec.required && spec.default === undefined) {
        return { ok: false, error: `Parameter ${spec.name} is required` };
      }
      continue;
    }
    switch (spec.type) {
      case "string":
        params[spec.name] = raw;
        break;
      case "secret_ref":
        params[spec.name] = { secret_ref: raw };
        break;
      case "integer": {
        const n = Number(raw);
        if (!Number.isInteger(n)) {
          return { ok: false, error: `Parameter ${spec.name} must be an integer` };
        }
        params[spec.name] = n;
        break;
      }
      case "number": {
        const n = Number(raw);
        if (!Number.isFinite(n)) {
          return { ok: false, error: `Parameter ${spec.name} must be a number` };
        }
        params[spec.name] = n;
        break;
      }
      case "boolean":
        if (raw !== "true" && raw !== "false") {
          return { ok: false, error: `Parameter ${spec.name} must be true or false` };
        }
        params[spec.name] = raw === "true";
        break;
      case "object":
      case "array": {
        try {
          params[spec.name] = JSON.parse(raw);
        } catch {
          return { ok: false, error: `Parameter ${spec.name} must be valid JSON` };
        }
        break;
      }
    }
  }
  return { ok: true, params };
}

/** Param-form initial values from declared defaults (quick-convert
 *  Run-now + workflow-profile composer form prefill). Secret refs
 *  are never prefilled from a default. */
export function paramDefaultValues(
  specs: WorkflowParamSpec[],
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const spec of specs) {
    if (spec.default === undefined || spec.type === "secret_ref") continue;
    out[spec.name] = typeof spec.default === "string"
      ? spec.default
      : typeof spec.default === "object"
        ? JSON.stringify(spec.default)
        : String(spec.default);
  }
  return out;
}

/** Params the user must supply: required, no default, and not the
 *  `prompt` param the composer text fills server-side. */
export function requiredParamSpecs(
  specs: WorkflowParamSpec[],
): WorkflowParamSpec[] {
  return specs.filter((s) => s.required && s.default === undefined
    && s.name !== "prompt");
}

const parseMaybeJson = (v: any): any => {
  if (typeof v !== "string") return v;
  try { return JSON.parse(v); } catch { return v; }
};

/** Final output of a workflow run snapshot: active token payload at
 *  an end place (definition `is_end`, else `done`), else the last
 *  completed transition's output. Null while nothing has landed. */
export function workflowRunOutput(run: any): any {
  if (!run) return null;
  const endKeys = new Set<string>(
    (run.definition?.places ?? [])
      .filter((p: any) => p.is_end).map((p: any) => p.key));
  if (!endKeys.size) endKeys.add("done");
  const token = [...(run.tokens ?? [])].reverse().find(
    (t: any) => endKeys.has(t.place_key) && t.state === "active"
      && t.payload_json != null);
  if (token) return parseMaybeJson(token.payload_json);
  const exec = [...(run.transition_executions ?? [])].reverse().find(
    (e: any) => e.status === "completed" && e.output_json != null);
  return exec ? parseMaybeJson(exec.output_json) : null;
}

/** Human result text for a run snapshot (mirrors the bridge's
 *  AG-UI rendering: latest-file shape readable, else text/JSON —
 *  never a fabricated summary). Null = no output yet. */
export function workflowRunResultText(run: any): string | null {
  const output = workflowRunOutput(run);
  if (output == null) return null;
  if (typeof output === "string") return output;
  if (typeof output.path === "string"
      && typeof output.first_line === "string") {
    return `Latest file: ${output.path}\nFirst line: ${output.first_line}`
      + (output.truncated ? "\n(first line truncated)" : "");
  }
  if (typeof output.text === "string" && output.text) return output.text;
  return JSON.stringify(output, null, 2);
}

/** Human-readable run failure: the failed step's own message,
 *  never {"reason":"transition_failed"}. */
export function workflowRunFailureText(run: any): string | null {
  if (!run || (run.status !== "failed" && run.status !== "cancelled")) {
    return null;
  }
  const failure = run.failure ?? {};
  const failed = [...(run.transition_executions ?? [])].reverse()
    .find((e: any) => e.status === "failed" || e.status === "unknown");
  const message = failure.message
    ?? failed?.error_json?.message
    ?? "workflow run did not complete";
  const step = failure.transition_key ?? failed?.transition_key;
  return `Workflow ${run.status}${step ? ` at step “${step}”` : ""}: ${message}`;
}

/** Wave B dry-run helpers: mocked/recorded transition keys from a
 *  dry-run record (or a run snapshot's embedded `dry_run`). */
export function mockedTransitionKeys(dry: any): string[] {
  if (Array.isArray(dry?.mocked_transitions)) return dry.mocked_transitions;
  return (dry?.transitions ?? [])
    .filter((t: any) => t.mocked)
    .map((t: any) => t.transition_key);
}

/** One-line dry-run summary for status lines (never claims a mock
 *  executed, and names approval-needed effects). */
export function dryRunSummary(dry: any): string {
  if (!dry) return "";
  const mocked = mockedTransitionKeys(dry);
  const counts = dry.diff?.counts;
  const diff = counts
    ? ` · sandbox diff +${counts.added ?? 0} ~${counts.modified ?? 0}`
      + ` -${counts.deleted ?? 0}`
    : "";
  return `Dry run ${dry.status ?? "running"}`
    + ` · agent policy ${dry.agent_task_policy ?? "mock"}`
    + (mocked.length
      ? ` · ${mocked.length} mocked/recorded (${mocked.join(", ")})`
        + " — approval needed before a live run performs those effects"
      : " · nothing mocked")
    + diff;
}

/**
 * Dry-run result panel (Wave B): pinned input, sandbox snapshot,
 * per-transition status/output with mock/recorded/approval flags,
 * workspace diff summary, final output, timing/usage. Rendered in
 * the inspector Run details and beside proposal actions.
 */
export function DryRunPanel({ dry }: { dry: any }) {
  if (!dry) return null;
  const sandbox = dry.sandbox ?? {};
  const git = sandbox.git ?? {};
  const diff = dry.diff ?? null;
  const finalText = dry.final_output == null ? null
    : typeof dry.final_output === "string" ? dry.final_output
    : typeof dry.final_output.text === "string" && dry.final_output.text
      ? dry.final_output.text
      : JSON.stringify(dry.final_output, null, 2);
  const pathList = (items: any[] | undefined) =>
    (items ?? []).map((i) => i.path).filter(Boolean).join(", ");
  return (
    <section aria-label="Dry run result" data-slot="workflow-dry-run-panel"
      style={{ display: "grid", gap: 6, fontSize: 13 }}>
      <h4 className="rx-section-title">
        <FlaskConical size={13} /> Dry run (sandbox)
      </h4>
      <p className="hint" role="status" data-slot="workflow-dry-run-summary"
        style={{ margin: 0 }}>
        {dryRunSummary(dry)}
      </p>
      <p className="hint" data-slot="workflow-dry-run-sandbox"
        style={{ margin: 0 }}>
        Sandbox: {sandbox.kind ?? "unknown"}
        {git.is_repo
          ? ` · git ${String(git.head ?? "").slice(0, 12)}`
            + `${git.branch ? ` (${git.branch})` : ""}`
            + `${git.dirty ? " · dirty state included" : " · clean"}`
          : ""}
        {dry.sandbox_cleaned_at
          ? " · sandbox removed after diff"
          : dry.retain_sandbox ? " · sandbox retained" : ""}
        {" · "}original workspace untouched
        {" · "}pinned input {String(dry.pinned_input_hash ?? "").slice(0, 12)}…
      </p>
      {(dry.transitions ?? []).length ? (
        <ul data-slot="workflow-dry-run-transitions"
          style={{ margin: 0, paddingLeft: 18 }}>
          {(dry.transitions as any[]).map((t, i) => (
            <li key={`${t.transition_key}-${t.attempt}-${i}`}>
              <code>{t.transition_key}</code> ({t.handler_key}) · {t.status}
              {t.mocked
                ? ` · ${t.recorded ? "recorded output replayed" : "mocked"}`
                  + " · approval needed"
                : t.executed_in_sandbox ? " · executed in sandbox" : ""}
              {t.effect_class ? ` · ${t.effect_class}` : ""}
              {t.error?.message ? ` · ${t.error.message}` : ""}
            </li>
          ))}
        </ul>
      ) : null}
      {diff ? (
        <p className="hint" data-slot="workflow-dry-run-diff"
          style={{ margin: 0 }}>
          Workspace diff (sandbox only): +{diff.counts?.added ?? 0}
          {" "}~{diff.counts?.modified ?? 0} -{diff.counts?.deleted ?? 0}
          {pathList(diff.added) ? ` · added: ${pathList(diff.added)}` : ""}
          {pathList(diff.modified)
            ? ` · modified: ${pathList(diff.modified)}` : ""}
          {pathList(diff.deleted)
            ? ` · deleted: ${pathList(diff.deleted)}` : ""}
          {diff.truncated ? " · (truncated)" : ""}
        </p>
      ) : null}
      {dry.failure?.message ? (
        <p className="rx-error" role="alert"
          data-slot="workflow-dry-run-failure" style={{ margin: 0 }}>
          Dry run failed: {dry.failure.message}
        </p>
      ) : null}
      {finalText ? (
        <pre className="rx-workflow-result" role="status"
          data-slot="workflow-dry-run-result">{finalText}</pre>
      ) : null}
      <p className="hint" data-slot="workflow-dry-run-timing"
        style={{ margin: 0 }}>
        Timing: wall {fmtMs(dry.timing?.total_elapsed_ms)}
        {" "}· usage input {fmtUnknown(dry.usage?.stats?.input_tokens
          ?? dry.usage?.input_tokens)}
        {" "}· output {fmtUnknown(dry.usage?.stats?.output_tokens
          ?? dry.usage?.output_tokens)}
      </p>
    </section>
  );
}


/** Wave C autonomous-conversion helpers: one-line summary that
 *  never claims a mocked step was proven. */
export function autonomousSummary(record: any): string {
  if (!record) return "";
  const iterations = record.iterations ?? [];
  const last = iterations[iterations.length - 1];
  const verdict = last?.compare?.verdict ?? record.evidence?.verdict;
  const notProven: string[] = last?.compare?.not_proven ?? [];
  return `Autonomous conversion ${record.status ?? "running"}`
    + (verdict ? ` · equivalence ${verdict}` : "")
    + ` · ${iterations.length} attempt(s)`
    + (notProven.length
      ? ` · not proven: ${notProven.join(", ")} (mocked/recorded)`
      : "")
    + (record.status === "published"
      ? " · published only on equivalence pass"
      : record.status === "failed" || record.status === "inconclusive"
        ? " · proposal NOT published"
        : "");
}

/**
 * Autonomous conversion evidence panel (Wave C): loop steps,
 * per-attempt dry-run/compare verdicts with exact/fuzzy detail,
 * repair diffs, mocked-not-proven caveat, and the publish gate
 * outcome. Rendered in the conversion inspector; the same steps
 * land in the chat as tool-call parts.
 */
export function AutonomousPanel({ record }: { record: any }) {
  if (!record) return null;
  const evidence = record.evidence ?? {};
  return (
    <section aria-label="Autonomous conversion evidence"
      data-slot="workflow-autonomous-panel"
      style={{ display: "grid", gap: 6, fontSize: 13 }}>
      <h4 className="rx-section-title">
        <ShieldCheck size={13} /> Autonomous conversion evidence
      </h4>
      <p className="hint" role="status"
        data-slot="workflow-autonomous-summary" style={{ margin: 0 }}>
        {autonomousSummary(record)}
      </p>
      {(record.steps ?? []).length ? (
        <ol data-slot="workflow-autonomous-steps"
          style={{ margin: 0, paddingLeft: 18 }}>
          {(record.steps as any[]).map((step, i) => (
            <li key={`${step.step}-${i}`}>
              {step.title} · {step.status}
            </li>
          ))}
        </ol>
      ) : null}
      {(record.iterations ?? []).map((iteration: any) => {
        const compare = iteration.compare ?? {};
        const final = compare.final ?? {};
        return (
          <div key={iteration.attempt}
            data-slot="workflow-autonomous-iteration">
            <p className="hint" style={{ margin: 0 }}>
              Attempt {(iteration.attempt ?? 0) + 1}
              {iteration.dry_run_id
                ? ` · dry run ${shortId(iteration.dry_run_id)}`
                  + ` · pinned input ${String(iteration.pinned_input_hash ?? "").slice(0, 12)}…`
                : iteration.dry_run_error
                  ? ` · dry run could not start: ${iteration.dry_run_error}`
                  : ""}
              {` · compare ${compare.verdict ?? "?"}`}
              {final.kind ? ` (${final.kind}` : ""}
              {final.score != null
                ? ` score ${Number(final.score).toFixed(2)}`
                  + ` / threshold ${final.threshold ?? "?"}`
                : ""}
              {final.kind ? ")" : ""}
            </p>
            {final.detail || final.rationale ? (
              <p className="hint" style={{ margin: 0 }}>
                {final.detail ?? final.rationale}
              </p>
            ) : null}
            {(compare.transitions ?? [])
              .filter((t: any) => t.status === "mocked_not_proven")
              .map((t: any) => (
                <p className="hint" key={t.transition_key}
                  data-slot="workflow-autonomous-not-proven"
                  style={{ margin: 0 }}>
                  {t.transition_key}: mocked/recorded — not proven
                </p>
              ))}
            {iteration.repair ? (
              <p className="hint" style={{ margin: 0 }}
                data-slot="workflow-autonomous-repair">
                Repair: {iteration.repair.method ?? "?"}
                {" · "}{iteration.repair.outcome ?? "?"}
                {iteration.repair.rationale
                  ? ` — ${iteration.repair.rationale}` : ""}
                {iteration.repair.blocker
                  ? ` — ${iteration.repair.blocker}` : ""}
                {iteration.repair.script_handler_draft
                  ? ` · draft handler ${iteration.repair.script_handler_draft.handler_key}`
                    + " (uncommitted, unpinned)"
                  : ""}
              </p>
            ) : null}
          </div>
        );
      })}
      {record.failure?.message ? (
        <p className="rx-error" role="alert"
          data-slot="workflow-autonomous-failure" style={{ margin: 0 }}>
          {record.failure.message}
        </p>
      ) : null}
      {(record.failure?.next_actions ?? []).length ? (
        <p className="hint" data-slot="workflow-autonomous-next"
          style={{ margin: 0 }}>
          Next: {(record.failure.next_actions as string[]).join(" ")}
        </p>
      ) : null}
      {evidence.mocks_caveat ? (
        <p className="hint" style={{ margin: 0 }}>
          {evidence.mocks_caveat}
          {evidence.judge?.profile_id
            ? ` · judge ${evidence.judge.profile_id}`
              + ` (threshold ${evidence.judge.threshold})`
            : " · no judge profile (exact compare only)"}
        </p>
      ) : null}
    </section>
  );
}

/** Latest user prompt message (quick convert's source: the most
 *  recent prompt unit, no scope picking). */
export function latestPromptMessage(messages: any[]): any | null {
  const users = (messages ?? []).filter((m) => m?.role === "user");
  if (!users.length) return null;
  return [...users].sort((a, b) =>
    (a.sequence ?? 0) - (b.sequence ?? 0)
    || String(a.created_at ?? "").localeCompare(String(b.created_at ?? "")))
    .at(-1) ?? null;
}

/** Server typed validation errors ride in the error string as JSON. */
export function formatWorkflowError(body: any, fallback: string): string {
  const message = body?.error;
  if (typeof message !== "string") return fallback;
  if (message.startsWith("static analysis failed: ")) {
    const start = message.indexOf("[");
    if (start >= 0) {
      try {
        const findings = JSON.parse(message.slice(start));
        if (Array.isArray(findings)) {
          return "Publish blocked by static analysis: " + findings
            .map((f) => `${f.code}: ${f.message}`)
            .join("; ");
        }
      } catch { /* fall through */ }
    }
  }
  const marker = "validation failed: ";
  if (message.startsWith(marker)) {
    try {
      const details = JSON.parse(message.slice(marker.length));
      if (Array.isArray(details)) {
        return details
          .map((d) => `${d.path}: ${d.message} (${d.code})`)
          .join("; ");
      }
    } catch { /* fall through */ }
  }
  return message;
}

export interface ExecutableNet {
  nodes: Node[];
  edges: Edge[];
}

/** Ellipsize a node label to a fixed budget (canvas boxes are
 *  key + handler only; full text belongs in the inspector). */
export function truncateNodeLabel(text: unknown, max = 44): string {
  const flat = String(text ?? "").replace(/\s+/g, " ").trim();
  return flat.length > max ? `${flat.slice(0, Math.max(1, max - 1))}…` : flat;
}

/** Readable instruction/script text for a transition, for the
 *  inspector selection panel: agent_task instruction/prompt, script
 *  source/command args, and a long label (conversion sometimes
 *  parks the whole instruction there). Empty when none. */
export function transitionInstructionText(transition: any): string {
  if (!transition) return "";
  const args = transition.args ?? {};
  const parts: string[] = [];
  const push = (value: unknown) => {
    if (typeof value === "string" && value.trim()
        && !parts.includes(value.trim())) parts.push(value.trim());
  };
  push(args.instruction);
  push(args.prompt);
  push(args.script);
  push(args.script_source);
  push(args.code);
  push(args.command);
  if (typeof transition.label === "string"
      && transition.label.trim().length > 60) push(transition.label);
  return parts.join("\n\n");
}

/** Build the readonly xyflow graph for a pinned template + run
 * marking. Places are circles with token counts; transitions are
 * rectangles colored by their latest execution status. */
export function buildExecutableNet(
  definition: any,
  tokens: any[] = [],
  executions: any[] = [],
): ExecutableNet {
  const places: any[] = definition?.places ?? [];
  const transitions: any[] = definition?.transitions ?? [];
  const arcs: any[] = definition?.arcs ?? [];
  const keys = [
    ...places.map((p) => p.key),
    ...transitions.map((t) => t.key),
  ];
  // Layered layout by longest path from any source.
  const layer = new Map<string, number>(keys.map((k) => [k, 0]));
  for (let iter = 0; iter <= keys.length; iter++) {
    let grew = false;
    for (const arc of arcs) {
      const want = (layer.get(arc.from) ?? 0) + 1;
      if (want > (layer.get(arc.to) ?? 0) && want <= keys.length) {
        layer.set(arc.to, want);
        grew = true;
      }
    }
    if (!grew) break;
  }
  const perLayer = new Map<number, number>();
  const position = (key: string) => {
    const l = layer.get(key) ?? 0;
    const index = perLayer.get(l) ?? 0;
    perLayer.set(l, index + 1);
    return { x: l * 220, y: index * 110 };
  };
  const tokenCount = (placeKey: string) =>
    tokens.filter((t) => t.place_key === placeKey && t.state === "active").length;
  const failedCount = (placeKey: string) =>
    tokens.filter((t) => t.place_key === placeKey && t.state === "failed").length;
  const latestExecution = (transitionKey: string) =>
    [...executions].reverse().find((e) => e.transition_key === transitionKey);

  const nodes: Node[] = [
    ...places.map((place) => {
      const active = tokenCount(place.key);
      const failed = failedCount(place.key);
      return {
        id: place.key,
        position: position(place.key),
        data: {
          label: `${truncateNodeLabel(place.label ?? place.key, 24)}${active ? ` ●${active}` : ""}${failed ? ` ✕${failed}` : ""}`,
        },
        style: {
          borderRadius: 999,
          width: 110,
          height: 56,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          border: `2px solid ${failed ? "#c0392b" : active ? "#2e7d32" : "#888"}`,
          background: active ? "rgba(46,125,50,0.15)" : "transparent",
          fontSize: 12,
        },
      } satisfies Node;
    }),
    ...transitions.map((transition) => {
      const exec = latestExecution(transition.key);
      const status = exec?.status ?? "pending";
      const color =
        status === "completed" ? "#2e7d32"
        : status === "failed" || status === "skipped" || status === "unknown"
          ? "#c0392b"
        : status === "claimed" || status === "waiting_gate" ? "#b8860b"
        : status === "cancelled" ? "#666"
        : "#888";
      return {
        id: transition.key,
        position: position(transition.key),
        data: {
          // Key + handler only: a long label (often the full
          // instruction/script) must never blow up the box; the
          // full text lives in the inspector selection panel.
          label: `${truncateNodeLabel(transition.key, 28)}\n${truncateNodeLabel(transition.handler_key, 28)} · ${status}`,
        },
        style: {
          borderRadius: 8,
          width: 170,
          border: `2px solid ${color}`,
          background: status === "completed"
            ? "rgba(46,125,50,0.12)"
            : status === "failed"
              ? "rgba(192,57,43,0.12)"
              : "transparent",
          fontSize: 12,
          whiteSpace: "pre-line" as const,
          overflow: "hidden",
          textAlign: "center" as const,
        },
      } satisfies Node;
    }),
  ];
  const edges: Edge[] = arcs.map((arc, i) => ({
    id: `arc-${i}-${arc.from}-${arc.to}`,
    source: arc.from,
    target: arc.to,
    label: arc.read ? "read" : undefined,
    style: arc.read ? { strokeDasharray: "4 4" } : undefined,
    markerEnd: { type: MarkerType.ArrowClosed },
  }));
  return { nodes, edges };
}

export function ExecutableWorkflowView({ definition, tokens, executions, status }: {
  definition: any;
  tokens?: any[];
  executions?: any[];
  status?: string;
}) {
  const { nodes, edges } = useMemo(
    () => buildExecutableNet(definition, tokens ?? [], executions ?? []),
    [definition, tokens, executions],
  );
  return (
    <div data-slot="executable-workflow-viewer">
      <p className="hint" role="status">
        Executable workflow{status ? ` · ${status}` : ""} — pinned template,
        authoritative scheduler state (not a history projection). Readonly:
        the server fires transitions.
      </p>
      <div style={{ height: 320 }} aria-label="Executable workflow diagram">
        <ReactFlow
          nodes={nodes}
          edges={edges}
          fitView
          nodesDraggable={false}
          nodesConnectable={false}
          elementsSelectable={false}
          proOptions={{ hideAttribution: true }}
        >
          <Background />
          <Controls showInteractive={false} />
        </ReactFlow>
      </div>
    </div>
  );
}


/** Pilot (§15.8-12) snapshot helpers: agent tasks, gates, and the
 * requested-vs-confirmed cancellation distinction. */
export function agentTasks(snapshot: any): any[] {
  return (snapshot?.tasks ?? []).filter((t: any) => t.kind === "agent_task");
}

/** R2 (§15.15) navigation anchors: stable DOM ids cross-linking
 * child task ↔ tool-call part ↔ Petri transition execution ↔
 * gate/artifact, projected from the same normalized records the
 * server snapshot carries (no duplicated execution state).
 * `workflowAnchorId` must match `raxor_agent::anchor_id`. */
export function workflowAnchorId(kind: string, id: string): string {
  return `workflow-${kind}-${String(id).replace(/[^A-Za-z0-9_-]/g, "-")}`;
}

export interface WorkflowAnchor {
  kind: string;
  id: string;
  anchor_id: string;
  label: string;
  task_id?: string | null;
  transition_execution_id?: string | null;
  transition_key?: string | null;
}

export function workflowAnchors(snapshot: any): WorkflowAnchor[] {
  if (Array.isArray(snapshot?.anchors) && snapshot.anchors.length) {
    return snapshot.anchors;
  }
  // Derive client-side for older snapshots without server anchors.
  const executions: any[] = snapshot?.transition_executions ?? [];
  const transitionKey = (execId: any) =>
    executions.find((e) => e.id === execId)?.transition_key ?? null;
  const anchors: WorkflowAnchor[] = [];
  for (const t of snapshot?.tasks ?? []) {
    anchors.push({
      kind: "task", id: t.id, anchor_id: workflowAnchorId("task", t.id),
      label: `${t.kind ?? "task"} task (${t.status ?? "?"})`,
      task_id: t.id,
      transition_execution_id: t.transition_execution_id ?? null,
      transition_key: transitionKey(t.transition_execution_id),
    });
  }
  for (const c of snapshot?.tool_calls ?? []) {
    anchors.push({
      kind: "tool_call", id: c.id,
      anchor_id: workflowAnchorId("tool-call", c.id),
      label: `tool ${c.tool_name ?? "tool"} (${c.status ?? "?"})`,
      task_id: c.task_id ?? null,
      transition_execution_id: c.transition_execution_id ?? null,
      transition_key: transitionKey(c.transition_execution_id),
    });
  }
  for (const e of executions) {
    anchors.push({
      kind: "transition", id: e.id,
      anchor_id: workflowAnchorId("transition", e.id),
      label: `transition ${e.transition_key ?? "?"} attempt ${e.attempt ?? 0} (${e.status ?? "?"})`,
      transition_execution_id: e.id,
      transition_key: e.transition_key ?? null,
    });
  }
  for (const g of pendingGates(snapshot)) {
    anchors.push({
      kind: "gate", id: g.id, anchor_id: workflowAnchorId("gate", g.id),
      label: `${g.kind ?? "gate"} gate`,
      task_id: g.task_id ?? null,
      transition_execution_id: g.transition_execution_id ?? null,
      transition_key: transitionKey(g.transition_execution_id),
    });
  }
  for (const a of snapshot?.artifacts ?? []) {
    anchors.push({
      kind: "artifact", id: a.id,
      anchor_id: workflowAnchorId("artifact", a.id),
      label: `artifact ${a.name ?? a.id}`,
      task_id: a.task_id ?? null,
      transition_execution_id: a.transition_execution_id ?? null,
      transition_key: transitionKey(a.transition_execution_id),
    });
  }
  return anchors;
}

/** Child tasks of a subagent-dispatch parent task. */
export function childTasks(snapshot: any, parentTaskId: string): any[] {
  return (snapshot?.tasks ?? []).filter(
    (t: any) => t.parent_task_id === parentTaskId,
  );
}

export function pendingGates(snapshot: any): any[] {
  if (Array.isArray(snapshot?.pending_gates)) return snapshot.pending_gates;
  const approvals = (snapshot?.approvals ?? [])
    .filter((a: any) => a.status === "pending")
    .map((a: any) => ({ kind: "approval", id: a.id, capability: a.capability }));
  const elicitations = (snapshot?.elicitations ?? [])
    .filter((e: any) => e.status === "pending")
    .map((e: any) => ({ kind: "elicitation", id: e.id, message: e.message }));
  return [...approvals, ...elicitations];
}

export function cancelState(run: any): "none" | "requested" | "confirmed" {
  const state = run?.cancellation?.state;
  if (state === "requested" || state === "confirmed") return state;
  if (run?.cancel_confirmed_at || run?.status === "cancelled") return "confirmed";
  if (run?.cancel_requested_at || run?.status === "cancel_requested") {
    return "requested";
  }
  return "none";
}

export function unknownExecutions(snapshot: any): any[] {
  return (snapshot?.transition_executions ?? []).filter(
    (e: any) => e.status === "unknown",
  );
}

const shortId = (id: unknown) =>
  typeof id === "string" && id.length > 12 ? `${id.slice(0, 8)}…` : String(id ?? "—");

/**
 * Agent-task status/gates panel for the executable viewer: pinned
 * profile revision + session record, provider run, bounded-context
 * hash/policy, tool calls, artifacts, expansion overlays, pending
 * approval/elicitation gates (decision resumes the same attempt),
 * unknown-effect resolution, and cancellation requested vs
 * confirmed. Commands only — the server fires transitions.
 */
export function AgentTaskPanel({ rest, run, onChanged }: {
  rest: RestFn;
  run: any;
  onChanged?: () => void;
}) {
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [resolveNote, setResolveNote] = useState("");
  const tasks = [
    ...(run?.tasks ?? []).filter((t: any) => t.kind === "subagent_dispatch"),
    ...agentTasks(run),
  ];
  const anchors = workflowAnchors(run);
  const executions: any[] = run?.transition_executions ?? [];
  const gates = pendingGates(run);
  const unknowns = unknownExecutions(run);
  const overlays: any[] = run?.expansion_overlays ?? [];
  const toolCalls: any[] = run?.tool_calls ?? [];
  const artifacts: any[] = run?.artifacts ?? [];
  const cancel = cancelState(run);
  if (!tasks.length && !gates.length && !unknowns.length && !overlays.length
      && cancel === "none") {
    return null;
  }
  const act = async (key: string, path: string, body: any) => {
    setBusy(key);
    setError("");
    try {
      const res = await rest(path, {
        method: "POST",
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        setError(formatWorkflowError(await res.json().catch(() => null),
          `Command failed (${res.status})`));
        return;
      }
      onChanged?.();
    } catch (e: any) {
      setError(`Command failed: ${e?.message ?? e}`);
    } finally {
      setBusy("");
    }
  };
  return (
    <div data-slot="workflow-agent-tasks" aria-label="Agent tasks">
      <p className="hint" role="status" data-slot="workflow-cancel-state">
        Cancellation: {cancel}
        {cancel === "requested"
          ? " — waiting for executors to confirm termination"
          : cancel === "confirmed"
            ? " — executors terminated or recorded unknown"
            : ""}
        {run?.status === "waiting_gate" ? " · waiting on a gate decision" : ""}
        {run?.status === "needs_reconciliation"
          ? " · unknown external effect needs reconciliation"
          : ""}
      </p>
      {tasks.map((task: any) => (
        <div key={task.id} id={workflowAnchorId("task", task.id)}
          data-slot="workflow-agent-task">
          <p className="hint">
            {task.kind === "subagent_dispatch" ? "Subagent dispatch" : "Agent task"}{" "}
            {shortId(task.id)} · {task.status}
            {task.parent_task_id ? (
              <>
                {" · parent "}
                <a href={`#${workflowAnchorId("task", task.parent_task_id)}`}>
                  {shortId(task.parent_task_id)}
                </a>
              </>
            ) : null}
            {task.transition_execution_id ? (
              <>
                {" · "}
                <a href={`#${workflowAnchorId("transition", task.transition_execution_id)}`}>
                  transition
                </a>
              </>
            ) : null}
            {" · "}profile {task.profile_id ?? "—"} rev {task.profile_revision ?? "—"}
            {" · "}agent {task.agent_id ?? "—"}
            {" · "}session {shortId(task.session_record_id)}
            {" · "}provider run {shortId(task.run_id)}
            {task.context_package_hash
              ? ` · context ${String(task.context_package_hash).slice(0, 12)}…`
              : ""}
          </p>
          {task.context_policy_json ? (
            <p className="hint">
              Context policy: {JSON.stringify(task.context_policy_json)}
            </p>
          ) : null}
        </div>
      ))}
      {toolCalls.length ? (
        <div data-slot="workflow-tool-calls">
          {toolCalls.map((t: any) => (
            <p key={t.id} className="hint"
              id={workflowAnchorId("tool-call", t.id)}>
              Tool call {t.tool_name} ({t.status})
              {t.task_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("task", t.task_id)}`}>task</a>
                </>
              ) : null}
              {t.transition_execution_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("transition", t.transition_execution_id)}`}>
                    transition
                  </a>
                </>
              ) : null}
              {t.approval_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("gate", t.approval_id)}`}>gate</a>
                </>
              ) : null}
            </p>
          ))}
        </div>
      ) : null}
      {executions.length ? (
        <div data-slot="workflow-transition-anchors">
          {executions.map((e: any) => (
            <p key={e.id} className="hint"
              id={workflowAnchorId("transition", e.id)}>
              Transition {e.transition_key} attempt {e.attempt} ({e.status})
              {anchors
                .filter((a) => a.transition_execution_id === e.id
                  && a.kind === "task")
                .map((a) => (
                  <span key={a.anchor_id}>
                    {" · "}
                    <a href={`#${a.anchor_id}`}>{a.label}</a>
                  </span>
                ))}
            </p>
          ))}
        </div>
      ) : null}
      {artifacts.length ? (
        <p className="hint" data-slot="workflow-artifacts">
          Artifacts: {artifacts.map((a: any) => (
            <span key={a.id} id={workflowAnchorId("artifact", a.id)}>
              {a.name ?? shortId(a.id)}{" "}
            </span>
          ))}
        </p>
      ) : null}
      {overlays.length ? (
        <p className="hint" data-slot="workflow-expansions">
          Graph expanded: {overlays.map((o: any) =>
            `${o.expansion_id} (+${o.overlay_json?.added_nodes ?? "?"} nodes)`)
            .join(", ")} — overlay replayed with the pinned revision
        </p>
      ) : null}
      {gates.map((gate: any) => (
        <div key={`${gate.kind}-${gate.id}`}
          id={workflowAnchorId("gate", gate.id)} data-slot="workflow-gate">
          <p className="hint" role="status">
            {gate.kind === "approval"
              ? `Approval required: ${gate.capability ?? "tool call"}`
              : `Question: ${gate.message ?? "elicitation"}`}
            {" "}({shortId(gate.id)}) — decision resumes the same attempt
          </p>
          <div style={{ display: "flex", gap: 8 }}>
            {gate.kind === "approval" ? (
              <>
                <button type="button" className="btn btn-primary"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/approvals/${gate.id}/decision`,
                    { decision: "allow_once" })}>
                  Approve
                </button>
                <button type="button" className="btn btn-ghost"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/approvals/${gate.id}/decision`,
                    { decision: "deny" })}>
                  Deny
                </button>
              </>
            ) : (
              <>
                <button type="button" className="btn btn-primary"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/elicitations/${gate.id}/answer`,
                    { action: "accept", content: {} })}>
                  Accept
                </button>
                <button type="button" className="btn btn-ghost"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/elicitations/${gate.id}/answer`,
                    { action: "decline" })}>
                  Decline
                </button>
              </>
            )}
          </div>
        </div>
      ))}
      {unknowns.map((exec: any) => (
        <div key={exec.id} data-slot="workflow-unknown-effect">
          <p className="hint" role="alert">
            Unknown external effect on {exec.transition_key} attempt{" "}
            {exec.attempt} — not replayed automatically. Resolve explicitly:
          </p>
          <label className="field">
            <span>Resolution note</span>
            <input aria-label="Resolution note" value={resolveNote}
              onChange={(e) => setResolveNote(e.target.value)}
              placeholder="why — audited in run provenance" />
          </label>
          <div style={{ display: "flex", gap: 8 }}>
            <button type="button" className="btn btn-ghost"
              disabled={busy === exec.id}
              onClick={() => void act(exec.id,
                `/workflow-runs/${run.workflow_run_id}/executions/${exec.id}/resolve`,
                { resolution: "mark_failed", note: resolveNote })}>
              Mark failed
            </button>
            <button type="button" className="btn btn-ghost"
              disabled={busy === exec.id}
              onClick={() => void act(exec.id,
                `/workflow-runs/${run.workflow_run_id}/executions/${exec.id}/resolve`,
                { resolution: "retry", note: resolveNote })}>
              Retry as new attempt
            </button>
          </div>
        </div>
      ))}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}



/** Conversation conversion (§6.2/§15.13): explicit source scope ->
 * non-executable proposal -> readonly review (graph, params,
 * executors, permissions, per-transition side-effect
 * classification, validation errors) -> explicit publish. */

export type ConversionScopeKind = "prompt_unit" | "branch" | "selected";

export function buildConversionScope(
  kind: ConversionScopeKind,
  selection: {
    promptMessageId?: string;
    branchId?: string;
    messageIds?: string[];
    parts?: { message_id: string; part_index: number }[];
  },
): { ok: true; scope: any } | { ok: false; error: string } {
  if (kind === "prompt_unit") {
    if (!selection.promptMessageId) {
      return { ok: false, error: "Select a user prompt for the prompt unit" };
    }
    return { ok: true, scope: { kind, message_id: selection.promptMessageId } };
  }
  if (kind === "branch") {
    return {
      ok: true,
      scope: { kind, branch_id: selection.branchId ? selection.branchId : null },
    };
  }
  const messageIds = selection.messageIds ?? [];
  if (!messageIds.length) {
    return { ok: false, error: "Select at least one message" };
  }
  const scope: any = { kind, message_ids: messageIds };
  if (selection.parts?.length) scope.parts = selection.parts;
  return { ok: true, scope };
}

export function proposalReviewFlags(proposal: any): any[] {
  return (proposal?.classifications ?? []).filter(
    (c: any) => c.requires_user_review);
}

export function classificationSummary(c: any): string {
  const policy = c.idempotency_policy
    ? `policy: ${c.idempotency_policy}`
    : "no retry/idempotency policy declared";
  const review = c.requires_user_review
    ? ` · REQUIRES REVIEW${c.review_reasons?.length
      ? `: ${c.review_reasons.join("; ")}` : ""}`
    : "";
  return `${c.transition_key} (${c.handler_key}) — ${c.effect_class}, `
    + `max ${c.max_attempts} attempt(s), ${policy}${review}`;
}

export function proposalScopeSummary(proposal: any): string {
  const scope = proposal?.source_scope ?? {};
  const messages = scope.message_ids?.length ?? 0;
  const parts = scope.part_refs?.length ?? 0;
  return `${proposal?.scope_kind ?? scope.kind ?? "?"} scope · `
    + `${messages} message(s), ${parts} part(s) · branch `
    + `${scope.branch_id ?? "main"} · source hash `
    + `${String(proposal?.source_hash ?? "").slice(0, 12)}…`;
}

const messageExcerpt = (m: any) => {
  const text = m?.content_json?.text ?? m?.content?.text ?? "";
  const flat = String(text).replace(/\s+/g, " ").trim();
  return flat ? flat.slice(0, 80) : "(no text)";
};

export function ProposalReview({ proposal }: { proposal: any }) {
  if (!proposal) return null;
  const errors: any[] = proposal.validation_errors ?? [];
  const flags = proposalReviewFlags(proposal);
  return (
    <div data-slot="workflow-proposal-review" aria-label="Workflow proposal review">
      <p className="hint" role="status" data-slot="workflow-proposal-status">
        Proposal {shortId(proposal.id)} · {proposal.status} ·{" "}
        {proposal.source_kind} · NOT executable until explicitly published
      </p>
      <p className="hint" data-slot="workflow-proposal-scope">
        Source: {proposalScopeSummary(proposal)}
      </p>
      {errors.length ? (
        <div data-slot="workflow-proposal-errors">
          <p className="rx-error" role="alert">
            Validation failed — proposal rejected, nothing can run:
          </p>
          <ul>
            {errors.map((e: any, i: number) => (
              <li key={i} className="hint">
                {e.path}: {e.message} ({e.code})
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {(proposal.warnings ?? []).map((w: string, i: number) => (
        <p key={i} className="hint" role="note">Warning: {w}</p>
      ))}
      {proposal.definition ? (
        <p className="hint" data-slot="workflow-proposal-canvas-note">
          Graph shown in the main canvas — readonly review, not
          executable. Click a transition there to inspect its
          instruction/script here.
        </p>
      ) : null}
      {(proposal.definition?.params ?? []).length ? (
        <p className="hint" data-slot="workflow-proposal-params">
          Parameters: {(proposal.definition.params as any[]).map((p) =>
            `${p.name} (${p.type}${p.required ? ", required" : ""}`
            + `${p.default !== undefined
              ? `, default ${JSON.stringify(p.default).slice(0, 60)}` : ""})`,
          ).join("; ")}
        </p>
      ) : null}
      <p className="hint" data-slot="workflow-proposal-executors">
        Executors: {(proposal.executors ?? []).join(", ") || "none"}
        {" · "}Permissions: {(proposal.permissions ?? []).join(", ") || "none"}
      </p>
      <div data-slot="workflow-proposal-classifications">
        {(proposal.classifications ?? []).map((c: any) => (
          <p key={c.transition_key} className="hint"
            data-slot="workflow-proposal-classification">
            {classificationSummary(c)}
            {isScriptHandlerKey(c.handler_key) ? (
              <span className="rx-handler-pill rx-handler-registered"
                data-slot="workflow-registered-handler">
                registered handler
                {handlerPinLabel((proposal.definition?.transitions ?? [])
                  .find((t: any) => t.key === c.transition_key)
                  ?.handler_pin)
                  ? ` @ ${handlerPinLabel(
                    (proposal.definition?.transitions ?? [])
                      .find((t: any) => t.key === c.transition_key)
                      ?.handler_pin)}`
                  : ""}
              </span>) : null}
            {(c.source_refs ?? []).length
              ? ` · source: ${(c.source_refs as any[]).map((r) =>
                `${shortId(r.message_id)}`
                + `${r.part_index !== undefined ? `#${r.part_index}` : ""}`
                + `${r.tool_call_id ? ` (${r.tool_call_id})` : ""}`).join(", ")}`
              : ""}
          </p>
        ))}
      </div>
      {!(proposal.classifications ?? []).length
        && (proposal.definition?.transitions ?? [])
          .some((t: any) => isScriptHandlerKey(t.handler_key)) ? (
        <div data-slot="workflow-proposal-handlers">
          {(proposal.definition.transitions as any[])
            .filter((t) => isScriptHandlerKey(t.handler_key))
            .map((t) => (
              <p key={t.key} className="hint">
                {t.key} ({t.handler_key}){" "}
                <span className="rx-handler-pill rx-handler-registered"
                  data-slot="workflow-registered-handler">
                  registered handler
                  {handlerPinLabel(t.handler_pin)
                    ? ` @ ${handlerPinLabel(t.handler_pin)}` : ""}
                </span>
              </p>
            ))}
        </div>
      ) : null}
      {flags.length ? (
        <p className="hint" role="alert" data-slot="workflow-proposal-review-flags">
          {flags.length} transition(s) require explicit review before publish.
        </p>
      ) : null}
      {proposal.status === "published" ? (
        <p className="hint" role="status" data-slot="workflow-proposal-published">
          Published as immutable revision{" "}
          {shortId(proposal.workflow_template_revision_id)} of template{" "}
          {shortId(proposal.workflow_template_id)} (hash{" "}
          {String(proposal.definition_hash ?? "").slice(0, 12)}…) — run it
          now below, or later from the editor toolbar.
        </p>
      ) : null}
    </div>
  );
}

/** Template JSON inferred/converted from chat, prefilled into the
 *  advanced LLM-draft editor so the user sees/edits exactly what
 *  conversion produced (definition + per-transition provenance). */
export function proposalDraftJson(proposal: any): string {
  if (!proposal?.definition) return "";
  return JSON.stringify({
    definition: proposal.definition,
    transition_provenance: (proposal.classifications ?? []).map((c: any) => ({
      transition_key: c.transition_key,
      effect_class: c.effect_class,
      source_refs: c.source_refs ?? [],
    })),
  }, null, 2);
}

/** The llm_draft to send with propose/revise, if any. Only a
 *  user-EDITED draft is sent: the advanced editor is prefilled
 *  with the converted proposal JSON, and sending that back as an
 *  llm_draft makes the server reject its own proposal (the old
 *  "Revise proposal does nothing" bug — the error rendered below
 *  the fold). Unedited revise re-proposes deterministically from
 *  the edited name/scope instead. */
/** True when the advanced editor text is exactly the prefilled
 *  converted JSON. CodeMirror's controlled-value sync fires
 *  onChange for the prefill itself, so without this guard the
 *  dirty flag flips on every proposal and revise sends the
 *  server its own JSON back as an llm_draft. */
export function isPrefilledDraftText(proposal: any, text: string): boolean {
  return text !== "" && text === proposalDraftJson(proposal);
}

export function editedLlmDraft(
  dirty: boolean, text: string,
): { ok: true; draft?: any } | { ok: false; error: string } {
  if (!dirty || !text.trim()) return { ok: true };
  const parsed = parseTemplateImport(text);
  if (!parsed.ok) return { ok: false, error: `LLM draft JSON: ${parsed.error}` };
  return { ok: true, draft: parsed.value };
}

export function WorkflowConvertPanel({ rest, conversationId, workspaceId,
  quick = false, onPublished, onRunLaunched, onDryRunLaunched,
  onAutonomousLaunched, onProposalChange }: {
  rest: RestFn;
  conversationId: string;
  /** Bound workspace for Run-now (conversation binding is the
   *  server-side default when omitted). */
  workspaceId?: string;
  /** One-click quick convert: auto-propose from the LATEST prompt
   *  unit (no scope picking), review, Publish, then Run now. The
   *  manual scope picker stays one toggle away. */
  quick?: boolean;
  onPublished?: () => void;
  onRunLaunched?: (workflowRunId: string) => void;
  /** Dry run launched: host refreshes chat steps but keeps this
   *  dialog open so the dry-run panel stays visible. */
  onDryRunLaunched?: (workflowRunId: string) => void;
  /** Autonomous conversion launched: host refreshes chat steps
   *  while the loop runs (dialog stays open for evidence). */
  onAutonomousLaunched?: (autonomousId: string) => void;
  /** Proposal lifted to the editor: its definition renders in the
   *  MAIN diagram canvas (readonly review), not in this panel. */
  onProposalChange?: (proposal: any) => void;
}) {
  const [messages, setMessages] = useState<any[]>([]);
  const [kind, setKind] = useState<ConversionScopeKind>("prompt_unit");
  const [promptMessageId, setPromptMessageId] = useState("");
  const [branchId, setBranchId] = useState("");
  const [selectedMessages, setSelectedMessages] = useState<string[]>([]);
  const [selectedParts, setSelectedParts] = useState<string[]>([]);
  const [name, setName] = useState("");
  const [llmDraftText, setLlmDraftText] = useState("");
  const llmDraftDirtyRef = useRef(false);
  const [proposal, setProposal] = useState<any>(null);
  const [ack, setAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [busyAction, setBusyAction] = useState<
    "" | "propose" | "revise" | "publish">("");
  const feedbackRef = useRef<HTMLDivElement | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  // Quick mode hides the scope picker until asked; manual mode is
  // the original explicit-scope flow, unchanged.
  const [manual, setManual] = useState(!quick);
  const [quickPrompt, setQuickPrompt] = useState<any>(null);
  const [runParamValues, setRunParamValues] =
    useState<Record<string, string>>({});
  const [run, setRun] = useState<any>(null);
  const [runBusy, setRunBusy] = useState(false);
  const [dry, setDry] = useState<any>(null);
  const [dryBusy, setDryBusy] = useState(false);
  const [agentPolicy, setAgentPolicy] = useState<"mock" | "readonly">("mock");
  // Wave C autonomous conversion controls + evidence record.
  const [auto, setAuto] = useState<any>(null);
  const [autoBusy, setAutoBusy] = useState(false);
  const [llmProfiles, setLlmProfiles] = useState<any[]>([]);
  const [autoProfile, setAutoProfile] = useState("");
  const [autoIterations, setAutoIterations] = useState(3);
  const [autoThreshold, setAutoThreshold] = useState(0.8);
  const [autoAck, setAutoAck] = useState(false);
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const res = await rest("/profiles");
        if (!res.ok || !live) return;
        const body = await res.json();
        const items = (body.items ?? body ?? [])
          .filter((profile: any) => profile.executor_kind === "llm");
        if (live) setLlmProfiles(items);
      } catch { /* exact-only autonomous conversion still works */ }
    })();
    return () => { live = false; };
  }, [rest]);
  const watchRef = useRef(0);
  useEffect(() => () => { watchRef.current += 1; }, []);
  // Prefill advanced editor with converted proposal JSON (not
  // empty); user edits are preserved until re-validate returns a
  // new proposal.
  useEffect(() => {
    if (proposal?.definition && !llmDraftDirtyRef.current) {
      setLlmDraftText(proposalDraftJson(proposal));
    }
    if (proposal) onProposalChange?.(proposal);
    // onProposalChange is a stable parent setter wrapper.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [proposal]);
  // Errors/notices render in the feedback block beside the
  // propose/revise buttons; scroll it into view so a failure is
  // never a silent no-op below the fold.
  useEffect(() => {
    if (error || notice) {
      feedbackRef.current?.scrollIntoView({ block: "nearest" });
    }
  }, [error, notice]);

  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const res = await rest(
          `/messages?conversation_id=${encodeURIComponent(conversationId)}`);
        if (!res.ok || !live) return;
        const body = await res.json();
        const items = [...(body.items ?? [])].sort(
          (a: any, b: any) => (a.sequence ?? 0) - (b.sequence ?? 0));
        setMessages(items);
        const firstUser = items.find((m: any) => m.role === "user");
        if (firstUser) setPromptMessageId(firstUser.id);
        if (quick) {
          const latest = latestPromptMessage(items);
          if (!latest) {
            setError("No user prompt in this conversation yet — send a "
              + "prompt first, then convert it to a workflow.");
            return;
          }
          setQuickPrompt(latest);
          setPromptMessageId(latest.id);
          void proposeScope(
            { kind: "prompt_unit", message_id: latest.id },
            `Workflow: ${messageExcerpt(latest)}`.slice(0, 120));
        }
      } catch { /* scope picker stays empty; server validates */ }
    })();
    return () => { live = false; };
    // proposeScope is stable enough for the one-shot auto-propose;
    // re-running on its identity would re-propose.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rest, conversationId, quick]);

  const branches = useMemo(() => {
    const seen = new Set<string>();
    for (const m of messages) seen.add(m.branch_id ?? "main");
    return [...seen];
  }, [messages]);

  const toggle = (list: string[], set: (v: string[]) => void, value: string) =>
    set(list.includes(value) ? list.filter((v) => v !== value) : [...list, value]);

  const proposeScope = useCallback(async (
    scope: any, nameOverride?: string, revise = false,
  ) => {
    let llmDraft: any;
    if (!nameOverride) {
      const edited = editedLlmDraft(llmDraftDirtyRef.current, llmDraftText);
      if (!edited.ok) {
        setNotice("");
        setError(edited.error);
        return;
      }
      llmDraft = edited.draft;
    }
    setBusy(true);
    setBusyAction(revise ? "revise" : "propose");
    setError("");
    setNotice(revise ? "Revising proposal…" : "Proposing workflow…");
    setAck(false);
    setRun(null);
    try {
      const path = revise && proposal?.id
        ? `/workflow-proposals/${proposal.id}/revise`
        : "/workflow-proposals";
      const workflowName = (nameOverride ?? name).trim();
      const res = await rest(path, {
        method: "POST",
        body: JSON.stringify({
          conversation_id: conversationId,
          ...(workflowName ? { name: workflowName } : {}),
          scope,
          ...(llmDraft ? { llm_draft: llmDraft } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Proposal failed (${res.status})`));
        return;
      }
      llmDraftDirtyRef.current = false;
      setProposal(body);
      setDry(null);
      setAuto(null);
      if (body.definition?.params) {
        setRunParamValues(paramDefaultValues(body.definition.params));
      }
      // Keep the name field in sync (quick convert proposed with
      // an auto name) so a later manual revise sends it back
      // instead of silently renaming to the server default.
      setName((prev) => prev || body.name || nameOverride || prev);
      setNotice(body.status === "validated"
        ? `${revise ? "Proposal revised" : "Proposal validated"}`
          + `${body.name ? ` — “${body.name}”` : ""}`
          + " — review the graph in the main canvas and the"
          + " classifications below, then publish explicitly."
        : "Proposal rejected — validation errors are listed below.");
    } catch (e: any) {
      setError(`Proposal failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
      setBusyAction("");
    }
  }, [llmDraftText, name, conversationId, proposal, rest]);

  const propose = useCallback(async (revise: boolean) => {
    const built = buildConversionScope(kind, {
      promptMessageId,
      branchId,
      messageIds: selectedMessages,
      parts: selectedParts.map((key) => {
        const [message_id, index] = key.split("#");
        return { message_id, part_index: Number(index) };
      }),
    });
    if (!built.ok) {
      setNotice("");
      setError(built.error);
      return;
    }
    await proposeScope(built.scope, undefined, revise);
  }, [kind, promptMessageId, branchId, selectedMessages, selectedParts,
    proposeScope]);

  const publish = useCallback(async () => {
    if (!proposal?.id) return;
    setBusy(true);
    setBusyAction("publish");
    setError("");
    setNotice("Publishing immutable revision…");
    try {
      const res = await rest(`/workflow-proposals/${proposal.id}/publish`, {
        method: "POST",
        body: JSON.stringify({ acknowledge_review_flags: ack }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Publish failed (${res.status})`));
        return;
      }
      setProposal(body);
      setRunParamValues(paramDefaultValues(body.definition?.params ?? []));
      setNotice("Published immutable revision — the proposal itself never ran. "
        + "Run it now below, or exit proposal mode and run it from "
        + "the editor toolbar."
        + (body.equivalence_warning
          ? ` Warning: ${body.equivalence_warning}.` : ""));
      onPublished?.();
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
      setBusyAction("");
    }
  }, [proposal, ack, rest, onPublished]);

  // Run now: launch the just-published revision with the prefilled
  // params form, bound to the conversation's workspace, and watch
  // the snapshot until it settles (viewer + result below).
  const runNow = useCallback(async () => {
    if (!proposal?.workflow_template_id) return;
    const specs: WorkflowParamSpec[] = proposal.definition?.params ?? [];
    const coerced = coerceParams(specs, runParamValues);
    if (!coerced.ok) {
      setError(coerced.error);
      return;
    }
    setRunBusy(true);
    setError("");
    try {
      const res = await rest("/workflow-runs", {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          conversation_id: conversationId,
          template_id: proposal.workflow_template_id,
          ...(proposal.workflow_template_revision_id
            ? { template_revision_id: proposal.workflow_template_revision_id }
            : {}),
          params: coerced.params,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Workflow launch failed (${res.status})`));
        return;
      }
      const runId = body.workflow_run_id;
      setRun(body);
      onRunLaunched?.(runId);
      const generation = ++watchRef.current;
      // Transient poll failures (e.g. database locked under
      // concurrent writes) retry instead of abandoning the watch.
      let failures = 0;
      for (;;) {
        const snapRes = await rest(`/workflow-runs/${runId}`)
          .catch(() => null);
        if (!snapRes?.ok) {
          if (snapRes?.status === 404 || ++failures > 75) {
            setError(formatWorkflowError(
              snapRes ? await snapRes.json().catch(() => null) : null,
              `Run status failed (${snapRes?.status ?? "network"})`));
            return;
          }
          await new Promise((resolve) => setTimeout(resolve, 400));
          continue;
        }
        failures = 0;
        const snapshot = await snapRes.json();
        if (watchRef.current !== generation) return;
        setRun(snapshot);
        if (["completed", "failed", "cancelled", "needs_reconciliation"]
            .includes(snapshot.status)) return;
        await new Promise((resolve) => setTimeout(resolve, 400));
      }
    } catch (e: any) {
      setError(`Workflow launch failed: ${e?.message ?? e}`);
    } finally {
      setRunBusy(false);
    }
  }, [proposal, runParamValues, rest, conversationId, workspaceId, onRunLaunched]);

  // Dry run (Wave B): execute the proposal (validated or
  // published) in an isolated sandbox snapshot; external/agent
  // effects are mocked/recorded, never executed. Works before
  // publish — publishing is not required and never happens here.
  const dryRunProposal = useCallback(async () => {
    if (!proposal?.id) return;
    const specs: WorkflowParamSpec[] = proposal.definition?.params ?? [];
    const coerced = coerceParams(specs, runParamValues);
    if (!coerced.ok) {
      setError(coerced.error);
      return;
    }
    setDryBusy(true);
    setError("");
    try {
      const res = await rest(`/workflow-proposals/${proposal.id}/dry-run`, {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          params: coerced.params,
          agent_task_policy: agentPolicy,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Dry run failed (${res.status})`));
        return;
      }
      setDry(body);
      if (body.workflow_run_id) {
        (onDryRunLaunched ?? onRunLaunched)?.(body.workflow_run_id);
      }
      setNotice("Dry-running in a sandbox — steps and output appear "
        + "in the chat; the original workspace is untouched.");
      for (;;) {
        const snapRes = await rest(`/workflow-dry-runs/${body.id}`)
          .catch(() => null);
        if (!snapRes?.ok) return;
        const snapshot = await snapRes.json();
        setDry(snapshot);
        if (["completed", "failed", "cancelled"].includes(snapshot.status)) {
          return;
        }
        await new Promise((resolve) => setTimeout(resolve, 400));
      }
    } catch (e: any) {
      setError(`Dry run failed: ${e?.message ?? e}`);
    } finally {
      setDryBusy(false);
    }
  }, [proposal, runParamValues, agentPolicy, rest, workspaceId,
    onRunLaunched, onDryRunLaunched]);

  // Autonomous conversion (Wave C): convert -> dry-run same
  // pinned input -> exact/fuzzy compare vs the source chat ->
  // bounded repair -> publish ONLY on equivalence pass. Progress
  // steps land in the chat; evidence renders below.
  const autonomousConvert = useCallback(async () => {
    if (!proposal?.id) return;
    const specs: WorkflowParamSpec[] = proposal.definition?.params ?? [];
    const coerced = coerceParams(specs, runParamValues);
    if (!coerced.ok) {
      setError(coerced.error);
      return;
    }
    setAutoBusy(true);
    setError("");
    try {
      const res = await rest(
        `/workflow-proposals/${proposal.id}/autonomous-convert`, {
          method: "POST",
          body: JSON.stringify({
            params: coerced.params,
            agent_task_policy: agentPolicy,
            max_iterations: autoIterations,
            judge_threshold: autoThreshold,
            acknowledge_review_flags: autoAck,
            ...(autoProfile ? { profile_id: autoProfile } : {}),
            ...(workspaceId ? { workspace_id: workspaceId } : {}),
          }),
        });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Autonomous conversion failed (${res.status})`));
        return;
      }
      setAuto(body);
      onAutonomousLaunched?.(body.id);
      setNotice("Autonomous conversion running — convert, dry-run, "
        + "compare, repair steps appear in the chat; publish happens "
        + "only on an equivalence pass.");
      for (;;) {
        const snapRes = await rest(
          `/workflow-autonomous-conversions/${body.id}`)
          .catch(() => null);
        if (!snapRes?.ok) return;
        const snapshot = await snapRes.json();
        setAuto(snapshot);
        if (["published", "verified", "failed", "inconclusive"]
            .includes(snapshot.status)) {
          if (snapshot.status === "published"
              && snapshot.result?.proposal) {
            setProposal(snapshot.result.proposal);
            onPublished?.();
          }
          setNotice(autonomousSummary(snapshot));
          return;
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
    } catch (e: any) {
      setError(`Autonomous conversion failed: ${e?.message ?? e}`);
    } finally {
      setAutoBusy(false);
    }
  }, [proposal, runParamValues, agentPolicy, autoIterations,
      autoThreshold, autoAck, autoProfile, rest, workspaceId,
      onPublished, onAutonomousLaunched]);

  const flags = proposalReviewFlags(proposal);
  const runSpecs: WorkflowParamSpec[] = proposal?.definition?.params ?? [];
  const resultText = workflowRunResultText(run);
  // Busy/notice/error feedback beside the action buttons (never
  // only at the panel bottom, below the fold).
  const feedback = (
    <div ref={feedbackRef} data-slot="workflow-convert-feedback"
      aria-live="polite">
      {busy ? (
        <p className="hint" role="status" data-slot="workflow-convert-busy">
          {busyAction === "revise" ? "Revising proposal…"
            : busyAction === "publish" ? "Publishing…"
            : "Proposing workflow…"}
        </p>
      ) : null}
      {notice && !busy ? (
        <p className="hint" role="status"
          data-slot="workflow-convert-notice">{notice}</p>
      ) : null}
      {error ? (
        <p className="rx-error" role="alert"
          data-slot="workflow-convert-error">{error}</p>
      ) : null}
    </div>
  );
  return (
    <div className="rx-wf-convert-panel" data-slot="workflow-convert"
      aria-label="Create workflow from this conversation">
      <p className="rx-wf-convert-head">
        <WandSparkles size={14} /> <strong>Conversion</strong>
        <span className="hint"> proposal mode — graph in the main
          canvas, readonly until published</span>
      </p>
      {quick && !manual ? (
        <div data-slot="workflow-quick-convert">
          <p className="hint">
            <strong>Convert to workflow</strong> — one click proposed a
            workflow from your latest prompt
            {quickPrompt ? <>: “{messageExcerpt(quickPrompt)}”</> : null}.
            Review the graph, inferred parameters and side-effect
            classifications, then Publish and Run now. Nothing runs
            until you publish.
          </p>
          <button type="button" className="btn btn-ghost"
            onClick={() => setManual(true)}>
            Choose scope manually…
          </button>
          {feedback}
        </div>
      ) : (
        <p className="hint">
          Convert an explicit slice of this conversation into a reviewed,
          non-executable proposal. Tool calls become agent transitions with
          provenance; nothing runs until you publish an immutable revision.
        </p>
      )}
      {manual ? (<>
      <label className="field">
        <span>Source scope</span>
        <select value={kind} aria-label="Conversion scope"
          onChange={(e) => setKind(e.target.value as ConversionScopeKind)}>
          <option value="prompt_unit">Prompt unit (one prompt + its replies)</option>
          <option value="branch">Branch (all messages on a branch)</option>
          <option value="selected">Selected messages / parts</option>
        </select>
      </label>
      {kind === "prompt_unit" ? (
        <label className="field">
          <span>User prompt</span>
          <select value={promptMessageId} aria-label="Prompt message"
            onChange={(e) => setPromptMessageId(e.target.value)}>
            {messages.filter((m) => m.role === "user").map((m) => (
              <option key={m.id} value={m.id}>
                #{m.sequence} {messageExcerpt(m)}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {kind === "branch" ? (
        <label className="field">
          <span>Branch</span>
          <select value={branchId} aria-label="Branch"
            onChange={(e) => setBranchId(e.target.value)}>
            <option value="">Active / main</option>
            {branches.map((b) => (
              <option key={b} value={b}>{b}</option>
            ))}
          </select>
        </label>
      ) : null}
      {kind === "selected" ? (
        <div data-slot="workflow-convert-selection">
          {messages.map((m) => (
            <div key={m.id}>
              <label className="hint">
                <input type="checkbox"
                  aria-label={`Select message ${m.id}`}
                  checked={selectedMessages.includes(m.id)}
                  onChange={() => toggle(selectedMessages, setSelectedMessages, m.id)} />
                {" "}#{m.sequence} {m.role}: {messageExcerpt(m)}
              </label>
              {selectedMessages.includes(m.id)
                ? (m.parts_json ?? []).map((part: any, index: number) => (
                  <label key={index} className="hint" style={{ display: "block", marginLeft: 24 }}>
                    <input type="checkbox"
                      aria-label={`Select part ${index} of ${m.id}`}
                      checked={selectedParts.includes(`${m.id}#${index}`)}
                      onChange={() => toggle(selectedParts, setSelectedParts, `${m.id}#${index}`)} />
                    {" "}part {index}: {part.type}
                    {part.toolName ? ` (${part.toolName})` : ""}
                  </label>
                ))
                : null}
            </div>
          ))}
          <p className="hint">
            With no parts checked, whole messages are converted; checking
            parts converts exactly those parts.
          </p>
        </div>
      ) : null}
      <label className="field">
        <span>Workflow name</span>
        <input value={name} aria-label="Converted workflow name"
          onChange={(e) => setName(e.target.value)}
          placeholder="Workflow from conversation" />
      </label>
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
        <button type="button" className="btn btn-primary" disabled={busy}
          aria-busy={busyAction === "propose"}
          onClick={() => void propose(false)}>
          {busyAction === "propose" ? "Proposing…" : "Propose workflow"}
        </button>
        {proposal && proposal.status !== "published" ? (
          <button type="button" className="btn btn-ghost" disabled={busy}
            aria-busy={busyAction === "revise"}
            onClick={() => void propose(true)}>
            {busyAction === "revise" ? "Revising…" : "Revise proposal"}
          </button>
        ) : null}
      </div>
      {feedback}
      </>) : null}
      <ProposalReview proposal={proposal} />
      <details className="rx-advanced" data-slot="workflow-llm-draft">
        <summary>Advanced: converted template JSON</summary>
        <p className="hint">
          This is the workflow template JSON inferred/converted from
          the chat above — edit it to adjust the net, then
          Re-validate. You can also paste a template JSON proposed
          by an LLM here instead; either way it is untrusted and
          validated server-side before anything can publish or run.
          (Plain template import lives under Import workflow JSON.)
        </p>
        <CodeEditor value={llmDraftText} language="json" rows={12}
          ariaLabel="LLM draft JSON"
          placeholder='{"definition": {...}, "transition_provenance": [...]}'
          onChange={(v) => {
            // Prefill sync is not a user edit (see
            // isPrefilledDraftText); only real edits mark dirty.
            llmDraftDirtyRef.current = !isPrefilledDraftText(proposal, v);
            setLlmDraftText(v);
          }} />
        <button type="button" className="btn btn-ghost" disabled={busy}
          onClick={() => void propose(!!proposal?.id)}>
          {busy ? "Validating…" : "Re-validate edited JSON"}
        </button>
      </details>
      {proposal?.status === "validated" ? (
        <>
          {flags.length ? (
            <label className="hint">
              <input type="checkbox" aria-label="Acknowledge review flags"
                checked={ack} onChange={(e) => setAck(e.target.checked)} />
              {" "}I reviewed the flagged transitions and their
              side-effect classifications
            </label>
          ) : null}
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap",
            alignItems: "center" }}>
            <button type="button" className="btn btn-primary"
              disabled={busy || (flags.length > 0 && !ack)}
              aria-busy={busyAction === "publish"}
              onClick={() => void publish()}>
              {busyAction === "publish" ? "Publishing…"
                : quick && !manual ? "Publish" : "Publish immutable revision"}
            </button>
            <button type="button" className="btn btn-ghost"
              data-slot="workflow-proposal-dry-run"
              disabled={dryBusy}
              title="Execute in an isolated sandbox snapshot; external and agent effects are mocked/recorded, never executed"
              onClick={() => void dryRunProposal()}>
              <FlaskConical size={14} />
              {dryBusy ? "Dry-running…" : "Dry run"}
            </button>
            <label className="hint">
              Agent tasks{" "}
              <select aria-label="Dry run agent task policy"
                value={agentPolicy}
                onChange={(e) => setAgentPolicy(
                  e.target.value as "mock" | "readonly")}>
                <option value="mock">mock / recorded</option>
                <option value="readonly">readonly tools only</option>
              </select>
            </label>
          </div>
          <p className="hint">
            Dry run executes this proposal in a sandbox snapshot of the
            bound workspace before you publish — writes land in the
            sandbox, external/agent effects are mocked or replayed
            from the source chat.
          </p>
          <div data-slot="workflow-autonomous-controls"
            style={{ display: "flex", gap: 8, flexWrap: "wrap",
              alignItems: "center" }}>
            <button type="button" className="btn btn-primary"
              data-slot="workflow-autonomous-convert"
              disabled={autoBusy}
              title="Dry-run the same input, compare with the source chat (exact for deterministic, LLM-judge for agent output), repair within bounds, publish only on equivalence pass"
              onClick={() => void autonomousConvert()}>
              <ShieldCheck size={14} />
              {autoBusy ? "Verifying…" : "Verify & publish"}
            </button>
            <label className="hint">
              Judge/reviser{" "}
              <select aria-label="Autonomous judge profile"
                value={autoProfile}
                onChange={(e) => setAutoProfile(e.target.value)}>
                <option value="">none (exact only)</option>
                {llmProfiles.map((profile: any) => (
                  <option key={profile.id} value={profile.id}>
                    {profile.name ?? profile.id}
                    {profile.llm_model ? ` (${profile.llm_model})` : ""}
                  </option>
                ))}
              </select>
            </label>
            <label className="hint">
              Repairs{" "}
              <input type="number" min={0} max={5} step={1}
                aria-label="Max repair iterations"
                style={{ width: 52 }}
                value={autoIterations}
                onChange={(e) => setAutoIterations(
                  Math.max(0, Math.min(5, Number(e.target.value) || 0)))} />
            </label>
            <label className="hint">
              Judge ≥{" "}
              <input type="number" min={0} max={1} step={0.05}
                aria-label="Judge threshold"
                style={{ width: 64 }}
                value={autoThreshold}
                onChange={(e) => setAutoThreshold(
                  Math.max(0, Math.min(1, Number(e.target.value) || 0)))} />
            </label>
            <label className="hint">
              <input type="checkbox"
                aria-label="Ack review flags on autonomous publish"
                checked={autoAck}
                onChange={(e) => setAutoAck(e.target.checked)} />
              {" "}ack review flags on publish
            </label>
          </div>
          <p className="hint" data-slot="workflow-autonomous-note">
            Verify &amp; publish dry-runs this proposal on the same
            input, compares the output with the source chat (exact
            for deterministic steps, LLM-judge for agent output),
            repairs within the bound, and publishes only on an
            equivalence pass. Mocked steps are not proven and block
            autonomous publish; manual Publish above remains
            available but warns without an equivalence pass.
          </p>
        </>
      ) : null}
      {dry ? <DryRunPanel dry={dry} /> : null}
      {auto ? <AutonomousPanel record={auto} /> : null}
      {proposal?.status === "published" ? (
        <div data-slot="workflow-run-now">
          <p className="hint">
            <strong>Run now</strong> — parameters prefilled from the
            inferred defaults; the run is bound to{" "}
            {workspaceId
              ? <>workspace <code>{workspaceId}</code></>
              : "this conversation's bound workspace (server default if none)"}.
          </p>
          {runSpecs.map((spec) => (
            <label className="field" key={spec.name}>
              <span>
                {spec.name} ({spec.type}{spec.required ? ", required" : ""})
                {spec.description ? ` — ${spec.description}` : ""}
              </span>
              <input
                value={runParamValues[spec.name] ?? ""}
                aria-label={`Run parameter ${spec.name}`}
                placeholder={spec.type === "secret_ref"
                  ? "secret reference (never plaintext)"
                  : spec.default !== undefined
                    ? `default: ${JSON.stringify(spec.default)}`
                    : ""}
                onChange={(e) => setRunParamValues((prev) => ({
                  ...prev, [spec.name]: e.target.value,
                }))}
              />
            </label>
          ))}
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap",
            alignItems: "center" }}>
            <button type="button" className="btn btn-primary"
              disabled={runBusy} onClick={() => void runNow()}>
              {runBusy ? "Running…" : "Run now"}
            </button>
            <button type="button" className="btn btn-ghost"
              data-slot="workflow-proposal-dry-run"
              disabled={dryBusy}
              title="Execute in an isolated sandbox snapshot; external and agent effects are mocked/recorded, never executed"
              onClick={() => void dryRunProposal()}>
              <FlaskConical size={14} />
              {dryBusy ? "Dry-running…" : "Dry run"}
            </button>
            <label className="hint">
              Agent tasks{" "}
              <select aria-label="Dry run agent task policy"
                value={agentPolicy}
                onChange={(e) => setAgentPolicy(
                  e.target.value as "mock" | "readonly")}>
                <option value="mock">mock / recorded</option>
                <option value="readonly">readonly tools only</option>
              </select>
            </label>
          </div>
          {run ? (
            <>
              <p className="hint" role="status"
                data-slot="workflow-run-now-status">
                Run {run.workflow_run_id} · {run.status}
                {workflowRunFailureText(run)
                  ? ` · ${workflowRunFailureText(run)}` : ""}
              </p>
              {resultText ? (
                <pre className="rx-workflow-result" role="status"
                  data-slot="workflow-run-result">{resultText}</pre>
              ) : null}
            </>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

const TERMINAL = ["completed", "failed", "cancelled"];


/** Unknown measurements render as "unknown", never zero (R3-R5). */
export function fmtUnknown(value: unknown, suffix = ""): string {
  return value === null || value === undefined ? "unknown" : `${value}${suffix}`;
}

export function fmtBytes(value: unknown): string {
  if (typeof value !== "number") return "unknown";
  if (value >= 1024 ** 3) return `${(value / 1024 ** 3).toFixed(2)} GiB`;
  if (value >= 1024 ** 2) return `${(value / 1024 ** 2).toFixed(1)} MiB`;
  if (value >= 1024) return `${(value / 1024).toFixed(1)} KiB`;
  return `${value} B`;
}

export function fmtMs(value: unknown): string {
  if (typeof value !== "number") return "unknown";
  return value >= 1000 ? `${(value / 1000).toFixed(2)} s` : `${value} ms`;
}

/** One-line admission summary for a persisted decision row. */
export function admissionSummary(decision: any): string {
  const reasons = (decision?.reasons_json ?? [])
    .map((r: any) => r.code)
    .join(", ");
  const override = decision?.override_reason
    ? ` · override: ${decision.override_reason}`
    : "";
  return `${decision?.transition_key ?? "preflight"}: ${decision?.outcome}`
    + (reasons ? ` (${reasons})` : "") + override;
}

/**
 * Usage / timing / resource / admission telemetry for one run
 * (Waves R3-R5). Snapshot records are shown as latest occupancy,
 * never summed; unknown values stay "unknown".
 */
export function WorkflowTelemetryPanel({ rest, run, onChanged }: {
  rest: RestFn;
  run: any;
  onChanged?: () => void;
}) {
  const [error, setError] = useState("");
  const usage = run?.usage?.stats ?? run?.usage ?? {};
  const snapshot = usage.latest_snapshot ?? null;
  const timing = run?.timing ?? {};
  const resources = run?.resources ?? {};
  const scope = (name: string) =>
    (resources.scopes ?? []).find((entry: any) => entry.scope === name);
  const decisions: any[] = run?.admission_decisions ?? [];

  const override = async (decision: any) => {
    const reason = window.prompt(
      "Override reason (recorded in the audit trail):", "");
    if (!reason?.trim()) return;
    const res = await rest(
      `/workflow-runs/${run.workflow_run_id}/admission/${decision.id}/override`,
      { method: "POST", body: JSON.stringify({ reason: reason.trim() }) });
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Override failed (${res.status})`));
      return;
    }
    onChanged?.();
  };

  const exportRun = async () => {
    const res = await rest(`/workflow-runs/${run.workflow_run_id}/export`);
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Export failed (${res.status})`));
      return;
    }
    const blob = new Blob([JSON.stringify(await res.json(), null, 2)],
      { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `raxor-workflow-run-${run.workflow_run_id}.json`;
    link.click();
    URL.revokeObjectURL(url);
  };

  return (
    <section aria-label="Workflow telemetry" data-slot="workflow-telemetry"
      style={{ display: "grid", gap: 6, fontSize: 13 }}>
      <h4 className="rx-section-title">Usage · timing · resources · admission</h4>
      <p className="hint" data-slot="workflow-usage" style={{ margin: 0 }}>
        Usage: input {fmtUnknown(usage.input_tokens)} · output{" "}
        {fmtUnknown(usage.output_tokens)} · cached{" "}
        {fmtUnknown(usage.cached_tokens)} · delta records{" "}
        {fmtUnknown(usage.delta_request_count)} · snapshots{" "}
        {fmtUnknown(usage.snapshot_count)} · completeness{" "}
        {usage.completeness ?? "unknown"}
        {snapshot
          ? ` · latest context ${fmtUnknown(snapshot.context_used_tokens)}`
            + `/${fmtUnknown(snapshot.context_size_tokens)}`
            + ` (${snapshot.provider_id ?? "unknown provider"}`
            + `/${snapshot.model ?? "unknown model"})`
          : " · no context snapshot"}
      </p>
      <p className="hint" data-slot="workflow-timing" style={{ margin: 0 }}>
        Timing: queue {fmtMs(timing.queue_wait_ms)} · approval{" "}
        {fmtMs(timing.approval_wait_ms)} · retry{" "}
        {fmtMs(timing.retry_delay_ms)} · wall {fmtMs(timing.wall_ms)}
        {" "}· active (overlap-aware) {fmtMs(timing.active_execution_ms)}
        {" "}· total work {fmtMs(timing.total_work_ms)}
        {" "}· critical path {fmtMs(timing.critical_path_ms)}
        {timing.critical_path_estimated ? " (estimated)" : ""}
        {" "}· {timing.provenance ?? "unknown provenance"}
        {timing.quality ? ` · ${timing.quality}` : ""}
      </p>
      <p className="hint" data-slot="workflow-resources" style={{ margin: 0 }}>
        Resources: child task peak RSS{" "}
        {fmtBytes(scope("child_pid_tree")?.peak_rss_bytes)}
        {" "}· server peak RSS {fmtBytes(scope("server_process")?.peak_rss_bytes)}
        {" "}· host available{" "}
        {fmtBytes(scope("host_system")?.latest_system_available_memory_bytes)}
        {" "}· GPU/VRAM unknown · samples {fmtUnknown(resources.raw_samples)}
      </p>
      {decisions.length ? (
        <ul data-slot="workflow-admission"
          style={{ margin: 0, paddingLeft: 18 }}>
          {decisions.map((decision) => (
            <li key={decision.id}>
              Admission {admissionSummary(decision)}
              {decision.outcome === "require_user_decision"
                && decision.overridable && !decision.override_reason ? (
                  <button type="button" className="btn btn-ghost"
                    style={{ marginLeft: 8 }}
                    onClick={() => void override(decision)}>
                    Override…
                  </button>
                ) : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="hint" style={{ margin: 0 }}>
          Admission: no resource declarations on this template.
        </p>
      )}
      <div>
        <button type="button" className="btn btn-ghost"
          onClick={() => void exportRun()}>
          Export run JSON
        </button>
      </div>
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </section>
  );
}

/**
 * Diagram-centric workflow editor (redesign 2026-12-25, after
 * tracodict/goflow-style Petri tooling): the net fills the dialog,
 * actions are tiny icon buttons with tooltips, and everything
 * textual — handler args, guard, script source, parameters,
 * variables, color sets — lives in a collapsible inspector side
 * panel. A transition box shows only its key, an icon, and the
 * handler key; never script/args. Run / publish / import are
 * small overlay dialogs over the canvas; conversion is a
 * proposal mode: Conversion panel in the inspector, proposal
 * graph in this same canvas as a readonly review.
 *
 * The draft is a plain template definition (server re-validates on
 * publish). Color sets are the distinct `color_set` values on
 * places (the schema has no top-level color_sets list; renaming a
 * set rewrites its places). Variables are derived: declared params
 * plus every JSON Pointer referenced by args/guard/mappings.
 */

export type EditorSelection =
  | { kind: "place"; key: string }
  | { kind: "transition"; key: string }
  | { kind: "arc"; from: string; to: string }
  | null;

const cloneDef = (def: any): any => JSON.parse(JSON.stringify(def ?? {}));

export function emptyDefinition(): any {
  return {
    schema_version: "raxor.workflow-template.v1",
    params: [],
    places: [{ key: "start", is_start: true }, { key: "done", is_end: true }],
    transitions: [{ key: "step", handler_key: "builtin.map", args: {} }],
    arcs: [
      { from: "start", to: "step" },
      { from: "step", to: "done" },
    ],
  };
}

const uniqueKey = (def: any, base: string): string => {
  const taken = new Set([
    ...(def.places ?? []).map((p: any) => p.key),
    ...(def.transitions ?? []).map((t: any) => t.key),
  ]);
  if (!taken.has(base)) return base;
  for (let i = 2; ; i++) if (!taken.has(`${base}_${i}`)) return `${base}_${i}`;
};

export function editorAddPlace(def: any): { def: any; key: string } {
  const next = cloneDef(def);
  const key = uniqueKey(next, "place");
  next.places = [...(next.places ?? []), { key }];
  return { def: next, key };
}

export function editorAddTransition(def: any): { def: any; key: string } {
  const next = cloneDef(def);
  const key = uniqueKey(next, "transition");
  next.transitions = [...(next.transitions ?? []),
    { key, handler_key: "builtin.map", args: {} }];
  return { def: next, key };
}

/** Arcs are bipartite: place<->transition only, no duplicates. */
export function editorConnect(
  def: any, from: string, to: string,
): { ok: true; def: any } | { ok: false; error: string } {
  const places = new Set((def.places ?? []).map((p: any) => p.key));
  const transitions = new Set((def.transitions ?? []).map((t: any) => t.key));
  const bipartite = (places.has(from) && transitions.has(to))
    || (transitions.has(from) && places.has(to));
  if (!bipartite) {
    return { ok: false, error: "Arcs connect a place to a transition" };
  }
  if ((def.arcs ?? []).some((a: any) => a.from === from && a.to === to)) {
    return { ok: false, error: `Arc ${from} → ${to} already exists` };
  }
  const next = cloneDef(def);
  next.arcs = [...(next.arcs ?? []), { from, to }];
  return { ok: true, def: next };
}

export function editorDeleteSelection(def: any, sel: EditorSelection): any {
  if (!sel) return def;
  const next = cloneDef(def);
  if (sel.kind === "arc") {
    next.arcs = (next.arcs ?? []).filter(
      (a: any) => !(a.from === sel.from && a.to === sel.to));
    return next;
  }
  if (sel.kind === "place") {
    next.places = (next.places ?? []).filter((p: any) => p.key !== sel.key);
  } else {
    next.transitions = (next.transitions ?? [])
      .filter((t: any) => t.key !== sel.key);
  }
  next.arcs = (next.arcs ?? []).filter(
    (a: any) => a.from !== sel.key && a.to !== sel.key);
  return next;
}

/** Rename a place/transition key, rewriting arcs + error_place. */
export function editorRenameNode(
  def: any, kind: "place" | "transition", from: string, to: string,
): { ok: true; def: any } | { ok: false; error: string } {
  const key = to.trim();
  if (!key) return { ok: false, error: "Key must not be empty" };
  if (key === from) return { ok: true, def };
  const taken = new Set([
    ...(def.places ?? []).map((p: any) => p.key),
    ...(def.transitions ?? []).map((t: any) => t.key),
  ]);
  if (taken.has(key)) return { ok: false, error: `Key ${key} is taken` };
  const next = cloneDef(def);
  const list = kind === "place" ? next.places : next.transitions;
  for (const item of list ?? []) if (item.key === from) item.key = key;
  for (const arc of next.arcs ?? []) {
    if (arc.from === from) arc.from = key;
    if (arc.to === from) arc.to = key;
  }
  for (const t of next.transitions ?? []) {
    if (t.error_place === from) t.error_place = key;
  }
  return { ok: true, def: next };
}

export interface ColorSetInfo { name: string; places: string[] }

export function colorSetsOf(def: any, extra: string[] = []): ColorSetInfo[] {
  const byName = new Map<string, string[]>();
  for (const name of extra) if (name) byName.set(name, []);
  for (const place of def?.places ?? []) {
    if (!place.color_set) continue;
    byName.set(place.color_set,
      [...(byName.get(place.color_set) ?? []), place.key]);
  }
  return [...byName.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([name, places]) => ({ name, places }));
}

export function editorRenameColorSet(def: any, from: string, to: string): any {
  const name = to.trim();
  if (!name || name === from) return def;
  const next = cloneDef(def);
  for (const place of next.places ?? []) {
    if (place.color_set === from) place.color_set = name;
  }
  return next;
}

/** Stable hue per color set so colored tokens read at a glance. */
export function colorSetHue(name: string): number {
  let hash = 0;
  for (const ch of name) hash = (hash * 31 + ch.charCodeAt(0)) % 360;
  return hash;
}

export interface WorkflowVariable { pointer: string; origin: string }

/** Declared params + JSON Pointers referenced by args/guard/mappings. */
export function workflowVariables(def: any): WorkflowVariable[] {
  const seen = new Map<string, string>();
  const add = (pointer: string, origin: string) => {
    if (pointer && !seen.has(pointer)) seen.set(pointer, origin);
  };
  for (const param of def?.params ?? []) {
    add(`/params/${param.name}`, "parameter");
  }
  const walk = (value: any, origin: string) => {
    if (typeof value === "string") {
      if (value.startsWith("/") && value.length > 1) add(value, origin);
    } else if (Array.isArray(value)) {
      value.forEach((v) => walk(v, origin));
    } else if (value && typeof value === "object") {
      if (typeof value.path === "string") add(value.path, origin);
      Object.values(value).forEach((v) => walk(v, origin));
    }
  };
  for (const t of def?.transitions ?? []) {
    walk(t.args, `${t.key} args`);
    walk(t.guard, `${t.key} guard`);
    for (const m of t.output_mappings ?? []) {
      if (m.from) add(m.from, `${t.key} mapping`);
      if (m.to) add(m.to, `${t.key} output`);
    }
  }
  return [...seen.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([pointer, origin]) => ({ pointer, origin }));
}

export type HandlerIconKind = "script" | "agent" | "builtin";

export function handlerIconKind(handlerKey: unknown): HandlerIconKind {
  if (typeof handlerKey === "string"
      && (handlerKey === "raxor.agent_task"
        || handlerKey === "raxor.subagent_dispatch")) return "agent";
  return isScriptHandlerKey(handlerKey) ? "script" : "builtin";
}

/** Split a script handler key into registry namespace + name
 *  (last segment is the name; the rest is the namespace). */
export function splitHandlerKey(
  key: string,
): { namespace: string; name: string } | null {
  const dot = key.lastIndexOf(".");
  if (dot <= 0 || dot === key.length - 1) return null;
  return { namespace: key.slice(0, dot), name: key.slice(dot + 1) };
}

function IconBtn({ label, onClick, disabled, pressed, children }: {
  label: string;
  onClick: () => void;
  disabled?: boolean;
  pressed?: boolean;
  children: React.ReactNode;
}) {
  return (
    <button type="button" className="rx-wf-icon-btn" title={label}
      aria-label={label} aria-pressed={pressed} disabled={disabled}
      onClick={onClick}>
      {children}
    </button>
  );
}

function JsonField({ label, value, rows = 4, onApply }: {
  label: string;
  value: unknown;
  rows?: number;
  onApply: (value: any) => void;
}) {
  const [text, setText] = useState(() => JSON.stringify(value ?? {}, null, 2));
  const [error, setError] = useState("");
  return (
    <label className="field">
      <span>{label}</span>
      <CodeEditor value={text} language="json" rows={rows}
        ariaLabel={label}
        onChange={setText}
        onBlur={() => {
          try {
            onApply(JSON.parse(text || "{}"));
            setError("");
          } catch (e: any) {
            setError(`Invalid JSON: ${e?.message ?? e}`);
          }
        }} />
      {error ? <span className="rx-error" role="alert">{error}</span> : null}
    </label>
  );
}

type EditorOverlay = "run" | "dry-run" | "publish" | "import"
  | "rename" | "archive" | "archived" | null;

export function WorkflowLaunchPanel({ rest, conversationId, workspaceId,
  initialTab = "run", quickConvert = false, onRunLaunched,
  onDryRunLaunched, onAutonomousLaunched, onTemplatesChanged }: {
  rest: RestFn;
  conversationId: string;
  workspaceId?: string;
  initialTab?: "run" | "create" | "convert";
  /** Open in proposal mode, one-click quick convert. */
  quickConvert?: boolean;
  /** Run launched: host presents it in the chat body and may
   *  close this dialog (diagram/inspector only). */
  onRunLaunched?: (workflowRunId: string) => void;
  /** Dry run launched: keep dialog open (inspector panel). */
  onDryRunLaunched?: (workflowRunId: string) => void;
  /** Autonomous conversion launched: refresh chat steps. */
  onAutonomousLaunched?: (autonomousId: string) => void;
  /** Template list refreshed after publish/rename/archive/import:
   *  host refetches the `/r` slash menu so it never shows a stale
   *  name or misses a just-published workflow. */
  onTemplatesChanged?: () => void;
}) {
  // Ref-held so an inline host callback cannot retrigger the
  // refresh effect (refresh -> notify -> host render -> refresh).
  const onTemplatesChangedRef = useRef(onTemplatesChanged);
  onTemplatesChangedRef.current = onTemplatesChanged;
  const [templates, setTemplates] = useState<WorkflowTemplate[]>([]);
  // Templates archived in this session, kept locally so the
  // unarchive path survives even if the list endpoint does not
  // return archived rows (it filters them out server-side unless
  // `include_archived` is honoured).
  const [archivedLocal, setArchivedLocal] =
    useState<WorkflowTemplate[]>([]);
  const [selectedId, setSelectedId] = useState("");
  const [draft, setDraft] = useState<any>(() => cloneDef(SAMPLE_TEMPLATE));
  const [draftName, setDraftName] = useState("");
  const [draftOrigin, setDraftOrigin] = useState<DraftOrigin | null>(null);
  const [renameName, setRenameName] = useState("");
  const [dirty, setDirty] = useState(false);
  const [selection, setSelection] = useState<EditorSelection>(null);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [overlay, setOverlay] = useState<EditorOverlay>(null);
  // Proposal mode (conversion redesign): the inspector switches to
  // the Conversion panel and the proposal definition renders in
  // the MAIN canvas as a readonly review — no separate overlay
  // card with its own diagram. The template draft underneath is
  // untouched; exiting returns to it.
  const [proposalMode, setProposalMode] = useState(initialTab === "convert");
  const [convertMounted, setConvertMounted] =
    useState(initialTab === "convert");
  const [proposal, setProposal] = useState<any>(null);
  const [positions, setPositions] =
    useState<Record<string, { x: number; y: number }>>({});
  const [loadNonce, setLoadNonce] = useState(0);
  const [extraColorSets, setExtraColorSets] = useState<string[]>([]);
  const [handlers, setHandlers] = useState<HandlerSummary[]>([]);
  const [paramValues, setParamValues] = useState<Record<string, string>>({});
  const [importName, setImportName] = useState("");
  const [importText, setImportText] = useState(
    () => JSON.stringify(SAMPLE_TEMPLATE, null, 2));
  const [run, setRun] = useState<any>(null);
  const [events, setEvents] = useState<string[]>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const watchRef = useRef(0);
  const initialLoadRef = useRef(false);

  const [dryPolicy, setDryPolicy] =
    useState<"mock" | "readonly">("mock");
  // RSI R2 static analysis of the canvas net (draft or proposal),
  // debounced; finding clicks highlight nodes on the diagram.
  const [analysis, setAnalysis] = useState<AnalysisReport | null>(null);
  const [analysisError, setAnalysisError] = useState("");
  const [analysisBusy, setAnalysisBusy] = useState(false);
  const [highlighted, setHighlighted] = useState<ReadonlySet<string>>(
    new Set());
  // RSI Wave 2 DSL editor: second view of the same draft IR.
  // Server checks/compiles (POST /workflows/dsl/check); the client
  // never validates DSL itself. Diagram edits after the DSL was
  // loaded mark the text stale instead of silently overwriting
  // either side (lossy sync is labelled, RSI-PLAN §4).
  const [dslView, setDslView] =
    useState<"diagram" | "split" | "dsl">("diagram");
  const [dslSource, setDslSource] = useState<string | null>(null);
  const [dslDiagnostics, setDslDiagnostics] =
    useState<DslDiagnostic[]>([]);
  const [dslSpans, setDslSpans] = useState<DslSpan[]>([]);
  const [dslContracts, setDslContracts] = useState<any[]>([]);
  const [dslLossy, setDslLossy] = useState<string[]>([]);
  const [dslStale, setDslStale] = useState(false);
  const [dslBusy, setDslBusy] = useState(false);
  const [dslError, setDslError] = useState("");
  const [dslChecked, setDslChecked] = useState<DslCheckResult | null>(null);
  const dslAppliedDefRef = useRef<string | null>(null);
  const dslStaleRef = useRef(false);
  dslStaleRef.current = dslStale;
  const dslCheckSeqRef = useRef(0);
  // Only user-edited DSL applies to the diagram: merely opening
  // the panel (decompile + check) must not dirty/rename the draft
  // with compiler-normalised defaults.
  const dslEditedRef = useRef(false);
  // Archived templates never appear in the dropdown/selection;
  // they are only listed in the archived overlay for unarchiving.
  const allTemplates = useMemo(() => {
    const byId = new Map(templates.map((t) => [t.id, t]));
    for (const t of archivedLocal) {
      if (!byId.has(t.id)) byId.set(t.id, t);
    }
    return [...byId.values()];
  }, [templates, archivedLocal]);
  const visible = useMemo(
    () => visibleTemplates(allTemplates), [allTemplates]);
  const archivedTemplates = useMemo(
    () => allTemplates.filter(
      (t) => isArchivedTemplate(t) && !isSystemTemplate(t)),
    [allTemplates]);
  const selected = visible.find((t) => t.id === selectedId)
    ?? visible.find((t) => t.latest_published_revision)
    ?? visible[0];
  const published = selected?.latest_published_revision ?? null;
  const publishedDef = published?.definition_json ?? null;
  const paramSpecs: WorkflowParamSpec[] = publishedDef?.params ?? [];

  const loadDefinition = useCallback((
    def: any, name: string, origin: DraftOrigin | null = null,
  ) => {
    setDraft(cloneDef(def));
    setDraftName(name);
    setDraftOrigin(origin);
    setDirty(false);
    setSelection(null);
    setPositions({});
    setLoadNonce((n) => n + 1);
  }, []);

  const editDraft = useCallback((next: any) => {
    setDraft(next);
    setDirty(true);
  }, []);

  const enterProposalMode = useCallback(() => {
    setConvertMounted(true);
    setProposalMode(true);
    setInspectorOpen(true);
    setOverlay(null);
    setSelection(null);
  }, []);
  const exitProposalMode = useCallback(() => {
    setProposalMode(false);
    setSelection(null);
  }, []);
  /** What the main canvas shows: the proposal definition in
   *  proposal mode (once proposed), else the template draft. */
  const canvasDef = proposalMode && proposal?.definition
    ? proposal.definition : draft;

  useEffect(() => {
    if (!canvasDef?.places?.length) {
      setAnalysis(null);
      return;
    }
    let live = true;
    setAnalysisBusy(true);
    const timer = setTimeout(() => {
      void (async () => {
        try {
          const res = await rest("/workflow-templates/analyze", {
            method: "POST",
            body: JSON.stringify({ definition: canvasDef }),
          });
          const body = await res.json().catch(() => null);
          if (!live) return;
          if (!res.ok) {
            setAnalysis(null);
            setAnalysisError(formatWorkflowError(body,
              `Analysis failed (${res.status})`));
            return;
          }
          setAnalysis(body);
          setAnalysisError("");
        } catch (e: any) {
          if (live) setAnalysisError(`Analysis failed: ${e?.message ?? e}`);
        } finally {
          if (live) setAnalysisBusy(false);
        }
      })();
    }, 450);
    return () => { live = false; clearTimeout(timer); };
  }, [canvasDef, rest]);

  // ---- DSL editor (Wave 2) ----
  const reloadDslFromDiagram = useCallback(async () => {
    setDslBusy(true);
    setDslError("");
    try {
      const res = await rest("/workflows/dsl/decompile", {
        method: "POST",
        body: JSON.stringify({
          name: draftName || draftOrigin?.name || "workflow",
          definition: draft,
          // Wave 3: prefill contract clauses from the selected
          // template's published revision sidecar when present.
          contracts: selected?.latest_published_revision
            ?.contracts_json ?? [],
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setDslError(formatWorkflowError(body,
          `DSL decompile failed (${res.status})`));
        return;
      }
      dslAppliedDefRef.current = JSON.stringify(draft);
      dslEditedRef.current = false;
      setDslStale(false);
      setDslLossy(body.lossy ?? []);
      setDslSource(body.source ?? "");
    } catch (e: any) {
      setDslError(`DSL decompile failed: ${e?.message ?? e}`);
    } finally {
      setDslBusy(false);
    }
  }, [rest, draft, draftName, draftOrigin, selected]);

  const openDslView = useCallback((view: "diagram" | "split" | "dsl") => {
    setDslView(view);
    setOverlay(null);
    if (view !== "diagram" && dslSource === null) {
      void reloadDslFromDiagram();
    }
  }, [dslSource, reloadDslFromDiagram]);

  // Proposal mode is a readonly review; DSL editing targets the
  // template draft, so it closes there rather than mutating it
  // underneath the proposal.
  useEffect(() => {
    if (proposalMode) setDslView("diagram");
  }, [proposalMode]);

  // Diagram-side edits make loaded DSL text stale (labelled, with
  // explicit reload/apply — never silent lossy sync either way).
  useEffect(() => {
    if (dslSource === null || dslAppliedDefRef.current === null) return;
    if (JSON.stringify(draft) !== dslAppliedDefRef.current) {
      setDslStale(true);
    }
  }, [draft, dslSource]);

  // Debounced server check: diagnostics + compiled IR. A compiled
  // definition previews on the diagram immediately (even with
  // validation errors, e.g. unknown handler); a parse error keeps
  // the last diagram. While stale, checks still run but do not
  // apply over diagram edits.
  useEffect(() => {
    if (dslSource === null || dslView === "diagram") return;
    const seq = ++dslCheckSeqRef.current;
    setDslBusy(true);
    const timer = setTimeout(() => {
      void (async () => {
        try {
          const res = await rest("/workflows/dsl/check", {
            method: "POST",
            body: JSON.stringify({ source: dslSource }),
          });
          const body = await res.json().catch(() => null);
          if (seq !== dslCheckSeqRef.current) return;
          if (!res.ok) {
            setDslError(formatWorkflowError(body,
              `DSL check failed (${res.status})`));
            return;
          }
          setDslError("");
          const result = body as DslCheckResult;
          setDslChecked(result);
          setDslDiagnostics(result.diagnostics ?? []);
          setDslSpans(result.source_spans ?? []);
          setDslContracts(result.contracts ?? []);
          if (result.definition && !dslStaleRef.current
              && dslEditedRef.current) {
            dslAppliedDefRef.current =
              JSON.stringify(result.definition);
            editDraft(result.definition);
            if (result.name) setDraftName(result.name);
          }
        } catch (e: any) {
          if (seq === dslCheckSeqRef.current) {
            setDslError(`DSL check failed: ${e?.message ?? e}`);
          }
        } finally {
          if (seq === dslCheckSeqRef.current) setDslBusy(false);
        }
      })();
    }, 450);
    return () => clearTimeout(timer);
  }, [dslSource, dslView, rest, editDraft]);

  const applyDslToDiagram = useCallback(() => {
    if (!dslChecked?.definition) return;
    dslAppliedDefRef.current = JSON.stringify(dslChecked.definition);
    setDslStale(false);
    editDraft(dslChecked.definition);
    if (dslChecked.name) setDraftName(dslChecked.name);
  }, [dslChecked, editDraft]);

  const refreshTemplates = useCallback(async () => {
    try {
      // include_archived so the unarchive list survives a reload;
      // archived rows are filtered out of the dropdown client-side
      // either way, and a server that ignores the parameter simply
      // returns the visible list (archivedLocal covers the session).
      const res = await rest("/workflow-templates?include_archived=true");
      if (!res.ok) {
        setError(formatWorkflowError(await res.json().catch(() => null),
          `Template list failed (${res.status})`));
        return;
      }
      const body = await res.json();
      const items: WorkflowTemplate[] = body.items ?? [];
      setTemplates(items);
      onTemplatesChangedRef.current?.();
      const shown = visibleTemplates(items);
      setSelectedId((current) =>
        shown.some((t) => t.id === current)
          ? current
          : (shown.find((t) => t.latest_published_revision)?.id
            ?? shown[0]?.id ?? ""));
    } catch (e: any) {
      setError(`Template list failed: ${e?.message ?? e}`);
    }
  }, [rest]);

  useEffect(() => { void refreshTemplates(); }, [refreshTemplates]);
  useEffect(() => () => { watchRef.current += 1; }, []);

  // Handler catalogue for the inspector's handler picker + script
  // source lookup. Failure just leaves the picker to free text.
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const res = await rest("/workflow-handlers");
        if (!res.ok || !live) return;
        const body = await res.json().catch(() => null);
        if (live) setHandlers(body?.items ?? []);
      } catch { /* picker falls back to free text */ }
    })();
    return () => { live = false; };
  }, [rest]);

  // Run launch: open on the first published template's net.
  useEffect(() => {
    if (initialLoadRef.current || initialTab !== "run") return;
    const first = visible.find((t) => t.latest_published_revision);
    if (!first?.latest_published_revision?.definition_json) return;
    initialLoadRef.current = true;
    loadDefinition(first.latest_published_revision.definition_json,
      first.name, draftOriginOf(first));
  }, [visible, initialTab, loadDefinition]);

  const watchRun = useCallback(async (runId: string) => {
    const generation = ++watchRef.current;
    setEvents([]);
    void (async () => {
      try {
        const res = await rest(`/workflow-runs/${runId}/events?after=0`);
        if (!res.ok || !res.body) return;
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        for (;;) {
          const { done, value } = await reader.read();
          if (done || watchRef.current !== generation) break;
          buffer += decoder.decode(value, { stream: true });
          const chunks = buffer.split("\n\n");
          buffer = chunks.pop() ?? "";
          for (const chunk of chunks) {
            const kind = chunk.match(/^event: (.+)$/m)?.[1];
            if (kind && kind !== "snapshot") {
              setEvents((prev) => [...prev.slice(-49), kind]);
            }
          }
        }
      } catch { /* polling below still drives status */ }
    })();
    // Poll until terminal. A transient failure (e.g. sqlite
    // "database is locked" while subagent children write) must not
    // abandon the watch: the run keeps going server-side and the
    // status panel would otherwise never appear/update. Retry for
    // ~30s of consecutive failures before surfacing an error.
    let failures = 0;
    for (;;) {
      let snapshot: any;
      try {
        const res = await rest(`/workflow-runs/${runId}`);
        if (!res.ok) {
          const detail = formatWorkflowError(
            await res.json().catch(() => null),
            `Run status failed (${res.status})`);
          if (res.status === 404 || ++failures > 60) {
            setError(detail);
            return;
          }
          await new Promise((resolve) => setTimeout(resolve, 500));
          continue;
        }
        snapshot = await res.json();
      } catch (e: any) {
        if (++failures > 60) {
          setError(`Run status failed: ${e?.message ?? e}`);
          return;
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
        continue;
      }
      failures = 0;
      if (watchRef.current !== generation) return;
      setRun(snapshot);
      if (TERMINAL.includes(snapshot.status)) return;
      if (snapshot.status === "needs_reconciliation") return;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }, [rest]);

  // Reopening the dialog restores the latest run for this
  // conversation into the inspector Run details (chat is primary;
  // diagram + details are the secondary view).
  const latestRunLoadedRef = useRef(false);
  useEffect(() => {
    if (latestRunLoadedRef.current) return;
    latestRunLoadedRef.current = true;
    void (async () => {
      try {
        const res = await rest(
          `/workflow-runs?conversation_id=${encodeURIComponent(conversationId)}`);
        if (!res.ok) return;
        const body = await res.json().catch(() => null);
        const latest = body?.items?.[0];
        if (latest?.workflow_run_id) void watchRun(latest.workflow_run_id);
      } catch { /* no prior run */ }
    })();
  }, [rest, conversationId, watchRun]);

  const startRun = useCallback(async () => {
    if (!selected || !published) {
      setError("Select a template with a published revision first");
      return;
    }
    const coerced = coerceParams(paramSpecs, paramValues);
    if (!coerced.ok) { setError(coerced.error); return; }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await rest("/workflow-runs", {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          conversation_id: conversationId,
          template_id: selected.id,
          params: coerced.params,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Workflow launch failed (${res.status})`));
        return;
      }
      setNotice("Workflow running — steps and output appear in the chat.");
      // Seed the status panel from the launch response so it exists
      // immediately, even if the first snapshot poll is slow/fails.
      setRun(body);
      setOverlay(null);
      onRunLaunched?.(body.workflow_run_id);
      await watchRun(body.workflow_run_id);
    } catch (e: any) {
      setError(`Workflow launch failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [selected, published, paramSpecs, paramValues, rest, conversationId,
    workspaceId, watchRun, onRunLaunched]);

  // Dry run (Wave B): same launch shape as Run, but the server
  // executes in an isolated sandbox snapshot and mocks/records
  // external + agent effects. In proposal mode it dry-runs the
  // proposal itself (no publish needed); otherwise the selected
  // template's published revision. Steps/output land in the chat
  // and the inspector Run details dry-run panel.
  const startDryRun = useCallback(async () => {
    const specs: WorkflowParamSpec[] = proposalMode
      ? (proposal?.definition?.params ?? [])
      : paramSpecs;
    const values = proposalMode
      ? paramDefaultValues(specs)
      : paramValues;
    const coerced = coerceParams(specs, values);
    if (!coerced.ok) { setError(coerced.error); return; }
    if (proposalMode && !proposal?.id) {
      setError("Propose a workflow first, then dry-run it");
      return;
    }
    if (!proposalMode && (!selected || !published)) {
      setError("Select a template with a published revision first");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const path = proposalMode
        ? `/workflow-proposals/${proposal.id}/dry-run`
        : "/workflow-dry-runs";
      const res = await rest(path, {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          ...(proposalMode ? {} : {
            conversation_id: conversationId,
            template_id: selected!.id,
            template_revision_id: published!.id,
          }),
          params: coerced.params,
          agent_task_policy: dryPolicy,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Dry run failed (${res.status})`));
        return;
      }
      setNotice("Dry-running in a sandbox — steps and output appear "
        + "in the chat; the original workspace is untouched.");
      setOverlay(null);
      setInspectorOpen(true);
      (onDryRunLaunched ?? onRunLaunched)?.(body.workflow_run_id);
      await watchRun(body.workflow_run_id);
    } catch (e: any) {
      setError(`Dry run failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [proposalMode, proposal, selected, published, paramSpecs,
    paramValues, dryPolicy, rest, conversationId, workspaceId,
    watchRun, onRunLaunched, onDryRunLaunched]);

  const cancelRun = useCallback(async () => {
    if (!run?.workflow_run_id) return;
    const res = await rest(`/workflow-runs/${run.workflow_run_id}/cancel`, {
      method: "POST", body: "{}",
    });
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Cancel failed (${res.status})`));
      return;
    }
    void watchRun(run.workflow_run_id);
  }, [rest, run, watchRun]);

  const publishDraft = useCallback(async () => {
    if (!draftName.trim()) { setError("Template name is required"); return; }
    const plan = publishPlan(draftOrigin, draftName, allTemplates);
    setBusy(true);
    // Wave 3: a DSL-edited (non-stale) draft publishes through the
    // DSL endpoint so contracts + DSL source persist with the
    // revision; diagram-only drafts keep the JSON path (which now
    // also accepts a contracts sidecar).
    if (dslSource && dslEditedRef.current && !dslStaleRef.current) {
      setError("");
      setNotice("");
      try {
        const res = await rest("/workflows/dsl/publish", {
          method: "POST",
          body: JSON.stringify({
            source: dslSource,
            name: draftName.trim(),
            publish: true,
            ...(plan.kind === "revision"
              ? { template_id: plan.templateId } : {}),
          }),
        });
        const body = await res.json().catch(() => null);
        if (!res.ok) {
          setError(formatWorkflowError(body,
            `DSL publish failed (${res.status})`));
          return;
        }
        setNotice(`Published ${body.name} revision `
          + `${body.revision?.revision} with `
          + `${(body.contracts ?? []).length} contract(s) `
          + `(contracts hash `
          + `${String(body.contracts_hash ?? "").slice(0, 12)}…)`
          + " — press Run beside the workflow dropdown.");
        setDirty(false);
        setDraftOrigin({
          templateId: body.template_id,
          ownerId: plan.kind === "revision" ? plan.ownerId : null,
          name: body.name,
        });
        setSelectedId(body.template_id);
        await refreshTemplates();
        setOverlay(null);
      } catch (e: any) {
        setError(`DSL publish failed: ${e?.message ?? e}`);
      } finally {
        setBusy(false);
      }
      return;
    }
    setError("");
    setNotice("");
    try {
      if (plan.kind === "revision") {
        // Draft came from the caller's own template (or the name is
        // already theirs): new immutable revision of that template,
        // never a same-name duplicate that breaks `/r`.
        const res = await rest(
          `/workflow-templates/${encodeURIComponent(plan.templateId)}`
          + "/revisions", {
            method: "POST",
            body: JSON.stringify({ definition: draft, publish: true }),
          });
        const body = await res.json().catch(() => null);
        if (!res.ok) {
          setError(formatWorkflowError(body,
            `Publish failed (${res.status})`));
          return;
        }
        let name = plan.templateName;
        if (plan.renameTo) {
          const renamed = await rest(
            `/workflow-templates/${encodeURIComponent(plan.templateId)}`, {
              method: "PATCH",
              body: JSON.stringify({ name: plan.renameTo }),
            });
          if (renamed.ok) {
            name = plan.renameTo;
          } else {
            setError(formatWorkflowError(
              await renamed.json().catch(() => null),
              `Published revision ${body.revision}, but rename to `
              + `“${plan.renameTo}” failed (${renamed.status})`));
          }
        }
        setNotice(`Published ${name} revision ${body.revision} `
          + `(hash ${String(body.content_hash ?? "").slice(0, 12)}…)`
          + " — press Run beside the workflow dropdown.");
        setDirty(false);
        setDraftName(name);
        setDraftOrigin({
          templateId: plan.templateId,
          ownerId: plan.ownerId,
          name,
        });
        setSelectedId(plan.templateId);
        setParamValues(paramDefaultValues(draft.params ?? []));
        await refreshTemplates();
        setOverlay(null);
        return;
      }
      // New template — including the caller's own copy of a system
      // template (same name is fine; `/r` prefers the owner's).
      const res = await rest("/workflow-templates", {
        method: "POST",
        body: JSON.stringify({
          name: draftName.trim(), definition: draft, publish: true,
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Publish failed (${res.status})`));
        return;
      }
      setNotice(`Published ${body.name} revision ${body.revision?.revision} `
        + `(hash ${String(body.revision?.content_hash ?? "").slice(0, 12)}…)`
        + (plan.copyOfSystemName
          ? ` as your copy of the system template`
            + ` “${plan.copyOfSystemName}” (/r prefers yours)`
          : "")
        + " — press Run beside the workflow dropdown.");
      setDirty(false);
      setDraftOrigin({
        templateId: body.id,
        ownerId: body.owner_id ?? null,
        name: body.name,
      });
      setSelectedId(body.id);
      setParamValues(paramDefaultValues(draft.params ?? []));
      await refreshTemplates();
      setOverlay(null);
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [draft, draftName, draftOrigin, allTemplates, rest, refreshTemplates, dslSource]);

  // Rename / archive / unarchive the selected owner template
  // (PATCH, owner-only server-side; system templates get no
  // controls). Archive is the escape hatch for same-name
  // duplicates: hidden from dropdown + `/r`, nothing deleted.
  const patchTemplate = useCallback(async (
    template: WorkflowTemplate, patch: { name?: string; archived?: boolean },
  ): Promise<any | null> => {
    const res = await rest(
      `/workflow-templates/${encodeURIComponent(template.id)}`, {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    const body = await res.json().catch(() => null);
    if (!res.ok) {
      setError(formatWorkflowError(body,
        `Template update failed (${res.status})`));
      return null;
    }
    return body ?? {};
  }, [rest]);

  const renameSelected = useCallback(async () => {
    if (!selected || isSystemTemplate(selected)) return;
    const name = renameName.trim();
    if (!name) { setError("Template name is required"); return; }
    if (name === selected.name) { setOverlay(null); return; }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const body = await patchTemplate(selected, { name });
      if (!body) return;
      setNotice(`Renamed workflow to “${name}” — /r[${name}] now `
        + "resolves to it.");
      if (draftOrigin?.templateId === selected.id) {
        setDraftOrigin({ ...draftOrigin, name });
        setDraftName(name);
      }
      await refreshTemplates();
      setOverlay(null);
    } finally {
      setBusy(false);
    }
  }, [selected, renameName, draftOrigin, patchTemplate, refreshTemplates]);

  const archiveSelected = useCallback(async () => {
    if (!selected || isSystemTemplate(selected)) return;
    const template = selected;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const body = await patchTemplate(template, { archived: true });
      if (!body) return;
      setArchivedLocal((prev) => [
        ...prev.filter((t) => t.id !== template.id),
        { ...template, archived_at: body.archived_at
          ?? new Date().toISOString() },
      ]);
      if (draftOrigin?.templateId === template.id) {
        // The draft stays editable; publishing it now creates a
        // fresh template instead of revising the archived one.
        setDraftOrigin(null);
      }
      setNotice(`Archived “${template.name}” — hidden from the `
        + "dropdown and /r; runs and revisions are kept. "
        + "Unarchive from the archive-restore button in the toolbar.");
      setSelectedId("");
      setOverlay(null);
      await refreshTemplates();
    } finally {
      setBusy(false);
    }
  }, [selected, draftOrigin, patchTemplate, refreshTemplates]);

  const unarchiveTemplate = useCallback(async (
    template: WorkflowTemplate,
  ) => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const body = await patchTemplate(template, { archived: false });
      if (!body) return;
      setArchivedLocal((prev) => prev.filter((t) => t.id !== template.id));
      setNotice(`Unarchived “${template.name}” — back in the `
        + "dropdown and /r.");
      setSelectedId(template.id);
      await refreshTemplates();
      setOverlay(null);
    } finally {
      setBusy(false);
    }
  }, [patchTemplate, refreshTemplates]);

  const importAndPublish = useCallback(async () => {
    const parsed = parseTemplateImport(importText);
    if (!parsed.ok) { setError(parsed.error); return; }
    const exportSchema = typeof parsed.value.schema === "string"
      ? parsed.value.schema : "";
    if (!importName.trim() && !exportSchema.startsWith("raxor.workflow-")) {
      setError("Template name is required");
      return;
    }
    // Plain-JSON import under a name the caller already owns
    // publishes as that template's next revision, not a same-name
    // duplicate that `/r` would reject as ambiguous.
    const plan = exportSchema
      ? null : publishPlan(null, importName, allTemplates);
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = exportSchema === "raxor.workflow-run-export/v1"
        ? await rest("/workflow-runs/import", {
            method: "POST",
            body: JSON.stringify({
              export: parsed.value, conversation_id: conversationId,
            }),
          })
        : exportSchema === "raxor.workflow-template-export/v1"
          ? await rest("/workflow-templates/import", {
              method: "POST",
              body: JSON.stringify({ export: parsed.value }),
            })
          : plan?.kind === "revision"
            ? await rest(
                `/workflow-templates/${encodeURIComponent(plan.templateId)}`
                + "/revisions", {
                  method: "POST",
                  body: JSON.stringify({
                    definition: parsed.value, publish: true,
                  }),
                })
            : await rest("/workflow-templates", {
                method: "POST",
                body: JSON.stringify({
                  name: importName.trim(),
                  definition: parsed.value,
                  publish: true,
                }),
              });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Publish failed (${res.status})`));
        return;
      }
      if (exportSchema === "raxor.workflow-run-export/v1") {
        setNotice(`Imported run ${body.workflow_run_id} (${body.status}, `
          + `${body.import_outcome ?? "imported"}) as read-only history`);
        setRun(body);
        if (body.definition) loadDefinition(body.definition, importName);
      } else if (plan?.kind === "revision") {
        setNotice(`Published ${plan.templateName} revision ${body.revision} `
          + `(hash ${String(body.content_hash ?? "").slice(0, 12)}…) `
          + "as a new revision of your existing template");
        setSelectedId(plan.templateId);
        loadDefinition(parsed.value, plan.templateName, {
          templateId: plan.templateId, ownerId: plan.ownerId,
          name: plan.templateName,
        });
      } else {
        setNotice(`Published ${body.name} revision ${body.revision?.revision} `
          + `(hash ${String(body.revision?.content_hash ?? "").slice(0, 12)}…)`);
        setSelectedId(body.id);
        if (!exportSchema) {
          loadDefinition(parsed.value, importName.trim(), {
            templateId: body.id, ownerId: body.owner_id ?? null,
            name: body.name,
          });
        }
      }
      await refreshTemplates();
      setOverlay(null);
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [importText, importName, allTemplates, rest, refreshTemplates,
    conversationId, loadDefinition]);

  // ---- canvas graph: key + handler icon/key only on transitions ----
  const { nodes, edges } = useMemo(() => {
    const base = buildExecutableNet(canvasDef,
      proposalMode ? [] : run?.tokens ?? [],
      proposalMode ? [] : run?.transition_executions ?? []);
    const basePos = new Map(base.nodes.map((n) => [n.id, n.position]));
    const tokenCount = (key: string) => (proposalMode ? [] : run?.tokens ?? [])
      .filter((t: any) => t.place_key === key && t.state === "active").length;
    const execStatus = (key: string) => (proposalMode
      ? undefined
      : [...(run?.transition_executions ?? [])]
        .reverse().find((e: any) => e.transition_key === key)?.status);
    const editorNodes: Node[] = [
      ...(canvasDef.places ?? []).map((place: any) => {
        const tokens = tokenCount(place.key);
        const hue = place.color_set ? colorSetHue(place.color_set) : null;
        return {
          id: place.key,
          position: (proposalMode ? undefined : positions[place.key])
            ?? basePos.get(place.key) ?? { x: 0, y: 0 },
          selected: selection?.kind === "place" && selection.key === place.key,
          className: highlighted.has(place.key)
            ? "rx-wf-node-highlighted" : undefined,
          sourcePosition: Position.Right, targetPosition: Position.Left,
          data: {
            label: (
              <span className="rx-wf-place-label"
                title={place.color_set
                  ? `${place.key} · color set ${place.color_set}` : place.key}>
                {hue !== null ? (
                  <span className="rx-wf-token-dot" aria-hidden
                    style={{ background: `hsl(${hue} 70% 55%)` }} />
                ) : null}
                <span className="rx-wf-place-key-text">
                  {place.label ?? place.key}
                </span>
                {tokens ? ` ●${tokens}` : ""}
              </span>
            ),
          },
          style: {
            borderRadius: 999, width: 96, padding: "10px 8px",
            border: `2px ${place.is_end ? "double" : "solid"} `
              + `${tokens ? "#2e7d32" : hue !== null
                ? `hsl(${hue} 55% 50%)` : "var(--rx-muted, #888)"}`,
            background: tokens ? "rgba(46,125,50,0.15)" : "transparent",
            fontSize: 12, textAlign: "center" as const,
          },
        } satisfies Node;
      }),
      ...(canvasDef.transitions ?? []).map((transition: any) => {
        const kind = handlerIconKind(transition.handler_key);
        const status = execStatus(transition.key);
        const color = status === "completed" ? "#2e7d32"
          : status === "failed" ? "#c0392b"
          : status === "claimed" || status === "waiting_gate" ? "#b8860b"
          : "var(--rx-muted, #888)";
        return {
          id: transition.key,
          position: (proposalMode ? undefined : positions[transition.key])
            ?? basePos.get(transition.key) ?? { x: 0, y: 0 },
          selected: selection?.kind === "transition"
            && selection.key === transition.key,
          className: highlighted.has(transition.key)
            ? "rx-wf-node-highlighted" : undefined,
          sourcePosition: Position.Right, targetPosition: Position.Left,
          data: {
            label: (
              <span className="rx-wf-transition-label"
                title={`${transition.key} · ${transition.handler_key}`
                  + (transition.label && transition.label !== transition.key
                    ? ` · ${truncateNodeLabel(transition.label, 120)}` : "")}>
                <span className="rx-wf-transition-key">
                  {kind === "script" ? <CodeXml size={13} />
                    : kind === "agent" ? <Bot size={13} />
                    : <Wrench size={13} />}
                  <span className="rx-wf-transition-key-text">
                    {transition.key}
                  </span>
                </span>
                <span className="rx-wf-transition-handler">
                  {transition.handler_key}
                </span>
              </span>
            ),
          },
          style: {
            borderRadius: 8, width: 168, padding: "7px 10px",
            border: `2px solid ${color}`,
            background: status === "completed"
              ? "rgba(46,125,50,0.12)"
              : status === "failed" ? "rgba(192,57,43,0.12)" : "transparent",
            fontSize: 12, textAlign: "center" as const,
          },
        } satisfies Node;
      }),
    ];
    const editorEdges: Edge[] = (canvasDef.arcs ?? []).map((arc: any, i: number) => ({
      id: `arc-${i}-${arc.from}-${arc.to}`,
      source: arc.from,
      target: arc.to,
      label: arc.read ? "read" : undefined,
      selected: selection?.kind === "arc"
        && selection.from === arc.from && selection.to === arc.to,
      style: arc.read ? { strokeDasharray: "4 4" } : undefined,
      markerEnd: { type: MarkerType.ArrowClosed },
    }));
    return { nodes: editorNodes, edges: editorEdges };
  }, [canvasDef, positions, selection, run, proposalMode, highlighted]);

  const selectedPlace = selection?.kind === "place"
    ? (canvasDef.places ?? []).find((p: any) => p.key === selection.key) : null;
  const selectedTransition = selection?.kind === "transition"
    ? (canvasDef.transitions ?? []).find((t: any) => t.key === selection.key)
    : null;
  const selectedArc = selection?.kind === "arc"
    ? (canvasDef.arcs ?? []).find(
      (a: any) => a.from === selection.from && a.to === selection.to) : null;
  const colorSets = useMemo(
    () => colorSetsOf(draft, extraColorSets), [draft, extraColorSets]);
  const variables = useMemo(() => workflowVariables(draft), [draft]);

  const patchPlace = (key: string, patch: any) => {
    const next = cloneDef(draft);
    const place = next.places.find((p: any) => p.key === key);
    if (place) Object.assign(place, patch);
    if (patch.color_set === "") delete place.color_set;
    editDraft(next);
  };
  const patchTransition = (key: string, patch: any) => {
    const next = cloneDef(draft);
    const transition = next.transitions.find((t: any) => t.key === key);
    if (transition) Object.assign(transition, patch);
    editDraft(next);
  };
  const renameNode = (kind: "place" | "transition", from: string, to: string) => {
    const result = editorRenameNode(draft, kind, from, to);
    if (!result.ok) { setError(result.error); return; }
    setError("");
    editDraft(result.def);
    setSelection({ kind, key: to.trim() });
  };

  const currentPublishPlan = publishPlan(
    draftOrigin, draftName, allTemplates);

  const overlayCard = (label: string, children: React.ReactNode,
    wide = false) => (
    <div className={`rx-wf-overlay${wide ? " rx-wf-overlay-wide" : ""}`}
      role="dialog" aria-label={label} data-slot="workflow-overlay">
      <div className="rx-wf-overlay-head">
        <strong>{label}</strong>
        <IconBtn label={`Close ${label}`} onClick={() => setOverlay(null)}>
          <X size={14} />
        </IconBtn>
      </div>
      <div className="rx-wf-overlay-body">{children}</div>
    </div>
  );

  return (
    <div className={`rx-wf-editor${proposalMode ? " rx-wf-editor-proposal" : ""}`}
      aria-label="Run workflow" data-slot="workflow-editor">
      <div className="rx-wf-toolbar" role="toolbar"
        aria-label="Workflow editor toolbar">
        <select className="rx-wf-template-select" value={selected?.id ?? ""}
          disabled={proposalMode}
          aria-label="Workflow template" title="Published template"
          onChange={(e) => {
            const template = visible.find((t) => t.id === e.target.value);
            setSelectedId(e.target.value);
            setParamValues({});
            setRun(null);
            const def = template?.latest_published_revision?.definition_json;
            if (template && def) {
              loadDefinition(def, template.name, draftOriginOf(template));
            }
          }}>
          {visible.map((t) => (
            <option key={t.id} value={t.id}>
              {t.name}
              {isSystemTemplate(t) ? " · system" : ""}
              {t.latest_published_revision
                ? ` · rev ${t.latest_published_revision.revision}`
                : " · no published revision"}
            </option>
          ))}
        </select>
        {selected && !isSystemTemplate(selected) ? (<>
          <IconBtn label={`Rename workflow ${selected.name}`}
            disabled={busy || proposalMode}
            onClick={() => {
              setRenameName(selected.name);
              setOverlay("rename");
            }}><Pencil size={14} /></IconBtn>
          <IconBtn label={`Archive workflow ${selected.name}`}
            disabled={busy || proposalMode}
            onClick={() => setOverlay("archive")}>
            <Archive size={14} /></IconBtn>
        </>) : null}
        {archivedTemplates.length ? (
          <IconBtn
            label={`Archived workflows (${archivedTemplates.length}) — unarchive`}
            disabled={busy || proposalMode}
            onClick={() => setOverlay("archived")}>
            <ArchiveRestore size={14} /></IconBtn>
        ) : null}
        <button type="button" className="rx-wf-run-btn"
          aria-label="Run workflow now" data-slot="workflow-run-now"
          title={requiredParamSpecs(paramSpecs).length
            ? "Run workflow (parameters required)"
            : "Run workflow now (all parameters have defaults)"}
          disabled={busy || !published || proposalMode}
          onClick={() => {
            if (requiredParamSpecs(paramSpecs).length) setOverlay("run");
            else void startRun();
          }}>
          <Play size={14} /> Run
        </button>
        <button type="button" className="rx-wf-run-btn"
          aria-label="Dry run workflow in sandbox"
          data-slot="workflow-dry-run"
          title={proposalMode
            ? "Dry run this proposal in a sandbox snapshot "
              + "(external/agent effects mocked or recorded)"
            : "Dry run in a sandbox snapshot (external/agent "
              + "effects mocked or recorded; original untouched)"}
          disabled={busy
            || (proposalMode ? !proposal?.definition : !published)}
          onClick={() => {
            if (!proposalMode
                && requiredParamSpecs(paramSpecs).length) {
              setOverlay("dry-run");
            } else {
              void startDryRun();
            }
          }}>
          <FlaskConical size={14} /> Dry run
        </button>
        <span className="rx-wf-draft-name"
          title={proposalMode
            ? `Proposal: ${proposal?.name ?? "from conversation"}`
            : draftName || "Untitled draft"}>
          {proposalMode
            ? `Proposal: ${proposal?.name ?? "from conversation"}`
            : <>{draftName || "Untitled"}{dirty ? " ●" : ""}</>}
        </span>
        <span className="rx-wf-toolbar-sep" aria-hidden />
        <IconBtn label="Add place" disabled={proposalMode} onClick={() => {
          const added = editorAddPlace(draft);
          editDraft(added.def);
          setSelection({ kind: "place", key: added.key });
          setInspectorOpen(true);
        }}><CirclePlus size={15} /></IconBtn>
        <IconBtn label="Add transition" disabled={proposalMode} onClick={() => {
          const added = editorAddTransition(draft);
          editDraft(added.def);
          setSelection({ kind: "transition", key: added.key });
          setInspectorOpen(true);
        }}><SquarePlus size={15} /></IconBtn>
        <IconBtn label="Delete selected" disabled={!selection || proposalMode}
          onClick={() => {
            editDraft(editorDeleteSelection(draft, selection));
            setSelection(null);
          }}><Trash2 size={15} /></IconBtn>
        <span className="rx-wf-toolbar-sep" aria-hidden />
        <IconBtn label="Parameters and variables" disabled={proposalMode}
          onClick={() => setInspectorOpen(true)}>
          <SlidersHorizontal size={15} /></IconBtn>
        <IconBtn label="Color sets" disabled={proposalMode}
          onClick={() => setInspectorOpen(true)}>
          <Palette size={15} /></IconBtn>
        <IconBtn label={inspectorOpen ? "Collapse inspector" : "Expand inspector"}
          pressed={inspectorOpen} disabled={proposalMode}
          onClick={() => setInspectorOpen((open) => !open)}>
          {inspectorOpen ? <PanelRightClose size={15} />
            : <PanelRight size={15} />}</IconBtn>
        <span className="rx-wf-toolbar-sep" aria-hidden />
        <span className="rx-seg" role="group" aria-label="Workflow view">
          {(["diagram", "split", "dsl"] as const).map((view) => (
            <button key={view} type="button"
              className={dslView === view ? "rx-seg-active" : undefined}
              aria-pressed={dslView === view}
              data-slot={`workflow-view-${view}`}
              disabled={proposalMode && view !== "diagram"}
              title={view === "diagram" ? "Diagram only"
                : view === "split"
                  ? "Diagram + DSL editor (synced)"
                  : "DSL editor only"}
              onClick={() => openDslView(view)}>
              {view === "diagram" ? "Diagram"
                : view === "split" ? "Split" : "DSL"}
            </button>
          ))}
        </span>
        <span className="rx-wf-toolbar-spacer" />
        <IconBtn label="Create from conversation" pressed={proposalMode}
          onClick={() => (proposalMode
            ? exitProposalMode() : enterProposalMode())}>
          <WandSparkles size={15} /></IconBtn>
        <IconBtn label="Import workflow JSON" disabled={proposalMode}
          onClick={() => setOverlay("import")}>
          <Import size={15} /></IconBtn>
        <IconBtn label="Publish workflow" disabled={proposalMode}
          onClick={() => setOverlay("publish")}>
          <Rocket size={15} /></IconBtn>
      </div>

      <div className="rx-wf-editor-main">
        {dslView !== "dsl" ? (
        <div className="rx-wf-canvas" aria-label="Executable workflow diagram"
          data-slot="workflow-editor-canvas">
          <ReactFlow
            key={proposalMode
              ? `proposal-${proposal?.id ?? "pending"}`
              // Remount (refit) on view toggle and on structural
              // change (e.g. DSL compile preview adding a step),
              // not on every edit.
              : `draft-${loadNonce}-${dslView}-`
                + `${(canvasDef.places ?? []).map((p: any) => p.key).join(",")}`
                + `|${(canvasDef.transitions ?? [])
                  .map((t: any) => t.key).join(",")}`}
            nodes={nodes}
            edges={edges}
            fitView
            fitViewOptions={{ padding: 0.08 }}
            minZoom={0.1}
            nodesDraggable={!proposalMode}
            nodesConnectable={!proposalMode}
            deleteKeyCode={null}
            proOptions={{ hideAttribution: true }}
            onNodeClick={(_, node) => {
              const isPlace = (canvasDef.places ?? [])
                .some((p: any) => p.key === node.id);
              setSelection({
                kind: isPlace ? "place" : "transition", key: node.id,
              });
              setInspectorOpen(true);
            }}
            onEdgeClick={(_, edge) => {
              setSelection({ kind: "arc", from: edge.source, to: edge.target });
              setInspectorOpen(true);
            }}
            onPaneClick={() => setSelection(null)}
            onNodeDragStop={(_, node) => setPositions((prev) => ({
              ...prev, [node.id]: node.position,
            }))}
            onConnect={(connection) => {
              if (proposalMode) return;
              if (!connection.source || !connection.target) return;
              const result = editorConnect(
                draft, connection.source, connection.target);
              if (!result.ok) { setError(result.error); return; }
              setError("");
              editDraft(result.def);
            }}
          >
            <Background />
            <Controls showInteractive={false} />
          </ReactFlow>
          {proposalMode ? (
            <div className="rx-wf-proposal-banner" role="status"
              data-slot="workflow-proposal-banner">
              <span className="rx-wf-proposal-badge">
                {proposal?.definition
                  ? "Proposal — readonly review, not executable"
                  : "Conversion — pick a scope to propose a workflow"}
              </span>
              <button type="button" className="btn btn-ghost"
                data-slot="workflow-exit-proposal"
                onClick={exitProposalMode}>
                Exit proposal mode
              </button>
            </div>
          ) : null}
          {!visible.length && !proposalMode ? (
            <p className="hint rx-wf-canvas-hint">
              No published templates yet — edit the net, then publish
              (rocket) or import JSON.
            </p>
          ) : null}
          {run && !proposalMode ? (
            <p className="hint rx-wf-canvas-hint" role="status">
              Run {run.status} · revision {run.template_revision}
            </p>
          ) : null}

          {overlay === "run" ? overlayCard("Run parameters", (<>
            {dirty ? (
              <p className="hint" role="note">
                Unpublished edits are not included — publish first to
                run the edited net.
              </p>
            ) : null}
            <p className="hint">
              Steps and output will appear in the chat history.
            </p>
            {paramSpecs.map((spec) => (
              <label className="field" key={spec.name}>
                <span>
                  {spec.name} ({spec.type}{spec.required ? ", required" : ""})
                  {spec.description ? ` — ${spec.description}` : ""}
                </span>
                <input
                  value={paramValues[spec.name] ?? ""}
                  aria-label={`Parameter ${spec.name}`}
                  placeholder={spec.type === "secret_ref"
                    ? "secret reference (never plaintext)"
                    : spec.default !== undefined
                      ? `default: ${JSON.stringify(spec.default)}` : ""}
                  onChange={(e) => setParamValues((prev) => ({
                    ...prev, [spec.name]: e.target.value,
                  }))}
                />
              </label>
            ))}
            <button type="button" className="btn btn-primary"
              disabled={busy || !published}
              onClick={() => void startRun()}>
              Start run
            </button>
          </>)) : null}

          {overlay === "dry-run" ? overlayCard("Dry run parameters", (<>
            <p className="hint">
              Executes in an isolated sandbox snapshot of the bound
              workspace. External and agent effects are mocked or
              recorded, never executed; the original workspace is
              untouched. Steps and output appear in the chat.
            </p>
            {paramSpecs.map((spec) => (
              <label className="field" key={spec.name}>
                <span>
                  {spec.name} ({spec.type}{spec.required ? ", required" : ""})
                  {spec.description ? ` — ${spec.description}` : ""}
                </span>
                <input
                  value={paramValues[spec.name] ?? ""}
                  aria-label={`Parameter ${spec.name}`}
                  placeholder={spec.type === "secret_ref"
                    ? "secret reference (never plaintext)"
                    : spec.default !== undefined
                      ? `default: ${JSON.stringify(spec.default)}` : ""}
                  onChange={(e) => setParamValues((prev) => ({
                    ...prev, [spec.name]: e.target.value,
                  }))}
                />
              </label>
            ))}
            <label className="field">
              <span>Agent tasks</span>
              <select aria-label="Dry run agent task policy"
                value={dryPolicy}
                onChange={(e) => setDryPolicy(
                  e.target.value as "mock" | "readonly")}>
                <option value="mock">mock / recorded</option>
                <option value="readonly">
                  readonly tools only (direct LLM)
                </option>
              </select>
            </label>
            <button type="button" className="btn btn-primary"
              disabled={busy || !published}
              onClick={() => void startDryRun()}>
              Start dry run
            </button>
          </>)) : null}

          {overlay === "publish" ? overlayCard("Publish workflow", (<>
            <label className="field">
              <span>Template name</span>
              <input value={draftName} aria-label="Template name"
                onChange={(e) => { setDraftName(e.target.value); setDirty(true); }}
                placeholder="My workflow" />
            </label>
            <p className="hint">
              {(draft.places ?? []).length} places ·{" "}
              {(draft.transitions ?? []).length} transitions ·{" "}
              {(draft.arcs ?? []).length} arcs ·{" "}
              {(draft.params ?? []).length} parameters. Publishing
              creates an immutable revision; the server validates the
              net (bipartite arcs, registered handlers, bounds).
            </p>
            <p className="hint" role="note"
              data-slot="workflow-publish-target">
              {currentPublishPlan.kind === "revision"
                ? `Publishes as a new revision of your existing `
                  + `workflow “${currentPublishPlan.templateName}”`
                  + (currentPublishPlan.renameTo
                    ? `, renamed to “${currentPublishPlan.renameTo}”.`
                    : ".")
                : currentPublishPlan.copyOfSystemName
                  ? `Creates your own copy of the system workflow `
                    + `“${currentPublishPlan.copyOfSystemName}” — `
                    + "same name is fine, /r prefers yours."
                  : "Creates a new workflow template."}
            </p>
            <button type="button" className="btn btn-primary" disabled={busy}
              onClick={() => void publishDraft()}>
              Publish
            </button>
          </>)) : null}

          {overlay === "rename" && selected
            ? overlayCard("Rename workflow", (<>
            <label className="field">
              <span>Workflow name</span>
              <input value={renameName} aria-label="New workflow name"
                onChange={(e) => setRenameName(e.target.value)}
                placeholder="My workflow" />
            </label>
            <p className="hint">
              Renames “{selected.name}”; /r[{renameName.trim() || "…"}]
              will resolve to it. Revisions and runs are unchanged.
            </p>
            <button type="button" className="btn btn-primary"
              disabled={busy || !renameName.trim()}
              onClick={() => void renameSelected()}>
              Rename
            </button>
          </>)) : null}

          {overlay === "archive" && selected
            ? overlayCard("Archive workflow", (<>
            <p className="hint" role="note">
              Archive “{selected.name}”? It disappears from the
              workflow dropdown and the /r menu, so /r[{selected.name}]
              no longer resolves to it. Nothing is deleted — runs and
              revisions are kept, and you can unarchive it from the
              archive-restore button in the toolbar.
            </p>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <button type="button" className="btn btn-primary"
                disabled={busy}
                onClick={() => void archiveSelected()}>
                Archive workflow
              </button>
              <button type="button" className="btn btn-ghost"
                disabled={busy} onClick={() => setOverlay(null)}>
                Cancel
              </button>
            </div>
          </>)) : null}

          {overlay === "archived"
            ? overlayCard("Archived workflows", (<>
            {archivedTemplates.length ? (
              <ul className="rx-wf-archived-list">
                {archivedTemplates.map((t) => (
                  <li key={t.id}>
                    <span>
                      {t.name}
                      {t.latest_published_revision
                        ? ` · rev ${t.latest_published_revision.revision}`
                        : " · no published revision"}
                    </span>
                    <button type="button" className="btn btn-ghost"
                      disabled={busy}
                      aria-label={`Unarchive workflow ${t.name}`}
                      onClick={() => void unarchiveTemplate(t)}>
                      Unarchive
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="hint">No archived workflows.</p>
            )}
            <p className="hint">
              Archived workflows are hidden from the dropdown and /r.
              Unarchiving brings them back; if another workflow now
              uses the same name, rename one of them.
            </p>
          </>)) : null}

          {overlay === "import" ? overlayCard("Import workflow", (<>
            <label className="field">
              <span>Template name</span>
              <input value={importName} aria-label="Template name"
                onChange={(e) => setImportName(e.target.value)}
                placeholder="My workflow" />
            </label>
            <label className="field">
              <span>Template JSON or workflow export (validated +
                published as an immutable revision; run exports import
                as read-only history)</span>
              <CodeEditor value={importText} language="json" rows={14}
                ariaLabel="Template JSON" onChange={setImportText} />
            </label>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <button type="button" className="btn btn-primary" disabled={busy}
                onClick={() => void importAndPublish()}>
                Import and publish
              </button>
              <button type="button" className="btn btn-ghost"
                onClick={() => {
                  const parsed = parseTemplateImport(importText);
                  if (!parsed.ok) { setError(parsed.error); return; }
                  loadDefinition(parsed.value, importName.trim());
                  setDirty(true);
                  setOverlay(null);
                  setNotice("Loaded into the editor — publish when ready.");
                }}>
                Load into editor
              </button>
            </div>
          </>), true) : null}

        </div>
        ) : null}

        {dslView !== "diagram" ? (
          <section
            className={`rx-wf-dsl-panel${dslView === "dsl"
              ? " rx-wf-dsl-panel-full" : ""}`}
            aria-label="Workflow DSL editor"
            data-slot="workflow-dsl-panel">
            <div className="rx-wf-dsl-head">
              <strong>DSL</strong>
              <span className={`rx-wf-dsl-status${
                dslDiagnostics.some((d) => d.severity === "error")
                  ? " rx-wf-dsl-status-error" : ""}`}
                role="status" data-slot="workflow-dsl-status">
                {dslBusy ? "checking…"
                  : dslChecked
                    ? dslChecked.ok
                      ? "compiles · publishable checks pass"
                      : `${dslDiagnostics.filter(
                          (d) => d.severity === "error").length} error(s)`
                    : "not checked yet"}
              </span>
              <span className="rx-wf-toolbar-spacer" />
              <button type="button" className="btn btn-ghost"
                data-slot="workflow-dsl-reload"
                title="Re-emit DSL from the diagram (canonical net form; structured sugar is normalised)"
                disabled={dslBusy}
                onClick={() => void reloadDslFromDiagram()}>
                Reload from diagram
              </button>
            </div>
            {dslError ? (
              <p className="rx-error" role="alert">{dslError}</p>
            ) : null}
            {dslStale ? (
              <div className="rx-wf-dsl-banner" role="note"
                data-slot="workflow-dsl-stale">
                <span>
                  Diagram changed since this DSL was loaded — text is
                  stale. Edits are checked but not applied, so
                  neither side is silently overwritten.
                </span>
                <button type="button" className="btn btn-ghost"
                  disabled={dslBusy}
                  onClick={() => void reloadDslFromDiagram()}>
                  Reload from diagram (normalises to net form)
                </button>
                {dslChecked?.definition ? (
                  <button type="button" className="btn btn-ghost"
                    data-slot="workflow-dsl-apply"
                    onClick={applyDslToDiagram}>
                    Apply DSL to diagram
                  </button>
                ) : null}
              </div>
            ) : null}
            {dslLossy.length ? (
              <div className="rx-wf-dsl-banner" role="note"
                data-slot="workflow-dsl-lossy">
                Lossy sync: {dslLossy.join("; ")}
              </div>
            ) : null}
            {dslContracts.length ? (
              <div className="rx-wf-dsl-banner" role="note"
                data-slot="workflow-dsl-contracts-note">
                {dslContracts.length} contract(s) checked here;
                publishing stores them with the revision and the
                executor monitors requires/ensures/effects
                (contract_violation routes via error place).
              </div>
            ) : null}
            <DslEditor
              value={dslSource ?? ""}
              onChange={(v) => {
                dslEditedRef.current = true;
                // Lossy banner describes the decompiled prefill;
                // once the user edits, it no longer describes
                // the text (reload re-derives it).
                setDslLossy([]);
                setDslSource(v);
              }}
              diagnostics={dslDiagnostics}
              spans={dslSpans}
              handlers={handlers}
              params={[
                ...((draft.params ?? []) as any[]).map((p: any) => ({
                  name: p.name, type: p.type,
                })),
                ...[...(dslSource ?? "").matchAll(
                  /^\s*param\s+([A-Za-z0-9_-]+)\s*:\s*([A-Za-z_]+)/gm)]
                  .map((m) => ({ name: m[1], type: m[2] })),
              ].filter((p, i, all) =>
                all.findIndex((q) => q.name === p.name) === i)}
              places={[
                ...((draft.places ?? []) as any[])
                  .map((p: any) => p.key as string),
                ...[...(dslSource ?? "").matchAll(
                  /^\s*place\s+([A-Za-z0-9_-]+)/gm)]
                  .map((m) => m[1]),
              ].filter((p, i, all) => all.indexOf(p) === i)}
              selectedTransition={selection?.kind === "transition"
                ? selection.key : null}
              onCursorTransition={(key) => {
                if (key && (canvasDef.transitions ?? [])
                    .some((t: any) => t.key === key)) {
                  setSelection({ kind: "transition", key });
                }
              }}
            />
            <p className="hint">
              Highlighting: CodeMirror StreamLanguage (not a Lezer
              grammar). Completion: registry handlers, params,
              places, contract clauses. Lint/compile: server-side.
              Cursor step highlights the diagram node; diagram
              selection highlights the step line.
            </p>
          </section>
        ) : null}

        {inspectorOpen ? (
          <aside className="rx-wf-inspector" aria-label="Workflow inspector"
            data-slot="workflow-inspector">
            {convertMounted ? (
              <div hidden={!proposalMode} className="rx-wf-convert-wrap">
                <WorkflowConvertPanel rest={rest}
                  conversationId={conversationId}
                  workspaceId={workspaceId} quick={quickConvert}
                  onPublished={() => void refreshTemplates()}
                  onRunLaunched={onRunLaunched}
                  onDryRunLaunched={onDryRunLaunched}
                  onAutonomousLaunched={onAutonomousLaunched}
                  onProposalChange={setProposal} />
                {proposalMode && run?.dry_run ? (
                  <DryRunPanel dry={run.dry_run} />
                ) : null}
                {proposalMode ? (
                  <details open className="rx-wf-inspector-section"
                    data-slot="workflow-proposal-selection">
                    <summary>Selection (readonly)</summary>
                    {!selection ? (
                      <p className="hint">
                        Click a place or transition in the canvas to
                        inspect it. Editing, connecting and deleting
                        are disabled in proposal mode.
                      </p>
                    ) : null}
                    {selectedPlace ? (
                      <p className="hint">
                        Place <code>{selectedPlace.key}</code>
                        {selectedPlace.label
                          ? <> · {selectedPlace.label}</> : null}
                        {selectedPlace.is_start ? " · start" : ""}
                        {selectedPlace.is_end ? " · end" : ""}
                        {selectedPlace.color_set
                          ? ` · color set ${selectedPlace.color_set}` : ""}
                      </p>
                    ) : null}
                    {selectedTransition ? (<>
                      <p className="hint">
                        Transition <code>{selectedTransition.key}</code>
                        {" · "}<code>{selectedTransition.handler_key}</code>
                        {selectedTransition.label
                            && selectedTransition.label !== selectedTransition.key
                          ? <> · {selectedTransition.label}</> : null}
                      </p>
                      {transitionInstructionText(selectedTransition) ? (
                        <pre className="rx-wf-instruction" role="note"
                          data-slot="workflow-transition-instruction">
                          {transitionInstructionText(selectedTransition)}
                        </pre>
                      ) : null}
                      <pre className="rx-wf-readonly-args"
                        data-slot="workflow-transition-args">
                        {JSON.stringify(selectedTransition.args ?? {}, null, 2)}
                      </pre>
                    </>) : null}
                    {selectedArc ? (
                      <p className="hint">
                        Arc <code>{selectedArc.from} → {selectedArc.to}</code>
                        {selectedArc.read ? " · read arc" : ""}
                      </p>
                    ) : null}
                  </details>
                ) : null}
              </div>
            ) : null}
            <details open className="rx-wf-inspector-section"
              data-slot="workflow-analysis-section">
              <summary>
                <ShieldCheck size={12} /> Static analysis
                {analysis ? ` (${analysis.summary.errors} errors, `
                  + `${analysis.summary.warnings} warnings)` : ""}
              </summary>
              <WorkflowAnalysisPanel report={analysis}
                error={analysisError} busy={analysisBusy}
                highlighted={highlighted}
                onHighlight={(nodes) => setHighlighted(new Set(nodes))} />
            </details>
            {!proposalMode ? (<>
            <details open className="rx-wf-inspector-section">
              <summary>Selection</summary>
              {!selection ? (
                <p className="hint">
                  Click a place, transition, or arc. Drag from a node
                  handle to connect place ↔ transition.
                </p>
              ) : null}
              {selectedPlace ? (<>
                <label className="field"><span>Place key</span>
                  <input key={selectedPlace.key} defaultValue={selectedPlace.key}
                    aria-label="Place key"
                    onBlur={(e) => renameNode("place", selectedPlace.key,
                      e.target.value)} />
                </label>
                <label className="field"><span>Label</span>
                  <input value={selectedPlace.label ?? ""}
                    aria-label="Place label"
                    onChange={(e) => patchPlace(selectedPlace.key,
                      { label: e.target.value || undefined })} />
                </label>
                <label className="hint">
                  <input type="checkbox" aria-label="Start place"
                    checked={!!selectedPlace.is_start}
                    onChange={(e) => patchPlace(selectedPlace.key,
                      { is_start: e.target.checked })} /> start place
                </label>
                <label className="hint">
                  <input type="checkbox" aria-label="End place"
                    checked={!!selectedPlace.is_end}
                    onChange={(e) => patchPlace(selectedPlace.key,
                      { is_end: e.target.checked })} /> end place
                </label>
                <label className="field"><span>Color set (token type)</span>
                  <select value={selectedPlace.color_set ?? ""}
                    aria-label="Place color set"
                    onChange={(e) => patchPlace(selectedPlace.key,
                      { color_set: e.target.value })}>
                    <option value="">(untyped)</option>
                    {colorSets.map((set) => (
                      <option key={set.name} value={set.name}>{set.name}</option>
                    ))}
                  </select>
                </label>
              </>) : null}
              {selectedTransition ? (<>
                <label className="field"><span>Transition key</span>
                  <input key={selectedTransition.key}
                    defaultValue={selectedTransition.key}
                    aria-label="Transition key"
                    onBlur={(e) => renameNode("transition",
                      selectedTransition.key, e.target.value)} />
                </label>
                <label className="field"><span>Label</span>
                  <input value={selectedTransition.label ?? ""}
                    aria-label="Transition label"
                    onChange={(e) => patchTransition(selectedTransition.key,
                      { label: e.target.value || undefined })} />
                </label>
                <label className="field"><span>Handler</span>
                  <input value={selectedTransition.handler_key ?? ""}
                    aria-label="Transition handler"
                    list="rx-wf-handler-keys" spellCheck={false}
                    onChange={(e) => patchTransition(selectedTransition.key,
                      { handler_key: e.target.value })} />
                  <datalist id="rx-wf-handler-keys">
                    {handlers.map((h) => (
                      <option key={`${h.repo_id ?? "builtin"}:${h.handler_key}`}
                        value={h.handler_key} />
                    ))}
                  </datalist>
                </label>
                {handlerIconKind(selectedTransition.handler_key) === "script" ? (
                  <ScriptEditor rest={rest}
                    handlerKey={selectedTransition.handler_key}
                    handlers={handlers}
                    onNotice={setNotice} onError={setError} />
                ) : (
                  <p className="hint">
                    {handlerIconKind(selectedTransition.handler_key) === "agent"
                      ? "Agent transition — configure it via args below."
                      : "Builtin handler — no script; configure via args."}
                  </p>
                )}
                {transitionInstructionText(selectedTransition) ? (
                  <div>
                    <span className="hint">Instruction / script</span>
                    <pre className="rx-wf-instruction" role="note"
                      data-slot="workflow-transition-instruction">
                      {transitionInstructionText(selectedTransition)}
                    </pre>
                  </div>
                ) : null}
                <JsonField key={`${selectedTransition.key}-args`}
                  label="Args JSON" value={selectedTransition.args ?? {}}
                  onApply={(value) => patchTransition(
                    selectedTransition.key, { args: value })} />
                <JsonField key={`${selectedTransition.key}-guard`}
                  label="Guard JSON" rows={3}
                  value={selectedTransition.guard ?? { op: "always" }}
                  onApply={(value) => patchTransition(
                    selectedTransition.key, { guard: value })} />
                <JsonField key={`${selectedTransition.key}-mappings`}
                  label="Output mappings JSON" rows={3}
                  value={selectedTransition.output_mappings ?? []}
                  onApply={(value) => patchTransition(
                    selectedTransition.key, { output_mappings: value })} />
                <label className="field"><span>Max attempts</span>
                  <input type="number" min={1} max={5}
                    aria-label="Transition max attempts"
                    value={selectedTransition.retry?.max_attempts ?? 1}
                    onChange={(e) => patchTransition(selectedTransition.key, {
                      retry: {
                        ...(selectedTransition.retry ?? {}),
                        max_attempts: Number(e.target.value) || 1,
                      },
                    })} />
                </label>
                <label className="field"><span>Error place</span>
                  <select value={selectedTransition.error_place ?? ""}
                    aria-label="Transition error place"
                    onChange={(e) => patchTransition(selectedTransition.key, {
                      error_place: e.target.value || undefined,
                    })}>
                    <option value="">(fail run)</option>
                    {(draft.places ?? []).map((p: any) => (
                      <option key={p.key} value={p.key}>{p.key}</option>
                    ))}
                  </select>
                </label>
              </>) : null}
              {selectedArc ? (<>
                <p className="hint">
                  Arc <code>{selectedArc.from} → {selectedArc.to}</code>
                </p>
                <label className="hint">
                  <input type="checkbox" aria-label="Read arc"
                    checked={!!selectedArc.read}
                    onChange={(e) => {
                      const next = cloneDef(draft);
                      const arc = next.arcs.find((a: any) =>
                        a.from === selectedArc.from && a.to === selectedArc.to);
                      if (arc) arc.read = e.target.checked;
                      editDraft(next);
                    }} /> read arc (inspect, don't consume)
                </label>
              </>) : null}
              {selection ? (
                <button type="button" className="btn btn-ghost"
                  onClick={() => {
                    editDraft(editorDeleteSelection(draft, selection));
                    setSelection(null);
                  }}>
                  Delete selected
                </button>
              ) : null}
            </details>

            <details open className="rx-wf-inspector-section">
              <summary>
                <SlidersHorizontal size={12} /> Parameters
              </summary>
              {(draft.params ?? []).map((param: any, index: number) => (
                <div key={index} className="rx-wf-param-row">
                  <input value={param.name} aria-label={`Param ${index} name`}
                    placeholder="name" spellCheck={false}
                    onChange={(e) => {
                      const next = cloneDef(draft);
                      next.params[index].name = e.target.value;
                      editDraft(next);
                    }} />
                  <select value={param.type}
                    aria-label={`Param ${index} type`}
                    onChange={(e) => {
                      const next = cloneDef(draft);
                      next.params[index].type = e.target.value;
                      editDraft(next);
                    }}>
                    {["string", "number", "integer", "boolean", "object",
                      "array", "secret_ref"].map((type) => (
                      <option key={type} value={type}>{type}</option>
                    ))}
                  </select>
                  <label className="hint" title="Required">
                    <input type="checkbox"
                      aria-label={`Param ${index} required`}
                      checked={!!param.required}
                      onChange={(e) => {
                        const next = cloneDef(draft);
                        next.params[index].required = e.target.checked;
                        editDraft(next);
                      }} /> req
                  </label>
                  <IconBtn label={`Remove param ${param.name || index}`}
                    onClick={() => {
                      const next = cloneDef(draft);
                      next.params.splice(index, 1);
                      editDraft(next);
                    }}><Trash2 size={13} /></IconBtn>
                  <input className="rx-wf-param-default"
                    aria-label={`Param ${index} default`}
                    placeholder="default (JSON or text)"
                    defaultValue={param.default === undefined ? ""
                      : typeof param.default === "string" ? param.default
                      : JSON.stringify(param.default)}
                    key={`${index}-${JSON.stringify(param.default ?? null)}`}
                    onBlur={(e) => {
                      const next = cloneDef(draft);
                      const raw = e.target.value.trim();
                      if (!raw) delete next.params[index].default;
                      else {
                        try { next.params[index].default = JSON.parse(raw); }
                        catch { next.params[index].default = raw; }
                      }
                      editDraft(next);
                    }} />
                </div>
              ))}
              <button type="button" className="btn btn-ghost"
                onClick={() => {
                  const next = cloneDef(draft);
                  next.params = [...(next.params ?? []),
                    { name: `param${(next.params?.length ?? 0) + 1}`,
                      type: "string" }];
                  editDraft(next);
                }}>
                Add parameter
              </button>
            </details>

            <details className="rx-wf-inspector-section">
              <summary><Variable size={12} /> Variables</summary>
              {variables.length ? (
                <ul className="rx-wf-variable-list">
                  {variables.map((variable) => (
                    <li key={variable.pointer}>
                      <code>{variable.pointer}</code>
                      <span className="hint"> {variable.origin}</span>
                    </li>
                  ))}
                </ul>
              ) : <p className="hint">No variables referenced yet.</p>}
            </details>

            <details className="rx-wf-inspector-section">
              <summary><Palette size={12} /> Color sets</summary>
              {colorSets.map((set) => (
                <div key={set.name} className="rx-wf-colorset-row">
                  <span className="rx-wf-token-dot" aria-hidden
                    style={{ background: `hsl(${colorSetHue(set.name)} 70% 55%)` }} />
                  <input defaultValue={set.name} key={set.name}
                    aria-label={`Color set ${set.name}`}
                    onBlur={(e) => {
                      const renamed = e.target.value.trim();
                      if (!renamed || renamed === set.name) return;
                      editDraft(editorRenameColorSet(draft, set.name, renamed));
                      setExtraColorSets((prev) => prev.map(
                        (name) => name === set.name ? renamed : name));
                    }} />
                  <span className="hint">
                    {set.places.length
                      ? set.places.join(", ") : "unused"}
                  </span>
                </div>
              ))}
              <NewColorSet onAdd={(name) => {
                setExtraColorSets((prev) =>
                  prev.includes(name) ? prev : [...prev, name]);
                if (selectedPlace) {
                  patchPlace(selectedPlace.key, { color_set: name });
                }
              }} />
              <p className="hint">
                A color set types the tokens a place holds; assign it
                from the place's Selection section.
              </p>
            </details>

            <details className="rx-wf-inspector-section">
              <summary>Token lake</summary>
              <TokenLakePanel rest={rest} />
            </details>

            {run ? (
            <details className="rx-wf-inspector-section"
              data-slot="workflow-run-details">
              <summary>Run details</summary>
              <p className="hint" role="status" data-slot="workflow-run-status">
                {run.mode === "dry_run" ? "Dry run" : "Run"} {run.status}
                {" "}· revision {run.template_revision}
                {cancelState(run) !== "none"
                  ? ` · cancellation ${cancelState(run)}` : ""}
              </p>
              {workflowRunFailureText(run) ? (
                <p className="rx-error" role="alert"
                  data-slot="workflow-run-failure">
                  {workflowRunFailureText(run)}
                </p>
              ) : null}
              {workflowRunResultText(run) ? (
                <pre className="rx-workflow-result" role="status"
                  data-slot="workflow-run-result">
                  {workflowRunResultText(run)}
                </pre>
              ) : null}
              {!TERMINAL.includes(run.status) ? (
                <button type="button" className="btn btn-ghost"
                  onClick={() => void cancelRun()}>
                  Cancel run
                </button>
              ) : null}
              {run.dry_run ? <DryRunPanel dry={run.dry_run} /> : null}
              <AgentTaskPanel rest={rest} run={run}
                onChanged={() => void watchRun(run.workflow_run_id)} />
              <WorkflowTelemetryPanel rest={rest} run={run}
                onChanged={() => void watchRun(run.workflow_run_id)} />
              {events.length ? (
                <p className="hint" data-slot="workflow-run-events">
                  Events: {events.join(" → ")}
                </p>
              ) : null}
            </details>
            ) : null}
            </>) : null}
          </aside>
        ) : null}
      </div>

      {notice ? <p className="hint rx-wf-status" role="status">{notice}</p> : null}
      {error ? <p className="rx-error rx-wf-status" role="alert">{error}</p> : null}
    </div>
  );
}

function NewColorSet({ onAdd }: { onAdd: (name: string) => void }) {
  const [name, setName] = useState("");
  return (
    <div className="rx-wf-colorset-row">
      <input value={name} aria-label="New color set" placeholder="new color set"
        onChange={(e) => setName(e.target.value)} />
      <button type="button" className="btn btn-ghost"
        disabled={!name.trim()}
        onClick={() => { onAdd(name.trim()); setName(""); }}>
        Add
      </button>
    </div>
  );
}

/**
 * Script source for a registered (script) handler, editable in the
 * inspector — never inside the transition box. Saving writes a
 * draft revision into the handler's registry repo (branch, no
 * commit/push); the published workflow keeps its pinned handler
 * until the draft is committed/merged in the Handlers dialog.
 */
function ScriptEditor({ rest, handlerKey, handlers, onNotice, onError }: {
  rest: RestFn;
  handlerKey: string;
  handlers: HandlerSummary[];
  onNotice: (text: string) => void;
  onError: (text: string) => void;
}) {
  const summary = handlers.find((h) => h.handler_key === handlerKey && h.repo_id);
  const [detail, setDetail] = useState<HandlerSummary | null>(null);
  const [source, setSource] = useState("");
  const [loadedKey, setLoadedKey] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    setDetail(null);
    setLoadedKey("");
    if (!summary?.repo_id) return;
    void (async () => {
      try {
        const res = await rest(
          `/handler-repos/${encodeURIComponent(summary.repo_id!)}`
          + `/handlers/${encodeURIComponent(handlerKey)}`);
        if (!live) return;
        if (!res.ok) {
          onError(formatWorkflowError(await res.json().catch(() => null),
            `Handler detail failed (${res.status})`));
          return;
        }
        const body = await res.json().catch(() => null);
        const found = (body?.item ?? body) as HandlerSummary;
        if (!live || !found?.handler_key) return;
        setDetail({ ...summary, ...found });
        setSource(found.source ?? "");
        setLoadedKey(handlerKey);
      } catch (e: any) {
        if (live) onError(`Handler detail failed: ${e?.message ?? e}`);
      }
    })();
    return () => { live = false; };
    // summary identity changes with the catalogue; key+repo drive it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rest, handlerKey, summary?.repo_id]);

  if (!summary?.repo_id) {
    return (
      <p className="hint" data-slot="workflow-script-editor">
        Script handler <code>{handlerKey}</code> is not in a registered
        repository yet — register it in the Handlers dialog to edit
        its source here.
      </p>
    );
  }
  if (loadedKey !== handlerKey || !detail) {
    return <p className="hint" role="status">Loading script…</p>;
  }
  const dirty = source !== (detail.source ?? "");
  const save = async () => {
    const split = splitHandlerKey(handlerKey);
    if (!split) { onError(`Cannot split handler key ${handlerKey}`); return; }
    const permissions = (detail.permissions
      && !Array.isArray(detail.permissions)) ? detail.permissions : {};
    const form: DraftForm = {
      repoId: summary.repo_id!,
      namespace: split.namespace,
      name: split.name,
      language: (["python", "typescript", "bash"].includes(
        detail.language ?? "") ? detail.language : "python") as HandlerLanguage,
      version: detail.version ?? "",
      description: detail.description ?? "",
      effectClass: (["pure", "local_idempotent",
        "external_non_idempotent"].includes(detail.effect_class ?? "")
        ? detail.effect_class : "pure") as EffectClass,
      mutating: !!detail.mutating,
      network: !!permissions.network,
      workspace: (["none", "read", "write"].includes(
        String(permissions.workspace ?? "none"))
        ? permissions.workspace : "none") as WorkspacePermission,
      env: Array.isArray(permissions.env) ? permissions.env.join(", ") : "",
      source,
      inputSchema: JSON.stringify(detail.input_schema
        ?? { type: "object", properties: {} }),
      outputSchema: JSON.stringify(detail.output_schema
        ?? { type: "object", properties: {} }),
      tags: (detail.tags ?? []).join(", "),
    };
    setBusy(true);
    onError("");
    try {
      const res = await rest(
        `/handler-repos/${encodeURIComponent(summary.repo_id!)}/drafts`,
        { method: "POST", body: JSON.stringify(buildDraftPayload(form)) });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        onError(formatWorkflowError(body,
          `Script draft save failed (${res.status})`));
        return;
      }
      setDetail({ ...detail, source });
      onNotice(`Script draft saved for ${handlerKey}`
        + `${body?.branch ? ` on branch ${body.branch}` : ""}`
        + " — commit/merge it in the Handlers dialog to activate; "
        + "published workflows keep their pinned handler.");
    } catch (e: any) {
      onError(`Script draft save failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div data-slot="workflow-script-editor">
      <label className="field">
        <span>
          Script · {detail.language ?? "python"}
          {detail.version ? ` · v${detail.version}` : ""}
          {dirty ? " · edited" : ""}
        </span>
        <CodeEditor value={source} rows={12}
          language={detail.language ?? "python"}
          ariaLabel={`Script source for ${handlerKey}`}
          onChange={setSource} />
      </label>
      <button type="button" className="btn btn-ghost"
        disabled={busy || !dirty} onClick={() => void save()}>
        Save script as draft revision
      </button>
    </div>
  );
}
