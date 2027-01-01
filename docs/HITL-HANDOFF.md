# HITL handoff — external-agent task packets

A handoff is a task packet the owner exports to an agent **outside**
RAXOR (another LLM chat, a CLI, a human), whose result comes back as
JSON (or a markdown fenced block), is validated fail-closed,
previewed, and only ingested on explicit owner **accept**. Nothing
an external agent returns enters the token lake by itself.

Use cases: claim extraction from a transcript by a stronger external
model (NIP), review of a diff/plan, commentary drafting, or any
custom JSON task.

## Lifecycle

```
pending ──submit valid result──▶ submitted ──accept──▶ accepted
   │                                │
   ├──────────── reject ────────────┴──▶ rejected
   └──── expires_at passes ────────────▶ expired
```

- `submitted` can be re-submitted (a different valid result replaces
  it, audited as `result_resubmitted`); a failed validation changes
  nothing.
- `accepted` / `rejected` / `expired` are terminal. Re-accepting an
  accepted handoff returns the recorded `token_ids` (idempotent, no
  duplicate lake tokens). Rejecting a rejected handoff is a no-op.
- Expiry is lazy: pending/submitted records past `expires_at` flip
  to `expired` on next read/write (audited).

## Storage

One owner-scoped JSON file: `$RAXOR_LAKE_DIR/handoffs.json`

```json
{"schema_version": 1, "handoffs": [ /* records */ ], "audit_events": [ /* … */ ]}
```

Records carry `owner_id` (the API key id); every API/CLI/workflow
access is owner-scoped. Audit events (`created`, `result_submitted`,
`result_resubmitted`, `accepted`, `rejected`, `expired`) are stored
top-level and returned per-handoff in the detail view. Writes are
advisory-lock guarded (`.handoffs.json.lock`, stale after 10 s) and
atomic-renamed, so server + CLI + workflow handler share the file
safely. A corrupt file is a hard error, never silently reset.

## Packet schema v1

`GET /api/v1/handoffs/{id}/export.json` returns exactly this
(`export.md` renders the same packet for pasting into a chat):

```json
{
  "schema_version": 1,
  "task_id": "<handoff id>",
  "kind": "extract_claims | review | commentary | custom",
  "instructions": "…",
  "input": {"refs": ["podcast:ep1"], "content": "…", "chunks": [{"id": "chunk-1", "text": "…"}]},
  "input_hash": "<sha256 of canonical input>",
  "output_schema": { "type": "object", "required": ["claims"], "…": "…" },
  "example": { "claims": [ { "text": "…", "entity": "…", "quote": "…" } ] },
  "provenance_required": true,
  "idempotency_key": "…",
  "created_at": "RFC3339",
  "expires_at": "RFC3339 | null",
  "status": "pending | submitted | accepted | rejected | expired",
  "packet_hash": "<sha256 of canonical packet minus status>"
}
```

`input.content` and `input.chunks` are both optional individually
(at least one of content/chunks/refs is required; `extract_claims`
requires content or chunks because quotes are verified against it).
Chunks may be plain strings or `{id, text}` objects.

Kind aliases `generic|code`→`custom`, `nip_extract|extract`→
`extract_claims`, `summarize|summary`→`commentary` and field aliases
`input_content`→content, `input_refs`→refs are accepted on create
(UI shorthand); the packet always carries canonical names.
`extract_claims` with bare content is chunked like the preset.

Default instructions / output schema / example are filled per kind
when not supplied. Default expiry is 7 days (`ttl_secs`, `0` = never,
or explicit `expires_at`).

### NIP preset

`kind: "extract_claims"` with a `transcript` (or
`preset: "nip_extract_claims"`) auto-chunks the transcript on blank
lines into `chunk-1…N` (≤4000 chars each), keeps the full text as
`input.content`, and fills the extraction instructions/schema/example.
`transcript_chunks` / `input.chunks` can be supplied directly instead.

## API (owner auth; read scope GET, run scope POST)

| Route | Body / query | Returns |
|---|---|---|
| `POST /api/v1/handoffs` | `{kind, instructions?, input?{refs,content,chunks}, content?, refs?, chunks?, transcript?, transcript_chunks?, preset?, output_schema?, example?, idempotency_key?, ttl_secs? \| expires_at?}` | `201` detail + `created:true`; same owner+idempotency_key+task replays `200` + `created:false`; same key, different task → `409` |
| `GET /api/v1/handoffs?status=&kind=&limit=` | | `{items: [summary], count}` newest first |
| `GET /api/v1/handoffs/{id}` | | detail |
| `GET /api/v1/handoffs/{id}/export.md` | | markdown packet (`text/markdown`) |
| `GET /api/v1/handoffs/{id}/export.json` | | packet v1 (`application/json`) |
| `POST /api/v1/handoffs/{id}/result` | `{result \| result_text, provenance:{agent,model,date}}` | `200` detail (`status:"submitted"`, `preview`, `result_hash`) or `422 {error, errors:[{path,message}]}` |
| `POST /api/v1/handoffs/{id}/accept` | `{}` | `200` detail with `accepted{accepted_at,accepted_by,result_hash,token_ids,output}` |
| `POST /api/v1/handoffs/{id}/reject` | `{reason?}` | `200` detail |

Summary shape: `{id, task_id, kind, status, instructions,
input_refs, input_hash, packet_hash, idempotency_key, origin,
created_at, expires_at, updated_at, provenance, preview,
result_hash, token_ids}` (nulls where not yet applicable).
Detail = summary + `{packet, result, validation, accepted,
rejection, audit_events}` (`validation` is `{valid:true,
counts:preview, errors:[]}` once a result is stored, else null —
invalid submissions are refused, never stored) where `result` is `{result, provenance, result_hash,
preview, submitted_at}`.

Handoffs are not gated on `RAXOR_WORKFLOWS`; they work standalone.
Owner identity is required (401 without a key; another owner's
handoff is 404).

## Result validation (fail closed, line-level errors)

`result_text` may be raw JSON or prose containing a ```` ```json ````
fenced block (preferred) / plain fenced block. Plain text is wrapped
only for `commentary` (`{commentary: text}`) and `custom`
(`{text: text}`); other kinds must return JSON.

Every submission is checked, collecting **all** errors as
`[{path, message}]` with JSON paths (`$.claims[0].quote`):

1. **Provenance** `{agent, model, date}` — all required non-empty;
   date RFC3339 or `YYYY-MM-DD`. May be in the request body or
   embedded as `result.provenance` (body wins).
2. **Envelope** — `task_id`, `idempotency_key`, `input_hash`,
   `packet_hash`, when present in the result, must match the packet.
3. **Output schema** — JSON-Schema subset: `type` (incl. arrays of
   types), `required`, `properties`, `items`, `enum`,
   `additionalProperties:false` (envelope fields always allowed).
4. **Kind rules**
   - `extract_claims`: `claims[]` each with non-empty `text`
     (alias `claim`/`claim_text`), `entity` (alias `entity_name`),
     and `quote` that is an **exact verbatim substring** of
     `input.content` or of one chunk — no fuzzy matching. Optional
     `span` (`[start,end]` or `{chunk_id?,start,end}`; a named
     chunk must exist and contain the quote), `entity_kind`
     (`company|person|topic|other`), `direction`, `horizon`,
     `confidence` (0..1), `known_at`, `ticker`, `aliases`.
     Optional `entities[]` each need `name`/`canonical_name`.
   - `review`: `decision` ∈ `approve|reject|request_changes`,
     non-empty `summary`, optional `findings[{severity?,message}]`.
   - `commentary`: non-empty `commentary` (alias `text`), optional
     `title`, `citations[]`.
   - `custom`: whatever the packet `output_schema` requires.

Preview counts on submit: extract_claims `{claims, entities,
quotes_verified}`, review `{decision, findings}`, commentary
`{chars, words, citations}`, custom `{keys}`.
`result_hash = sha256(canonical {result, provenance})`.

## Accept = ingest

- **extract_claims**: one `Entity` token per distinct entity
  (declared `entities[]` + per-claim; `entity_id` = ticker uppercased
  or slugified name; payload `entity_id/kind/canonical_name/aliases?/
  ticker?/known_at/handoff_id/provenance`) and one `Claim` token per
  claim:
  `{claim_id: "handoff-claim-<sha256(result_hash:i)[..24]>", text,
  entity, entity_id, quote, tier: "tier2_llm", known_at (claim's or
  provenance date), extractor: provenance.agent, extractor_version:
  provenance.model, handoff_id, task_id, input_hash, source_refs,
  provenance, direction?/horizon?/confidence?/span?/span_ref?}`.
  Producer: `kind:"human"` (owner accept is the review that may
  raise tier — see token-lake tier guard), `transition:
  "hitl_handoff_accept"`, `tier_raise_by:
  "external_agent:<agent>/<model> via handoff <id> (owner-accepted)"`,
  `run_id` when workflow-originated. The external agent alone never
  raises tier.
- **review / commentary / custom**: the result is stored as
  `accepted.output`; `token_ids` is empty.

Idempotency: accept records `token_ids` + `result_hash`; replaying
accept returns them unchanged. Deterministic `claim_id`/`entity_id`
plus an existing-token lookup also make a retry after a crash
between token put and record save reuse tokens instead of
duplicating them. If ingest fails midway the handoff stays
`submitted` and accept can be retried.

## Workflow handler `raxor.hitl_handoff`

Registered builtin (schema v1, `local_idempotent`, retryable error
class `handoff_timeout`; mocked in dry runs — no handoff created).

Args: `{kind?, instructions?, input?, content?, refs?, chunks?,
transcript?, transcript_chunks?, output_schema?, example?, ttl_secs?,
expires_at?, idempotency_key?, timeout_secs? = 86400,
poll_interval_ms? = 250}`. Missing fields fall back to the input
token (`kind/instructions/input/content/text/transcript/
transcript_text/chunks/refs/output_schema/example`); an input token
with none of those becomes the content as pretty JSON. `kind`
defaults to `custom`.

```text
workflow hitl_extract {
  seq {
    step make = handler builtin.map(set = {transcript: "…"})
      effects [pure];
    step ask = handler raxor.hitl_handoff(kind = "extract_claims", timeout_secs = 86400)
      ensures exists(output.handoff_id)
      effects [local_idempotent];
  }
}
```

Behaviour:

- Creates/finds the handoff with idempotency key
  `workflow:{run_id}:{transition}` (unless `args.idempotency_key`),
  origin `{type:"workflow", run_id, transition}`; emits workflow
  events `HandoffCreated` / `HandoffWaiting` `{handoff_id, kind,
  packet_hash, status, transition_key, timeout_secs}`.
- Parks execution + task + run in `waiting_gate` and polls the store
  file (mtime/size change) until:
  - **accepted** → output `{handoff_id, result, token_ids,
    packet_hash, result_hash, _handoff:{kind, provenance, preview}}`
    (deterministic replay: a retry finds the accepted handoff and
    returns the same output);
  - **rejected** → failure `handoff_rejected`; **expired** →
    `handoff_expired` (both non-retryable);
  - **timeout** (`timeout_secs`, clamped ≤ 30 d) → retryable failure
    `handoff_timeout`; the handoff stays open — accept it and retry
    the transition to replay;
  - **run cancel** → `cancelled`.
- Submitted-but-not-accepted does **not** resume the workflow; the
  owner accept is the gate.
- Restart: reconciliation treats a stale `waiting_gate` handoff
  claim as safely retryable (durable state is the handoff file +
  idempotency key); the next attempt re-finds the same handoff and
  parks again. The timeout clock restarts on re-drive.

Note the packet `ttl_secs` (default 7 d) is independent of the
workflow `timeout_secs` (default 1 d): a workflow can time out while
the handoff remains acceptable from the UI/API.

## CLI

Direct lake-file access (same core as the API; no server needed):

```bash
raxor handoff create --kind extract_claims --transcript-file ep1.txt [--refs podcast:ep1]
raxor handoff create --kind review --input-file diff.txt --instructions "Review this diff"
raxor handoff list [--status pending] [--kind extract_claims]
raxor handoff export <id> [--format md|json]        # default md, to stdout
raxor handoff import <id> --result-file reply.md --agent chat --model m1
raxor handoff reject <id> [--reason "…"]
```

`--input-file` accepts a JSON create body, a JSON input object
`{refs,content,chunks}`, or raw text as content.
`--transcript-file` implies the NIP preset (kind defaults to
`extract_claims`). `import` submits for owner review (provenance from
flags or embedded in the result; `--date` defaults to now); accept
via UI/API so lake ingest goes through the server. Owner defaults to
`$RAXOR_HANDOFF_OWNER` or `bootstrap` (the first-run API key owner,
so CLI handoffs appear in the UI); pass `--owner <key-id>` when using
a different API key. Lake dir from `RAXOR_LAKE_DIR`.

## Verification

VM evidence (`cargo test -p raxor-server --lib handoff::` +
`--test handoff`): packet/NIP chunking, owner scoping, idempotent
create, valid/invalid quote, fenced parse, provenance/envelope line
errors, review/commentary/custom schemas, expiry, reject + audit,
API accept ingest (tier/producer/tier_raise_by, idempotent replay,
no duplicate tokens), workflow park-in-waiting_gate → submit does
not resume → accept resumes with output token, workflow timeout
leaves handoff open. Not proven: owner-Mac UI flow, serverless
(file store is local-lake; serverless instances do not share it),
concurrent multi-process writers beyond the lock-file protocol.
