# Release setup checklist (LI external steps)
Nothing here blocks local development; each item gates only its publish path.

1. **GitHub**: install/authorize the Muse GitHub App on `haymant/raxor`
   (connector push returned 403 "Resource not accessible by integration"),
   or push the delivered archive/patches from your Mac.
2. **npm**: org `raxor.ai` reserved. Configure trusted publishing (OIDC) for
   `@raxor.ai/react`, `@raxor.ai/ui` (library) and `@raxor.ai/cli` (CLI, `npx @raxor.ai/cli`) -> repo `haymant/raxor`, workflow
   `publish-npm.yml`. No NPM_TOKEN needed after that. Tag `vX.Y.Z` publishes.
3. **crates.io**: claim names raxor-core/protocol/workflow/fake-agent/server;
   configure trusted publishing -> workflow `publish-crates.yml`.
4. **Vercel**: create project for static UI only; set repo secrets
   VERCEL_TOKEN, VERCEL_ORG_ID, VERCEL_PROJECT_ID. Server never on Vercel.
5. **Apple**: Developer ID certificate + notarization credentials as repo
   secrets for signed macOS builds; until then macos workflow makes an
   unsigned draft release.
6. **Live ACP**: Copilot CLI auth on your Mac (`copilot --acp --stdio`);
   Dev Tunnel endpoint + `ACP_TUNNEL_TOKEN`/`RAXOR_REMOTE_ACP_URL` as CI
   secrets for the gated live-acp workflow. Never paste tokens in chat.
