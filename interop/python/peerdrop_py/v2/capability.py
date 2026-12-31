"""What a peer may be able to do beyond the baseline (§4.3)."""

import os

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
X_PREVIEW = "x-preview"  # §11.5, off unless a person turns it on
# Packed data streams (§11.6), as much of an experiment, and only where Python has zstd.
X_COMPRESS_ZSTD = "x-compress-zstd"
# Small-file batching (§11.9), off unless a person turns it on.
X_SMALL_BATCH = "x-small-batch"

# Holding on a chosen device (§11.11), off unless a person turns it on.
X_PEERDROP_HOLD = "x-peerdrop-hold"

# Metadata (§11.4): execute bits and links, each its own experiment.
X_EXEC_MODE = "x-exec-mode"
X_SYMLINK = "x-symlink"
# What to do with a saved text (§11.10), a hint for the app.
X_TEXT_INTENT = "x-text-intent"


def metadata(turned_on) -> list[str]:
    """Those of §11.4 and §11.10 that a person turned on, as far as this system can apply them. Windows makes
    links by path alone and has no execute bits, so there it lists neither. A link is made in a folder
    held open (§9.2), so `x-symlink` needs `os.symlink` with `dir_fd`."""
    hint = [X_TEXT_INTENT] if X_TEXT_INTENT in turned_on else []
    if os.name == "nt":
        return hint
    can = {X_EXEC_MODE} | ({X_SYMLINK} if os.symlink in os.supports_dir_fd else set())
    return [n for n in (X_EXEC_MODE, X_SYMLINK) if n in turned_on and n in can] + hint


def ours(compress=False, small_batch=False) -> list[str]:
    extra = [X_COMPRESS_ZSTD] if compress and zstd else []
    if small_batch:
        extra.append(X_SMALL_BATCH)
    return [name for name, implemented in REGISTRY.items() if implemented] + extra
