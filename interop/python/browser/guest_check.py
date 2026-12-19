"""Exercise a staged guest page with mobile Chromium. Supply --host for a live relay test."""

import argparse
import mimetypes
import os
from pathlib import Path
import signal
import subprocess
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

ORIGIN = "http://127.0.0.1:47863/"


def check(site: Path, host: Path | None, browser: str | None, live: str | None = None):
    # Serve only the exact bundle files to this isolated browser. No listener.
    assets = {p.name: p for p in site.iterdir() if p.is_file() and not p.name.startswith("_")}
    headers = dict(
        line.strip().split(": ", 1) for line in (site / "_headers").read_text().splitlines()[1:] if line.strip()
    )

    def serve(route):
        path = urlsplit(route.request.url)
        name = path.path.removeprefix("/") or "index.html"
        if name not in assets or path.query or route.request.method != "GET":
            route.abort()
            return
        mime = mimetypes.guess_type(name)[0] or "application/octet-stream"
        if name.endswith(".js"):
            mime = "text/javascript"
        route.fulfill(path=assets[name], content_type=mime, headers=headers)

    with sync_playwright() as pw:
        chromium = pw.chromium.launch(executable_path=browser)
        page = chromium.new_page(viewport={"width": 320, "height": 700}, is_mobile=True, has_touch=True)
        if live:
            origin = urlsplit(live)
            if origin.scheme != "https" or origin.path not in ("", "/") or origin.query or origin.fragment:
                raise ValueError("An HTTPS site origin is required")
            # Verify every executable asset before entrusting the hosted page with an invitation.
            for name, local in assets.items():
                if name.endswith(".tgz"):
                    continue
                url = live.rstrip("/") + "/" + ("" if name == "index.html" else name)
                response = page.request.get(url, max_redirects=0)
                if response.status != 200 or response.body() != local.read_bytes():
                    raise RuntimeError(f"Unexpected hosted asset: {name}")
        else:
            page.context.route(ORIGIN + "**", serve)
        page.goto(live or ORIGIN)
        picker = page.get_by_label("Private invitation file")
        button = page.get_by_role("button", name="Send 1 MiB test sample")
        status = page.locator("output")
        expect(button).to_be_disabled()
        for width in (1280, 320):
            page.set_viewport_size({"width": width, "height": 720})
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            if page.locator("summary").count():
                page.locator("summary").click()
                assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
                page.locator("summary").click()
        picker.set_input_files({"name": "invalid.invite", "mimeType": "text/plain", "buffer": b"invalid"})
        button.click()
        expect(status).to_contain_text("incomplete")
        expect(button).to_be_disabled()
        expect(picker).to_be_enabled()
        print("Layout and invalid invitation checks passed.")
        if host:
            with subprocess.Popen([host, "host"], stdout=subprocess.PIPE, text=True) as process:
                try:
                    assert process.stdout
                    process.stdout.readline()
                    invite = Path(process.stdout.readline().strip())
                    assert invite.name == "PeerDrop.invite" and invite.is_file()
                    picker.set_input_files(invite)
                    button.click()
                    page.wait_for_function(
                        "() => /Receipt confirmed|Test incomplete/.test(document.querySelector('output').textContent)",
                        timeout=135000,
                    )
                    expect(status).to_contain_text("Receipt confirmed")
                    output, _ = process.communicate(timeout=35)
                    assert process.returncode == 0 and "PASS | verified" in output and not invite.exists()
                    print("Mobile browser relay receipt and native SHA-256 verified.")
                finally:
                    if process.poll() is None:
                        if os.name == "nt":
                            process.terminate()
                        else:
                            process.send_signal(signal.SIGINT)
        chromium.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("site", type=Path)
    parser.add_argument("--host", type=Path)
    parser.add_argument("--browser")
    parser.add_argument("--live", help="verify and test a deployed HTTPS copy of the local site")
    args = parser.parse_args()
    check(args.site, args.host, args.browser, args.live)
