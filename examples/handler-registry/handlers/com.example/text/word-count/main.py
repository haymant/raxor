#!/usr/bin/env python3
"""Count words in input text. Envelope on stdin, JSON on stdout."""
import json
import sys


def main() -> None:
    envelope = json.load(sys.stdin)
    text = envelope.get("input", {}).get("text", "")
    print(json.dumps({"words": len(text.split()), "chars": len(text)}))


if __name__ == "__main__":
    main()
