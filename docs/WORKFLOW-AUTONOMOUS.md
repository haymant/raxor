# Autonomous conversion (Wave C: verify, repair, publish on pass)

Autonomous conversion closes the loop LI asked for: a converted
proposal is dry-run on the **same pinned input** in the Wave B
sandbox, its output is compared with the source chat's expected
output, mismatches are repaired within a bounded number of
iterations, and the proposal is published **only** on an
equivalence pass — with the evidence recorded durably and copied
into the published revision provenance. Fail or inconclusive
leaves the proposal unpublished with human-readable reasons and
next actions. Manual publish remains available and warns when
no equivalence pass exists for the proposal.

Builds on: Wave A direct-LLM tool loop (`docs/LLM-PROVIDERS.md`),
Wave B dry-run sandbox (`docs/WORKFLOW-DRY-RUN.md`), conversion
proposals in the main diagram/inspector, and the git handler
registry (`docs/HANDLER-REGISTRY.md`).

## Entry points

UI (conversion inspector, beside Publish / Dry run):

- **Verify & publish** — one action running the whole loop.
  Controls beside it: judge/reviser profile (direct-LLM profiles
  only; `none (exact only)` default), max repair iterations
  (default 3, cap 5), judge threshold (default 0.80), ack review
  flags on publish, and the existing agent-task policy select
  (`mock / recorded` or `readonly tools only`).
- Progress lands in the chat as tool-call steps
  (`autonomous_conversion.convert / dry_run / compare / repair /
  publish`, assistant message only — a synthetic user message
  would become the latest prompt unit and pollute future
  conversions) and in the inspector evidence panel: per-attempt
  dry-run id + pinned-input hash, exact/fuzzy verdict with score
  vs threshold, mocked-not-proven transitions, repair
  method/rationale/diff, failure reasons + next actions, and the
  mocks caveat.

API (all under `/api/v1`, OpenAPI documented):

| Endpoint | Purpose |
|---|---|
| `POST /workflow-proposals/{id}/autonomous-convert` | Start the bounded loop (202 + record; a running loop for the same proposal is returned, not duplicated). Body: `profile_id` (judge+reviser default), `judge_profile_id`, `reviser_profile_id`, `judge_threshold` (0..1, default 0.8), `max_iterations` (repair iterations, default 3, cap 5), `agent_task_policy` (`mock`\|`readonly`), `params`, `workspace_id`, `worktree_id`, `expected_output` / `expected_text` / `expected_transitions` overrides, `publish` (default true; false = verify only), `acknowledge_review_flags`. |
| `GET /workflow-autonomous-conversions/{id}` | Full record: config, captured expected output, steps, per-iteration dry-run/compare/repair evidence, final evidence, failure + next actions, published ids. |
| `GET /workflow-autonomous-conversions` | List; filters `proposal_id`, `conversation_id`. |

Records live in `workflow_autonomous_conversions` (migration
0022, SQLite + Postgres). Status: `running` → `published` |
`verified` (pass, publish not requested) | `failed` (proven
mismatch / dry-run failure after the bound) | `inconclusive`
(proof missing: mocks, no judge, judge failure, no expected
output, publish blocked by unacknowledged review flags).

## Expected output

Captured from the proposal's own source scope (re-resolved from
the persisted scope record, so it is the same slice the proposal
was converted from): final assistant text, first user prompt,
and per-transition recorded tool results via classification
source refs. Explicit `expected_output` (any JSON),
`expected_text`, or `expected_transitions` overrides win and are
labelled `explicit_override`. The capture is hashed
(`expected_hash`) and stored on the record. Treat it as private
conversation content; exports remain best-effort redacted, never
proven clean.

## Equivalence checker

Consumes the Wave B dry-run result record
(`raxor.workflow-dry-run-result.v1`) plus the expected output;
produces `raxor.workflow-equivalence.v1`:

- **Exact** for deterministic final/per-transition outputs.
  Text whitespace policy: CRLF/CR → LF, trailing whitespace
  trimmed per line, leading/trailing blank lines removed;
  internal spacing and case are significant. JSON expected
  outputs compare by canonical JSON (key order insignificant,
  everything else exact) after stripping `_dry_run` anchors.
  The deterministic conversion's `final_answer` excerpt
  (`source_final_answer_excerpt`) passes when it is the
  possibly-truncated prefix of the expected answer, and the
  truncation is named — the full text is not claimed compared.
  Mismatches report the first differing position.
- **Fuzzy** for `agent_task`/semantic output: an LLM judge on
  the designated direct-LLM profile receives expected vs actual
  and must reply strict JSON
  `{"score": 0..1, "equivalent": bool, "rationale": "..."}`.
  Pass requires `score >= judge_threshold` and
  `equivalent != false`. No judge profile, an ACP profile (an
  ACP judge session is not wired into the loop), a provider
  error, or an unparseable verdict is **inconclusive — never a
  pass**. Judge usage is recorded in the usage ledger.
- **Mocked steps are not proven.** A mocked/recorded transition
  (external effect, network script, subagent dispatch, agent
  task under `mock` policy or ACP under `readonly`) is labelled
  `mocked_not_proven`; a recorded replay shows wiring, not
  execution. Any not-proven required step blocks autonomous
  publish (verdict at best inconclusive), with the next action
  named: re-run with `agent_task_policy=readonly` and a
  direct-LLM profile so agent steps execute in the sandbox, or
  publish manually after review.

Verdict: `pass` only when the final output matches (exact or
judge-pass), every compared per-transition output matches, and
nothing required is mocked/not-proven; `fail` on a proven
mismatch or dry-run failure; otherwise `inconclusive`.

## Repair loop

Bounded: 1 initial attempt + at most `max_iterations` repairs
(default 3, hard cap 5). Every iteration is recorded durably:
definition hash, dry-run id, pinned-input hash, compare report,
repair method/rationale/diff (changed transitions with
before/after, params/places/arcs flags), and blockers.

1. **Deterministic repairs first**: required string params with
   no default and no supplied value get the source prompt as
   default; `agent_task` transitions pointing at a missing/`default`
   (ACP) profile under the readonly policy are repointed at the
   designated direct-LLM profile so they can execute in the
   sandbox. Effect-class downgrades in a reviser draft are
   corrected back to the current classification floor and the
   correction recorded (classifications never downgrade).
2. **LLM reviser** on the designated profile: prompt carries the
   current definition, expected output, equivalence report, and
   dry-run final output; reply must be strict JSON
   `{definition, transition_provenance, rationale,
   script_handler_draft}`. Where the profile has tools enabled
   and a workspace is bound, the Wave A tool loop runs with
   readonly builtin tools only (read/grep/glob, MCP dropped,
   mutating/shell/network denied); otherwise a plain completion
   is used and that is recorded. The revised definition goes
   through the exact manual-revise validation path
   (`llm_draft` provenance checked against the source scope) —
   never executed as-is.
3. **Script-handler drafts**: if the reviser proposes a new
   script handler, it is created as a draft in the local handler
   repo (draft branch/worktree only — **no commit, no pin, no
   push**). A revised definition referencing that unpinned
   handler is **not applied**; the loop stops unpublished with
   the blocker and next action (review/commit the draft, confirm
   the registry pin, re-run). Only a handler already pinned in
   the registry can be referenced by an autonomous revision.

A repair that leaves the proposal rejected, a blocked repair, or
exhausting the bound ends the loop unpublished with reasons.

## Publish gate and evidence

Autonomous publish happens only on verdict `pass` (and
`publish: true`), through the same publish core as manual
publish (re-validation, hash check, auto-pin, review-flag
acknowledgement — `acknowledge_review_flags` must be set when
flags exist; otherwise the pass is recorded and publish is
blocked as inconclusive with the reason). Evidence
(`raxor.workflow-autonomous-evidence.v1`) is stored on the
record and merged into the published revision provenance as
`autonomous_conversion`: autonomous id, proposal/definition/
source/expected hashes, verdict, attempts, dry-run ids,
pinned-input hashes, full final compare report, judge profile +
threshold, agent-task policy, mocked transitions, the mocks
caveat, and every repair. Manual publish without a pass returns
`equivalence_warning` and the UI shows it — allowed, never
silent.

## Honest limits

- Judge/reviser quality is model-dependent; a judge pass is
  semantic evidence, not a proof. Exact compare is only as
  strong as the captured expected output (excerpt truncation is
  named, not hidden).
- Mocked external effects can never be proven by a dry run, so
  workflows with external/non-idempotent or network steps cannot
  autonomously publish until those steps can execute safely —
  manual publish after review remains the path.
- ACP judge/reviser profiles are not wired into the loop
  (direct-LLM only); ACP agent tasks are mocked under readonly.
- Script handlers are not OS-sandboxed (Wave B limit unchanged).
- Postgres migration 0022 is SQL-parity by construction; not
  live-tested against a Postgres server. Real-model and Mac
  verification steps are in `docs/VERIFY.md`.

## Verification

- `cargo test -p raxor-server --test workflow_autonomous` —
  scripted fake provider: exact pass publishes with evidence +
  chat steps + manual-publish warning; mismatch → LLM repair →
  pass; bounded fail (cap enforced) never publishes; fuzzy judge
  pass/fail/inconclusive (broken judge reply); mocked step not
  proven, no publish; deterministic param-default repair;
  script-draft repair blocker (draft created uncommitted, not
  referenced, not published).
- Playwright `e2e/browser/workflow-autonomous.spec.ts` — fake
  ACP chat → convert → Verify & publish with a fake direct-LLM
  judge/reviser profile and readonly policy (deterministic
  profile repair, then judge pass) → published, evidence panel +
  chat steps visible.
