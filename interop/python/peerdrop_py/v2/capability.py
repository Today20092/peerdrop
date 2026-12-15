"""What a peer may be able to do beyond the baseline (§4.3)."""

from .packed import zstd

# The whole registry of v2.0, and whether this peer implements each one, for either role. Say True
# only once all of its section is kept.
REGISTRY = {
    # §4.2
    "multi_transfer": True,
    # §6.6, §6.7
    "pause": True,
    # §7.4, §7.5
    "bao_ranges": True,
    # §6.5
    "paged_manifest": True,
    # §8.2, §8.3
    "token": True,
    # §6.9
    "fetch": True,
    # §9.5
    "delivery": True,
}

# Experiments (§11.2, §11.3), so they are not in the registry: only a peer whose person turned one on
# lists it.
X_SHORT_CODE = "x-short-code"
X_PAKE_PAIR = "x-pake-pair"
# Packed data streams (§11.4), as much of an experiment, and only where Python has zstd.
X_COMPRESS_ZSTD = "x-compress-zstd"


def ours(compress=False) -> list[str]:
    extra = [X_COMPRESS_ZSTD] if compress and zstd else []
    return [name for name, implemented in REGISTRY.items() if implemented] + extra
