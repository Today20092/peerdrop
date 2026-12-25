"""Every conversation of scenarios.json and scenarios-v2.json, with this implementation in them."""

import warnings
from unittest.mock import Mock

import pytest
from peerdrop_kit.script import SCENARIOS, SCENARIOS_V2, Mismatch, Unheard, play


@pytest.mark.parametrize("scenario", SCENARIOS, ids=lambda s: s["name"])
def test_scenario(scenario, tmp_path):
    play(scenario, tmp_path, v2=False)


@pytest.mark.parametrize("scenario", SCENARIOS_V2, ids=lambda s: s["name"])
def test_v2_scenario(scenario, tmp_path):
    play_v2(lambda: play(scenario, tmp_path, v2=True))


def play_v2(attempt):
    # A reset can hide the application close (#89): up to noq-proto 1.7.0, one that comes
    # while a connection drains replaces a close code that was not read yet. Like kit.py,
    # replay once with fresh endpoints and storage. A wrong code still fails.
    # Drop this once iroh here has n0-computer/noq#924.
    try:
        attempt()
    except Unheard as error:
        if error.actual != "reset by peer":
            raise
        warnings.warn(f"{error}. Replaying the v2 scenario once.", RuntimeWarning, stacklevel=2)
        attempt()


def test_a_reset_needs_a_successful_replay():
    reset = Unheard("the close code", "1", "reset by peer")
    attempt = Mock(side_effect=[reset, None])
    with pytest.warns(RuntimeWarning, match="reset by peer"):
        play_v2(attempt)
    assert attempt.call_count == 2

    attempt = Mock(side_effect=reset)
    with pytest.warns(RuntimeWarning, match="reset by peer"), pytest.raises(Unheard):
        play_v2(attempt)
    assert attempt.call_count == 2


def test_a_wrong_code_or_timeout_fails_immediately():
    for error in (Mismatch("the close code", "1", "0"), Unheard("the close code", "1", "timed out")):
        attempt = Mock(side_effect=error)
        with pytest.raises(Mismatch):
            play_v2(attempt)
        assert attempt.call_count == 1
