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

## Task metrics, provider stats, delegate routing (2027-01-02)

Observability is a leaf contract, not a dashboard afterthought.
Every settled workflow transition (handler, `raxor.agent_task`,
`raxor.subagent_dispatch`) and every `delegate` tool call records
one leaf metric (`raxor.task-metric.v1`, migration 0035
SQLite+Postgres, idempotent by execution/delegate id):

- Identity/hierarchy: `task_id`, `parent_task_id`,
  `workflow_run_id`, `conversation_id`, `goal_id` (from handler
  `_raxor_metrics.goal_id`, agent-task `goal_id`, or workflow
  params `goal_id`), `handler_key`, `contract_hash`.
- Classification: `task_kind` (extraction, script, review, code,
  research, planning, thesis, media, tts, …), `provider_kind`
  (acp/llm/handler/delegate_acp/delegate_local), `provider_id`,
  `profile_id`, `model`.
- Measures: duration/queue/approval wait, input/output/cached
  tokens, cost+currency, quota used/remaining/limit+unit,
  quality score (0..1), QA pass/fail, retries, errors+class,
  CPU/peak-RSS/GPU/VRAM. Unknown stays NULL — never zero — and
  rollups carry coverage counts (`duration_reported`,
  `tokens_reported`, `quality_reported`) so a total built from
  1 of 40 leaves cannot masquerade as complete.

Handler contract: a handler may return `_raxor_metrics` in its
output to declare task_kind/provider/model/tokens/cost/quota/
quality/QA/retries/errors/resource fields. Server-measured
identity and timing always win; handler values only augment.
External handlers/delegates may also `POST /api/v1/task-metrics`
(same schema, id = idempotency key).
`GET /api/v1/task-metrics?workflow_run_id=&conversation_id=&goal_id=&task_kind=&provider_id=`
returns leaf rows, the hierarchical rollup
(leaf → workflow → conversation → goal, plus by-task-kind and
by-provider), and provider stats. The Ops card renders the same
rollup; unknown renders as "—".

Provider comparison is measured per task_kind: reward-weighted
Beta posterior (alpha += reward, beta += 1 − reward; reward =
quality when measured, else completed=1/failed=0, QA failure
caps at 0.25) plus a UCB exploration bonus. This is how
ACP-vs-local-LLM preference for the same task kind is decided —
evidence, with sample counts, not assertion. Pure core:
`raxor_workflow::rsi::{rollup, hierarchical_rollup,
provider_stats, delegate_decision}`.

Delegate bottleneck policy (chat Auto, workflow
`profile_id: "auto"`, and the `delegate` tool share it):
extraction/script/review/code/research/planning/thesis delegate
to an available free-quota ACP CLI — copilot, then opencode,
then antigravity (agy) by preference, UCB-ranked once sampled,
quota-cooled/disabled/CLI-missing excluded — while media/TTS/
ASR/image/video/embedding and light/general work stay on the
local LLM (less intensive, GPU/privacy locality). No ACP
available → local fallback in auto mode; explicit ACP target
surfaces the error instead of silently downgrading. Explicit
profile/provider selection always wins over Auto; media never
delegates to ACP even when asked. ACP delegation passes the
approval gate under the mutating rule (`rules.delegate` may set
allow|approval|deny explicitly) and permission requests inside
an ACP delegate are denied — it is read/analysis only; mutating
work goes through the normal gated tools. Workflow steps declare
`task_kind`, `delegate_target` (auto|acp|local) and `goal_id` in
agent-task args; the routing decision + evidence is stored on
the task row (`_raxor_route`) and flows into the leaf metric.

Proxy discovery: `GET /acp/v1/agents` (run scope, proxy mode)
lists the preset catalog + registered agents with measured
installed/enabled/health, quota-cooldown state, delegate
capabilities, and measured assignment stats. Only
`assignable` entries (installed + enabled + healthy) may be
assigned/routed to; catalog-only presets are not assignable
until installed. In particular npx-launched presets (kilo,
claude/codex adapters) require the package itself (npx
cache / global node_modules) or a direct binary — the npx
launcher alone is not installation (regression: kilo shown
assignable on an opencode+copilot-only host). Quota
remaining/limit are provider-side: reported as null/unknown
until a leaf metric actually observes them — never invented.

Parity: identical schema/rollup/stats/routing code serves local
(SQLite) and serverless (Postgres); discovery and delegate
availability are measured per deployment (installed CLIs differ),
which is a fact about the host, not a behaviour fork.

## Finer taxonomy, assignment table, task-type metrics (2027-01-02)

`task_kind` alone conflates a 200-token extraction with a
60k-token one. Every leaf now also carries dimensions
(`raxor.task-taxonomy.v1`, migration 0036): modality
(text→text/image/video/tts, audio→text, text→embedding,
deterministic), operation (extraction/script/review/thesis/
code/research/planning/…), input/context/output buckets
(xs<1k, s<4k, m<16k, l<64k, xl for input/context; output
xs<256…xl≥16k), language (zh/en/mixed), domain, latency tier
(interactive/standard/batch), quality tier
(draft/standard/high/critical), plus token estimates. The
stable `bucket_key`
(`text_to_text/extraction|in:l|ctx:l|out:s|lang:en|dom:finance|lat:batch|q:high`)
groups rollup (`by_bucket`), provider stats, learned
overrides and assignment rows. Old emitters still bucket:
dimensions derive from task_kind + tokens in `normalized()`.

Routing is an editable policy table
(`raxor.routing-policy.v1`): rules match any subset of
dimensions (wildcard otherwise), filtered by a capability
registry per provider/model/ACP (modalities, operations,
languages, max context/output, throughput — null until
measured, quality/latency tier, local-only, enabled).
Defaults: short extraction (xs/s) local, medium/long/XL
extraction ACP; zh/high/critical script ACP, draft script
local; review/thesis/code/research/planning ACP;
media/TTS/ASR/image/video/embedding local-only (hard rule,
cannot be pinned to ACP); general local. Precedence:
local-only > owner user/pinned rule > RSI learned override >
default rule > local fallback. Learned overrides are decayed
evidence per exact bucket (30-day half-life default,
effective samples + confidence thresholds in the policy);
they never break capability limits, availability
(quota-cooled/missing CLI), or a user rule, and thin/stale
evidence does not override. Policy precedence for storage:
owner DB row > `RAXOR_ROUTING_POLICY_PATH` /
`<lake>/routing-policy.json` config file > built-in defaults;
partial documents fill from defaults.

API: `GET/PUT /api/v1/routing-policy` (assignment payload /
replace policy), `POST /api/v1/routing-policy/resolve`
(dry-run one task), `POST /api/v1/routing-policy/actions`
(`pin` exact bucket, `unpin`, `disable_rule`/`enable_rule`,
`disable_provider`/`enable_provider`, `reset_learned`).
The Ops card assignment table renders seed taxonomy rows +
every observed bucket: assigned transport/agent/model/
effort/context + assignment_key, matched rule/decided-by,
evidence samples/confidence, latency/quality/cost, the
assignable list (installed+enabled+healthy only) and the
separate preset catalog (not assignable until installed),
and edits (pin via select or drag an assignable row onto
the assignment row, unpin, disable rule/provider, reset
learned). Chat Auto, workflow `profile_id:"auto"` (declared
`dimensions` arg wins over instruction-text estimate, since
instructions are capped and transcripts live in workspace
files) and the `delegate` tool all resolve through the same
policy; decision + bucket + dimensions land in `_raxor_route`
and the leaf metric.

Task-type metrics (migration 0037) are task-type-centric,
not one score: universal latency p50/p95, throughput
(tok/s, chars/s, audio-sec/s), cost/quota, success/retry
rate, quality, resource load, model switches, context fit,
user rating — plus named task-specific fields per operation
(extraction quote precision/recall proxy; script coherence/
citation coverage; TTS pace syllables/min + deviation, F0
CV, timbre similarity, CER; ASR WER/CER; image readability;
video QA; publish success; `extra` map for future fields).
`task_type_stats` groups by (bucket, assignment_key) with
decayed confidence, a transparent composite utility
(0.50·quality + 0.20·success + 0.15·rating − 0.10·relative
p95 − 0.05·relative cost − 0.05·retry), a Pareto-optimal
flag over (quality, success, p95, cost) — utility alone
hides trade-offs, so both ship — and a priority fallback
order (Pareto first, then utility, then confidence).
Expanded assignment rows show the latency sparkline, the
priority fallback chain, and the per-provider/model table.
Unknown stays null/"—" at every layer.

Assignment granularity (migration 0038): an assignment is
not a provider id. The assignable unit is transport
(`acp`|`local`) + agent/provider + model + reasoning-effort
level + context window, keyed as
`acp/copilot|model:copilot-cli|effort:high|ctx:128000` /
`local/local|model:unsloth%2FQwen4|effort:unknown|ctx:32000`
(unknown model/effort/context explicit, never guessed;
effort is `unknown` unless the agent/profile/capability
registry exposes levels). This `assignment_key` is carried
by leaf metrics (`transport`/`effort`/`context_tokens`/
`assignment_key` columns), rollup (`by_assignment`),
provider/task-type stats, learned overrides and resets,
routing rules (`preferred_assignments`; pins store the
resolved discovered target), route decisions
(`assignment`/`assignment_key`/`eligible_assignments`,
exclusions keyed by assignment_key), `_raxor_route`, and
the Ops UI. Discovery (`GET /api/v1/routing-policy`
payload: `assignable`/`discovered` = assignable only,
`preset_catalog` separate, `unavailable` with reasons)
admits only measured installed+enabled+healthy targets:
installed+selected ACP presets, enabled registered agents
with installed command, active ACP profiles on assignable
agents, active local LLM profiles (base URL+model,
health `configured_unprobed`), and an explicitly configured
local proxy upstream (`local_llm`/`media_local`).
Capability-registry rows only annotate discovered targets
(model/effort levels/context/limits); a declaration alone
is never assignable, and quota-cooled or
capability-disabled targets are filtered. Routing (chat
Auto, workflow auto, delegate, assignment table) selects
only from the assignable set; a pinned/learned assignment
that is no longer assignable resolves to fallback with the
reason, never a silent substitution (an explicit owner pin
may override capability context/quality limits with the
warning recorded, but never availability or local-only).
Pinning an unavailable/catalog-only assignment via the API
is rejected. Historical stats for unavailable targets stay
visible as evidence in the UI but offer no pin/drag.
