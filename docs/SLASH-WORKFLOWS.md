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

- The name must match a workflow template name **exactly**
  (owner-owned or system templates; archived templates are
  excluded). Your own template shadows a system template of the
  same name. If two same-tier templates share the name (two of
  yours, or two system ones), the error lists them (owner + id)
  and nothing runs — rename or archive one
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
- **Workspace.** The run inherits the conversation's bound
  workspace/worktree, same as workflow-profile runs.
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
