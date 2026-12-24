import React, { useEffect, useRef, useState } from "react";
import {
  ArrowRight, Check, ChevronLeft, Download, Eye, FileText, Lightbulb,
  ShieldAlert, X,
} from "lucide-react";
import { ThreadPrimitive } from "@assistant-ui/react";
import {
  useAgUiInterrupts, useAgUiSubmitInterruptResponses,
} from "@assistant-ui/react-ag-ui";
import { useAcpState } from "./elements.js";

/**
 * Agents section of assistant-ui /elements (57–65), RAXOR-bound:
 * 57 Agent plan + 58 Subagent list + 59 Task card + 60 Agent status
 * live in elements.tsx (plan/subagents/status); 61 Approval card,
 * 62 Option list, 63 Question flow, 64 Recommendation card and
 * 65 Artifact card live here. See docs/ASSISTANT-UI-ELEMENTS.md.
 */

// ---------- 61 Approval card ----------
export function ApprovalCard({ title, subtitle, capability, targetPath,
  rawInput, destructive, decided, busy, onDecide, autoFocus = true }: {
  title: string; subtitle?: string; capability?: string;
  targetPath?: string; rawInput?: any; destructive?: boolean;
  decided?: string; busy?: boolean;
  onDecide: (decision: string) => void; autoFocus?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => { if (autoFocus) ref.current?.focus(); }, [autoFocus]);
  return (
    <div ref={ref} tabIndex={-1}
      className={`rx-approval${destructive ? " rx-approval-destructive" : ""}`}
      role="alertdialog" aria-label="Approval required"
      data-slot="approval-card"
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
