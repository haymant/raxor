# Federated marketplace (RSI R7)

Status: **VM-green / awaiting L5** (one real external package).
Discovery over owner-added index sources, provenance display,
search/filter, refresh/cache, and install handoff to the R5
grant review are implemented and VM-tested against local bare
git repos, a local index file, and a local http index. There is
**no central hosting** and none is needed: X7 applies only if
LI ever wants a central marketplace host. R7 is not green until
L5 evidence exists (docs/TEST-PROFILE.md), and install
enforcement still inherits the R4 L4 sandbox escape gate via R5.

## Model: federated indexes, bundle-verified provenance

Anyone can publish packages by putting R5 signed bundles
(docs/PACKAGES.md) next to a static index JSON in a git repo, a
directory, or on any static http(s) host. The owner adds the
sources they choose; RAXOR fetches and caches them. The index
is *untrusted discovery metadata*: at refresh, every referenced
bundle is fetched, validated under the R5 rules, and the
index's claims (name, version, digest, signer fingerprint) are
cross-checked against the bundle. Provenance shown in the UI —
signer, fingerprint, digest, declared capabilities — comes
from the signed bundle, never from index claims alone. A
mismatched entry is listed with its errors and is not
installable.

## Index format (`raxor.marketplace-index.v1`)

```json
{
  "schema": "raxor.marketplace-index.v1",
  "name": "Example index",
  "description": "…",
  "generated_at": "2026-12-26T00:00:00Z",
  "packages": [
    {
      "name": "com.example.greet",
      "version": "1.0.0",
      "description": "greeting pack",
      "author": "alice",
      "tags": ["greeting", "demo"],
      "homepage": "https://…",
      "license": "MIT",
      "digest": "<sha256 of the bundle, optional cross-check>",
      "signer_fingerprint": "<16 hex, optional cross-check>",
      "bundle": { "path": "packages/greet-1.0.0.json" }
    }
  ]
}
```

`bundle` sets exactly one of:

- `path` — relative path next to the index: in the same git
  repo at the same ref, beside the index file, or resolved
  against the index URL. `..`/absolute/backslash paths are
  refused, and file bundles must resolve inside the index
  directory (symlinks included).
- `url` — absolute http(s) URL of the bundle JSON.
- `bundle` — the bundle JSON inline in the index.

Caps: index ≤ 8 MiB, ≤ 500 entries, bundle ≤ 4 MiB (R5 cap).
Duplicate name+version entries in one index are flagged. The
same package from several sources (or several versions from
one) lists separately with its source provenance — federation
means no global name registry and no deduplication theatre.

## Sources

`POST /api/v1/marketplace/sources {name?, kind, location, ref?,
index_path?, refresh?}` (approve scope; reads are read scope):

- `git` — location is a local path (including a **bare repo**),
  `file://`, or a remote git URL (https/ssh/git; `ext::`/`fd::`
  refused, same validation as the handler registry). The repo
  is bare-cloned into `lake/marketplace/<source-id>.git`;
  refresh fetches heads+tags and reads `index_path` (default
  `raxor-index.json`) at `ref` (branch/tag/commit, default
  HEAD) via `git show` — no checkout, nothing executes.
- `file` — location is an index file or a directory containing
  `index_path`; bundle paths resolve beside it, contained.
- `http` — location is the index URL (http/https, no embedded
  credentials; 20 s timeout, ≤5 redirects, size caps). Bundle
  `path`s resolve against the index URL.

Adding a source refreshes it immediately (unless
`refresh: false`); a refresh failure still creates the source
with `status: "error"` and `last_error` so it can be fixed and
retried. `POST /sources/{id}/refresh`, `POST /marketplace/refresh`
(all enabled), `PATCH /sources/{id} {enabled}`, and
`DELETE /sources/{id}` (drops cache + clone; installed
packages are untouched) complete the surface.

## Refresh, cache, staleness

Refresh replaces the source's cached entries
(`marketplace_entries`, migration 0026) with bundle-verified
provenance: digest, signer + public key + fingerprint,
signature status, trust label, declared capabilities +
requested grants, contents list, validation/cross-check
errors, and `installable` (no errors + valid signature).
Entry ids are stable across refreshes
(`mkt-<hash(source,name,version)>`).

A failed refresh (unreachable repo, missing index, fatal index
parse error) **keeps the previous cache** and records the
error on the source — discovery is labelled stale, never
silently emptied. Entries/sources older than
`RAXOR_MARKETPLACE_CACHE_TTL_SECS` (default 3600) carry
`stale: true`; refresh is always explicit (no background
fetching, no auto-update).

## Discovery + trust labels

`GET /api/v1/marketplace/entries?q=&tag=&effect=&network=&
workspace=&trust=&installable=&source_id=&sort=name|version`
searches the cache (text over name/description/author/tags;
declared effect class; declared network/workspace reach; trust
label; installable-only). Each entry shows its source
(name/kind/location/ref/commit), signer + fingerprint, digest,
declared effects summary, contents, errors, staleness, and the
install relation (`not_installed`, `installed_same`,
`update_available`, `installed_newer`,
`installed_different_digest`).

Trust labels (relative to this server's signing key, R5/X6):

- `signed_local_key` — valid signature from this server's key.
- `signed_unknown_signer` — valid signature, unknown signer:
  verify the fingerprint out of band; approval is the owner's
  explicit TOFU decision. There is still no signer trust store
  (X6 future work, Sigstore/keyless behind the same format).
- `unsigned` / `invalid_signature` — listed for discovery,
  **install refused** by the R5 review.

## Install handoff (never auto-install)

Discovery, refresh, and preview install nothing.
`POST /api/v1/marketplace/entries/{id}/preview` returns the
cached bundle plus the exact R5 grant-review preview (declared
vs derived capabilities, requested grants, signer provenance,
install relation) and the marketplace source provenance. The
Marketplace dialog renders that review with grant checkboxes;
approve/deny calls `POST /api/v1/packages/install` (or
`/packages/{id}/update` for an update), which re-validates the
bundle, signature, and grant subset from scratch — the cache
is never trusted at install time. Updates surface as
`update_available` after a refresh; nothing auto-updates.

## API summary

| Endpoint | Scope | Purpose |
|---|---|---|
| `GET /marketplace/sources` | read | sources + refresh status/stale |
| `POST /marketplace/sources` | approve | add source (+refresh) |
| `PATCH /marketplace/sources/{id}` | approve | enable/disable |
| `DELETE /marketplace/sources/{id}` | approve | remove source + cache |
| `POST /marketplace/sources/{id}/refresh` | approve | refresh one |
| `POST /marketplace/refresh` | approve | refresh all enabled |
| `GET /marketplace/entries?…` | read | discovery search/filter |
| `GET /marketplace/entries/{id}` | read | entry provenance |
| `POST /marketplace/entries/{id}/preview` | approve | R5 handoff (no writes) |

OpenAPI documents these paths; migration 0026 ships sqlite +
postgres parity by construction (Postgres not live-tested, L6).

## Evidence split

- **V (VM, done)**: index parse/validation, path containment,
  trust labels, cross-checks, filter matching
  (`cargo test -p raxor-workflow marketplace::`); source
  validation/staleness units (`cargo test -p raxor-server --lib
  marketplace::`); bare-git + file + http acceptance —
  refresh/cache, search/filter, provenance, preview-no-install,
  install/update via grant review, unsigned/digest-mismatch/
  escape entries not installable, refresh-failure cache
  retention, approve-scope gate
  (`cargo test -p raxor-server --test marketplace_r7`); JS
  summaries (`marketplace.test.ts`); Playwright
  discovery→preview→install over a bare git repo
  (`e2e/browser/marketplace-r7.spec.ts`).
- **L5 (owed)**: one real external package — add a real
  third-party (or LI-published remote) index source, discover,
  verify the signer fingerprint out of band, install through
  the grant review, run it. VERIFY.md R7 has the paste-back.
- **X7 (only if centralised)**: central marketplace hosting —
  deliberately not built; federated sources need no account,
  no hosting, and no new trust root.
