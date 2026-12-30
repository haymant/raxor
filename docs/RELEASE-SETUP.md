# Release setup checklist (LI external steps, E1–E5)

Prepared/verified 2026-12-24. Nothing here blocks local development;
each item gates only its publish/deploy path. Nothing below has been
pushed, published, signed, or deployed from the build VM, and no
tokens were used. Never paste tokens in chat — enter them only in
the registry/GitHub secret UIs named below.

Preflight (safe, publishes nothing): `pnpm release:dry-run`
(`scripts/release-dry-run.sh`) — `cargo package --list` for all five
crates and `npm pack --dry-run` for `@raxor.ai/react`,
`@raxor.ai/ui`, `@raxor.ai/cli` in that order. Verified 2026-12-24:
all pass; full offline `cargo package` verification also passes for
raxor-core/protocol/workflow/fake-agent, while raxor-server cannot
package at all yet (even `--no-verify`): packaging resolves its
internal dependencies against the crates.io index, so it needs
raxor-core/protocol/workflow published first. Push `main` (and later the release tag) to
`haymant/raxor` before running any tag workflow.

## E1 — npm first publish (`@raxor.ai/react` → `@raxor.ai/ui` → `@raxor.ai/cli`)

Trusted publishing (OIDC) can only be configured on a package that
already exists, so the first publish of each package is manual with
LI's npm auth; `publish-npm.yml` handles every release after that.

1. `npm login` as an owner of the `raxor.ai` org (2FA on);
   `npm whoami` to confirm.
2. From a clean checkout of the release commit:
   `pnpm install --frozen-lockfile`, then build in order
   `pnpm --filter @raxor.ai/react build`,
   `pnpm --filter @raxor.ai/ui build`,
   `pnpm --filter @raxor.ai/cli build`.
3. First-publish manually **in order react → ui → cli**, from each
   package dir (`packages/raxor-react`, `packages/raxor-ui`,
   `packages/raxor-ui-cli`):
   `pnpm publish --access public --no-git-checks`.
   Use `pnpm publish`, not `npm publish`: pnpm rewrites
   `@raxor.ai/ui`'s `workspace:*` dependency on `@raxor.ai/react`
   to the release version; plain npm would ship `workspace:*`
   verbatim and consumers could not install it.
4. On npmjs.com, for **each** of the three packages: Settings →
   Trusted Publisher → GitHub Actions, organization/user `haymant`,
   repository `raxor`, workflow filename `publish-npm.yml`, and
   allow the `npm publish` action. No `NPM_TOKEN` secret is needed
   or wanted after this.
5. The manual publish consumed version `0.1.0`, so bump all three
   package versions together, commit, push, and tag `vX.Y.Z`:
   `publish-npm.yml` then publishes react → ui → cli via OIDC with
   provenance (`pnpm publish --provenance --access public
   --no-git-checks`, `id-token: write`, Node 24).
6. Smoke: clean-room `npm i @raxor.ai/ui` + import `<RaxorChat/>`;
   `npx @raxor.ai/cli --help`.

## E2 — crates.io first publish

Same chicken-and-egg: a crate must exist before a trusted publisher
can be configured, so the first publish of each crate uses a
short-lived LI API token; `publish-crates.yml` handles the rest.

1. Log in to crates.io (GitHub), verify email, create an API token
   with the `publish-new` scope; `cargo login` with it locally.
2. Publish manually in dependency order, waiting for the index to
   pick each crate up before its dependents:
   `cargo publish -p raxor-core --locked`,
   `cargo publish -p raxor-protocol --locked`,
   `cargo publish -p raxor-workflow --locked`,
   `cargo publish -p raxor-fake-agent --locked`,
   `cargo publish -p raxor-server --locked`.
   (`raxor-server`'s internal deps carry `version = "0.1.0"`
   alongside `path`, so packaging resolves them from crates.io.)
3. On crates.io, for **each** crate: Settings → Trusted Publishing
   → GitHub, repository owner `haymant`, repository `raxor`,
   workflow filename `publish-crates.yml`, environment empty.
4. Revoke the bootstrap API token.
5. The manual publish consumed `0.1.0`: bump `workspace.package`
   version in the root `Cargo.toml` (and the internal-dep version
   pins in `crates/raxor-server/Cargo.toml`), commit, push, tag
   `vX.Y.Z`. `publish-crates.yml` publishes in the same dependency
   order via `rust-lang/crates-io-auth-action` OIDC and fails fast
   on the first error (a partial publish means: fix, bump, re-tag —
   already-published versions cannot be re-uploaded).
6. Smoke: `cargo add raxor-server` in a scratch project; docs.rs
   builds for each crate.

## E3 — Tauri macOS build / sign / notarize

Scaffold (`apps/raxor-desktop`, Tauri v2, sidecar `raxor-server`)
and `.github/workflows/macos.yml` exist; today that workflow only
produces an **unsigned draft** release. For a signed build:

1. Apple Developer Program membership; create a Developer ID
   Application certificate and an app-specific password for
   notarization.
2. Add repo secrets: `APPLE_CERTIFICATE` (base64 `.p12`),
   `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`
   (`Developer ID Application: … (TEAMID)`), `APPLE_ID`,
   `APPLE_PASSWORD` (app-specific), `APPLE_TEAM_ID`.
3. Map those secrets into the `tauri-action` step `env:` in
   `macos.yml` (they are deliberately not mapped while unset, so
   the unsigned-draft path stays clean).
4. Run `macos.yml` (`workflow_dispatch` or push a `v*` tag) on the
   macOS runner; it builds the sidecar, then the app/dmg.
5. Verify on a Mac: `codesign --verify --deep --strict` and
   `spctl -a -t exec` on the `.app`, notarization ticket stapled,
   app launches, sidecar server starts, chat connects.

## E4 — Remote ACP live verification (Dev Tunnel)

remote-ws/remote-http are implemented against the fake agent; live
compatibility is unverified. The gated `live-acp.yml` workflow runs
`cargo test -p raxor-server --test live_acp -- --ignored`, whose
tests are currently **stubs**: they assert `ACP_TUNNEL_TOKEN` /
`RAXOR_REMOTE_ACP_URL` are set (and, for the stdio test, that
`copilot` exists) — they do not yet drive a live session.

1. On LI's Mac: authenticate Copilot CLI (`copilot --acp --stdio`
   works locally), expose the ACP endpoint via Dev Tunnel.
2. Set repo secrets `ACP_TUNNEL_TOKEN` and `RAXOR_REMOTE_ACP_URL`
   (the tunnel URL). Never paste the token in chat.
3. Dispatch `live-acp.yml` — green today only proves the secrets
   reach the runner.
4. Remaining code+run step once the tunnel exists: implement the
   live drive in `live_acp.rs` (initialize → session/new → prompt →
   streamed updates → cancel, plus elicitation if the real agent
   emits it) and run it green against the tunnel. Until then E4 is
   not verified, only prepared.

## E5 — Vercel static deployment

Static SPA only (`apps/raxor-ui` dist); `raxor-server` never runs
on Vercel. `vercel.yml` skips cleanly while secrets are unset.

1. Create a Vercel project for the static UI.
2. Set repo secrets `VERCEL_TOKEN`, `VERCEL_ORG_ID`,
   `VERCEL_PROJECT_ID`, and repo **variable** `VITE_RAXOR_SERVER`
   to a reachable HTTPS `raxor-server` URL (baked into the static
   build; without it the UI defaults to `http://127.0.0.1:8787`
   and the user can override it in the connection dialog).
3. On that server set `RAXOR_SERVER_PUBLIC_ORIGIN` to the deployed
   Vercel origin (exact origin, comma-separated if several) so CORS
   allows the UI; auth/API keys as usual.
4. Push to `main` (paths: `apps/raxor-ui/**`, `packages/raxor-ui/**`,
   `packages/raxor-react/**`) or dispatch `vercel.yml` manually.
   It builds `@raxor.ai/react` → `@raxor.ai/ui` → `@raxor/ui-app`
   and deploys `apps/raxor-ui/dist` with `vercel deploy --prod`.
5. Verify: deployed UI loads, connects to the server, chat streams;
   confirm no server code is in the deployment.

## E6 — Android APK (CI)

`.github/workflows/android.yml` (pattern studied from
fina-builder's android workflow, adapted to pnpm/workspace):
dispatch with no tag for a workflow artifact, dispatch with
`tag=vX.Y.Z` (optionally `publish=true`) to attach split-per-ABI
APKs to that release, or push a `v*` tag. The Android build
drops the `raxor-server` sidecar (`externalBin` override; no
host shell on Android) — the APK is a thin client that connects
to a remote `raxor-server`. APKs are signed with a disposable
CI key: preview/sideload only, not Play/production signing.
Production signing needs a persistent keystore in repo secrets
and a signing step change.
