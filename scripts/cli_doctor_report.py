#!/usr/bin/env python3
"""Read one `claude -p --output-format json` reply and say whether it worked.

Exists as a file rather than a `python3 -c` one-liner so `just cli-doctor`
stays readable, and so the "not logged in" case gets a useful sentence: the
CLI exits non-zero with that message in its JSON and nothing on stderr, so
anyone reading a raw exit code learns nothing.
"""

import json
import sys

raw = sys.stdin.read()
try:
    reply = json.loads(raw)
except json.JSONDecodeError:
    print(f"not JSON, so the command did not get as far as answering:\n  {raw[:300]}")
    sys.exit(1)

result = str(reply.get("result", ""))
if reply.get("is_error"):
    print(f"FAILED: {result[:200]}")
    if "logged in" in result.lower():
        print("  run `claude login`, then try again")
    sys.exit(1)

usage = reply.get("usage", {})
print(
    f"ok: {result[:60]!r} "
    f"({usage.get('output_tokens', 0)} output tokens, "
    f"${reply.get('total_cost_usd', 0):.4f})"
)
