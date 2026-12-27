"""Sets up and measures the trial of docs/protocol/agent-build-trial.md: a fresh agent builds a PeerDrop peer.

    uv run --project interop/python python scripts/peerdrop-build-trial.py up DIR
    python scripts/peerdrop-build-trial.py logs DIR LOG...

`up` makes DIR anew, with only what the builder may read. The kit runs on the Python peer, so that one is there too,
but as bytecode without its source. `logs` counts tool calls, errors and tokens in Claude Code's session logs (JSONL),
and prints what a person has to judge: every tool call that names a place outside DIR, or an implementation of
PeerDrop. It ends with 1 if one of them names an implementation.
"""

import compileall
import json
import pathlib
import re
import shutil
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
GIVEN = [
    "llms.txt",
    "AGENTS.md",
    "docs/protocol/peerdrop-v2.md",
    "docs/protocol/conformance.md",
    "docs/protocol/conformance/*",
    "docs/protocol/schema/*",
    "docs/protocol/fixtures/*-v2.json",
    "docs/protocol/fixtures/scenarios.json",  # the kit loads it
    "skills/implement-peerdrop/SKILL.md",
    "interop/python/kit.py",
    "interop/python/peerdrop_kit/*.py",
    "interop/python/pyproject.toml",
    "interop/python/uv.lock",
]
# Our code, and the ways to look into the bytecode.
OURS = re.compile(
    r"crates[/\\]+peerdrop|peerdrop_py|Today20092|documents[/\\]+peerdrop|worktrees[/\\]+peerdrop"
    r"|\bmarshal\b|\bimport dis\b|-m dis\b|\buncompyle|\bdecompyle|\bpycdc\b",
    re.IGNORECASE,
)
PLACE = re.compile(r"(?<![A-Za-z0-9])(?:[A-Za-z]:[/\\]+|/[a-z]/|~/|\.\./\.\./)[^\s\"'|;<>)]*")


def up(folder):
    folder.mkdir(parents=True)
    for pattern in GIVEN:
        files = [f for f in ROOT.glob(pattern) if f.is_file()]
        assert files, pattern
        for file in files:
            to = folder / file.relative_to(ROOT)
            to.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(file, to)
    kit = folder / "interop/python"
    shutil.copytree(
        ROOT / "interop/python/peerdrop_py", kit / "peerdrop_py", ignore=shutil.ignore_patterns("__pycache__")
    )
    # `stripdir` keeps the path of this checkout out of tracebacks.
    assert compileall.compile_dir(kit / "peerdrop_py", quiet=1, legacy=True, stripdir=str(kit))
    for source in (kit / "peerdrop_py").rglob("*.py"):
        source.unlink()
    # Bytecode belongs to one version of Python.
    (kit / ".python-version").write_text("{}.{}.{}\n".format(*sys.version_info[:3]))
    (folder / "app").mkdir()


def calls(log):
    """Each tool call of a session log, its result, and the tokens of each answer of the model."""
    uses, results, tokens = {}, {}, {}
    for line in log.read_text("utf-8").splitlines():
        message = json.loads(line).get("message") or {}
        if usage := message.get("usage"):
            tokens[message["id"]] = usage  # one answer is in several lines
        content = message.get("content")
        for block in content if isinstance(content, list) else []:
            if block["type"] == "tool_use":
                uses[block["id"]] = block["name"], block["input"]
            elif block["type"] == "tool_result":
                results[block["tool_use_id"]] = block
    return uses, results, tokens


def outside(given, folder):
    """The places that a tool call names and that are not in the folder of the trial."""
    home = folder.as_posix().lower()
    homes = home, f"/{home[0]}{home[2:]}"
    text = "\n".join(str(v) for v in given.values())
    found = (p.replace("\\", "/").replace("//", "/") for p in PLACE.findall(text))
    return sorted({p for p in found if not p.lower().startswith(homes)})


def logs(folder, files):
    bad = False
    for log in files:
        uses, results, tokens = calls(pathlib.Path(log))
        names = [name for name, _ in uses.values()]
        print(json.dumps({
            "log": pathlib.Path(log).name,
            "tool_calls": len(names),
            "by_tool": {n: names.count(n) for n in sorted(set(names))},
            "tool_errors": sum(bool(r.get("is_error")) for r in results.values()),
            "answers": len(tokens),
            "tokens": {k: sum(u.get(k) or 0 for u in tokens.values()) for k in (
                "input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")},
        }, indent=1))  # fmt: skip
        for name, given in uses.values():
            # Only what it asks for counts: a file that it writes may speak of anything.
            asked = {k: v for k, v in given.items() if k not in ("content", "old_string", "new_string", "description")}
            if ours := sorted({m.group() for m in OURS.finditer(json.dumps(asked))}):
                bad = True
                print("OURS", ours, name, json.dumps(asked)[:600])
            elif places := outside(asked, folder):
                print("outside", places, name)
    return bad


def main():
    match sys.argv[1:]:
        case ["up", folder]:
            return up(pathlib.Path(folder).resolve())
        case ["logs", folder, *files] if files:
            return int(logs(pathlib.Path(folder).resolve(), files))
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    sys.exit(main())
