"""The release archive: the same files give the same bytes, and a damaged one is refused."""

import hashlib
import importlib.util
import os
import platform
import subprocess
import tarfile
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("package", ROOT / "scripts" / "package.py")
assert spec and spec.loader
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


@pytest.mark.parametrize("system", ["x86_64-pc-windows-msvc", "aarch64-apple-darwin"])
def test_the_same_files_give_the_same_bytes(tmp_path, system):
    made = []
    for n, name in enumerate(["first", "second"]):
        program = tmp_path / name / "peerdrop"
        program.parent.mkdir()
        program.write_bytes(b"a program")
        os.utime(program, (10**9 + n * 10**6, 10**9 + n * 10**6))
        made.append(package.pack(program, system, "1.2.3", 1_700_000_000, tmp_path / name / "out"))
    assert made[0].read_bytes() == made[1].read_bytes()

    windows = "windows" in system
    top = f"peerdrop-1.2.3-{system}/"
    if windows:
        with zipfile.ZipFile(made[0]) as file:
            names, skill = file.namelist(), file.read(top + "SKILL.md")
    else:
        with tarfile.open(made[0]) as file:
            skill_file = file.extractfile(top + "SKILL.md")
            assert skill_file
            names, skill = file.getnames(), skill_file.read()
            assert file.getmember(top + "peerdrop").mode == 0o755
    program = "peerdrop.exe" if windows else "peerdrop"
    assert names == [top + name for name in ["LICENSE-APACHE", "LICENSE-MIT", "SKILL.md", program]]
    assert skill == (ROOT / "crates/peerdrop-cli/skill/SKILL.md").read_bytes()

    # What `sha256sum -c` reads.
    line = Path(f"{made[0]}.sha256").read_bytes().decode()
    assert line == f"{hashlib.sha256(made[0].read_bytes()).hexdigest()}  {made[0].name}\n"


def test_a_damaged_archive_is_refused(tmp_path):
    program = tmp_path / "peerdrop"
    program.write_bytes(b"a program")
    archive = package.pack(program, "x86_64-unknown-linux-gnu", "1.2.3", 1_700_000_000, tmp_path)
    assert (package.unpack(archive, tmp_path / "good") / "peerdrop").read_bytes() == b"a program"
    archive.write_bytes(archive.read_bytes()[:-1] + b"?")
    with pytest.raises(SystemExit, match="checksum"):
        package.unpack(archive, tmp_path / "bad")
    assert not (tmp_path / "bad").exists()


@pytest.mark.skipif(
    platform.system() != "Linux" or platform.machine() not in {"aarch64", "x86_64"}, reason="Linux archive"
)
def test_installer_suggests_the_matching_tag_when_the_binary_cannot_run(tmp_path):
    program = tmp_path / "peerdrop"
    program.write_bytes(b"#!/bin/sh\nexit 1\n")
    package.pack(program, f"{platform.machine()}-unknown-linux-gnu", "1.2.3", 1_700_000_000, tmp_path)
    into = tmp_path / "bin"
    env = os.environ | {
        "PEERDROP_FROM": tmp_path.as_uri(),
        "PEERDROP_VERSION": "1.2.3",
        "PEERDROP_INSTALL_DIR": str(into),
    }
    result = subprocess.run(["sh", ROOT / "scripts/install.sh"], env=env, capture_output=True, text=True)
    assert result.returncode != 0
    assert "--tag v1.2.3 peerdrop-cli" in result.stderr
    assert not (into / "peerdrop").exists()


def test_the_smoke_test_runs_what_the_guides_show():
    shown = package.quickstart()
    for start in ["serve", "token create --into", "send", "token create --share", "fetch", "doctor"]:
        assert any(command.startswith(f"peerdrop {start}") for command in shown), start
    readme = (ROOT / "README.md").read_text(encoding="utf-8").splitlines()
    assert {line for line in readme if line.startswith("peerdrop ")} <= set(shown)
