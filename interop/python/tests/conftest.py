"""What all tests share."""

import asyncio
import gc
import ipaddress
import os
import threading
from pathlib import Path

import ifaddr
import pytest
from iroh import iroh_ffi as iroh

from peerdrop_py.v2 import route

# This PC's own addresses. A connection between two test peers may move to one of them, such as
# that of a VPN, which is not local (§9.1). It is still this PC.
# Hostname lookup can miss VPN interfaces. ifaddr gives IPv6 as (address, flowinfo, scope).
OWN = {
    ipaddress.ip_address(addr.ip if isinstance(addr.ip, str) else addr.ip[0])
    for adapter in ifaddr.get_adapters()
    for addr in adapter.ips
}


def pytest_configure(config):
    config.real_stderr = os.dup(2)  # during a test, pytest keeps what goes to the usual one


@pytest.hookimpl(wrapper=True)
def pytest_runtest_protocol(item):
    """Just before `faulthandler_timeout` ends a test that hangs, say where its tasks wait: the stack
    of a thread that runs asyncio only shows its loop."""
    limit = float(item.config.getini("faulthandler_timeout") or 0)
    if not limit:
        return (yield)
    timer = threading.Timer(limit * 0.98, lambda: os.write(item.config.real_stderr, waiting(item.nodeid).encode()))
    timer.daemon = True
    timer.start()
    try:
        return (yield)
    finally:
        timer.cancel()


def waiting(test):
    lines = [f"\nHANG in {test}"]
    # Not isinstance: it raises for a weakref.proxy whose object is gone.
    for task in [each for each in gc.get_objects() if issubclass(type(each), asyncio.Task) and not each.done()]:
        lines.append(f"  {task.get_name()} waits in")
        at = task.get_coro()
        while frame := getattr(at, "cr_frame", None):
            lines.append(f'    File "{frame.f_code.co_filename}", line {frame.f_lineno} in {frame.f_code.co_name}')
            at = getattr(at, "cr_await", None)
    return "\n".join(lines) + "\n"


@pytest.fixture
def loopback_only(monkeypatch):
    """Nothing here listens where another device could reach it."""
    options = iroh.EndpointOptions

    def bound(**given):
        given["bind_addr"] = given["bind_addr"].replace("0.0.0.0", "127.0.0.1")
        return options(**given)

    monkeypatch.setattr(iroh, "EndpointOptions", bound)


@pytest.fixture(autouse=True)
def this_pc_is_local(monkeypatch):
    kind = route.kind

    def here(address, is_ip):
        ip = is_ip and ipaddress.ip_address(address.rpartition(":")[0].strip("[]").partition("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        return "lan_direct" if ip in OWN else kind(address, is_ip)

    monkeypatch.setattr(route, "kind", here)


@pytest.fixture
def trial_report(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[3] / "scripts"))
    import trial_report

    return trial_report


@pytest.fixture
def built_cli():
    """Use a built executable when available. Never build Rust during the Python suite."""
    root = Path(__file__).resolve().parents[3]
    target = Path(os.getenv("CARGO_TARGET_DIR", root / "target"))
    program = target / "debug" / ("peerdrop.exe" if os.name == "nt" else "peerdrop")
    override = os.getenv("PEERDROP_CLI")
    if override:
        return Path(override).resolve(strict=True)
    # Empty: `scripts/check.py` still builds it, and runs these tests afterwards.
    if override == "" or not program.is_file():
        pytest.skip("build peerdrop-cli or set PEERDROP_CLI")
    return program.resolve()
