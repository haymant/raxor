import React, { useEffect, useRef } from "react";
import { EditorView, basicSetup } from "codemirror";
import { Compartment, EditorState, StateEffect, StateField,
  RangeSetBuilder } from "@codemirror/state";
import { Decoration, GutterMarker, gutter, hoverTooltip,
  type DecorationSet } from "@codemirror/view";
import { StreamLanguage } from "@codemirror/language";
import { rxCodeTheme } from "./codeEditor.js";
import type { HandlerSummary } from "./handlers.js";

/**
 * Workflow DSL editor (RSI-PLAN §4, Wave 2).
 *
 * Highlighting is a CodeMirror StreamLanguage (hand-written token
 * stream), NOT a Lezer grammar — labelled honestly; a Lezer grammar
 * remains a possible later upgrade. Completion is served through
 * the `languageData` facet that basicSetup's autocompletion reads,
 * hover through `hoverTooltip`, and lint diagnostics are rendered
 * as underline decorations + gutter markers + a clickable list.
 * All validation is server-side (`POST /workflows/dsl/check`); this
 * file never re-implements the DSL parser/validator in TypeScript.
 */

export interface DslDiagnostic {
  line: number;
  col: number;
  severity: "error" | "warning" | "info" | string;
  code: string;
  message: string;
  transitions?: string[];
  places?: string[];
  path?: string;
}

export interface DslSpan { transition: string; line: number; col: number }

export interface DslCheckResult {
  ok: boolean;
  diagnostics: DslDiagnostic[];
  name: string | null;
  definition: any | null;
  contracts: any[];
  source_spans: DslSpan[];
  analysis: any | null;
}

export const DSL_STRUCTURE_KEYWORDS = [
  "workflow", "param", "bounds", "seq", "parallel", "choice",
  "when", "else", "step", "net", "place", "transition", "arc",
  "handler", "agent_task", "subworkflow",
] as const;

export const DSL_CLAUSE_KEYWORDS = [
  "label", "requires", "ensures", "effects", "guard", "join",
  "retry", "timeout", "delay", "on_error", "map", "pin",
] as const;

export const DSL_EFFECT_ATOMS = [
  "pure", "local_idempotent", "external_non_idempotent",
  "fs.read", "fs.write", "network", "gpu", "approval",
] as const;

export const DSL_PARAM_TYPES = [
  "string", "number", "integer", "boolean", "object", "array",
  "secret_ref",
] as const;

export const DSL_KEYWORD_DOCS: Record<string, string> = {
  workflow: "workflow <name> { … } — one workflow skeleton; compiles to the template IR.",
  param: "param <name>: <type> [required] [= default] [\"description\"]; — typed workflow parameter. secret_ref values are references, never plaintext.",
  bounds: "bounds max_tokens=<n> max_dynamic_nodes=<n> max_depth=<n>;",
  seq: "seq { step …; step … } — sequential composition.",
  parallel: "parallel [join <policy>] { … } — fork/join via explicit builtin.map/builtin.join transitions.",
  choice: "choice { when <expr> => node; else => node } — branches compete for the entry token; when-expressions become guards.",
  step: "step <key> = handler <key>(args) clauses…; — one transition.",
  net: "net { place/transition/arc … } — explicit Petri net; the decompiler's canonical form.",
  place: "place <key> [start] [end] [color <set>] [label \"…\"]; — token place (net form).",
  transition: "transition <key> = handler <key>(args) clauses…; — one transition (net form).",
  arc: "arc <from> -> <to>; or arc <place> -read-> <transition>; — bipartite arcs only.",
  handler: "handler <dotted.key>[@version](args) — deterministic or script handler from the registry; pinned at publish.",
  agent_task: "agent_task(profile_id = \"…\", instruction = \"…\") — judgement leaf (raxor.agent_task); contract-monitored from Wave 3.",
  subworkflow: "subworkflow <name>(args) — compiles to raxor.subworkflow; dispatch is Wave 4, validation rejects it until then.",
  requires: "requires <expr> — precondition over params./tokens.<place>.; also projected to the runtime guard.",
  ensures: "ensures <expr> — postcondition over output./params.; declaration until Wave 3 runtime monitoring.",
  effects: "effects [pure|local_idempotent|external_non_idempotent|fs.read|fs.write|network|gpu|approval] — declared effect atoms; cross-checked at publish from Wave 3.",
  guard: "guard <expr> — explicit enablement guard over params./tokens.",
  join: "join all|any|quorum <n>|best_effort [ms] — join policy for parallel/multi-input transitions.",
  retry: "retry <attempts> [backoff <ms>]",
  timeout: "timeout <ms>",
  delay: "delay <ms>",
  on_error: "on_error <place> — route failures to an error place.",
  map: "map \"<to-pointer>\" <- \"<from-pointer>\" | literal — output mapping.",
  pin: "pin … — explicit handler pin (registry/version/commit/hash); usually auto-pinned at publish.",
  exists: "exists(params.x) / exists(tokens.<place>.y) / exists(output.z) — existence contract/guard atom.",
};

export interface DslCompletionContextData {
  handlers: HandlerSummary[];
  params: { name: string; type?: string }[];
  places: string[];
}

export interface DslCompletionOption {
  label: string;
  type: string;
  detail?: string;
  info?: string;
  apply?: string;
}

/** Pure completion logic (unit-tested): given the document and
 *  cursor offset, what to offer and from where. Context is read
 *  from the text before the cursor on the current line — handler
 *  keys after `handler`, effect atoms inside `effects […]`, param
 *  names after `params.`, place keys after `tokens.`, contract
 *  roots after requires/ensures/guard, clause keywords after a
 *  leaf, structure keywords otherwise. */
export function dslCompletions(
  doc: string, pos: number, ctx: DslCompletionContextData,
): { from: number; options: DslCompletionOption[] } | null {
  const before = doc.slice(0, pos);
  const lineStart = before.lastIndexOf("\n") + 1;
  const line = before.slice(lineStart);
  const wordMatch = line.match(/[A-Za-z0-9_.-]*$/);
  const word = wordMatch ? wordMatch[0] : "";
  const from = pos - word.length;
  const kw = (label: string): DslCompletionOption => ({
    label, type: "keyword", info: DSL_KEYWORD_DOCS[label],
  });

  if (/\bhandler\s+[A-Za-z0-9_.-]*$/.test(line)) {
    return {
      from,
      options: ctx.handlers.map((h) => ({
        label: h.handler_key,
        type: "function",
        detail: [h.effect_class, h.version ? `v${h.version}` : null,
          h.namespace].filter(Boolean).join(" · ") || undefined,
        info: h.description ?? undefined,
      })),
    };
  }
  const effectsMatch = line.match(/\beffects\s*\[([^\]]*)$/);
  if (effectsMatch) {
    const present = new Set(
      effectsMatch[1].split(",").map((s) => s.trim()).filter(Boolean));
    return {
      from,
      options: DSL_EFFECT_ATOMS.filter((a) => !present.has(a))
        .map((a) => ({ label: a, type: "atom",
          info: DSL_KEYWORD_DOCS.effects })),
    };
  }
  if (/\bparams\.[A-Za-z0-9_-]*$/.test(line)) {
    const dotFrom = pos - (line.match(/params\.([A-Za-z0-9_-]*)$/)?.[1].length ?? 0);
    return {
      from: dotFrom,
      options: ctx.params.map((p) => ({
        label: p.name, type: "variable", detail: p.type,
      })),
    };
  }
  if (/\btokens\.[A-Za-z0-9_-]*$/.test(line)) {
    const dotFrom = pos - (line.match(/tokens\.([A-Za-z0-9_-]*)$/)?.[1].length ?? 0);
    return {
      from: dotFrom,
      options: ctx.places.map((p) => ({ label: p, type: "variable",
        detail: "place" })),
    };
  }
  if (/\bparam\s+[A-Za-z0-9_-]+\s*:\s*[A-Za-z_]*$/.test(line)) {
    return { from, options: DSL_PARAM_TYPES.map((t) => ({
      label: t, type: "type" })) };
  }
  const clause = line.match(/\b(requires|ensures|guard)\b[^;]*$/);
  if (clause && /(?:requires|ensures|guard|&&|\|\||!|\()\s*[A-Za-z0-9_.]*$/.test(line)) {
    const roots = clause[1] === "ensures"
      ? ["output.", "params."] : ["params.", "tokens."];
    return {
      from,
      options: [
        { label: "exists(", type: "function",
          info: DSL_KEYWORD_DOCS.exists },
        ...roots.map((r) => ({ label: r, type: "variable" })),
      ],
    };
  }
  if (/\b(?:step|transition)\s+[A-Za-z0-9_-]+\s*=\s*[A-Za-z_]*$/.test(line)) {
    return { from, options: ["handler", "agent_task", "subworkflow"]
      .map(kw) };
  }
  if (/=\s*(?:handler|agent_task|subworkflow)\b[^;]*\)\s*(?:[A-Za-z_]+\s+[^;]*?)?[A-Za-z_]*$/.test(line)
      && line.includes(")")) {
    return { from, options: DSL_CLAUSE_KEYWORDS.map(kw) };
  }
  if (/^\s*[A-Za-z_]*$/.test(line)) {
    return {
      from,
      options: [...DSL_STRUCTURE_KEYWORDS, ...DSL_CLAUSE_KEYWORDS].map(kw),
    };
  }
  return { from, options: [...DSL_STRUCTURE_KEYWORDS,
    ...DSL_CLAUSE_KEYWORDS].map(kw) };
}

/** Hover text for a word: handler spec summary from the registry
 *  list, keyword/contract docs, param type, effect atom. */
export function dslHoverText(
  word: string, ctx: DslCompletionContextData,
): string | null {
  const handler = ctx.handlers.find((h) => h.handler_key === word);
  if (handler) {
    const lines = [handler.handler_key];
    if (handler.description) lines.push(handler.description);
    const meta = [
      handler.effect_class ? `effects: ${handler.effect_class}` : null,
      handler.version ? `version: ${handler.version}` : null,
      handler.namespace ? `namespace: ${handler.namespace}` : null,
      handler.commit_sha
        ? `commit: ${String(handler.commit_sha).slice(0, 12)}` : null,
      handler.repo_name ? `registry: ${handler.repo_name}` : null,
    ].filter(Boolean);
    if (meta.length) lines.push(meta.join(" · "));
    const title = (schema: unknown) => {
      const t = (schema as any)?.title;
      return typeof t === "string" && t ? t : null;
    };
    const io = [title(handler.input_schema), title(handler.output_schema)]
      .filter(Boolean);
    if (io.length) lines.push(`schemas: ${io.join(" → ")}`);
    return lines.join("\n");
  }
  if (DSL_KEYWORD_DOCS[word]) return DSL_KEYWORD_DOCS[word];
  if ((DSL_EFFECT_ATOMS as readonly string[]).includes(word)) {
    return `effect atom: ${word}\n${DSL_KEYWORD_DOCS.effects}`;
  }
  const param = ctx.params.find((p) => p.name === word);
  if (param) return `param ${param.name}${param.type ? `: ${param.type}` : ""}`;
  if (ctx.places.includes(word)) return `place ${word}`;
  return null;
}

/** Document range for a diagnostic: the word at line/col, else a
 *  one-char range at the clamped position. */
export function diagnosticRange(
  doc: string, diag: Pick<DslDiagnostic, "line" | "col">,
): { from: number; to: number } {
  const lines = doc.split("\n");
  const lineNo = Math.min(Math.max(1, diag.line), Math.max(1, lines.length));
  const lineText = lines[lineNo - 1] ?? "";
  const lineStart = lines.slice(0, lineNo - 1)
    .reduce((n, l) => n + l.length + 1, 0);
  const col = Math.min(Math.max(1, diag.col), lineText.length + 1);
  const rest = lineText.slice(col - 1);
  const word = rest.match(/^[A-Za-z0-9_.-]+/)?.[0];
  const from = lineStart + col - 1;
  return { from, to: from + Math.max(1, word?.length ?? 1) };
}

/** Step/transition whose source span is at or before `line`
 *  (editor cursor → diagram selection). */
export function stepAtLine(spans: DslSpan[], line: number): string | null {
  let best: DslSpan | null = null;
  for (const span of spans) {
    if (span.line <= line && (!best || span.line > best.line)) best = span;
  }
  return best?.transition ?? null;
}

export function spanForTransition(
  spans: DslSpan[], key: string,
): DslSpan | null {
  return spans.find((s) => s.transition === key) ?? null;
}

/** Fallback diagram→editor lookup when spans are absent/stale:
 *  find the `step <key>` / `transition <key>` line in the text. */
export function findStepLine(source: string, key: string): number | null {
  const escaped = key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = source.match(
    new RegExp(`^[^\\S\\n]*(?:step|transition)\\s+${escaped}\\b`, "m"));
  if (!match || match.index === undefined) return null;
  return source.slice(0, match.index).split("\n").length;
}

// ---- StreamLanguage highlighting (not a Lezer grammar) ----

const STRUCTURE = new Set<string>(DSL_STRUCTURE_KEYWORDS);
const CLAUSES = new Set<string>(DSL_CLAUSE_KEYWORDS);
const TYPES = new Set<string>(DSL_PARAM_TYPES);
const ATOMS = new Set(["true", "false", "null", "required", "start",
  "end", "color", "when", "else", "all", "any", "quorum",
  "best_effort", "backoff", "in"]);

export const dslStreamParser = {
  name: "raxor-workflow-dsl",
  token(stream: any): string | null {
    if (stream.eatSpace()) return null;
    if (stream.match("//")) {
      stream.skipToEnd();
      return "comment";
    }
    const ch = stream.peek();
    if (ch === '"') {
      stream.next();
      let escaped = false;
      while (!stream.eol()) {
        const c = stream.next();
        if (escaped) escaped = false;
        else if (c === "\\") escaped = true;
        else if (c === '"') break;
      }
      return "string";
    }
    if (/[0-9]/.test(ch)) {
      stream.match(/^[0-9]+(?:\.[0-9]+)?/);
      return "number";
    }
    if (/[A-Za-z_]/.test(ch)) {
      const word = stream.match(/^[A-Za-z_][A-Za-z0-9_-]*/)?.[0] ?? "";
      // Dotted handler keys / effect atoms / paths.
      if (stream.peek() === "." && /[A-Za-z_]/.test(stream.string[stream.pos + 1] ?? "")) {
        stream.match(/^(?:\.[A-Za-z_][A-Za-z0-9_-]*)+/);
        const full = stream.current();
        if ((DSL_EFFECT_ATOMS as readonly string[]).includes(full)) {
          return "atom";
        }
        return /^(params|tokens|output)\./.test(full)
          ? "variable-2" : "builtin";
      }
      if (STRUCTURE.has(word)) return "keyword";
      if (CLAUSES.has(word)) return "qualifier";
      if (TYPES.has(word)) return "type";
      if (ATOMS.has(word)) return "atom";
      if (word === "exists") return "builtin";
      return "variable";
    }
    if (stream.match("->") || stream.match("-read->")
        || stream.match("=>") || stream.match("==")
        || stream.match("!=") || stream.match("&&")
        || stream.match("||") || stream.match("<-")) {
      return "operator";
    }
    stream.next();
    return /[{}()[\];,:]/.test(ch) ? "punctuation" : "operator";
  },
  languageData: {
    commentTokens: { line: "//" },
    closeBrackets: { brackets: ["(", "[", "{", '"'] },
  },
};

const dslLanguage = StreamLanguage.define(dslStreamParser as any);

// ---- diagnostics + selected-line decorations ----

interface DiagState {
  decorations: DecorationSet;
  markers: ReturnType<RangeSetBuilder<GutterMarker>["finish"]>;
}

const setDiagnostics = StateEffect.define<DslDiagnostic[]>();
const setSelectedLine = StateEffect.define<number | null>();

class DiagnosticMarker extends GutterMarker {
  constructor(private severity: string, private title: string) {
    super();
  }
  override toDOM() {
    const el = document.createElement("span");
    el.className = `rx-dsl-diag-marker rx-dsl-diag-marker-${this.severity}`;
    el.textContent = this.severity === "error" ? "!" : "i";
    el.title = this.title;
    return el;
  }
}

const diagField = StateField.define<DiagState>({
  create: () => ({
    decorations: Decoration.none,
    markers: new RangeSetBuilder<GutterMarker>().finish(),
  }),
  update(value, tr) {
    let next = value;
    if (tr.docChanged) {
      next = {
        decorations: next.decorations.map(tr.changes),
        markers: next.markers.map(tr.changes),
      };
    }
    for (const effect of tr.effects) {
      if (effect.is(setDiagnostics)) {
        const doc = tr.state.doc.toString();
        const marks = effect.value
          .map((d) => ({ d, range: diagnosticRange(doc, d) }))
          .sort((a, b) => a.range.from - b.range.from);
        const decoBuilder = new RangeSetBuilder<Decoration>();
        const markerBuilder = new RangeSetBuilder<GutterMarker>();
        const seenLines = new Set<number>();
        for (const { d, range } of marks) {
          decoBuilder.add(range.from, Math.min(range.to, doc.length),
            Decoration.mark({
              class: `rx-dsl-diag rx-dsl-diag-${d.severity}`,
              attributes: {
                title: `${d.severity} ${d.line}:${d.col} [${d.code}] ${d.message}`,
                "data-diagnostic-code": d.code,
                "data-diagnostic-severity": d.severity,
              },
            }));
          const line = tr.state.doc.lineAt(
            Math.min(range.from, doc.length)).number;
          if (!seenLines.has(line)) {
            seenLines.add(line);
            markerBuilder.add(
              tr.state.doc.line(line).from,
              tr.state.doc.line(line).from,
              new DiagnosticMarker(d.severity,
                `${d.severity} [${d.code}] ${d.message}`));
          }
        }
        next = {
          decorations: decoBuilder.finish(),
          markers: markerBuilder.finish(),
        };
      }
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field,
    (v) => v.decorations),
});

const selectedLineField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    let next = tr.docChanged ? value.map(tr.changes) : value;
    for (const effect of tr.effects) {
      if (effect.is(setSelectedLine)) {
        if (effect.value === null
            || effect.value > tr.state.doc.lines) {
          next = Decoration.none;
        } else {
          const line = tr.state.doc.line(effect.value);
          next = Decoration.set([
            Decoration.line({ class: "rx-dsl-selected-line" })
              .range(line.from),
          ]);
        }
      }
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

export function DslEditor({ value, onChange, diagnostics, spans,
  handlers, params, places, selectedTransition,
  onCursorTransition, ariaLabel = "Workflow DSL source" }: {
  value: string;
  onChange: (value: string) => void;
  diagnostics: DslDiagnostic[];
  spans: DslSpan[];
  handlers: HandlerSummary[];
  params: { name: string; type?: string }[];
  places: string[];
  selectedTransition: string | null;
  onCursorTransition: (key: string | null) => void;
  ariaLabel?: string;
}) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const changeRef = useRef(onChange);
  changeRef.current = onChange;
  const cursorRef = useRef(onCursorTransition);
  cursorRef.current = onCursorTransition;
  const ctxRef = useRef<DslCompletionContextData>({ handlers, params, places });
  ctxRef.current = { handlers, params, places };
  const spansRef = useRef(spans);
  spansRef.current = spans;
  const valueRef = useRef(value);
  valueRef.current = value;
  const lastCursorStep = useRef<string | null>(null);
  const langCompartment = useRef(new Compartment());

  useEffect(() => {
    if (!hostRef.current || viewRef.current) return;
    const view = new EditorView({
      parent: hostRef.current,
      state: EditorState.create({
        doc: valueRef.current,
        extensions: [
          basicSetup,
          rxCodeTheme,
          langCompartment.current.of(dslLanguage),
          diagField,
          selectedLineField,
          gutter({
            class: "rx-dsl-diag-gutter",
            markers: (v) => v.state.field(diagField).markers,
          }),
          EditorView.lineWrapping,
          EditorState.languageData.of(() => [{
            autocomplete: (context: any) => {
              const result = dslCompletions(
                context.state.doc.toString(), context.pos, ctxRef.current);
              if (!result || (!context.explicit
                  && result.from === context.pos
                  && !result.options.length)) return null;
              return { from: result.from, options: result.options,
                validFor: /^[A-Za-z0-9_.-]*$/ };
            },
          }]),
          hoverTooltip((v, pos) => {
            const line = v.state.doc.lineAt(pos);
            const text = line.text;
            const col = pos - line.from;
            const wordRe = /[A-Za-z_][A-Za-z0-9_.-]*/g;
            let m: RegExpExecArray | null;
            while ((m = wordRe.exec(text)) !== null) {
              if (col >= m.index && col <= m.index + m[0].length) {
                const word = m[0].replace(/\.+$/, "");
                const hover = dslHoverText(word, ctxRef.current)
                  ?? dslHoverText(word.split(".").pop() ?? word,
                    ctxRef.current);
                if (!hover) return null;
                return {
                  pos: line.from + m.index,
                  end: line.from + m.index + word.length,
                  above: true,
                  create: () => {
                    const dom = document.createElement("div");
                    dom.className = "rx-dsl-hover";
                    dom.textContent = hover;
                    return { dom };
                  },
                };
              }
            }
            return null;
          }),
          EditorView.contentAttributes.of({ "aria-label": ariaLabel }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              changeRef.current(update.state.doc.toString());
            }
            if (update.selectionSet || update.docChanged) {
              const head = update.state.selection.main.head;
              const line = update.state.doc.lineAt(head).number;
              const key = stepAtLine(spansRef.current, line)
                ?? (() => {
                  // Spans may lag an edit; fall back to the step
                  // declaration at/above the cursor line.
                  const text = update.state.doc
                    .sliceString(0, update.state.doc.line(line).to);
                  const matches = [...text.matchAll(
                    /^[^\S\n]*(?:step|transition)\s+([A-Za-z0-9_-]+)/gm)];
                  return matches.length
                    ? matches[matches.length - 1][1] : null;
                })();
              if (key !== lastCursorStep.current) {
                lastCursorStep.current = key;
                cursorRef.current(key);
              }
            }
          }),
        ],
      }),
    });
    viewRef.current = view;
    return () => { view.destroy(); viewRef.current = null; };
    // Mount once; value/diagnostics/selection sync below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const current = view.state.doc.toString();
    if (current !== value) {
      view.dispatch({
        changes: { from: 0, to: current.length, insert: value },
      });
    }
  }, [value]);

  useEffect(() => {
    viewRef.current?.dispatch({ effects: setDiagnostics.of(diagnostics) });
  }, [diagnostics, value]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    if (!selectedTransition) {
      view.dispatch({ effects: setSelectedLine.of(null) });
      return;
    }
    const line = spanForTransition(spans, selectedTransition)?.line
      ?? findStepLine(value, selectedTransition);
    view.dispatch({ effects: setSelectedLine.of(line) });
    // Scroll only for diagram-originated selection; when the
    // cursor itself selected this step, don't yank the view.
    if (line && lastCursorStep.current !== selectedTransition) {
      const pos = view.state.doc.line(
        Math.min(line, view.state.doc.lines)).from;
      view.dispatch({
        effects: EditorView.scrollIntoView(pos, { y: "center" }),
      });
    }
  }, [selectedTransition, spans, value]);

  const jumpTo = (diag: DslDiagnostic) => {
    const view = viewRef.current;
    if (!view) return;
    const range = diagnosticRange(view.state.doc.toString(), diag);
    view.dispatch({
      selection: { anchor: range.from },
      effects: EditorView.scrollIntoView(range.from, { y: "center" }),
    });
    view.focus();
  };

  return (
    <div className="rx-dsl-editor-wrap">
      <div ref={hostRef} className="rx-code-editor rx-dsl-editor"
        data-slot="workflow-dsl-editor" data-language="raxor-dsl" />
      {diagnostics.length ? (
        <ul className="rx-dsl-diagnostics" data-slot="workflow-dsl-diagnostics"
          aria-label="DSL diagnostics">
          {diagnostics.map((d, i) => (
            <li key={`${d.line}:${d.col}:${d.code}:${i}`}>
              <button type="button"
                className={`rx-dsl-diagnostic rx-dsl-diagnostic-${d.severity}`}
                data-slot="workflow-dsl-diagnostic"
                data-severity={d.severity} data-code={d.code}
                onClick={() => jumpTo(d)}>
                {d.severity} {d.line}:{d.col} [{d.code}] {d.message}
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
