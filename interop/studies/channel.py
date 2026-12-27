"""channel.py - Test a local browser channel without a public ICE service or account.

sh interop/studies/isolated.sh channel chromium "$BROWSER" "$BUNDLE"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import gzip
import os
from pathlib import Path

from lab import check_lab, show_help

if __name__ == "__main__":
    show_help(__doc__, "chromium CHROME_HEADLESS_SHELL BUNDLE_JS")

from blake3 import blake3
from playwright.sync_api import sync_playwright


def measure():
    check_lab()
    script = Path("/bundle.js").read_bytes()
    print("bundle bytes", len(script), "gzip", len(gzip.compress(script, compresslevel=9, mtime=0)))
    size = 1 << 20
    sample = (bytes(range(251)) * (size // 251 + 1))[:size]
    browser_type = os.environ["ENGINE"]
    with sync_playwright() as pw:
        engine = getattr(pw, browser_type)
        browser = engine.launch(executable_path=os.environ["ENGINE_BIN"], timeout=15000)
        try:
            print(browser_type, browser.version, flush=True)
            page = browser.new_page()
            Path("lab.html").write_text(
                "<!doctype html><meta charset=utf-8><title>Lab</title><script>" + script.decode() + "</script>"
            )
            page.goto(Path("lab.html").resolve().as_uri())
            times = []
            for _ in range(3):
                measured = page.evaluate("() => byteStudy()")
                assert measured["digest"] == blake3(sample).hexdigest()
                times.append(round(measured["elapsed"], 1))
            print("local generator and digest ms", *times, flush=True)
            control = Path("/study/channel-control.js").read_text(encoding="utf-8")
            model = page.evaluate(control, False)
            assert model["count"] == size and model["digest"] == blake3(sample).hexdigest()
            assert model["peak"] == 65536 and model["waits"] > 0
            assert page.evaluate(control, True) == "interrupted"
            print("MessageChannel model only", size, "bytes, peak", model["peak"], "waits", model["waits"], "close ok")
            result = page.evaluate("""async () => {
                try { return await channelStudy(); } catch(e) {
                    return {status: 'error', kind:e?.name || 'other'};
                }
            }""")
            if result["status"] == "error":
                if result["kind"] in {
                    "NotAllowedError",
                    "NotSupportedError",
                    "OperationError",
                    "InvalidStateError",
                    "TypeError",
                    "ReferenceError",
                    "SecurityError",
                }:
                    print("Browser error", result["kind"])
                raise RuntimeError("browser test")
            status = result["status"]
            assert status in ("no-candidates", "unavailable", "timeout", "message-cap", "checked")
            stage = result.get("stage", "")
            state = result.get("state", "")
            assert stage in ("", "offer", "local-ice", "answer", "open", "forward", "reverse", "close")
            assert state in ("", "new", "gathering", "complete")
            print(status, stage, state, flush=True)
            if status != "checked":
                raise SystemExit(3)
            print("setup ms", round(result["setup"], 1), "chunk", result["size"])
            for key in ("forward", "reverse"):
                row = result[key]
                assert row["count"] == len(sample) and row["peak"] <= 65536
                assert row["digest"] == blake3(sample).hexdigest()
                print(
                    key,
                    "bytes",
                    row["count"],
                    "ms",
                    round(row["elapsed"], 1),
                    "sender queue peak",
                    row["peak"],
                    "waits",
                    row["waits"],
                )
        finally:
            browser.close()


if __name__ == "__main__":
    measure()
