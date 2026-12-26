"""The library as a registry hands it out: a program outside this checkout needs nothing else from here.

`cargo` reads the packages and builds none. `scripts/sdk_package.py` builds the program too.
"""

import importlib.util
import shutil
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("sdk_package", ROOT / "scripts" / "sdk_package.py")
assert spec and spec.loader
sdk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sdk)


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
