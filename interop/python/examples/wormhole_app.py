"""A small app that sends and receives with the released `peerdrop wormhole` command.

Type `cancel` and press Enter while a transfer runs to stop it.
It never asks peerdrop for anything not in its released JSON interface.

Example:
    python wormhole_app.py --peerdrop /path/to/peerdrop \\
        --server ws://127.0.0.1:4000/v1 --relay 127.0.0.1:4001 send ./report.pdf
    python wormhole_app.py --peerdrop /path/to/peerdrop \\
        --server ws://127.0.0.1:4000/v1 --relay 127.0.0.1:4001 receive --into ./inbox
"""

import argparse
import json
import os
import signal
import subprocess
import sys
import threading


def command_for(peerdrop):
    # A .py path lets the offline test stand in a fake program.
    return [sys.executable, peerdrop] if peerdrop.endswith(".py") else [peerdrop]


def supported(peerdrop, env):
    """Refuse before anything starts when this peerdrop has no Wormhole commands."""
    try:
        done = subprocess.run(
            [*command_for(peerdrop), "describe", "--brief", "wormhole"],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        reply = json.loads(done.stdout)
    except (OSError, subprocess.TimeoutExpired, ValueError):
        return False
    names = {c.get("command") for c in reply.get("commands", [])}
    return (
        reply.get("ok") is True
        and {
            "peerdrop wormhole send",
            "peerdrop wormhole receive",
        }
        <= names
    )


def cancel_thread(child, asked):
    def watch():
        for line in sys.stdin:
            if line.strip().lower() == "cancel":
                asked.set()
                if child.poll() is None:
                    if os.name == "nt":
                        subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], capture_output=True)
                    else:
                        child.send_signal(signal.SIGINT)
                return

    threading.Thread(target=watch, daemon=True).start()


def explain(kind, final, asked):
    if final is None:
        if asked:
            return False, "stopped here before peerdrop reported: not confirmed, files may be partly there."
        return False, "failed: peerdrop ended without a JSON reply."
    if kind == "send":
        if final.get("state") == "acknowledged":
            return True, "confirmed: the other program said it has every item. This is not a PeerDrop receipt."
        if final.get("reason") == "unconfirmed":
            return (
                False,
                "not confirmed: bytes were sent, but the other program did not say it has them. Check there before sending again.",
            )
        if final.get("reason") == "cancelled":
            return False, "cancelled: stopped here; any bytes already sent are not confirmed."
        if final.get("reason") == "code_wrong":
            return False, "refused: a wrong code was typed, which ends this one; send again."
        if final.get("reason") == "timeout":
            return False, "stopped: the time was up; nothing is confirmed."
    else:
        saved = ", ".join(final.get("saved") or [])
        # The reply lists only the first paths, and counts the others.
        if more := (final.get("dropped") or {}).get("saved"):
            saved += f" and {more} more"
        if final.get("state") == "arrived":
            return True, "confirmed: checked and saved in " + saved
        if saved:
            # A folder is saved file by file, so a stop can leave some of them there.
            why = final.get("reason") or "unknown reason"
            return False, f"not complete ({why}): only these were checked and saved: {saved}"
        if final.get("reason") == "code_wrong":
            return False, "refused: that code is wrong or was used; nothing was written."
        if final.get("reason") == "cancelled":
            return False, "cancelled: nothing was published; partial bytes may be in the PeerDrop home."
        if final.get("reason") == "timeout":
            return False, "stopped: the time was up; nothing was published."
    why = final.get("reason") or "unknown reason"
    return False, f"not done ({why}): {final.get('message', '')}".strip()


def run(argv, env, code=None):
    child = subprocess.Popen(
        argv,
        env=env,
        stdin=subprocess.PIPE if code is not None else subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if code is not None:
        assert child.stdin is not None
        child.stdin.write(code + "\n")
        child.stdin.close()
    assert child.stdout is not None
    asked, final = threading.Event(), None
    cancel_thread(child, asked)
    for line in child.stdout:
        try:
            reply = json.loads(line)
        except ValueError:
            continue
        if reply.get("event") == "code" and "code" in reply:
            print(f"Code: {reply['code']}", flush=True)
        elif reply.get("event") != "code":
            final = reply
    child.wait()
    return child.returncode, final, asked.is_set()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peerdrop", required=True, help="path to the released peerdrop program")
    parser.add_argument("--server", required=True, help="mailbox URL; use your own for a local lab")
    parser.add_argument("--relay", required=True, help="transit relay HOST:PORT")
    parser.add_argument("--timeout", default="10m", help="bounded wait, for example 10m")
    commands = parser.add_subparsers(dest="kind", required=True)
    send = commands.add_parser("send", help="make a code and send files or a folder")
    send.add_argument("paths", nargs="+")
    receive = commands.add_parser("receive", help="ask for a code and receive into a folder")
    receive.add_argument("--into", required=True)
    receive.add_argument("--max-bytes", type=int)
    args = parser.parse_args()
    peerdrop = args.peerdrop
    env = dict(os.environ)
    if not supported(peerdrop, env):
        print(
            "refused: this peerdrop has no Magic Wormhole commands (0.3.2 or later is needed). Nothing was started.",
            file=sys.stderr,
        )
        return 2
    peer = command_for(peerdrop)
    common = ["--server", args.server, "--relay", args.relay, "--timeout", args.timeout]
    if args.kind == "send":
        argv = [*peer, "wormhole", "send", *args.paths, *common]
        code = None
    else:
        print("Enter the code:", flush=True)
        code = sys.stdin.readline().strip()
        if not code:
            print("refused: no code was typed. Nothing was started.", file=sys.stderr)
            return 2
        argv = [*peer, "wormhole", "receive", "--code", "-", "--into", args.into, *common]
        if args.max_bytes is not None:
            argv += ["--max-bytes", str(args.max_bytes)]
    status, final, asked = run(argv, env, code)
    good, message = explain(args.kind, final, asked)
    print(message, flush=True)
    return 0 if good else (status or 1)


if __name__ == "__main__":
    raise SystemExit(main())
