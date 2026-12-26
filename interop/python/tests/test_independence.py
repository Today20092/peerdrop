"""PeerDrop must build without its reference application (ADR 0001)."""

import re
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


def uses_waft(package):
    # Cargo.lock uses the real package name even for aliased and target-specific dependencies.
    name = package["name"].lower().replace("_", "-")
    source = package.get("source", "").lower()
    waft_repo = re.search(r"/today20092/waft(?:\.git)?(?:[?#/]|$)", source)
    return name == "waft" or name.startswith("waft-") or bool(waft_repo)


@pytest.mark.parametrize(
    ("package", "expected"),
    [
        ({"name": "waft"}, True),
        ({"name": "waft-core"}, True),
        ({"name": "helper", "source": "git+https://github.com/Today20092/waft.git?tag=v1"}, True),
        ({"name": "peerdrop", "source": "git+https://github.com/Today20092/peerdrop"}, False),
        ({"name": "wafting"}, False),
    ],
)
def test_package_identity(package, expected):
    assert uses_waft(package) is expected


def test_workspace_is_independent_of_waft():
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))["package"]
    assert not [p["name"] for p in packages if uses_waft(p)], "Move shared code into PeerDrop (ADR 0001)"
