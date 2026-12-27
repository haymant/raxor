import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * RSI R3 panel (docs/WORKFLOW-R3.md): pattern mining with
 * frequency/success stats (opt-in proposals, never auto-publish),
 * outcome-feedback repair signals from failed/edited runs, and
 * script-handler adaptation (heredoc -> adapted draft, tested,
 * commit/pin only on explicit confirm). Enhancement proposals are
 * created from the workflow dialog's convert flow against a
 * target template; their diff renders via enhancementDiffSummary.
 * RestFn base already includes /api/v1.
 */

export function patternSummary(candidate: any): string {
  const seq = (candidate?.sequence ?? []).join(" → ");
  const stats = candidate?.stats ?? {};
  const rate = stats.step_outcomes?.success_rate;
  const rateText = rate == null
    ? "outcome unknown"
    : `${Math.round(rate * 100)}% step success`;
  return `${seq} · ${stats.occurrences ?? 0}× in ` +
    `${stats.conversations ?? 0} conversation(s), ` +
    `${stats.workflow_runs ?? 0} run(s) · ${rateText}`;
}

export function signalSummary(signal: any): string {
  return `[${signal?.kind ?? "signal"} ×${signal?.occurrences ?? 1}] ` +
    `${signal?.summary ?? ""} (${signal?.status ?? "open"})`;
}

export function enhancementDiffSummary(diff: any): string {
  if (!diff) return "no diff recorded";
  if (diff.identical) return "identical to the current published revision";
  return diff.summary ?? "definition changed";
}

export function adaptationSummary(adaptation: any): string {
  const state = adaptation?.committed
    ? `committed${adaptation?.pinned ? " + pinned" : ""} ` +
      `${String(adaptation?.commit_sha ?? "").slice(0, 8)}`
    : adaptation?.status ?? "draft";
  return `${adaptation?.handler_key ?? "handler"} (${adaptation?.language ?? "?"})` +
    ` · ${state} · not pushed`;
}

async function readJson(res: Response): Promise<any> {
  return res.json().catch(() => null);
}

function errorText(body: any, fallback: string): string {
  return body?.error ?? body?.message ?? fallback;
}

export function R3Panel({ rest }: { rest: RestFn }) {
  const [patterns, setPatterns] = useState<any[]>([]);
  const [signals, setSignals] = useState<any[]>([]);
  const [adaptations, setAdaptations] = useState<any[]>([]);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [command, setCommand] = useState(
    "python3 - <<'PY'\nprint('hello ' + raxor_input.get('name', 'world'))\nPY");
  const [handlerName, setHandlerName] = useState("");
  const [testInput, setTestInput] = useState('{"name": "world"}');
  const [expectedText, setExpectedText] = useState("hello world");
  const [confirmPin, setConfirmPin] = useState<Record<string, boolean>>({});

  const refresh = useCallback(async () => {
    const [p, s, a] = await Promise.all([
      rest("/workflow-patterns").then(readJson).catch(() => null),
      rest("/workflow-outcome-signals").then(readJson).catch(() => null),
      rest("/script-handler-adaptations").then(readJson).catch(() => null),
    ]);
    setPatterns(p?.items ?? []);
    setSignals(s?.items ?? []);
    setAdaptations(a?.items ?? []);
  }, [rest]);

  useEffect(() => { void refresh(); }, [refresh]);

  const act = async (label: string, fn: () => Promise<string>) => {
    setBusy(label);
    setError("");
    setNotice("");
    try {
      setNotice(await fn());
      await refresh();
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusy("");
    }
  };

  const post = async (path: string, body: any) => {
    const res = await rest(path, {
      method: "POST", body: JSON.stringify(body ?? {}),
    });
    const parsed = await readJson(res);
    if (!res.ok) throw new Error(errorText(parsed, `${path} failed (${res.status})`));
    return parsed;
  };

  return (
    <div className="rx-dialog-content" aria-label="Improve workflows (RSI R3)">
      <p className="hint">
        RAXOR learns from its own history as reviewed proposals:
        mined patterns and adapted scripts are never auto-published,
        committed, or pushed. Enhancement proposals (convert against
        an existing workflow) publish only as a revision of the
        target with equivalence evidence including held-out inputs.
      </p>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      {notice ? <p className="hint" role="status">{notice}</p> : null}

      <h3 className="rx-section-title">Recurring patterns</h3>
      <button type="button" disabled={busy !== ""}
        onClick={() => void act("mine", async () => {
          const mined = await post("/workflow-patterns/mine",
            { min_frequency: 2 });
          return `Mined ${mined.items?.length ?? 0} candidate(s) from ` +
            `${mined.sources_scanned ?? 0} source(s). Nothing was ` +
            "created or published.";
        })}>
        Mine recurring tool/handler sequences
      </button>
      {patterns.length === 0
        ? <p className="hint">No pattern candidates yet.</p>
        : patterns.map((candidate) => (
          <div key={candidate.id}>
            <p>{patternSummary(candidate)} · {candidate.status}</p>
            {candidate.status === "proposed" ? (
              <>
                <button type="button" disabled={busy !== ""}
                  onClick={() => void act("propose", async () => {
                    const proposal = await post(
                      `/workflow-patterns/${candidate.id}/propose`, {});
                    return `Proposal created (${proposal.id}); review ` +
                      "it in the workflow dialog before publishing.";
                  })}>
                  Convert to proposal (opt-in)
                </button>
                <button type="button" disabled={busy !== ""}
                  onClick={() => void act("dismiss", async () => {
                    await post(
                      `/workflow-patterns/${candidate.id}/dismiss`, {});
                    return "Candidate dismissed.";
                  })}>
                  Dismiss
                </button>
              </>
            ) : null}
          </div>
        ))}

      <h3 className="rx-section-title">Outcome feedback</h3>
      <button type="button" disabled={busy !== ""}
        onClick={() => void act("collect", async () => {
          const collected = await post(
            "/workflow-outcome-signals/collect", {});
          return `Collected ${collected.collected ?? 0} repair ` +
            `signal(s), ${collected.created ?? 0} new. Open signals ` +
            "feed autonomous repair.";
        })}>
        Collect signals from failed/edited runs
      </button>
      {signals.length === 0
        ? <p className="hint">No outcome signals recorded.</p>
        : signals.map((signal) => (
          <div key={signal.id}>
            <p>{signalSummary(signal)}</p>
            {signal.status === "open" ? (
              <>
                <button type="button" disabled={busy !== ""}
                  onClick={() => void act("ack", async () => {
                    await post(
                      `/workflow-outcome-signals/${signal.id}/acknowledge`,
                      {});
                    return "Signal acknowledged.";
                  })}>
                  Acknowledge
                </button>
                <button type="button" disabled={busy !== ""}
                  onClick={() => void act("resolve", async () => {
                    await post(
                      `/workflow-outcome-signals/${signal.id}/resolve`, {});
                    return "Signal resolved.";
                  })}>
                  Resolve
                </button>
              </>
            ) : null}
          </div>
        ))}

      <h3 className="rx-section-title">Adapt a script to a handler</h3>
      <label className="field">
        <span>Heredoc / inline command</span>
        <textarea value={command} rows={5}
          onChange={(e) => setCommand(e.target.value)}
          aria-label="Heredoc or inline command" />
      </label>
      <label className="field">
        <span>Handler name (optional)</span>
        <input value={handlerName}
          onChange={(e) => setHandlerName(e.target.value)}
          aria-label="Handler name" />
      </label>
      <label className="field">
        <span>Test input JSON</span>
        <input value={testInput}
          onChange={(e) => setTestInput(e.target.value)}
          aria-label="Test input JSON" />
      </label>
      <label className="field">
        <span>Expected output text</span>
        <input value={expectedText}
          onChange={(e) => setExpectedText(e.target.value)}
          aria-label="Expected output text" />
      </label>
      <button type="button" disabled={busy !== ""}
        onClick={() => void act("adapt", async () => {
          let parsedInput: any;
          try {
            parsedInput = JSON.parse(testInput || "{}");
          } catch {
            throw new Error("test input is not valid JSON");
          }
          const adaptation = await post("/script-handler-adaptations", {
            command,
            name: handlerName || undefined,
            test_input: parsedInput,
            expected_text: expectedText || undefined,
          });
          return `Adapted draft ${adaptation.handler_key} ` +
            `(${adaptation.status}); uncommitted in the local ` +
            "handler repo, not pinned, not pushed.";
        })}>
        Adapt + test as draft handler
      </button>
      {adaptations.map((adaptation) => (
        <div key={adaptation.id}>
          <p>{adaptationSummary(adaptation)}</p>
          {adaptation.test_result?.reasons?.length ? (
            <p className="hint">
              {adaptation.test_result.reasons.join("; ")}
            </p>
          ) : null}
          {!adaptation.committed ? (
            <>
              <label>
                <input type="checkbox"
                  checked={!!confirmPin[adaptation.id]}
                  onChange={(e) => setConfirmPin((prev) => ({
                    ...prev, [adaptation.id]: e.target.checked,
                  }))} />
                I reviewed this draft; commit + pin it in the local
                handler repo (no push)
              </label>
              <button type="button"
                disabled={busy !== "" || !confirmPin[adaptation.id]}
                onClick={() => void act("pin", async () => {
                  const committed = await post(
                    `/script-handler-adaptations/${adaptation.id}/commit-pin`,
                    { confirm: true });
                  return `Committed + pinned ${committed.handler_key} ` +
                    `at ${String(committed.commit_sha ?? "").slice(0, 8)}; ` +
                    "not pushed.";
                })}>
                Commit + pin
              </button>
            </>
          ) : null}
        </div>
      ))}
    </div>
  );
}
