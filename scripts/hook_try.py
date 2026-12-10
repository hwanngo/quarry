#!/usr/bin/env python3
"""Run a guardrail hook once, by hand, and say what Quarry would do.

Usage: hook_try.py <script> <question|sql|answer> [subject]

Exits non-zero when the hook does not allow, so this can sit in a
deployment check.
"""

import json
import subprocess
import sys

STAGES = ("question", "sql", "answer")


def payload(stage: str, subject: str) -> dict:
    req = {
        "stage": stage,
        "question": "how many orders are there?",
        "workspace_id": "01a25e56-2009-77ce-9fd1-4b6192fac0ad",
        "locale": "en-US",
    }
    if stage == "question":
        req["question"] = subject or req["question"]
    elif stage == "sql":
        req["sql"] = subject or "SELECT count(*) FROM orders"
    elif stage == "answer":
        req["answer"] = subject or "There are 4,267 orders."
    return req


def main() -> int:
    if len(sys.argv) < 3 or sys.argv[2] not in STAGES:
        print(f"usage: hook_try.py <script> <{'|'.join(STAGES)}> [subject]", file=sys.stderr)
        return 2
    script, stage = sys.argv[1], sys.argv[2]
    subject = sys.argv[3] if len(sys.argv) > 3 else ""

    body = json.dumps(payload(stage, subject))
    print(f"-> {body}")
    try:
        # No shell, and the payload on stdin — the same way Quarry runs it,
        # so this check exercises the real contract.
        done = subprocess.run(
            [script],
            input=body,
            capture_output=True,
            text=True,
            timeout=10,
        )
    except FileNotFoundError:
        print(f"DENIES: {script} could not be started. Is it executable, with a shebang?")
        return 1
    except subprocess.TimeoutExpired:
        print("DENIES: the hook did not finish in 10s. Quarry's own timeout is shorter.")
        return 1

    if done.stderr.strip():
        print(f"   stderr: {done.stderr.strip()[:300]}")
    print(f"<- {done.stdout.strip() or '(nothing)'}")
    print(f"   exit {done.returncode}")

    raw = done.stdout.strip()
    if not raw:
        print("DENIES: the hook printed nothing. Silence is not consent.")
        return 1
    try:
        verdict = json.loads(raw)
    except json.JSONDecodeError as e:
        print(f"DENIES: that is not a verdict ({e})")
        return 1
    if verdict.get("allow") is True:
        print("ALLOWS")
        return 0
    reason = verdict.get("reason")
    print(f"DENIES: {reason or '(no reason, so the user sees a bare refusal)'}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
