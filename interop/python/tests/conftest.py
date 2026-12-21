"""What all tests share."""

import ipaddress

import ifaddr
import pytest

from peerdrop_py.v2 import route

# This PC's own addresses. A connection between two test peers may move to one of them, such as
# that of a VPN, which is not local (§9.1). It is still this PC.
# Hostname lookup can miss VPN interfaces. ifaddr gives IPv6 as (address, flowinfo, scope).
OWN = {
    ipaddress.ip_address(addr.ip if isinstance(addr.ip, str) else addr.ip[0])
    for adapter in ifaddr.get_adapters()
    for addr in adapter.ips
}


@pytest.fixture(autouse=True)
def this_pc_is_local(monkeypatch):
    kind = route.kind

    def here(address, is_ip):
        ip = is_ip and ipaddress.ip_address(address.rpartition(":")[0].strip("[]").partition("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        return "lan_direct" if ip in OWN else kind(address, is_ip)

    monkeypatch.setattr(route, "kind", here)
