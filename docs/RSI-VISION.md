# RAXOR as an RSI agent — vision assessment

Status: assessment only (2026-12-26), no implementation authorised by this
document. Baseline: `1dcae39` (agent tool loop + dry-run + autonomous
conversion). Reference: pi coding agent (earendil-works/pi) — minimal core,
extensions/skills/prompt templates/themes bundled as packages shared via
npm/git, `pi install npm:<pkg>`, no built-in permission system, sandboxing
external (Docker/micro-VM/OpenShell). Pi extensions run with full user
permissions; that is the trust model RAXOR deliberately does **not** copy.

## The vision in one line

RAXOR = small trusted core (agent loop + Petri workflow engine + grants)
that recursively improves itself by turning its own history into validated,
versioned, shareable workflows — where "improvement" lands as data
(workflows/handlers) under review gates, never as silent self-modification
of the core binary.

That last clause is what makes RSI practical here: the recursion is over
artifacts with provenance, equivalence evidence, and rollback, not over
unreviewed code. Every wave below preserves it.

## Point-by-point practicality and distance

| # | Vision point | Practicality | Distance | Evidence / gap |
|---|---|---|---|---|
| 1 | Core loop + core tools like pi | High — done in substance | **Have (partial polish)** | Wave A `3072391`: function-calling loop, builtin read/write/edit/grep/glob/bash under grants/approvals (`crates/raxor-server/src/llm.rs`, `llm_tools.rs`), stdio MCP client, compaction, usage. Vs pi: RAXOR core is heavier (server+DB+UI) but permissioned — a feature, not a gap. Missing vs pi: hot-reloadable in-process extensions (by design — see 5), multi-provider breadth (OpenAI-compatible only; pi-ai has 20+), TUI. |
| 2 | Workflow registry → marketplace like pi packages | High for registry; marketplace is a trust problem, not a tech problem | **Partial** | Have: git handler registry, local repo auto-init, namespace dirs, per-handler `handler.toml`, pinned commit+hash, merge strategy (`handler_registry.rs`, `docs/HANDLER-REGISTRY.md`), workflow export/import, immutable revisions, and R5 packages (`docs/PACKAGES.md`): signed bundle of templates+handlers+skills+prompts, capability manifest, install grant review, update/remove, provenance. Discovery index landed as R7 federated marketplace (`docs/MARKETPLACE.md`); missing: signer trust store / Sigstore custody (X6). Pi's model (npm/git, full permissions, "review before installing") is exactly what RAXOR must improve on: install = grant review against declared effect classes. |
| 3 | Learn/convert history → new or enhanced workflows | High for conversion; "enhance existing" and proactive learning are the frontier | **Partial, closest to done** | Have: deterministic conversion compiler with provenance (`crates/raxor-workflow/src/conversion.rs`), LLM-draft validation, dry-run equivalence + bounded repair + publish-on-pass (`autonomous.rs`, `docs/WORKFLOW-AUTONOMOUS.md`), and R3 (VM-green/awaiting L5, `docs/WORKFLOW-R3.md`): (a) enhancement diff → revision proposal bound to the target, equivalence + held-out variant evidence required to publish; (b) pattern mining across conversations/runs with frequency/success stats, opt-in proposals, never auto-published, Improve-workflows UI panel; (c) outcome feedback — failed/cancelled/edited runs distilled into repair signals feeding autonomous repair; (d) heredoc/inline scripts adapted to the stdin/JSON contract as tested drafts in the local handler repo, commit/pin only on explicit user action, never pushed. Remaining: L5 real-history calibration of mining/enhancement; held-out expectations are user-supplied. |
| 4 | Static Petri validation / dynamic testing / future proof (rattle-like) | Static: high. Dynamic: have. Proof: research-grade, scoped claims only | **Partial** | Have: structural validation (`validate_template*`), effect-class invariants, guard AST, dry-run dynamic testing with pinned input + equivalence. Missing static analyses that are cheap and valuable: reachability/dead transitions, unbounded token accumulation, join-policy liveness (can this net deadlock?), guard satisfiability, effect-class dataflow (does a readonly claim hold transitively?). Colored-net state-space exploration is feasible for bounded nets; unbounded/agent_task transitions make full verification undecidable in general — the honest claim is "verified properties over the deterministic skeleton, agent steps as opaque transitions with contracts". A rattle-style verified language is a multi-year research bet; the practical path is contracts + property tests + state-space checks on the skeleton. |
| 5 | Workflow as anything: web app, backend service, sandbox dev env; sandboxed bash/MCP as workflow, not core | High for service/sandbox shapes; "anything" needs lifecycle, not just execution | **Partial** | Have: deterministic + agent_task transitions, script handlers (py/ts/bash), dry-run sandbox (git worktree/copy), frontend-tools MCP, and R6 service workflows (`docs/SERVICE-WORKFLOWS.md`): long-running instances from a template's script transition or a pinned handler, durable lifecycle state machine, port allocation/conflicts, health checks, bounded logs, local-only artifact preview, restart policies. Missing: container/micro-VM executor backend, non-local hosting. R4 added the OS-sandbox executor backend (sandbox-exec/bwrap, quotas, network policy, fail-closed) behind handler/bash/MCP/service execution; default remains explicit `none` and the escape gate is L4 blocked-on-Mac, so enforcement is not yet proven. This is the correct place for sandboxing: an executor backend behind the handler interface, so core stays small like pi. |
| 6 | Slash `/r[workflow](named params) free text` | Very high — smallest item, do first | **Done (R1)** | Server-side interception in the AG-UI bridge from any profile, pure parser + param coercion (`slash_workflow.rs`), exact-name resolution over owner/system templates, free-text binding to a declared string `prompt` param (else run prompt provenance), human errors in chat, `//r` escape, composer autocomplete over published templates. See `docs/SLASH-WORKFLOWS.md`. |

## Risks

- **Self-modification safety.** The recursion must never let a workflow
  modify the core, its own grants, or the validator. Learned artifacts are
  data; publishing requires equivalence evidence or human review; grants
  are never self-granted. Autonomous publish stays limited to
  deterministic, fully-proven (non-mocked) conversions.
- **Provenance.** Every learned workflow carries source scope/hash, dry-run
  evidence, judge scores, and repair history (partly have). Marketplace
  packages need the same plus signer identity and reproducible content
  hashes, or "learned from history" becomes un-auditable.
- **Sandbox escape.** R4 landed the executor backend
  (sandbox-exec/bwrap, fail-closed, deny-default network), but the
  default backend is still explicit `none` (server-user execution,
  symlink TOCTOU window in file-tool containment) and the
  sandbox-exec escape gate is BLOCKED-ON-MAC (L4) — until LI's
  evidence passes and `auto` is the operator's setting,
  marketplace + RSI still multiply the value of escape. OS-level
  sandbox enforcement proven by escape tests remains a
  prerequisite for installing third-party packages (R5).
- **Marketplace trust.** Pi's answer is "review it yourself, full
  permissions". RAXOR's differentiator must be capability manifests:
  declared effect classes, network/filesystem reach, and install-time grant
  review, enforced at runtime. Without enforcement, manifests are theatre.
- **Equivalence gaming.** A fuzzy judge can be satisfied by outputs that
  look right; repair loops can overfit to the pinned input. Mitigate:
  held-out variant inputs, exact checks wherever deterministic, judge
  inconclusive ≠ pass (already), human publish for anything side-effecting.
- **Drift/ossification.** Learned workflows freeze yesterday's method.
  Outcome feedback (point 3c) and revision proposals keep them current;
  stale-workflow detection (handler pins behind, repeated failures) should
  surface, not silently run.

## Phased roadmap (gates, not dates)

- **R1 — `/r` slash invocation + registry autocomplete. DONE**
  (`docs/SLASH-WORKFLOWS.md`): parser/coercion unit tests, bridge
  integration tests, Playwright e2e parse/run/unknown-param errors;
  no new permissions surface.
- **R2 — Static Petri analyses. DONE** (`docs/WORKFLOW-ANALYSIS.md`):
  reachability/co-reachability, bounded marking exploration
  (deadlock, unbounded places, livelock cycles, completion),
  guard satisfiability, join correctness, effect/dataflow
  (`crates/raxor-workflow/src/analysis.rs`, generated-net property
  tests). Findings render in the workflow inspector (draft and
  conversion-proposal nets) with node highlighting; error findings
  block publish (template/revision/proposal/autonomous paths),
  warnings publish with the report.
- **R3 — Enhancement + pattern mining. VM-green / awaiting L5**
  (`docs/WORKFLOW-R3.md`): convert-against-existing diff → revision
  proposal bound to the target (publish only as its revision, only
  with equivalence evidence including ≥1 held-out variant input);
  recurring tool/handler sequence mining with frequency/success
  stats, opt-in proposals, never auto-published, UI panel; outcome
  feedback (failed/cancelled/edited runs → repair signals feeding
  autonomous repair); heredoc/inline script adaptation to the
  stdin/JSON contract as a tested draft in the local handler repo,
  commit/pin only on explicit user action, never pushed. Gate held:
  equivalence evidence required same as autonomous conversion;
  mining opt-in. Test split (TEST-PROFILE.md): V done on VM
  (pure + API + JS + Playwright); green requires L5 real-history
  calibration evidence from LI.
- **R4 — Sandboxed executor backend. VM-green code / escape gate
  BLOCKED-ON-MAC** (`docs/SANDBOX.md`): executor abstraction behind
  script-handler/bash/MCP/adaptation-test execution; backends
  `none` (explicit current behaviour, default), `auto`,
  `sandbox-exec` (generated Seatbelt profile), `bwrap` (Linux
  namespaces + bind-mount allowlist); filesystem allowlist
  (worktree + per-run tmp, canonicalised), network policy (deny
  default sandboxed, `declared` honours handler
  `permissions.network`, `allow`), env allowlist with proxy
  stripping, quotas (wall/output caps + setrlimit
  cpu/memory/file/processes), fail-closed unavailable-backend
  refusal (never silently unsandboxed when policy requires a
  sandbox), status endpoint + Workspace-dialog panel. Gate
  **not yet passed**: escape tests (symlink, path traversal,
  network egress) must pass on LI's Mac via the VERIFY.md R4 L4
  script; core tools unchanged. Test split: backend/policy V on
  VM (done), escape gate L4 blocked-on-Mac (sandbox-exec) — VM
  cannot prove Seatbelt behaviour, gate must not be waived or
  faked. Container/micro-VM backend remains future work behind
  the same abstraction.
- **R5 — Package format + install UX. VM-green / awaiting R4
  L4 + X6** (`docs/PACKAGES.md`): signed bundle
  (workflow templates+handlers+skills+prompts, per-item content
  hashes, bundle digest), capability manifest (effect classes,
  network/workspace reach, env, mutating, agent_task,
  secret_refs) with under-declaration rejected, ed25519
  signing/verification with local-key custody (X6 default:
  lake key file 0600 or `env:` secret ref, seed never logged;
  Sigstore future), export, install = grant review (declared
  vs granted subset, approve/deny, excess grants refused),
  update/remove, provenance display, runtime grant enforcement
  (`package_grant_denied`) above the R4 sandbox policy and
  approval gates. Gate held in VM tests: tampered/unsigned/
  under-declared bundles and excess grants are rejected, and a
  withheld capability refuses at runtime. Enforcement evidence
  still inherits the R4 L4 escape gate; X6 custody confirmation
  is LI's decision.
- **R6 — Service workflows. VM-green / awaiting L4**
  (`docs/SERVICE-WORKFLOWS.md`): long-running instances from a
  published template's script transition or a pinned handler
  (no arbitrary command), durable lifecycle state machine +
  audit events, port allocation/conflict handling, HTTP/TCP
  health checks with startup grace, bounded log capture,
  restart policies with backoff, local-only artifact preview
  (traversal/symlink refusal, content-type allowlist, CSP
  sandbox), Services dialog. Quotas partial as gated: R4
  rlimits/filesystem/env apply under a sandboxed backend;
  wall/output quotas do not kill services (bounded logs +
  optional `max_lifetime_ms` instead); sandboxed network-deny
  refuses service starts fail-closed. Gate held on VM:
  lifecycle e2e (Rust acceptance + Playwright fake service).
  Test split: lifecycle V done; L4 Mac port/process +
  sandbox-exec service evidence for green.
- **R7 — Marketplace/discovery. VM-green / awaiting L5**
  (`docs/MARKETPLACE.md`): federated index
  (`raxor.marketplace-index.v1`) over git (incl. local bare
  repos), local-file, and http(s) sources — no central hosting;
  refresh fetches + cross-checks every bundle against index
  claims and caches bundle-verified provenance (signer, digest,
  declared capabilities, trust label signed-local /
  signed-unknown / unsigned / invalid); discovery search/filter
  over the cache with stale labelling and refresh-failure cache
  retention; install hands off to the R5 grant review and never
  auto-installs or auto-updates. Gate held on VM: unsigned,
  tampered, digest-mismatched, and path-escaping entries list
  with errors and are not installable. Test split: federated
  index V over local bare git/file/http fixtures (done); green
  requires L5 one real external package; X7 only if a central
  host is ever wanted.
- **Research track (parallel, uncommitted):** contract language for
  transitions, state-space verification of bounded colored nets,
  rattle-like verified subset. Gate: scoped, checkable claims only.

## Verdict

Practical, and closer than it sounds: points 1 and 3 are substantially
built, 6 is small, 4-static and 2-registry are extensions of existing
machinery. The genuinely hard parts are the trust stack (R4+R5) that a
marketplace and self-improvement demand, and honest scoping of proof
claims. RAXOR's advantage over pi is precisely the permissioned,
provenance-carrying core; the RSI loop is safe exactly to the extent that
core stays small, trusted, and outside the recursion.

## Test responsibility

Per docs/TEST-PROFILE.md: VM-green is not green. R1/R2 are
VM-green / awaiting LI evidence (L7); R3 is VM-green / awaiting
L5; R4 is VM-green code / escape gate BLOCKED-ON-MAC (L4);
R5 is VM-green / awaiting R4 L4 + X6; R6 is VM-green /
awaiting L4; R7 is VM-green / awaiting L5 (X7 only if
centralised).
