# Static Petri analysis (RSI R2)

Static validation of executable workflow templates over their
deterministic skeleton, per `docs/RSI-VISION.md` point 4. The
analyzer lives in `crates/raxor-workflow/src/analysis.rs`
(`analyze_template` / `analyze_template_with_handlers`) and is
exposed over REST and in the workflow editor inspector.

## What is checked

| Analysis | Findings |
|---|---|
| Reachability / co-reachability | `unreachable_place`, `unreachable_transition`, `no_path_to_end`, `no_start_place`, `no_end_place` (errors) |
| Abstract marking exploration (bounded BFS, success firings) | `deadlock`, `no_completion_path` (errors), `unbounded_place`, `potential_livelock` (warnings), `exploration_truncated` (info) |
| Guard satisfiability (DNF + per-path constraints, declared param types) | `guard_unsatisfiable` (error), `guard_always_true`, `guard_undecided` (info) |
| Join correctness | `join_quorum_impossible` (error), `competing_consumers`, `join_leftover_tokens`, `read_place_never_produced` (warnings), `join_quorum_is_all`, `join_redundant`, `join_multiple_producers` (info) |
| Effect / dataflow | `secret_flow_to_token` (error), `retry_non_idempotent`, `unknown_handler`, `mapping_overwrite`, `mapping_whole_output` (warnings), `external_without_error_place` (info) |

Marking exploration models the token game as the scheduler plays
it: one initial token per start place; a transition is enabled
when its join threshold is met by distinct input places
(all = every input, any/best-effort = ≥1, quorum = ≥min_count);
firing consumes per policy and produces one token per output
place. Exploration is bounded (20,000 markings, 8 tokens per
place before a place is reported unbounded) and assumes guards
pass and handlers succeed. Guard-skip and failure routings
(`error_place`) are checked for reachability only.

Guard checking mirrors `eval_guard` semantics exactly, including
missing-path behaviour (`Eq`/`Neq`/`In`/`Gt`/`Lt`/`Exists` are
false when the path is missing; negations are true). A guard that
can never be true is an error because the scheduler consumes the
input tokens on a guard skip — the transition is dead weight that
eats tokens.

## Severity and the publish gate

- **error** — blocks publish. Publishing a revision (template
  create/revision with `publish: true`, revision publish, proposal
  publish) runs the analyzer and rejects with the findings when
  any error exists.
- **warning** — publishes; the report is returned with the publish
  response / shown in the inspector.
- **info** — advisory.

Structural schema errors (bipartite arcs, registered handlers,
bounds, pins) remain the validator's job
(`validate_template_with_handlers`); analysis tolerates
structurally odd nets so the inspector can report on drafts.

## API

- `POST /api/v1/workflow-templates/analyze` `{definition}` →
  `{findings, summary, assumptions}`. The definition is
  deserialized (not structurally validated) so drafts analyze too;
  script handlers resolve against the current registry.
- `GET /api/v1/workflow-templates/{id}/analysis` → analysis of the
  latest published revision (or latest revision when unpublished).

Each finding carries `code`, `severity`, `message`, and the
`places`/`transitions` it is about; the inspector highlights those
nodes on the diagram when a finding is clicked.

## Honest scope

This proves properties of the deterministic skeleton — token flow,
joins, guards, effect classes. Agent/script transitions are opaque
contracted transitions: their outputs, failures, and side effects
are not proven, and guard satisfiability over token payload fields
assumes those fields can take any JSON value. A proof-grade
(rattle-like) language remains the parallel research track in
`docs/RSI-VISION.md`; dynamic dry-run equivalence
(`docs/WORKFLOW-DRY-RUN.md`, `docs/WORKFLOW-AUTONOMOUS.md`) is the
complementary check.
