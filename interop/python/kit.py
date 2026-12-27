"""The PeerDrop v2 verification kit: checks any program that speaks /peerdrop/2, with no internet.

    uv run --project interop/python python interop/python/kit.py --role ROLE -- ADAPTER [ARGS]

ADAPTER is a command that drives your peer; docs/protocol/conformance.md says how to write one.
The report is one JSON object on stdout, or in the file of --report. Progress goes to stderr.
Exit codes: 0 every rule holds (or every check of --only), 1 a check failed, 2 the kit could not
run, 3 incomplete: nothing failed, but a rule that binds the peer was not shown to hold.
"""

import argparse
import asyncio
import difflib
import importlib.metadata
import json
import os
import platform
import shlex
import subprocess
import sys
import tempfile
import time
from copy import deepcopy
from fnmatch import fnmatchcase
from pathlib import Path

from blake3 import blake3
from iroh import iroh_ffi as iroh
from jsonschema import Draft202012Validator
from peerdrop_kit import checks, matrix
from peerdrop_kit.adapter import Unsupported
from peerdrop_kit.remote import Adapter, AdapterFailed, AdapterRun
from peerdrop_kit.script import FOLDER, Mismatch, Unheard, shown

VERSION = "1.1.0"
LIMIT = 150  # seconds for one check; one of them waits 60 s by itself
REPORT = json.loads((FOLDER / "../schema/conformance-report-v1.schema.json").read_text("utf-8"))
HERE = Path(__file__).resolve()


def joined(command) -> str:
    """A command line for the shell of this system."""
    return subprocess.list2cmdline(command) if os.name == "nt" else shlex.join(command)


def contract() -> str:
    """One digest over the specification, the schema, the vectors and the matrix."""
    files = [FOLDER / "../peerdrop-v2.md", FOLDER / "../schema/peerdrop-v2.schema.json", matrix.FILE]
    hasher = blake3()
    for file in [*files, *sorted(FOLDER.glob("*-v2.json"))]:
        text = file.read_text("utf-8")  # so that line ends do not matter
        hasher.update(blake3(text.encode()).digest())
    return hasher.hexdigest()


def plain(value):
    """A value as JSON can hold it."""
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, list):
        return [plain(v) for v in value]
    return shown(value) if isinstance(value, bytes) else value


def handed_off(scenario):
    """The same conversation for a peer that cannot see whether a file was saved (§6.8)."""
    steps = deepcopy(scenario["steps"])
    receiving = scenario["role"] == "acceptor"
    for step in steps:
        if "start" in step:
            receiving = step["start"].get("fetch", False)
        if not receiving:
            continue
        message = step.get("hear", {})
        if message.get("type") in ("complete", "delivery_status"):
            for item in message.get("items") or []:
                if item.get("status") == "saved":
                    item["status"] = "received"
        results = step.get("report", {}).get("items", {})
        for path, status in results.items():
            if status == "saved":
                results[path] = "received"
    return {**scenario, "steps": steps}


class Kit:
    def __init__(self, command, role, work, relay=None):
        self.command, self.role, self.work, self.relay = command, role, work, relay
        self.about, self.announced = {}, set()

    async def describe(self):
        log = self.work / "describe.log"
        adapter = await Adapter.start(self.command, log)
        try:
            self.about = await adapter.ask("describe")
        except AdapterFailed as e:
            raise AdapterFailed(f"the adapter: {e}. {log.read_text('utf-8', 'replace')[-2000:]}") from e
        finally:
            await adapter.crash()
        if self.about.get("storage") not in ("durable", "handed_off"):
            raise AdapterFailed("`describe` must say storage: durable or handed_off")

    async def listen(self):
        """Learns what the peer announces from its own hello, not from its adapter."""
        for check in checks.ALL:
            if check.id.startswith("experiments.") and check.side in matrix.ROLES[self.role]["sides"]:
                run = await self.play(check, "hello")
                self.announced |= set((run.hello or {}).get("capabilities", ()))

    async def play(self, check, folder=None, *, work=None):
        # A name that no message holds by chance.
        folder = (work or self.work) / f"local-{os.urandom(8).hex()}-{folder or 'check'}"
        folder.mkdir()
        scenario = check.scenario
        if self.about["storage"] == "handed_off":
            if check.durable:
                raise Unsupported("the peer hands its files off, so it shows no storage of its own")
            scenario = handed_off(scenario)
        run = AdapterRun(self.command, scenario, folder, self.relay, self.about["storage"])
        try:
            async with asyncio.timeout(LIMIT):
                await run.run()
        except Exception as e:
            e.log = run.log  # ty: ignore[missing-attribute]  # `why` reads it
            if folder.name.endswith("hello"):
                return run  # the checks will say what is wrong
            raise
        return run

    async def compute(self, check, work):
        vector = check.vector
        log = work / f"{check.id}.log"
        adapter = await Adapter.start(self.command, log)
        try:
            got = await adapter.ask("vector", kind=vector["kind"], input=vector["input"])
        except AdapterFailed as e:
            e.log = log  # ty: ignore[missing-attribute]  # `why` reads it
            raise
        finally:
            await adapter.crash()
        if got != vector["expected"]:
            raise Mismatch(f"{vector['kind']} of {json.dumps(vector['input'])}", vector["expected"], got)

    async def check(self, check) -> dict:
        # A Chromium profile per scenario adds up to gigabytes. Keep the files
        # through the retry and diagnosis, then release them before the next case.
        case = tempfile.TemporaryDirectory(dir=self.work, ignore_cleanup_errors=True)
        try:
            return await self._check(check, Path(case.name))
        finally:
            await asyncio.to_thread(case.cleanup)

    async def _check(self, check, work) -> dict:
        out = {"test_id": check.id, "status": "pass", "spec_section": check.section}
        started = time.monotonic()
        try:
            if check.experiment and check.experiment not in self.about.get("experiments", ()):
                raise Unsupported(f"the peer does not implement {check.experiment}")
            try:
                await (self.compute(check, work) if check.vector else self.play(check, work=work))
            except Unheard:  # a lost close proves nothing; twice is a failure
                await self.play(check, work=work)
        except Unsupported as e:
            out |= {"status": "unsupported", "reason": str(e)}
        except Exception as e:  # one broken answer must not cost the report of all the others
            out |= {"status": "fail", **self.why(check, e)}
        return out | {"seconds": round(time.monotonic() - started, 1)}

    def why(self, check, error: BaseException) -> dict:
        notes: list[str] = getattr(error, "__notes__", [])
        step = notes[0] if notes else ""
        where = f" ({step})" if step else ""
        match error:
            case Mismatch():
                said = {"reason": error.what + where, "expected": plain(error.expected), "actual": plain(error.actual)}
            case AdapterFailed():
                said = {
                    "reason": "the adapter failed" + where,
                    "expected": "an answer from the adapter",
                    "actual": str(error),
                }
            case TimeoutError():
                said = {
                    "reason": "the peer did nothing in time" + where,
                    "expected": step or "its next step",
                    "actual": "nothing",
                }
            case _:
                text = error.debug_message() if isinstance(error, iroh.IrohError) else error
                said = {
                    "reason": "the conversation broke off" + where,
                    "expected": step or "its next step",
                    "actual": f"{type(error).__name__}: {text}",
                }
        log = getattr(error, "log", None)
        if log and (text := log.read_text("utf-8", "replace").strip()):
            said["peer_log"] = text[-2000:]
        return said | {"next_command": self.again(check)}

    def again(self, check) -> str:
        # Good from every folder.
        command = [Path(c).resolve().as_posix() if Path(c).is_file() else c for c in self.command]
        kit = ["uv", "run", "--project", HERE.parent.as_posix(), "python", HERE.as_posix()]
        relay = ["--relay", self.relay] if self.relay else []
        return joined([*kit, "--role", self.role, *relay, "--only", check.id, "--", *command])


def selection(role, only) -> list:
    """The checks of a role in their order, or those that `only` names."""
    mine = {c.id for rule in matrix.RULES for c in matrix.checks_of(rule, role)}
    if not only:
        return [c for c in checks.ALL if c.id in mine]
    for pattern in only:
        if not any(fnmatchcase(id, pattern) for id in mine):
            near = difflib.get_close_matches(pattern, mine, 3)
            elsewhere = (
                "another role has it" if any(fnmatchcase(c.id, pattern) for c in checks.ALL) else f"near: {near}"
            )
            raise ValueError(f"{role} has no check {pattern}; {elsewhere}. --list shows them all")
    return [c for c in checks.ALL if c.id in mine and any(fnmatchcase(c.id, p) for p in only)]


def recovery(status):
    """Only the two crash checks can establish recovery for this report."""
    shown = {k: status.get(f"recovery.{v}", "not_run") for k, v in (
        ("saved_survives_a_crash", "a_saved_file_is_there_after_a_crash"),
        ("partial_survives_a_crash", "a_partial_file_is_used_after_a_crash"),
    )}  # fmt: skip
    return {"eligible": set(shown.values()) == {"pass"}, **shown}


async def run(args, command) -> dict:
    chosen = selection(args.role, args.only)
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    with tempfile.TemporaryDirectory(prefix="peerdrop-kit-", ignore_cleanup_errors=True) as work:
        kit = Kit(command, args.role, Path(work).resolve(), args.relay)
        await kit.describe()
        await kit.listen()
        gate, count = asyncio.Semaphore(args.jobs), 0
        # A check is only run if one of its rules can bind this peer.
        open_to = {
            c.id for rule in matrix.RULES for c in matrix.checks_of(rule, args.role)
            if rule.get("capability") in {None, *kit.announced}
        }  # fmt: skip

        async def one(check):
            nonlocal count
            if check.id in open_to:
                async with gate:
                    result = await kit.check(check)
            else:
                why = "the peer does not announce the capability that this is about"
                result = {"test_id": check.id, "status": "unsupported", "spec_section": check.section, "reason": why}
            count += 1
            print(f"[{count}/{len(chosen)}] {result['status']:11} {check.id}", file=sys.stderr, flush=True)
            return result

        results = await asyncio.gather(*map(one, chosen))
    status = {r["test_id"]: r["status"] for r in results}
    rules = []
    if args.only:
        end = "fail" if "fail" in status.values() else "partial"
    else:
        rules = [matrix.judge(rule, args.role, kit.announced, status) for rule in matrix.RULES]
        end = matrix.verdict(rules, kit.announced)
    return {
        "report_version": 1,
        "verdict": end,
        # A pass holds for what a program can see. These need a person, and never go unsaid.
        "by_hand": matrix.by_hand(rules, kit.announced),
        "role": args.role,
        "summary": {s: sum(r["status"] == s for r in results) for s in ("pass", "fail", "unsupported")},
        "peer": {**kit.about, "capabilities": sorted(kit.announced), "adapter": command},
        "kit": {"version": VERSION, "matrix": matrix.MATRIX["version"], "contract_blake3": contract()},
        "environment": {"system": platform.system(), "release": platform.release(), "machine": platform.machine(), "started": started},
        "tools": {"python": platform.python_version(), **{n: importlib.metadata.version(n) for n in ("iroh", "blake3", "jsonschema")}},
        "recovery": recovery(status),
        "rules": rules,
        # What needs work comes first.
        "checks": sorted(results, key=lambda r: ("fail", "unsupported", "pass").index(r["status"])),
    }  # fmt: skip


def parsed(argv):
    cut = argv.index("--") if "--" in argv else len(argv)
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--role", choices=matrix.ROLES, help="what your peer claims to be")
    parser.add_argument(
        "--only",
        action="append",
        metavar="TEST_ID",
        help="only this check, or those of a pattern such as 'limits.*'. May be repeated",
    )
    parser.add_argument(
        "--report",
        type=Path,
        metavar="FILE",
        help="write the report here; stdout then has only its summary and failures",
    )
    parser.add_argument(
        "--relay", metavar="URL", help="meet your peer at this relay too. A peer in a browser has no other way"
    )
    parser.add_argument("--jobs", type=int, default=8, help="how many checks run at once (default 8)")
    parser.add_argument("--list", action="store_true", help="print the checks of the role as JSON, and run none")
    parser.add_argument("--reservations", action="store_true", help="print the offline §11 name reservations as JSON")
    parser.add_argument(
        "--write-docs", action="store_true", help="write the table of the rules again from rules-v2.json"
    )
    args, command = parser.parse_args(argv[:cut]), argv[cut + 1 :]
    if args.reservations:
        if argv != ["--reservations"]:
            parser.error("use --reservations alone")
        return args, command
    if not args.write_docs and not args.role:
        parser.error("--role is missing")
    if not args.write_docs and not args.list and not command:
        parser.error("the adapter is missing: put its command after --")
    return args, command


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8")  # ty: ignore[missing-union-attribute]
    args, command = parsed(sys.argv[1:])
    if args.reservations:
        print((FOLDER / "experiments-v2.json").read_text("utf-8"), end="")
        return 0
    if args.write_docs:
        matrix.TABLE.write_text(matrix.table(), "utf-8", newline="\n")
        return 0
    try:
        if args.list:
            chosen = selection(args.role, args.only)
            print(json.dumps([{"test_id": c.id, "spec_section": c.section} for c in chosen], indent=1))
            return 0
        report: dict = asyncio.run(run(args, command))
    except (ValueError, AdapterFailed, Unsupported) as e:
        print(json.dumps({"error": str(e)}))
        return 2
    Draft202012Validator(REPORT).validate(report)
    if args.report:
        args.report.write_text(json.dumps(report, indent=1, ensure_ascii=False) + "\n", "utf-8")
        failed = [r for r in report["checks"] if r["status"] == "fail"]
        kept = ("verdict", "by_hand", "role", "summary")
        report = {**{k: report[k] for k in kept}, "failures": failed, "report": str(args.report)}
    print(json.dumps(report, indent=1, ensure_ascii=False))
    if report["verdict"] == "partial":
        return 3 if report["summary"]["unsupported"] else 0
    return {"pass": 0, "fail": 1, "incomplete": 3}[report["verdict"]]


if __name__ == "__main__":
    sys.exit(main())
