"""Every conversation of scenarios.json and scenarios-v2.json, with this implementation in them."""

import pytest
from peerdrop_kit.script import SCENARIOS, SCENARIOS_V2, play


@pytest.mark.parametrize("scenario", SCENARIOS, ids=lambda s: s["name"])
def test_scenario(scenario, tmp_path):
    play(scenario, tmp_path, v2=False)


@pytest.mark.parametrize("scenario", SCENARIOS_V2, ids=lambda s: s["name"])
def test_v2_scenario(scenario, tmp_path):
    play(scenario, tmp_path, v2=True)
