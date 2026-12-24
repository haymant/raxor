# RAXOR remaining waves — not-yet-implemented inventory

Date: 2026-12-24. Baseline: local main `00675f1`. Wave A built 2026-12-24 on `87189e0` (A1/A3/A4/A5/A6/A7 done; A2 skipped, needs LI decision). Sources: `docs/ADR.md`
(incl. Revision 2026-12-24), `docs/ASSISTANT-UI-ADR-MAP.md` §3–§4,
`docs/ASSISTANT-UI-ELEMENTS.md` (151 elements + discussion items),
`docs/WORKFLOW-PETRI-MAP.md` discussion items, `docs/DECISIONS.md`,
`docs/RELEASE-SETUP.md`; each item spot-checked against HEAD code/docs.
Already-shipped items from those maps (elicitation gate, Agents 57–65,
dictation, feedback, mentions/slash, usage ring, plan/todo, prompt
suggestions, parts/folded-state persistence, grants panel, Petri
projection) are **not** listed here.

Classification: **H** = implementable here (this VM/repo, fake agent + CI
prove it) · **X** = external-blocked (LI auth / Mac / accounts) ·
**D** = needs LI decision first (proposed default given; silence ≠ approval).
Counts: **39 items — 15 H, 19 D, 5 X.**
Status field per item: `not-started` unless noted. Waves ordered by
value/dependency; within a wave, order is suggested sequence.

## Wave A — close ADR promises & correctness gaps

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| A1 | Resumable-stream reattach in UI | H | Wire server `runId`+`eventCursor` replay (shipped server-side) into the assistant-ui runtime path in `@raxor.ai/ui`: on reload/disconnect mid-run, reattach, dedupe replayed events, continue streaming. Only open ADR §5/§13 promise in normal use. | Playwright: start run vs fake agent, reload mid-stream, text/tool parts complete exactly once; cargo replay tests stay green. | done — server replay now live-tails (polls workflow_events until run settles; parked=waiting_approval settles the stream); transport persists runId+cursor per conversation, connect/connectAgent rewrite to the in-flight run; history load verifies run status, excludes that run's persisted assistant row, returns unstable_resume with seq:0 replay (partial assistant is not persisted mid-run, so full replay is the exactly-once path; parked approval restores its card). Cargo wave_a reattach + react transport tests pass. Playwright full suite 26/26 green incl. Wave A tests. |
| A2 | `@raxor.ai/ui` name collision | D | `packages/raxor-ui` (library) and `packages/raxor-ui-cli` (CLI) both declare `"name": "@raxor.ai/ui"`; only one can publish. **Proposed default:** library keeps `@raxor.ai/ui`; CLI renames to `@raxor.ai/cli` (bin `raxor-ui`), ADR/`npx` docs updated. Alternative: CLI keeps the name, library becomes `@raxor.ai/chat`. | `npm pack --dry-run` in both packages shows distinct names; workspace build + CLI vitest green. | not-started (blocks E1) |
| A3 | User-title-wins | H | `session_info_update` unconditionally overwrites `conversations.title` (bridge), clobbering a user's double-click rename. Add `title_source` (user/agent); agent title only fills unset/agent-owned titles. | Cargo: rename via PATCH, then fake-agent session_info title → user title retained; unset title still adopts agent title. Playwright rename persists across run. | done — migration 0006 `title_source` (sqlite+postgres), `apply_agent_title` guard at both bridge sites, PATCH/create mark `user`, UI onSessionInfo respects durable `title_source`. Cargo wave_a test passes (adopt agent → rename → retained). Playwright full suite 26/26 green incl. Wave A tests. |
| A4 | CORS tightening | H | Replace permissive `CorsLayer::Any` with `RAXOR_SERVER_PUBLIC_ORIGIN` allowlist (dev default localhost origins); required before any hosted exposure (DECISIONS). | Cargo: preflight from allowed origin ok, foreign origin rejected; local dev + Playwright unchanged. | done — `cors_layer` in lib.rs: env allowlist exact-match, else loopback-only any port; methods/headers narrowed. Cargo wave_a cors tests 2/2 (preflight loopback+allowlist ok, foreign/lookalike rejected). Playwright full suite 26/26 green incl. Wave A tests. |
| A5 | Attachment ACP leg | H | Upload→lake→chip shipped; verify/fix that attachments reach the agent as ACP prompt content blocks (image/file) and render back as file/image parts end-to-end. | Fake agent echoes received content-block types; Playwright attach→send→render; cargo bridge test. | done — verified broken (bridge flattened prompt to text; only text ref reached agent). Now AG-UI image/audio/document parts map to ACP image/audio/resource/resource_link blocks gated on promptCapabilities (unsupported → text ref), adapter sends file part (<1MB inline, else lake ref), user parts persist + render back. Fake declares image/audio caps + echoes block types. Cargo wave_a 2 tests pass. Playwright full suite 26/26 green incl. Wave A tests. |
| A6 | Cross-conversation approvals queue | H | Pending approvals/elicitations across all conversations in one dialog (REST `GET /approvals?status=pending` exists); decide from queue, resume correct run. | Playwright: two conversations parked, queue shows both, decision resumes only its run. | done — Approvals queue dialog (header badge count, 3s poll) listing pending approvals+elicitations across conversations (elicitations now a listable entity); current-conversation approvals decide via mounted runtime, others via REST + drained resume stream (`resumeGate`), elicitations answerable in queue (enum steps) or in-thread. Cargo wave_a queue test passes. Playwright full suite 26/26 green incl. Wave A tests. |
| A7 | Nested subagent approval answering | H | Approvals raised inside a subagent transcript (element 59) currently surface only in main thread; allow answering in place (same durable gate). | Fake agent subagent permission → answer in task card → prompt continues; main-thread card not duplicated. | done — bridge tags permissions whose sessionId ≠ main ACP session (`subagentSessionId` in interrupt metadata + durable target_json); shared ApprovalDecisionProvider, card renders inside matching task card and is filtered from main thread (unknown subagent still surfaces in main). Fake `subagent permission` trigger. Cargo wave_a test passes. Playwright full suite 26/26 green incl. Wave A tests. |

## LI refinement — diagram scroll-to-element (priority, before Wave B)

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| S1 | Petri/DAG click scrolls history + highlights | H | No bottom detail panels: clicking node/token/edge scrolls chat body to mapped assistant-ui element(s) via stable `data-rx-anchor` (message/part/tool/approval/elicitation/artifact ids; tool qualified by message id), flash ring; aggregated concise nodes scroll to first + highlight all; dialog stays open/movable, minimise-to-title-bar option (no auto-shrink — navigating from diagram); hover keeps formal card; one-line nav status. | Playwright: tool node → timeline steps in viewport + highlighted (≥2 aggregated); guard → pending approval card highlighted; dialog stays open, minimise/expand; unit anchors. | done — anchors in chat (message/part/tool/approval/elicitation/artifact), `NetDetail.anchors` + arc anchors, run-level slice mapping, bottom detail removed, minimise in dialog title bar. Evidence below after gate. |

## Wave B — daily-driver UX

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| B1 | Message queue vs steer | D | Sending while a run streams: queue (send after) vs steer (interrupt/inject). **Proposed default:** queue with visible queued chips + cancel-queued; steer only if ACP agent advertises it. | Playwright: send during stream → queued chip → auto-sends on finish, order preserved. | not-started |
| B2 | Syntax highlighting | H | Highlight fenced code + terminal/diff blocks (no highlighter dep at HEAD). Lazy-load (shiki or highlight.js core) to protect bundle; theme via `--rx-*`. | Playwright screenshot dark/light; bundle delta recorded; plain-text fallback for unknown lang. | not-started |
| B3 | LaTeX / math rendering | D | `remark-math`+`rehype-katex` (absent at HEAD), sanitized. **Proposed default:** on, lazy CSS/font, `$$…$$`+`$…$` only in assistant text. | Playwright: inline/block math renders, raw HTML still sanitized, no layout shift on stream. | not-started |
| B4 | Container-relative dialogs | H | Popup dialogs clamp/drag within viewport; when `<RaxorChat/>` is embedded in a sub-region they must clamp to the component container, persist geometry per container size. | Playwright embedded harness (half-width container): dialogs never escape container; geometry restore sane on resize. | not-started |
| B5 | Model selector | H | Mode/config selects shipped; surface a first-class model selector when the agent exposes model via `config_option_update` (labelled, persisted per conversation/profile), else show profile `model_id` read-only. | Fake agent config options incl. model → select round-trips `session/set_config_option`; absent → no dead control. | not-started |
| B6 | Token/cost accounting | D | Usage ring (used/size+cost tooltip) shipped; no per-run/message ledger. **Proposed default:** record-only ledger (`usage_events`: run, used/size/cost as reported, no pricing table of our own) + run/conversation totals in session dialog. | Cargo: usage_update folds into ledger idempotently; UI totals match fake-agent numbers. | not-started |
| B7 | Prompt library / saved prompts | D | Save/search/insert prompts. **Proposed default:** REST-backed per-owner library + composer insert via command palette; no sharing. | Cargo CRUD + Playwright save→insert→send. | not-started |
| B8 | Citations / sources model | D | Bridge emits no source parts. **Proposed default:** define `raxor.sources` data-part contract + inline-citation/sources renderer only; producers are agents/tools, RAXOR does not fabricate citations. | Fake agent emits sources part → renders; unknown/malformed part degrades to state-only. | not-started |
| B9 | Timestamps, day separators, message timing | H | Thread runtime timestamps from persisted `created_at`; day separators; per-message elapsed where run timing known. | Playwright seeded history shows separators/times; streaming message timing updates once. | not-started |
| B10 | Slash-hint prefill + mention/slash registry record | H | Selecting a slash command inserts `/name ` but cannot pre-fill/select the `<hint>` placeholder (composer API limit); find workaround or document. Record shipped mention/slash semantics in ADR §14 (map §3.9 W-A). | Playwright: select command → hint placeholder selected/replaceable, or documented limitation + ADR text landed. | not-started |

## Wave C — semantics needing a decision before code

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| C1 | Message edit / branching | D | BranchPicker renders; server semantics undecided (map §3.3). **Proposed default:** edit forks a new branch (parent message id + branch id on messages/runs), original retained, ACP session continues from fork point only if agent supports load/resume — else new session seeded with branch history, labelled. | Cargo branch persistence; Playwright edit→fork→both branches navigable after reload. | not-started |
| C2 | Frontend tools / interactables in `@raxor.ai/ui` | D | Headless `@raxor.ai/react` has frontend-tool loop + static generative registry; the library exposes neither, and client-originated state mutation is undecided (map §3.12). **Proposed default:** expose registration prop on `<RaxorChat/>`, tools run client-side with approval-style confirm for mutating tools, results recorded as tool parts; no silent shared-state writes. | Playwright host page registers tool → agent (fake) calls it → result part persisted; mutating tool requires confirm. | not-started |
| C3 | Generative UI producer contract (chart/table/cards) | D | Data-part table/spec-sheet/bar-chart renderers shipped; no producer contract (who emits, allowlist, validation). **Proposed default:** static allowlist only (`table`, `spec-sheet`, `bar-chart` v1 schemas, server-validated, size-capped); no arbitrary component/HTML from agent. | Cargo schema validation rejects oversize/unknown; fake agent chart renders; invalid part state-only. | not-started |
| C4 | Generated follow-up suggestions | D | Agent `prompt_suggestions_update` shipped (element 64); RAXOR-generated follow-ups undecided (map §3.5). **Proposed default:** none — suggestions only from agent; revisit if agents don't emit them. | Decision recorded in DECISIONS; if built: suggestions labelled generated, dismissible, never auto-sent. | not-started |
| C5 | Reasoning effort + guardrail notice | D | No effort field in profile/ACP negotiation; bridge emits no content-filter status. **Proposed default:** effort only via agent config options (B5 mechanism), no RAXOR-invented parameter; guardrail notice renders if agent sends notice with guardrail severity. | Fake agent config/notice fixtures render; no dead controls when absent. | not-started |
| C6 | Diff review as durable gate | D | Reviewable-diff currently = approval card, not inline per-file accept/reject. **Proposed default:** keep approval gate; add read-only per-file diff expansion in card. Per-hunk accept needs agent protocol support — out unless LI wants it. | Playwright approval card expands file diffs; decision semantics unchanged. | not-started |
| C7 | Voice conversation (duplex) | D | Dictation + read-aloud shipped; duplex voice undecided. **Proposed default:** out for v1 (browser STT/TTS quality/latency, no ACP voice channel). | Decision recorded; no code. | not-started |

## Wave D — observability & operations

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| D1 | Trace waterfall | H | Per-run span waterfall (prompt/tool/approval-wait/subagent) from persisted events/parts; no tracing dep, render in workflow/session dialog. | Playwright seeded run: spans ordered, durations match fixtures, approval wait distinct. | not-started |
| D2 | Run inspector + replay UI | H | Inspect a run's persisted event log, replay into read-only thread; depends on A1 replay semantics. | Playwright: replay completed run, parts identical to live render; no side effects. | not-started |
| D3 | Scheduler/effects/leases ops panel | H | Surface workflow effects/leases incl. `unknown`-effect operator resolution (ADR §12) with audit + idempotency; maintenance worker already expires approvals. | Cargo: unknown effect resolved once, second resolve rejected/audited; UI panel lists leases. | not-started |
| D4 | Git-status endpoint | D | Worktree token branch/HEAD/dirty derived from history (may be stale/absent). **Proposed default:** yes — read-only `GET /workspaces/{id}/git-status` (host-side, bound-root checked, cached, timeout), projection prefers it, falls back to derived. | Cargo: temp repo dirty/clean/branch cases; path outside bound root rejected. | not-started |
| D5 | Petri depth: subagent substitution, colour sets | D | Project subagents as substitution transitions with fusion-place context; colour sets beyond run/context/sources; source places in run-level net (map discussion 1/3/5). **Proposed default:** subagent substitution yes (observability only), keep `web`/`external` distinct, source places tool-level only. | workflow.test.ts net fixtures; Playwright diagram renders substitution, layout persists. | not-started |
| D6 | Profile/policy + API-key admin UI | D | Profiles selectable, not editable in UI; API-key admin is API-only (admin key must never enter browser, ADR §6). **Proposed default:** profile/policy editor dialog (run/approve scopes); API-key admin stays CLI/REST with admin header, UI shows keys read-only (ids/scopes/expiry) if at all. | Playwright profile edit creates new revision, old runs unchanged; no admin key in browser storage/network. | not-started |

## Wave E — platform, publishing, external

| # | Item | Class | Scope | Acceptance tests | Status |
|---|---|---|---|---|---|
| E1 | npm first publish (`@raxor.ai/react`, `@raxor.ai/ui`) | X | LI npm auth for first publish (trusted publishing only after package exists), then OIDC via `publish-npm.yml`. Blocked also on A2. | Packages resolve on npm; clean-room `npm i` + import `<RaxorChat/>` smoke. | not-started (LI) |
| E2 | crates.io publish | X | Claim raxor-core/protocol/workflow/fake-agent/server names + trusted publishing (`publish-crates.yml`). | `cargo add` smoke from crates.io; docs.rs builds. | not-started (LI) |
| E3 | Tauri macOS build/sign/notarize | X | Scaffold + unsigned-draft workflow exist; real build/sign needs LI Mac + Apple Developer ID/notarization secrets. | Signed `.app`/dmg launches, sidecar server starts, chat connects. | not-started (LI Mac) |
| E4 | Remote ACP live verification (tunnel) | X | remote-ws/http implemented vs fake; live Dev Tunnel + `ACP_TUNNEL_TOKEN` unverified. Also live-verify elicitation emission by a real agent. | Gated live-acp workflow green: initialize/session/prompt/update/cancel + elicitation if agent emits. | not-started (LI token) |
| E5 | Vercel static deployment | X | `vercel.yml` skips without secrets; static SPA only, server never on Vercel. Needs LI Vercel project/secrets + A4 CORS. | Deployed UI connects to a reachable raxor-server; no server code in deployment. | not-started (LI) |
| E6 | Hosted stateless world | D | ADR §11 hosted handlers + external durable queue: only deterministic handler exists. **Proposed default:** defer until a hosted deployment is actually wanted; local in-process world is the product. | Decision recorded; if built: queue redelivery idempotency + fencing tests vs Postgres. | not-started |
| E7 | Workflow authoring / Petri engine | D | Authored nets, firing transitions, full execution semantics. **Proposed default:** projection-only permanently (LI constraint: no engine bloat); revisit only on explicit LI reversal. | Decision recorded in DECISIONS/ADR; no code. | not-started |
| E8 | i18n / RTL | D | No i18n framework or RTL handling at HEAD (map §3.10). **Proposed default:** out for v1; add `dir="auto"` on message/composer text only so mixed-direction content renders sanely. | Playwright RTL text fixture renders readable; decision recorded. | not-started |
| E9 | ACP v2 + `session/load`/`session/resume` | H | v2 gated (`RAXOR_ACP_V2=1`, SDK `unstable_protocol_v2` not enabled); load/resume capability-gated paths unimplemented — needed for C1 fork fidelity and restart-continue. Implement against fake agent first. | Cargo fake-agent load/resume + v2 negotiation tests; v1 path unchanged. | not-started |

## Explicitly out (unless LI reverses)

From ELEMENTS.md discussion: confidence marker, computer use, code runner,
image generation, memory chips, geo map, number ticker, score breakdown,
schedule, quota banner, model logos, 19/22 generative consumer cards,
Streamdown, Assistant Cloud, Langfuse-as-dependency, DevTools in release,
MCP server tools in browser. Each is a product-scope question, not a gap.
