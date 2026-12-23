# assistant-ui × ADR map for RAXOR

Date: 2026-12-24. Companion to `docs/ASSISTANT-UI-AUDIT.md` (34 catalogue
entries from assistant-ui.com/components, verified against
`@assistant-ui/react@0.15.45`, `@assistant-ui/react-ag-ui@0.1.18`,
`@assistant-ui/react-markdown@0.14.29`). This doc answers LI's instruction:
for each component, which ADR feature does it invoke, do we use it
accordingly, and where we don't, is that because it isn't required or
because the ADR missed a feature assistant-ui surfaces?

ADR citations are to
`raxor_architecture_decision_record_and_muse_agent_handoff.md` (§1–§19),
as amended by `docs/DECISIONS.md` / `docs/UI-SPEC.md` where noted
(Option C headless `@raxor.ai/react`; assistant-ui only in
`apps/raxor-ui`; reusable registered workspace + per-conversation
worktree; static-only generative UI).

**Boundary reminder (decided, not reopened here):** assistant-ui deps
live only in `apps/raxor-ui`. `@raxor.ai/react` stays headless
transport/store/hooks/surfaces. Every verdict below is about the app
surface; nothing here proposes adding assistant-ui to the published
package.

**"Implementing this pass"** = parent agent is landing it in parallel
with this doc: assistant-message persistence + history hydration
adapter, message feedback (table + endpoint + buttons), attachments
upload to the artifact lake, slash commands (`/new`, `/dark`, `/light`)
+ @-mentions (profiles/agents/artifacts), workspace panel
(register/select/worktree) + workspace files endpoint. Rows so marked
describe the intended end state of this pass, not yet-verified code.

## Verdict counts (34 entries)

| Verdict | Count | Entries |
|---|---|---|
| Use now | 12 | Thread, Markdown, Reasoning, Tool fallback, Tool group, Follow-up suggestions, Tooltip icon button, Voice dictation, Suggested prompts, Chain of thought, RTL, Approval card |
| Implementing this pass | 8 | Attachment (composer), File part, Image part, File attachments, @-mentions, Slash commands, Thread list/history, Feedback |
| Defer (reason given) | 9 | LaTeX, Interactables, Elicitation, Option list, Chart, Data table, Generative UI, Resumable streams, Agent Tool (frontend tools) |
| Not required (discussion Q for LI) | 5 | Streamdown, Assistant Cloud, Langfuse, DevTools, MCP server tools |

Movement vs the audit's 14/15/5: Attachment + File attachments were
"use now (local)" in the audit; they move to *implementing* because the
durable, ADR-conformant form (artifact lake, §8) is this pass's work —
the local-inline form alone does not satisfy §8. @-mentions, Slash,
Thread history, Feedback move from audit "later" to *implementing*.
File/Image parts move with the lake upload. The 5 skips are unchanged.

Note on duplicates in the catalogue: Follow-up suggestions ≡ Suggested
prompts, and Attachment (composer) ⊂ File attachments. They are kept as
separate rows because the catalogue lists them separately; the
implementation is one feature each. Message edit / BranchPicker and
message queue are **not** among the 34 catalogue entries (the audit
mentions BranchPicker under "not used"); they are handled in §3 below
so they are not silently dropped.

---

## 1. Per-component map (all 34)

Gap type: **UI** = app-only work · **adapter** = assistant-ui runtime
adapter/hook wiring against existing server capability · **server** =
new/changed `raxor-server` capability · **ADR** = needs an ADR
amendment/decision before building (see §3).

### Chat Starter bundle

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 1 | Thread (viewport, messages, composer, scroll-to-bottom, empty state) | §5 AG-UI run stream (`POST /ag-ui`, SSE); §7 conversation identity; §9 approval interrupt inline; §12/§5 durable cancel; §14 thin-client shell | **Used.** `ThreadPrimitive.*` + `ComposerPrimitive.*` in `apps/raxor-ui/src/App.tsx` (`Chat`, `MessageView`); Stop = `ComposerPrimitive.Cancel` (stream abort; durable REST cancel in `@raxor.ai/react`). Bridge emits `TEXT_MESSAGE_*`/`TOOL_CALL_*`/`STATE_SNAPSHOT` in `crates/raxor-server/src/bridge.rs` | — | **Use now** |
| 2 | Markdown text | §5 text-message parts; §14 rendering conventions. ADR is silent on markdown dialect (see §3.13 note) | **Used.** `MarkdownTextPrimitive` (`@assistant-ui/react-markdown`) for user + assistant text in `App.tsx`; package keeps its own renderer for headless consumers | — | **Use now** |
| 3 | Reasoning | §5 AG-UI reasoning events; §10 token/transition provenance (reasoning is run evidence, not decoration) | **Used, visibility-gated.** `ReasoningView` collapsible + `showThinking: true`; bridge emits `REASONING_MESSAGE_CONTENT` (`bridge.rs`). Fake agent emits no reasoning, so unproven against a real agent | UI (verify w/ Copilot) | **Use now** — verify rendering once a reasoning-emitting agent is connected; decide retention: are reasoning parts persisted in history hydration, or live-only? (discussion, §3.6) |
| 4 | Tool fallback | §4 ACP tool calls → §5 `TOOL_CALL_*`; §9 capability class per tool; §10 tool transition projection | **Used.** `ToolCallView` renders name/status/args/result for any ACP tool; bridge maps `tool_call`/`tool_call_update` → `TOOL_CALL_START/ARGS/END/RESULT` | — | **Use now**. Per-tool custom UIs (diff view, terminal) are a later refinement, not a catalogue item |
| 5 | Tool group | §10 fan-out/merge projection readability; §5 grouped parts | **Used.** `MessagePrimitive.GroupedParts` + `groupPartByType`, collapsible `group-tool` in `App.tsx`; Playwright toggles it | — | **Use now** |
| 6 | Attachment (composer) | §8 artifact lake + attachment payloads; §5 message content parts; §8 size/type/hash metadata | **Partial → implementing.** Local-only today: `CompositeAttachmentAdapter(SimpleText, SimpleImage)` inlines text / data-URL images (`App.tsx` `Chat`). This pass: upload to artifact lake (`POST /api/v1/artifacts`, multipart, already in `routes.rs: upload_artifact`) and reference by artifact id | adapter + server (wiring; endpoint exists) | **Implementing this pass** |
| 7 | File (message part) | §8 artifacts as message content; §5 file parts in AG-UI events; §14 artifact views | **Absent → implementing.** No part slot rendered in `MessageView` `GroupedParts` switch (default → `null`); bridge emits no file parts. Lake upload this pass gives artifacts to reference; rendering slot + event/history shape land with it | UI + server (event shape) | **Implementing this pass** (upload + reference); if the bridge still emits no file parts after this pass, this row reverts to defer — see §4 |
| 8 | Image (message part) | §8 artifacts (image payloads); §5 image parts | **Partial → implementing.** Images work only as composer data URLs; no assistant-emitted image part rendering. Same lake path as #7 | UI + server | **Implementing this pass**, same caveat as #7 |
| 9 | Follow-up suggestions | No ADR feature — ADR has no suggestion concept (§3.5) | **Used (static).** `ThreadPrimitive.Suggestion` chips, hard-coded `SUGGESTIONS` in `App.tsx`, empty state only | ADR (if server-generated) | **Use now** as static empty-state prompts; server/agent-generated follow-ups are a proposed ADR addition (§3.5), not current scope |
| 10 | Tooltip icon button | §14 shadcn/Radix conventions (pattern only) | **Used (pattern).** Plain buttons with `aria-label`/`title`; ActionBar Copy/Regenerate/Export in `App.tsx` | — | **Use now**. Adopting Radix Tooltip proper is cosmetic; skip unless design system lands |

### Chat features

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 11 | File attachments | §8 lake-backed attachments; §4 ACP content blocks to the agent; §6 request-size limits | **Partial → implementing.** As #6. Remaining after upload: bridge must pass artifact references/content blocks into the ACP prompt, not just store them — check this pass covers the ACP leg, not only storage | adapter + server | **Implementing this pass** |
| 12 | Voice dictation | **No ADR feature** — ADR never mentions voice input (§3.1) | **Used.** `WebSpeechDictationAdapter` + `ComposerPrimitive.Dictate/StopDictation` in `App.tsx`; browser speech recognition, disabled where unsupported. No audio reaches `raxor-server` | ADR (retroactive) | **Use now**, but it is an unrecorded ADR addition: propose amending §14 to name client-side dictation as in-scope / server-side ASR as out (§3.1) |
| 13 | LaTeX math | §5 text rendering; no ADR mention | **Absent.** react-markdown without remark-math | UI | **Defer** — one plugin when an agent actually emits math; adding KaTeX/MathJax weight now is speculative. Trigger: first real agent output with `$$…$$` |
| 14 | Suggested prompts | Same as #9 | **Used (static).** Same chips | ADR (if generated) | **Use now** (duplicate of #9; one implementation) |
| 15 | @-mentions | §7 identities (profile/agent/artifact/workspace); §8 workspace files; §5 forwardedProps correlation | **Absent → implementing.** `unstable_useMentionAdapter` exists upstream; this pass adds mentions over profiles/agents/artifacts + workspace files endpoint. Note: `unstable_` API — pin and expect churn | adapter + server (files endpoint) | **Implementing this pass**. ADR gap: mention semantics (does `@artifact` inline content, pass a reference, or set forwardedProps?) are undefined in ADR — propose recording the chosen semantics (§3.9) |
| 16 | Slash commands | §7 conversation lifecycle (`/new`); §14 theme/layout; potentially §7 profile/workspace switching | **Absent → implementing.** `unstable_useSlashCommandAdapter`; this pass: `/new`, `/dark`, `/light` (client-side commands). Server-effecting commands (profile/workspace switch) not in this pass | adapter (+ ADR for registry) | **Implementing this pass** for client commands. A command registry (who may register, server vs client commands, discoverability) is an ADR decision before expanding (§3.9) |
| 17 | Streamdown renderer | §14 rendering | **Absent.** react-markdown covers streaming markdown | — | **Not required.** Alternative renderer for the same job; adopting it means two markdown stacks or a migration with no identified defect. Discussion Q for LI: any rendering bug (incomplete code fences, tables mid-stream) you've seen that react-markdown mishandles? If yes, re-evaluate as replacement, not addition |
| 18 | Chain of thought | §10 Petri projection (human-readable form); §5 reasoning + tool grouping | **Used.** `group-thought` collapsible wrapping reasoning + tool groups with step count + typing indicator in `App.tsx` | — | **Use now**. It is a *view* of §10, not a substitute for the Petri panel (§2) — the ADR's observability claim needs both |
| 19 | RTL | §14 UI shell; ADR silent on i18n/RTL (§3.10) | **Used (free, untested).** Primitives are direction-agnostic; app CSS is flex/grid logical flow. No `dir` handling, no i18n strings anywhere | UI + ADR | **Use now** in the weak sense: nothing blocks `dir="rtl"`, nothing tests it. Full i18n is a proposed ADR topic (§3.10), not a component gap |

### Take actions

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 20 | Interactables | §5 shared state (`STATE_SNAPSHOT/DELTA`); §10 workflow state as editable surface — ADR defines state as server-owned projection, not agent-editable UI | **Absent.** Bridge emits `STATE_SNAPSHOT` (conversation/workspace/plan/artifacts) and `STATE_DELTA` for plan updates (`bridge.rs`), but no interactable schema/registry, no client→server state-edit path | server + ADR | **Defer** — needs an ADR decision on who may mutate shared state and how edits enter the effect/provenance ledger (§12) before any UI. §3.12 |
| 21 | Approval card | §9 durable approvals (Allow Once / Always Allow / Deny, capability grants); §5 interrupt + resume; §13 replay of unresolved gates | **Used (custom, not stock).** `ApprovalCards` in `App.tsx` over `useAgUiInterrupts`/`useAgUiSubmitInterruptResponses`; REST decision (`POST /api/v1/approvals/{id}/decision`, `routes.rs: approval_decision`) lands **before** AG-UI resume; bridge validates resume against the durable record (`bridge.rs: resume_run`). Playwright-verified | — | **Use now**. Stock card must stay unused: it cannot express REST-first + answer-every-interrupt semantics. Known thinness: card shows generic message, not §9's capability/target/risk summary — enrich from the `raxor.approval.requested` CUSTOM event payload (§4) |
| 22 | Elicitation form | §4 ACP elicitation (not named in ADR lifecycle list); §5 `input_required` interrupts; §9-style durable gate pattern | **Absent.** Bridge emits only `reason: "approval"` interrupts; no elicitation emission, no response-schema handling, no durable elicitation record | server + ADR | **Defer**, but recommend ADR addition (§3.8): agents *will* ask structured questions; without a durable record they break §13 reconnect exactly as approvals would have |
| 23 | Option list | Same channel as #22, choices schema | **Absent.** Same as #22 | server + ADR | **Defer** with #22 — one interrupt-schema design covers both |

### Data viz / generative UI

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 24 | Chart | §10 workflow/run observability; §8 artifacts (chart as artifact vs inline data part — ADR doesn't say) | **Absent.** Data-part slot exists upstream; bridge emits no data parts; no chart library chosen | server + UI + ADR | **Defer** — no producer exists. ACP agents emit text/tool calls; a chart needs either an agent convention or a RAXOR tool that emits chart data parts. Decide producer first (§3.7) |
| 25 | Data table | Same as #24; markdown tables already cover static tabular text | **Absent.** Same data-part channel | server + UI | **Defer** — trivial renderer once data exists; markdown tables are the interim. Same producer question as #24 |
| 26 | Generative UI | §14 component surfaces; UI-SPEC decision: **static-only** (registered components, `useRaxorComponent`), declarative/A2UI deferred | **Absent in app.** `generativeUI` part slot + A2UI hooks exist in react-ag-ui; bridge emits nothing; `@raxor.ai/react` has the static registry | ADR (already decided: static-only) | **Defer** per existing decision. The allowlist model is compatible with static-only if/when a producer appears; open-ended A2UI stays out until LI revisits (§3.7) |

### Backend

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 27 | Assistant Cloud | §1/§7 server is authority for conversations/messages; §6 auth; §13 headless daemon | **Absent, deliberately.** Conversations/messages live in `raxor-server` DB; app lists via REST | — | **Not required.** Hosted thread/history would split authority the ADR explicitly centralises, and leak prompts to a third party. Discussion Q for LI: any hosted-deployment scenario where you *want* history outside `raxor-server`? If not, record as permanently out in ADR §14 |
| 28 | Resumable streams | §5 cursor replay (`eventCursor`, snapshot-on-gap); §13 detach/reattach, durable event store | **Partial.** Server side exists: `bridge.rs` replays `workflow_events` after cursor; `@raxor.ai/react` carries `eventCursor`. But the assistant-ui runtime path doesn't wire resume: a dropped stream in the app does not reattach mid-run | adapter | **Defer — highest-priority defer.** This is an ADR §5/§13 promise the app currently breaks on any network blip during a long run. Adapter work only; no ADR change. Sequence first in §4 |
| 29 | Langfuse tracing | §10 provenance/workflow events; §12 effect ledger — ADR's own observability substrate | **Absent.** No export | — | **Not required** as a dependency. RAXOR events/effects are the trace; an OTLP/Langfuse *exporter* is a possible later add-on, not a UI component. Discussion Q for LI: do you want external trace export for debugging agent behaviour, or is the workflow panel (§2) sufficient? |
| 30 | Thread list / history adapters | §7 conversation identity + archive/restore; §5 REST conversations; §13 reattach | **Partial → implementing.** App hand-rolls the list (`GET /api/v1/conversations`, 10 s poll, `App.tsx` sidebar) and switches `conversationId`, but switching starts an empty view — no history hydration. This pass: assistant-message persistence + history hydration adapter | adapter + server (persistence) | **Implementing this pass**. After it lands, decide whether to adopt assistant-ui's experimental `threadList` adapter or keep the hand-rolled list (archive/restore/title-edit still need UI either way — §2) |
| 31 | Feedback adapter | **No ADR feature** — ADR has no message-feedback identity (§3.2) | **Absent → implementing.** No buttons today (ActionBar has Copy/Regenerate/Export). This pass: feedback table + endpoint + `ActionBarPrimitive.FeedbackPositive/Negative` | server + ADR (retroactive) | **Implementing this pass**; propose ADR addition recording feedback as a first-class record (who/what it attaches to: message? run? profile revision?) so it can feed profile/policy tuning later (§3.2) |

### Agent tools

| # | Component | ADR feature(s) invoked | Current state | Gap | Verdict |
|---|---|---|---|---|---|
| 32 | Agent Tool (frontend tools) | §5 AG-UI `tools` in `RunAgentInput`; §2 MCP boundary (tools are agent-side); §9 approval for mutating client tools — undefined | **Absent in app.** `@raxor.ai/react` has its own frontend-tool loop; bridge does not execute/return browser tool results for the assistant-ui runtime | server + ADR | **Defer** — needs ADR decision: are browser tools a supported capability class, how are they approved (§9), and how do results enter provenance (§10)? Without that, wiring the toolkit creates an unapproved side-effect channel. §3.12 note |
| 33 | DevTools | §10/§12 observability (product surface is workflow/approval panels) | **Absent.** Server logs + (future) panels cover it | — | **Not required** as product surface. Discussion Q for LI: want it in dev builds only (`import.meta.env.DEV`) for runtime debugging? Cheap to add, zero product commitment — recommend yes-dev-only, recorded as such |
| 34 | MCP server tools | §2/§3 MCP is agent-to-tool, server-exposed; agents bring their own tools via ACP (§4) | **Absent.** No browser-side MCP hosting | — | **Not required.** Browser-hosted MCP duplicates what ACP agents already bring and inverts the §3 boundary. Discussion Q for LI: any browser-only tool (DOM, clipboard, local files via File System Access) you want agents to call? That is #32's question, not MCP's |

---

## 2. Reverse map: ADR features with no assistant-ui component

assistant-ui covers the chat column. Everything below is ADR surface
the catalogue does not provide; it must be hand-built in
`apps/raxor-ui` (composed from `@raxor.ai/react` hooks/surfaces) or it
does not exist. "Now" = state at this doc's date, before this pass
lands.

| ADR feature | ADR § | Surfaced now | Proposed surface |
|---|---|---|---|
| Workspace register/select, worktree create/select | §8, §7; DECISIONS workspace model | **Not in app.** Server: `workspaces`/`workspace_worktrees` entities + conversation binding in `routes.rs`; bridge resolves root/worktree per run. App has no workspace UI; conversations silently use whatever the server defaults to | **Implementing this pass:** workspace panel (register/select/worktree) + workspace files endpoint. Composer chrome should always show active workspace/worktree (UI-SPEC layout) — a run in the wrong root is a §8 containment incident, not a cosmetic bug |
| Capability grants (Always Allow records: list, expiry, revoke) | §9, §10 `capability_grants` | **Invisible.** Grants are created by approval decision (`routes.rs`) and honoured by bridge auto-grant (`raxor.approval.auto_granted` CUSTOM event), but no UI lists or revokes them. User clicks Always Allow and can never see or undo it | Grants panel (per session/conversation): capability, target pattern, workspace, policy revision, expiry, Revoke. Also surface auto-granted events inline in chat ("auto-allowed by grant …") so silent grants are auditable in-flow. **Safety-relevant; sequence early (§4)** |
| Petri workflow visualization (places/transitions/tokens, fan-out/join, token state) | §10, §14 workflow views | **Not in app.** Server: projection created per run (`bridge.rs: create_projection`), `GET /workflows/{id}/snapshot` (`routes.rs`). UI-SPEC specifies right panel (Petri projection/plan); app has no right panel | Read-only projection panel first (ADR §10: "UI initially renders a read-only projection"): places/transitions/tokens from snapshot + live `STATE_DELTA`, token state colour, click token → provenance/events. Editable graph stays deferred per ADR |
| Artifact lake browser (list, download, metadata, delete, retention) | §8, §5 artifact REST | **Not in app.** Full REST exists (`routes.rs: upload/list/get/download/patch/delete_artifact`); app touches artifacts only via this pass's attachment upload | Artifacts panel: list per conversation/run, download, delete, metadata; attachment chips in chat link to the same record. Retention/lifecycle UI only when lifecycle policy exists (ADR defers it) |
| Profile / policy admin (editable versioned profiles, approval policies, revisions) | §7, §5 profiles REST, §9 policy revision | **Select-only.** App lists profiles/agents, creates a profile on demand for a bare agent (`App.tsx: selectProfile`); no edit, no revision history, no approval-policy UI. Server: profiles + `approval-policies` entities, revision endpoint | Profile editor (agent, model, instructions, enabled tools, approval policy, workspace policy, layout) with revision list/diff; approval-policy editor (read-only auto-allow classes etc.). Until then §7 "editable and versioned in first release" is API-only |
| Run replay / event cursor (reattach, replay from cursor, snapshot-on-gap) | §5, §13 | **Server-only.** Cursor replay in `bridge.rs`, `GET /runs/{id}/events?after=` in `routes.rs`; app never reattaches (see #28) and has no run inspector | (a) Wire resumable streams (#28). (b) Run inspector: run list per conversation, status, replay events, cancel/archive/restore (§5 run REST exists, unused by app) |
| Remote ACP / tunnel status (transport, endpoint, auth failure, session state) | §4 remote-ws/remote-http, tunnel token env-only; §7 session record | **Connection panel only** (server URL + API key + profile/agent select). No per-agent transport/status, no session list, remote auth failure surfaces only as a failed run | Agents/sessions panel: agent, transport (stdio/remote-ws/remote-http), endpoint (never the token), session status, last error. Explicit remote-auth-failure state per §6 ("must not silently fall back") |
| API-key admin (create/list/revoke/rotate, scopes, expiry) | §6, §5 api-keys REST | **Not in app.** App only *consumes* a pasted key (sessionStorage). Admin key must never be in browser (§6) — so this UI, if built, is a local/Tauri or CLI surface, not the hosted SPA | Prefer CLI (`@raxor.ai/ui`) + Tauri-local settings over web UI. If web: admin operations gated by `X-Raxor-Admin-Key` entered per-operation, never stored. Decide surface before building (§4) |
| Tauri shell (macOS packaging, local server lifecycle, bootstrap key provisioning) | §14, §1, §6 bootstrap key | **Not surfaced.** Web SPA only in app; Tauri excluded from pnpm workspace (DECISIONS), built via CLI/CI | Tauri shell owns: spawn/supervise local `raxor-server`, inject bootstrap key (removing paste-the-key UX), lake-dir picker, native file dialogs for workspace registration. Until then the connection panel is the de-facto shell |
| Scheduler / effects / leases observability (priority lanes, effect ledger, lease fencing, retries, unknown effects) | §12, §11, §10 effects/leases tables | **Invisible.** No UI; presumably server-side tables only. `unknown` effects require "explicit operator decision" (§12) — there is currently no operator surface to make it | Ops panel (may start read-only): effects by run (intent/result/status/attempt), leases (owner/expiry/fencing epoch), retry queue, and an action for `unknown` effects (resolve as succeeded/failed with audit). Without the action, §12 recovery is uncompletable from the product |

Also ADR UI-relevant and currently thin, though adjacent to catalogue
items: conversation archive/restore/title (§7 — list exists, actions
don't), approvals queue across conversations (§9 — cards are in-thread
only; a pending approval in a background conversation is invisible
until you open it), plan view (`STATE_DELTA` plan updates emitted by
bridge, rendered nowhere).

---

## 3. ADR corrections / discussion — PROPOSED, not decided

Everything in this section is a **proposal for LI to decide**. None of
it is recorded in the ADR or `docs/DECISIONS.md` yet. Wave slots:
**W-A** = this pass (already implementing; proposal is to record it in
ADR), **W-B** = next wave, **W-C** = later/trigger-based, **Out** =
propose recording as explicitly out of scope.

### 3.1 Dictation / voice — PROPOSED: add to ADR §14 (W-A, record-only)
Already shipped (#12) with no ADR basis. Proposal: §14 names
client-side dictation (Web Speech API, audio never leaves the browser)
as in-scope, and server-side ASR / voice *output* (TTS) as out until a
separate decision — TTS would need an effect-ledger entry (§12) and a
provider choice. Rationale: unrecorded features drift; the privacy
boundary (browser-only) is the decision worth writing down.

### 3.2 Message feedback — PROPOSED: add identity to ADR §7 (W-A)
Implementing this pass (#31) with no ADR identity. Proposal: feedback
is a durable record keyed to (message, run, profile revision, verdict,
optional note, actor, timestamp), append-only (changing your mind adds
a row). Rationale: feedback that can't be joined to profile revision
and run provenance (§7/§10) is a thumbs-up counter, not evidence for
tuning profiles/policies. Decide now while the table is being created;
retrofitting keys later is a migration.

### 3.3 Branching / message editing — PROPOSED: defer with design note (W-C)
BranchPicker is rendered (hidden, single-branch) and Regenerate works,
but editing a user message would fork history locally while the server
conversation is authoritative (audit). ADR §7 has no branch identity
for conversations/messages (workflow tokens have `branch_key`, §10 —
different thing). Proposal: record that message edit/branch requires
server-side branch semantics (branch = new conversation forked at
message, or message-tree with parent pointers + ACP session
consequences) and defer until LI wants edit-and-resend enough to pay
for it. Interim: hide/disable edit affordances so users don't create
local-only forks that vanish on hydration. Discussion Q: is
edit-and-resend a daily-driver need for coding-agent work, or is
"new conversation + paste" acceptable for v1?

### 3.4 Attachments UX — PROPOSED: amend ADR §8 with attachment semantics (W-A)
§8 covers lake storage; it does not define attachment *semantics*:
inline content vs artifact reference into the ACP prompt, size/type
limits per profile, whether attachments persist in history as parts
(#7/#8), or re-attachment across runs. This pass forces these choices.
Proposal: record the chosen semantics in §8 as they land, including
the ACP leg (content blocks vs path reference — path reference only
valid inside the workspace root, §8 containment).

### 3.5 Follow-up suggestion generation — PROPOSED: defer (W-C)
Static chips ship (#9/#14); generated follow-ups (agent- or
server-produced next prompts) have no ADR basis and no producer.
Proposal: defer until there's a producer design (extra model call =
effect + cost + latency, §12; or agent-emitted suggestion events).
Trigger: users asking "what next" in real sessions. Cheap interim:
profile-defined suggestion lists (profile already carries layout/
instructions, §7) — W-B if wanted.

### 3.6 Chain-of-thought / reasoning retention — PROPOSED: clarify in ADR §5/§10 (W-B)
CoT renders (#18) and reasoning streams (#3), but ADR doesn't say
whether reasoning is persisted, replayed (§5 cursor), hydrated in
history (#30), exported, or redacted. Reasoning can contain sensitive
workspace content. Proposal: decide retention explicitly — recommend
persist as run events (already true via `workflow_events`) but exclude
from history hydration by default, collapsed in live view. Discussion
Q: do you want reasoning visible after reload, or live-only?

### 3.7 Chart / table / generative UI — PROPOSED: keep static-only, name the producer question (W-C)
Existing decision (UI-SPEC): static registered components only;
declarative A2UI deferred. #24–#26 all block on the same missing
piece: **no producer emits data parts**. Proposal: ADR records that
data-part/generative emission requires a producer decision (RAXOR
frontend-tool results, an MCP tool agents call, or ACP update
convention) plus an allowlist registry, and stays deferred until a
concrete use case (e.g. workflow metrics chart in the Petri panel —
which RAXOR itself can produce without agent cooperation). Markdown
tables cover the interim.

### 3.8 Elicitation / option-list — PROPOSED: add to ADR §4/§5/§9 pattern (W-B)
The ADR lifecycle list (§4) omits ACP elicitation; bridge emits only
approval interrupts. Agents asking structured questions is normal ACP
behaviour, and an unrecorded question breaks §13 reconnect. Proposal:
elicitation = durable gate like approvals (persist before emit,
idempotent response, replay unresolved, expiry), interrupt
`reason: "input_required"` with a response schema; option-list is the
choices-schema special case. One design covers #22 + #23. Recommend
W-B, before a real agent hits it in production use.

### 3.9 Mentions / slash commands — PROPOSED: add registry + semantics to ADR §14 (W-A record, W-B expand)
Implementing this pass (#15/#16) on `unstable_` upstream APIs. ADR is
silent on: mention resolution semantics (inline vs reference vs
forwardedProps), slash-command registry (client vs server commands,
who registers, permissions — e.g. a `/approve-all` must never exist),
and discoverability. Proposal: record this pass's semantics; require
an ADR note before any server-effecting slash command or
content-inlining mention ships. Pin assistant-ui versions; `unstable_`
APIs churn.

### 3.10 RTL / i18n — PROPOSED: explicit scope statement in ADR §14 (W-C / Out for v1)
RTL is free-but-untested (#19); there is no i18n at all (all strings
hard-coded English in `App.tsx`). Proposal: ADR states v1 is
English-only, layout must stay direction-agnostic (logical CSS), and
string externalisation is deferred until a second locale is a real
requirement. Recording "out for v1" prevents both accidental
hard-coding debt and speculative i18n framework adoption. Discussion
Q: any near-term non-English / RTL user?

### 3.11 DevTools / tracing — PROPOSED: dev-only DevTools; tracing export deferred (W-B / W-C)
#33/#29. Proposal: assistant-ui DevTools allowed in dev builds only,
never in release bundle; external tracing (Langfuse/OTLP) deferred —
§10 events + §12 effects are the trace of record, export is an
additive exporter if LI wants it. Discussion Q in #29 stands.

### 3.12 Interactables / frontend tools — PROPOSED: defer behind a state-mutation decision (W-C)
#20/#32 share one ADR hole: client-originated state changes and
browser tool execution have no provenance, approval, or effect-ledger
story (§9/§10/§12 all assume server/agent-originated effects).
Proposal: record as deferred pending a design for (a) who may mutate
shared state, (b) approval class for mutating frontend tools,
(c) how results enter the effect ledger. Do not wire either
opportunistically; both are side-effect channels.

### 3.13 Message queue — PROPOSED: decide queue-vs-steer semantics (W-B)
Not a catalogue entry and absent everywhere: while a run is streaming,
the composer offers only Stop; there is no queue-next-message,
steer/interrupt-and-redirect, or edit-queued-message. ADR §12 has
scheduler lanes server-side but no composer-level semantics; §4 ACP
`session/prompt` during an active turn is agent-dependent. Proposal:
decide explicitly — recommend client-side queue (send on run
completion, visible, cancellable) for W-B, steering deferred until
ACP agent behaviour is known. Discussion Q: when the agent is
mid-run, do you reach for queue, steer, or stop-and-resend?

Also noticed, smaller: ADR §14 still says "assistant-ui integration"
and `@raxtor/*` scope; DECISIONS/UI-SPEC supersede both (Option C,
`@raxor.ai/*`, assistant-ui app-only). Proposal: fold those corrections
into ADR §14/§15 text so the ADR stops contradicting the build.

---

## 4. Sequenced remaining gaps (effort / risk)

Effort: S ≤ 1 day · M = days · L = week+. Risk = chance of rework or
of breaking an ADR invariant if done casually.

| Order | Gap | Effort | Risk | Why this order |
|---|---|---|---|---|
| 1 | Record W-A proposals in ADR (§3.1, 3.2, 3.4, 3.9; §14 scope corrections) while this pass lands | S | Low | Cheapest now; prevents shipped features from being unrecorded decisions |
| 2 | Resumable streams in app (#28): wire `eventCursor` reattach into assistant-ui runtime path | M | Med — runtime internals, duplicate-event handling on replay | Only deferred item that breaks an explicit ADR promise (§5/§13) in normal use (any disconnect mid-run) |
| 3 | Capability-grants panel + inline auto-grant notices (§2) | M | Low | Safety surface for §9; Always Allow without visibility/revocation is the largest trust gap in the current UI |
| 4 | Approval card enrichment from `raxor.approval.requested` payload (capability/target/risk, §9) + cross-conversation approvals queue (§2) | S–M | Low | Payload already emitted by bridge; card currently asks for a decision without showing what is being decided |
| 5 | Verify File/Image parts actually render end-to-end after this pass (#7/#8); bridge ACP leg for attachments (#11) | S (verify) / M (fix) | Med | If upload lands without emission/rendering, rows revert to defer and attachments are write-only |
| 6 | Elicitation + option-list design and build (§3.8) | M–L | Med — durable-gate pattern is known from approvals; schema design is the work | Next agent behaviour that will break reconnect; W-B |
| 7 | Petri read-only panel + plan view (§2) from existing snapshot/`STATE_DELTA` | M | Low | Server data exists; delivers §10/§14 observability claim; also the natural home for a first chart (§3.7) |
| 8 | Artifact lake browser + conversation archive/restore/title (§2) | M | Low | REST complete; pure UI. Needed once attachments create artifacts users must manage |
| 9 | Profile/policy admin UI (§2) | M | Low | §7 first-release claim is API-only until this exists |
| 10 | Message queue (§3.13), reasoning-retention decision (§3.6) | S–M | Low | Daily-driver UX; decisions first, code small |
| 11 | Run inspector + replay UI; agents/sessions status panel (§2) | M | Low | Operability for §4/§5/§13; depends on #2 for replay semantics |
| 12 | Scheduler/effects/leases ops panel incl. `unknown`-effect resolution (§2) | M–L | Med — operator actions need audit/idempotency care | §12 recovery is uncompletable without it, but only bites when effects go unknown |
| 13 | API-key admin surface decision + build (§2); Tauri shell provisioning (§2) | L | Med — §6 admin-key handling must not leak into browser | Removes paste-the-key UX; gated on macOS packaging work anyway |
| 14 | Trigger-based: LaTeX (#13), generated follow-ups (§3.5), chart/table/gen-UI producers (§3.7), branching (§3.3), interactables/frontend tools (§3.12), i18n (§3.10) | varies | varies | Each waits on its named trigger/decision in §3; none should start speculatively |

**Not required, no sequence:** Streamdown (#17), Assistant Cloud
(#27), Langfuse as dependency (#29), DevTools in release (#33), MCP
server tools in browser (#34) — each with a discussion question for LI
in §1; if LI answers any of them "yes, actually", that row re-enters
this sequence at the position its rationale implies.

## Style checklist (assistant-ui default look, LI 2026-12-24)

Replicated with CSS variables in `apps/raxor-ui/src/app.css` (no
Tailwind/shadcn import; published package stays headless):

- [x] Thread column centered, max-width 48rem; composer same width.
- [x] Composer: rounded-3xl (24px) container, textarea on top, internal
      toolbar (+ attach left; mic + circular ↑ send / ■ stop right,
      foreground-on-background).
- [x] User message: muted rounded-3xl bubble, right-aligned, max 80%.
- [x] Assistant message: plain text, no bubble/border.
- [x] Action bar: icon buttons (copy/regenerate/export/feedback),
      visible on hover/focus, not text pills.
- [x] Suggestion chips: rounded-full outline.
- [x] Tool/reasoning: collapsible rounded cards.
- [x] Attachment chips inside composer; approval card inline with
      capability/target (ADR §9).
- [x] Errors: human-readable sentence (nested ACP JSON unwrapped
      server-side + client-side), never raw JSON box.
- [x] Dark + light via `?theme=` and toggle; Playwright asserts
      composer radius/circular send/textarea and screenshots both.

> Update 2026-12-24 (elements pass): docs/ASSISTANT-UI-ELEMENTS.md maps all
> 151 /elements entries; capability-grants panel (gap #3) and approval
> enrichment (part of #4) landed there. Resumable streams (#2) remain open.
