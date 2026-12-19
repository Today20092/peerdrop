"""Send only the fixed synthetic workloads to a paired portable test receiver."""

import argparse
import ipaddress
import json
import subprocess
import tempfile
import time
from pathlib import Path

from bench_data import create_data
from bench_transfer import cli, digest
from bench_report import summarize
from portable_route import classify_path
from portable_retry import interrupted_send


def get(address, resource, destination=None):
    command = [
        "curl",
        "-q",
        "--noproxy",
        "*",
        "--max-time",
        "6",
        "--silent",
        "--fail",
        f"http://{address}:42734/{resource}",
    ]
    if destination:
        command.extend(["--output", str(destination)])
    return subprocess.run(command, capture_output=True)


# Only these words leave this program. Anything else, and every error text, becomes "unknown".
# The CLI's own reasons and those a peer declines with (crates/peerdrop-cli/src/reply.rs), then this program's.
REASONS = frozenset(
    """already_serving busy cancelled code_damaged connection_lost delivery_gone id_in_use io items_failed key_changed
    link_damaged link_file_exists no_route not_found not_pausable not_repeatable not_serving nothing_to_send paused
    protocol secret_on_command_line source_changed timeout unconfirmed failed
    user_declined unauthorized token_invalid token_expired token_used_up delivery_conflict too_large storage_full
    unsupported manifest_invalid route_policy internal

    receiver_unreachable plan_mismatch session_used grant_unavailable verification_missing command_timeout
    command_failed bad_reply no_receipt route_unconfirmed no_partial_resume not_paused transfer_not_found
    local_error interrupted""".split()
)
# What portable_retry raises, by its fixed message.
RETRY_REASONS = {
    "command failed": "command_failed",
    "missing receipt": "no_receipt",
    "unconfirmed direct path": "route_unconfirmed",
    "no partial resume": "no_partial_resume",
    "never paused midway": "not_paused",
    "pause not taken": "not_paused",
    "send was not paused": "not_paused",
    "transfer not found": "transfer_not_found",
}
MAX_WAIT = 1800  # The receiver's session lasts 30 minutes.


class Failure(Exception):
    def __init__(self, reason):
        super().__init__(reason if reason in REASONS else "unknown")


def reason_for(error):
    if isinstance(error, Failure):
        return str(error)
    if isinstance(error, KeyboardInterrupt):
        return "interrupted"
    if isinstance(error, subprocess.TimeoutExpired):
        return "command_timeout"
    if isinstance(error, OSError):
        return "local_error"
    if isinstance(error, ValueError):
        return "bad_reply"
    return RETRY_REASONS.get(str(error), "unknown")


def plan(extended, quick=False):
    if quick:
        return [(1, "candidate", 1)]
    if not extended:
        return [(size, "candidate", 1) for size in (1, 100)]
    rows = []
    for size in (1, 100):
        for pair in range(1, 6):
            builds = ("base", "candidate") if pair % 2 else ("candidate", "base")
            rows.extend((size, b, pair) for b in builds)
    return rows + [(1024, "candidate", 1), (100, "retry", 1)]


def wait_for_plan(address, count, wait_ready):
    """Poll until the receiver listens. Another plan is final: do not wait for it to change."""
    deadline = time.monotonic() + wait_ready
    while True:
        answer = get(address, "plan")
        if not answer.returncode:
            if answer.stdout != str(count).encode():
                raise Failure("plan_mismatch")
            return
        if time.monotonic() >= deadline:
            raise Failure("receiver_unreachable")
        time.sleep(0.5)


def deliver(proc):
    """The reply of one send, or Failure with the CLI's reason."""
    try:
        output, _ = proc.communicate(timeout=610)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
    try:
        result = json.loads(output)
    except ValueError:
        result = None
    if not isinstance(result, dict):
        raise Failure("bad_reply")
    if proc.returncode or not result.get("ok"):
        reason = result.get("reason")
        raise Failure(reason if isinstance(reason, str) else "command_failed")
    return result


def summaries(samples):
    result = {}
    for mib in (1, 100):
        rows = [s for s in samples if s["bytes"] == mib << 20 and s["build"] != "retry"]
        routes = {s["route"] for s in rows if s["ok"]}
        result[str(mib)] = summarize(rows, 5) if len(routes) <= 1 else {"verdict": "routes_changed", "passed": False}
    return result


def send(address, binary, base=None, output=None, quick=False, wait_ready=10):
    """Return the report. ``ok`` is false after a failure, with its stage and reason."""
    if not address.is_loopback and address not in ipaddress.ip_network("100.64.0.0/10"):
        raise ValueError("Use the receiver's Tailscale IPv4 address")
    if quick and base:
        raise ValueError("The quick trial takes no base build")
    if not 0 <= wait_ready <= MAX_WAIT:
        raise ValueError(f"Wait between 0 and {MAX_WAIT} seconds")
    jobs = plan(base is not None, quick)
    samples = []
    report = dict(
        ok=False,
        planned=len(jobs),
        completed=0,
        candidate_sha256=digest(binary),
        base_sha256=digest(base) if base else None,
        samples=samples,
    )

    def save():
        if output:
            output.write_text(json.dumps(report, indent=2))

    stage, row = "plan", None
    try:
        save()
        wait_for_plan(address, len(jobs), wait_ready)
        # A receiver that already took files would stop this run partway.
        stage = "status"
        status = get(address, "status")
        if status.returncode:
            raise Failure("receiver_unreachable")
        if status.stdout != b"0":
            raise Failure("session_used")
        for index, (mib, build, pair) in enumerate(jobs):
            stage, row = "data", dict(bytes=mib << 20, pair=pair, build=build, ok=False)
            samples.append(row)
            with tempfile.TemporaryDirectory(dir=".", prefix="pdbench-") as tmp:
                root = Path(tmp)
                grant = root / "grant.secret"
                create_data(root / "data", 1, mib << 20)
                (root / "data/file-00000000.bin").rename(root / "sample.bin")
                stage = "grant"
                for _ in range(20):
                    if not get(address, f"grant/{index}", grant).returncode:
                        break
                    time.sleep(0.5)
                else:
                    raise Failure("grant_unavailable")
                stage = "send"
                save()
                if build == "retry":
                    row.update(interrupted_send(binary, root, grant))
                else:
                    start = time.monotonic()
                    result = deliver(
                        cli(
                            root,
                            base if build == "base" else binary,
                            "send",
                            "sample.bin",
                            "--local",
                            "--route-policy",
                            "direct_only",
                            "--to",
                            str(grant),
                            "--timeout",
                            "10m",
                        )
                    )
                    row.update(seconds=time.monotonic() - start, route=classify_path(result))
                    if result.get("state") != "arrived":
                        raise Failure("no_receipt")
                    if row["route"] in ("unknown", "mixed", "relay"):
                        raise Failure("route_unconfirmed")
                stage = "verify"
                for _ in range(60):
                    status = get(address, "status")
                    if status.returncode == 0 and status.stdout == str(index + 1).encode():
                        break
                    time.sleep(0.25)
                else:
                    raise Failure("verification_missing")
                row.update(ok=True, mib_s=mib / row["seconds"])
            report["completed"] = index + 1
            print(json.dumps(row), flush=True)
            row = None
            save()
        report["ok"] = True
    except (Exception, KeyboardInterrupt) as error:
        failure = dict(stage=stage, reason=reason_for(error))
        report["failure"] = failure
        # A verified row stays good if only the cleanup after it failed.
        if row and not row["ok"]:
            row.update(failure)
        print(json.dumps(dict(ok=False, completed=report["completed"], planned=len(jobs), **failure)), flush=True)
    if base:
        report["summary"] = summaries(samples)
        print(json.dumps(report["summary"]))
    save()
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("address", type=ipaddress.IPv4Address)
    parser.add_argument("peerdrop", type=Path)
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument("--base", type=Path, help="run the extended suite against this reference build")
    suite.add_argument("--quick", action="store_true", help="one 1 MiB transfer, for a mobile trial")
    parser.add_argument(
        "--wait-ready", type=int, default=10, metavar="SECONDS", help=f"wait for the receiver, 0 to {MAX_WAIT}"
    )
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if not 0 <= args.wait_ready <= MAX_WAIT:
        parser.error(f"--wait-ready takes 0 to {MAX_WAIT}")
    if args.out:
        args.out.touch(exist_ok=False)
    report = send(
        args.address,
        args.peerdrop.resolve(strict=True),
        args.base.resolve(strict=True) if args.base else None,
        args.out,
        args.quick,
        args.wait_ready,
    )
    raise SystemExit(0 if report["ok"] else 1)
