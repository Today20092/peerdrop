import sys
import tempfile
import unittest
from pathlib import Path

import portable_retry

FAKE = """#!{python}
import json, sys, time
from pathlib import Path
command = sys.argv[1]
if command == "send":
    print("{half} of {size} bytes", file=sys.stderr, flush=True)
    while not Path("stop").exists():
        time.sleep(0.01)
    print(json.dumps(dict(ok=False, reason="paused")))
    sys.exit(3)
if command == "list":
    print(json.dumps(dict(ok=True, transfers=[dict(id="x")])))
if command == "pause":
    Path("stop").touch()
    print(json.dumps(dict(ok=True, id="x", paused=True)))
if command == "retry":
    print(json.dumps(dict(ok=True, id="x", state="arrived", path=dict(direct="a"), resumed_bytes={resumed})))
"""


@unittest.skipIf(sys.platform == "win32", "the fake binary needs a shebang")
class InterruptedSend(unittest.TestCase):
    def run_with(self, resumed):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with open(root / "sample.bin", "wb") as f:
                f.truncate(portable_retry.SIZE)
            (root / "grant.secret").touch()
            binary = root / "fake"
            size = portable_retry.SIZE
            binary.write_text(FAKE.format(python=sys.executable, half=size // 2, size=size, resumed=resumed))
            binary.chmod(0o700)
            return portable_retry.interrupted_send(binary, root, root / "grant.secret")

    def test_partial_resume(self):
        result = self.run_with(1024)
        self.assertEqual(result["resumed_bytes"], 1024)
        self.assertEqual(result["paused_at_bytes"], portable_retry.SIZE // 2)

    def test_refuses_without_resume(self):
        for resumed in (0, portable_retry.SIZE):
            with self.assertRaises(RuntimeError):
                self.run_with(resumed)


if __name__ == "__main__":
    unittest.main()
