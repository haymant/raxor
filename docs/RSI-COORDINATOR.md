# RSI Coordinator — evidence-based recursive self-improvement

Status: canonical architecture (2026-12-30, owner directive).
Read this before implementing anything that touches agent loops,
Auto profile routing, compaction, stall/retry handling, learning
from history, skills, or workflow generation. `docs/RSI-VISION.md`
is the earlier vision assessment; this document is the binding
classification and implementation map.

## Principle

RAXOR's differentiator is not a bigger model. It is a coordinator
that models agent work as a colored Petri net over typed evidence,
detects when a run is stuck by algorithm rather than vibes, enforces
evidence gates, escalates or compacts with a ledger, and distills
episodes into reviewed lessons. A small local model proposes bounded
transitions; the coordinator owns the marking, the guards, and the
memory. Improvement lands as data (lessons, heuristics, workflows)
under review gates — never silent self-modification of the core,
grants, or validator.

Motivating episode (2026-12-30): a local Qwen profile spent ~100
turns anchored on a duplicate-React/Vite-cache hypothesis for a
`Resizable` render error; the actual bug was a prop/API mismatch
(selector string passed where an element/function is expected),
found in a minute by a stronger profile tracing the API at the call
site. No run "failed", so nothing escalated. The coordinator exists
so RAXOR notices that pattern itself.

## Classification rule for coding agents

A feature is an **RSI feature** if it does any of: observe agent
behaviour, detect patterns/stalls, score hypotheses or evidence,
route/escalate/compact based on progress, learn from episodes, or
promote learned artifacts. RSI features MUST:

1. Live in the central RSI module (`crates/raxor-workflow/src/rsi.rs`
   pure core; `crates/raxor-server/src/rsi.rs` wiring). Do not scatter
   stall heuristics, signature normalization, or lesson logic into
   bridge/UI/profile code. Callers project events in and render
   verdicts out.
2. Be deterministic-first: pure functions over typed events, unit
   tested, no model call required for detection. Model calls may
   *propose* hypotheses/lessons; they never *decide* stuck/escalate.
3. Produce evidence: every verdict carries counts, signatures, and
   the window it was computed over. No verdict without provenance.
4. Respect tiers: machine-detected patterns are observations;
   lessons are draft until verified/reviewed; promotion to a
   heuristic/skill/workflow requires outcome evidence (A/B or
   repeated success), never a single episode.
5. Never self-grant, self-publish side effects, or weaken approvals.

Non-RSI features (UI, transport, CRUD) must not grow private
learning/stall logic; if they need a verdict, call the RSI module.

## Model: conversation as colored Petri net

Places: `Goal`, `Hypothesis`, `Evidence`, `Action`, `Observation`,
`ErrorSignature`, `FileState`, `Verification`, `Lesson`.
Transitions: `propose_hypothesis`, `design_discriminating_test`,
`run_test`, `confirm`, `refute`, `apply_fix`, `verify`,
`compact_with_ledger`, `escalate`, `distill_lesson`.

Guards (target state):
- `apply_fix` requires a `repro` Evidence token.
- A hypothesis needs a discriminating test: an observation whose
  outcome differs between rival hypotheses.
- Repeated ErrorSignature after a fix refutes the active hypothesis.
- Stall verdict enables `compact_with_ledger` / `escalate`.

## Detection algorithms (v1 implemented)

Pure core `rsi::analyze(events) -> Verdict` over `RsiEvent`
(tool call, tool error, file change, verification, final answer,
user correction):

- **Error-signature clustering:** normalize error text (strip paths,
  hashes, numbers, quoted strings), hash; same signature ≥3 times
  is a cluster; recurrence after file change = refutation signal.
- **Tool-cycle detection:** repeated tool-name n-grams (n=2..4)
  with no intervening file change or verification = livelock cycle.
- **No-progress:** ≥20 tool calls with zero file changes and zero
  verifications = stalled exploration.
- **Correction pressure:** repeated user corrections count toward
  escalation (shared with Auto routing).
- **Progress score:** file changes + verifications + novel
  signatures vs total actions; flat score over a window = stuck.

Verdict: `Progressing | Exploring | Stalled{reasons, evidence} |
Refuted{signature, count}` plus a hypothesis/evidence ledger
summary suitable for context compaction or escalation handoff.

## Wiring (v1)

- Auto profile routing consults the RSI verdict over recent
  conversation events: `Stalled`/`Refuted` raises minimum profile
  strength (escalation) with the reason surfaced, same as
  correction-based escalation.
- Chat runs that end `Stalled` get a persisted coordinator notice
  (visible cue, never silent) naming the cluster/cycle evidence.
- On resolution after a stall (user confirms / verification
  passes), a draft `Lesson` token is written to the token lake
  (Claim color, tier0, review=machine) for later review/promotion.

## Wiring (v2, implemented 2026-12-30)

- Live mid-run projection inside the direct-LLM loop: every tool
  outcome becomes an `RsiEvent`; verdict checked at each turn
  boundary. Stall → visible `raxor.notice` + ledger steer
  injection (new hypothesis + discriminating test demanded),
  window reset; third stall stops the run with the ledger so
  Auto escalation / user guidance takes over.
- Coordinator observer runs for every profile including manual
  selection: stalled history injects the evidence ledger as a
  system message before the prompt (decontamination) and
  distills the draft lesson. Manual override still wins routing;
  the observer never reroutes.

## Roadmap

- v2.1: hypothesis extraction, Bayesian hypothesis scoring,
  embedding clusters, browser-verify evidence tool, ACP live
  projection (currently prompt-boundary only for ACP).
- v3: lesson promotion pipeline with A/B outcome evaluation,
  heuristic registry, workflow generation from distilled episodes.

## Knowledge form (decided 2026-12-30)

Split by decay rate. Definitions (lesson text, trigger,
discriminating test, provenance) are git-versioned
(`examples/rsi-knowledge/`, `RAXOR_RSI_KNOWLEDGE_DIR`) —
shareable and identical local vs serverless. Utility state
(fired/held-out/helped/not-helped/archived, model scope) is
DB-only (`rsi_knowledge_utility`, migration 0032
SQLite+Postgres) — measured per deployment. Coordinator
consumption uses deterministic 1-in-5 holdout so utility is
measured, Beta-posterior score, model-scope decay (halve
evidence), archive when proven unhelpful (never delete).
Harness knowledge that survives model generations with high
utility earns promotion to skill/doc; the rest archives.
