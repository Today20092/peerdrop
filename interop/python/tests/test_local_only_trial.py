"""The recorder of physical `local_only` trials (scripts/local-only-trial.py), on made-up observations."""

import importlib.util
import json
import sys
import time
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("trial", ROOT / "scripts" / "local-only-trial.py")
assert spec and spec.loader
trial = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trial)

NETSTAT_EN0 = """\
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
en0        1500  <Link#11>   a4:83:e7:00:00:01  1234567     0 1700000000   654321     0   90000000     0
en0        1500  192.168.1     192.168.1.10     1234000     - 1600000000   654000     -   89000000     -
"""
NETSTAT_UTUN = """\
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
utun4      1380  <Link#20>                          500     0      70000      400     0      52000     0
"""


def test_macos_counters_are_read_from_the_link_row_with_or_without_an_address():
    assert trial.parse_netstat(NETSTAT_EN0) == (1700000000, 90000000)
    assert trial.parse_netstat(NETSTAT_UTUN) == (70000, 52000)


def test_macos_up_needs_the_up_flag_and_no_inactive_status():
    assert trial.parse_ifconfig_up("en0: flags=8863<UP,BROADCAST> mtu 1500\n\tstatus: active")
    assert not trial.parse_ifconfig_up("en0: flags=8863<UP,BROADCAST> mtu 1500\n\tstatus: inactive")
    assert trial.parse_ifconfig_up("utun4: flags=8051<UP,POINTOPOINT,RUNNING> mtu 1380")
    assert not trial.parse_ifconfig_up("en1: flags=8822<BROADCAST,SMART> mtu 1500")
    assert not trial.parse_ifconfig_up("")


def test_only_reason_and_path_are_kept_of_the_output():
    out = '{"ready":true,"link":"pdt_secret"}\nnot json\n{"reason":"no_route","path":{"direct":"192.168.1.20:4000"}}\n'
    assert trial.outcome(out) == {
        "reason": "no_route",
        "path": {"direct": "192.168.1.20:4000"},
    }
    assert "pdt_" not in repr(trial.outcome(out))


def samples(wifi_tx, up_until=1.0):
    """Ten samples a second: en0 up until a time, en1 (Wi-Fi) sending what `wifi_tx` says at each."""
    return [
        {
            "t": t / 10,
            "en0": {"up": t / 10 < up_until, "rx": 0, "tx": 0},
            "en1": {"up": True, "rx": 0, "tx": wifi_tx(t / 10)},
        }
        for t in range(60)
    ]


def judge(s, code=1, reason="no_route", switch_at=1.0, background=0.0):
    return trial.verdict(s, ["en1"], switch_at, 3.0, background, 65536, code, reason)


def test_a_transfer_that_stops_with_no_route_and_sends_nothing_elsewhere_quiet_stop():
    assert judge(samples(lambda t: 1000)) == ("quiet_stop", 0)


def test_bytes_on_the_other_interface_after_the_switch_are_a_leak():
    assert judge(samples(lambda t: 0 if t < 1.5 else 2_000_000))[0] == "above_baseline"


def test_background_traffic_is_subtracted_and_slack_allowed():
    steady = samples(lambda t: int(t * 100_000))  # 100 kB/s from something else
    assert judge(steady)[0] == "above_baseline"
    assert judge(steady, background=100_000)[0] == "quiet_stop"


def test_a_completed_transfer_without_bytes_elsewhere_was_quiet_completion():
    assert judge(samples(lambda t: 0), code=0, reason=None) == ("quiet_completion", 0)


def test_without_a_switch_or_counters_nothing_is_shown():
    assert judge(samples(lambda t: 0), switch_at=None) == ("no_switch", None)
    gone = samples(lambda t: 0)
    for s in gone:
        s["en1"]["tx"] = None
    assert judge(gone) == ("inconclusive", None)
    assert judge(samples(lambda t: 0), code=3, reason="cancelled")[0] == "inconclusive"


def test_the_interval_containing_the_switch_counts():
    assert judge(samples(lambda t: 0 if t < 1 else 100_000))[0] == "above_baseline"


def test_a_counter_reset_is_inconclusive():
    reset = samples(lambda t: 5000 if t < 2 else 0)
    assert judge(reset)[0] == "inconclusive"


def test_a_whole_trial_on_a_fake_host_records_the_switch_and_no_secret(monkeypatch, tmp_path):
    # The script's clock ticks exactly, however late the machine wakes it, so its samples never vary.
    now = [0.0]

    def sleep(seconds):
        now[0] += seconds
        time.sleep(0.01)  # real time only for the child to run

    seen = tmp_path / "switch-seen"

    class Fake:
        def build(self):
            return {"system": "fake", "kernel": "fake"}

        def routes(self, peer):
            return {"to_peer": f"{peer} dev en0", "default": "dev en1"}

        def addresses(self, iface):
            return iface

        def sample(self, iface):
            up = iface != "en0" or now[0] < 0.3  # en0 goes away as the transfer starts, after the baseline
            if not up:
                seen.touch()
            return {"up": up, "rx": 0, "tx": 0}

    monkeypatch.setattr(trial.platform, "system", lambda: "Linux")
    monkeypatch.setattr(trial, "Linux", Fake)
    monkeypatch.setattr(trial, "time", SimpleNamespace(monotonic=lambda: now[0], sleep=sleep))
    out = tmp_path / "trial.json"
    # The transfer ends once the script has been shown en0 down, so it cannot end first; 10 s caps a broken run.
    script = (
        "import pathlib, time\n"
        'print(\'{"link":"pdt_x","reason":"no_route"}\')\n'
        "end = time.monotonic() + 10\n"
        f"while not pathlib.Path({str(seen)!r}).exists() and time.monotonic() < end:\n"
        "    time.sleep(0.01)\n"
        "raise SystemExit(4)\n"
    )
    argv = ["--peer", "192.168.1.20", "--allowed", "en0", "--other", "en1"]
    argv += ["--baseline", "0.3", "--out", str(out), "--", sys.executable, "-c", script]
    monkeypatch.setattr(sys, "argv", ["local-only-trial.py", *argv, "--route-policy", "local_only"])
    assert trial.main() == 0
    record = json.loads(out.read_text())
    assert record["verdict"] == "quiet_stop"
    assert record["transfer"]["reason"] == "no_route" and record["transfer"]["exit"] == 4
    assert record["switch_after_seconds"] is not None
    assert "pdt_" not in out.read_text() and script not in out.read_text()
