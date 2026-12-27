"""Recorded engine for the upgrade trial. One generated native job per disposable home."""

from hashlib import sha256
import json

SAMPLE = bytes(range(256)) * 16


class Replay:
    def __init__(self, home, build, examples, traces):
        self.home = home
        self.ready = examples["revisions"][build]
        self.send = examples["requests"]["send"]
        self.check = examples["requests"]["check"]
        self.intent = {"format": 1, "request": self.send, "sha256": sha256(SAMPLE).hexdigest()}
        self.expected_receipt = {"intent": self.intent, "outcome": "saved"}
        self.traces = {key: traces["examples"][value] for key, value in examples["traces"].items()}
        self.traces["accept"] = examples["success"]
        self.record = home / "intent.json"
        self.receipt = home / "receipt.json"
        self.inbox = home / "inbox"
        self.prompts = home / "questions"

    def lookup(self):
        # Simulate a read-only check at the same recipient. A file alone proves nothing.
        try:
            # These snapshots are byte-for-byte fixtures. Even a boolean in
            # place of the format number means this reader must stop.
            intent = self.record.read_bytes() == json.dumps(self.intent).encode()
            receipt = self.receipt.read_bytes() == json.dumps(self.expected_receipt).encode()
        except OSError:
            return "unconfirmed"
        return "saved" if intent and receipt else "unconfirmed"

    def run(self, request, decision=None):
        if request == self.check:
            return [{"event": "ended", "outcome": self.lookup(), "delivery": request["delivery"]}]
        if request != self.send or decision not in self.traces:
            return []
        if self.receipt.exists() or self.prompts.exists() or self.inbox.exists():
            return []
        try:
            with self.record.open("x", encoding="utf-8") as record:
                json.dump(self.intent, record)
        except FileExistsError:
            return []
        with self.prompts.open("a", encoding="ascii", newline="\n") as prompts:
            prompts.write("asked\n")
        if decision in ("accept", "lose"):
            self.inbox.mkdir(exist_ok=True)
            with (self.inbox / "sample.bin").open("xb") as output:
                output.write(SAMPLE)
            with self.receipt.open("x", encoding="utf-8") as receipt:
                json.dump(self.expected_receipt, receipt)
        events = [dict(event, delivery=request["delivery"]) for event in self.traces[decision]]
        if self.ready.get("optional_label"):
            events[-1]["label"] = "optional"
        return events
