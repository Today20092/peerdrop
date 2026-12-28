"""The built `peerdrop` command and the web page offer each other a real file through the test relay.

The same variables as `test_browser.py`, and the command from `PEERDROP_CLI` or the target folder.
"""

import asyncio
import os
from pathlib import Path

import pair_matrix as matrix
import pytest

ROOT = Path(__file__).resolve().parents[3]
NAME = "peerdrop.exe" if os.name == "nt" else "peerdrop"


@pytest.fixture(scope="module")
def pairs():
    program = Path(os.getenv("PEERDROP_CLI") or Path(os.getenv("CARGO_TARGET_DIR", ROOT / "target"), "debug", NAME))
    if not program.is_file():
        pytest.skip("build peerdrop-cli or set PEERDROP_CLI")
    with matrix.web_relay(os.environ["PEERDROP_WEB_TOOL"]) as relay:

        def run(**options):
            web = Path(os.environ["PEERDROP_WEB"]), relay
            return asyncio.run(matrix.run(program.resolve(), scope="browser", web=web, **options))

        yield run


def test_the_command_and_a_page_refuse_each_others_route(pairs):
    """When one of them delivers, this fails: give the cells real expectations then."""
    report = pairs()
    seen = [(c["status"], c.get("inbox_empty"), c.get("refused_route")) for c in report["cells"]]
    assert report["verdict"] == "unsupported" and seen == [("unsupported", True, True)] * 2, report
