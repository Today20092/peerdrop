"""installed.py - Exercise the public local examples with the same binaries as the bridge studies.

sh interop/studies/isolated.sh installed localsend "$LOCALSEND" "$CLI"
sh interop/studies/isolated.sh installed sendme "$SENDME" "$CLI"
Append "$OTHER" "$OTHER_SHA256" forward (or reverse) to replace the CLI mid-trial.
For a 0.3.0 or 0.3.1 second executable, append its version after the direction. The default is 0.2.0.
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import json
import os
from pathlib import Path

from handoff import command, trial
from lab import check_binary, check_lab

sys.path.insert(0, "/interop/local")
sys.path.insert(0, "/interop/python")
import kit
import trials

mode = os.environ["BRIDGE"]
check_lab(mode, bridge=True)
pins = json.loads(Path("/targets.json").read_bytes())
release = pins["native"]
first = second = ("/peerdrop", release["binary_sha256"], release["release"])
if "OTHER_SHA256" in os.environ:
    other = os.environ["OTHER_SHA256"]
    assert other != first[1]
    check_binary("/other", other)
    second = ("/other", other, os.environ["OTHER_VERSION"])
    if os.environ["DIRECTION"] == "reverse":
        first, second = second, first

programs = iter((first, second))


def describe_native():
    program, _, version = next(programs)
    doc = command("sender", "describe", program=program)
    assert doc["version"] == version and "/peerdrop/2" in doc["protocols"]
    return trials.describe(doc)


app = Path.cwd() / "editor.py"
app.write_bytes(trials.APP.read_bytes())
manifest = {"localsend": trials.UPLOAD, "sendme": trials.FETCH}[mode]
script = Path("/study", f"installed_{mode}.py").read_bytes()
report = trials.helper_trial(Path("installed"), app, manifest, script, describe_native=describe_native)
# Check the actual receiver separately from the helper reply.
if mode == "localsend":
    for run in ("first", "second"):
        dest = Path(run) / "match"
        assert list(dest.iterdir()) == [dest / "sample.bin"]
        assert (dest / "sample.bin").read_bytes() == trials.FILE
    verified = [len(trials.FILE)]
else:
    verified = [len(part) for part in trials.TREE]
# After removal, use only the public CLI, with a fresh receiver and a separate prompt.
source = Path("native.bin")
source.write_bytes(trials.FILE)
ready = trials.describe(command("sender", "describe", program=second[0]))
request = trials.ask(app, ready, trials.RECORD["requests"]["send"])["request"]
assert trial(request["delivery"], True, source, trials.FILE, program=second[0])
event = {"event": "ended", "delivery": request["delivery"], "outcome": "saved"}
assert trials.editor(app, event=event, delivery=request["delivery"]) == {"outcome": "saved", "next": "stop"}
assert trials.digest(app.read_bytes()) == report["host_sha256"]
report.update(
    scope="loopback",
    app=ready["app"],
    cli_v=1,
    from_version=first[2],
    from_sha256=first[1],
    to_version=second[2],
    to_sha256=second[1],
    wire="/peerdrop/2",
    contract_blake3=kit.contract(),
    target_sha256=pins["targets"][mode]["lab"]["binary_sha256"],
    verified_bytes=verified,
    native_after_removal="saved",
    native_verified_bytes=len(trials.FILE),
    prompts=1,
)
print(json.dumps(report))
