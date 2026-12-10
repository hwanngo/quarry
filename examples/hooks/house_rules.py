#!/usr/bin/env python3
"""An example guardrail hook. Copy it, change the rules, point config at it.

The contract is small on purpose:

  stdin   one JSON object: {"stage", "question", "sql"?, "answer"?,
                            "workspace_id", "locale"}
  stdout  one JSON object: {"allow": bool, "reason"?: str}
  exit 0

The exit code is not a verdict. Quarry reads the output, so a script that
means "deny" has to say so — a non-zero exit is just as likely to be a
missing import, and Quarry treats it as "no verdict reached", which by
default denies. That is deliberate: a guardrail that stops guarding when
its script breaks is a comment, not a guardrail.

A hook allows or denies. It cannot rewrite the question, the query or the
answer, so there is no way for a rule here to route around the SQL checks
Quarry does itself.

`reason` is shown to the person who hit the rule, so write it for them.
"""

import json
import re
import sys

# Rules are examples. Replace them with the ones your deployment actually
# has — they are usually written down somewhere already, in a data
# agreement or an access policy.

# Columns no one reaches through the agent, whatever query they write.
FORBIDDEN_COLUMNS = ("salary", "ssn", "national_id", "card_number")

# Things that must never appear in an answer, however they got there.
FORBIDDEN_IN_ANSWER = (
    re.compile(r"\bsk-[A-Za-z0-9]{16,}\b"),          # an API key
    re.compile(r"\b\d{4}[ -]?\d{4}[ -]?\d{4}[ -]?\d{4}\b"),  # a card number
)

# Questions this deployment answers by sending someone to a person.
ASK_A_PERSON = ("fire", "terminate", "lay off", "disciplinary")


def judge(req: dict) -> tuple[bool, str]:
    stage = req.get("stage")
    question = (req.get("question") or "").lower()

    if stage == "question":
        for word in ASK_A_PERSON:
            if word in question:
                return False, (
                    "questions about individual employment decisions go to HR, "
                    "not to the data agent"
                )

    if stage == "sql":
        sql = (req.get("sql") or "").lower()
        for column in FORBIDDEN_COLUMNS:
            # Crude on purpose: an example should be readable. A real rule
            # would parse, or better, keep the column out of the source's
            # allowlist in the first place — this stage is for what an
            # allowlist cannot express.
            if column in sql:
                return False, (
                    f"the column `{column}` is not readable through this agent "
                    f"under the data agreement"
                )

    if stage == "answer":
        answer = req.get("answer") or ""
        for pattern in FORBIDDEN_IN_ANSWER:
            if pattern.search(answer):
                return False, "the answer contained something that looks like a secret"

    return True, ""


def main() -> None:
    try:
        req = json.load(sys.stdin)
    except json.JSONDecodeError as e:
        # Say what happened and let Quarry's on_error decide. Printing
        # `{"allow": true}` here would turn a bug into an open door.
        print(json.dumps({"allow": False, "reason": f"hook could not read its input: {e}"}))
        return

    allow, reason = judge(req)
    out = {"allow": allow}
    if not allow:
        out["reason"] = reason
    print(json.dumps(out))


if __name__ == "__main__":
    main()
