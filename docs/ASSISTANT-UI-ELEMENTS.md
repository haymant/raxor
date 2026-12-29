# assistant-ui /elements × RAXOR — thorough study

Date: 2026-12-24. Source: https://www.assistant-ui.com/elements (151 elements, 14 categories, fetched 2026-12-23 21:51 UTC) plus per-element pages fetched in four batches. Cross-refs: docs/ASSISTANT-UI-AUDIT.md (34 components), docs/ASSISTANT-UI-ADR-MAP.md (component→ADR, style checklist).

## Evidence limits (read first)

- Element previews are live JS (`fig. 01 · plays once…`); text fetch exposes no static screenshots. Visual claims below come from page prose + explicit Tailwind classes where printed. Shared tokens (`paper`, `field`, `mono`, `inkButton`, `ghostButton`, `floating`, `ShimmerLabel` from `surfaces.tsx`) are named but not defined in page text — exact radii/colours of those tokens are NOT evidenced and are not asserted here.
- HTTP 429 rate-limit prevented fetching some pages (not retried): feedback-dialog, stopped-run, day-separator, speaker-identity, regenerate-menu, confidence-marker, activity-graph, math-block, spec-sheet, comparison-card, timeline, job-progress, score-breakdown, composer-context, draft-restore, context-breakdown, prompt-library, command-palette, voice-conversation, read-aloud, task-card, thread-list-sidebar, orb, reasoning, message-timing, conversation-map, context-display, mcp-config, attachment, follow-up-suggestions, link-preview, image-gallery, geo-map, media-player (last four + generative cards: search-snippet evidence). Their rows say so; re-fetch throttled before building on them.
- Class-evidenced geometry: composer `rounded-[24px] p-2.5`, input `min-h-11 px-3 text-[15px]`, send `size-8 rounded-full` ink button, menus `rounded-2xl p-1.5` rows `rounded-[10px] px-2.5 py-2`, cards `rounded-[20px]`/`rounded-2xl`, pills `h-8 rounded-full px-3.5 text-xs`, icon buttons `size-6/7` + Lucide `size-3.5`, meta text `mono`, status colours blue-500 active / emerald ok / amber warn / red-500 failure.

## Verdict counts (151 elements)

- Exploit now (already used): 26
- Implemented this pass: 25 (incl. 2026-12-27 reviewable-diff + syntax-highlighter approval upgrade)
- Defer (reason in row): 69
- Not required (discussion): 31

Dependency boundary unchanged: assistant-ui deps only in `apps/raxor-ui`; `@raxor.ai/react` stays headless; styling replicated with `--rx-*` CSS variables, no Tailwind/shadcn import.

## Implemented this pass

Draft restore (per-conversation, silent), agent-status pill + thinking/typing dots, context ring (labelled estimate), command palette (⌘K), feedback dialog (reason chips + comment → durable feedback row), quote selection toolbar, read-aloud Speak/StopSpeaking, error Retry, terminal block + code-diff rendering for tool calls, data-part table / spec-sheet / bar-chart, thread search + Today/Yesterday/Earlier grouping + archive, agent card, capability-grants panel with revoke (server: `revoked_at`/`revoked_reason` added to grant PATCH columns), runs panel with cancel, artifacts panel with download, attachment thumbnails, seamless composer textarea. Code: `apps/raxor-ui/src/elements.tsx`, `App.tsx`, `app.css`.


## Reasoning

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Loader](https://www.assistant-ui.com/elements/loading-state) | §5/§14 streaming | partial: typing dots | implemented this pass | pixel-matrix loader not replicated; status pill+dots instead |
| [Thinking indicator](https://www.assistant-ui.com/elements/thinking-indicator) | §5 run status | absent→added | implemented this pass | blue pulsing dot + label + elapsed in AgentStatusPill |
| [Streaming text](https://www.assistant-ui.com/elements/streaming-text) | §14 | absent | defer | word tint/caret needs custom text renderer; markdown smoothing only |
| [Typing indicator](https://www.assistant-ui.com/elements/typing-indicator) | §14 | used | implemented this pass | animated 3-dot bounce, bare variant |
| [Reasoning effort](https://www.assistant-ui.com/elements/reasoning-effort) | §7 profile/model params | absent | defer | no effort field in profile/ACP negotiation yet |
| [Guardrail notice](https://www.assistant-ui.com/elements/guardrail-notice) | §9 policy | absent | defer | bridge does not emit content-filter status |

## Messages

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Message pair](https://www.assistant-ui.com/elements/message-pair) | §14 | used | exploit now (already) | user bubble rounded-3xl vs theirs rounded-2xl; assistant plain |
| [Message branches](https://www.assistant-ui.com/elements/message-branches) | §7 (proposed §3.3) | used | exploit now (already) | BranchPicker present; branch semantics server-side undecided |
| [Message actions](https://www.assistant-ui.com/elements/message-actions) | §14 | used | exploit now (already) | icon row hover; emoji thumbs vs Lucide, no more-menu |
| [Error state](https://www.assistant-ui.com/elements/error-state) | §5 errors | partial→retry added | implemented this pass | red tint banner + Retry pill; no retrying shimmer state |
| [Message queue](https://www.assistant-ui.com/elements/message-queue) | §5 (proposed §3.13) | absent | defer | queue-vs-steer undecided; runtime capability untested vs bridge |
| [Edit a sent message](https://www.assistant-ui.com/elements/edit-message) | §7 (proposed) | absent | defer | needs branch/edit server semantics |
| [Feedback dialog](https://www.assistant-ui.com/elements/feedback-dialog) | §7 (proposed §3.2) | absent→added | implemented this pass | reason chips + comment POSTed; page itself 429, design from catalogue desc |
| [Stopped run](https://www.assistant-ui.com/elements/stopped-run) | §12 cancellation | partial: Cancel | defer | no continue-from-stopped; page 429 |
| [Timestamps](https://www.assistant-ui.com/elements/day-separator) | §7 | absent | defer | history rows have created_at; runtime message timestamps not threaded; page 429 |
| [Speaker identity](https://www.assistant-ui.com/elements/speaker-identity) | §7 multi-agent deferred §13 | absent | defer | single agent per conversation today; page 429 |
| [Regenerate with](https://www.assistant-ui.com/elements/regenerate-menu) | §7 profiles | partial: regenerate | defer | fork-to-profile needs run semantics; page 429 |
| [Confidence](https://www.assistant-ui.com/elements/confidence-marker) | none | absent | not required | no claim-provenance data from ACP; discussion: want inferred/guess marking? |

## Tool use

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Run activity](https://www.assistant-ui.com/elements/run-activity) | §5/§10 projection | partial: thought group | exploit now (already) | approvals outside disclosure ✓; label is step count, not 'Worked for…' |
| [Tool call](https://www.assistant-ui.com/elements/tool-call) | §4/§5 tool events | used | exploit now (already) | always-open card vs one-line disclosure trigger |
| [Tool timeline](https://www.assistant-ui.com/elements/tool-timeline) | §10 | absent | defer | needs verb/target/file-stats projection from tool events |
| [Terminal block](https://www.assistant-ui.com/elements/terminal-block) | §4 shell tools | absent→added | implemented this pass | dark ink panel + exit status; no streaming lines/ANSI/copy |
| [Code diff](https://www.assistant-ui.com/elements/code-diff) | §8 workspace | implemented | implemented (2026-12-27 approval upgrade) | per-file header: path + new/modified/deleted badge + `+n −n`; tinted +/- lines (hljs diff) in approval preview for edit/patch/ACP diff blocks |
| [Reviewable diff](https://www.assistant-ui.com/elements/reviewable-diff) | §9 approvals | implemented (read-only review) | implemented (2026-12-27 approval upgrade) | capped ~180px preview + Expand/Collapse, sticky approve/deny bar, one-line receipt after decision (details expandable); per-hunk keep/discard still needs durable gate design — decision stays whole-tool-call |
| [File tree](https://www.assistant-ui.com/elements/file-tree) | §8/§10 | absent | defer | run-touched-files projection not emitted |
| [Elicitation form](https://www.assistant-ui.com/elements/elicitation-form) | §4/§9 (proposed §3.8) | absent | defer | durable elicitation gate design pending |
| [Server panel](https://www.assistant-ui.com/elements/mcp-server-panel) | §3 MCP | absent | defer | server does not expose MCP server inventory to UI |
| [Tool failure](https://www.assistant-ui.com/elements/tool-error) | §5/§12 retry | partial: status text | defer | no attempt count/retry-without-restart |
| [Permission grant](https://www.assistant-ui.com/elements/permission-grant) | §9 capability grants | card used; panel added | implemented this pass | grants list + revoke in sidebar; card lacks grants[] reach lines |
| [Computer use](https://www.assistant-ui.com/elements/computer-use) | none | absent | not required | no browser-driving agent; discussion: ever in scope? |
| [Code runner](https://www.assistant-ui.com/elements/code-runner) | none (shell via agent) | absent | not required | running code is agent tool + approval, not UI execution |

## Knowledge

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Web search](https://www.assistant-ui.com/elements/web-search) | §4 agent tools | absent | defer | renders when bridge emits search tool results with sources |
| [Inline citation](https://www.assistant-ui.com/elements/inline-citation) | none | absent | defer | no citation data model in ADR — missed-feature candidate |
| [Link preview](https://www.assistant-ui.com/elements/link-preview) | §8 artifacts | absent | defer | URL unfurl needs server fetch + SSRF policy (§6) |
| [Image generation](https://www.assistant-ui.com/elements/image-generation) | none | absent | not required | no image-gen agent; placeholder only |
| [Image gallery](https://www.assistant-ui.com/elements/image-gallery) | §8 artifacts | partial: image part | defer | grid+lightbox when agent returns multiple images |
| [Retrieval chunks](https://www.assistant-ui.com/elements/retrieval-chunks) | none | absent | defer | no RAG in ADR — missed-feature candidate |
| [Document reference](https://www.assistant-ui.com/elements/document-reference) | §8 artifacts | absent | defer | needs page-anchor citation data |
| [Memory](https://www.assistant-ui.com/elements/memory-chips) | none | absent | not required | no user-memory feature in ADR; discussion: add? |
| [Research report](https://www.assistant-ui.com/elements/research-report) | §10 workflow | absent | defer | outline projection possible from workflow snapshot |
| [Map](https://www.assistant-ui.com/elements/map-answer) | none | absent | not required | schematic pins; no location feature |
| [Geo map](https://www.assistant-ui.com/elements/geo-map) | none | absent | not required | real tiles; no location feature (also: no CDN map tiles in our shell) |

## Structured output

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Data table](https://www.assistant-ui.com/elements/data-table) | §14 generative (static) | absent→added | implemented this pass | data parts render table; no sorting/container-query cards |
| [Number ticker](https://www.assistant-ui.com/elements/number-ticker) | none | absent | not required | decorative count animation |
| [Chart](https://www.assistant-ui.com/elements/chart) | §14 generative (static) | absent→added | implemented this pass | bar chart from numeric data part; no area/line/delta |
| [Media player](https://www.assistant-ui.com/elements/media-player) | §8 artifacts | partial: file part | defer | audio/video file parts should route to inline player |
| [Web preview](https://www.assistant-ui.com/elements/web-preview) | §8 artifacts | absent | defer | sandboxed preview needs safe-content-frame decision |
| [Diagram](https://www.assistant-ui.com/elements/diagram) | §10 workflow | absent | defer | zoom chrome for Petri/workflow rendering |
| [Flow graph](https://www.assistant-ui.com/elements/flow-graph) | §10 Petri projection | absent | defer | natural fit: places/transitions/tokens as nodes/edges — sequenced |
| [Activity graph](https://www.assistant-ui.com/elements/activity-graph) | §13 daemon | absent | defer | run calendar from runs REST; page 429 |
| [Math](https://www.assistant-ui.com/elements/math-block) | none | absent | defer | LaTeX trigger-based (audit #13); page 429 |
| [Spec sheet](https://www.assistant-ui.com/elements/spec-sheet) | §14 generative | absent→added | implemented this pass | object data part renders dt/dd spec; page 429 |
| [Comparison](https://www.assistant-ui.com/elements/comparison-card) | none | absent | defer | generative vocabulary candidate; page 429 |
| [Timeline](https://www.assistant-ui.com/elements/timeline) | §10/§12 events | absent | defer | run event timeline from replay API; page 429 |
| [Job progress](https://www.assistant-ui.com/elements/job-progress) | §11/§12 long runs | absent | defer | weighted stages/ETA need workflow progress data; page 429 |
| [Score breakdown](https://www.assistant-ui.com/elements/score-breakdown) | none | absent | not required | no scoring feature; page 429 |

## Agents

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Agent plan](https://www.assistant-ui.com/elements/agent-plan) | §10 plan projection | absent | defer | update_plan tool rendering when agents emit it |
| [Subagent list](https://www.assistant-ui.com/elements/subagent-list) | §13 delegation deferred | absent | defer | child runs exist in schema (parent_run_id); no dispatch UI |
| [Task card](https://www.assistant-ui.com/elements/task-card) | §13 delegation | absent | defer | nested transcript lanes; snippet-evidence only |
| [Agent status](https://www.assistant-ui.com/elements/agent-status) | §5/§13 | absent→added | implemented this pass | pill: pulsing dots + tool/thinking label + elapsed |
| [Approval card](https://www.assistant-ui.com/elements/approval-card) | §9 | used | exploit now (already) | REST-first decision ✓; summary header + write/diff preview, sticky actions, one-line receipt after decision (2026-12-27) |
| [Option list](https://www.assistant-ui.com/elements/option-list) | §9 (proposed §3.8) | absent | defer | human-tool question gate design pending |
| [Question flow](https://www.assistant-ui.com/elements/question-flow) | §9 (proposed) | absent | defer | multi-question receipt; design pending |
| [Recommendation card](https://www.assistant-ui.com/elements/recommendation-card) | §9 | absent | defer | propose-change gate; confidence bars are decorative |
| [Artifact card](https://www.assistant-ui.com/elements/artifact-card) | §8 artifacts | partial→panel added | implemented this pass | artifacts list+download; no live writing/word count |
| [Todo list](https://www.assistant-ui.com/elements/todo-list) | §10 | absent | defer | update_todos rendering when agents emit it |
| [Agent card](https://www.assistant-ui.com/elements/agent-card) | §4/§7 profiles | partial→added | implemented this pass | profile/agent/transport/model spec in sidebar; no skills/connect |
| [Handoff](https://www.assistant-ui.com/elements/agent-handoff) | §13 deferred | absent | defer | multi-agent handoff not in v1 |
| [Background runs](https://www.assistant-ui.com/elements/background-inbox) | §13 headless/reconnect | absent→added | implemented this pass | runs panel w/ status+cancel; not cross-conversation inbox |
| [Checkpoints](https://www.assistant-ui.com/elements/checkpoint-history) | §12 recovery | absent | defer | worktree/snapshot restore points not exposed |
| [Schedule](https://www.assistant-ui.com/elements/schedule-card) | none | absent | not required | no scheduler in ADR — missed-feature candidate? |

## Observability

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Trace waterfall](https://www.assistant-ui.com/elements/trace-waterfall) | §10/§12 | absent | defer | spans from run events/timing; sequenced with run inspector |
| [Cost meter](https://www.assistant-ui.com/elements/cost-meter) | none | absent | defer | no token/cost accounting in ADR — missed-feature candidate |
| [Quota banner](https://www.assistant-ui.com/elements/quota-banner) | none | absent | not required | no quota/billing model |

## Composer

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Composer](https://www.assistant-ui.com/elements/composer) | §14 | used | exploit now (already) | rounded-[24px] container, textarea, toolbar, circular ink send ✓ (class-evidenced) |
| [Slash commands](https://www.assistant-ui.com/elements/composer-slash-commands) | §14 (proposed §3.9) | used | exploit now (already) | menu styling approximated; registry is app-local |
| [Mentions](https://www.assistant-ui.com/elements/composer-mentions) | §8/§14 | used | exploit now (already) | profiles/agents/files; no directive chips in sent message |
| [Attachments](https://www.assistant-ui.com/elements/composer-attachments) | §8 lake | used | exploit now (already) | chip+thumb+remove; no per-file progress bar |
| [Models](https://www.assistant-ui.com/elements/composer-model-picker) | §7 profiles | partial: sidebar select | defer | model lives in sidebar, not composer rail |
| [Dictation](https://www.assistant-ui.com/elements/composer-voice) | §14 (proposed §3.1) | used | exploit now (already) | mic/stop buttons; no waveform morph/timer |
| [Context](https://www.assistant-ui.com/elements/composer-context) | §7 (approx) | absent→added | implemented this pass | token ring, chars/4 estimate labelled; red >80% (theirs >85%) |
| [Draft restore](https://www.assistant-ui.com/elements/draft-restore) | §14 | absent→added | implemented this pass | per-conversation localStorage restore, silent (theirs: banner w/ restore/discard) |
| [Context breakdown](https://www.assistant-ui.com/elements/context-breakdown) | none | absent | defer | needs system/tools/messages token split from server |
| [Prompt library](https://www.assistant-ui.com/elements/prompt-library) | none | absent | defer | saved prompts not in ADR — missed-feature candidate |
| [Command palette](https://www.assistant-ui.com/elements/command-palette) | §14 | absent→added | implemented this pass | ⌘K, filter+Enter; no grouping/arrow navigation |

## Voice

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Voice conversation](https://www.assistant-ui.com/elements/voice-conversation) | none | absent | defer | duplex voice not in ADR; dictation only |
| [Read aloud](https://www.assistant-ui.com/elements/read-aloud) | §14 (proposed) | absent→added | implemented this pass | Speak/StopSpeaking via speech adapter; no karaoke word highlight/rate |

## Thread

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Chat panel](https://www.assistant-ui.com/elements/chat-panel) | §14 | used (full thread) | exploit now (already) | our thread is the panel; no fixed-height card |
| [Empty state](https://www.assistant-ui.com/elements/empty-state) | §14 | used | exploit now (already) | greeting+suggestions; composer not centred in empty state |
| [Scroll anchor](https://www.assistant-ui.com/elements/scroll-anchor) | §14 | used | exploit now (already) | scroll-to-bottom pill; no unseen-count |
| [Canvas](https://www.assistant-ui.com/elements/canvas-split) | §8 artifacts | absent | defer | document-beside-thread for artifact editing |
| [Connection state](https://www.assistant-ui.com/elements/connection-state) | §5/§13 reconnect | partial: header status | defer | resumable-stream reattach still the gap (ADR-map #2) |
| [Shared conversation](https://www.assistant-ui.com/elements/shared-conversation) | §6 auth | absent | defer | read-only share links need auth design |
| [Search in conversation](https://www.assistant-ui.com/elements/conversation-search) | §7 | absent | defer | in-thread find; snippet-only evidence |
| [Thread search](https://www.assistant-ui.com/elements/thread-search) | §7 conversations | absent→added | implemented this pass | search + Today/Yesterday/Earlier + archive; no pinned/preview |
| [Launcher](https://www.assistant-ui.com/elements/launcher-bubble) | §14 embedding | absent | defer | floating bubble for embedded @raxor.ai/react consumers |
| [Settings](https://www.assistant-ui.com/elements/settings-panel) | §7 profiles | partial: agent card | defer | model/prompt/temperature editing = profile admin UI |
| [Onboarding](https://www.assistant-ui.com/elements/onboarding) | §14 | absent | defer | first-run tour; connect panel hint serves today |
| [Mobile composer](https://www.assistant-ui.com/elements/mobile-composer) | §14 Tauri/web | partial: responsive CSS | defer | no keyboard-aware bottom sheet/quick chips |

## AUI connected

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Thread](https://www.assistant-ui.com/elements/thread) | §14 | partial: own composition | exploit now (already) | primitives composed directly, not their Thread slot component |
| [Assistant modal](https://www.assistant-ui.com/elements/assistant-modal) | §14 embedding | absent | defer | package has popup/launcher classes; app doesn't use modal |
| [Assistant sidebar](https://www.assistant-ui.com/elements/assistant-sidebar) | §14 | used (own layout) | exploit now (already) | fixed 300px sidebar, not resizable |
| [Thread list](https://www.assistant-ui.com/elements/thread-list) | §7 | partial→improved | implemented this pass | search/groups/archive added; no rename/delete/archived section |
| [Thread list sidebar](https://www.assistant-ui.com/elements/thread-list-sidebar) | §14 | used (own shell) | exploit now (already) | page 429; shell exists |
| [Orb](https://www.assistant-ui.com/elements/orb) | none | absent | defer | voice orb; page 429 |
| [Reasoning](https://www.assistant-ui.com/elements/reasoning) | §5 | used | exploit now (already) | details disclosure; page 429 |
| [Message timing](https://www.assistant-ui.com/elements/message-timing) | §5 | absent | defer | first-token/total/speed stats; page 429 |
| [Conversation map](https://www.assistant-ui.com/elements/conversation-map) | §14 | absent | defer | turn rail; page 429 |
| [Context display](https://www.assistant-ui.com/elements/context-display) | §7 | absent→added | implemented this pass | ring variant (see Composer/Context); page 429 |
| [MCP config dialog](https://www.assistant-ui.com/elements/mcp-config) | §3 MCP | absent | defer | MCP server config/auth UI; page 429 |
| [Attachment](https://www.assistant-ui.com/elements/attachment) | §8 | used | exploit now (already) | thumb/name/remove; page 429 |
| [Follow-up suggestions](https://www.assistant-ui.com/elements/follow-up-suggestions) | §14 (proposed §3.5) | partial: static chips | exploit now (already) | static suggestions; generated follow-ups deferred; page 429 |
| [Tool fallback](https://www.assistant-ui.com/elements/tool-fallback) | §5 | used (own view) | exploit now (already) | no elapsed timer/receipt states |
| [Tool group](https://www.assistant-ui.com/elements/tool-group) | §5 | used | done 2026-12-29 | GroupedParts fold consecutive calls closed by default, count/done/failed/approval badges, auto-open error/approval only, internal scroll; standalone display for generative/host tools, delegate + sub-agents as TaskGroup, plain-English labels; auto-granted approval notes fold into the group badge (live/reload parity) |
| [Quote](https://www.assistant-ui.com/elements/quote) | §14 | absent→added | implemented this pass | selection toolbar Quote primitive wired |
| [Sources](https://www.assistant-ui.com/elements/sources) | none | absent | defer | source chips when bridge emits source parts |
| [Image](https://www.assistant-ui.com/elements/image) | §8 | partial | exploit now (already) | img part renders; no fullscreen zoom/actions |
| [File](https://www.assistant-ui.com/elements/file) | §8 | partial | exploit now (already) | file chip+download; no mime icons/size/player routing |
| [Model selector](https://www.assistant-ui.com/elements/model-selector) | §7 | absent | defer | searchable picker+effort; profile select serves today |
| [Composer trigger popover](https://www.assistant-ui.com/elements/composer-trigger-popover) | §14 | used | exploit now (already) | slash+mention popovers |
| [Directive text](https://www.assistant-ui.com/elements/directive-text) | §14 | absent | defer | mention directives render as plain text in sent messages |

## Renderers

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Markdown text](https://www.assistant-ui.com/elements/markdown-text) | §14 | used | exploit now (already) | react-markdown primitive; no code-header copy button |
| [Syntax highlighter](https://www.assistant-ui.com/elements/syntax-highlighter) | §14 | implemented | implemented (highlight.js, lazy) | markdown code + write-tool approval preview highlighted by file extension (123); unknown language degrades to plain text; not Prism/Shiki |
| [Shiki highlighter](https://www.assistant-ui.com/elements/shiki-highlighter) | §14 | absent | defer | preferred by upstream; bundle cost to weigh |
| [Mermaid diagram](https://www.assistant-ui.com/elements/mermaid-diagram) | §10 workflow | absent | defer | diagram rendering incl. Petri visualisation candidate |
| [Generative UI](https://www.assistant-ui.com/elements/generative-ui) | §14 static-only decision | partial: data parts | defer | own table/spec/chart renderer; no vocabulary/actions |

## Primitives

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Tooltip icon button](https://www.assistant-ui.com/elements/tooltip-icon-button) | §14 | partial: title attr | defer | native title tooltips, not floating tooltip |
| [Model logos](https://www.assistant-ui.com/elements/logos) | none | absent | not required | provider logos; agents are ACP, not model brands |
| [Heat graph](https://www.assistant-ui.com/elements/heat-graph) | §13 | absent | defer | activity calendar from runs; distinct from activity-graph |

## Generative

| Element | ADR feature | RAXOR state | Verdict | Visual / functional gap |
|---|---|---|---|---|
| [Riverside Loft stay](https://www.assistant-ui.com/elements/generative-stays) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Table reservation](https://www.assistant-ui.com/elements/generative-booking) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Order tracking](https://www.assistant-ui.com/elements/generative-order-status) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Flight tracker](https://www.assistant-ui.com/elements/generative-flight-tracker) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Portfolio overview](https://www.assistant-ui.com/elements/generative-portfolio) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Create event](https://www.assistant-ui.com/elements/generative-create-event) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Current weather](https://www.assistant-ui.com/elements/generative-weather-current) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Ride status](https://www.assistant-ui.com/elements/generative-ride-status) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Draft email](https://www.assistant-ui.com/elements/generative-draft-email) | §14 static generative only | absent | defer | vocabulary composition, not bespoke; adopt via generative-ui decision |
| [Shopping cart](https://www.assistant-ui.com/elements/generative-cart) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Playlist](https://www.assistant-ui.com/elements/generative-playlist) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Channel message | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Purchase receipt](https://www.assistant-ui.com/elements/generative-receipt) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Player card | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [Conference session](https://www.assistant-ui.com/elements/generative-event-session) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Confirm dialog | §14 static generative only | absent | defer | vocabulary composition, not bespoke; adopt via generative-ui decision |
| Create task | §14 static generative only | absent | defer | vocabulary composition, not bespoke; adopt via generative-ui decision |
| [Software purchase](https://www.assistant-ui.com/elements/generative-software-purchase) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| [View event](https://www.assistant-ui.com/elements/generative-view-event) | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Generative card 20 | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Generative card 21 | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |
| Generative card 22 | §14 static generative only | absent | not required | consumer-domain card; no RAXOR feature |

## Discussion items for LI

Not required (recommend out unless you say otherwise): confidence marker,
computer use, code runner, image generation, memory chips, map/geo map,
number ticker, score breakdown, schedule, quota banner, model logos, and
19 of 22 generative consumer cards (stay/booking/order/flight/weather/…).
Each is a product-scope question, not a UI gap: e.g. memory chips imply a
user-memory feature the ADR never had; schedule implies a scheduler;
quota/cost imply token accounting.

Possible missed ADR features surfaced by /elements (proposals, not decided):
1. Token/cost accounting (cost meter, context breakdown, message timing) —
   ADR has no usage model; context ring today is a labelled estimate.
2. Citations/sources data model (inline citation, sources, retrieval
   chunks, document reference) — bridge emits no source parts.
3. Prompt library + saved prompts.
4. Plan/todo tool rendering contract (agent plan, todo list) — which ACP
   tool names/args RAXOR standardises on.
5. Diff review as a durable gate (reviewable diff) alongside approvals.
6. Flow-graph/Petri visualisation (flow graph, diagram, mermaid) for §10.
7. Voice conversation (duplex) vs dictation/read-aloud only.

## Fidelity honesty

Screenshots (your_files/raxor-elements-{dark,light,composer}-2026-12-24.png)
were self-checked against the class-evidenced composer geometry and LI's
reference screenshot: rounded-24 container, seamless textarea, + left,
mic + circular ink ↑ right, muted user bubble, plain assistant text,
hover icon actions. Remaining differences: emoji action icons vs Lucide
size-3.5, sidebar cards (connection/workspace/panels) have no upstream
equivalent, tool cards always-open vs one-line disclosure, no shimmer
labels, no streaming word tint. Exact `paper/field` token values remain
unevidenced (see Evidence limits) — pixel parity cannot be claimed.


## Addendum 2026-12-24: Messages 07/09 + Tool timeline 21 (LI live-test alignment)

Studied from the live element pages (fetched 2026-12-23): numbering is
global across categories — Reasoning 01–06, **Messages 07–18** (07
Message pair, 09 Message actions), Tool use 19–31 (19 Tool call, 20
Chain of thought, **21 Tool timeline**). Previews are live JS; design
facts below are from page prose + the published composition code.

### 07 Message pair (`/elements/message-pair`)
One turn = sent message + reply beneath. User: `paper` surface,
`max-w-[85%] self-end rounded-2xl px-3.5 py-2 text-sm` (or `flat`:
plain right-aligned text). Assistant: plain, `text-sm leading-relaxed`,
no bubble. Action row `ActionBarPrimitive.Root hideWhenRunning
autohide="always"` (Thread element uses `autohide="not-last"` — newest
reply always shows actions), `flex items-center gap-1 pt-1`, ghost
`size-7` buttons with `size-3.5` Lucide icons (Copy, RefreshCw).
Streaming: per-word fade, newest words tinted blue settling over
700 ms, blinking trailing cursor (standalone only; runtime shows "●"
via `MessagePartPrimitive.InProgress`).
**RAXOR now:** bubble rounded-2xl/14px padding/text-sm/max-85%,
assistant plain 14px/1.625, actions hover + not-last. Not adopted:
per-word tint/cursor (runtime lane doesn't provide it).

### 09 Message actions (`/elements/message-actions`)
Row: Copy, ThumbsUp, ThumbsDown, RefreshCw, Ellipsis (more). All
Lucide, `size-3.5` in ghost `size-7` buttons, `gap-1`. Each action
confirms in place: copy swaps Copy→Check (`data-copied`, 3 s, emerald
tint standalone), rating fills (`data-submitted`, aria-pressed,
mutually exclusive), regenerate spins while running. More menu:
Radix dropdown, `bg-popover rounded-xl border p-1.5`, items
`rounded-lg px-2.5 py-1.5 text-sm` with `size-4` Download icon +
"Export as Markdown".
**RAXOR now:** exactly this set/order/icons via `lucide-react`
(app-only dep, documented here per boundary rule); copy→Check swap
via `AuiIf s.message.isCopied`; submitted feedback fills; more menu
(Export as Markdown, Read aloud, Stop reading) hand-rolled rounded-xl
(no Radix). ThumbsDown opens the feedback-reason dialog (element:
feedback dialog) instead of submitting bare negative. Emoji/glyph
icons (👍👎⧉↻⬇🔊) removed everywhere incl. composer (Plus/Mic/
Square/ArrowUp), branch picker, archive, theme, scroll-to-bottom.

### 19 Tool call + 21 Tool timeline (`/elements/tool-call`, `/elements/tool-timeline`)
Tool call collapses to **one line**: chevron, shimmering label while
running, primary argument as a mono chip, checkmark once settled, red
cross when failed; click reveals Request block, divider, Result block
(height-animated, controlled open). Timeline: a whole session as
steps — verb + target chip + Lucide kind icon per step
(`read_file`→Read/FileSearch, `run_command`→Ran/Terminal,
`edit_file`→Edited/PenLine), resting label "N steps · M files
changed", active label "Working", file stats (+added/−removed).
**RAXOR now:** consecutive tool calls render as a timeline: rail with
status dots (blue pulsing running, green complete, red failed),
kind icon from ACP `kind` (execute Terminal, read FileSearch, edit
PenLine, search Search, fetch Globe, delete Trash2, move FolderInput,
think Brain, else Wrench), title, primary-arg chip
(command/path/query/url), check/cross, chevron disclosure to
request/result (diff/terminal renderers kept). Header "N steps".
Bridge now sends title/kind/status/input in tool args. Gaps: no
file-stats (+/−) summary (needs diff aggregation), no height
animation, verb is the ACP title rather than a mapped verb.

### Responsive shell (not an element; LI requirement)
≤900 px: sidebar becomes an overlay drawer (header Menu button,
scrim, Esc/scrim/select closes), chat full-width. Previously it
stacked above the chat and made it unusable.

### ACP session/update mapping (bridge)
Verified against agent-client-protocol 5.10.0 / schema 1.26.1
`SessionUpdate` (v1, tagged `sessionUpdate`): agent_message_chunk→
text, agent_thought_chunk→reasoning (REASONING_* lifecycle),
tool_call/tool_call_update→tool events (real title/kind/status;
orphan updates synthesize a labelled start; duplicate terminal
updates suppressed), plan/plan_update/plan_removed→/plan state,
available_commands_update/current_mode_update/config_option_update/
session_info_update/usage_update/notice→STATE_DELTA under /acp,
user_message_chunk dropped (own echo), unknown→state + log. Never
CUSTOM: react-ag-ui renders CUSTOM as tool-call parts, which was the
"▶ acp.session_update" spam in LI's Copilot screenshots.

### ACP session/update → element mapping (LI table, implemented)

Verified variant names against agent-client-protocol 5.10.0 /
schema 1.26.1 `SessionUpdate` (v1): the thought variant is
`agent_thought_chunk` (not `thought_message_chunk`), and
`subagent_update` **does** exist (gated on the `subagents` client
capability, which we now advertise along with `plan`,
`session.notices`, `session.compaction`, `session.configOptions`).
Server folds every update into per-session state
(`fold_session_update`) seeded into each run's STATE_SNAPSHOT, so
commands/mode/usage/plan persist across runs; `POST
/conversations/{id}/acp-session` ensures the session pre-prompt so
selectors populate before the first message.

| ACP variant | Element | Status |
|---|---|---|
| agent_message_chunk | Thread + MarkdownText | done (streamed text) |
| user_message_chunk | Thread (own echo dropped) | done |
| agent_thought_chunk | Reasoning collapsible, shimmer while streaming, collapses on finish | done |
| tool_call / tool_call_update | Tool timeline steps; TerminalBlock for execute, CodeDiff for diffs (ReviewableDiff gate = approval card, not inline) | done |
| session/request_permission | ApprovalCard (REST decision first, then interrupt resume) | done |
| plan / plan_update / plan_removed | AgentPlan/TodoList with step states + progress | done |
| subagent_update | SubagentList/TaskCard (patch-merged by sessionId) | done (display; child transcript via session_message is state-only) |
| session_info_update | ThreadList title/timestamp, persisted server-side, no polling | done |
| usage_update | ContextDisplay ring with real used/size + cost in tooltip (replaces chars/4 estimate) | done |
| available_commands_update | SlashCommands merged with local /new /dark /light; description + `<hint>` shown; select inserts `/name `, send passes through as prompt | done |
| current_mode_update / config_option_update | Mode + config Selects in composer bar; change round-trips via `session/set_mode` / `session/set_config_option` REST endpoints | done |
| notice | Toast outside message flow (severity-styled, dismiss, auto-expire; snapshot notices don't re-toast) | done |
| compaction_update | Callout toast with lifecycle status | done (summary chunk state-only) |
| session_message(_chunk) | state only (`/acp/sessionMessage`) | partial |
| prompt_suggestions_update | state only (`/acp/promptSuggestions`) | partial |
| unknown/future | state + server log, never a card | done |

Early events: thought/tool/plan arriving before any
agent_message_chunk initialize the assistant container (fake agent
emits them first; Playwright asserts rendering + zero
`acp.session_update` text + zero spec-sheet data cards). Legacy
history parts named `acp.*` are filtered on hydration and in the
message renderer. Scrollbars are thin/themed (`scrollbar-width:
thin` + webkit thumb) across viewport, sidebar, code and palette.

Gaps: slash insert does not pre-fill/select the hint placeholder
(composer API has no selection control) — hint shows in palette;
tool timeline groups split around interleaved text chunks (header
hidden for single steps); subagent child transcripts and prompt
suggestions are not yet rendered.

### Persistence + visibility (LI live test, 2026-12-24)

Reload/switch now restores the full rendered conversation — by
design, not text-only:

- **Message parts**: bridge accumulates ordered assistant-ui-shaped
  parts (reasoning / tool-call with title/kind/args/result / text /
  approval data) per assistant message and persists them in
  `messages.parts_json` (migration 0003, sqlite+postgres;
  `content_json {text}` kept for search/feedback/back-compat).
  History hydration renders parts directly; pre-parts rows fall back
  to text. Reasoning is persisted (retention proposal in ADR map is
  superseded by LI's expectation).
- **Folded session state**: every `session/update` fold persists to
  `acp_sessions.state_json`; `session_info_update` also updates
  `conversations.title/updated_at`. On spawn the handle seeds from
  the durable row; the app merges the REST seed under live AG-UI
  state, so plan/subagents/usage/commands/mode/config/notices are
  visible after reload before any new run.
- **Visibility**: ThreadList rows show title + updated timestamp;
  a session status strip above the composer shows title, mode,
  model, context % used/size (+cost) and plan progress;
  ContextDisplay shows ring + `% · used/size` label with a click
  breakdown; the persisted last notice reappears as a dismissible
  callout.
- **CUSTOM audit**: the bridge emits `raxor.approval.auto_granted`,
  `raxor.approval.requested`, `raxor.approval.decided` (muted shield
  notes), `raxor.elicitation.requested`/`raxor.elicitation.answered`,
  `raxor.artifact` (artifact card), and producer-sent typed data
  parts validated against the static allowlist in
  `crates/raxor-server/src/dataparts.rs` — `raxor.sources` (B8
  citations: Sources list + inline `[n]` chips; producers are
  agents via `raxor_data_part` session/update or tools via `_meta`,
  RAXOR never fabricates citations) and `raxor.generative`
  (C3 static allowlist: table/spec-sheet/bar-chart v1,
  server-validated, size-capped; no arbitrary component/HTML). All persist as data parts.
  Unknown/malformed `raxor.*` data parts degrade to state-only and
  never render. (`raxor.suggestions` is handled in the headless
  store but never emitted.)

### Agents 57–65 + DAG/Petri extension (LI, 2026-12-24)

Studied live pages 2026-12-24 (all fetched; numbering is LI's —
pages show no catalog numbers, only demo `fig.` labels; design
evidence is semantic structure + `data-slot` + shared surface
tokens, class lists are partial). Verdict: **yes, all nine are
usable** — each maps to a real RAXOR/ACP feature:

| # | Element | RAXOR binding | Status |
|---|---|---|---|
| 57 | Agent plan | ACP `plan` → checklist, progress bar, collapse when done, active-step description | done (`elements.tsx` PlanList) |
| 58 | Subagent list | `subagent_update` patch-merged cards, status/model, done tally | done |
| 59 | Task card | Subagent card expands to child transcript (`session_message` folded into `subagents[id].transcript`, bounded 50) | done (display; nested approval answering inside transcript not supported — approvals surface in main thread) |
| 60 | Agent status | Pill: pulsing dot + tool/thinking label + mono elapsed while running | done (waiting/done/failed states exist in CSS/design; bound pill shows working only) |
| 61 | Approval card | `session/request_permission` → icon tile, capability/target details, raw input, Allow Once/Always/Deny, keyboard A/Esc, destructive variant for shell/fs.write, receipt | done (`agents.tsx` ApprovalCard) |
| 62 | Option list | ACP `elicitation/create` single enum property → selectable rows, receipt | done |
| 63 | Question flow | Multi-property elicitation schema → one step at a time, counter/progress, Back preserves answers, focus moves to first option | done |
| 64 | Recommendation card | `prompt_suggestions_update` → title/description/confidence bars, Accept sends prompt, Alternatives dismisses | done |
| 65 | Artifact card | Completed tool diff → captured into artifact lake (`raxor.artifact` data part), inline card with words/size, Preview/Download | done |

Elicitation is a durable gate exactly like approvals: ACP schema
1.26.1 `elicitation/create` (form mode; client advertises
`elicitation: {form: {}}`), row in `elicitations` (migration 0005)
persists before the AG-UI interrupt, `POST
/api/v1/elicitations/{id}/answer` is authoritative, resume payload
validated against it, agent answered `{action, content?}` and the
same prompt continues — no rerun. Non-enum schemas fall back to a
typed form (string/number/boolean); URL mode shows the link +
confirm. Agent-side gap: real agents must actually send
`elicitation/create` (Copilot live-unverified); fake agent drives
it in CI (`question` / `question flow` prompts).

**DAG / Petri extension: yes.** Precedent in catalog: Flow graph
(caller-owned column/row layout, curved SVG edges, done/active/
pending states) + Diagram (zoom chrome around caller graphic).
RAXOR ships `apps/raxor-ui/src/workflow.tsx`: sidebar Workflow
panel + expand dialog, Petri mode (places = circles with token
dots, transitions = rects, semantic solid / deterministic dashed,
arcs with arrowheads) and DAG mode (transitions as nodes, edges via
shared places), layered longest-path layout, pan (drag), zoom
buttons + fit, legend, click node → detail (join policy, attempts,
token state), dark/light via `--rx-*` vars, 4s poll while open so
the marking moves live. Data is existing API: latest run →
`GET /workflows/{id}/snapshot` (revision `graph_json` =
raxor-workflow `WorkflowNet`, tokens = marking). Each run projects
onto the canonical net (input→prompt→running→approval→
waiting_approval, running→complete→done; failed/cancelled places).
Extension architecture for custom elements generally: (1) server
emits typed CUSTOM/data parts (`raxor.*`) or folded state under
`/acp`; (2) app registers a renderer in the message data-part
switch / state components (`agents.tsx`, `workflow.tsx` are the
pattern); (3) `@raxor.ai/react` stays headless — custom elements
live in the app until a second consumer exists. Limits: layout is
layered, not force-directed (no overlap avoidance beyond layers);
diagram is read-only (no firing transitions from UI — execution
stays with agent/worker); richer nets need workflow definitions
beyond the run projection (API accepts them via revisions, no
authoring UI yet).
Note: `session_message` fold accepts the real schema shape
(`{messageId, senderSessionId, content:[blocks]}`) and
`prompt_suggestions_update` normalization accepts the unstable
real shape (`suggestions:[{prompt:[ContentBlock]}]`) in addition to
the richer private dialect the fake agent emits (title/confidence).
Elicitation answers require the `approve` scope, like decisions.
