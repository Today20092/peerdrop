"""python -m unittest scripts/test_portable_send.py"""

import contextlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from ipaddress import IPv4Address
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import portable_send  # noqa: E402

ADDRESS = IPv4Address("100.64.0.1")
SECRET = "pdt_not-a-real-token 100.64.0.9:1234"


def arrived(route="100.64.0.1:4000"):
    return dict(ok=True, state="arrived", path=dict(direct=route))


class Proc:
    def __init__(self, reply):
        self.reply = reply
        self.returncode = 0 if isinstance(reply, dict) and reply.get("ok") else 1

    def communicate(self, timeout):
        return reply_text(self.reply), None

    def poll(self):
        return self.returncode


def reply_text(reply):
    return reply if isinstance(reply, str) else json.dumps(reply)


class Receiver:
    """Counts one verified file for each good send, as the Go receiver does."""

    def __init__(self, plan, replies, done=0, down=0):
        self.plan, self.replies, self.done, self.down = plan, list(replies), done, down
        self.asked, self.sent = [], 0

    def get(self, address, resource, destination=None):
        self.asked.append(resource)
        if self.down:
            self.down -= 1
            return subprocess.CompletedProcess([], 7, b"")
        body = {"plan": self.plan, "status": self.done}.get(resource, "")
        return subprocess.CompletedProcess([], 0, str(body).encode())

    def cli(self, home, binary, *args):
        self.sent += 1
        reply = self.replies.pop(0)
        if isinstance(reply, dict) and reply.get("ok"):
            self.done += 1
        return Proc(reply)


def fake_data(root, count, size):
    root.mkdir()
    (root / "file-00000000.bin").touch()


class Send(unittest.TestCase):
    def run_send(self, receiver, **options):
        ticks = iter(range(10_000))
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            binary, out = Path(tmp) / "peerdrop", Path(tmp) / "out.json"
            binary.touch()
            printed = io.StringIO()
            with (
                mock.patch.object(portable_send, "get", receiver.get),
                mock.patch.object(portable_send, "cli", receiver.cli),
                mock.patch.object(portable_send, "create_data", fake_data),
                mock.patch.object(portable_send.time, "sleep"),
                mock.patch.object(portable_send.time, "monotonic", lambda: next(ticks)),
                contextlib.redirect_stdout(printed),
            ):
                if options.pop("base", False):
                    options["base"] = binary
                report = portable_send.send(ADDRESS, binary, output=out, **options)
            self.assertEqual(json.loads(out.read_text()), report)
        for text in (printed.getvalue(), json.dumps(report)):
            self.assertNotIn("pdt_", text)
            self.assertNotIn("100.64.", text)
        return report

    def failure(self, receiver, stage, reason, **options):
        report = self.run_send(receiver, **options)
        self.assertFalse(report["ok"])
        self.assertEqual(report["failure"], dict(stage=stage, reason=reason))
        return report

    def test_quick_is_one_small_file(self):
        receiver = Receiver(1, [arrived()], down=2)
        report = self.run_send(receiver, quick=True)
        self.assertTrue(report["ok"])
        self.assertEqual([(r["bytes"], r["ok"]) for r in report["samples"]], [(1 << 20, True)])
        self.assertEqual(receiver.asked, ["plan", "plan", "plan", "status", "grant/0", "status"])

    def test_plan_sizes(self):
        self.assertEqual(len(portable_send.plan(False)), 2)
        self.assertEqual(len(portable_send.plan(True)), 22)

    def test_nothing_is_sent_to_a_wrong_or_used_receiver(self):
        for receiver, stage, reason in (
            (Receiver(22, []), "plan", "plan_mismatch"),
            (Receiver(2, [], done=1), "status", "session_used"),
            (Receiver(2, [], down=100), "plan", "receiver_unreachable"),
        ):
            with self.subTest(reason=reason):
                report = self.failure(receiver, stage, reason, wait_ready=3)
                self.assertEqual((receiver.sent, report["samples"]), (0, []))
                self.assertNotIn("grant/0", receiver.asked)
                self.assertLessEqual(len(receiver.asked), 4)

    def test_send_errors_keep_only_listed_words(self):
        for reply, reason in (
            (dict(ok=False, reason="no_route", message=SECRET), "no_route"),
            (dict(ok=False, reason=SECRET), "unknown"),
            (SECRET, "bad_reply"),
            (dict(ok=True, state=SECRET), "no_receipt"),
            (dict(ok=True, state="arrived", path=dict(relay=SECRET)), "route_unconfirmed"),
        ):
            with self.subTest(reason=reason):
                report = self.failure(Receiver(1, [reply]), "send", reason, quick=True)
                self.assertEqual(report["samples"][0]["reason"], reason)

    def test_partial_report_keeps_good_rows(self):
        lost = dict(ok=False, reason="connection_lost")
        report = self.failure(Receiver(22, [arrived(), arrived(), lost]), "send", "connection_lost", base=True)
        self.assertEqual((report["completed"], report["planned"]), (2, 22))
        self.assertEqual([r["ok"] for r in report["samples"]], [True, True, False])
        self.assertEqual(report["summary"]["1"]["complete_pairs"], [1])
        self.assertEqual(report["summary"]["1"]["verdict"], "incomplete")
        self.assertEqual(report["summary"]["100"]["verdict"], "incomplete")


if __name__ == "__main__":
    unittest.main()
