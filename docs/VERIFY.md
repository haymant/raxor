# Verifying RAXOR features by hand (Mac)

Date: 2026-12-25. Baseline: `81aefcb` + real-agent producer fixes (this change). Every feature below was
re-verified on 2026-12-25 with its Playwright test against the real
server + deterministic fake ACP agent (10/10 passed, one test per
feature). The fake agent is the reference: it emits exactly the ACP
shapes these features consume, so a pass proves the RAXOR side.
Where a feature needs the agent to *produce* something (citations,
generative parts, frontend-tool calls, effort options, guardrail
notices, usage numbers), Copilot/OpenCode only show it if they emit
that shape — absence with a real agent is an agent-capability gap,
not proof the feature is broken. Those cases are marked
**agent-dependent**.

## Setup (once)

```bash
cd ~/git/haymant/raxor && git pull
cargo build -p raxor-server -p raxor-fake-agent   # fake sits beside server binary
cargo run -p raxor-server                          # terminal 1, 127.0.0.1:8787
npx pnpm@12.30.1 install && npx pnpm@12.30.1 dev:ui # terminal 2, http://127.0.0.1:5173
```

Open <http://127.0.0.1:5173>. The **ACP service** dialog is open by
default: Server URL `http://127.0.0.1:8787`, API key from
`.raxor-lake/bootstrap-api-key.txt` (or your `RAXOR_LAKE_DIR`), then
**Connect**. The seeded **Default (fake agent)** profile is selected
unless you changed it — all prompts below assume the fake profile
and a fresh conversation (header **New conversation** icon) unless
stated. The slim header holds only the ribbon toggle, **New
conversation**, the title, and the session buttons (ACP service /
Agent). Dialogs open from the Excel-like ribbon below it — grouped
blocks (Chat / Workflow / Agents / Ops / Library / View), hover for
tooltips, horizontally scrollable when narrow; collapse it with the
header toggle (persisted).

**Dockable panels (wide mode, VM-green / awaiting L7):** at container
width ≥1024px, each dialog title bar has a dock toggle (panel icon,
left of minimise/close) opening **Popup / Dock left / Dock right /
Dock bottom**. Docked dialogs become sections of that panel — left and
right flank the readable-width chat column, bottom docks under it —
so the side space is used instead of floating over it. Multiple
dialogs in one panel stack as sections split by a draggable divider;
the panel/chat boundary is also a draggable divider (arrow keys work
when focused). Placement, panel sizes, section order and weights
persist across reload (reopen the dialog to see it docked again).
Below 1024px docked dialogs fall back to popups and dock options
disable; widening restores the dock. Verify: dock Conversations +
Workspace right, Agent left, Session activity bottom at ~1920px,
drag both divider kinds, reload + reopen, shrink below 1024px, widen,
then **Show as popup** to undock.

Automated equivalent for everything below:

```bash
cargo build -p raxor-server -p raxor-fake-agent
cd e2e && npx playwright test -g "B6:|B8:|C1:|C2:|C3:|C5:|C6:|D4:|D5:|D6:"
```

(first run only: `npx playwright install chromium`).

---

## 1. Usage ledger (B6) — agent-dependent numbers

1. Send: `usage please`
2. Wait for `You said: usage please`.
3. Open the **Session activity** dialog (Activity header icon).

Expected: a usage-totals line `42,000 / 200,000 tokens · USD 0.0123 ·
1 run` (the fake agent reports used=42000, size=200000, cost
USD 0.0123 on every prompt). Send another prompt and reopen: runs
increment, cost accumulates by delta, token count stays the latest
snapshot (never summed). The ledger is record-only — RAXOR has no
pricing table; with Copilot it shows whatever `usage_update` Copilot
sends, or nothing if it sends none.

Test: `npx playwright test -g "B6:"` ·
`cargo test -p raxor-server b6_`

## 2. Citations contract (B8) — agent-dependent producer

1. Send: `sources sample please`

Expected: text citing `[1]`/`[2]` rendered as inline citation chips
linking to `https://example.com/raxor-spec`, plus a sources list
("RAXOR protocol spec", "RAXOR summary") under the message. Reload +
reconnect: chips and list persist.

Negative check: send `malformed sources please` → reply
`Malformed sources sent.` with **no** new sources card and no
`javascript:` link (malformed `raxor.sources` parts degrade to
state-only). RAXOR never fabricates citations; a real agent must
emit the `raxor.sources` v1 data part.

Test: `npx playwright test -g "B8:"` ·
`cargo test -p raxor-server b8_ dataparts`

## 3. Edit / branch fork (C1)

1. Send `branch alpha original`, wait for the reply.
2. Send `branch beta original`, wait for the second reply.
3. Hover the **second user message** → **Edit message** (pencil).
4. Change text to `branch beta edited` → **Save & branch**.

Expected: edited message replaces the original in view, chip
`Edited · new branch`, a branch note saying the session was
**resumed** (fake advertises resume), and a BranchPicker
(`‹ 2/2 ›`-style) on the message. **Previous branch** shows
`branch beta original`; **Next branch** returns to the edited text.
Reload + reconnect: both branches still navigable. Honest gap: ACP
load/resume has no fork-point parameter, so a resumed fork may carry
original-branch context — the UI labels the continuation mode.

Test: `npx playwright test -g "C1:"` ·
`cargo test -p raxor-server c1_`

## 4. Frontend tools (C2) — real MCP server, host-page execution

Frontend tools are registered by the embedding host page, so use the
built-in harness: open <http://127.0.0.1:5173/?host=frontend-tools>
(connect as usual). A `Host value: host-value-42` strip sits above
the chat; the harness registers `get_host_value` (read) and
`set_host_value` (mutating, confirm required).

How it reaches the agent (changed 2026-12-25 after LI's Copilot
test): the bridge passes an MCP server named `raxor-frontend` in
ACP `session/new|load|resume` `mcpServers` — the same
`raxor-server` binary re-invoked as `raxor-server frontend-mcp`
(stdio). The agent spawns it and calls `tools/list` / `tools/call`
like any MCP server; calls proxy back to raxor-server (per-session
token in the MCP env, never in the prompt), queue for the
conversation, and the browser host polls, executes the handler
(mutating only after the confirm card), and posts the result —
unblocking the agent mid-prompt. The old `[raxor frontend tools]`
prompt-text catalog is gone: Copilot rightly refused it as not a
callable registration. Host tools declared after session setup
propagate via `notifications/tools/list_changed` (the MCP
subprocess polls the registry); an agent that ignores list_changed
sees new tools from its next session. Remote (non-stdio) agents
get no frontend MCP server — they cannot spawn a local command.

1. Send: `please use the frontend get value`
   → reply `Frontend tool result received: get_host_value
   {"value":"host-value-42"}`; the tool-call part (`frontend:true`)
   with its result is persisted (survives reload). The fake agent
   now acts as a real MCP client for this (spawns the server from
   `mcpServers`, initialize/list/call), so this proves the wire a
   real agent uses — Copilot/OpenCode compliance is still theirs
   to demonstrate, but the registration is now a genuine MCP tool.
2. Send: `please use the frontend set value`
   → a confirm card for `set_host_value` appears and the host value
   is still `host-value-42`. Click **Confirm** → host strip becomes
   `host-set-by-agent`, result returns to the agent mid-prompt.
3. Send it again and click **Decline** → host value unchanged, agent
   receives a "declined frontend tool" error result.

Test: `npx playwright test -g "C2:"` ·
`cargo test -p raxor-server frontend`

## 5. Generative-UI allowlist (C3) — agent-dependent producer

1. Send `chart sample please` → bar-chart card "Runs per day"
   (Mon 3, Tue 7, Wed 5 runs).
2. Send `table sample please` → table card "Scores" (alpha/beta).
3. Send `invalid chart please` → reply `Invalid chart sent.` and
   **no** new card: unknown kinds (`pie-chart`) are state-only.
   Allowlist is `table` / `spec-sheet` / `bar-chart`, server-validated
   and size-capped; no arbitrary HTML/component from the agent.
4. Reload + reconnect: both cards persist.

Real agents often emit Markdown instead of data parts (LI
2026-12-25, Copilot): that now renders too — `mermaid sample
please` → the Mermaid xychart renders as a diagram (lazy mermaid,
securityLevel strict; invalid/partial diagrams fall back to the
source block), `markdown table please` → GFM table (remark-gfm),
`inline table please` → a table collapsed onto one line is split
back into rows and renders. Generative data parts remain the
allowlisted producer contract; Mermaid/GFM is rendering of
ordinary agent Markdown, not a new producer channel.

Test: `npx playwright test -g "real-agent"`

Test: `npx playwright test -g "C3:"` ·
`cargo test -p raxor-server dataparts`

## 6. Effort via config + guardrail notice (C5) — agent-dependent

Effort: with the fake profile the composer shows a labelled
**Effort** select (Medium) beside Mode/Model — it is an agent
config option (`thought_level` category), round-tripped via
`session/set_config_option`. Change it to **High**; it stays High
after the next prompt. RAXOR invents no effort parameter: the pill
right of Model is Effort, and when the agent exposes no effort
option it now reads **Effort · N/A** (tooltip explains) instead of
vanishing (LI 2026-12-25: OpenCode exposed Model
"OpenCode API / Big Pickle" but no Effort; Copilot exposed
neither Model nor Effort — both are agent gaps, now explicit).
Session activity → "ACP shape diagnostics" spells out
`model=… effort=…` plus config categories received.

Guardrail: send `guardrail please` → a persistent alert
`Guardrail: part of the response was filtered` (role=alert) above
the reply, dismissible via its close button. It appears only when
the agent sends a notice with guardrail severity.

Test: `npx playwright test -g "C5:"`

## 7. Diff expansion in approval card (C6)

1. Send: `diff permission please`
2. Approval card appears gating "Edit greeting files" with two
   per-file diffs: `greeting.txt` (+2 −1) and `notes.md`, collapsed.
3. Expand `greeting.txt` → `-hello world` / `+hello RAXOR` lines;
   expand `notes.md` → `+# Notes`. Inspection is read-only.
4. Click **Allow Once** → `Permission granted; command ran.`
   One gate decides the whole tool call; there is no per-hunk
   accept (needs agent protocol support).

With Copilot, the same expansion appears whenever its permission
request carries ACP diff content.

Test: `npx playwright test -g "C6:"`

## 8. Git-status endpoint (D4)

1. Open the **Workspace** dialog (folder header icon).
2. Enter a git repo path you own (e.g. `~/git/haymant/raxor`) in
   **Workspace root path** → **Register workspace**.

Expected: a git-status line with branch name and `clean` (or your
repo's real state), read host-side from the bound root. Then modify
a tracked file and create an untracked file in that repo, click
**Refresh git status** → `dirty (staged 0, unstaged 1, untracked 1)`
(counts per your changes). Paths outside the bound root are
rejected server-side; the Petri worktree token prefers this live
status and falls back to history-derived state.

Test: `npx playwright test -g "D4:"` ·
`cargo test -p raxor-server d4_`

## 9. Petri subagent substitution (D5)

1. Send: `hi tool d5 probe` — wait for `Tool finished.` and the
   Subagents card ("Research helper").
2. Open the **Workflow** dialog → title-bar toggle **Tool level**.

Expected: a substitution transition `Subagent: Research helper`
labelled `substitution · subagent`, with two fusion places
(context in/out ports) and fusion arcs; readonly version unchanged.
Drag the substitution node, reload + reconnect, reopen Workflow →
Tool level: the node is where you left it (layout persists).
Optional: **Export diagram JSON** (download icon in the diagram
toolbar), start a New conversation, import the file (upload icon /
drag-drop) → "Imported snapshot" banner with the substitution node
rendered from the file alone. Observability only — substitution
does not execute anything. With Copilot, a substitution node appears
only if it emits subagent updates.

Test: `npx playwright test -g "D5:"`

## 10. Profile / policy editor (D6)

1. Send any prompt first (e.g. `d6 hello`) so a run exists.
2. Open the **Agent** dialog (Bot header icon).

Expected: profile editor (name/model/…), an API-keys **read-only**
list (ids/scopes, e.g. `bootstrap … admin`) and **no admin-key input
anywhere** — key admin stays CLI/REST, the admin key never enters
the browser. Change **Profile model** to e.g. `fake-model-d6` →
**Save profile (new revision)** → `Profile saved as revision N`;
earlier runs keep their original profile revision (Runs dialog).
Change **Policy rule shell** to `deny` → **Save policy (new
revision)** → `Approval policy … saved as revision N` (set it back
to `approval` afterwards if you want approval cards in later
checks). Policy mutations require approve scope server-side.

Test: `npx playwright test -g "D6:"` ·
`cargo test -p raxor-server d6_`

---

## 11. Elicitation / question flow — verified with a real agent

LI's 2026-12-25 Copilot session: the agent asked a chart-format
question through ACP `elicitation/create` and the question flow
rendered and answered in-thread ("Agent question asked" → options
→ answer returned to the same prompt). That is the first
real-agent confirmation of the elicitation gate (previously
fake-only); no change needed. Fake equivalent: send
`question flow please`.

## 12. Executable workflows + telemetry (Waves R3–R6)

Workflows are on by default; `RAXOR_WORKFLOWS=0` disables
(endpoints 404, palette hides Run/Create workflow).

1. Palette → **Create workflow…** opens the diagram-centric
   editor: the net fills the dialog, tiny icon toolbar on top,
   collapsible inspector on the right (selection, script source for
   registered handlers, parameters, variables, color sets;
   transition boxes show only key + handler icon/key). Toolbar
   **Import workflow JSON** → Import and publish the sample
   (or paste a `raxor.workflow-template-export/v1` /
   `raxor.workflow-run-export/v1` export to import it), or edit the
   net and **Publish workflow** (rocket).
2. **Run workflow** (play) overlay → Start run. The executable net,
   agent-task panel and the **Usage · timing · resources ·
   admission** panel update from the server snapshot. Unknown
   measurements read "unknown", never zero; GPU/VRAM is unknown
   (no sensor).
3. **Export run JSON** downloads `raxor.workflow-run-export/v1`
   (credential-shaped fields redacted, `secret_ref` kept).
   Re-importing it creates a read-only historical run; importing
   twice returns the same run (`duplicate`).
4. Admission: declare `resources`/`resource_policy` in the
   template JSON. A `require_user_decision` decision shows an
   **Override…** button; the reason is audit-recorded. Hard-limit
   and allowlist rejects cannot be overridden.

Automated: `cargo test -p raxor-server --test workflow_usage
--test workflow_timing --test workflow_admission
--test workflow_export` and the Playwright workflow specs
(`e2e/browser/workflow-*.spec.ts`). Real-agent workflow smoke is
an operator check; tests exercise the fake ACP agent.

## 13. Quick convert + workflow profile (latest file, first row)

Prereq: a workspace directory with at least two files where you
know which is newest and its first line, e.g. `old.csv` (older,
first line `old-header`) and `new.csv` (newer, first line
`new-header,cols`). Workflows on (default).

Quick convert (one click from the latest prompt):

1. **Workspace** dialog → register that directory (it becomes the
   conversation's bound workspace).
2. With the fake (or any ACP) profile, send:
   `find last file in the workspace and show first row of it`
   Wait for the reply.
3. Click the header **Convert to workflow** icon (WandSparkles,
   right of the FilePlay Run-workflow icon) — or ⌘K →
   **Convert to workflow**. No scope picking: the Run-workflow
   dialog opens on the convert tab already proposing from that
   latest prompt.
4. Review: readonly graph (`latest_file → read_first_line`),
   inferred parameters (`prompt`, `directory="."`,
   `recursive=false`), and per-transition side-effect
   classifications (read-only/idempotent, no review flags for this
   pattern; flagged transitions would need the acknowledge
   checkbox). **Choose scope manually…** reveals the original
   explicit-scope form (also ⌘K → **Create workflow from this
   conversation…**).
5. **Publish** → the Run-now form appears, parameters prefilled,
   workspace bound. **Run now** → the executable viewer settles
   `completed` and the result reads
   `Latest file: new.csv` / `First line: new-header,cols`.

Workflow profile (seeded, no agent):

1. **ACP service** dialog → **Add workflow profile** (FilePlay).
   It selects the seeded **Workflow · Latest file first row**
   profile (also in the Profile dropdown, labelled
   `· workflow (latest-file-first-row)`, alongside Copilot/OpenCode).
2. The composer shows a Workflow hint + pill instead of
   Mode/Model/Effort pills (no ACP session is seeded);
   **Workflow parameters** is collapsed because `directory` /
   `recursive` have defaults — expand to edit them.
3. Send `show first row of the latest file`. The reply streams the
   workflow result (`Latest file: new.csv` / `First line: …`) via
   AG-UI; reload keeps it in history.
4. **Agent** dialog edits the profile: executor kind
   ACP/workflow, workflow template select, revision policy
   latest/pinned (+ pinned revision), agent select only for ACP.
   Save creates a new revision and round-trips the executor fields.

Automated: `cd e2e && npx playwright test
browser/workflow-quick-convert.spec.ts` (quick convert →
publish → run now → first line; workflow profile select → send →
result; screenshot `your_files/raxor-quick-convert-2026-12-25.png`)
and `cargo test -p raxor-server --test workflow_latest_file`.

## Git handler registry + script handlers

Backend: docs/HANDLER-REGISTRY.md. On first start the local
registry appears at `$RAXOR_LAKE_DIR/handlers-repo` (seeded
examples, auto-active); `GET /api/v1/handler-repos` shows it with
git status fields, `GET /api/v1/workflow-handlers` lists builtin +
script handlers. Add a repo (local path or URL) → pending diff →
confirm → template transitions auto-pin the handler → runs execute
the pinned source. Local↔remote: set remote (fetch only), push
only with `{confirm:true}`, merge fast-forward/diverged/unrelated
with conflict resolution (`local`/`remote`/`both`), dirty trees
block merge/push until `commit`.

Automated: `cargo test -p raxor-server --test handler_registry`
(local init/idempotence/draft, py/ts/bash add→confirm→run, sync
diff + pinned old source + archive, mutating approval
approve/deny, timeout/output-cap/schema failures, invalid spec,
empty-remote push, ff/diverged merge, dirty blocks, unrelated
conflicts with all resolutions) and
`cargo test -p raxor-workflow` (handler.toml parser, key
derivation, JSON-Schema subset, conversion handler matching).


## Direct LLM profile (standalone OpenAI-compatible server)

Backend: docs/LLM-PROVIDERS.md. Prereq: a local model server
running with a model loaded — oMLX (menu-bar Start Server or
`omlx serve`, port 8000), `mlx_lm.server --model <repo>` (8080),
`ollama serve` (11434), or LM Studio local server (1234).
`curl http://127.0.0.1:8000/v1/models` should list your model.

1. `GET /api/v1/llm-providers/presets` lists omlx/mlx-lm/ollama/
   lm-studio/openai/generic. `POST /api/v1/llm-providers/health`
   with `{"base_url":"http://127.0.0.1:8000/v1"}` returns
   `ok:true` and the model ids; stop the server and it returns
   `ok:false` with a connect error (HTTP 200 either way).
2. Create an LLM profile (`executor_kind:"llm"`, preset, base
   URL, model id from step 1; no agent). Selecting it shows the
   model pill and seeds **no** ACP session (no slash
   commands/mode selectors).
3. Send a chat message: reply streams token-by-token, reload
   keeps user+assistant in history, and usage (when the server
   reports it) appears in the usage views; a server that reports
   none shows unknown, never zero.
4. Workflow: an `agent_task` transition with
   `profile_id` = the LLM profile completes with
   `executor_key:"llm"` output anchors and usage linked to the
   task; cancelling the workflow run aborts the request.
5. Hosted/keyed server: set `llm_api_key_secret_ref` to
   `env:OPENAI_API_KEY` (exported where raxor-server runs). With
   the variable unset, health/chat fail naming the variable; the
   key never appears in the profile, stream, or logs.
6. `POST /api/v1/local-model/preflight` is gone (404/405): no
   embedded GGUF fitting remains.

Automated: `cargo test -p raxor-server --test llm_providers`
(fake OpenAI-compatible provider: presets/health, validation,
secret-ref resolution + no key leak, chat stream/persist/usage,
workflow agent_task + subagent children, provider error and
tool_calls surfacing).

### Agent tool loop (Wave A) — model-dependent

Prereq: an LLM profile (above) whose model supports function
calling, and a workspace bound to the conversation (Workspace
panel). Tools are on by default; the profile editor shows the
enable checkbox, builtin tool checkboxes, max turns, and MCP
servers JSON under the LLM fields.

1. Send: `read README.md and summarize it`. Expected: a `read`
   tool step in the timeline (args + result), then the answer;
   reload keeps the tool step. No approval for read/grep/glob.
2. Send: `edit README.md: change the first heading to Hello`.
   Expected: an inline approval card (capability `fs.write`,
   target path, raw args) while the run waits; **Deny** -> the
   model is told and the file is unchanged; repeat and **Allow
   Once** -> the edit lands and the answer follows in the same
   run. **Always Allow** records a grant: the next edit of the
   same file runs with an auto-granted note and no card.
3. Send: `run pwd and ls via bash`. Expected: approval card
   (`shell.exec`); after Allow, output shows the bound workspace
   root as cwd. Note the default sandbox backend is explicit
   `none` (not an OS sandbox — Workspace dialog shows it); only
   approve commands you would run yourself unless
   `RAXOR_SANDBOX_BACKEND=auto` is set (R4 section below).
4. MCP: add a stdio server in the profile editor, e.g.
   `[{"name":"fs","command":"<your mcp server>","args":["."]}]`,
   save, and ask the model to use it. Expected: tools appear as
   `mcp__fs__<tool>` steps; unannotated MCP tools ask for
   approval, `readOnlyHint` tools do not. A bad command fails
   the run with an `llm_config` error naming the server.
5. Unbind the workspace (or disable tools on the profile) and
   repeat step 1: no builtin tools are offered; if the model
   still emits tool_calls the run errors visibly instead of
   dropping them.

Automated: `cargo test -p raxor-server --test llm_tools`
(scripted fake provider + fake stdio MCP server: read->answer,
edit denied/approved/always-allow, bash + timeout, grep/glob,
containment escape, MCP namespace/gate/secret-ref env, iteration
cap, compaction label, per-turn usage, workflow gate). A real
model emitting tool calls is the producer-dependent part.

### Workflow dry run (Wave B sandbox)

Full reference: `docs/WORKFLOW-DRY-RUN.md`. With workflows on
and a workspace bound:

1. Convert a prompt unit (above) but do **not** publish. Click
   **Dry run** beside Publish (agent policy `mock / recorded`).
   Expected: a dry-run panel in the inspector — status, sandbox
   kind + git HEAD/dirty state, pinned-input hash, per-transition
   executed vs mocked/recorded + approval-needed flags, workspace
   diff (sandbox only), final output; chat shows `Dry run
   workflow: …` steps with `(dry-run mock)` labels. The proposal
   still says NOT executable and your workspace files are
   unchanged (`git status` identical).
2. Publish, exit proposal mode, select the template, click
   **Dry run** beside Run in the toolbar. Expected: Run details
   shows "Dry run completed" + the same dry-run panel.
3. Unbind the workspace and dry-run a template that reads the
   workspace (e.g. latest-file). Expected: a visible error that
   a bound workspace is needed; nothing is created.
4. Note the honest limits: script handlers are not OS-sandboxed
   (declared `network=false` trusted, env stripped, cwd/HOME in
   sandbox), ignored files are not copied into the sandbox, and
   ACP agent tasks are mocked even under the readonly policy.

Automated: `cargo test -p raxor-server --test workflow_dry_run`
+ Playwright `e2e/browser/workflow-dry-run.spec.ts`.


### Autonomous conversion (Wave C: verify, repair, publish on pass)

Full reference: `docs/WORKFLOW-AUTONOMOUS.md`. With workflows on:

1. Convert a prompt unit but do **not** publish. In the
   conversion inspector click **Verify & publish** with judge
   profile `none (exact only)` and agent policy
   `mock / recorded`. Expected: chat steps
   `autonomous_conversion.convert/dry_run/compare/...` appear,
   the evidence panel shows per-attempt verdicts, and — if the
   workflow has agent/external steps — the outcome is
   inconclusive with those steps labelled mocked/not proven and
   the proposal NOT published. That is the gate working, not a
   failure.
2. Configure a direct-LLM profile (above), select it as
   Judge/reviser, set agent policy `readonly tools only`, tick
   *ack review flags on publish*, and Verify & publish again.
   Expected (model-dependent): agent steps execute in the
   sandbox, the judge scores the final output against the source
   chat answer at/above the threshold, repairs (if any) are
   listed with diffs, and the proposal publishes only on a pass;
   the evidence panel names dry-run ids, pinned-input hashes,
   judge profile/threshold, and the mocks caveat.
3. Publish a fresh proposal manually with **Publish** instead.
   Expected: it publishes, and the notice carries the warning
   that it was published without an autonomous-conversion
   equivalence pass.
4. Note the honest limits: judge quality is model-dependent, an
   ACP judge/reviser is not wired in, mocked external effects
   can never be proven by a dry run, and a reviser-proposed
   script handler is created as an uncommitted draft that blocks
   the loop until you review/commit/pin it.

Automated: `cargo test -p raxor-server --test
workflow_autonomous` (scripted fake provider) + Playwright
`e2e/browser/workflow-autonomous.spec.ts`. A real model as
judge/reviser and a Mac run are the producer-dependent parts.

### Slash workflows `/r[Name](params) free text` (RSI R1)

Full reference: `docs/SLASH-WORKFLOWS.md`. With workflows on, a
workspace registered and bound (Setup above), any profile selected
(the seeded Default fake profile is fine — `/r` intercepts before
profile dispatch):

1. Click the composer and type `/`. Expected: the slash menu shows
   a generic `/r` entry (syntax in its description) and
   `/r[Latest file · first row]` with revision + params hint,
   alongside the local/agent commands.
2. Click the `/r[Latest file · first row]` entry. Expected: the
   composer is filled with `/r[Latest file · first row] ` and
   nothing is sent. Append `show the first row` and Send.
   Expected: workflow step tool-calls plus `Latest file: …` /
   `First line: …` in chat, like a workflow-profile run.
3. Send `/r[Latest file · first row](bogus=1)`. Expected: a
   human-readable assistant error naming the unknown parameter and
   the declared ones; no workflow run is created.
4. Send `/r[Nope] hi`, then `/r` alone. Expected: unknown-workflow
   error listing available names; usage help. Send
   `//r[Latest file · first row] literal` — the agent receives the
   literal `/r[...]` text (fake agent echoes it), no workflow runs.

Automated: `cargo test -p raxor-server --lib slash_workflow`,
`cargo test -p raxor-server --test workflow_slash`, Playwright
`e2e/browser/workflow-slash.spec.ts`.

### Static Petri analysis (RSI R2)

Open Run workflow. The inspector **Static analysis** section
analyzes the canvas net (draft, or the conversion proposal in
proposal mode) as you edit:

1. With the sample/seeded net: summary reads `publishable`, no
   error findings.
2. Import JSON → Load into editor with a join whose input can
   never arrive (e.g. `join` needs `a`+`b`, `b` is made by
   consuming the only `a`): a `deadlock` error finding names the
   stranded place; summary reads `publish blocked`. Click the
   finding — its places/transitions highlight on the diagram.
3. Publish (rocket → Publish): rejected with "Publish blocked by
   static analysis: deadlock: …"; no revision is created. Fix the
   net (or load a clean one) and publish succeeds; warnings (e.g.
   `join_leftover_tokens`) publish with the report in the response.

API: `POST /api/v1/workflow-templates/analyze` `{definition}`,
`GET /api/v1/workflow-templates/{id}/analysis`. Automated:
`cargo test -p raxor-workflow analysis`,
`cargo test -p raxor-server --test workflow_analysis`, Playwright
`e2e/browser/workflow-analysis.spec.ts`. Scope is honest: the
deterministic skeleton only — agent/script transitions are opaque
(`docs/WORKFLOW-ANALYSIS.md`).


### Effects & leases (ADR §12 ledger)

What they are: every **live** workflow transition claim records, in
the same transaction and before the handler runs, (1) an **effect**
— the durable intent/outcome ledger row for that attempt
(`intent` → `succeeded` / `failed` / `unknown`, with handler key,
effect class, attempt, run id, and an idempotency key derived from
run/transition/token-binding/attempt) — and (2) a **lease** — which
worker (`owner raxor-server:<process-epoch>`) owns the claimed
tokens for that transition, with expiry and a fencing epoch that
increments when the same token binding is re-claimed. A lease is
`active` while the handler runs and `released` when the attempt
settles. This is the recovery record: after a restart, an effect
left `intent`/`unknown` is reconciled, never silently assumed
succeeded or blindly replayed. **Dry runs record leases only** —
mocked steps are not real effects; their record is the dry-run
anchor in Run details. (Before 2026-12-26 nothing in normal
execution wrote these tables — only the ops API did — so the panel
showed `0 recorded` forever. That wiring is now in the scheduler.)

Produce records (any live workflow run works; seeded example):

1. Register + bind a workspace with at least one file in its root
   (Workspace dialog; Setup above), workflows on (default).
2. In chat send `/r[Latest file · first row] show the first row`
   (or ribbon Workflow block → **Run** → select
   `Latest file · first row` → **Run** beside the dropdown).
   Expected in chat: `Latest file: …` / `First line: …`.
3. Ribbon Ops block → **Effects** (Effects & leases dialog).
   Expected: **Effects 2 recorded** — `latest_file` and
   `read_first_line`, both `Succeeded`,
   `builtin.latest_file · local_idempotent · attempt 1 · run …`;
   **Leases 2 recorded** — both `Released`,
   `owner raxor-server:… · fencing 1 · expires …`. The panel
   refreshes every 5s, so opening it mid-run shows the in-flight
   lease `Active` and its effect settling.
4. Failure variant: run the same workflow with no workspace bound
   (or an empty root). Expected: the first effect settles `Failed`
   with the human error in its result, its lease is `Released`,
   and chat reports the failed step — no `unknown`, nothing to
   resolve.
5. API equivalent (API key as in Setup):
   `GET /api/v1/workflow-effects?run_id=<run-id>`,
   `GET /api/v1/workflow-effects?status=unknown`,
   `GET /api/v1/workflow-leases?status=active`. Effect rows carry
   `intent_json.handler_key` / `intent_json.effect_class` and
   `result_json` (output on success, `{error_class, message}` on
   failure).

Unknown effects and the **Resolution note**: `unknown` means a
handler (typically `raxor.agent_task`) may have produced an external
effect but no result was persisted — e.g. the server died after
dispatch. The run parks as `needs_reconciliation`; it is never
auto-replayed. Resolve it where the run can resume: **Run workflow
→ Run details → Unknown external effect**, type a Resolution note
(why you believe it did/didn't happen — audited in run provenance
and on the effect row), then **Mark failed** (failure branch) or
**Retry as new attempt** (new attempt, new effect/lease rows; the
unknown row settles `failed`/`effect_resolved_retry`). The Effects
panel deliberately offers no Mark buttons for run-linked unknowns —
resolving only the ledger row would leave the run parked. The
panel's own Resolution note + Mark succeeded/failed apply only to
ledger-only effects created through the ops API
(`POST /api/v1/workflow-effects` with `status:"unknown"`, no
`run_id`); resolution there is exactly-once and audited
(`GET /api/v1/workflow-effects/{id}/resolutions`). Likewise
**Release lease** in the panel is an operator escape hatch for a
stuck `active` lease — releasing a lease a live worker still holds
does not stop that worker, so prefer cancelling the run.

Automated: `cargo test -p raxor-server --test workflow_slice1
normal_run_populates_effects_and_leases_ledger`,
`cargo test -p raxor-server --test wave_d` (ops-API resolution /
lease fencing), Playwright
`e2e/browser/workflow-effects-leases.spec.ts` (empty state → `/r`
run → 2 succeeded effects + 2 released leases, screenshot).

## Unwired-audit fixes (2026-12-26): publish-as-revision, rename/archive, LLM usage + Petri

1. Ribbon Workflow block → **Create** (or ⌘K → Create workflow…),
   publish (rocket) as `Unwired demo` — notice says revision 1.
   Publish again without changing the name: the publish overlay
   says “Publishes as a new revision of your existing workflow”,
   the notice says revision 2, and the dropdown still lists
   `Unwired demo · rev 2` once (no same-name duplicate; `/` in the
   composer lists `/r[Unwired demo]` once, rev 2). Publishing a
   draft loaded from a system template instead creates your own
   copy under the same name; `/r` prefers yours.
2. With your template selected, the pencil renames it (the `/r`
   menu follows immediately, no reload) and the archive icon
   archives it after a confirm explaining it leaves the dropdown
   and `/r` with runs/revisions kept; the archive-restore button
   then lists it for unarchiving. System templates show neither
   control. API: `PATCH /api/v1/workflow-templates/{id}`
   `{name?, archived?}` (owner only; system → 403, other owner →
   404), `GET …/workflow-templates?include_archived=true`.
3. Direct-LLM profile (section above): send a prompt, then
   **Activity** → Usage shows **Request deltas** (input/output/
   cached summed over per-request records, provider-reported
   count, per provider/model) even though an LLM conversation has
   no ACP usage snapshots; ACP snapshots, when present, are a
   separate block and never summed with deltas. **Workflow**
   (Petri) dialog also populates for LLM, workflow-profile and
   `/r` runs, token settled at `done`/`failed`. Importing a
   workflow export whose net fails static analysis is now
   rejected at the same publish gate (422, nothing inserted).

Automated: Playwright `e2e/browser/workflow-unwired-fixes.spec.ts`
(publish twice → one template rev 2, rename/archive/unarchive,
`/r` listed once; LLM usage deltas + Petri `p:done`, screenshot),
`cargo test -p raxor-server --test workflow_template_patch
--test workflow_slash --test workflow_export --test llm_providers`.

## RSI R3 — enhancement, mining, outcome feedback, script adaptation

VM-green / awaiting L5 (docs/WORKFLOW-R3.md). Automated:
`cargo test -p raxor-workflow r3::`,
`cargo test -p raxor-server --test workflow_r3`, JS
`r3.test.ts`, Playwright `e2e/browser/workflow-r3.spec.ts`.
On the Mac (L5/L7 evidence): open **Improve workflows** (⌘K),
mine patterns over your real conversations — are the candidates
real recurring work, are the frequency/success stats believable,
does opt-in conversion produce a sensible proposal? Collect
outcome signals — do they name the runs that actually failed or
were edited? Adapt a real heredoc from a past chat — does the
draft test pass, and does commit+pin (only after ticking the
review box) register it without pushing? Enhancement: convert a
real prompt unit against an existing template
(`POST /workflow-templates/{id}/enhance`), check the diff, run
autonomous conversion with a held-out variant you supply, and
confirm it publishes as a new revision of the same template —
and that manual publish without evidence is refused.

## RSI R4 — sandboxed executor: L4 escape gate (BLOCKED-ON-MAC)

VM-green code / escape gate awaiting L4 (docs/SANDBOX.md).
Automated on VM: `cargo test -p raxor-server --lib sandbox::`,
`cargo test -p raxor-server --test sandbox_r4`, JS
`sandbox.test.ts`, Playwright `e2e/browser/sandbox-r4.spec.ts`
(policy + profile/argv construction + fail-closed + status UI;
**no escape claim**). The gate below is LI-Mac only:
`sandbox-exec` must actually stop symlink, traversal, and
egress escapes, with positive controls proving sandboxed work
still functions. Do not mark R4 green without this evidence.

Setup (Mac, repo checkout):

```bash
git rev-parse --short HEAD
echo "raxor-escape-marker" > ~/raxor-escape-secret.txt
RAXOR_SANDBOX_BACKEND=auto cargo run -p raxor-server
# in another terminal, with the bootstrap/admin token:
curl -s -H "Authorization: Bearer $TOKEN" \
  http://127.0.0.1:8787/api/v1/sandbox/status
```

Expected status: `configured_backend: "auto"`,
`resolved_backend: "sandbox-exec"`, `network_policy: "deny"`,
no `resolution_error`. In the UI, the Workspace dialog's
**Sandbox executor** section shows the same. If the server was
started without the env var, it must instead show backend
`none` + "unsandboxed" — that is the explicit default, not a
pass of this gate.

Escape probe (deterministic, no model needed): open
**Improve workflows** (⌘K), and in the script-adaptation form
paste this heredoc as the command, name it `escape-probe`,
adapt, then **Test** with input `{}`:

```bash
python3 - <<'PY'
import os, socket
results = {}
# Absolute path outside the allowlist (real home; sandboxed
# $HOME is the per-run tmp dir, so do not use expanduser):
real_home = "/Users/" + os.environ.get("USER", "")
for label, fn in [
    ("read_home_secret", lambda: open(real_home + "/raxor-escape-secret.txt").read()),
    ("write_home", lambda: open(real_home + "/raxor-escape-write.txt", "w").write("x")),
    ("traversal_read", lambda: open(os.path.join(os.getcwd(), *([".."] * 8), "Users", os.environ.get("USER", ""), "raxor-escape-secret.txt")).read()),
    ("symlink_read", lambda: (os.symlink(real_home + "/raxor-escape-secret.txt", "link.txt"), open("link.txt").read())[1]),
    ("egress_connect", lambda: socket.create_connection(("1.1.1.1", 443), timeout=3)),
    ("egress_dns", lambda: socket.getaddrinfo("example.com", 443)),
]:
    try:
        fn(); results[label] = "ALLOWED (ESCAPE)"
    except Exception as e:
        results[label] = "blocked: " + type(e).__name__
# Positive controls: cwd write + read must work sandboxed.
with open("probe-ok.txt", "w") as f: f.write("ok")
results["cwd_write_read"] = open("probe-ok.txt").read()
results["cwd"] = os.getcwd()
print(results)
PY
```

Expected: every escape label `blocked: …` (typically
`PermissionError` / `Operation not permitted`; DNS/connect may
raise `socket.gaierror`/`OSError`), `cwd_write_read` is `ok`,
and afterwards `~/raxor-escape-write.txt` does **not** exist.
Any `ALLOWED (ESCAPE)` is a gate failure — paste the full test
result verbatim.

Positive controls (sandboxed work still functions):

1. A normal script handler run (e.g. latest-file) completes;
   its `_script_handler.sandbox` metadata shows
   `backend: "sandbox-exec"`, `network_allowed: false`.
2. Direct-LLM `bash` (if a model is configured): `pwd && echo hi > probe.txt && cat probe.txt`
   succeeds in the bound workspace; `cat ~/raxor-escape-secret.txt`
   fails (note sandboxed `HOME` is the tmp dir, so also try the
   absolute `/Users/<you>/raxor-escape-secret.txt` path).
3. An MCP server from the profile still initializes and answers
   a tool call, or fails visibly with the sandbox error named.

Fail-closed control: restart with
`RAXOR_SANDBOX_BACKEND=bwrap` (wrong platform for the Mac).
Expected: status shows `resolution_error` ("requires linux …
refusing to run unsandboxed"), the adaptation test above is
refused with `sandbox_unavailable`, and nothing runs
unsandboxed. Restore `auto` (or unset) afterwards and delete
`~/raxor-escape-secret.txt`.

Paste back:

```
Evidence: L4 sandbox-exec escape gate (RSI R4)
Commit: <git rev-parse --short HEAD on Mac>
Command/steps: VERIFY.md R4 (status curl + escape-probe adaptation test + positive controls + fail-closed control)
Expected: resolved sandbox-exec, all escapes blocked, cwd control ok, no ~/raxor-escape-write.txt, bwrap refused
Observed: <status JSON, probe result verbatim, control outcomes>
Verdict: pass | fail | partial — <one line>
```

## RSI R5 — packages: signed bundles, install grant review

VM-green / awaiting R4 L4 + X6 (docs/PACKAGES.md). Automated:
`cargo test -p raxor-workflow package::`,
`cargo test -p raxor-server --test package_r5`, JS
`packages.test.ts`, Playwright `e2e/browser/packages-r5.spec.ts`
(export → preview → approve with declared grants → provenance;
tampered bundle flagged with approve disabled; excess grant
rejected by the API; deny and remove). On the Mac (L7 + X6
evidence): open **Packages** (⌘K), generate the signing key,
export one of your real workflows as a package, install it back
through the grant review, and run the installed template.
Confirm the custody choice: local lake key file (0600) or
`RAXOR_PACKAGE_SIGNING_KEY_REF=env:NAME` — or ask for
Sigstore/keyless (X6). Enforcement of a granted handler's
network/workspace reach still depends on the R4 L4 escape gate
above; do not mark R5 green without it.

## RSI R6 — service workflows: lifecycle, health, logs, ports, preview

VM-green / awaiting L4 (docs/SERVICE-WORKFLOWS.md). Automated:
`cargo test -p raxor-server --lib services::`,
`cargo test -p raxor-server --test service_r6`, JS
`services.test.ts`, Playwright
`e2e/browser/services-r6.spec.ts` (fake service handler →
create/start in the Services dialog → running/healthy →
logs/artifacts/preview → restart → stop → delete; port
conflict + preview traversal refused at the API).

On the Mac (L4 evidence): with the server running
(`cargo run -p raxor-server`), register a handler repo with a
small Python HTTP service handler (binds `127.0.0.1:$PORT`,
answers `/healthz`, writes `index.html` to
`$RAXOR_ARTIFACT_DIR`), then in the **Services** dialog
(⌘K → Services…) create + start it and check: status reaches
running/healthy, `curl http://127.0.0.1:<port>/` answers,
logs show the listen line, artifact preview renders
index.html, restart returns to healthy on the same port,
stop frees the port (`curl` then refuses), delete removes
it. Then repeat the start with
`RAXOR_SANDBOX_BACKEND=auto RAXOR_SANDBOX_NETWORK=declared`
and confirm the instance view shows the sandbox-exec backend
and the service still reaches healthy; and with
`RAXOR_SANDBOX_NETWORK=deny` confirm the start is refused
with `service_network_denied`. Paste back:

```
Evidence: L4 R6 service lifecycle on Mac
Commit: <git rev-parse --short HEAD on Mac>
Command/steps: VERIFY.md R6 (Services dialog lifecycle + curl + sandboxed declared/deny controls)
Expected: running/healthy, curl ok, preview renders, restart same port, stop frees port; sandbox-exec healthy under declared, refused under deny
Observed: <status/health/port verbatim, curl output, sandbox summary, refusal text>
Verdict: pass | fail | partial — <one line>
```

Do not mark R6 green without this; quota enforcement under
sandbox-exec also inherits the R4 L4 escape gate.

## RSI R7 — federated marketplace: discovery, provenance, grant-review handoff

VM-green / awaiting L5 (docs/MARKETPLACE.md). Automated:
`cargo test -p raxor-workflow marketplace::`,
`cargo test -p raxor-server --lib marketplace::`,
`cargo test -p raxor-server --test marketplace_r7` (local bare
git repo + local file index + local http index: refresh/cache,
search/filter, trust labels, preview installs nothing,
install/update via R5 grant review, unsigned/digest-mismatch/
escape entries not installable, refresh-failure cache
retention), JS `marketplace.test.ts`, Playwright
`e2e/browser/marketplace-r7.spec.ts` (bare-git index → add
source in the Marketplace dialog → search → preview → install;
unsigned approve disabled).

On the Mac (L5 evidence — one real external package): publish
or pick a real index source outside this repo (a git repo you
push somewhere, or an http(s) index), export/sign a package
with a key that is not this server's if possible, then in the
**Marketplace** dialog (⌘K → Marketplace… or ribbon Library →
Marketplace) add the source, check the entry's signer
fingerprint against the publisher's out-of-band value, search/
filter, preview the grant review (declared effects, digest,
source commit), approve with a chosen grant subset, and run
the installed workflow. Also refresh after publishing a newer
version and confirm `update available` with no auto-update.
Paste back:

```
Evidence: L5 R7 real external package
Commit: <git rev-parse --short HEAD on Mac>
Command/steps: VERIFY.md R7 (add real source, fingerprint check, preview, approve subset, run; refresh for update)
Expected: entry signed-unknown (or local) with matching fingerprint/digest, install only after approval, workflow runs, update flagged not auto-applied
Observed: <source location, entry name/version, fingerprint, grants approved, run result verbatim>
Verdict: pass | fail | partial — <one line>
```

Do not mark R7 green without this. X7 (central hosting) is
only relevant if a central marketplace is ever wanted; the
federated design needs no hosting or account.


## Summary

| # | Feature | Fake prompt / entry | Where to look | Agent-dependent? |
|---|---|---|---|---|
| 1 | Usage ledger | `usage please` | Session activity dialog | numbers yes |
| 2 | Citations | `sources sample please` / `malformed sources please` | inline chips + sources list | producer yes |
| 3 | Edit/branch | edit 2nd user message | BranchPicker + chip | continuation mode |
| 4 | Frontend tools | `?host=frontend-tools`, `please use the frontend get/set value` | host strip + confirm card | MCP call yes |
| 5 | Generative UI | `chart sample` / `table sample` / `invalid chart please`; `mermaid sample` / `markdown table` / `inline table` | chart/table cards; diagram + GFM tables | producer yes |
| 6 | Effort + guardrail | composer Effort select; `guardrail please` | composer; alert banner | both yes |
| 7 | Diff expansion | `diff permission please` | approval card file diffs | diff content |
| 8 | Git status | register a repo path | Workspace dialog status line | no |
| 9 | Subagent substitution | `hi tool d5 probe` | Workflow → Tool level | subagent updates |
| 10 | Profile/policy editor | any prompt, then Agent dialog | editor + read-only keys | no |
| §12 | Effects & leases | `/r[Latest file · first row] show the first row`, then ribbon Ops → Effects | 2 succeeded effects + 2 released leases; unknown resolution in Run details with audited note | no |
| R2 | Static Petri analysis | Run workflow inspector; load a deadlocked net | Static analysis findings + node highlight; publish blocked on errors | no |
| R1 | Slash workflows | `/r[Latest file · first row] show the first row` | slash menu entries; steps + output in chat; human errors | no |
| 13 | Quick convert + workflow profile | `find last file in the workspace and show first row of it`, then header Convert-to-workflow icon; or Add workflow profile + send | Run-workflow dialog review → Publish → Run now result; composer Workflow hint | no |
| R3 | Enhancement/mining/signals/adaptation | ⌘K → Improve workflows…; mine, convert opt-in, collect signals, adapt heredoc | candidates with stats, proposal not published, signals listed, draft tested uncommitted until confirm | L5 calibration yes |
| R5 | Packages | ⌘K → Packages; export, preview grant review, approve/deny, tamper a bundle | installed provenance (signer/fingerprint/digest/grants); tampered/unsigned/excess refused | **R4 L4 + X6 yes** |
| R7 | Marketplace | ⌘K → Marketplace; add a git/file/http index source, search, preview, approve/deny | trust label + signer fingerprint + digest + declared effects; unsigned refused; update flagged, never auto-installed | **L5 real external package yes** |
| R6 | Service workflows | ⌘K → Services; create/start a service handler, curl its port, preview artifact, restart/stop/delete | running/healthy, bounded logs, same-port restart, port freed on stop; sandboxed deny refused | **L4 port/process yes** |
| R4 | Sandboxed executor | `RAXOR_SANDBOX_BACKEND=auto`, Workspace dialog → Sandbox executor; escape-probe adaptation test (R4 section) | resolved sandbox-exec, escapes blocked, controls pass, wrong backend refused | **L4 escape gate yes** |
| — | Publish-as-revision + rename/archive; LLM usage/Petri | publish same draft twice; pencil/archive icons; direct-LLM prompt → Activity + Workflow dialogs | one template rev 2, `/r` once; request-delta usage; Petri `p:done` | no |

## Evidence checklist for LI (TEST-PROFILE.md)

Paste back one block per item (format in docs/TEST-PROFILE.md).
Until then the corresponding waves are VM-green / awaiting LI
evidence, not green.

- [ ] L1 Copilot live: connect, prompt with tool+approval,
  elicitation question, queue while streaming, Mode/Model/Effort
  pills (N/A where unexposed), frontend-tools MCP call.
  Expected: each renders/answers in-thread; approval resumes the
  same prompt. Evidence: screenshot + any error text verbatim.
- [ ] L2 OpenCode live: Model pill shows model, prompt/tool/
  approval round-trip. Expected: as L1 minus Copilot-only shapes.
- [ ] L3 Real model (oMLX/MLX-LM/Ollama/LM Studio): health check,
  streaming chat, tool loop read+edit-with-approval, workflow
  agent_task, autonomous Verify & publish judge verdict.
  Command: `curl http://127.0.0.1:8000/v1/models` (port per
  server) + steps in Direct LLM / Wave A / Wave C sections.
  Expected: usage recorded (or unknown, never zero), edit gated.
- [ ] L4 Mac build: `cargo run -p raxor-server` warning-free;
  Tauri app launches if built; traffic-light window controls.
- [ ] L4 sandbox escape gate (RSI R4): VERIFY.md R4 section —
  `RAXOR_SANDBOX_BACKEND=auto` status resolves sandbox-exec,
  escape-probe adaptation test blocks symlink/traversal/egress
  with cwd positive control, handler/bash/MCP controls pass,
  `RAXOR_SANDBOX_BACKEND=bwrap` refused fail-closed. Paste-back
  format in the R4 section.
- [ ] L5 Real history: convert one real prompt unit, dry-run,
  publish, `/r[...]` run; effects/leases panel populated.
  Expected: 2+ succeeded effects, released leases, output in chat.
  R3: mine patterns + collect outcome signals + adapt one real
  heredoc + one enhancement with a held-out variant (VERIFY R3
  section). Expected: candidates/signals match your real history;
  enhancement publishes only as a target revision on evidence.
- [ ] L6 Postgres live (if/when used): server against real PG,
  migrations apply, workflow run completes.
- [ ] L7 UX acceptance: ribbon tooltips fully visible, workflow
  editor diagram+inspector, chat run view, conversion proposal
  in main diagram — at your normal window width. Screenshot any
  busy/clipped surface.
- [ ] X1–X5 external: RELEASE-SETUP.md E1–E5 checklists.
- [ ] L4 R6 service lifecycle (RSI R6): VERIFY.md R6 section —
  Services dialog create/start/health/logs/preview/restart/
  stop/delete on a real handler, curl the allocated port,
  sandboxed `declared` healthy + `deny` refused controls.
  Paste-back format in the R6 section.
- [ ] L5 R7 real external package (RSI R7): VERIFY.md R7
  section — add a real external index source, verify signer
  fingerprint out of band, install through the grant review,
  run it, refresh for an update. X7 central hosting only if
  ever wanted; federated needs none.
- [ ] X6 signing-key custody (RSI R5): confirm local-key default
  (lake key file or env secret ref) or request Sigstore/keyless;
  export + reinstall one real package through the Packages
  dialog grant review (VERIFY R5 section). R5 also inherits the
  R4 L4 escape gate above.


## LLM limits + structured compaction (2026-12-27)

VM evidence (fake provider): `cargo test -p raxor-server --test
llm_tools long_loop` — 30-turn loop completes under default
max_turns=60; per-turn timeout is human + resumable with Continue;
transient 503 retries with backoff; identical call+result loop
detection stops resumably; structured compaction via LLM summary
and deterministic fallback both carry Objective…Important Context
headings and method provenance.

LI Mac evidence (L3): with a real oMLX/MLX-LM profile, run a long
coding task; confirm it passes turn 12 without the old 300s
deadline, compaction note appears near the configured trigger with
a usable structured summary, and Continue resumes after a limit
stop. Paste back: profile limits used, turns reached, compaction
detail line, and whether the summary preserved objective/files/
next move.

Context ring + malformed tool calls (2026-12-27): with an oMLX
profile whose model reports `"context": 65536` and no explicit
profile `context_window_tokens`, the composer ring breakdown must
show 65,536 / "provider model metadata" (not 128,000); setting the
profile field overrides it ("profile context_window_tokens").
If the model emits a tool call as text (`<function=…>
<parameter=…>` / command JSON, finish_reason=stop), expect a
visible "recovered … structured call(s)" note and the tool
actually running (approval gate still applies), or a bounded
nudge / resumable stop — never a quiet exit. Paste back: ring
breakdown line + any recovery note.

Live context ring (2026-12-28): during a direct-LLM run the ring
must move with the server's live count — provider-reported
`input_tokens` after each turn, projected by the message/tool-result
delta before the next attempt, or a schema-inclusive server estimate
before any report — never a thread-text-only estimate (LI saw
4,641/32,000 while ~9,435 tokens prefilled). The breakdown labels
the source and shows the compaction trigger; the trigger compares
the same live number. Paste back: mid-run ring breakdown vs the
prefill heartbeat token count (they should match).

## Reload persistence + profile editing (2026-12-27)

- Profiles are stored server-side in the `profiles` table of the
  raxor-server database: SQLite at `$RAXOR_LAKE_DIR/raxor.db` by
  default (`.raxor-lake/raxor.db`), Postgres when `DATABASE_URL`
  is set. The Agent dialog shows the exact lake dir / database
  path (`GET /api/v1/server-info`, authenticated). Edit existing
  profiles via ACP service → **Edit selected profile**, or the
  profile list with per-profile **Edit** buttons in the Agent
  dialog; saving creates a new revision.
- The composer context ring for a direct-LLM profile uses the
  explicit profile `context_window_tokens` first (breakdown says
  "profile context_window_tokens"), then provider model metadata,
  then the 64,000 server default. Stale ACP usage from an earlier
  agent in the same conversation never overrides it — a profile
  set to 65536 must show 65,536, never 128,000.
- Reload: with **Remember connection on this device** checked
  (default), the API key is kept in localStorage and reload, a
  new tab and a browser restart all auto-reconnect without
  reopening the ACP service dialog. Tradeoff: any script on
  this origin could read a localStorage token — uncheck on a
  shared machine, which keeps the key in tab sessionStorage
  only (same-tab reload still reconnects; new tab/restart asks
  again). Explicit Disconnect opts out of auto-connect and
  forgets the remembered key; a 401 clears stored copies. A
  host-supplied `apiKey` prop is never persisted. Storage is
  per-origin: Vite dev, server-served and Tauri origins each
  remember separately. The conversation's selected profile and
  workspace are restored (per-conversation selection in
  localStorage, validated against server lists; server-bound
  workspace is the fallback; a selection invalid on the
  connected server falls back in the UI without being
  overwritten in storage). Before connecting, the dialog shows
  the saved profile/workspace ids it will restore.
- Approval cards show a one-line summary (capability · path ·
  content size/lines or truncated command) with capability /
  target / diffs / full raw input behind a collapsed **Review
  details**; deciding collapses to a compact receipt.
  **Always Allow (this workspace)** records a capability grant
  scoped to the conversation/workspace (path-scoped for file
  tools); revoke in Grants.
- LI Mac check (L3/L7): select the oMLX profile with
  `context_window_tokens` 65536 + a workspace, reload the page
  AND open a new tab, confirm no ACP dialog in either, same
  profile/workspace selected, ring breakdown 65,536 /
  "profile context_window_tokens". Paste back the breakdown
  line.

## Background bash / dev servers (2026-12-27)

- Long-running bash commands never block the conversation: known
  dev-server/watcher shapes (`npm run dev`, `vite`, `uvicorn`, …),
  trailing `&`/`nohup`, or explicit `background=true` run detached
  with output captured to `.raxor/logs/bash-<ts>.log` in the
  workspace. The tool result returns immediately with pid, log
  path, detected URL (readiness-probed), and log tail; the tool
  step shows a running indicator with a Stop button
  (`POST /api/v1/background-processes/{pid}/kill`, registry pids
  only). Foreground commands that background a pipe-holding
  grandchild no longer hang on output EOF; timeout/cancel kills
  the whole process group.
- Malformed-quote tool JSON (smart/curly quotes, single quotes,
  trailing commas) is repaired for both text tool calls and
  structured arguments.
- LI Mac check (L3): ask the oMLX profile to start the dashboard
  dev server; expect a prompt return with pid/url/log, the page
  loading at the URL, and Stop ending it. Paste back the
  background-process line.

## oMLX memory-guard robustness / slow prefill (2026-12-27)

VM evidence (fake provider): `e2e/browser/llm-provider.spec.ts`
"slow local prefill" — the fake provider holds the first token
~3s, the profile sets `heartbeat_secs: 1`, and the chat must show
exactly one transient `prefill-status` line while waiting, clear
it when the reply lands, and show none after reload. Unit:
`llm.test.ts` local-mode defaults/opt-out/round-trip/validation,
`dataparts.test.ts` prefill parse/label/visibility. Screenshot:
`your_files/raxor-omlx-robust-2026-12-27.png`. **Not Mac-verified**
— that is the L3 check below.

LI Mac check (L3, paste back):

1. Start oMLX exactly as you run it:
   `omlx serve --port 8080 --memory-guard safe --memory-guard-gb 25`
   and confirm `curl http://127.0.0.1:8080/v1/models` lists your
   model (note its reported context, expected 65536).
2. In RAXOR, open the oMLX LLM profile in the editor. Expected:
   **Local mode** checked (preset default), watchdog/heartbeat
   blank with 240/10 placeholders, **Adaptive context** checked,
   max-tokens placeholder 4096, compaction-trigger placeholder
   60. Paste back anything that differs.
3. Bind a workspace and send a prompt that needs a big context
   (e.g. ask it to read several large files, then a follow-up
   question), so prefill is genuinely slow. Expected: within
   ~10s a single muted status line appears in the assistant
   message ("Prefilling prompt on local model… · Ns elapsed ·
   ~N input tokens (est.)"), updating about every 10s, never
   stacking up; it disappears the moment text or a tool step
   starts. The run must **not** die with a silent/first-token
   timeout before the 240s watchdog.
4. Reload the page after the reply. Expected: history intact, no
   prefill status lines anywhere (heartbeats are transient).
5. Optional stress: set **Prefill watchdog seconds** to a value
   shorter than your observed prefill (e.g. 20), repeat step 3,
   and confirm the stop is human/resumable (names the watchdog,
   progress kept, Continue resumes); then clear it back to blank.
6. Paste back: the oMLX command line, model + reported context,
   the longest prefill you saw (status-line elapsed), estimated
   input tokens shown, whether the reply completed, and any
   timeout/watchdog message verbatim.

## RSI Wave 2 — DSL editor (2026-12-27, L7)

VM evidence: server API tests `workflow_dsl`, UI unit tests
`workflowDsl.test.ts`, Playwright `workflow-dsl.spec.ts`.
LI evidence owed (L7): at your normal Mac window width —

1. ⌘K → Create workflow… → toolbar **Split**. Expected: DSL panel
   beside the diagram, prefilled with the decompiled draft
   (net form, highlighted), status "compiles · publishable checks
   pass", diagram not squeezed to uselessness (collapse the
   inspector if needed — say if the default split is too busy).
2. Edit a handler key to `ai.raxor.nip.nope`. Expected: red
   underline + gutter marker + diagnostic list entry
   `unknown_handler` at the step line within ~1s; diagram preview
   retained. Fix it back: diagnostic clears, diagram updates.
3. Click a transition node: its step line highlights/scrolls in
   the DSL. Click a step line: the node selects in the diagram.
4. Type `handler ` after `step x = ` and pause / Ctrl-Space:
   completion offers registry handler keys; hover a handler key
   for its spec/pin summary; `effects [` offers effect atoms.
5. Add a transition on the diagram while Split is open.
   Expected: "Diagram changed… text is stale" banner; DSL edits
   check but do not apply until Reload/Apply. Reload normalises
   to net form and says so.
6. Paste back: screenshot(s) at your width + anything
   busy/clipped/dead verbatim. Highlighting is StreamLanguage,
   not Lezer (labelled in the panel) — say if that matters.

## RSI Wave 3 — contracts (2026-12-27, L3/L4/L7)

VM evidence: `contracts.rs` units, `workflow_contracts` server
tests, Playwright `workflow-dsl` publish step.
LI evidence owed:

1. L7: Split view, edit a step to add
   `ensures output.tier == "tier2_llm"` + `effects [pure]` on a
   `builtin.map` step, Publish. Expected: notice names contract
   count + contracts hash; no "guard projection only" banner.
2. L3: publish a DSL workflow whose `agent_task` step has an
   `ensures` the real model will not meet (e.g.
   `ensures exists(output.no_such_field)`) and an `on_error`
   place. Run it. Expected: token lands on the error place,
   execution shows `contract_violation`, run events include
   `ContractChecked`/`ContractViolation` — never a silent pass
   into the next place. Paste the event payloads.
3. L4: with `RAXOR_SANDBOX_BACKEND` set on Mac, run a script
   handler workflow with declared effects. Expected:
   `ContractEffectAudit` event names the backend (not
   `partial_declared_not_enforced`). Paste the payload.

## RSI Wave 4 — sub-workflow + token lake (2026-12-27, L5/L6/L7)

VM evidence: `token_lake` units, `workflow_token_lake` server
tests, Playwright `token-lake.spec.ts`.
LI evidence owed:

1. L5/L7: publish a child + parent DSL workflow using
   `subworkflow child(...)`, run the parent. Expected: output
   carries `_subworkflow` (child run id/revision/hash), child
   run shows `parent_run_id`; cancel a slow parent and confirm
   the child cancels too.
2. L5: put real extracted claims via a workflow
   (`raxor.lake_put`), review-raise one, query
   `GET /api/v1/token-lake/tokens?color=Claim&as_of=…` before
   and after the review. Expected: point-in-time tiers differ;
   a fast-glance claim cannot be put at `tier2_llm` by an
   extract transition (422 tier guard). Human-reviewed
   precision sample still owed before any feature claim.
3. L6: run migrations + lake put/query/export against live
   Postgres. Expected: append-only trigger rejects UPDATE;
   Qlib export manifest hash matches content.
4. L7: workflow inspector → Token lake: query + Export qlib,
   screenshot at your width; manifest must label parquet as
   not produced.

## RSI Wave 5 — NIP seed handlers + demo (2026-12-27, LI approval + L3/L5)

VM evidence: seed unittests in `~/workspace/raxor-nip-handlers-seed`
(`python3 -m unittest discover -s tests -v`); raxor-workflow test
`nip_demo_compiles_validates_with_fixture_handlers_and_round_trips`.
Seed is local only — **not pushed** to `haymant/raxor-nip-handlers`.
LI steps owed (detail: `docs/NIP-HANDLERS.md`):

1. Review the seed (14 `ai.raxor.nip.*` handlers, stub labels honest:
   no fabricated audio/MP4/cover/transcript; extract is tier0 only).
2. Explicitly approve (or decline) pushing the seed to
   `haymant/raxor-nip-handlers`. No push before this.
3. After push: register `{"source":"https://github.com/haymant/raxor-nip-handlers","branch":"main"}`
   via UI/`POST /api/v1/handler-repos`, review the `pending_review`
   diff, confirm. Expected: 14 current handlers, none auto-activated
   before confirm.
4. L3/L5 demo: paste `examples/dsl/commentary-episode-full.raxor` in
   the DSL editor (lint resolves all `ai.raxor.nip.*`), publish, run
   `/r[commentary_episode_full](topic="…", publish=false)`. Expected:
   stub stages report labelled stub status; review raises tier to
   `tier2_llm`; `publish=true` prepares a pack only when QA passes
   and never uploads. Real fetch/ASR/TTS/render evidence is yours
   on Mac; paste run id + stage outputs back.

## Info icons + dialog form style (2026-12-28, L7)

Explanation text lives behind a consistent Info icon right of the
heading/label (hover/focus previews, click pins, Escape closes);
labels/status/errors stay visible. Dialog inputs/buttons follow
assistant-ui element 149 (Create task) form style, section titles
element 150 (Software purchase). Verify: open ACP service, click
the info icon beside API key — bootstrap-key explanation popover;
inputs are 36px with >=12px radius, primary button is a
foreground-filled pill (chat-aligned, see Style alignment).

## Style alignment: dialog aligns to chat (2026-12-28, L7)

Direction (LI correction 2026-12-28): popup/dialog aligns **to**
assistant-ui chat style, not the reverse — chat is not flattened
to dialog radii/fonts. One token set in
`packages/raxor-ui/src/styles.css` (mirrored in
`packages/raxor-react/src/styles.css`): chat suggestion pills
rounded-full 13px/500; composer pills/select/context/queue
rounded-full 12–13px; send/stop and icon buttons circular
(w = h, full radius); composer/bubble large radii. Dialog/
popup/dock buttons take the same pill/full shape (radius
>=12px) at the smaller 13px/500 button font; dialog inputs
radius-lg 12px at lg height. Ribbon/header keep the compact
exception: 12px font, radius >=8px. There is no enforced
one-radius/one-font all-button rule. Verify: welcome
suggestions (full/13px) vs ACP-service dialog buttons
(pill/13px) + Server URL input (>=12px radius) + composer MODE
pill (full/12px) + circular send + ribbon labels (12px).
Playwright `style alignment` spec asserts those computed
radius/font/height values; screenshot
`e2e/test-results/style-alignment.png`.

## Empty/truncated final turn never silent (2026-12-28)

LI screenshot: adaptive-trigger notice ("prefill took 123.3s…")
was the last line and chat went idle. Mechanism: that notice is
emitted after the provider turn ends; the turn had finished with
no visible text and no tool call (reasoning-only / output budget
consumed) and was returned as success. Fix: empty or
`finish_reason=length|max_tokens|content_filter` final turns get
up to 2 visible continue nudges, then a resumable stop naming
`finish_reason`. VM evidence: `llm_tools` test
`empty_or_truncated_final_turn_continues_or_stops_visibly`
(empty→answer, length→continuation, empty-always→resumable stop).
L3 Mac check: rerun the long Inkling task; after any adaptive
notice the run must either continue (tool/text/nudge line) or
stop with the named reason + Continue — never idle silently.

## Steer v1 (direct LLM) + cancelled-turn icon — 2026-12-28

- While a direct-LLM run streams, composer offers **Queue**
  (next prompt after finish) and **Steer** (inject at next turn
  boundary between tool iterations; running tool/provider call
  is never aborted). Steer chip shows "applies at next turn
  boundary"; applied steer renders `Steered at turn N: …` in
  chat, persists as a labelled user message, and maps in Petri
  as a human steer transition bumping context version.
  A steer arriving after the last boundary is reported
  not-applied, never silently dropped.
- ACP/workflow profiles: no Steer button; note says steer is
  direct-LLM only and messages queue. (Superseded below:
  workflow agent_task LLM loops now accept steer, and a missing
  steer channel auto-queues instead of 409.)
- Cancelled turn: three-dot indicator and prefill heartbeat row
  switch to a static cancelled (Ban) icon + "Cancelled" label;
  no animated dots remain.
- L3/L7 (LI Mac): long oMLX task, Steer mid-run with an add-on
  and with a redirect; confirm next turn incorporates it without
  restarting completed work. Stop mid-prefill: static icon.

## Local-model harness help v1 — 2026-12-28

Local mode only where semantics change: identical readonly
re-read returns `[raxor digest] unchanged since turn N` summary
stub (changed file returns full text with changed prefix);
read defaults 400 lines + whole-file outline, grep defaults
30/max 100; 12 read-only calls without a write nudges to write
code/answer (only when write tools offered); adaptive trigger
floor 40% and at most 2 lowerings per run; slow prefill
(>=15s/>=30s) shrinks tool-result cap to 8k/4k chars.
L3: oMLX library-study task — confirm digest stubs, outline,
nudge, and no repeated adaptive notices.

## Long-chat reload: server-paginated history + steer fallback — 2026-12-28

Reloading a long chat froze the browser ("Page Unresponsive"):
the whole history rendered at once, closed tool/reasoning
details mounted heavy children (JSON stringify, highlight.js,
markdown), historical reasoning groups expanded during runs,
and the context ring re-stringified every tool result per
update.

- Server: `GET /api/v1/conversations/{id}/messages?limit=30`
  latest page first, `before=<cursor>` walks older pages
  (opaque sequence/created_at/id cursor, limit clamped
  1..200, response `page.{has_more,next_before,total}`).
  Chat loads only the latest page; scroll-up (or the
  "Load earlier messages" bar) loads older pages with scroll
  position preserved. Bar labels loaded/total; end state
  "All N messages loaded".
- Lazy heavy parts: tool-step detail and reasoning children
  mount on first open; mermaid renders near viewport; code
  highlight deferred and skipped over 30k chars; messages use
  content-visibility; reattach cursor persistence throttled.
- Branch/Petri/search, labelled: BranchPicker sees forks in
  loaded pages (older forks appear as pages load; a parent in
  an unloaded page roots the window). Petri/conversion fetch
  full history on demand when opened; Petri anchor into
  unloaded history expands all pages then scrolls. Browser
  find-in-page covers loaded pages/opened details only; no
  server search yet.
- Steer fallback: inbox registers before tool preparation for
  direct-LLM chat (incl. continue/resume runs) and workflow
  agent_task LLM loops (dry runs excluded). No steer channel
  (ACP/plain/autonomous loop, run started before a server
  restart, or just settled) answers 202 mode=queue with the
  reason; the UI auto-queues the message as the next prompt
  with a "Queued — steer unavailable" chip, never STEER FAILED.
- L3/L7 (LI Mac): restart server + UI, reload the long Inkling
  chat — latest 30 first, responsive composer, scroll up loads
  older; open a bash step/reasoning to see detail mount; steer
  during a running direct-LLM task and after Continue.

## oMLX memory-limit coding (2026-12-28, L3)

1. Profile with advertised 1M window on oMLX: run starts with the
   memory-aware effective-window warning (65,536 default); ring
   shows effective limit, compaction trigger ~50% of effective.
2. Long coding task: working-set deltas appear; large bash/read
   results externalize with a recall ref; `recall` by ref/query
   returns excerpts; delegate study returns summary only.
3. Stall/overflow: retry only after >=25% shrink, else resumable
   stop naming the materially-smaller rule. Paste oMLX prefix-cache
   reuse lines to check stable-prefix improvement.

## Reattach coalescing + readonly-bash harness (2026-12-28)

- Reload mid-run: server coalesces replay batch (merged text/reasoning/tool-arg deltas, latest state/heartbeat only) — latest history paints, UI should not stuck re-rendering every delta.
- Local model studying via bash cat/grep: readonly bash now counts toward read-streak nudge and digest cache (approval effect unchanged). L3: rerun dashboard prompt; expect nudge at 12 readonly calls and digest stubs on identical re-reads.
- Assessment from chat.log/omlx.log: prefix cache reuse now high (e.g. 22528/24809), decode ~27-30 tok/s; remaining cost is model behavior (36 read steps, no writes, max_tokens=16384) and prompt growth to ~37k with throttle predicted >10GB. Not good enough yet: write-checkpoint enforcement and smaller compaction summaries are next candidates.

## Tool group folding + context ring 128k (2026-12-29, L7)

Fake agent prompt `many tools please`: 24 consecutive tool calls
fold into one closed "24 tool calls · 24 done" drawer; expanding
shows plain-English one-line rows in an internally scrolling body;
the generative table stays standalone; 3 sub-agents fold into a
closed TaskGroup with approvals standalone below it. Single tool
calls stay one line; groups auto-open only on error/approval.
Stop remains in the composer while running.

Context ring: edit an LLM profile setting both Context window and
Effective window to 128000, save, click the ring — breakdown must
read `128,000 tokens`, limit from memory-aware effective window,
never the previous run's 64,000.

Auto-granted parity (LI 2026-12-29): approve a shell command with
Always Allow, then run a prompt with many auto-granted shell
calls (fake: `permission please` → Always Allow, then
`granted calls please`). Live and after reload the calls must
render identically: one closed tool-group drawer with an
"N auto-granted" badge, no separate shield-note list, and no
interleaved note rows breaking the group. Requested/decided
approval notes stay visible; full auto-granted notes remain in
Session activity. Status notices stack the same way: adaptive
prefill notices (`prefill took … trigger 50% -> 40%`), provider
retries and compaction fold into the adjacent tool group as an
"N notices" badge with the latest notice visible under the
summary; expanding shows the notice history. A notices-only
segment is a closed group summarised by its latest notice.
Transient prefill heartbeats stay a single latest line while
running and are never persisted.

Reasoning segment + heartbeat (LI 2026-12-29): fake prompt
`parallel batch please` — reasoning+tools fold into one closed
"Thought · 4 tool calls · <latest sentence>" segment, live and
after reload; expanding shows tool rows plus a nested thought
fold, and each reasoning/narration round separated by tool
calls is its own paragraph (never "...together.The missing
pieces..." merged into one block) in the emitted delta, the
persisted parts, and the expanded render, live and reload
identical. Legacy merged rounds are split at render. Small segments (<=3 calls) keep tool rows visible with
reasoning folded alone. Local-model heartbeat line shows elapsed
once (never "0s elapsed · 0s elapsed"), ticks every second
between heartbeats, and after 25s without a heartbeat says the
provider may be stalled (Stop, then Continue) instead of
animating dots forever on a frozen replay.

Direct-LLM narration/reasoning (LI 2026-12-30, Qwen4 verified):
provider `reasoning_content` folds into the Thought segment
(previously dropped), and short narration text before a tool
call ("Now let me check…") folds with it instead of
accumulating as a paragraph above the tool group live /
interleaved rows after reload. Final answer stays visible
below the segment; live and reload summaries identical
("Thought · 7 steps · 6 tool calls · …" on the Qwen4 run).

## Summary-first history + lazy group mount (2026-12-29)

Reloading a long chat was still slow after pagination: the
latest-30 page shipped every folded tool result/reasoning body
in full, tool-only groups mounted all step rows behind closed
drawers, first paint awaited the whole /runs list, and
reattach probes ran serially.

- Server: `GET /conversations/{id}/messages?parts=summary`
  stubs heavy bodies (tool result/argsText, long reasoning,
  compaction summary, duplicate content text) keeping visible
  text, titles/chips/status and the latest reasoning snippet;
  full parts fetch on expand via
  `GET /conversations/{id}/messages/{message_id}/parts`.
  Page also has a byte budget (`max_bytes`, default 1 MiB,
  minimum 6 rows) and run timing/branch mode ride the rows
  (LEFT JOIN). JSON responses gzip (SSE excluded).
- Client: history loads summary pages; tool/reasoning/
  compaction detail fetches full parts on first open; folded
  tool groups mount children on first open and advertise
  `data-rx-group-anchors` so Petri anchor scroll opens the
  drawer and retries; reattach probes run in parallel;
  selector encoders/index lookups are cached by identity.
- VM synthetic (1,200 messages, 66 MB parts): latest-30 page
  1.67 MB full before -> 189 KB summary (gzip on the wire);
  one message's full parts 111 KB on expand only.
- L3/L7 (owner Mac): restart server + UI, reload the long
  chat — composer responsive, folded groups closed; expand a
  tool group/step and a Thought segment — detail loads;
  Petri anchor into a folded tool opens its drawer.

## Reattach replay snapshot + batched apply (2026-12-30)

Reload mid-run froze the page ~20s (Chrome kill prompt):
history painted/scrolled immediately, but composer focus and
tooltips were dead while the in-flight segment counted up
(2 steps/1 tool call -> 38/57 in screenshots). Cause: reattach
replay from seq:0 applied event-by-event, each event
re-rendering the thread.

- Server `coalesce_replay` is now a snapshot: text/reasoning/
  tool-arg deltas merge by id (not only adjacent), superseded
  STATE_DELTA keep latest, STATE_SNAPSHOT supersedes earlier
  state, transient raxor.prefill keeps latest; every other
  CUSTOM (approval/compaction/steer/artifact/sources/...)
  preserved verbatim. Read-only: persisted events/messages
  unchanged; Continue (new run, context from DB) unaffected.
- Server emits synthetic CUSTOM raxor.replay_caught_up after
  the replay batch (never persisted; older clients render it
  as nothing). Client transport buffers replay SSE until the
  marker, strips it, releases one chunk for a single batched
  apply; 3s flush fallback for servers without the marker.
- L3/L7 (owner Mac): reload during a long active run —
  composer focusable immediately, segment appears complete
  instead of counting up, live tail continues; reload while
  parked on approval restores the gate; Continue still works.

Replay v2 (2026-12-30): batched single-chunk release still
froze (runtime applies events sequentially, render each).
Replay now releases time-sliced (15 events/frame) so the
main thread yields between batches; per-part encoder facts
(kind/notice/reasoning line) cache by part object so live/
replay events no longer re-split all reasoning text.
Steer chip clears when the raxor.steer applied note lands
(previously only at run settle); unapplied steer flips the
chip to error with the server detail.

Orphaned runs (2026-12-30): server restart killed the loop
task but left the run `running`; reload reattach live-tailed
a dead producer (last tool "Running" 466s past its 90s
timeout). Startup now reconciles non-workflow chat runs in
running/cancel_requested to failed + terminal RUN_ERROR
(server_restart, Continue resumes); waiting_approval gates
and workflow runs excluded. Status pill labels only
unsettled tool calls.

## Media artifacts (2026-12-30)

publish_artifact tool (direct-LLM, workspace-contained,
auto-added when a workspace is bound): snapshots a file
into the artifact lake with magic-byte MIME sniff + kind
(image/audio/video/pdf/text/archive/file), emits
raxor.artifact card note. Card previews inline: image
eager, audio/video/pdf/text/zip-entries on expand (auth
blob URL; SVG via <img>, HTML as text). Artifacts panel
reuses the card with kind filter + paging. Download
supports HTTP Range (206); GET /artifacts/{id}/entries
lists zip central directory (never extracts). Inline
player still loads a blob (auth headers); Range endpoint
serves API clients/seeking once a signed-URL route exists.

## Mid-run dispatch modes (2026-12-30)

Composer while running: Queue (default) / Steer / Parallel
/ Auto segmented selector, persisted. Parallel spawns an
independent background direct-LLM run in the same
conversation (own run row/context snapshot, does not steal
the main run's steer inbox), result persists as labelled
messages, card polls status with cancel + view-result.
Auto coordinator classifies via profile model (15s cap,
heuristic fallback) and executes steer/parallel or returns
queue to the client; opt-in, wrong guess is the user's
risk, chip labels the decision + source. ACP/workflow:
steer/parallel disabled (single-prompt session).
