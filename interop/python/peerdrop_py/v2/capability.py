"""What a peer may be able to do beyond the baseline (§4.3)."""

# The whole registry of v2.0, and whether this peer implements each one, for either role. Say True
# only once all of its section is kept.
REGISTRY = {
    # §4.2
    "multi_transfer": False,
    # §6.6, §6.7
    "pause": False,
    # §7.4, §7.5
    "bao_ranges": False,
    # §6.5
    "paged_manifest": False,
    # §8.2, §8.3
    "token": False,
    # §6.9
    "fetch": False,
    # §9.5
    "delivery": False,
}

# Experiments (§11.2, §11.3), so they are not in the registry: only a peer whose person turned one on
# lists it.
X_SHORT_CODE = "x-short-code"
X_PAKE_PAIR = "x-pake-pair"


def ours() -> list[str]:
    return [name for name, implemented in REGISTRY.items() if implemented]
