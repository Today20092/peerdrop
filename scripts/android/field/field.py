"""The home side of the phone test. See README.md.

    python3 field.py --exe bin/peerdrop --apk field.apk --bind 100.64.0.1:8790 --phone 100.64.0.2 --out results.json

It serves the app and its list of steps to one address only, and runs
`peerdrop serve` for the phone. The list has the links, which are secrets, so
bind it to the VPN. Nothing in the results names an address or holds a link.
"""

import argparse
import hashlib
import http.server
import json
import random
import subprocess
import tempfile
import threading
from pathlib import Path

MIB = 1 << 20
# Name: (files, bytes of each, empty folders). What the phone fetches.
SHARES = {
    "down20": (1, 20 * MIB, 0),
    "down100": (1, 100 * MIB, 0),
    "tiny": (2_000, 1024, 0),
    "tree": (0, 0, 25_000),
}
PAGE = b"""<!doctype html><meta name=viewport content="width=device-width"><title>PeerDrop field test</title>
<body style="font:20px/1.5 system-ui;margin:2em"><h1>PeerDrop field test</h1>
<p><a href="/field.apk" download>1. Download the app</a> and install it.<p>2. Turn Wi-Fi off, keep Tailscale on, open the app.
<p>3. Tap Start and follow the text."""


def plan(root: Path) -> list:
    def link(name):
        return {"file": f"link-{name}", "text": (root / f"link-{name}").read_text()}

    def fetch(name, share, policy="auto", **more):
        run = ["fetch", "--from", f"link-{share}", "--into", name, "--route-policy", policy, "--id", name]
        return {"name": name, "say": f"receiving {share}", "run": [*run, "--attempts", "1"], **more}

    def send(name, mib, policy="auto", **more):
        run = ["send", f"{name}.bin", "--to", "link-in", "--route-policy", policy, "--id", name, "--attempts", "1"]
        return {"name": name, "say": f"sending {mib} MB", "make": f"{name}.bin", "mib": mib, "run": run} | {
            "sha256": f"{name}.bin",
            **more,
        }

    def again(name, command, say):
        return {"name": f"{name}-{command}", "say": say, "run": [command, name]}

    links = [{"name": f"link-{name}", "say": "getting ready", **link(name)} for name in [*SHARES, "in"]]
    direct = []
    for n in (1, 2, 3):
        direct += [fetch(f"direct-fetch-{n}", "down20", "direct_only"), send(f"direct-send-{n}", 20, "direct_only")]
    return [
        *links,
        fetch("vpn-fetch", "down20"),
        send("vpn-send", 20),
        {"name": "vpn-off", "say": "waiting", "ask": "Now turn Tailscale OFF, come back here and tap Continue."},
        *direct,
        fetch("whole-fetch", "down100"),
        fetch("tiny-fetch", "tiny"),
        fetch("tree-fetch", "tree"),
        # A fast phone has all of it after 6 s.
        fetch("cut-fetch", "down100", kill_after_ms=2500),
        again("cut-fetch", "check", "asking what arrived"),
        again("cut-fetch", "retry", "going on after a stop"),
        send("cut-send", 60, kill_after_ms=6000),
        again("cut-send", "check", "asking what arrived"),
        again("cut-send", "retry", "going on after a stop"),
        {"name": "vpn-on", "say": "waiting", "ask": "Now turn Tailscale ON again, come back here and tap Continue."},
    ]


def public(result: dict) -> dict:
    """A result without the addresses that a reply names."""
    kept = {k: result[k] for k in ("name", "network", "seconds", "exit", "killed", "sha256", "error") if k in result}
    try:
        reply = json.loads(result["reply"].strip().splitlines()[-1])
    except (KeyError, IndexError, ValueError):
        return kept
    for key in ("ok", "state", "reason", "resumed_bytes"):
        if key in reply:
            kept[key] = reply[key]
    kept["counts"] = (reply.get("items") or {}).get("counts")
    path = reply.get("path") or {}
    kept["route"] = "relay" if "relay" in path else None
    if "direct" in path:
        host = path["direct"].rsplit(":", 1)[0].strip("[]")
        first = [int(n) for n in host.split(".")[:2]] if "." in host else []
        vpn = host.startswith("fd7a:") or (first and first[0] == 100 and 64 <= first[1] <= 127)
        kept["route"] = "direct, VPN" if vpn else f"direct, IPv{4 if first else 6}"
    return kept


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--apk", type=Path, required=True)
    parser.add_argument("--bind", required=True)
    parser.add_argument("--phone", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--only", nargs="+", default=[""], help="the steps whose names start so")
    options = parser.parse_args()
    exe, done = options.exe.resolve(), threading.Event()

    with tempfile.TemporaryDirectory(dir=Path.cwd()) as folder:
        root = Path(folder)
        for name, (files, size, folders) in SHARES.items():
            for n in range(folders):
                (root / name / f"{n // 500:03}" / f"{n:06}").mkdir(parents=True)
            for n in range(files):
                (root / name).mkdir(exist_ok=True)
                (root / name / f"{n:06}.bin").write_bytes(random.randbytes(size))
        (root / "in").mkdir()
        serve = subprocess.Popen(
            [exe, "--home", "home", "serve"], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        try:
            assert serve.stdout
            if json.loads(serve.stdout.readline()).get("event") != "ready":
                raise RuntimeError("serve is not ready")
            threading.Thread(target=serve.stdout.read, daemon=True).start()
            for name in [*SHARES, "in"]:
                allow = ["--into", "in"] if name == "in" else ["--share", name]
                command = [exe, "--home", "home", "token", "create", *allow, "--expires", "12h"]
                subprocess.run(
                    [*command, "--link-file", f"link-{name}"], cwd=root, check=True, stdout=subprocess.DEVNULL
                )

            class Handler(http.server.BaseHTTPRequestHandler):
                def allowed(self):
                    if self.client_address[0] == options.phone:
                        return True
                    self.send_error(403)
                    return False

                def reply(self, body, kind="text/html"):
                    self.send_response(200)
                    self.send_header("Content-Type", kind)
                    self.send_header("Content-Length", str(len(body)))
                    self.send_header("Cache-Control", "no-store")
                    self.end_headers()
                    self.wfile.write(body)

                def do_GET(self):
                    if not self.allowed():
                        return
                    if self.path == "/plan":
                        keep = ("link-", "vpn-o", *options.only)
                        steps = [step for step in plan(root) if step["name"].startswith(keep)]
                        self.reply(json.dumps(steps).encode(), "application/json")
                    elif self.path == "/field.apk":
                        self.reply(options.apk.read_bytes(), "application/vnd.android.package-archive")
                    elif self.path == "/":
                        self.reply(PAGE)
                    else:
                        self.send_error(404)

                def do_POST(self):
                    if not self.allowed():
                        return
                    body = json.loads(self.rfile.read(min(int(self.headers["Content-Length"]), 4 * MIB)))
                    results = [public(result) for result in body if not result["name"].startswith("link-")]
                    arrived = {f.name: hashlib.sha256(f.read_bytes()).hexdigest() for f in (root / "in").glob("*.bin")}
                    for result in results:
                        if "sha256" in result:
                            result["same_bytes"] = arrived.pop(f"{result['name']}.bin", None) == result.pop("sha256")
                    options.out.write_text(json.dumps({"extra_files": len(arrived), "results": results}, indent=1))
                    self.reply(b"ok")
                    done.set()

            host, port = options.bind.rsplit(":", 1)
            server = http.server.ThreadingHTTPServer((host, int(port)), Handler)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            print("ready", flush=True)
            done.wait()
            print("results saved", flush=True)
        finally:
            serve.kill()
            serve.wait()


if __name__ == "__main__":
    main()
