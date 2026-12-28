"""Rebuild generated folder archives. No Wormhole installation and no network."""

from importlib import import_module
from io import BytesIO
from pathlib import Path
import stat
import tarfile
import unicodedata
import zipfile

import pytest

from peerdrop_py import rules

ROOT = Path(__file__).resolve().parents[3]
FILES = {"a.txt": b"first", "sub/b.bin": bytes(range(256)) * 512, "sub/deep/\u00e9 \u0645": b""}
LIMITS = dict(max_bytes=1_000_000, max_entries=20)


@pytest.fixture
def folders(monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "interop/studies"))
    return import_module("wormhole_folder")


def pack(path, kind, entries, *, link=None):
    """`entries` are (name, bytes), and None for a folder. A tar has them below `bundle`."""
    if kind == "zip":
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in entries:
                info = zipfile.ZipInfo()
                info.filename = name + ("/" if data is None else "")  # the constructor cleans names
                info.compress_type = zipfile.ZIP_DEFLATED
                if name == link:
                    info.external_attr = (stat.S_IFLNK | 0o777) << 16
                archive.writestr(info, data or b"")
    else:
        with tarfile.open(path, "w") as archive:
            top = tarfile.TarInfo("bundle")
            top.type = tarfile.DIRTYPE
            archive.addfile(top)
            for name, data in entries:
                member = tarfile.TarInfo("bundle/" + name)
                if data is None:
                    member.type = tarfile.DIRTYPE
                if name == link:
                    member.type, member.linkname, data = tarfile.SYMTYPE, "../../outside", b""
                member.size = len(data or b"")
                archive.addfile(member, BytesIO(data or b""))
    return path


def refused(folders, tmp_path, archive, kind, **limits):
    """Nothing is published or left, and nothing outside the destination changes."""
    destination = tmp_path / "destination"
    destination.mkdir(exist_ok=True)
    before = sorted(tmp_path.rglob("*"))
    with pytest.raises((ValueError, zipfile.BadZipFile, tarfile.TarError)):
        folders.rebuild(archive, kind, destination, "bundle", **LIMITS | limits)
    assert sorted(tmp_path.rglob("*")) == before


@pytest.mark.parametrize("kind", ["zip", "tar"])
def test_a_folder_comes_back_and_replaces_nothing(tmp_path, folders, kind):
    archive = pack(tmp_path / "archive", kind, [*FILES.items(), ("empty", None), ("sub", None)])
    destination = tmp_path / "destination"
    (destination / "bundle").mkdir(parents=True)  # a folder of the user, empty
    (destination / "bundle (2)").write_bytes(b"mine")
    made = folders.rebuild(archive, kind, destination, "bundle", **LIMITS)
    assert made == destination / "bundle (3)" and (made / "empty").is_dir()
    assert {p.relative_to(made).as_posix(): p.read_bytes() for p in made.rglob("*") if p.is_file()} == FILES
    assert not list((destination / "bundle").iterdir()) and (destination / "bundle (2)").read_bytes() == b"mine"
    assert len(list(destination.iterdir())) == 3


UNSAFE = [
    "../x",
    "a/../../x",
    "/x",
    "a//b",
    "a/./b",
    "a\\b",
    "C:x",
    "a:stream",
    "con",
    "a/NUL.txt",
    "x.",
    "x ",
    "a\x01",
]


@pytest.mark.parametrize("kind", ["zip", "tar"])
@pytest.mark.parametrize("name", UNSAFE)
def test_a_path_cannot_leave_the_folder(tmp_path, folders, kind, name):
    refused(folders, tmp_path, pack(tmp_path / "archive", kind, [("ok", b"1"), (name, b"2")]), kind)


@pytest.mark.parametrize("kind", ["zip", "tar"])
@pytest.mark.parametrize(
    "entries",
    [
        [("a", b"1"), ("a", b"2")],
        [("a", b"1"), ("A", b"2")],
        [("Sub/a", b"1"), ("sub/b", b"2")],
        [("\u00e9", b"1"), (unicodedata.normalize("NFD", "\u00e9"), b"2")],
        [("a", b"1"), ("a/b", b"2")],
        [("a/b", b"1"), ("a", b"2")],
        [("a", None), ("a", b"2")],
        [("a", b"1"), ("a", None)],
    ],
    ids=["twice", "case", "folder-case", "unicode", "file-then-folder", "folder-then-file", "dir-file", "file-dir"],
)
@pytest.mark.filterwarnings("ignore:Duplicate name")
def test_two_entries_never_share_a_file(tmp_path, folders, kind, entries):
    refused(folders, tmp_path, pack(tmp_path / "archive", kind, entries), kind)


@pytest.mark.parametrize("kind", ["zip", "tar"])
def test_links_and_limits(tmp_path, folders, kind):
    refused(folders, tmp_path, pack(tmp_path / "link", kind, [("a", b"b")], link="a"), kind)
    two = pack(tmp_path / "two", kind, [("a", bytes(600)), ("b", bytes(600))])
    refused(folders, tmp_path, two, kind, max_bytes=1199)
    refused(folders, tmp_path, two, kind, max_entries=1)
    refused(folders, tmp_path, pack(tmp_path / "deep", kind, [("a/b/c/d", b"")]), kind, max_entries=3)


@pytest.mark.parametrize("name", ["..", "a/b", "nul", ".peerdrop-partial"])
def test_the_offered_name_is_checked_too(tmp_path, folders, name):
    archive = pack(tmp_path / "archive", "zip", [("a", b"1")])
    (tmp_path / "destination").mkdir()
    with pytest.raises(ValueError):
        folders.rebuild(archive, "zip", tmp_path / "destination", name, **LIMITS)
    assert not list((tmp_path / "destination").iterdir())


@pytest.mark.parametrize("kind", ["zip", "tar"])
def test_a_cut_archive_is_not_a_folder(tmp_path, folders, kind):
    archive = pack(tmp_path / "archive", kind, [("a", b"1"), ("b", bytes(range(256)) * 16)])
    whole = archive.read_bytes()
    if kind == "tar":
        with tarfile.open(archive) as opened:
            cut = opened.getmembers()[2].offset  # after `a`, where the module sees nothing wrong
    else:
        cut = len(whole) // 2
    archive.write_bytes(whole[:cut])
    refused(folders, tmp_path, archive, kind)


@pytest.mark.parametrize("kind", ["zip", "tar"])
@pytest.mark.parametrize("calls", [1, 3, 5])
def test_a_stop_leaves_nothing(tmp_path, folders, kind, calls):
    archive = pack(tmp_path / "archive", kind, list(FILES.items()))
    (tmp_path / "destination").mkdir()
    asked = iter([False] * (calls - 1))
    with pytest.raises(folders.Stopped):
        folders.rebuild(archive, kind, tmp_path / "destination", "bundle", **LIMITS, stopped=lambda: next(asked, True))
    assert not list((tmp_path / "destination").iterdir())


def test_the_names_follow_the_rules_of_peerdrop(folders):
    names = [*UNSAFE, *FILES, ".peerdrop-partial/x", "CON .txt", "com\u00b9", "a?b", "..a", "x" * 1024, "x" * 1025]
    for name in names:
        try:
            folders.parts_of(name)
            accepted = True
        except ValueError:
            accepted = False
        assert accepted == rules.path_ok(name, windows=True), repr(name)
        assert folders.fold(name) == rules.fold(name)
