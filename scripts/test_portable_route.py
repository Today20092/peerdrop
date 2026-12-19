"""python -m unittest scripts/test_portable_route.py"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from portable_route import classify_path  # noqa: E402


class ClassifyPathTest(unittest.TestCase):
    def check(self, expected: str, *addresses: str) -> None:
        for address in addresses:
            with self.subTest(address=address):
                self.assertEqual(classify_path({"path": {"direct": address}}), expected)

    def test_direct_ranges(self) -> None:
        self.check("public", "8.8.8.8:1", "[2606:4700:4700::1111]:443", "[::ffff:8.8.8.8]:1")
        self.check("lan", "10.0.0.1:1", "172.31.255.255:1", "192.168.1.5:4000", "169.254.1.1:1")
        self.check("lan", "[fe80::1]:1", "[fe80::1%3]:1", "[::ffff:192.168.1.5]:1")
        self.check("tailscale", "100.64.0.0:1", "100.127.255.255:65535", "[fd7a:115c:a1e0::1]:1")
        self.check("private", "127.0.0.1:1", "[::1]:1", "[fd00::1]:1")

    def test_neighbours_of_the_ranges(self) -> None:
        self.check("public", "100.63.255.255:1", "100.128.0.0:1", "172.32.0.1:1")

    def test_addresses_that_are_no_route(self) -> None:
        self.check("unknown", "0.0.0.0:1", "[::]:1", "224.0.0.251:1", "[ff02::fb]:1", "[ff0e::1]:1")
        self.check("unknown", "255.255.255.255:1", "203.0.113.7:1", "[2001:db8::1]:1")

    def test_malformed_addresses(self) -> None:
        self.check("unknown", "", "8.8.8.8", "8.8.8.8:0", "8.8.8.8:65536", "8.8.8.8:x", "8.8.8.8:²")
        self.check("unknown", "[8.8.8.8]:1", "::1:1", "host.example:1", "[::1]")

    def test_relay_and_mixed(self) -> None:
        relay = "https://relay.example/"
        self.assertEqual(classify_path({"path": {"relay": relay}}), "relay")
        self.assertEqual(classify_path({"path": {"relay": relay, "direct": "10.0.0.1:1"}}), "mixed")
        self.assertEqual(classify_path({"path": {"relay": relay, "direct": "bad"}}), "unknown")

    def test_replies_without_a_usable_path(self) -> None:
        direct = "10.0.0.1:1"
        for reply in (
            {},
            {"path": None},
            {"path": {}},
            {"path": direct},
            {"path": {"direct": 1}},
            {"path": {"relay": ""}},
            {"path": {"other": direct}},
            {"path": {"direct": direct, "other": direct}},
        ):
            with self.subTest(reply=reply):
                self.assertEqual(classify_path(reply), "unknown")


if __name__ == "__main__":
    unittest.main()
