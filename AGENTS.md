# AGENTS.md — guidance for coding agents working on RAXOR

## RSI is central architecture

Evidence-based recursive self-improvement is a first-class,
centralised subsystem, not scattered heuristics. Before touching
agent loops, Auto routing, compaction, stall/retry, learning from
history, skills, or workflow generation, read
`docs/RSI-COORDINATOR.md` and classify the feature:

- RSI feature (observe/detect/score/route/learn/promote):
  implement in `crates/raxor-workflow/src/rsi.rs` (pure core) +
  `crates/raxor-server/src/rsi.rs` (wiring). Deterministic-first,
  evidence-carrying verdicts, tier/review discipline, no
  self-grant/self-publish.
- Non-RSI feature: do not grow private stall/learning logic;
  call the RSI module for verdicts.

## Other standing rules

- Read `docs/VERIFY.md`, `docs/TEST-PROFILE.md`,
  `docs/LOCAL-MODEL-GUIDE.md`, `docs/RSI-VISION.md`.
- Claim green only with evidence (V=VM, L1–L7=owner Mac,
  X=external auth); name what tests did not prove.
- No secrets in chat/files/logs; Secure Vault only.
- Local-model adaptations stay local-mode gated; never impair
  cloud frontier model use.
- Approvals: exact → directory/prefix → workspace → capability;
  no yolo mode.
- Live/reload UX parity is mandatory for chat changes.
