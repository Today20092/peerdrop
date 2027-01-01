"""The library as a registry hands it out: a program outside this checkout needs nothing else from here.

`cargo` reads the packages and builds none. `scripts/sdk_package.py` builds the program too.
"""

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
import zipfile
from pathlib import Path

import pytest
import registry
import release_docs

ROOT = Path(__file__).resolve().parents[3]
CI = bool(os.getenv("CI"))  # It has the JavaScript tools, so a test that misses them fails there.
spec = importlib.util.spec_from_file_location("sdk_package", ROOT / "scripts" / "sdk_package.py")
assert spec and spec.loader
sdk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sdk)


def test_the_library_and_command_ship_together():
    for path, expected in release_docs.pages().items():
        assert path.read_text("utf-8") == expected, f"refresh {path.name} with interop/python/release_docs.py"


def test_the_release_bot_commits_every_page_that_it_refreshes():
    workflow = (ROOT / ".github/workflows/release-pr.yml").read_text("utf-8")
    (added,) = re.findall(r"git add -u -- ((?:.*\\\n)*.*)", workflow)
    pages = {path.relative_to(ROOT).as_posix() for path in release_docs.pages()}
    assert pages == set(added.replace("\\\n", " ").split())


def test_release_pages_require_matching_pre_1_0_versions(tmp_path, monkeypatch):
    monkeypatch.setattr(registry, "ROOT", tmp_path)
    for source in [
        *(ROOT / name for name in release_docs.REFERENCES),
        ROOT / "interop/python/pyproject.toml",
        *ROOT.glob("crates/*/Cargo.toml"),
    ]:
        target = tmp_path / source.relative_to(ROOT)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)

    library = tmp_path / "crates/peerdrop/Cargo.toml"
    cli = tmp_path / "crates/peerdrop-cli/Cargo.toml"

    def propose(version, dependency, for_tests=None):
        library.write_text(f'package.version = "{version}"')
        cli.write_text(
            f'package.version = "{version}"\ndependencies.peerdrop.version = "{dependency}"\n'
            f'dev-dependencies.peerdrop.version = "{for_tests or dependency}"'
        )
        return release_docs.pages()

    for other in ["=0.99.0", "0.99.1"]:
        with pytest.raises(ValueError, match="same version"):
            propose("0.99.1", other)
        with pytest.raises(ValueError, match="same version"):
            propose("0.99.1", "=0.99.1", for_tests=other)
    pages = propose("0.99.1", "=0.99.1")
    assert all("0.99.1" in page for page in pages.values())
    assert "tag `v0.99.1`" in pages[tmp_path / "docs/versioning.md"]
    guide = pages[tmp_path / "docs/protocol/minimal-v2.md"]
    assert set(re.findall(r"0\.[0-9]+\.[0-9]+", guide)) == {"0.99.1"}
    with pytest.raises(ValueError, match="owner"):
        propose("1.0.0", "=1.0.0")


def test_example_explains_how_to_run_before_installing_the_wheel(tmp_path):
    example = ROOT / "interop/python/examples/packed_pair.py"
    out = subprocess.check_output([sys.executable, "-I", "-S", example, "--help"], cwd=tmp_path, timeout=10)
    assert b"python -I packed_pair.py PATH_TO_SWAP" in out
    assert not list(tmp_path.iterdir())


@pytest.mark.parametrize("case", ["existing", "missing-bun"])
def test_preflight_precedes_any_build(case, tmp_path, monkeypatch, capsys):
    out = tmp_path if case == "existing" else tmp_path / "new"
    monkeypatch.setattr(sys, "argv", ["sdk_package", "--out", str(out), "--node", __file__])
    monkeypatch.setattr(sdk.shutil, "which", lambda name: None if case == "missing-bun" and name == "bun" else name)
    monkeypatch.setattr(sdk, "pack", lambda *_: pytest.fail("started a build"))
    with pytest.raises(SystemExit):
        sdk.main()
    assert ("exists" if case == "existing" else "bun") in capsys.readouterr().err


@pytest.fixture(scope="module")
def crate(tmp_path_factory):
    return sdk.pack(ROOT, tmp_path_factory.mktemp("packed"))


def test_a_failed_package_says_what_cargo_said(tmp_path):
    (tmp_path / "Cargo.toml").write_text("not a manifest", "utf-8")
    with pytest.raises(SystemExit, match=r"(?s)cargo package failed.*not a manifest"):
        sdk.pack(tmp_path, tmp_path / "target")


@pytest.fixture
def package(crate, tmp_path):
    return sdk.unpack(crate, tmp_path / "unpacked")


def test_a_program_outside_the_checkout_takes_only_the_package_from_disk(package, tmp_path):
    for name in ["Cargo.lock", "README.md", "examples/swap.rs", "src/lib.rs", "src/v2/words.txt"]:
        assert (package / name).is_file(), name
    program = sdk.consumer(package, tmp_path / "program")
    assert not program.is_relative_to(ROOT)
    assert sdk.strangers(program, package) == []


def test_a_sibling_that_the_package_does_not_hold_is_found(package, tmp_path):
    sibling = tmp_path / "sibling"
    (sibling / "src").mkdir(parents=True)
    (sibling / "src" / "lib.rs").touch()
    (sibling / "Cargo.toml").write_text('[package]\nname = "sibling"\nversion = "0.0.0"\n')
    with (package / "Cargo.toml").open("a") as manifest:
        manifest.write(f"\n[dependencies.sibling]\npath = '{sibling}'\n")
    program = sdk.consumer(package, tmp_path / "program")
    assert [Path(path) for path in sdk.strangers(program, package)] == [sibling / "Cargo.toml"]


def test_a_library_from_the_checkout_does_not_pass_for_the_package(package, tmp_path):
    program = sdk.consumer(package, tmp_path / "program")
    other = shutil.copytree(package, tmp_path / "other")
    with pytest.raises(SystemExit, match="does not use the unpacked library"):
        sdk.strangers(program, other)


def test_only_the_peer_and_its_metadata_ship_in_the_wheel(tmp_path):
    with zipfile.ZipFile(sdk.wheel(tmp_path)) as wheel:
        names = set(wheel.namelist())
        assert "peerdrop_py/v2/session.py" in names
        assert "peerdrop_py/v2/words.txt" in names
        assert "peerdrop_py/__main__.py" in names
        [metadata] = [n for n in names if n.endswith(".dist-info/METADATA")]
        assert b"Requires-Dist: cryptography" in wheel.read(metadata)
        assert all(name.startswith("peerdrop_py/") or ".dist-info/" in name for name in names)
        for license in ("LICENSE-MIT", "LICENSE-APACHE"):
            [name] = [n for n in names if n.endswith("/licenses/" + license)]
            assert wheel.read(name) == (ROOT / license).read_bytes()


@pytest.fixture(scope="module")
def node_package(tmp_path_factory):
    if not CI and (not shutil.which("pnpm") or not (ROOT / "site/node_modules/tsrs").is_dir()):
        pytest.skip("install the locked site tools with pnpm")
    return sdk.node_package(tmp_path_factory.mktemp("consumer"), "0.0.0")


def test_node_consumer_installs_only_compiled_code_types_and_licenses(node_package):
    packed = node_package
    with tarfile.open(packed) as tar:
        assert set(tar.getnames()) == {
            f"package/{name}" for name in ("index.js", "index.d.ts", "LICENSE-MIT", "LICENSE-APACHE", "package.json")
        }
    manifest = json.loads((packed.parent / "node_modules/peerdrop-local/package.json").read_text("utf-8"))
    assert manifest["version"] == "0.0.0" and manifest["private"] is True
    assert not manifest.get("dependencies")


@pytest.fixture(scope="module")
def node():
    program = shutil.which("node")
    # Node 22.18 and later run TypeScript without a build.
    if not program or subprocess.check_output([program, "-p", "process.features.typescript"]).strip() != b"strip":
        assert not CI, "Node.js 22.18 or later is missing"
        pytest.skip("install Node.js 22.18 or later")
    return program


CLI_VERSION = tomllib.loads((ROOT / "crates/peerdrop-cli/Cargo.toml").read_text("utf-8"))["package"]["version"]


@pytest.mark.parametrize(
    ("reply", "outcome"),
    [
        # Node stands in for the command. It passes the version check, then cannot run `check`.
        *(
            ({"ok": True, "v": 1, "version": version}, "unconfirmed")
            for version in sorted({CLI_VERSION, "0.2.0", "0.2.12", "0.3.0", "0.3.1", "0.3.12"})
        ),
        ({"ok": True, "v": 1, "version": "0.1.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "0.20.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "0.30.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "0.3.1-rc.1"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "0.3.01"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "0.4.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "1.0.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "2.0.0"}, "unsupported"),
        ({"ok": True, "v": 1, "version": "2.0.1"}, "unsupported"),
        ({"ok": True, "v": 2, "version": CLI_VERSION}, "unsupported"),
        ({"ok": True, "v": 1}, "unconfirmed"),
    ],
)
def test_node_client_checks_the_version_of_the_command(tmp_path, node, reply, outcome):
    # `node describe` runs the file of that name.
    (tmp_path / "describe").write_text(f"console.log({json.dumps(json.dumps(reply))})", "utf-8")
    job = {"executable": str(Path(node).resolve()), "home": str(tmp_path / "home"), "id": "existing", "op": "check"}
    client = (ROOT / "interop/node/index.ts").as_uri()
    script = tmp_path / "check.mjs"
    script.write_text(
        f"import {{ transfer }} from {json.dumps(client)}\nconsole.log(await transfer({json.dumps(job)}))\n", "utf-8"
    )
    assert subprocess.check_output([node, script], cwd=tmp_path, timeout=20).decode().strip() == outcome


TRACES = json.loads((ROOT / "docs/bindings/send-traces.json").read_text("utf-8"))["examples"]
EXITS = json.loads((ROOT / "docs/bindings/application-v1.json").read_text("utf-8"))["exit_codes"]


@pytest.mark.parametrize("trace", TRACES.values(), ids=TRACES)
def test_node_client_ends_as_the_shared_traces_do(tmp_path, node, trace):
    end = trace[-1]
    if arrived := end["outcome"] in ("saved", "received"):
        code, reply = 0, {"state": "arrived", "items": {"counts": {end["outcome"]: 1}}}
    else:
        code = EXITS["unreachable" if end["reason"] == "connection_lost" else end["outcome"]]
        reply = {"reason": end["reason"], "recovery": end.get("recovery")}
    replies = {"describe": [0, {"ok": True, "v": 1, "version": CLI_VERSION}]}
    replies["send"] = [code, {"ok": arrived, "v": 1, "id": "d1", **reply}]
    here = str(tmp_path / "x")
    job = {"executable": here, "home": here, "id": "d1", "op": "send", "source": here, "link": here}
    script = tmp_path / "trace.mjs"
    # Only the start of the command is replaced. Its reply goes through the client as it is.
    script.write_text(
        'import process from "node:child_process"\n'
        'import { syncBuiltinESMExports } from "node:module"\n'
        f"const replies = {json.dumps(replies)}\n"
        "process.execFile = (_, args, options, done) => {\n"
        '  const [code, reply] = replies[args[0] === "describe" ? "describe" : args[2]]\n'
        "  done(code ? Object.assign(new Error(), { code }) : null, JSON.stringify(reply))\n"
        "  return {}\n"
        "}\n"
        "syncBuiltinESMExports()\n"
        f"const {{ transfer }} = await import({json.dumps((ROOT / 'interop/node/index.ts').as_uri())})\n"
        f"console.log(await transfer({json.dumps(job)}))\n",
        "utf-8",
    )
    outcome = subprocess.check_output([node, script], cwd=tmp_path, timeout=20).decode().strip()
    # The client asks for a check after a failure too, because it cannot tell that nothing arrived.
    assert outcome == ("unconfirmed" if end["outcome"] == "failed" else end["outcome"])


@pytest.mark.parametrize("runtime", ["node", "bun"])
def test_node_consumer_stops_before_opening_the_home_on_rollback(tmp_path, node_package, runtime):
    earlier = os.getenv("PEERDROP_PREVIOUS_CLI")
    if not earlier or not shutil.which(runtime):
        pytest.skip(f"set PEERDROP_PREVIOUS_CLI to 0.1.0 and install {runtime}")
    description = json.loads(subprocess.check_output([earlier, "describe"], timeout=15))
    if description["version"] != "0.1.0":
        pytest.skip("this control needs the 0.1.0 release")
    assert description["v"] == 1  # Both releases use the same envelope.
    home = tmp_path / "untouched"
    env = dict(os.environ, PEERDROP_HOME=str(home), PEERDROP_CLI=str(Path(earlier).resolve()))
    # The old CLI can also fail on an absent file. Opening its home would give it away.
    for operation in ("send", "fetch"):
        result = subprocess.run(
            [runtime, "swap.mjs", operation, tmp_path / "absent", tmp_path / "file"],
            cwd=node_package.parent,
            env=env,
            capture_output=True,
            timeout=20,
        )
        assert result.returncode == 1 and result.stderr.startswith(b"unsupported job-")
        assert not home.exists()
    check = node_package.parent / f"check-{runtime}.mjs"
    check.write_text(
        'import { transfer } from "peerdrop-local"\n'
        "const { PEERDROP_CLI: executable, PEERDROP_HOME: home } = process.env\n"
        'console.log(await transfer({ executable, home, id: "existing", op: "check" }))\n',
        "utf-8",
    )
    assert subprocess.check_output([runtime, check], env=env, timeout=20).strip() == b"unsupported"
    # If the executable vanishes we cannot tell whether it supports this delivery.
    env["PEERDROP_CLI"] = str(tmp_path / "absent")
    assert subprocess.check_output([runtime, check], env=env, timeout=20).strip() == b"unconfirmed"
    assert not home.exists()
