# assistant-ui component audit for RAXOR

Date: 2026-12-24. Source: https://www.assistant-ui.com/components (every
section, one by one), verified against the installed packages
`@assistant-ui/react@0.15.45`, `@assistant-ui/react-ag-ui@0.1.18`,
`@assistant-ui/react-markdown@0.14.29` and RAXOR's AG-UI server.

## Verdict summary

- **Use now: 14** — the whole chat surface works over AG-UI today.
- **Use with adapter / server work: 15** — runtime hooks/slots exist,
  RAXOR needs a backing capability or adapter first.
- **Skip: 5** — hosted/commercial or unrelated to a self-hosted ACP bridge.

(34 catalogue entries audited; 29 of 34 are usable now or with adapter work.)

So yes: most of the catalogue is usable. The enabling fact is
`@assistant-ui/react-ag-ui`: `useAgUiRuntime({ agent })` wraps any
`@ag-ui/client` `HttpAgent` — including our `RaxorHttpAgent` — and parses
`TEXT_MESSAGE_*`, `TOOL_CALL_*`, `STATE_SNAPSHOT/DELTA`, reasoning, and
(experimentally) interrupts. No CopilotKit, no assistant-ui cloud, no
server change was needed for the chat surface.

## Dependency boundary (decision)

assistant-ui dependencies live **only in `apps/raxor-ui`** (the minimal
embedded app). Published `@raxor.ai/react` stays dependency-light headless
(Option C): it exports the transport/store/hooks/surfaces and now injects
`forwardedProps` defaults in `RaxorHttpAgent.runAgent`, so *any* AG-UI
runtime (assistant-ui, CopilotKit, ours) drives it correctly. Consumers who
want assistant-ui add it themselves; consumers who don't, don't pay for it.
Cost in the app: bundle grows to ~1.26 MB minified (~354 KB gzip) — fine
for a local/Tauri app, worth code-splitting before any hosted deployment.

## Chat Starter bundle

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| Thread (viewport, messages, composer, scroll-to-bottom, empty state) | **Use now** | `ThreadPrimitive.*` + `ComposerPrimitive.*`; wired in `apps/raxor-ui`. Stop button = `ComposerPrimitive.Cancel` (aborts stream; durable REST cancel remains in `@raxor.ai/react`). |
| Markdown text | **Use now** | `@assistant-ui/react-markdown` `MarkdownTextPrimitive`; replaces our hand-rolled `renderMarkdown` in the app (package keeps its own for headless consumers). |
| Reasoning | **Use now** | `Reasoning` part slot → collapsible `<details>`; runtime `showThinking`. Needs ACP agent to emit reasoning updates to be visible (fake agent doesn't). |
| Tool fallback | **Use now** | `tools.Fallback` renders name/status/args/result for any ACP tool call. |
| Tool group | **Use now** | `MessagePrimitive.GroupedParts` + `groupPartByType`: collapsible tool-group `<details>` inside chain-of-thought. Playwright toggles it. |
| Attachment (composer) | **Use now** (local) | `ComposerPrimitive.AddAttachment/Attachments` + `AttachmentPrimitive.Name/Remove` with `CompositeAttachmentAdapter(SimpleText, SimpleImage)`: text inlines as content, images as data URLs. Server artifact upload remains later work. Playwright attaches a file and sends. |
| File (message part) | Later | Part slot exists; needs server to emit file parts / artifact links in AG-UI events. |
| Image (message part) | Later | Same as File; artifacts could back it once events carry them. |
| Follow-up suggestions | **Use now** | `ThreadPrimitive.Suggestion` chips in empty state (static list; server-driven suggestions later via state). |
| Tooltip icon button | **Use now** (pattern) | Plain buttons with `aria-label`/`title`; no tooltip library needed. ActionBar Copy uses this pattern. |

## Chat features

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| File attachments | **Use now** (local) | As Attachment above. Durable artifact-backed upload + ACP content blocks are the remaining server work. |
| Voice dictation | **Use now** | `WebSpeechDictationAdapter` + `ComposerPrimitive.Dictate/StopDictation` mic buttons; browser speech recognition only, disabled where unsupported. |
| LaTeX math | Later | react-markdown supports remark-math plugins; add when an agent actually emits math. |
| Suggested prompts | **Use now** | Same as follow-up suggestions. |
| @-mentions | Later | `unstable_useMentionAdapter` + trigger popover exist; natural fit for workspace files once a file-list REST endpoint exists. |
| Slash commands | Later | `unstable_useSlashCommandAdapter`; fit for profile/workspace commands, needs a command registry decision. |
| Streamdown renderer | Skip | Alternative markdown renderer; react-markdown already covers streaming markdown. Revisit only if rendering bugs appear. |
| Chain of thought | **Use now** | `GroupedParts` group-thought collapsible wrapping reasoning + tool groups, with step count and typing indicator. |
| RTL | **Use now** (free) | Primitives are direction-agnostic; our CSS uses logical flow (flex/grid), `dir="rtl"` would mostly work. Untested. |

## Take actions

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| Interactables | Later | Agent-editable UI state; RAXOR shared state (`STATE_SNAPSHOT/DELTA`) is the substrate, but no interactable schema/registry yet. |
| Approval card | **Use now** | Not the stock card: custom card over `useAgUiInterrupts` + `useAgUiSubmitInterruptResponses`, because RAXOR semantics require the durable REST decision (`POST /api/v1/approvals/{id}/decision`) *before* the AG-UI resume, and resume must answer every open interrupt. Playwright-verified. |
| Elicitation form | Later | ACP elicitation / AG-UI `input_required` interrupts map naturally; server doesn't emit them yet. |
| Option list | Later | Same interrupt channel with a choices schema; needs server emission + `responseSchema` handling. |

## Data viz / generative UI

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| Chart | Later | Data-part slot exists; needs agents/server to emit chart data parts. No chart lib chosen. |
| Data table | Later | Same data-part channel; trivial renderer once data exists. |
| Generative UI | Later | `generativeUI` part slot with a component allowlist (good security model) + A2UI hooks in react-ag-ui; RAXOR v1 decision was static-only generative UI, revisit with allowlist. |

## Backend

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| Assistant Cloud | Skip | Hosted thread/history service; RAXOR server is the authority (conversations/messages in its DB). |
| Resumable streams | Later | RAXOR already has cursor replay as an AG-UI extension (`eventCursor` forwardedProp); wiring it into the assistant-ui runtime resume path is adapter work. |
| Langfuse tracing | Skip | External SaaS tracing; RAXOR has workflow events/provenance in its own store. Export later if wanted. |
| Thread list / history adapters | Later | Experimental `threadList`/`history` adapters exist; app currently lists conversations via REST and switches `conversationId`, but doesn't hydrate message history on switch. Server has messages table — hydration is the next adapter to write. |
| Feedback adapter | Later | `ActionBarPrimitive.FeedbackPositive/Negative` + adapter; needs a feedback endpoint/table. |

## Agent tools

| Component | Verdict | Why / RAXOR mapping |
|---|---|---|
| Agent Tool (frontend tools) | Later | assistant-ui toolkit can register client tools; AG-UI runtime forwards tool definitions. RAXOR bridge must execute/return frontend tool results — server work. (`@raxor.ai/react` already has its own frontend-tool loop.) |
| DevTools | Skip | assistant-ui runtime inspector; RAXOR workflow/approval panels + server logs cover this. Could add in dev builds later, not a product surface. |
| MCP server tools | Skip | RAXOR agents are ACP subprocesses that bring their own tools; browser-side MCP tool hosting duplicates that. Revisit only for browser-only tools. |

## What shipped in the minimal app

- Connection panel (server URL, API key, Connect/Disconnect, status,
  profile/agent select incl. on-demand Copilot profile creation),
  conversations list, header status + theme toggle.
- `?theme=dark|light` (toggle updates the URL; default
  `prefers-color-scheme`), `--rx-*` variables, `[data-theme]` support in
  `@raxor.ai/react` styles.css too.
- Embedded chat: Thread/Viewport/Messages/Composer/Suggestions,
  markdown, reasoning, tool fallback, ActionBar copy, approval card
  (REST-decision-first), stop button.
- Playwright: login/connect, streamed text + tool call, approval
  Allow Once, connection panel + Copilot option, theme param.

## Not used, concrete blockers

- **Message edit / BranchPicker branches**: BranchPicker is rendered
  (hidden until multiple branches exist) and Regenerate works, but editing
  a user message would fork history locally while the server conversation
  is authoritative — edited resend needs server-side branch semantics first.
- **Feedback buttons**: no feedback endpoint/table on the server yet.
- **File/Image message parts**: server AG-UI events don't carry file/image
  parts yet (artifacts are REST-only); slots will render once emitted.
- **Elicitation / Option list**: server emits only approval interrupts
  (`reason: "approval"`); no `input_required` emission or response schema.
- **Interactables / Chart / Data table / Generative UI**: no data-part or
  generative-UI emission from the bridge yet; allowlist slot is ready.
- **@-mentions / Slash commands**: no workspace file-list endpoint or
  command registry to complete against.
- **LaTeX**: no agent emits math yet; adding remark-math is one plugin
  when one does.
- **Thread history hydration**: messages table exists, but no
  history-adapter wiring; switching conversations starts an empty view
  (server session continues). Next adapter to write.
- **Frontend (Agent) tools**: bridge doesn't execute/return browser tool
  results yet.

> Update 2026-12-24 (elements pass): see docs/ASSISTANT-UI-ELEMENTS.md for
> the 151-element catalogue study; verdicts there supersede counts here
> where they overlap.
