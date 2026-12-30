"""A nested stack must spend its CPU time once, including when it lacks a symbol."""

import importlib
from pathlib import Path

import pytest


@pytest.fixture
def profiler(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[3] / "scripts"))
    return importlib.import_module("profile_transfer")


def test_exclusive_costs(profiler):
    tree = """Functions Call Tree.
0.100 100.00   +-<Total>
0.090  90.00     +-tokio::runtime::task::poll
0.070  70.00     |  +-noq_proto::send
0.020  20.00     |    +-sendmsg
0.020  20.00     |    |  +-<static>@0xac784 (<libc.so.6>)
0.015  15.00     |    +-ring::aead::seal
0.010  10.00     +-fsync
"""
    assert profiler.cpu_ms(tree, Path("peerdrop")) == {
        "runtime": 20,
        "quic": 35,
        "packet_cipher": 15,
        "udp": 20,
        "file_io": 10,
        "other": 0,
    }
    assert profiler.cost(["memcpy", "noq_proto::send"]) == "copy_alloc"
    assert profiler.cost(["blake3::Hasher::update"]) == "hash"
    assert profiler.cost(["syscall", "tokio::runtime::blocking"]) == "runtime"
    assert profiler.cost(["syscall"]) == "other"
    assert profiler.cost(["tokio::runtime::task::raw::poll::<noq::TokioRuntime>"]) == "runtime"
    assert profiler.cost(["tokio::runtime::task::raw::poll::<bao_tree::Tree>"]) == "runtime"
    assert profiler.cost(["noq_proto::connection::<tokio::runtime::Handle>"]) == "quic"
    assert profiler.cost(["write", "mio::sys::Waker::wake"]) == "runtime"
    assert profiler.cost(["read", "mio::sys::Waker::reset"]) == "runtime"
    file_write = "<&std::fs::File as core::io::write::Write>::write"
    assert profiler.cost(["write", file_write, "<mio::sys::unix::waker::Waker>::wake"]) == "runtime"
    assert profiler.cost(["write", file_write, "tokio::runtime::blocking::pool::Inner::run"]) == "file_io"
    assert profiler.cost(["write", file_write, "my::file::<mio::Poll>"]) == "file_io"
    assert profiler.cost(["write", "std::fs::File::write"]) == "file_io"
    assert profiler.cost(["write", "tokio::runtime::blocking::pool::Inner::run"]) == "file_io"
    assert profiler.cost(["read", "tokio::runtime::blocking::pool::Inner::run"]) == "file_io"


def test_static_addresses_resolve_in_a_renamed_program(profiler, monkeypatch):
    tree = """0.010 100.00   +-<Total>
0.010 100.00     +-<static>@0x20 (<peerdrop-new>)
0.008  80.00       +-<static>@0x10 (<peerdrop-new>)
"""

    def addr2line(command, **_):
        assert command[-2:] == ["0x10", "0x20"]
        return "blake3::compress\n??:0\ntokio::runtime::poll\n??:0\n"

    monkeypatch.setattr(profiler.subprocess, "check_output", addr2line)
    assert profiler.cpu_ms(tree, Path("bin/peerdrop-new")) == {"hash": 8, "runtime": 2, "other": 0}


@pytest.mark.parametrize(
    "tree", ["no samples", "0.005 100.00   +-sendmsg", "0.001 100.00   +-<Total>\n0.100 100.00     +-read"]
)
def test_broken_profile_fails_instead_of_reporting_zeroes(profiler, tree):
    with pytest.raises(ValueError):
        profiler.cpu_ms(tree, Path("peerdrop"))


@pytest.fixture
def windows(profiler):
    return importlib.import_module("windows_samples")


def test_windows_trace_checks_the_kernel_too(windows, tmp_path, monkeypatch):
    for name in ("ntoskrnl.exe", "peerdrop.exe", "ntfs.sys", "kernel32.dll", "ntkrnlmp.pdb"):
        (tmp_path / name).touch()
    monkeypatch.setattr(windows, "image_id", lambda p: p.stem)
    assert windows.read_images(tmp_path) == {
        "ntoskrnl.exe": "ntoskrnl",
        "peerdrop.exe": "peerdrop",
        "ntfs.sys": "ntfs",
        "kernel32.dll": "kernel32",
    }


def test_windows_counts_only_the_selected_process_and_image(windows):
    app = "peerdrop.exe"
    images = {app: dict(pdb="peerdrop.pdb", guid="abc", age=1)}
    sample = [
        b" P-Start,0,peerdrop.exe (1),1",
        b' DbgId/RSDS,1,peerdrop.exe (1),0x3000,{abc},1,"peerdrop.pdb"',
        b" I-Start,1,peerdrop.exe (1),0x3000,0x5000,0,0,0",
        b" SampledProfile,1,peerdrop.exe (2),4,0x3000,0,?,x,1,Unbatched",
        b" SampledProfile,2,peerdrop.exe (1),5,0x3300,0,?,x,1,Unbatched",
        b" Stack,2,5,1,0x3300,x",
        b" Stack,2,5,2,0x3110,y",
    ]
    stacks, offsets, missing = windows.read_stacks(sample, {1}, images)
    assert offsets == {app: {0x300, 0x110}} and not missing
    profile = {"workload": "smoke", "files": 1, "elapsed_ms": 2, "cpu_ms": {"sender": {"kernel": 0, "user": 1}}}
    names = {(app, 0x300): "blake3::hash", (app, 0x110): "tokio::runtime"}
    counts = windows.calculate(stacks, names, {1: (profile, "sender")})["smoke"]["sender"]
    assert counts["groups"] == {"hash": 1} and counts["samples"] == 1
    with pytest.raises(ValueError, match="identity"):
        windows.read_stacks(sample + sample[:1], {1}, images)
    images[app]["age"] = 2
    with pytest.raises(ValueError, match="unverified"):
        windows.read_stacks(sample, {1}, images)
    images[app]["age"] = 10
    images["ntoskrnl.exe"] = dict(pdb="ntkrnlmp.pdb", guid="def", age=1)
    for age in (b"10", b"0xa"):
        sample[1] = b" DbgId/RSDS,1,peerdrop.exe (1),0x3000,{abc}," + age + b',"peerdrop.pdb"'
        assert windows.read_stacks(sample, {1}, images)[2] == {"unmatched_images": 1}


def test_windows_kernel_work_belongs_to_the_calling_operation(windows):
    copy = ("ntoskrnl.exe", "memmove")
    udp = ("tcpip.sys", "UdpSendMessages")
    assert windows.label([copy, udp]) == "udp"
    assert windows.label([copy, ("ntfs.sys", "NtfsRead")]) == "file_io"
    assert windows.label([("ntoskrnl.exe", "KeQueryPerformanceCounter"), udp]) == "udp"
    assert windows.label([("ntdll.dll", "NtFlushBuffersFile")]) == "file_io"
    assert windows.label([("vcruntime140.dll", "memcpy"), udp]) == "copy_alloc"
    assert windows.label([("ntdll.dll", "memmove"), udp]) == "copy_alloc"
    assert windows.label([("unknown", "??")]) == "unattributed"
