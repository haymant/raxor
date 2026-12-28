# Using a local model with RAXOR on a 32GB MacBook Pro

Field guide from real runs on 2026-12-28 (MacBook Pro M2, 32GB, oMLX
serving OpenAI-compatible endpoints, RAXOR direct-LLM profile in local
mode). Two models were exercised end-to-end on the same task: generate a
dashboard web app (draggable/resizable tiles, table/chart switch) from a
written prompt, then verify it in a browser.

**Honest headline:** neither model finished the dashboard to a correct
layout. Inkling produced the file set after ~6.4 hours and was stopped;
Qwen got the build green and drag/resize working in well under an hour of
model time, but the layout was wrong and the fix run did not complete.
What *did* get proven is the harness behaviour below — which parameters
matter, which failures are the model's, and which were RAXOR's. Treat
"advertised context window" as marketing; the usable window on 32GB is
set by KV-cache memory, not the model card.

## Models tested

| | Inkling-2-Mini-MLX-4bit | Qwen3.6-35B-A3B-4bit-DWQ |
|---|---|---|
| Weights on disk / in RAM | ~16.88GB | 35B MoE, ~3B active |
| Advertised window | 1M tokens | large |
| Usable window on 32GB | ~20–30k before prefill throttling | effective window set 49,152 in profile |
| Decode speed observed | ~35 tok/s | comparable, far fewer wasted turns |
| Tool calling | malformed calls, library-study loops (36 read-only steps, zero writes in one run) | reliable, edits from turn 3, no study loop |
| Dashboard result | full file set after ~6.4h, never UI-verified, stopped | build errors 20 → 8 in 37 turns / ~25 min, then endpoint died; on resume build went green, drag/resize screenshot taken, **layout wrong**, fix incomplete |

Recommendation: on 32GB, prefer a MoE model with small active parameter
count (Qwen3.6-35B-A3B class) over a dense model whose weights alone eat
half your RAM. The bottleneck difference was not raw speed — both decode
~35 tok/s — it was wasted turns: study loops, malformed tool calls, and
reasoning-only turns that produce no file.

## oMLX serving settings that worked

```bash
omlx serve --port 8080 \
  --model-dir ~/.cache/huggingface/hub \
  --memory-guard safe --memory-guard-gb 25 \
  --hot-cache-max-size 2GB \
  --paged-ssd-cache-max-size 30GB \
  --paged-ssd-cache-dir ~/.omlx/cache
```

- Memory guard ceiling observed at 28GB dynamic / 26.6GB sizing target.
  When predicted prefill exceeds target, oMLX throttles prefill chunk
  size (observed 1962 → 512, per-token KV ~17.9MB in one throttled
  request; typical KV 4.4–5.9MB/token for Inkling). Throttled prefill is
  the silent killer: a turn that should take 5s takes minutes.
- Prefix cache is your best friend: healthy turns showed near-total
  prefix reuse (e.g. cached 4,689 of 4,830 prompt tokens), tool-call
  turns completing in 3–7s. Anything that rewrites early history —
  compaction, reordered tool schemas, volatile system text — destroys
  reuse and forces full re-prefill. Keep the prefix byte-stable; put
  volatile state at the tail.
- Watch `finish_reason`: `length` with output at `max_tokens` means the
  model reasoned itself into a wall (observed three consecutive
  6,144-token, ~176s truncated turns producing no files).

## RAXOR profile: parameters, dynamic vs hard-coded

Local-mode adaptations are gated to local profiles only; cloud frontier
profiles keep full context, full tools, and no caps. Principle: harness
best practices for a small local model must not impair cloud model use.

| Parameter | Kind | Behaviour |
|---|---|---|
| Effective context window | derived | profile `effective_context_window_tokens` > KV budget (`local_memory_budget_gb` / `kv_kb_per_token`) > local default 65,536. Never the advertised 1M. Context ring shows effective limit with warning. |
| Compaction trigger | profile + dynamic | local default ~50% of effective window; adaptive lowering on slow prefill (≥30s, or ≥15s at ≥16k tokens, or ≥8s at ≥32k), −10% per lowering, floor 35% local / 40% cloud, max 4 lowerings local / 2 cloud. |
| `max_tokens` | profile (hard) | set per profile (4,096 used for Qwen; 16,384 in Inkling run was a mistake — see heuristic below). |
| Tool-result caps | dynamic | shrink when observed prefill is slow (8k → 4k chars); outline-first reads capped at 400 lines; grep 30/100. |
| Read-streak nudge | hard interval | nudge to start writing after 6 read-only calls local / 12 cloud; read-only `bash` (cat/grep/sed) counts toward the streak — otherwise shell study bypasses every read limit. |
| Digest cache | dynamic | identical re-read returns a stub; **invalidated on compaction** (compaction erases the details the stub assumes the model still has — without this, Qwen looped re-reading for ~10 turns). |
| Old tool-call args | local only | large old `write` arguments in history are digested to path+size+hash (file is on disk); keeping every written file in KV grew context 6.6k → 15k over five writes, then prefill stalled. Most recent tool-call message kept intact; cloud history never rewritten. |
| Working set | local only | outline+digest delta appended at tail (≤2,500 chars), never in the prefix. |
| Large results | local only | externalised to token-lake artifact + `recall` tool instead of flooding KV. |
| Delegate | local only | fresh-context sub-loop (≤25 turns, summary ≤8k) for library study/search/verification. |
| Abort-retry | dynamic | retry after stall only if context shrank ≥25%, else resumable stop — retrying the same size just re-prefills. |
| Empty/truncated turn | dynamic | reasoning-only or `length` final turn gets up to 2 visible continue-nudges, then a resumable stop naming `finish_reason`. Never silent exit. |
| Compaction heartbeat | UI | compaction summariser can run silently for minutes locally; RAXOR surfaces a "compacting" status like prefill heartbeat. |
| Turn/tool/deadline limits | profile (hard) | `max_turns` 60, `max_tool_calls` 300, deadline 1800s, per-turn timeout 600s defaults; all configurable per profile. |

### The adaptive-floor lesson

An earlier build allowed the adaptive trigger to fall to 20%. In the
Qwen run, slow prefill was caused by model size, not context size, so
the trigger ratcheted 35% → 20% and compaction fired every 2–5 turns:
summariser cost plus detail loss, which then caused re-read loops. The
floor is now 35% local. Heuristic adaptation is reliable only when the
signal actually measures the thing you are adapting to; prefill latency
conflates model size, context size, and cache state.

## max_tokens: a reliable heuristic

Yes — bounded, observable-signal-driven, local-only:

- Cap by turn type: tool-call turns ~2,048; file-write turns ~4,096;
  final answer ~2,048. Never exceed the profile setting; cloud unchanged.
- Raise only after a `length` truncation that produced partial useful
  output; lower after a `stop` turn dominated by reasoning with no tool
  call.
- Rationale: truncation and reasoning-only stops are directly observable
  in `finish_reason` and output shape — no guessing about model intent.
  The 16,384 cap in the Inkling run let single turns burn ~176s
  producing nothing; a 2–4k cap converts that failure into a cheap,
  nudgeable truncation.

(Heuristic described from run evidence; profile `max_tokens` remains the
hard ceiling today.)

## Failure modes seen, and who owns them

Model-owned: library-study loops instead of writing; malformed
tool-call-as-text; reasoning-only turns; repeating truncated
continuations; wrong layout despite green build (visual correctness is
not implied by compilation — screenshot verification is mandatory).

Harness-owned (fixed): shell reads bypassing digest/caps; digest stubs
surviving compaction; silent compaction; adaptive floor too aggressive;
written-file arguments bloating KV; context ring showing advertised
window; steer refused during tool preparation; reload rendering whole
history; package managers hanging behind TLS-intercepting proxies
(CA-bundle paths and proxy routing now pass to children with any
embedded proxy credentials stripped).

Environment-owned: endpoint/tunnel death mid-run (HTTP 404 then
timeouts) — RAXOR surfaces it, but the run cannot continue; keep the
model server and tunnel supervised, and expect to resume rather than
restart: remaining build errors after the Qwen interruption were one
focused prompt.

## Practical recipe

1. Serve with oMLX memory guard on; pick a MoE/small-active model that
   leaves ≥10GB for KV + OS on 32GB.
2. RAXOR profile: local mode on, effective window from KV budget
   (~49k worked for Qwen; ~20–30k realistic for dense Inkling),
   compaction trigger ~50%, `max_tokens` 4,096 or lower.
3. Prompt for one file per turn, brief reasoning, first action a tool
   call. Steer mid-run with exact fixes when it loops — steer is
   accepted at turn boundaries and was applied reliably in the Qwen run.
4. Verify with screenshots (load, drag/resize, table/chart switch), not
   build-green. Expect layout iteration even when code compiles.
5. Budget honestly: a dashboard-class app was ~1h of Qwen model time to
   green-but-wrong-layout, and unfinished. Local models on 32GB are
   usable pair programmers for bounded tasks, not autonomous app
   builders yet.

## Verification status

VM-green / awaiting LI Mac evidence per `docs/TEST-PROFILE.md` (L3 real
oMLX). Dashboard UI was not verified correct; layout was wrong at stop.
Neutrino-2 and further Qwen verification to be appended when run.
