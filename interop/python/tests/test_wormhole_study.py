"""Check the recorded evidence and generated files without any Wormhole installation."""

from importlib import import_module
from io import BytesIO
import json
from pathlib import Path
import stat
import sys
import tarfile
import zipfile

import pytest

ROOT = Path(__file__).resolve().parents[3]


def test_evidence_has_both_directions_and_never_implies_native_delivery():
    reports = ROOT / "docs/protocol/compatibility"
    result = json.loads((reports / "bridges/wormhole-v1.json").read_bytes())
    assert result["format"] == "peerdrop-wormhole-study/1" and result["scope"] == "linux-loopback-relay"
    assert result["rust_release"] == "0.8.1"
    # Compare immutable observations. A future editor revision can change independently.
    older = json.loads((reports / "trials/local-programs-v1.json").read_bytes())
    for key in ("host_sha256", "adapter_host_sha256"):
        assert {entry[key] for entry in older["installed"]} == {result[key]}
    assert set(result["package_sha256"]) == {"upload", "fetch"}
    assert len(set(result["package_sha256"].values())) == 2
    expected = {}
    for direction in ("upload", "fetch"):
        success = "acknowledged" if direction == "upload" else "received"
        for case, state in (
            ("unsupported", "unsupported"),
            ("no-consent", "declined"),
            ("decline", "declined"),
            ("cancel", "cancelled"),
            ("file", success),
            ("folder", success),
            ("lost", "unconfirmed"),
            ("removed", "unavailable"),
        ):
            expected[direction, case] = state
    expected["fetch", "corrupt"] = expected["fetch", "missing-ack"] = "unconfirmed"
    for row in result["observations"]:
        direction, case = row["direction"], row["case"]
        assert row["outcome"] == expected.pop((direction, case))
        if case == "folder":
            assert row["container"] == ("zip" if direction == "upload" else "tar")
            assert row["verified_bytes"] == [5, 1024]
        elif case == "file":
            assert row["container"] == "file" and row["verified_bytes"] == [4096]
        else:
            assert set(row) == {"direction", "case", "outcome"}
    assert not expected


def test_a_stopped_transfer_can_look_finished():
    record = ROOT / "docs/protocol/compatibility/bridges/wormhole-stop-v1.json"
    result = json.loads(record.read_bytes())
    assert result["format"] == "peerdrop-wormhole-stop/1" and result["scope"] == "linux-loopback-relay"
    assert result["rust_release"] == "0.8.1" and result["python_release"] == "0.25.0"
    seen = {(row["to"], row["stops"]): row for row in result["observations"]}
    assert len(result["observations"]) == 4
    for (to, _), row in seen.items():
        assert (row["stopped_exit"], row["other_exit"]) == (0, 1)
        assert row["left"] == ["final-name" if to == "rust" else "other-name"]
    assert set(seen) == {(to, who) for to in ("rust", "python") for who in ("sender", "receiver")}
    # Through the host nothing goes on, also when the helper died.
    hosted = {(row.pop("to"), row.pop("stops")): row for row in result["through_host"]}
    assert set(hosted) == {(to, how) for to in ("rust", "python") for how in ("host", "crash")}
    ended = {"outcome": "unconfirmed", "still_running": 0, "still_grows": False, "complete": False}
    assert all(row == ended for row in hosted.values())


def test_only_two_direct_programs_leave_the_relay_alone():
    record = ROOT / "docs/protocol/compatibility/bridges/wormhole-direct-v1.json"
    result = json.loads(record.read_bytes())
    assert result["format"] == "peerdrop-wormhole-direct/1" and result["scope"] == "linux-loopback"
    seen = {(row["to"], row["told_direct"], row["direct_path"]): row for row in result["observations"]}
    assert len(result["observations"]) == len(seen) == 16
    for (to, told, path), row in seen.items():
        rust_forced = told in ("rust", "both")
        assert row["arrived"] == (path or not rust_forced)
        assert row["file_crossed_relay"] == (not path and not rust_forced)
        assert row["relay_contacted"] == (told != "both" and (to, told, path) != ("rust", "rust", True))


def test_the_host_drives_a_real_program_on_windows():
    record = ROOT / "docs/protocol/compatibility/bridges/wormhole-windows-v1.json"
    result = json.loads(record.read_bytes())
    assert result["format"] == "peerdrop-wormhole-windows/1" and result["scope"] == "windows-loopback-relay"
    seen = [(row["direction"], row["case"], row["outcome"]) for row in result["observations"]]
    assert seen == [
        ("upload", "file", "acknowledged"),
        ("fetch", "file", "received"),
        ("upload", "stop", "unconfirmed"),
        ("fetch", "stop", "unconfirmed"),
    ]


def test_a_folder_comes_back_from_both_programs():
    record = ROOT / "docs/protocol/compatibility/bridges/wormhole-folder-v1.json"
    result = json.loads(record.read_bytes())
    assert result["format"] == "peerdrop-wormhole-folder/1" and result["scope"] == "linux-loopback-relay"
    assert result["rust_release"] == "0.8.1" and result["python_release"] == "0.25.0"
    assert [(row["to"], row["container"]) for row in result["observations"]] == [("rust", "zip"), ("python", "tar")]
    for row in result["observations"]:
        assert row["verified_bytes"] == [5, 262144, 5] and row["empty_folder_kept"]
        assert row["cut_archives_refused"] == 7 and row["stop_left_nothing"]


def test_a_changed_byte_fails_both_programs():
    record = ROOT / "docs/protocol/compatibility/bridges/wormhole-corrupt-v1.json"
    result = json.loads(record.read_bytes())
    assert result["format"] == "peerdrop-wormhole-corrupt/1" and result["scope"] == "linux-loopback-relay"
    assert result["rust_release"] == "0.8.1" and result["python_release"] == "0.25.0"
    assert [row["to"] for row in result["observations"]] == ["rust", "python"]
    for row in result["observations"]:
        assert row["receiver_failed"] and row["sender_failed"]
        assert row["left"] == ["final-name" if row["to"] == "rust" else "other-name"]


@pytest.fixture
def fixture(monkeypatch):
    if sys.platform != "linux":
        pytest.skip("the disposable harness uses Linux PTYs")
    monkeypatch.syspath_prepend(str(ROOT / "interop/studies"))
    return import_module("wormhole_helper")


def test_only_count_the_received_file(tmp_path, fixture):
    staged = tmp_path / "staged"
    staged.mkdir()
    real = tmp_path / "fixture"
    real.write_bytes(fixture.SAMPLE["sample.bin"])
    target = staged / "sample.bin"
    target.symlink_to(real)
    with pytest.raises(AssertionError):
        fixture.verify(staged, fixture.SAMPLE, False)
    target.unlink()
    target.write_bytes(real.read_bytes())
    assert fixture.verify(staged, fixture.SAMPLE, False) == ("file", fixture.SAMPLE)


@pytest.mark.parametrize("to_rust", [True, False])
@pytest.mark.parametrize("variant", ["complete", "same-size-change", "short", "missing", "extra", "link"])
def test_archive_evidence_requires_both_regular_files_and_only_those(tmp_path, fixture, to_rust, variant):
    data = fixture.FOLDER.copy()
    if variant == "same-size-change":
        data["bundle/a"] = b"other"
    if variant == "short":
        data["bundle/a"] = b"four"
    if variant == "missing":
        del data["bundle/a"]
    if variant == "extra":
        data["bundle/c"] = b"unexpected"
    if to_rust:
        with zipfile.ZipFile(tmp_path / "bundle.zip", "w") as archive:
            for name, part in data.items():
                entry = zipfile.ZipInfo(name.removeprefix("bundle/"))
                if variant == "link" and name == "bundle/a":
                    entry.external_attr = (stat.S_IFLNK | 0o777) << 16
                archive.writestr(entry, part)
    else:
        with tarfile.open(tmp_path / "bundle.tar", "w") as archive:
            for name, part in data.items():
                member = tarfile.TarInfo(name)
                if variant == "link" and name == "bundle/a":
                    member.type = tarfile.SYMTYPE
                    member.linkname = "other"
                    part = b""
                member.size = len(part)
                archive.addfile(member, BytesIO(part))
    if variant == "complete":
        assert fixture.verify(tmp_path, fixture.FOLDER, to_rust) == ("zip" if to_rust else "tar", fixture.FOLDER)
    else:
        with pytest.raises(AssertionError):
            fixture.verify(tmp_path, fixture.FOLDER, to_rust)
    assert not (tmp_path / "bundle").exists()
