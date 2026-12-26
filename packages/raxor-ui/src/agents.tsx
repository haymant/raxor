import React, { useCallback, useContext, useEffect, useRef, useState } from "react";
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
}

/** ACP toolCall.content diff blocks first; rawInput unified-diff
 *  string as fallback for agents that only send that. */
export function extractApprovalDiffs(toolCall: any): ApprovalDiff[] {
  const content = Array.isArray(toolCall?.content) ? toolCall.content : [];
  const diffs = content
    .filter((c: any) => c?.type === "diff" && c?.path)
    .map((c: any) => ({
      path: String(c.path),
      oldText: c.oldText ?? null,
      newText: c.newText ?? null,
    }));
  if (diffs.length) return diffs;
  const raw = toolCall?.rawInput;
  const unified = typeof raw?.diff === "string" ? raw.diff
    : typeof raw?.patch === "string" ? raw.patch : "";
  if (!unified.trim()) return [];
  // Split a unified diff into per-file sections on diff --git / ---.
  const sections: ApprovalDiff[] = [];
  let current: string[] = [];
  let path = raw?.path ?? "diff";
  const flush = () => {
    if (current.length) sections.push({ path, unified: current.join("\n") });
    current = [];
  };
  for (const line of unified.split("\n")) {
    const git = line.match(/^diff --git a\/(.+?) b\/(.+)$/);
    if (git) { flush(); path = git[2]; }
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

/** Expandable per-file diffs inside an approval surface (read-only). */
export function ApprovalDiffs({ toolCall }: { toolCall: any }) {
  const diffs = extractApprovalDiffs(toolCall);
  if (!diffs.length) return null;
  return (
    <div className="rx-approval-diffs" data-slot="approval-diffs">
      {diffs.map((d, i) => {
        const { added, removed } = diffStats(d);
        return (
          <details key={`${d.path}-${i}`} className="rx-approval-diff"
            data-slot="approval-diff-file">
            <summary>
              <code>{d.path}</code>
              <span className="rx-diff-added">+{added}</span>
              <span className="rx-diff-removed">−{removed}</span>
            </summary>
            <CodeBlock code={unifiedDiffText(d)} language="diff" />
          </details>
        );
      })}
    </div>
  );
}

// ---------- 61 Approval card ----------
export function ApprovalCard({ title, subtitle, capability, targetPath,
  rawInput, toolCall, destructive, decided, busy, onDecide, autoFocus = true,
  anchorId }: {
  title: string; subtitle?: string; capability?: string;
  targetPath?: string; rawInput?: any; toolCall?: any; destructive?: boolean;
  decided?: string; busy?: boolean;
  onDecide: (decision: string) => void; autoFocus?: boolean;
  /** History anchor (approval:<id>) for diagram scroll-to-element. */
  anchorId?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => { if (autoFocus) ref.current?.focus(); }, [autoFocus]);
  return (
    <div ref={ref} tabIndex={-1}
      className={`rx-approval${destructive ? " rx-approval-destructive" : ""}`}
      role="alertdialog" aria-label="Approval required"
      data-slot="approval-card"
      data-rx-anchor={anchorId ? `approval:${anchorId}` : undefined}
      data-variant={destructive ? "destructive" : "default"}
      onKeyDown={(e) => {
        if (busy || decided) return;
        if (e.key === "a" || e.key === "A") onDecide("allow_once");
        if (e.key === "Escape") onDecide("deny");
      }}>
      <div className="rx-approval-head">
        <span className="rx-approval-icon" aria-hidden>
          <ShieldAlert size={16} />
        </span>
        <span>
          <span className="rx-approval-title">{title}</span>
          {subtitle ? <span className="rx-approval-subtitle">{subtitle}</span> : null}
        </span>
      </div>
      <dl className="rx-spec rx-approval-details">
        {capability ? <><dt>Capability</dt><dd><code>{capability}</code></dd></> : null}
        {targetPath ? <><dt>Target</dt><dd><code>{targetPath}</code></dd></> : null}
      </dl>
      {/* C6: read-only per-file diff expansion; decision below is
          still the single durable gate for the whole tool call. */}
      <ApprovalDiffs toolCall={toolCall} />
      {rawInput ? (
        <pre className="rx-code">{JSON.stringify(rawInput, null, 2)}</pre>
      ) : null}
      {decided ? (
        <div className="rx-approval-receipt" role="status">
          <Check size={14} aria-hidden /> Decided: {decided.replace("_", " ")}
        </div>
      ) : (
        <div className="rx-approval-actions">
          <button disabled={busy} onClick={() => onDecide("allow_once")}
            title="Allow once (A)">Allow Once</button>
          <button disabled={busy} onClick={() => onDecide("always_allow")}>
            Always Allow
          </button>
          <button className="rx-danger" disabled={busy}
            onClick={() => onDecide("deny")} title="Deny (Esc)">Deny</button>
        </div>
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
  useEffect(() => {
    if (!approvalId || !agent?.rest) return;
    let live = true;
    void agent.rest(`/approvals/${approvalId}`)
      .then(async (r: Response) => {
        if (!r.ok) return;
        const row = await r.json().catch(() => null);
        if (live && row && row.status !== "pending")
          setDecided(row.scope || row.status);
      })
      .catch(() => undefined);
    return () => { live = false; };
  }, [agent, approvalId]);
  if (!approvalId) return null;
  const decide = async (decision: string) => {
    setBusy(true);
    setError("");
    try {
      const res = await agent.rest(`/approvals/${approvalId}/decision`, {
        method: "POST",
        body: JSON.stringify({ decision }),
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
        destructive={data.capability === "shell.exec"
          || data.capability === "fs.write"}
        decided={decided || undefined}
        busy={busy}
        autoFocus={false}
        onDecide={(d) => void decide(d)} />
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
  decide: (approvalId: string, decision: string) => Promise<void>;
}
const ApprovalDecisionCtx = React.createContext<ApprovalDecisionState | null>(null);

export function ApprovalDecisionProvider({ agent, onRegister, children }: {
  agent: any;
  onRegister?: (decide: ((id: string, d: string) => Promise<void>) | null) => void;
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

  const decide = useCallback(async (approvalId: string, decision: string) => {
    setBusy(true);
    setError("");
    try {
      const res = await agent.rest(`/approvals/${approvalId}/decision`, {
        method: "POST",
        body: JSON.stringify({ decision }),
      });
      if (!res.ok) throw new Error(`decision failed (${res.status})`);
      const next = { ...decisionsRef.current, [approvalId]: decision };
      setDecisions(next);
      const open = interruptsRef.current;
      if (open.length && open.every((i: any) => next[i.id])) {
        await submit(open.map((i: any) => ({
          interruptId: i.id,
          status: "resolved" as const,
          payload: { approvalId: i.id, decision: next[i.id] },
        })));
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
            destructive={capability === "shell.exec" || capability === "fs.write"}
            decided={ctx.decisions[i.id]}
            busy={ctx.busy}
            onDecide={(d) => void ctx.decide(i.id, d).catch(() => undefined)} />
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
  onDecideCurrent?: ((id: string, d: string) => Promise<void>) | null;
  onClose: () => void;
  onOpenConversation: (id: string) => void;
}) {
  const [approvals, setApprovals] = useState<any[]>([]);
  const [elicitations, setElicitations] = useState<any[]>([]);
  const [busyId, setBusyId] = useState("");
  const [error, setError] = useState("");
  const [choices, setChoices] = useState<Record<string, string>>({});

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

  const decideApproval = async (row: any, decision: string) => {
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
          body: JSON.stringify({ decision }),
        });
        if (!res.ok) throw new Error(`decision failed (${res.status})`);
      } else if (row.conversation_id === conversationId && onDecideCurrent) {
        await onDecideCurrent(row.id, decision);
      } else {
        const res = await agent.rest(`/approvals/${row.id}/decision`, {
          method: "POST",
          body: JSON.stringify({ decision }),
        });
        if (!res.ok) throw new Error(`decision failed (${res.status})`);
        await agent.resumeGate(row.conversation_id, [{
          interruptId: row.id, status: "resolved",
          payload: { approvalId: row.id, decision },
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
        const target = row.target_json ?? {};
        const current = row.conversation_id === conversationId;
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
              <button disabled={busyId === row.id}
                onClick={() => void decideApproval(row, "allow_once")}>
                Allow Once</button>
              <button disabled={busyId === row.id}
                onClick={() => void decideApproval(row, "always_allow")}>
                Always Allow</button>
              <button className="rx-danger" disabled={busyId === row.id}
                onClick={() => void decideApproval(row, "deny")}>Deny</button>
              {!current ? (
                <button className="ghost-btn"
                  onClick={() => onOpenConversation(row.conversation_id)}>
                  Open</button>
              ) : null}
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
