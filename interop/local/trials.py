"""trials.py - Run disposable, offline trials. Only the lab harness installs known test files.

python -I interop/local/trials.py
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))

import adapter
from engine import Replay, SAMPLE

HERE = Path(__file__).resolve().parent
BINDINGS = HERE.parents[1] / "docs/bindings"
RECORD = json.loads((BINDINGS / "upgrade-cases.json").read_bytes())
TRACES = json.loads((BINDINGS / "send-traces.json").read_bytes())
APP = HERE / "app.py"
FILE = bytes(range(256)) * 65
TREE = (b"first", bytes(range(256)) * 4)
UPLOAD = {
    "v": 1,
    "protocol": "localsend-v2.2",
    "release": "1.19.1",
    "version": "trial-1",
    "operation": "upload",
    "route": "loopback-https",
    "identity": "pinned-tls",
    "evidence": "http-200",
    "target": "receiver-a",
}
FETCH = {
    "v": 1,
    "protocol": "iroh-collection",
    "release": "0.37.3",
    "version": "trial-1",
    "operation": "fetch",
    "route": "loopback-direct",
    "identity": "expected-provider",
    "evidence": "collection-root",
    "target": "provider-b",
}


def digest(data):
    return sha256(data).hexdigest()


def install(folder, info, script):
    folder.mkdir(exist_ok=True)
    raw = (json.dumps(info, separators=(",", ":"), sort_keys=True) + "\n").encode()
    (folder / "manifest.json").write_bytes(raw)
    (folder / "helper.py").write_bytes(script)
    return adapter.Installation(folder, adapter.package_id(raw, script))


def editor(app, **example):
    result = subprocess.run(
        [sys.executable, "-I", "-B", app],
        cwd=app.parent,
        env={},
        input=json.dumps(example).encode(),
        capture_output=True,
        check=True,
        timeout=5,
    )
    return json.loads(result.stdout)


def ask(app, ready, request):
    return editor(app, ready=ready, request=request)


def describe(doc):
    """The local wrapper normalizes describe. A CLI does not offer the draft app protocol."""
    assert doc["ok"] and doc["v"] == 1
    return {
        "app": "peerdrop-app/1",
        "required": [],
        "operations": [row["command"].removeprefix("peerdrop ") for row in doc["commands"]],
    }


def policy(info):
    return {key: info[key] for key in ("operation", "route", "target", "identity", "evidence")}


def recorded_native():
    # The simulation's last native-only recording leaves external support to the wrapper.
    return RECORD["revisions"]["previous"]


def discovery(native, approved):
    return dict(native, operations=[*native["operations"], "external"], choices=adapter.catalog(approved))


def external(app, approved, selection, requirements, items, *, native=None, consent=True, **limits):
    ready = discovery(recorded_native() if native is None else native, approved)
    want = {"op": "external", "selection": selection, "consent": consent, "requirements": requirements}
    choice = ask(app, ready, want)
    if "stop" in choice:
        return choice["stop"], ()
    request = choice["request"]
    return adapter.transfer(
        approved, request["selection"], request["requirements"], items, consent=request["consent"], **limits
    )


def item(data, upload=False):
    return adapter.Item(len(data), digest(data), data if upload else None)


def helper_trial(folder, app, manifest, script, *, describe_native=recorded_native):
    # Consent names the exact approval. Updating requires an explicit new selection.
    before = digest(app.read_bytes())
    host = Path(adapter.__file__)
    original = digest(host.read_bytes())
    required = policy(manifest)
    upload = manifest["operation"] == "upload"
    items = [item(FILE, True)] if upload else [item(data) for data in TREE]

    native = describe_native()

    def picker(approved):
        ready = discovery(native, approved)
        return ask(app, ready, {"op": "picker"})

    def select(approved, pin, requirements, **options):
        return external(app, approved, pin, requirements, items, native=native, **options)

    assert picker([]) == {"native": True, "choices": {}}
    current = install(folder, manifest, script)
    assert picker([current]) == {"native": True, "choices": {current.pin: manifest}}
    assert select([], current.pin, required) == ("unavailable", ())
    assert select([current], current.pin, required, consent=False) == ("declined", ())
    impossible = dict(required, evidence="saved")
    assert select([current], current.pin, impossible) == ("unsupported", ())
    expected = ("acknowledged", ()) if upload else ("received", TREE)
    observed = select([current], current.pin, required, consent=True, timeout=20)
    assert observed == expected
    native = describe_native()
    assert picker([current]) == {"native": True, "choices": {current.pin: manifest}}
    assert select([current], current.pin, required, consent=False) == ("declined", ())
    new = install(folder, dict(manifest, version="trial-2"), script)
    assert not adapter.catalog([current])
    assert select([new], current.pin, required) == ("unavailable", ())
    assert picker([new])["choices"][new.pin]["version"] == "trial-2"
    assert select([new], new.pin, required, consent=False) == ("declined", ())
    assert select([new], new.pin, impossible) == ("unsupported", ())
    # A second, separately requested job exercises the new installation.
    assert select([new], new.pin, required, consent=True, timeout=20) == expected
    (folder / "helper.py").unlink()
    assert picker([new]) == {"native": True, "choices": {}}
    assert select([new], new.pin, required) == ("unavailable", ())
    assert before == digest(app.read_bytes()) and original == digest(host.read_bytes())
    return {
        "protocol": manifest["protocol"],
        "operation": manifest["operation"],
        "release": manifest["release"],
        "host_sha256": before,
        "adapter_host_sha256": original,
        "helper_sha256": digest(script),
        "package_sha256": current.pin,
        "adapter": manifest["version"],
        "updated_version": "trial-2",
        "updated": new.pin,
        "updated_outcome": expected[0],
        "removed": True,
        "outcome": observed[0],
    }


def native_case(home, app, first, decision, second):
    home.mkdir()
    engine = Replay(home, first, RECORD, TRACES)
    command = ask(app, engine.ready, RECORD["requests"]["send"])
    events = engine.run(command["request"], decision)
    delivery = command["request"]["delivery"]
    outcome = editor(app, event=events[-1], delivery=delivery)
    expected = {"decline": "declined", "cancel": "cancelled", "accept": "saved", "lose": "unconfirmed"}
    assert outcome["outcome"] == expected[decision]
    if decision == "lose":
        assert outcome["next"] == "check"
        # Drop the old instance. The only state carried across revisions is the same home.
        engine = Replay(home, second, RECORD, TRACES)
        check = ask(app, engine.ready, RECORD["requests"]["check"])
        reply = engine.run(check["request"])
        assert engine.run(command["request"], "accept") == []
        outcome = editor(app, event=reply[-1], delivery=delivery)
        assert outcome == {"outcome": "saved", "next": "stop"}
    else:
        assert outcome["next"] == "stop"
    assert engine.prompts.read_bytes() == b"asked\n"
    if decision in ("accept", "lose"):
        assert list(engine.inbox.iterdir()) == [engine.inbox / "sample.bin"]
        assert (engine.inbox / "sample.bin").read_bytes() == SAMPLE
    else:
        assert not engine.inbox.exists()
    return {"from": first, "to": second, "case": decision, "outcome": outcome["outcome"], "prompts": 1}


def compatibility_checks(root, app):
    checks = []
    for revision in ("oldest", "previous"):
        home = root / f"newer-on-{revision}"
        home.mkdir()
        engine = Replay(home, revision, RECORD, TRACES)
        assert ask(app, engine.ready, {"op": "external"}) == {"stop": "unsupported"}
        assert ask(app, engine.ready, dict(engine.send, mandatory="later")) == {"stop": "unsupported"}
        assert not engine.record.exists() and not engine.prompts.exists() and not engine.inbox.exists()
        checks.append(
            {
                "case": "newer-app-unsupported-op",
                "direction": f"newer-app-to-{revision}",
                "app": engine.ready["app"],
                "status": "unsupported",
                "outcome": "refused_before_offer",
                "prompts": 0,
            }
        )
    home = root / "incompatible-major"
    home.mkdir()
    engine = Replay(home, "current", RECORD, TRACES)
    assert ask(app, engine.ready | {"app": "peerdrop-app/2"}, engine.send) == {"stop": "unsupported"}
    assert ask(app, engine.ready | {"required": ["later"]}, engine.send) == {"stop": "unsupported"}
    assert not engine.record.exists() and not engine.prompts.exists() and not engine.inbox.exists()
    checks.append(
        {
            "case": "incompatible-major",
            "direction": "incompatible-major-to-current",
            "app": "peerdrop-app/2",
            "status": "unsupported",
            "outcome": "refused_before_offer",
            "prompts": 0,
        }
    )
    return checks


def run():
    if not __debug__:
        raise RuntimeError("checks require assertions")
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        app = root / "editor.py"
        app.write_bytes(APP.read_bytes())
        before = digest(app.read_bytes())
        results = []
        for first in RECORD["revisions"]:
            for decision in ("accept", "decline", "cancel", "lose"):
                for second in RECORD["revisions"] if decision == "lose" else [first]:
                    results.append(native_case(root / str(len(results)), app, first, decision, second))
        compatibility = compatibility_checks(root, app)
        helpers = []
        for info, program in ((UPLOAD, "upload.py"), (FETCH, "fetch.py")):
            helpers.append(helper_trial(root / "local", app, info, (HERE / program).read_bytes()))
        native_case(root / "after-removal", app, "current", "accept", "current")
        assert digest(app.read_bytes()) == before
        return {
            "scope": "simulation",
            "app": RECORD["revisions"]["current"]["app"],
            "host_sha256": before,
            "engine_sha256": digest((HERE / "engine.py").read_bytes()),
            "profiles": {k: digest(json.dumps(v, sort_keys=True).encode()) for k, v in RECORD["revisions"].items()},
            "direction": "host-to-engine",
            "wire": None,
            "native": results,
            "compatibility": compatibility,
            "helpers": helpers,
            "helper_status": "simulated",
        }


if __name__ == "__main__":
    print(json.dumps(run(), indent=2))
