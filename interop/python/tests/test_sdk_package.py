"""The library as a registry hands it out: a program outside this checkout needs nothing else from here.

`cargo` reads the packages and builds none. `scripts/sdk_package.py` builds the program too.
"""

import importlib.util
import json
import shutil
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

import pytest
import registry
import release_docs

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("sdk_package", ROOT / "scripts" / "sdk_package.py")
assert spec and spec.loader
sdk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sdk)


def test_the_library_and_command_ship_together():
    for path, expected in release_docs.pages().items():
        assert path.read_text("utf-8") == expected, f"refresh {path.name} with interop/python/release_docs.py"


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

    def propose(version, dependency):
        library.write_text(f'package.version = "{version}"')
        cli.write_text(f'package.version = "{version}"\ndependencies.peerdrop.version = "{dependency}"')
        return release_docs.pages()

    with pytest.raises(ValueError, match="same version"):
        propose("0.99.1", "0.99.0")
    pages = propose("0.99.1", "0.99.1")
    assert all("0.99.1" in page for page in pages.values())
    assert "tag `v0.99.1`" in pages[tmp_path / "docs/versioning.md"]
    with pytest.raises(ValueError, match="owner"):
        propose("1.0.0", "1.0.0")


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
        assert all(name.startswith("peerdrop_py/") or ".dist-info/" in name for name in names)
        for license in ("LICENSE-MIT", "LICENSE-APACHE"):
            [name] = [n for n in names if n.endswith("/licenses/" + license)]
            assert wheel.read(name) == (ROOT / license).read_bytes()


def test_node_consumer_installs_only_compiled_code_types_and_licenses(tmp_path):
    if not shutil.which("pnpm") or not (ROOT / "site/node_modules/tsrs").is_dir():
        pytest.skip("install the locked site tools with pnpm")
    packed = sdk.node_package(tmp_path, "0.0.0")
    with tarfile.open(packed) as tar:
        assert set(tar.getnames()) == {
            f"package/{name}" for name in ("index.js", "index.d.ts", "LICENSE-MIT", "LICENSE-APACHE", "package.json")
        }
    manifest = json.loads((packed.parent / "node_modules/peerdrop-local/package.json").read_text("utf-8"))
    assert manifest["version"] == "0.0.0" and manifest["private"] is True
    assert not manifest.get("dependencies")
