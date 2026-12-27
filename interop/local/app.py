"""app.py - Read one JSON request or event example from stdin and print the editor's decision.

python -I interop/local/app.py < example.json
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import json


def prepare(ready, request):
    if ready.get("app") != "peerdrop-app/1" or ready.get("required") != []:
        return {"stop": "unsupported"}
    operation = request.get("op")
    supported = ready.get("operations")
    if request == {"op": "picker"} and isinstance(supported, list):
        return {"native": "send" in supported, "choices": ready.get("choices", {}) if "external" in supported else {}}
    if not isinstance(supported, list) or operation not in ("send", "check", "external") or operation not in supported:
        return {"stop": "unsupported"}
    if operation == "external":
        if set(request) != {"op", "selection", "consent", "requirements"}:
            return {"stop": "unsupported"}
        selected = request.get("selection")
        choice = ready.get("choices", {}).get(selected) if isinstance(selected, str) else None
        if not choice:
            return {"stop": "unavailable"}
        if request.get("consent") is not True:
            return {"stop": "declined"}
    elif set(request) != (
        {"op", "delivery", "peer", "attempt", "item"} if operation == "send" else {"op", "delivery", "peer"}
    ):
        return {"stop": "unsupported"}
    return {"request": request}


def interpret(event, delivery):
    # A terminal event can add descriptive fields. A new decision or obligation needs review.
    if not event or event.get("event") != "ended" or event.get("delivery") != delivery:
        return {"outcome": "unconfirmed", "next": "stop"}
    state = event.get("outcome")
    recovery = event.get("recovery")
    if "reason" in event and (state, event["reason"]) not in (
        ("declined", "user_declined"),
        ("cancelled", "cancelled"),
        ("unconfirmed", "unconfirmed"),
    ):
        return {"outcome": "unconfirmed", "next": "stop"}
    if event.get("required", []) != [] or recovery not in (None, "check"):
        return {"outcome": "unconfirmed", "next": "stop"}
    if state == "unconfirmed" and recovery == "check":
        return {"outcome": state, "next": "check"}
    if recovery is None and state in ("saved", "received", "declined", "cancelled", "failed"):
        return {"outcome": state, "next": "stop"}
    return {"outcome": "unconfirmed", "next": "stop"}


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        print("python -I app.py reads one JSON object with ready and request, or event and delivery, on stdin.")
        sys.exit(0)
    example = json.load(sys.stdin)
    if "ready" in example:
        print(json.dumps(prepare(example["ready"], example["request"])))
    else:
        print(json.dumps(interpret(example.get("event"), example["delivery"])))
