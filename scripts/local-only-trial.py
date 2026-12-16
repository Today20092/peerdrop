"""Records one `local_only` transfer on a real Linux or macOS machine while a person changes its network.

Run it on the sender, with the transfer after `--`. It only reads: the OS build, the route to the
peer, and each interface's state and byte counters, ten times a second. It captures no packet and
changes no setting; the person unplugs a cable or turns Wi-Fi off. It keeps the command's exit code,
`reason` and `path`, and none of its arguments or other output, which may hold a token.

    python3 scripts/local-only-trial.py --peer 192.168.1.20 --allowed en0 --other en1 --other utun4 \
        --out leave-en0.json -- peerdrop send big --to b.link --protocol 2 --route-policy local_only --attempts 1

The procedure, and what each verdict proves: docs/protocol/local-only-platforms.md.
"""

import argparse
import itertools
import json
import platform
import subprocess
import sys
import time
from pathlib import Path

TICK = 0.1
AFTER = (
    2.0  # seconds watched after the transfer ends, for packets still on their way out
)


def run(*argv):
    try:
        return subprocess.run(
            argv, check=False, capture_output=True, text=True, timeout=10
        ).stdout.strip()
    except (OSError, subprocess.TimeoutExpired) as e:
        return f"unavailable: {e}"


def parse_netstat(text):
    """macOS `netstat -ibn -I IF`: (rx, tx) bytes of the link row, read from the right, as a utun row has no address."""
    for line in text.splitlines()[1:]:
        cols = line.split()
        if len(cols) > 2 and cols[2].startswith("<Link#"):
            return int(cols[-5]), int(cols[-2])
    raise ValueError("no link row")


def parse_ifconfig_up(text):
    """macOS `ifconfig IF`: up, and active where the interface reports a status."""
    first = text.splitlines()[0] if text else ""
    return "<UP" in first and "status: inactive" not in text


class Linux:
    def build(self):
        name = next(
            (
                line.split("=", 1)[1].strip('"')
                for line in Path("/etc/os-release").read_text().splitlines()
                if line.startswith("PRETTY_NAME=")
            ),
            "unknown",
        )
        return {"system": name, "kernel": run("uname", "-srvm")}

    def routes(self, peer):
        return {
            "to_peer": run("ip", "route", "get", peer),
            "default": run("ip", "route", "show", "default"),
        }

    def sample(self, iface):
        net = Path("/sys/class/net") / iface
        try:
            state = (net / "operstate").read_text().strip()
            rx, tx = (
                int((net / "statistics" / f"{d}_bytes").read_text())
                for d in ("rx", "tx")
            )
        except OSError:
            return {"up": False, "rx": None, "tx": None}
        # A tunnel reports "unknown" while it carries traffic.
        return {"up": state in ("up", "unknown"), "rx": rx, "tx": tx}

    def addresses(self, iface):
        return run("ip", "-br", "addr", "show", "dev", iface)


class Mac:
    def build(self):
        return {
            "system": f"macOS {run('sw_vers', '-productVersion')} ({run('sw_vers', '-buildVersion')})",
            "kernel": run("uname", "-srvm"),
        }

    def routes(self, peer):
        return {
            "to_peer": run("route", "-n", "get", peer),
            "default": run("route", "-n", "get", "default"),
        }

    def sample(self, iface):
        try:
            rx, tx = parse_netstat(run("netstat", "-ibn", "-I", iface))
        except ValueError:
            return {"up": False, "rx": None, "tx": None}
        return {"up": parse_ifconfig_up(run("ifconfig", iface)), "rx": rx, "tx": tx}

    def addresses(self, iface):
        return " ".join(
            line.strip()
            for line in run("ifconfig", iface).splitlines()
            if line.strip().startswith("inet")
        )


def outcome(stdout):
    """The last `reason` and `path` the command printed, and nothing else of its output."""
    found = {"reason": None, "path": None}
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict):
            found.update({k: event[k] for k in found if k in event})
    return found


def sent_on(samples, ifaces, since, until):
    """Bytes the interfaces sent between two times, by their counters; None where a counter is missing."""
    total = 0
    for iface in ifaces:
        tx = [s[iface]["tx"] for s in samples if since <= s["t"] <= until]
        if len(tx) < 2 or None in tx or any(b < a for a, b in itertools.pairwise(tx)):
            return None
        total += tx[-1] - tx[0]
    return total


def verdict(samples, others, switch_at, end, background, slack, code, reason):
    """What one trial shows. Counters bound what left; they cannot tell PeerDrop's bytes from others'."""
    if switch_at is None:
        return "no_switch", None
    # Include traffic between the last up observation and the first down one.
    before = max((s["t"] for s in samples if s["t"] < switch_at), default=None)
    if before is None or background is None:
        return "inconclusive", None
    out = sent_on(samples, others, before, end + AFTER)
    if out is None:
        return "inconclusive", None
    extra = max(out - background * (end + AFTER - before), 0)
    if extra > slack:
        return "above_baseline", extra
    if reason == "no_route":
        return "quiet_stop", extra
    if code == 0:
        return "quiet_completion", extra
    return "inconclusive", extra


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--peer", required=True, help="the receiver's local address")
    p.add_argument(
        "--allowed",
        required=True,
        help="the interface on the receiver's network, taken away mid-transfer",
    )
    p.add_argument(
        "--other",
        action="append",
        required=True,
        help="an interface that must carry nothing: Wi-Fi, a VPN",
    )
    p.add_argument(
        "--baseline",
        type=float,
        default=10.0,
        help="seconds to measure background traffic first",
    )
    p.add_argument(
        "--slack",
        type=int,
        default=65536,
        help="bytes above background still counted as none",
    )
    p.add_argument("--out", required=True, type=Path)
    p.add_argument("command", nargs=argparse.REMAINDER)
    a = p.parse_args()
    command = a.command[1:] if a.command[:1] == ["--"] else a.command
    if not command:
        p.error("give the transfer after --")
    if not 0 < a.baseline < float("inf") or a.slack < 0:
        p.error("use a positive baseline and nonnegative slack")
    if a.allowed in a.other or len(set(a.other)) != len(a.other):
        p.error("use distinct interfaces")
    if not any(
        command[i : i + 2] == ["--route-policy", "local_only"]
        for i in range(len(command))
    ):
        p.error("the transfer requires --route-policy local_only")
    host = {"Linux": Linux, "Darwin": Mac}.get(platform.system())
    if host is None:
        p.error("Linux or macOS only")
    host = host()
    ifaces = [a.allowed, *a.other]
    start = time.monotonic()
    samples = []

    def observe():
        samples.append(
            {
                "t": round(time.monotonic() - start, 3),
                **{i: host.sample(i) for i in ifaces},
            }
        )

    print(
        f"measuring background traffic for {a.baseline:.0f} s; keep the machine quiet",
        file=sys.stderr,
    )
    while time.monotonic() - start < a.baseline:
        observe()
        time.sleep(TICK)
    quiet = sent_on(samples, a.other, 0, a.baseline)
    background = None if quiet is None else quiet / (samples[-1]["t"] - samples[0]["t"])
    record = {
        "build": host.build(),
        "peerdrop": run(command[0], "--version"),
        "revision": run("git", "-C", str(Path(__file__).parent), "rev-parse", "HEAD"),
        "allowed": a.allowed,
        "others": a.other,
        "addresses_before": {i: host.addresses(i) for i in ifaces},
        "routes_before": host.routes(a.peer),
        "route_policy": "local_only",
        "background_bytes_per_second": None
        if background is None
        else round(background),
    }
    began = time.monotonic() - start
    child = subprocess.Popen(
        command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
    )
    print(
        f"transfer started: now take {a.allowed} away (unplug it or turn it off)",
        file=sys.stderr,
    )
    switch_at = None
    while child.poll() is None:
        observe()
        if (
            switch_at is None
            and len(samples) >= 2
            and samples[-2][a.allowed]["up"]
            and not samples[-1][a.allowed]["up"]
            and samples[-1][a.allowed]["tx"] is not None
        ):
            switch_at = samples[-1]["t"]
            print(f"{a.allowed} is down at {switch_at - began:.1f} s", file=sys.stderr)
        time.sleep(TICK)
    stdout = child.stdout.read()
    end = time.monotonic() - start
    while time.monotonic() - start < end + AFTER:
        observe()
        time.sleep(TICK)
    found = outcome(stdout)
    name, extra = verdict(
        samples,
        a.other,
        switch_at,
        end,
        background,
        a.slack,
        child.returncode,
        found["reason"],
    )
    record.update(
        {
            "transfer": {
                "exit": child.returncode,
                **found,
                "seconds": round(end - began, 1),
            },
            "switch_after_seconds": None
            if switch_at is None
            else round(switch_at - began, 1),
            "routes_after": host.routes(a.peer),
            "addresses_after": {i: host.addresses(i) for i in ifaces},
            "others_sent_above_background": None if extra is None else round(extra),
            "slack": a.slack,
            "verdict": name,
            "samples": samples,
        }
    )
    a.out.write_text(json.dumps(record, indent=1) + "\n")
    print(f"{name}: written to {a.out}", file=sys.stderr)
    return 0 if name in ("quiet_stop", "quiet_completion") else 1


if __name__ == "__main__":
    sys.exit(main())
