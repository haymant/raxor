# RSI demo: commentary video pipeline

Status: demo plan / assessment, 2026-12-27. Not a claim of end-to-end
autonomy. Evidence classes follow `docs/TEST-PROFILE.md`: VM-green is not
green; LI-Mac (L) and external-auth (X) evidence are named per stage.

Sources studied read-only (shallow clones, 2026-12-27):

- `rehabvid/rehab-video-maker` @ `d9d4add` — agent skills + Python scripts.
- `haymant/fina-builder` @ `cf00f9f` — NIP (Narrative Intelligence) +
  Video Workspace, Rust `nip-engine`/`nip-domain`/`nip-store`, React UI.

## 1. What exists today

### 1.1 rehab-video-maker: skill-split pipeline, file artifacts

Nine skills, already split by ownership — this is the important structural
fact, because it maps almost 1:1 onto workflow transitions:

| Skill | Owns | Key artifacts |
|---|---|---|
| `video-preflight` | daily readiness gate, YouTube/WeChat split | `state/daily-ledger.json` |
| `podcast-content-agent` | truth/selection/wording: trending selection, transcript, people research, claims, slide-by-slide narration | `slides.json` (30–45 beats), `source.json`, `state/used-episodes.json` |
| `tech-commentary-slideshow` | visual layer: which beats earn chart/diagram/SVG/XYFlow/PetriNet scenes via LinkZag.Show, assembly | scenes, MP4 |
| `podcast-youtuber-agent` | legacy all-in-one: ASR worker, Chatterbox/Qwen3 voice clone, narrate, bilingual/Mandarin, thumbnail, YouTube upload | MP4, upload |
| `podcast-avatar-commentary` | reusable AI presenter (ComfyUI, EchoMimic/InfiniteTalk/LivePortrait), A-roll/b-roll/quote cards | MP4 |
| `podcast-cover-agent` | thumbnail art direction | cover candidates |
| `podcast-marketing-agent` | channel audit, Shorts, cross-platform copy, measurement | ledgers |
| `wechat-channels-agent` | WeChat Channels upload via Playwright, QR login, explicit publish approval | published video |
| `rehab-narrated-slideshow` | deterministic CPU slideshow, clinician review sheet | MP4 + `review.md` |

Strengths to keep: content skill explicitly owns claims discipline
(attribute source claims, "I verified" only against primary source,
claim → evidence → meaning, source/date lines on charts, never reuse an
episode via used-episodes ledger); measured TTS timing; deterministic
render where possible; publish approval for WeChat.

Weaknesses (LI's diagnosis, confirmed in code shape):

- **State is files and ledgers, not a maintained model.** Sources, claims,
  entities, people live inside `slides.json`, `source.json`, markdown, and
  `state/*.json`. There is no queryable, versioned source/claim/entity
  store a human can curate across episodes; each run re-derives.
- **Skills are prose programs.** ~4,700 lines of SKILL.md across the
  commentary skills; correctness depends on the agent re-reading and
  re-interpreting them every run. No contracts, no static validation, no
  equivalence check when a skill changes.
- **Feature engineering absent by design.** Nothing aggregates claims per
  entity over time; output is one video, then the knowledge evaporates.

### 1.2 fina-builder NIP: maintained model, deterministic UI, high cost

NIP is the opposite pole: Rust domain/engine/store crates, source registry
CRUD and ingestion beyond podcasts (doc 64), acquisition/ASR/TTS/media/
video EDL/QA/export modules in `nip-engine`, evidence-linked Video
Workspace (storyboard → render plan → EDL → QA → export, doc 72),
thesis-first video flow with evidence re-verification and ablation panel
(`skills/fina-commentary-video`), publish gates.

Its own docs name the gaps honestly:

- Doc 65 (draft, not implemented): claims are untyped free text, 50-claim
  merge cap, exact-text dedupe only, no entity/direction/horizon/novelty,
  precision never measured. Target: temporal entity-and-claim graph,
  point-in-time features (`known_at`/`as_of`), walk-forward signal tests.
  Principles: immutable events, versioned derivations, evidence before
  interpretation, precision over recall, absence visible.
- Doc 72 (proposed): storyboard manifest/render-plan boundary is a frozen
  contract, implementation partial; current DTOs are legacy projections.

LI's cost observation stands: deterministic UI + domain modelling cost
~10× the skill, still doesn't cover the skill's full scope (avatar,
marketing, covers, WeChat, bilingual), and narrative feature engineering
is the hardest, least-finished part — because every new feature idea
currently means new schema + engine code + UI surface.

### 1.3 The gap RAXOR RSI actually addresses

Neither pole is wrong; they optimize different things. The missing layer
is **maintainable, verifiable process** between prose skill and hard-coded
product:

```text
rehab skill (prose, one-off)        fina NIP (code+UI, rigid, costly)
        \                                      /
         \   RAXOR workflow (contracted,      /
          \  versioned, dry-run-verified)    /
           └──────────────┬─────────────────┘
              handlers = existing scripts/tools
              agent_task = judgement stages
              tokens = sources/claims/entities/features
```

RAXOR does not replace ASR/TTS/ComfyUI/ffmpeg/LinkZag/NIP extraction.
It wraps them as registered handlers (Python/TS/Bash script handlers,
MCP tools, service workflows) inside a Petri-IR workflow whose skeleton
is statically analysed, whose deterministic stages are dry-run
equivalence-checked, and whose agent stages carry contracts monitored
at runtime. See `docs/RSI-VISION.md`, `docs/WORKFLOW-ANALYSIS.md`,
`docs/WORKFLOW-AUTONOMOUS.md`.

## 2. How RSI helps, point by point

### 2.1 Maintainable sources / claims / entities

- Model them as **typed colored tokens + versioned artifacts**, not chat
  text: `Source`, `TranscriptSpan`, `Claim{entity, direction, horizon,
  quote, span, known_at, tier}`, `Entity`, `Feature{entity, window,
  as_of}`. Token color = schema; arc inscriptions = which fields a
  transition consumes/produces; guards = publish/quality gates.
- **Tier labels stay explicit** (fina-scraper rule): fast-glance
  extraction (`tier0/1`) never silently becomes verified (`tier2_llm` /
  human-reviewed). A guard can require `claim.tier >= llm_verified`
  before a claim token may enter a thesis-video transition — the
  fina-commentary-video publish gate expressed as data, not UI code.
- Human maintenance becomes **reviewing diffs to artifacts** in the
  inspector (claim list, entity links, source registry as workflow
  parameters/variables), with provenance (source hash, span, resolver
  version) attached — doc 65's principles, enforced by transition
  contracts instead of by convention.
- Dedup/merge, entity resolution, novelty: deterministic handlers where
  possible (exact/fuzzy match, gazetteer), agent_task where judgement is
  needed, each with `requires`/`ensures` so a better resolver can replace
  a worse one without touching the skeleton (contract = interface,
  Rattle-style; proof only over skeleton, evidence over leaves).

### 2.2 Flexible video feature integration

The NIP struggle — every video feature = schema + engine + UI — becomes:
new feature = new handler + one transition + contract. Examples as
independent, composable transitions rather than UI features:

- visual planning (which beats earn chart/diagram/avatar/quote-card),
- cover generation, Shorts cut, bilingual narration, avatar A-roll,
- QA checks (audio levels, caption timing, disclosure present),
- publish packs per platform (YouTube API, WeChat Playwright with
  explicit approval gate — HITL guard, exactly as the skill requires).

Registry/marketplace (R5/R7) is where these live as versioned packages
with capability manifests: a TTS handler declares `fs.write`, network,
GPU; install = grant review. Swapping Chatterbox ↔ Qwen3 ↔ edge-tts is
re-pinning a handler version, equivalence-checked on a pinned beat set,
not a code change across skill prose and UI.

### 2.3 Deterministic UI effort reduction

Honest scope: RAXOR does not generate fina-builder's domain UI (trade
repository, risk views, claim review grids are real product surfaces).
What it removes is **process UI**: pipeline status, stage inputs/outputs,
approval cards, run history, effects/leases, retry/resume, parameter
forms — all already rendered generically from the workflow (chat-mapped
steps, diagram, inspector). The 10× effort LI cites is largely process
plumbing re-implemented per domain; that is the part that should be
bought once. Domain review surfaces that remain (claim curation,
storyboard editing) can be thin views over versioned artifacts, or
service-workflow web apps (R6) launched from the graph.

### 2.4 Feature engineering narrative features

This is where the workflow form genuinely beats both poles:

- A feature is a **transition with a contract**:
  `features(entity, window, as_of) -> FeatureRow`, `requires` point-in-time
  discipline (`known_at <= as_of`), `ensures` schema + absence flags.
- New feature ideas are drafted by an agent_task, dry-run against pinned
  history, compared (exact for deterministic aggregation), and only then
  published as a revision — enhancement/mining (R3) proposes them from
  repeated manual analysis in chat history.
- Ablation (TA+macro vs +narrative) is itself a workflow: same skeleton,
  feature set as parameter, verdict token feeding the thesis-video beat.
  `could_not_run` remains a correct, first-class outcome.
- Precision measurement: human-reviewed claim sample as a gate transition;
  extraction changes must pass it before publish. This closes doc 65's
  "precision never measured" gap procedurally.

## 3. Demo plan: one chat history → RSI proof

Goal: prove/demo RSI, not produce a channel. One real commentary run,
done conversationally first, then compressed.

### Phase 0 — one chat history (LI, Mac; L3/L5 evidence)

In RAXOR chat with the existing skills available as tools/handlers, run
one episode end to end, deliberately in one conversation:

1. Preflight + select fresh episode (used-episodes ledger consulted).
2. Fetch transcript (ASR handler or authenticated fetch; credentials via
   secret_ref only, login manual).
3. Extract claims/entities with spans; LLM review; commentary script in
   declared style/tone (parameters, not prose buried in skill).
4. `slides.json` beats → visual plan → TTS with timing/pauses → scenes/
   cover → stitch MP4 → QA report.
5. Publish pack prepared; YouTube upload only with LI approval; WeChat
   manual/approved step, not autonomous.

Record: chat history is the trace; artifacts pinned (source, transcript
hash, slides, audio, MP4 hash, QA).

### Phase 1 — conversion (VM-verifiable, fake handlers)

- Convert the prompt unit to a workflow proposal; expect skeleton ≈
  preflight → select → fetch/ASR → extract → review → script → beats →
  visual-plan → TTS → render → QA → publish-pack, with agent_task leaves
  for selection judgement, claim review, script writing, visual planning;
  deterministic handlers for fetch, ASR, TTS, render, stitch, QA checks.
- Static analysis gate: reachability, deadlock, guard/effect checks
  (e.g. publish transition unreachable without QA-pass token and
  approval guard).
- Autonomous verify: dry-run with pinned Phase-0 input; deterministic
  stages exact-compared (slides schema, timing, QA), agent stages
  fuzzy-judged; mocked external effects (upload) block autonomous
  publish, as designed.
- Publish revision 1 with equivalence evidence in provenance.

### Phase 2 — reuse + enhancement (the RSI claim)

- `/r[commentary](topic=..., style=..., tone=...)` second episode,
  different source. Measure: human interventions, stage failures,
  time vs Phase 0.
- Inject one deliberate change (new TTS engine or new visual feature,
  e.g. claim scorecard slide): enhancement proposal → dry-run on pinned
  beats → publish revision 2. This demos feature integration without
  UI work.
- Mining: show one repeated manual pattern from history proposed as a
  handler (e.g. source-ratio check, disclosure insertion).

### Phase 3 — feature-engineering slice (optional, fina-facing)

- Add `extract_claims_typed` + `entity_features` transitions emitting
  point-in-time feature rows for the episode's entities; run ablation
  stub or `could_not_run` honestly if data insufficient. Demo value is
  the contract + gate, not a signal claim.

### Success criteria (sincere)

- Skeleton ≤ ~15 transitions for a trace of hundreds of nodes
  (compression demonstrated, diagram at phase level readable).
- Deterministic stages reproduce Phase-0 artifacts exactly on pinned
  input; agent stages judged ≥ threshold or honestly inconclusive.
- Second episode runs from `/r` with fewer human interventions than
  Phase 0; every intervention is an approval/guard, not re-explaining
  the skill.
- One feature change landed as revision with dry-run evidence, zero
  UI code.
- Publish gates held: no upload without approval, no thesis claim
  without verified-tier evidence.

### Non-goals / honest limits

- Not autonomous WeChat publishing (Playwright + QR + platform rules;
  approval-gated at best). YouTube upload needs LI OAuth (X).
- Commentary/TTS/avatar quality is model/engine quality, not RSI;
  RAXOR evidences process, not taste.
- Authenticated transcript fetch remains manual-login friction.
- Claim extraction precision needs a human-reviewed sample (L5);
  without it, feature rows are labelled unmeasured.
- DSL surface (contracts as text, Petri as IR) is proposed, not built;
  demo can run on current JSON IR + inspector, DSL would make the
  skeleton reviewable as text diff. CORBA lesson applies: DSL optional,
  IR + SDKs remain the contract.

## 4. Sincere verdict

Manageable as a staged demo with honest gates — and a better RSI test
than a dashboard build, because the pipeline repeats, stages are
contractable, and both predecessor systems (skill prose, deterministic
product) exist to compare against. Not manageable as "one chat, fully
autonomous publish" today, and claiming so would repeat the exact
overclaim pattern the test profile exists to prevent.

The strongest demo moment is not the video. It is Phase 2: a feature
that would have cost schema+engine+UI in NIP, or another thousand lines
of skill prose in rehab-video-maker, landing as one contracted
transition with dry-run evidence — and the claim/entity store still
being maintainable by a human afterwards.
