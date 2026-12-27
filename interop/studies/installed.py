"""installed.py - Exercise the public local examples with the same binaries as the bridge studies.

sh interop/studies/isolated.sh installed localsend "$LOCALSEND" "$CLI"
sh interop/studies/isolated.sh installed sendme "$SENDME" "$CLI"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import json
import os
from pathlib import Path

from handoff import command, trial
from lab import check_lab

sys.path.insert(0, "/interop/local")
import trials

mode = os.environ["BRIDGE"]
check_lab(mode, bridge=True)
app = Path.cwd() / "editor.py"
app.write_bytes(trials.APP.read_bytes())
manifest = {"localsend": trials.UPLOAD, "sendme": trials.FETCH}[mode]
script = Path("/study", f"installed_{mode}.py").read_bytes()
report = trials.helper_trial(Path("installed"), app, manifest, script)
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
ready = trials.describe(command("sender", "describe"))
request = trials.ask(app, ready, trials.RECORD["requests"]["send"])["request"]
assert trial(request["delivery"], True, source, trials.FILE)
event = {"event": "ended", "delivery": request["delivery"], "outcome": "saved"}
assert trials.editor(app, event=event, delivery=request["delivery"]) == {"outcome": "saved", "next": "stop"}
assert trials.digest(app.read_bytes()) == report["host_sha256"]
print(json.dumps(dict(report, scope="loopback", verified_bytes=verified, native_after_removal="saved")))
