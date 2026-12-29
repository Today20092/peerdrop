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
