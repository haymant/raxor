# Packages (RSI R5)

Status: **VM-green / awaiting R4 L4 + X6**. Format, signing,
install grant review, update/remove, provenance, and runtime
grant enforcement are implemented and VM-tested. Two things are
explicitly not claimed: (1) OS-level sandbox enforcement of a
package handler's declared reach inherits the R4 escape gate
(BLOCKED-ON-MAC, L4 — docs/SANDBOX.md, VERIFY.md R4); until it
passes, a granted `network`/`workspace:write` capability is
bounded by the grant check + approval gates, not by a proven
Seatbelt/bwrap confinement. (2) Signing-key custody (X6) uses
the **local-key default** below; Sigstore/keyless signing and a
signer trust store are future work behind the same bundle
format. R5 is not green until L4 evidence exists and LI
confirms X6 (docs/TEST-PROFILE.md).

## Bundle format (`raxor.package.v1`)

One JSON document (≤4 MiB):

```json
{
  "schema": "raxor.package.v1",
  "manifest": {
    "name": "com.example.greet",
    "version": "1.0.0",
    "description": "…",
    "author": "…",
    "created_at": "…",
    "capabilities": {
      "effect_classes": ["pure"],
      "network": false,
      "workspace": "none",
      "env": [],
      "mutating": false,
      "agent_task": false,
      "secret_refs": []
    },
    "contents": [
      {"kind": "workflow_template", "key": "Greet",
       "content_hash": "<sha256 of canonical item JSON>"}
    ],
    "provenance": { "…": "exporter-supplied, signed, display-only" }
  },
  "contents": {
    "templates": [{"name": "…", "description": "…",
                   "definition": { "…workflow template…" }}],
    "handlers":  [{"spec": {"…handler.toml spec…"},
                   "source": "…", "handler_toml": "…",
                   "readme": "…"}],
    "skills":    [{"name": "…", "description": "…", "body": "…"}],
    "prompts":   [{"title": "…", "body": "…"}]
  },
  "signature": {
    "algorithm": "ed25519",
    "public_key": "<hex>",
    "signer": "…",
    "signed_at": "…",
    "signature": "<hex>"
  }
}
```

- **Content hashes**: every item's sha256 over canonical JSON
  (sorted keys) is listed in `manifest.contents`, which must
  list exactly the bundled items — no smuggled or missing
  entries. Caps: 32 templates, 64 handlers/skills/prompts,
  handler source/toml and skill/prompt bodies under the existing
  registry caps.
- **Digest**: sha256 over canonical `{schema, manifest,
  contents}` (signature excluded). The digest is the package
  identity: handler entries are pinned at it, updates compare
  it, provenance displays it.
- **Signature**: ed25519 over `raxor.package.v1\n<digest>`.
  Verification recomputes the digest, so tampering with the
  manifest or any content invalidates it. Install requires a
  valid signature; unsigned bundles are refused.
- **Self-contained**: templates validate against builtin +
  bundled handlers only. Bundled template pins carry the
  placeholder registry `package`; install rewrites registry +
  commit to the package handler repo + bundle digest (source
  hash unchanged). A handler's `spec` must exactly match what
  its `handler.toml` declares at its path.
- **Capability manifest**: the declared maximum reach — effect
  classes, network, workspace (`none|read|write`), env var
  names, mutating, agent-task dispatch, secret-reference
  parameter names. Validation derives the capabilities the
  contents actually need (handler permissions, builtin/agent
  transitions, secret-ref params) and **rejects an
  under-declaring manifest**, so the review cannot be theatre.

## Signing-key custody (X6 local-key default)

- `RAXOR_PACKAGE_SIGNING_KEY_REF=env:NAME` — secret reference;
  the named env var holds the 64-hex ed25519 seed. Never logged,
  never returned by any endpoint.
- Otherwise `lake/keys/package-signing.ed25519` (hex seed,
  mode 0600), generated on first export or via
  `POST /api/v1/packages/signing-key/generate`, which refuses
  to overwrite an existing key. Rotation is a future deliberate
  flow; old bundles keep verifying against the public key
  embedded in each bundle.
- `GET /api/v1/packages/signing-key` exposes only the public
  key + fingerprint (sha256 of the public key, 16 hex chars).
- Preview labels the signer `local_key` when the bundle's
  fingerprint matches this server's key, else
  `unknown_signer`. There is no trust store yet: an unknown
  signer is shown, not silently trusted, and approval is the
  owner's explicit decision (TOFU by review). Sigstore/keyless
  attestation would replace the custody, not the format.

## Install = grant review

`POST /api/v1/packages/preview {bundle}` (no writes) returns
declared vs derived capabilities, requested grants
(`effect:<class>`, `network`, `workspace:read|write`,
`env:<NAME>`, `mutating`, `agent_task`, `secret_ref:<name>`),
signature status + signer provenance, content list, and the
relation to any existing install (`new|same|update|downgrade|
reinstall|version_conflict`).

`POST /api/v1/packages/install {bundle, decision,
granted_capabilities?}`:

- **deny** installs nothing and records the denial (denying an
  update keeps the installed version untouched).
- **approve** requires a valid signature and
  `granted_capabilities ⊆ declared` (default: all declared).
  Granting beyond the signed manifest is refused — the
  exceed-effects gate at review time. Effect classes are
  ordered (external ⊇ local ⊇ pure) and `workspace:write`
  covers `workspace:read`; everything else is exact.
- Materialisation: handlers land in `handler_entries` under a
  per-package repo (`pkg-<hash>`, status active,
  `current_commit` = bundle digest); templates become owner
  templates with a published revision (R2 analysis gate
  applies) whose provenance records the package; prompts land
  in `saved_prompts`; skills in `package_skills`. Approved
  grants are mirrored into `capability_grants`
  (`package:<grant>`, target = package name) for visibility;
  `package_installs.granted_json` is the enforcement source.
- Same name + version + digest re-approve is idempotent (and
  can change the granted subset); same version with a different
  digest is a 409 — versions are immutable, bump to update.
  Installing an older version is allowed as an explicit
  rollback through the same review (preview relation
  `downgrade`).

`POST /api/v1/packages/{id}/update` is the same review bound to
an existing install (name must match): contents are updated in
place (new template revision, prompt/skill bodies), contents
dropped from the new version are retired (template archived,
prompt/skill deleted), and provenance history appends.
`DELETE /api/v1/packages/{id}` removes: templates archived,
prompts/skills deleted, handler repo archived, grants revoked,
row kept with status `removed` for provenance. Pinned handler
entries are retained for historical revisions, but runtime
enforcement refuses removed/denied packages.
`GET /api/v1/packages[/{id}]` shows provenance (signer,
fingerprint, digest, declared/granted, contents, history);
`GET /api/v1/packages/{id}/export` returns the stored bundle.
`POST /api/v1/packages/export {name, version, template_ids?,
handler_keys?, prompt_ids?, skill_ids?, skills?}` gathers published
templates (bundling their pinned handlers), current handlers,
saved prompts, and inline skills, derives the manifest, and
signs with the local key. All non-GET package endpoints need
the `approve` scope.

## Runtime enforcement (cannot exceed declared effects)

Before every transition of a package-installed revision (and
for pinned package handlers), the server checks: the package
is still `installed`, and the transition's needed capabilities
(handler spec permissions, or builtin/agent derivation) are
covered by the granted subset. Failure is a typed
`package_grant_denied` transition failure naming the missing
capabilities — e.g. installing with `network` withheld makes
the network handler refuse at runtime, not silently run.
Granted network/workspace still pass through the R4 sandbox
executor policy (`RAXOR_SANDBOX_NETWORK=deny|declared|allow`,
filesystem allowlists, quotas) and the existing mutating/
workspace-write/external approval gates; the grant is the
ceiling above those, never a bypass. What VM tests prove is
the grant algebra + refusal paths; whether Seatbelt actually
confines a granted handler is the R4 L4 gate.

## Evidence split

- **V (VM, done)**: bundle build/validate/sign/verify, tamper
  and under-declaration rejection, grant algebra
  (`cargo test -p raxor-workflow package::`); export/preview/
  install/deny/update/remove, excess-grant rejection,
  subset-grant runtime denial, key custody
  (`cargo test -p raxor-server --test package_r5`); JS
  summaries (`packages.test.ts`); Playwright install flow incl.
  tamper + excess rejection (`e2e/browser/packages-r5.spec.ts`).
  Migration 0024 sqlite+postgres parity by construction.
- **L4 (owed)**: R4 sandbox escape gate — package handler
  confinement evidence inherits it.
- **X6 (LI decision)**: local key (implemented default) vs
  Sigstore/keyless custody + signer trust policy.
