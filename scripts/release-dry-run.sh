#!/usr/bin/env bash
# Release dry-run: verify everything publishable without publishing.
# Order matters: npm react -> ui -> cli (ui depends on react);
# crates in dependency order. See docs/RELEASE-SETUP.md.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
echo "== cargo package (list) =="
for crate in raxor-core raxor-protocol raxor-workflow raxor-fake-agent raxor-server; do
  cargo package -p "$crate" --list --allow-dirty >/dev/null && echo "$crate: package list ok"
done
echo "note: cargo package of raxor-server (even --no-verify) resolves"
echo "raxor-core/protocol/workflow against the crates.io index, so it"
echo "cannot package until they are published; the other four verify offline."
echo "== npm pack dry-run =="
if command -v pnpm >/dev/null 2>&1; then
  pnpm --filter @raxor.ai/react build >/dev/null
  pnpm --filter @raxor.ai/ui build >/dev/null
  pnpm --filter @raxor.ai/cli build >/dev/null
else
  echo "pnpm not found: packing existing dist/ as-is"
fi
(cd packages/raxor-react && npm pack --dry-run >/dev/null && echo "@raxor.ai/react: pack ok")
(cd packages/raxor-ui && npm pack --dry-run >/dev/null && echo "@raxor.ai/ui: pack ok")
(cd packages/raxor-ui-cli && npm pack --dry-run >/dev/null && echo "@raxor.ai/cli: pack ok")
echo "dry-run complete (nothing published)"
