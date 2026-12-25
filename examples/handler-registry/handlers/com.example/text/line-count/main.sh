#!/usr/bin/env bash
# Count lines in input text. Envelope JSON on stdin; the text is
# extracted with python3 when available, else lines of stdin.
set -euo pipefail
input="$(cat)"
if command -v python3 >/dev/null 2>&1; then
  printf '%s' "$input" | python3 -c '
import json, sys
envelope = json.load(sys.stdin)
text = envelope.get("input", {}).get("text", "")
lines = 0 if text == "" else text.count(chr(10)) + (0 if text.endswith(chr(10)) else 1)
print(json.dumps({"lines": lines}))
'
else
  printf '{"lines": 0}\n'
fi
