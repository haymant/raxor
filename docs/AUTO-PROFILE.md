# Auto profile mode (LI 2026-12-30)

Goal: mix profiles per task in one conversation without manual
switching — powerful profile for planning/review, local Qwen
for coding, automatic escalation when a profile repeatedly
fails. Manual selection always remains available and wins.

## Profile metadata
Each profile may carry: `icon` (short text/emoji shown per
task), `auto_role` (planner|coder|reviewer|any), `strength`
(1-5). Unset values are inferred: local LLM presets
(omlx/mlx-lm/ollama/lm-studio) = coder strength 2; ACP agents
(opencode/copilot) = planner/coder strength 4; cloud LLM =
strength 4. Explicit fields always override inference.

## Routing (server-side, profileId="auto")
Resolved in the AG-UI bridge per prompt, so every client gets
it and the run row records the actual profile used:
1. Phase classify (deterministic cues): plan/design/
   architecture/review/debug-complex -> planning; else coding.
2. Planning -> strongest planner-capable profile.
   Coding -> weakest adequate coder (strength>=2), preferring
   local LLM (cost/latency) — Qwen does the typing.
3. Escalation: >=2 of the last 3 runs in the conversation
   failed -> minimum strength = last failed profile strength+1,
   regardless of phase. Reason is returned/logged.
4. No candidate -> fall back to strongest profile; never fail
   the send because routing found nothing.

## UX
- Composer profile pill lists Auto + every profile with icon;
  explicit pick = manual override for subsequent tasks.
- Monitor card lists ongoing/recent tasks with assigned
  profile icon+name, status, elapsed; chat task chips show
  the routed profile for the current run.
- Routing decision is visible (chip + monitor), never silent.

## Not in v1
Model-based classification (heuristic cues first, like Auto
dispatch), cost budgets, per-profile rate limits, automatic
retry of the failed task itself (escalation applies to the
next prompt / Continue).
