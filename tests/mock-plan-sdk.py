#!/usr/bin/env python3
"""Pinned-shape plan-review fixture for the native PTY test.

The question carries Harness's semantic ``intent.kind = "plan-review"``. Its
detail is long enough to require transcript scrolling while the panel stays up.
The root turn stays running until the decision is answered.
"""
import json
import sys

from sdk_script import Session

# A Unicode word and a long identifier split by the wrap exercise the same
# grapheme and soft-wrap handling as the ordinary transcript.
IDENTIFIER = "long_identifier_value_" + "wrapped_" * 8
PLAN = "# Plan\n\n" + "\n".join(
    f"- plan-line-{index:03}"
    + (f" Unicode 漢字e\u0301 and {IDENTIFIER}" if index == 0 else "")
    for index in range(60)
)
QUESTION_ID = "plan-question"

sdk = Session()
session = None
wait_id = None
answered = False


def ask_plan_review():
    sdk.send({
        "id": QUESTION_ID,
        "method": "user-question/ask",
        "params": {
            "sessionId": session,
            "requestId": "plan-review-request",
            "questions": [{
                "id": "plan-review",
                "header": "Plan review",
                "question": "Approve this plan and leave plan mode?",
                "detail": PLAN,
                "intent": {"kind": "plan-review", "approve": "Approve", "callId": "call-1"},
                "options": [
                    {"label": "Approve", "description": "Leave plan mode."},
                    {"label": "Keep planning", "description": "Send feedback instead."},
                ],
            }],
        },
    })


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    ident = request["id"]
    params = request.get("params") or {}
    if method is None:
        assert ident == QUESTION_ID, request
        answers = request["result"]["answers"]
        assert answers[0]["selected"] == ["Keep planning"], answers
        answered = True
        sdk.reply(session, [{"type": "text", "text": "Plan review kept planning."}])
        sdk.finish(session)
        # session/wait resolves only after the root session is idle.
        sdk.send({"id": wait_id, "result": {}})
        wait_id = None
        continue
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        prompt = params["contentBlocks"][0]["text"]
        assert prompt == "plan-fixture", prompt
        session = params["sessionId"]
        sdk.admit(session, prompt)
        result = {"kind": "prompt", "messageId": "plan-receipt"}
    elif method == "session/wait":
        assert session == params["sessionId"], params
        wait_id = ident
        ask_plan_review()
        continue
    elif method == "shutdown":
        assert answered and wait_id is None, (answered, wait_id)
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
