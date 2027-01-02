# `/r` slash workflows (RSI R1)

Run a published workflow template directly from the chat composer,
from any profile (ACP agent, direct LLM, or workflow profile):

```
/r[workflow name](named=params) free text prompt
```

The server intercepts the prompt in the AG-UI bridge before
profile dispatch, launches the workflow's latest published
revision through the same launch path as workflow profiles
(`create_run_inner`: validation, admission preflight, idempotency),
and streams the run into chat exactly like a workflow-profile run:
step tool-calls plus the prominent final output, persisted as
user/assistant messages. No ACP session is created for the run.

Implementation: `crates/raxor-server/src/slash_workflow.rs` (pure
parser + parameter coercion, unit-tested), interception and
resolution in `crates/raxor-server/src/bridge.rs`
(`run_slash_workflow_ag_ui`, shared streaming leg
`stream_workflow_run_ag_ui`), composer menu in
`packages/raxor-ui/src/RaxorChat.tsx` with pure helpers in
`packages/raxor-ui/src/slashWorkflow.ts`. The server parser is the
source of truth; the UI only inserts template text.

## Syntax

Canonical form (bracketed name, so names with spaces work):

```
/r[Latest file · first row](directory=data, recursive=true) show the first row
```

Accepted conveniences:

| Form | Meaning |
|---|---|
| `/r[Name] free text` | no parameters |
| `/r[Name]() free text` | empty parameter list |
| `/r name(param=value) free text` | unbracketed single-token name |
| `/r name free text` | unbracketed, no parameters |
| `//r[Name] ...` | escape: literal `/r[Name] ...` sent to the agent, not a workflow |
| `/r` (no name) | usage help error in chat |

Rules:

- The name must match a workflow template name (owner-owned or
  system templates; archived templates are excluded;
  hyphen/underscore aliases resolve, e.g. `nip-video-maker` →
  `nip_video_maker`). Your own template shadows a system
  template of the same name. Same-tier duplicates (legacy
  republishes) resolve to the template with the **latest
  published revision** instead of failing ambiguous; DSL
  publish (`POST /workflows/dsl/publish` without `template_id`)
  now adds a revision to the same-name owner template rather
  than creating a duplicate, so duplicates only shrink.
  Rename/archive remains available
  (`PATCH /api/v1/workflow-templates/{id}` `{name?, archived?}`,
  owner templates only; system templates return 403).
- Parameters are comma-separated `name=value` pairs in parentheses
  immediately after the name/bracket. A spaced `(` starts the
  free text instead.
- Values: quoted strings (`"..."` or `'...'`, backslash escapes
  `\"`, `\'`, `\\`, `\n`, `\t`, `\r`, `\uXXXX` in double quotes),
  numbers (`42`, `-2.5e3`), `true` / `false` / `null`, JSON
  arrays/objects (`tags=[1, "two"]`, `opts={"a": [1, 2]}`), and
  bare tokens as strings (`directory=data`). Quote values that
  contain spaces, commas, or parentheses.
- A parameter given twice is an error.
- Everything after the closing `)` (or after the name when there
  are no parentheses) is the free-text prompt.

## Binding rules

- **Free text → `prompt` parameter.** If the template declares a
  string parameter named `prompt` and it was not set explicitly,
  the free text binds to it (satisfying it when required). An
  explicit `prompt=...` wins; the free text is then provenance
  only.
- **Provenance.** Non-empty free text is always recorded as the
  run's prompt provenance (on the `WorkflowRunCreated` event),
  whether or not it also bound to a `prompt` parameter. It is
  never smuggled into parameters the template did not declare.
- **Workspace.** The conversation is created by the AG-UI entry
  when absent. The run inherits the conversation's bound
  workspace/worktree; with none bound, the slash run creates and
  binds the default lake workspace (`$RAXOR_LAKE_DIR/workspace`,
  registered once) so sole execution always has a real root,
  same as workflow-profile runs otherwise.
- **Profile.** The currently selected profile is recorded as
  launch provenance; `/r` works identically from ACP, LLM, and
  workflow profiles. Resume/tool-result continuations are never
  intercepted.
- **Revision.** Always the latest published revision. A template
  with no published revision is an error, not a draft launch.

## Parameter coercion

Values are validated/coerced against the template's declared
parameter schema before anything launches:

| Declared type | Accepted |
|---|---|
| `string` | quoted string, or bare token (bare numbers/booleans keep their written form, e.g. `version=1.2`) |
| `number` | number, or quoted numeric string |
| `integer` | integer (or integral number), or quoted integer string; `1.5` is an error |
| `boolean` | `true` / `false` (bare or quoted); anything else is an error |
| `object` | JSON object |
| `array` | JSON array |
| `secret_ref` | only the JSON form `key={"secret_ref":"<server-side reference>"}`; bare/quoted plaintext is refused — secrets never enter chat history or run records |

Unknown parameters, missing required parameters (required with
no default), and type mismatches are collected and reported
together. Defaults are applied by the shared launch validation,
as with every other launch path.

## Errors

Every failure is a human-readable assistant message in chat
(streamed text + `RUN_ERROR` with code `slash_workflow_error`),
persisted so it survives reload. Nothing launches on error.
Examples:

- Unknown workflow: lists the available workflow names.
- Ambiguous name: lists the matching templates (owner + id).
- Archived template / no published revision: says so.
- Unknown parameter: lists the declared parameters.
- Missing required parameter: names it (and, for `prompt`, notes
  the free-text option).
- Type mismatch: names the parameter, declared type, and what
  was given.
- Malformed syntax: specific message (unterminated bracket /
  quote / parameter list, missing value, duplicate parameter…)
  plus usage for `/r` with no name.
- Workflows disabled or unauthenticated: says so.

Launch-path failures after resolution (admission preflight,
template validation) are humanized the same way rather than
surfacing as an opaque HTTP error.

## Composer autocomplete

Typing `/` in the composer shows, alongside local and agent slash
commands:

- a generic `/r` entry describing the syntax
  (`/r[workflow name](param=value) free text prompt`), and
- one `/r[Name]` entry per published workflow template
  (fetched from `/workflow-templates`), described with its
  revision and parameter hint (types, required, defaults).

Selecting an entry **inserts** template text and does not send:
`/r[Name](required=, other=) ` with placeholders for required
parameters that have no default (a required string `prompt` is
omitted — free text binds to it; a required `secret_ref` gets the
`{"secret_ref":""}` placeholder). Parameters with defaults are
omitted. The composer placeholder also advertises
`/r[workflow]`.

## Examples

```
/r[Latest file · first row] show the first row
/r[Latest file · first row](directory="my data", recursive=true)
/r[Greet](count=2) hello world
/r greet(count=1) hi again
//r[Latest file · first row] is just text for the agent
```

## Tests

- Parser/coercion unit tests: `cargo test -p raxor-server --lib slash_workflow`
- Bridge integration (seeded run from the default profile, prompt
  binding, human errors launching nothing, `//r` escape):
  `cargo test -p raxor-server --test workflow_slash`
- UI helpers: `vitest run src/slashWorkflow.test.ts` in
  `packages/raxor-ui`
- Browser e2e (menu, autocomplete insert, run steps+output,
  unknown-param error): `e2e/browser/workflow-slash.spec.ts`

## Parameter defaults + prompt inference (nip-video-maker)

Workflows declaring the well-known media parameters (`topics`,
`sectors`, `period`, `period_days`, `source_types`,
`length_minutes`, `length_min_minutes`, `length_max_minutes`,
`audience`, `voice`, `voice_fallback`, `language`, `platform`,
`orientation`, `pace`, `pace_syllables_per_min`, `pause_seconds`,
`width`, `height`, `tone`, `publish`, `background`,
`background_prompt`, `pitch_consistency`, `captions`,
`slide_density`, `topic_filter`) get natural-language
inference from the free-text prompt, with strict precedence
**explicit (parenthesised) > inferred (prompt) > language-derived
default > declared default**.
Inference is deterministic in the server (`resolve_params` in
`slash_workflow.rs`); the composer shows the same resolved-params
preview before send (`slashParamsPreview` in `slashWorkflow.ts`),
and the run's parameters carry `param_sources` provenance when the
template declares `resolved_params`/`param_sources` (handlers may
add a validated LLM fallback downstream for still-default fields —
labelled, never silent; server inference is `deterministic_only`).

`nip-video-maker` (template name; DSL `examples/dsl/nip-video-maker.raxor`,
workflow `nip_video_maker`) defaults:

| Param | Default | Options / notes |
|---|---|---|
| `topics` | `["investment"]` | inferred e.g. `AI advance`, `equity trading` |
| `sectors` | `[]` | inferred e.g. `technology`, `equities` |
| `period` / `period_days` | `1 week` / 7 | `1 day`, `2 days`, `1 week`, `1 month` (other N days/weeks/months ok) |
| `source_types` | `["podcast"]` | `youtube`, `news`, `podcast` |
| `length_minutes` | 7 | target; range `length_min_minutes` 5 – `length_max_minutes` 10 |
| `audience` | `youtube-wechat` | `youtube`, `wechat`, `general`, `investors`, `beginners` |
| `voice` / `voice_fallback` | `Ryan` / `Eric` | `Ryan`, `Eric`; naming one infers the other as fallback |
| `language` | `en` | `en`, `zh`; `Mandarin`/`Chinese`/`zh`/`中文`/`普通话` → `zh`, `English` → `en`; a chosen language couples platform/orientation (below) |
| `platform` | `youtube` | `youtube`, `wechat`; WeChat/`微信` mention infers it, YouTube only as destination (`for YouTube`, `YouTube landscape`) — bare YouTube is a source; otherwise language-default: `zh` → `wechat`, chosen `en` → `youtube` (source `language_default`) |
| `orientation` | `landscape` | `landscape`, `portrait` (`vertical`/`horizontal`/`竖屏`/`横屏` aliases); derived from a chosen platform, else language-default: `zh` → `portrait` 1080×1920, chosen `en` → `landscape` 1280×720 |
| `pace` / `pace_syllables_per_min` | `financial` / 260 | syllables/min (not wpm): financial 260, fast/faster 285, slow/slower 230, measured 240; `300 syllables per minute` / `300 syll/min` inferred; range 180–340 |
| `pause_seconds` | 0.15 | 0–1 |
| `pitch_consistency` | `strict` | `strict`, `off`; `consistent pitch`/`steady pitch`/`音高一致`/`不要忽高忽低` → `strict`, `dramatic pitch allowed` → `off` |
| `captions` | `true` (on) | `no captions`/`不要字幕`/`关闭字幕` → `false`; `captions`/`字幕` → `true`; explicit `captions=` wins |
| `slide_density` | `concise` | `concise`, `standard`, `detailed`; `concise slides`/`简洁幻灯片` → `concise`, `detailed slides`/`详细幻灯片` → `detailed` (`standard slides`/`标准幻灯片` → `standard`); explicit `slide_density=` wins |
| `background` / `background_prompt` | `singapore-cbd-watercolor` / `Light watercolor Impressionism of Singapore CBD and Marina Bay, pale, low-contrast, text-safe background` | `singapore-cbd-watercolor`, `none`, `content-illustration`, `custom`; `no background`/`不要背景` → `none`, `illustrate each page`/`content illustration`/`每页插图` → `content-illustration`, `background Tokyo skyline watercolor` / `背景东京天际线水彩` → `custom` with the description captured as `background_prompt` (trailing clauses like `7 minutes, Ryan voice` stripped, still inferred for their own fields); explicit `background`/`background_prompt` wins |
| `width` / `height` | 1280 / 720 | derived from orientation (portrait 1080×1920) unless explicit |
| `tone` | `cairn/professional` | `cairn`, `professional`, `measured`, `columnist`, `warm`, `casual`, `formal` |
| `publish` | `false` | `publish it` / `draft only` inferred |
| `preset` | `youtube-wechat` | |
| `topic_filter` | `false` | derived `true` when topics explicit/inferred |

Run it from the chat composer (template must be installed/published
under the name `nip-video-maker`):

```
/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes
/r[nip-video-maker] equity trading past 1 week podcast
/r[nip-video-maker] Mandarin portrait WeChat Eric voice faster pace
/r[nip-video-maker] AI advance past 3 days podcast Mandarin Ryan 9 minutes
  (→ zh, platform wechat + portrait 1080×1920, both `language_default`;
   `Mandarin YouTube landscape` / `English WeChat portrait` override)
/r[nip-video-maker](period_days=30, source_types=["podcast"]) AI advance
```

The composer preview shows e.g. `topics=["AI advance"] (inferred),
period="2 days" (inferred), source_types=["youtube","news"]
(inferred), length_minutes=7 (inferred), audience="youtube-wechat"
(default), publish=false (default)`.

CLI preview without a server (bundled example schema for
`nip-video-maker`; `--dsl` for any workflow file):

```bash
raxor workflow params resolve "/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes"
raxor workflow params resolve --dsl examples/dsl/nip-video-maker.raxor "/r[nip-video-maker] equity trading past 1 week podcast"
```

API: launch via the normal workflow-run endpoint with the resolved
`params` object from the CLI output (or just `{"prompt": "..."}` plus
explicit overrides — the workflow's `resolve_params` handler applies
the same defaults/inference in-workflow).
