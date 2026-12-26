import React from "react";
import { AlertTriangle, CircleAlert, Info, ShieldCheck } from "lucide-react";

/**
 * Static Petri analysis panel (RSI R2): renders the server report
 * from POST /workflow-templates/analyze in the workflow inspector.
 * Clicking a finding highlights its places/transitions on the
 * diagram (parent owns the highlight set). Errors block publish;
 * warnings publish with the report; info is advisory.
 */

export type AnalysisSeverity = "error" | "warning" | "info";

export interface AnalysisFinding {
  code: string;
  severity: AnalysisSeverity;
  message: string;
  places?: string[];
  transitions?: string[];
}

export interface AnalysisReport {
  findings: AnalysisFinding[];
  summary: {
    errors: number;
    warnings: number;
    infos: number;
    publishable: boolean;
    places: number;
    transitions: number;
    markings_explored: number;
    exploration_truncated: boolean;
    completion_reachable: boolean;
    effect_classes: [string, number][];
    approval_transitions: string[];
  };
  assumptions?: string[];
}

/** Node keys a finding highlights on the diagram. */
export function findingNodes(finding: AnalysisFinding): string[] {
  return [...(finding.places ?? []), ...(finding.transitions ?? [])];
}

export function analysisSummaryText(report: AnalysisReport): string {
  const s = report.summary;
  const parts = [
    s.errors ? `${s.errors} error${s.errors === 1 ? "" : "s"}` : "",
    s.warnings ? `${s.warnings} warning${s.warnings === 1 ? "" : "s"}` : "",
    s.infos ? `${s.infos} info` : "",
  ].filter(Boolean);
  const head = parts.length ? parts.join(" · ") : "no findings";
  return `${head} — ${s.publishable ? "publishable" : "publish blocked"}`
    + ` · ${s.markings_explored} markings explored`
    + (s.exploration_truncated ? " (truncated)" : "")
    + ` · completion ${s.completion_reachable ? "reachable" : "unreachable"}`;
}

const SEVERITY_ICON: Record<AnalysisSeverity, React.ReactNode> = {
  error: <CircleAlert size={13} aria-hidden />,
  warning: <AlertTriangle size={13} aria-hidden />,
  info: <Info size={13} aria-hidden />,
};

export function WorkflowAnalysisPanel({ report, error, busy, highlighted,
  onHighlight }: {
  report: AnalysisReport | null;
  error?: string;
  busy?: boolean;
  highlighted?: ReadonlySet<string>;
  onHighlight: (nodes: string[]) => void;
}) {
  return (
    <div data-slot="workflow-analysis">
      {busy ? <p className="hint" role="status">Analyzing net…</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
      {!report && !busy && !error ? (
        <p className="hint">
          Static checks over the deterministic skeleton: reachability,
          deadlock, unbounded places, guard satisfiability, joins,
          effect/dataflow. Errors block publish.
        </p>
      ) : null}
      {report ? (<>
        <p className="hint" role="status" data-slot="workflow-analysis-summary">
          {report.summary.publishable
            ? <ShieldCheck size={13} aria-hidden /> : null}{" "}
          {analysisSummaryText(report)}
        </p>
        {report.summary.effect_classes.length ? (
          <p className="hint">
            Effects: {report.summary.effect_classes
              .map(([name, count]) => `${name} ×${count}`).join(" · ")}
            {report.summary.approval_transitions.length
              ? ` · approval: ${report.summary.approval_transitions.join(", ")}`
              : ""}
          </p>
        ) : null}
        {report.findings.length ? (
          <ul className="rx-wf-findings">
            {report.findings.map((finding, i) => {
              const nodes = findingNodes(finding);
              const active = nodes.length > 0
                && nodes.every((n) => highlighted?.has(n));
              return (
                <li key={`${finding.code}-${i}`}>
                  <button type="button"
                    className={`rx-wf-finding rx-wf-finding-${finding.severity}`
                      + (active ? " rx-wf-finding-active" : "")}
                    data-slot="workflow-analysis-finding"
                    data-severity={finding.severity}
                    data-code={finding.code}
                    aria-pressed={active}
                    title={nodes.length
                      ? `Highlight ${nodes.join(", ")} on the diagram`
                      : finding.code}
                    onClick={() => onHighlight(active ? [] : nodes)}>
                    {SEVERITY_ICON[finding.severity]}
                    <span>
                      <code>{finding.code}</code> {finding.message}
                      {nodes.length ? (
                        <span className="muted"> [{nodes.join(", ")}]</span>
                      ) : null}
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="hint">No findings — the skeleton checks pass.</p>
        )}
        {report.assumptions?.length ? (
          <details>
            <summary className="hint">What this proves</summary>
            {report.assumptions.map((a) => (
              <p className="hint" key={a}>{a}</p>
            ))}
          </details>
        ) : null}
      </>) : null}
    </div>
  );
}
