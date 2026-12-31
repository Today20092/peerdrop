"""Makes the published reports again: docs/protocol/compatibility.

    uv run --frozen --project interop/python python interop/python/compatibility.py

It builds `peerdrop`, runs the kit against three peers and writes one JSON report for each role, and
the results in the README beside them. It needs uv, Rust and a checkout without changes. A check that
fails is written down like any other. `--write-docs` makes the README, dashboard and badges from the
reports again. `--check-reports` fails when a published report does not match the current contract
digest.

    ... compatibility.py --out FOLDER [--browser | --browser-full]

writes the reports to FOLDER instead, and leaves the README alone: compare.py compares two such
folders. `--browser` also builds the web page and runs some of the kit's checks on it in Chromium,
as BROWSER says. That needs what the web page needs in scripts/check.py. --browser-full
runs all checks in both storage modes, including public vectors in a test-only wasm build.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from jsonschema import Draft202012Validator
from kit import REPORT, contract
from peerdrop_kit import matrix

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "docs/protocol/compatibility"
MARK = "<!-- The rest is made by interop/python/compatibility.py. -->\n"
PROGRAM = "target/debug/peerdrop"
VECTORS = "target/debug/examples/kit_vectors"
APP = "interop/clean-room/app"
CLEAN_ROOM = ["uv", "run", "--frozen", "--project", APP, "python", f"{APP}/adapter.py"]
REPORTS = {
    "peerdrop-cli": ("agent-cli", ["python", "interop/python/adapters/peerdrop_cli.py", PROGRAM, VECTORS]),
    "peerdrop-py": ("full-peer", ["python", "interop/python/adapters/python_peer.py"]),
    "clean-room-sender": ("minimal-sender", CLEAN_ROOM),
    "clean-room-receiver": ("minimal-receiver", CLEAN_ROOM),
}
WEB = "target/web"
BROWSER_PEER = ["python", "interop/python/adapters/browser_peer.py", WEB]
# A few checks of the browser peer: all of them take half an hour. The rest are not shown.
SOME = ["storage.*", "scenario.a_file_arrives", "scenario.a_file_is_sent", "scenario.received_is_not_called_saved"]
SOME += ["scenario.a_declined_hello", "scenario.empty_files_and_folders_arrive", "scenario.transfers_run_side_by_side"]
BROWSER = {
    "browser-durable": (
        BROWSER_PEER,
        [*SOME, "recovery.*", "scenario.a_sender_cancels", "scenario.each_transfer_has_its_own_receipt"],
    ),
    "browser-handed_off": ([*BROWSER_PEER, "--downloads"], SOME),
}
ALL_REPORTS = (*REPORTS, *BROWSER)
# What must never be published: a path of this computer, an address, a token, a peer id.
PRIVATE = re.compile(
    r"\b[A-Za-z]:[\\/]|/(?:home|Users|root|tmp|var)/|\bpdt_|\b\d{1,3}(?:\.\d{1,3}){3}\b|\b[0-9a-f]{64}\b|\b[a-z2-7]{52}\b"
)


def published(report, adapter, commit) -> dict:
    """The report without what differs each time or is about this computer."""
    role = report["role"]
    report["peer"] |= {"adapter": adapter, "commit": commit}
    # WSL appends a fourth number to the kernel version. Separate it before checking for addresses.
    env = report["environment"]
    if env["system"] == "Linux":
        wsl = re.fullmatch(r"([0-9]+\.[0-9]+\.[0-9]+)\.([0-9]+)-microsoft-standard-WSL2", env["release"])
        if wsl:
            env["release"] = f"{wsl[1]} (WSL2 build {wsl[2]})"
    for check in report["checks"]:
        check.pop("seconds", None)
        if check["status"] == "fail":
            # What a peer said in its trouble may hold anything, so none of it is copied.
            only = ["--role", role, "--only", check["test_id"], "--", *adapter]
            again = ["uv", "run", "--frozen", "--project", "interop/python", "python", "interop/python/kit.py"]
            check.pop("peer_log", None)
            check |= {
                "reason": "the peer did not do what the check expects",
                "expected": "run next_command to see it",
                "actual": "run next_command to see it",
                "next_command": " ".join([*again, *only]),
            }
    Draft202012Validator(REPORT).validate(report)
    text = json.dumps({**report, "kit": report["kit"] | {"contract_blake3": ""}})
    if PRIVATE.search(text):
        raise ValueError(f"{role}: not published, as the report may hold private data")
    return report


def results(reports) -> str:
    """The reports for a reader. What did not pass takes the most room."""
    rules = {r["id"]: r for r in matrix.RULES}
    one = next(iter(reports.values()))
    out = [
        "## Results", "",
        f"Kit {one['kit']['version']}, rules {one['kit']['matrix']}, contract `{one['kit']['contract_blake3'][:12]}`. "
        f"Commit `{one['peer']['commit'][:12]}`, {one['environment']['system']} {one['environment']['release']}, "
        f"{one['environment']['started'][:10]}.", "",
        "| Report | Role | Verdict | Checks: pass | fail | unsupported | Rules: pass | fail | unsupported | by hand only |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]  # fmt: skip
    for name, r in reports.items():
        count = [sum(x["status"] == s for x in r["rules"]) for s in ("pass", "fail", "unsupported", "by_hand")]
        cells = [f"[{name}]({name}.json)", f"`{r['role']}`", f"**{r['verdict']}**", *r["summary"].values(), *count]
        out.append(f"| {' | '.join(map(str, cells))} |")
    for name, r in reports.items():
        checks = {c["test_id"]: c for c in r["checks"]}
        out += ["", f"### What {name} did not show", ""]
        absent, rows = {}, []
        for rule in r["rules"]:
            # The reports may be older than the rules: a rule can be gone, or be new.
            if rule["status"] not in ("fail", "unsupported") or rule["id"] not in rules:
                continue
            # A check added since the report was made is not in it.
            mine = [checks[c.id] for c in matrix.checks_of(rules[rule["id"]], r["role"]) if c.id in checks]
            capability = rules[rule["id"]].get("capability")
            if rule["status"] == "unsupported" and capability and capability not in r["peer"]["capabilities"]:
                absent.setdefault(capability, []).append(f"`{rule['id']}`")
                continue
            bad = [c for c in mine if c["status"] == rule["status"]]
            why = [f"`{c['test_id']}`" for c in bad] if rule["status"] == "fail" else sorted({c["reason"] for c in bad})
            # A rule may wait for the kit itself, and then no check of it says why.
            why = "; ".join(why) or rule["reason"]
            passed = sum(c["status"] == "pass" for c in mine)
            # What a peer announces binds it, whatever its role.
            level = "optional, announced" if capability and rule["level"] == "optional" else rule["level"]
            rows.append(
                f"| `{rule['id']}` | {rules[rule['id']]['rule']} | {level} "
                f"| **{rule['status']}** | {passed} of {len(mine)} | {why} |"
            )
        if rows:
            out += [
                "| Rule | What it says | Level | Result | Checks passed | Why |",
                "| --- | --- | --- | --- | --- | --- |",
                *rows,
            ]
        if absent:
            out += [""] if rows else []
            out += ["It has no support for these optional capabilities, so their rules were not checked:", ""]
            out += [f"- `{capability}`: {', '.join(ids)}" for capability, ids in absent.items()]
        if not rows and not absent:
            out.append("Nothing, but for the rules below.")
    out += [
        "", "### What only a person can check", "",
        "The kit cannot check these rules, or only a part of them. **No report here says that a person did.** [What an agent found](hand-checks.md) stands apart.", "",
        f"| Rule | How to check it | {' | '.join(reports)} |", "| --- | --- |" + " --- |" * len(reports),
    ]  # fmt: skip
    words = {"by_hand": "by hand", "pass": "rest by hand", "inapplicable": "–"}
    for id, rule in rules.items():
        if "by_hand" in rule:
            status = [
                next((x["status"] for x in r["rules"] if x["id"] == id), "not in this report") for r in reports.values()
            ]
            out.append(f"| `{id}` | {rule['by_hand']} | {' | '.join(words.get(s, s) for s in status)} |")
    return "\n".join(out) + "\n"


def readme(reports) -> str:
    return (OUT / "README.md").read_text("utf-8").split(MARK)[0] + MARK + "\n" + results(reports)


def stored() -> dict:
    return {name: json.loads((OUT / f"{name}.json").read_text("utf-8")) for name in REPORTS}


def stale_reports(folder=OUT) -> list:
    want = contract()
    stale = []
    for name in ALL_REPORTS:
        try:
            report = json.loads((folder / f"{name}.json").read_text("utf-8"))
            have = report["kit"]["contract_blake3"]
        except (OSError, ValueError, KeyError, TypeError):
            have = None
        if have != want:
            stale.append(name)
    return stale


def write_docs():
    reports = stored()
    (OUT / "README.md").write_text(readme(reports), "utf-8", newline="\n")
    import registry

    data = registry.directory()
    (OUT / "dashboard.md").write_text("\n".join(registry.table(data)) + "\n", "utf-8", newline="\n")
    badges = OUT / "badges"
    for old in badges.glob("*.svg"):  # a pair's badge is named by its digest
        old.unlink()
    for name, svg in registry.badges(data):
        (badges / name).write_text(svg, "utf-8", newline="\n")


def git(*args) -> str:
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()


def page(target, *, vectors=False) -> Path:
    """Builds the web page and its tool as scripts/check.py does. Returns the tool."""
    sys.path.insert(0, str(ROOT / "scripts"))
    from check import WASM, wasm_tools

    env, missing = wasm_tools()
    if missing:
        sys.exit(missing)
    cargo = ["cargo", "build", "--locked", "-p", "peerdrop-web"]
    features = ["--features", "kit-vectors"] if vectors else []
    subprocess.run([*cargo, *features, "--release", "--target", WASM], cwd=ROOT, env=os.environ | env, check=True)
    subprocess.run([*cargo, "--example", "web"], cwd=ROOT, check=True)
    tool = (target / "debug/examples/web").with_suffix(".exe" if os.name == "nt" else "")
    site = target / ("web-kit" if vectors else "web")
    subprocess.run([tool, "bundle", target / WASM / "release/peerdrop_web.wasm", site], cwd=ROOT, check=True)
    return tool


def make(out=OUT, browser=False, *, full=False):
    if changed := git("status", "--porcelain", "--", ".", ":!docs/protocol/compatibility"):
        sys.exit(f"commit first, so that the reports can name what they are about:\n{changed}")
    commit = git("rev-parse", "HEAD")
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "peerdrop-cli", "--bins", "--example", "kit_vectors"], cwd=ROOT, check=True
    )
    target = Path(ROOT, os.environ.get("CARGO_TARGET_DIR", "target"))
    program = (target / "debug" / Path(PROGRAM).name).with_suffix(".exe" if os.name == "nt" else "")
    paths = {
        PROGRAM: program,
        VECTORS: program.parent / "examples" / ("kit_vectors" + program.suffix),
        WEB: target / ("web-kit" if full else "web"),
    }
    # Half of the kit's own number, so that a busy computer does not look like a slow peer.
    runs = [(name, role, adapter, ["--jobs", "4"]) for name, (role, adapter) in REPORTS.items()]
    relay = None
    if browser:
        tool = page(target, vectors=full)
        relay = subprocess.Popen([tool, "relay"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert relay.stdin and relay.stdout  # both are pipes
        there = ["--relay", relay.stdout.readline().strip(), "--jobs", "2" if full else "1"]
        for name, (adapter, only) in BROWSER.items():
            if full:
                runs.append((name, "browser-peer", [*adapter, "--vectors"], there))
            else:
                subset = [x for id in only for x in ("--only", id)]
                runs.append((name, "browser-peer", adapter, [*there, *subset]))
    made = {}
    try:
        with tempfile.TemporaryDirectory() as work:
            for name, role, adapter, more in runs:
                print(f"{name}, {role}", file=sys.stderr, flush=True)
                file = Path(work, name)
                command = [str(paths.get(part, part)) for part in adapter]
                kit = [sys.executable, "interop/python/kit.py", "--role", role, *more, "--report", str(file)]
                done = subprocess.run(
                    [*kit, "--", *command], cwd=ROOT, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL, text=True
                )
                if not file.exists():
                    sys.exit(f"the kit could not run: {done.stdout}")
                made[name] = published(json.loads(file.read_text("utf-8")), adapter, commit)
    finally:
        if relay and relay.stdin:
            relay.stdin.close()
            relay.wait()
    out.mkdir(parents=True, exist_ok=True)
    for name, report in made.items():
        text = json.dumps(report, indent=1, ensure_ascii=False) + "\n"
        (out / f"{name}.json").write_text(text, "utf-8", newline="\n")
        print(name, report["verdict"], report["summary"])


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    args = sys.argv[1:]
    if len(args) >= 2 and args[0] == "--out" and args[2:] in ([], ["--browser"], ["--browser-full"]):
        make(Path(args[1]).resolve(), browser=bool(args[2:]), full="--browser-full" in args[2:])
        sys.exit()
    if args not in ([], ["--write-docs"], ["--check-reports"]):
        sys.exit(__doc__)
    if not args:
        make()
    if args == ["--check-reports"]:
        if stale := stale_reports():
            sys.exit(f"stale compatibility reports for contract {contract()[:12]}: {', '.join(stale)}")
        sys.exit()
    write_docs()
