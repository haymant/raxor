# Test responsibility profile — who proves what

Adopted 2026-12-26 (LI request). Rule: **a wave is green only when
every required evidence class below is present.** VM results alone
make a wave **VM-green**; if the wave needs LI-Mac or external
evidence, it stays **awaiting LI evidence** until LI pastes the
evidence back (format at the end). Nobody upgrades a wave to green
on the strength of fake-agent/fake-provider tests where a real
producer is the thing being claimed.

## Evidence classes

### V — VM-verifiable (assistant owns, no LI time)

- `cargo test --workspace`, clippy `-D warnings`, fmt.
- JS unit tests, typecheck, builds (`pnpm -r build`).
- Playwright e2e against real server + deterministic fake ACP agent
  / scripted fake LLM provider. Proves the RAXOR side of every
  contract whose producer shape the fake emits faithfully.
- Postgres migrations: parity by construction only (standard SQL,
  dual migration files) — **not** V-proven; see L6.
- Static analysis, parser/coercion, conversion compiler,
  equivalence/repair logic, dry-run sandbox mechanics, effects/
  leases ledger, publish gates: all V.

V evidence = exact counts + commit, reported with failures and
flakes named, never rounded up.

### L — LI-Mac evidence required (only LI can produce)

| ID | Evidence | Why VM cannot |
|---|---|---|
| L1 | Live Copilot ACP session (connect, prompt, tool/approval, elicitation, queue, pills) | Copilot auth + CLI live on LI's Mac |
| L2 | Live OpenCode ACP session (Model pill, session behaviour) | OpenCode install/auth on Mac |
| L3 | Real direct-LLM model: oMLX / MLX-LM / Ollama / LM Studio chat, tool-calling quality, judge/reviser quality | Apple-silicon model servers; VM has no GPU/model |
| L4 | macOS build/run: `cargo run` warnings, Tauri app launch, window controls/traffic lights, sandbox-exec (R4) | macOS-only toolchain and OS sandbox |
| L5 | Real-history quality: conversion/mining on LI's actual conversations, workflow UX on real workspace | VM corpus is synthetic; thresholds uncalibrated |
| L6 | Postgres live run (migrations + workflow paths against real PG) | No PG service guaranteed on VM; CI service container counts as V only when its run is cited |
| L7 | Visual/UX acceptance on Mac browser (ribbon, editor, chat run view at LI's widths) | Screenshots from VM are necessary, not sufficient — LI's eyes are the gate |

### X — External auth/accounts (LI action, then evidence)

| ID | Item | Doc |
|---|---|---|
| X1 | npm first publish `@raxor.ai/*` + trusted publishing | RELEASE-SETUP E1 |
| X2 | crates.io first publish + trusted publishing | E2 |
| X3 | Apple Developer ID sign/notarize | E3 |
| X4 | Dev Tunnel remote ACP live verification | E4 |
| X5 | Vercel deployment | E5 |
| X6 | Signing-key custody for packages (R5): local key vs Sigstore | RSI-VISION R5 |
| X7 | Central marketplace hosting (R7, if ever; federated needs none) | RSI-VISION R7 |

## Wave status (reclassified 2026-12-26, honest)

Status vocabulary: **green** (all required evidence present) ·
**VM-green / awaiting LI evidence** · **external-blocked** ·
**closed** (decided not building) · **not built**.

| Wave | V | L/X needed | Status |
|---|---|---|---|
| Core waves 0–5, WAVES A–D, E8/E9 | pass | L1/L2 for real-agent shapes, L7 | VM-green / awaiting LI evidence (partial L1: elicitation + queue + pills confirmed by LI 2026-12-25) |
| WAVES E1–E5 | prepared | X1–X5 | external-blocked |
| WAVES C4/C7/E6, E7 superseded | — | — | closed |
| Workflow Slice1/Pilot/R0–R6 | pass | L1/L2 live workflow smoke (VERIFY §12) | VM-green / awaiting LI evidence |
| Handler registry + script handlers | pass | L5 real repo/remote, L4 Mac paths | VM-green / awaiting LI evidence |
| Direct LLM executor | pass (fake provider) | L3 | VM-green / awaiting LI evidence |
| Wave A agent tool loop | pass (scripted provider) | L3 tool-calling model | VM-green / awaiting LI evidence |
| Wave B dry-run sandbox | pass | L4/L5 (real workspace, Mac git) | VM-green / awaiting LI evidence |
| Wave C autonomous conversion | pass (scripted judge) | L3 judge quality, L5 | VM-green / awaiting LI evidence |
| RSI R1 `/r` slash | pass (Playwright 72/72 suite) | L7 | VM-green / awaiting LI evidence |
| RSI R2 static analyses | pass | L7 | VM-green / awaiting LI evidence |
| Effects/leases wiring | pass | L7 (panel populated on Mac) | VM-green / awaiting LI evidence |
| Unwired-audit fixes | pass (server 183, Playwright) | L3 usage panel, L7 | VM-green / awaiting LI evidence |
| RSI R3 enhancement/mining | pass (pure + API workflow_r3 + JS + Playwright workflow-r3) | L5 calibration gate (real-history mining/enhancement), L7 panel | VM-green / awaiting LI evidence |
| RSI R4 sandboxed executor | pass (policy/profile/argv construction, fail-closed, quotas, status API/UI, Playwright sandbox-r4) | L4 escape-test gate (sandbox-exec symlink/traversal/egress, VERIFY.md R4); VM cannot prove Seatbelt behaviour | VM-green code / escape gate BLOCKED-ON-MAC (awaiting LI evidence) |
| RSI R5 package/install | pass (format/signing/validation, export/preview/install/deny/update/remove, excess-grant + tamper rejection, subset-grant runtime denial, JS, Playwright packages-r5) | X6 signing-key custody confirmation (local-key default implemented), R4 L4 enforcement evidence | VM-green / awaiting R4 L4 + X6 |
| RSI R6 service workflows | pass (state machine/health/port/preview unit, API service_r6 lifecycle+conflicts+bounded logs+reconcile, JS, Playwright services-r6) | L4 Mac port/process + sandbox-exec service evidence (VERIFY.md R6); quotas partial via R4 (rlimits sandboxed-only, wall/output not kill switches) | VM-green / awaiting L4 |
| RSI R7 marketplace | pass (index/trust/filter units, bare-git+file+http acceptance, JS, Playwright marketplace-r7 discovery→preview→install) | L5 one real external package; X7 only if centralised (federated needs none) | VM-green / awaiting L5 |
| RSI Wave 1 DSL core | pass (parser/compiler/decompiler round-trip, IR schema, Python SDK) | optional L7 syntax eyeball | VM-green / awaiting LI evidence |
| RSI Wave 2 DSL editor | pass (server check/decompile API tests, JS completion/hover/diagnostic units, Playwright workflow-dsl prefill→diagnostic→fix→diagram+sync) | L7 Mac UX widths (split view, completion/hover feel) | VM-green / awaiting LI evidence |
| RSI Wave 4 sub-workflow + token lake | pass (token_lake units, workflow_token_lake server tests: append-only/tier/as_of/lineage/export, lake handlers, subworkflow nested/cycle/failure/depth/cancel; UI units; Playwright token-lake) | L5 real corpus + nested demo, L6 live Postgres, L7 | VM-green / awaiting LI evidence |
| RSI Wave 3 contracts | pass (contracts unit tests, workflow_contracts API/executor tests: DSL publish persists contracts, $param, ensures→error_place, requires pre-check, publish gates; Playwright workflow-dsl publish) | L3 real-model ensures, L4 sandbox-observed effects, L7 | VM-green / awaiting LI evidence |

Nothing above is claimed green today except closed items. That is
the point of this profile: VM-green is real progress, and it is
not the same claim as green.

## How LI returns evidence

Paste back one block per item (screenshot attached where visual):

```
Evidence: L1 Copilot live smoke
Commit: <git rev-parse --short HEAD on Mac>
Command/steps: <exact commands or VERIFY.md section + steps taken>
Expected: <from VERIFY.md>
Observed: <what actually happened; paste output/errors verbatim>
Verdict: pass | fail | partial — <one line>
```

On receipt, the wave table above and the relevant VERIFY.md
section are updated with date + commit; a fail becomes a defect
with the observed output as the reproduction, not a debate.

## VERIFY.md mapping

Each VERIFY.md section is tagged by class: fake-profile sections
are V (already automated; LI run optional sanity), sections
marked agent-dependent / model-dependent / real-agent are L1/L2/L3
evidence items, and RELEASE-SETUP E1–E5 are X1–X5. The checklist
at the end of VERIFY.md lists the outstanding L items in paste-back
form.
