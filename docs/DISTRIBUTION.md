# Distribution setup — single binary, declarative registry

One Rust binary, one command to start, one declarative config to
register skills / handlers (tools) / MCP apps / workflows from
git repos. Implemented in `crates/raxor-server/src/distribution.rs`
(core service shared by CLI + HTTP API + UI card).

## Start (one command)

```bash
# build once (UI first so it embeds into the binary):
pnpm install
pnpm --filter @raxor/ui-app build
cargo build --release -p raxor-server   # produces target/release/raxor
                                        # (and raxor-server, same binary)

target/release/raxor --proxy --opencode --copilot --port 8787
# open http://127.0.0.1:8787 — UI + API + ACP/LLM proxy, same origin.
# Bootstrap API key: .raxor-lake/bootstrap-api-key.txt (first run).
```

Embedding: `crates/raxor-server/build.rs` walks
`apps/raxor-ui/dist` (or `$RAXOR_EMBED_UI_DIR`) at build time and
generates an `include_bytes!` table — no `include_dir`/`rust-embed`
dependency (neither is in `Cargo.lock` or the offline cargo
cache). If the dist dir is absent at build time the binary is
API-only and says so at startup; `$RAXOR_UI_DIR` still overrides
at runtime (Docker/PaaS). Rebuild the UI, then rebuild the binary,
to refresh the embedded UI. The Docker image copies the UI stage
dist into the Rust build so the image binary embeds it too
(`RAXOR_UI_DIR=/app/ui` remains as a runtime override).

## Declarative config `raxor.yaml` / `raxor.json`

```yaml
version: 1
sources:
  - kind: skill            # skill | handler | mcp | workflow | preset
    url: https://github.com/org/skills.git
    ref: main              # branch, tag or commit sha (optional)
    path: packages/skills  # subdir inside the repo (optional)
    trust: review          # review (default) | trusted
  - kind: handler
    url: https://github.com/org/handlers.git
  - kind: mcp
    url: https://github.com/org/my-mcp-app.git
  - kind: workflow
    url: https://github.com/org/workflows.git
# shorthand lists are equivalent:
skills:
  - https://github.com/org/more-skills.git
handlers:
  - url: https://github.com/org/more-handlers.git
    ref: v1.2.0
```

JSON is the same shape. YAML support is a documented subset
(indentation maps, `- ` lists, scalars, quoted strings, comments;
no anchors/flow style) parsed in-tree — there is no `serde_yaml`
in the lockfile. Use JSON for anything richer. See
`examples/raxor.yaml`.

Discovery conventions per kind (inside `path` if given):

| kind | discovered |
|---|---|
| skill | `**/SKILL.md` (name/description from frontmatter, else dir name) |
| handler | existing handler-registry discovery (`handlers/<ns>/<name>/handler.toml`, validated) |
| mcp | existing MCP-apps discovery (`apps/<id>/app.toml`, `app/app.toml`, `mcp-apps.toml`) |
| workflow | `workflows/*.{json,yaml,yml,petri,dsl}`, `**/workflow.{json,yaml,yml,petri}` |
| preset | `presets/*.{json,yaml,yml,toml}` (name from JSON `name`/`id`, else stem) |

Sources may be remote git URLs, local paths (`/path/to/repo`,
`./repo`), or `file:///path/to/repo`. Local sources canonicalise
to an absolute path at registration, so clone/sync fetch from
the local repo with **no network** and no cwd dependence; sync
picks up new local commits as `changed` (pending until confirm,
unless `--confirm`/`trust: trusted`).

**Handler packs:** registering a handler repo
(`--handlers <repo>`, config `kind: handler`, or the UI card)
also discovers the pack's `workflows/`, `presets/`, and MCP
`app/` alongside `handlers/` in the same setup — each entry
parks `pending_review` and confirm pins commit + content hash
(handler entries pin per-handler source hash in the handler
registry). Absent companion dirs are fine.

## CLI

```bash
raxor setup                          # ./raxor.yaml|yml|json, park pending_review
raxor setup raxor.yaml --dry-run     # preview only
raxor setup --config raxor.json --confirm
raxor --setup --skills https://github.com/org/skills.git \
              --handlers https://github.com/org/handlers.git \
              --mcp https://github.com/org/app.git --confirm
raxor setup --handlers /path/to/local/handlers-repo   # or file:///path/...
raxor setup --handlers file:///path/to/handlers-repo --confirm
raxor registry add handler /path/to/local/handlers-repo --confirm
raxor registry sync handler --confirm   # pick up local commits
raxor registry list [--kind skill] [--json]
raxor registry add mcp https://github.com/org/app.git --confirm
raxor registry sync [kind] [name] [--dry-run] [--confirm]
raxor registry confirm|disable|remove <kind> <name>
raxor registry resolve <kind> <name> keep|replace|rename [new_name]
```

Run `setup`/`registry` while the server is stopped (one instance
per lake dir); while it runs, use the UI card / API. The CLI acts
as the `bootstrap` owner so handler repos it creates are visible
to the UI connected with the bootstrap key.

## UI import

Title-bar `…` menu → Library → **Distribution setup**: paste a
git URL + kind (optional ref/subdir) or paste/upload a
`raxor.yaml`/`raxor.json`, **Preview import** (new / changed /
conflict / unchanged / removed with source, commit and content
hash, plus the existing entry for conflicts), then **Apply
(pending review)** or **Apply & confirm**. The registry list
below confirms/disables/removes entries and resolves conflicts
(keep / replace / rename). API: `GET /api/v1/distribution`,
`POST /api/v1/distribution/{preview,apply,sync}`,
`POST /api/v1/distribution/entries/action` (non-GET requires
`approve` scope, like packages).

## Keys, dedupe, conflicts, trust

- Entry key: `kind + name + source_url + commit + content_hash`
  (sha256 of the discovered content; handler/MCP hashes come from
  their existing registries). Store: `$RAXOR_LAKE_DIR/distribution.json`
  (sources + entries); clones cache under
  `$RAXOR_LAKE_DIR/distribution-cache/`.
- Identical content already registered → `unchanged` (dedupe,
  even from a mirror source).
- Same kind+name, same source, new commit/hash → `changed`
  (supersedes in place on apply).
- Same kind+name, different source, different content →
  `conflict`: parked with status `conflict`, existing entry
  untouched. Never a silent overwrite — `--confirm` and
  `trust: trusted` do **not** resolve conflicts. Resolve
  explicitly: `keep` (discard parked), `replace` (activate
  parked, drop superseded — the resolution is the confirmation),
  `rename <new_name>` (parked becomes `pending_review` under the
  new name).
- Entry from a synced source that vanished upstream → `removed`
  on apply (kept for audit, delegate deactivated).
- Nothing activates without confirmation: apply parks
  `pending_review` unless `--confirm` / `confirm: true`, or the
  source declares `trust: trusted` in the operator's own config.
  Activation failure leaves the entry `pending_review` with a
  `delegate_note` — never a false `active`.

## Delegate registries (reuse, not replacement)

- **handler** → existing git handler registry: add (clone +
  discover + pending diff) or sync, then confirm the exact
  pinned commit (`handler_repos`/`handler_entries`). If the
  repo candidate is not the distribution pin (e.g. `ref` is a
  sha behind the branch head), activation fails honestly and the
  entry stays pending. Disabling/removing archives the repo only
  when no other active distribution handler uses it. Note: the
  handler registry activates the whole repo; a `path:` filter
  narrows the distribution entries, not repo activation.
- **mcp** → existing MCP-apps registry (`mcp-apps.json`):
  parked `pending_review` on apply, `active` on confirm, with
  commit + `app.toml` sha256 pinned; disable/remove propagate.
- **skill / workflow / preset** → no pre-existing registry on
  main, so v1 keeps them in `distribution.json` and materialises
  confirmed content to `$RAXOR_LAKE_DIR/skills/<name>/SKILL.md` /
  `$RAXOR_LAKE_DIR/workflows/<name>.<ext>` /
  `$RAXOR_LAKE_DIR/presets/<name>.<ext>` (content capped at
  256 KiB in the store). They are registered/pinned/conflict-
  managed, but not yet consumed by the agent runtime — that
  wiring is future work, stated plainly.

## Not in v1

- No package signing/trust store (see `docs/PACKAGES.md`,
  `docs/MARKETPLACE.md` for the signed-bundle/federation path).
- No auto-update daemon; `registry sync` / UI Sync is explicit.
- Skills/workflows not yet loaded by chat/workflow runtime.
- Concurrent CLI + server writes to `distribution.json` are not
  locked across processes (one-instance-per-lake rule applies).
