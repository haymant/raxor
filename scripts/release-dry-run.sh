#!/usr/bin/env bash
# Release dry-run: verify everything publishable without publishing.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
echo "== cargo package (list) =="
for crate in raxor-core raxor-protocol raxor-workflow raxor-fake-agent raxor-server; do
  cargo package -p "$crate" --list --allow-dirty >/dev/null && echo "$crate: package ok"
done
echo "== npm pack dry-run =="
(cd packages/raxor-react && npm pack --dry-run >/dev/null && echo "@raxor.ai/react: pack ok")
(cd packages/raxor-ui-cli && npm pack --dry-run >/dev/null && echo "@raxor.ai/ui: pack ok")
echo "dry-run complete (nothing published)"
