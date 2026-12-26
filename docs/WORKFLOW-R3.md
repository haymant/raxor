# RSI R3 — enhancement, pattern mining, outcome feedback, script adaptation

Status: **VM-green / awaiting L5** (docs/TEST-PROFILE.md). The
mechanisms below are proven on synthetic history; whether the
mining thresholds and enhancement flow are calibrated on real
conversations is L5 evidence only LI can produce. Nothing in R3
auto-publishes, auto-commits, or pushes: learned artifacts land
as proposals/drafts under the same review gates as conversion.

## (a) Enhancement: convert against an existing workflow

`POST /api/v1/workflow-templates/{id}/enhance`
`{conversation_id, scope, name?, profile_id?, llm_draft?}`

Compiles the scope exactly like a conversion proposal, then
diffs the result against the target's latest published revision
(`raxor.workflow-definition-diff.v1`: added/removed/modified
transitions with field-level before/after, places, params, arcs,
handler changes called out, `identical` flag). The proposal is
`proposal_kind=enhancement`, bound to `target_template_id` +
`target_revision_id`; revise/repair recomputes the diff.

Publish gate (stricter than a new template, by design): an
enhancement publishes **only as a revision of its target** and
**only with equivalence evidence** — an autonomous-conversion
pass against the exact current definition hash **including at
least one held-out variant input** (below). Manual publish
without that evidence is 409; identical-to-current is 409.
Evidence + diff land in the revision provenance
(`provenance.enhancement`).

Held-out variants (autonomous conversion, any proposal kind):
`held_out_variants: [{name?, params, expected_output? |
expected_text? | expected_transitions?}]` (cap 5; a variant
without an expected output is rejected — it would prove
nothing). After the primary pinned input passes, each variant
is dry-run and compared with the same equivalence checker
(exact or judge, mocks not proven); all must pass to publish,
and a variant failure feeds the bounded repair loop like a
primary mismatch. Evidence records per-variant dry-run ids,
pinned-input hashes, verdicts, and `held_out_pass`. Enhancement
proposals require ≥1 variant at autonomous-convert time (400
otherwise). Variant expectations are user-supplied: RAXOR
cannot invent the expected output for an input it has not seen.

## (b) Pattern mining

`POST /api/v1/workflow-patterns/mine`
`{min_frequency? =2, min_length? =2, max_length? =4,
include_conversations?, include_runs?}` ·
`GET /api/v1/workflow-patterns?status=` ·
`POST /api/v1/workflow-patterns/{id}/dismiss` ·
`POST /api/v1/workflow-patterns/{id}/propose {name?, profile_id?}`

Mines contiguous recurring sequences across the owner's
conversation tool calls (synthetic progress parts excluded) and
live workflow-run handler executions (dry runs excluded).
Candidates carry occurrences, distinct sources, conversation/run
counts, per-step success/failure/unknown counts with a success
rate over known outcomes, and example refs. Sub-patterns fully
contained in a longer candidate with the same count are
suppressed. Mining persists candidates only — **never creates
or publishes a workflow**. Converting a candidate is an explicit
opt-in producing a `proposal_kind=pattern` proposal: one
`raxor.agent_task` transition per step (a mined tool name is
never assumed safe to replay deterministically), review flags
set, publish still a reviewed step. UI: **Improve workflows**
dialog (⌘K → Improve workflows…).

## (c) Outcome feedback

`POST /api/v1/workflow-outcome-signals/collect` ·
`GET /api/v1/workflow-outcome-signals?status=&kind=&workflow_template_id=&proposal_id=` ·
`POST …/{id}/acknowledge` · `POST …/{id}/resolve`

Failed/cancelled live runs, failed transitions (per
template+transition+handler+error class), workflows edited to a
new published revision after earlier revisions were run, revised
conversion proposals, and failed/inconclusive autonomous
conversions are distilled into fingerprinted repair signals
with occurrence counts. Collection is idempotent; a resolved
signal reopens only if the outcome recurs beyond the resolved
count. Open signals for a proposal/target template are attached
to enhancement responses and injected into the autonomous
reviser prompt, so repairs address recorded causes, not just
the current mismatch.

## (d) Script-handler adaptation

`POST /api/v1/script-handler-adaptations`
`{command? | source+language, namespace?, name?, description?,
effect_class?, permissions?, test_input?, expected_text?,
expected_output?, conversation_id?, proposal_id?}` ·
`GET /api/v1/script-handler-adaptations[/{id}]` ·
`POST …/{id}/test` · `POST …/{id}/commit-pin {confirm: true, force?, message?}`

A recovered heredoc/inline script (detected from `command`, or
given as `source`+`language`) is adapted to the handler
contract — envelope JSON on stdin, one JSON object on stdout —
by wrapping, not rewriting: the original body runs with the
envelope exposed (`raxor_input`/`raxor_args`/`raxor_params` in
python, `$RAXOR_INPUT_JSON`/`$RAXOR_TEXT` in bash,
`raxorInput`/`raxorArgs`/`raxorParams` in node), stdin fed from
`input.text`/`input.stdin`, stdout captured into
`{"text": …}` (plus `json` when the output parses, `result`
when the script sets one). Scripts already speaking the
contract pass through unchanged (`already_contract`). Truncated
recoveries are refused. Known limit: top-level `import`/`export`
in a node script will not run under the wrapper and must be
converted by hand (the test will say so).

The adapted source is written as an **uncommitted draft** in
the local handler repo (draft branch/worktree, existing draft
flow) and contract-tested in an isolated temp dir (cleared env,
15 s timeout) against `test_input` + optional expectations.
Commit+pin happens **only** on the explicit
`commit-pin {confirm: true}` user action: it commits the draft
branch, merges it into the local registry, activates the commit
(pin = commit + source hash), and removes the draft worktree.
A failed test blocks unless `force: true` is also explicit.
**Push is never part of this flow.**

## Storage

Migration `0023_rsi_r3` (sqlite + postgres parity, standard
SQL): `workflow_proposals` gains `proposal_kind`,
`target_template_id`, `target_revision_id`, `diff_json`,
`pattern_candidate_id`; new `workflow_pattern_candidates`,
`workflow_outcome_signals`, `script_handler_adaptations`.

## Tests (V)

- Pure: `crates/raxor-workflow/src/r3.rs` unit tests (diff,
  mining stats/suppression, pattern definition, adaptation
  wrappers, slug).
- API: `crates/raxor-server/tests/workflow_r3.rs` — enhancement
  diff + manual-publish refusal + held-out requirement +
  publish-as-revision with evidence; held-out failure blocks
  publish and feeds a signal; mining stats + opt-in proposal +
  no auto-publish; outcome signals from failed/edited runs
  (idempotent collect, triage); heredoc adaptation draft/test/
  explicit commit-pin (registered only after, no remote);
  bash adaptation + failed-test gate.
- UI: `packages/raxor-ui/src/r3.test.ts` summaries;
  Playwright `e2e/browser/workflow-r3.spec.ts` (mine → opt-in
  proposal → collect signals → adapt draft → confirm-gated
  commit+pin in the Improve dialog).

## Gaps / awaiting evidence

- **L5 calibration**: mining thresholds (frequency/length),
  success-rate usefulness, and enhancement UX on LI's real
  history are unproven; synthetic sequences only.
- Held-out variant expectations are user-supplied; deriving
  variants from other conversations of the same workflow is
  future work.
- Pattern proposals are agent_task chains; mapping mined steps
  to existing pinned script handlers (conversion already prefers
  them for prompt/tool tokens) is not yet applied to patterns.
- Outcome signals are collected on demand / at repair time, not
  pushed live at run failure.
- Postgres migration is parity-by-construction (L6), same
  caveat as earlier waves.
