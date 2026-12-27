# NIP seed handlers — registration prep (RSI Wave 5)

Status: **local seed only, VM-green / awaiting LI evidence.** Nothing has
been pushed to `github.com/haymant/raxor-nip-handlers`, and nothing is
registered in a running RAXOR yet. Push and registration each need LI's
explicit approval (standing rule; `docs/RSI-PLAN.md` §6.3).

## Seed

Local seed repo (outside this repo, git-init local only):
`~/workspace/raxor-nip-handlers-seed/`

```
registry.toml
handlers/ai/raxor/nip/<name>/{handler.toml,main.py,README.md,
                              test_input.json,test_output.json}
tests/test_handlers.py        # python3 -m unittest discover -s tests -v
```

Namespace mapping: `handlers/ai/raxor/nip/extract_claims/` →
`ai.raxor.nip.extract_claims`. 14 Python seed handlers, stdin envelope
`{input,args,params,inputs,context}` → single JSON on stdout:

| Handler | Effect | Seed behaviour (honest label) |
|---|---|---|
| `preflight` | local_idempotent, fs.read | ledger/required-field checks |
| `gather_sources` | pure | dedupe + `known_at<=as_of` filter, no fetch |
| `fetch_transcript` | external_non_idempotent, network, fs.write, mutating | normalises provided text; else `could_not_fetch` stub |
| `asr` | local_idempotent, fs.write | normalises provided segments; else `could_not_run` stub |
| `extract_claims` | pure | fast-glance `tier0_lexicon` only, never raises tier |
| `resolve_entities` | pure | gazetteer aliases, unresolved stays visible |
| `make_beats` | pure | beats + duration estimates |
| `visual_plan` | pure | scene plan data, no image generation |
| `tts` | local_idempotent, fs.write | segment manifest, **no audio** (`stub_no_engine`) |
| `render` | local_idempotent, fs.write | render manifest, **no MP4** (`stub_no_render`) |
| `make_cover` | local_idempotent, fs.write | cover spec/palette, no image |
| `qa_check` | pure, fs.read | deterministic gate incl. reviewed-tier check |
| `publish_pack` | local_idempotent, fs.write, mutating | pack prep only, blocked unless `qa_pass`, never uploads |
| `entity_features` | pure | `tier2_llm`/`human_verified` + point-in-time only, else `could_not_derive` |

Declared permissions match what the seed code does. Wiring a real engine
(authenticated fetch, ASR, Chatterbox/Qwen3/edge-tts, ffmpeg stitch,
ComfyUI cover) on LI's Mac must update `handler.toml` effects/permissions
in the same change; that evidence is L3/L4/L5, not VM.

## Demo workflow

`examples/dsl/commentary-episode-full.raxor` — full skeleton using all 14
seed handlers plus `agent_task` judgement stages (select/review/script),
parallel beats+cover, QA-gated `publish_pack` choice
(`requires tokens.after_qa.qa_pass == true`,
`ensures output.upload == "not_performed_manual"`). Compiled, validated
against fixture `RegisteredHandler`s with injected pins, and round-tripped
in `crates/raxor-workflow/src/dsl.rs`
(`nip_demo_compiles_validates_with_fixture_handlers_and_round_trips`).
That proves shape only; execution awaits registration below.

## Registration procedure (LI steps, in order)

1. **Review the seed** at `~/workspace/raxor-nip-handlers-seed/`
   (handler list above; run `python3 -m unittest discover -s tests -v`).
2. **Approve the push** to `haymant/raxor-nip-handlers` explicitly.
   Until then: no push, no remote mutation, never force.
3. Push (LI's own git, or RAXOR's confirmed-push endpoint after the repo
   is registered as a local-path source — see example config).
4. **Register in RAXOR** (UI handler-registry panel, or API):
   `POST /api/v1/handler-repos` with
   `{"source":"https://github.com/haymant/raxor-nip-handlers","branch":"main"}`
   (example: `examples/nip-handler-repo.json`). Discovery parks it as
   `pending_review` with a diff — it never auto-activates.
5. **Review the pending diff** in the UI (source visible in handler
   detail), then confirm. Templates pin exact
   `{registry_id, version, commit_sha, source_hash}` at save.
6. Paste `examples/dsl/commentary-episode-full.raxor` into the DSL editor,
   check (lint must resolve all `ai.raxor.nip.*` keys), save/publish —
   publish cross-checks declared effects against the registry specs.
7. Run `/r[commentary_episode_full](topic="…", publish=false)` for a
   draft episode; stub stages must report their labelled stub status,
   not fake artifacts. `publish=true` still only prepares a pack.

## Evidence split

- V (VM, done): seed fixture/honesty unittests; DSL compile + fixture-
  handler validation + round-trip test; **live local registration check**
  against a throwaway-lake `raxor-server`: seed registered as local-path
  source → `201 pending_review` (14 added) → confirm → `active`,
  `handler_count=14`, namespace query returns all 14 `ai.raxor.nip.*`
  keys; `POST /workflows/dsl/check` on the full demo returns only
  info/warning diagnostics (external-without-error-place ×4, choice
  competing-consumers). That lake was discarded; LI's registration is
  still steps 1–7 above.
- LI: seed review + push approval + registration confirm (above).
- L3: real-model `agent_task` select/review/script in the demo run.
- L4: sandbox-observed handler effects on Mac (escape gate unchanged).
- L5: real fetch/ASR/TTS/render engines, real episode, claim precision
  sample. Nothing here is claimed green without that evidence.
