"""Render the six medians from a complete default run."""

import json
import sys
from pathlib import Path
from statistics import median

rows = json.loads(Path(sys.argv[1]).read_text())
if len(rows) != 30:
    raise ValueError("expected 30 trials")
for size in (1, 100):
    if len({r["sha256"] for r in rows if r["mib"] == size}) != 1:
        raise ValueError("payload changed")

print("# Mac same-host results\n")
print("Five trials per row. Medians except for the completion range. CPU and peak RSS show sender / receiver.")
print(
    "Setup and first byte are marker and payload observations for pipes. For PeerDrop they are sender path and first observed receiver staging write. See [method](../README.md).\n"
)
for group, modes in [("Transport pipes", ["tailcat", "iroh"]), ("Full transfer", ["peerdrop"])]:
    if group == "Full transfer":
        print()
    print(f"## {group}\n")
    print("| Mode | MiB | Setup ms | First ms | Verified ms | Range ms | MB/s | CPU ms | RSS MiB |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for mode in modes:
        for size in (1, 100):
            samples = [r for r in rows if (r["mode"], r["mib"]) == (mode, size)]
            if sorted(r["run"] for r in samples) != [1, 2, 3, 4, 5]:
                raise ValueError("missing or duplicate trial")
            times = [r["completion_ms"] for r in samples]
            values = [f"{median(r[k] for r in samples):.2f}" for k in ("setup_ms", "first_ms", "completion_ms", "MB_s")]
            values.insert(3, f"{min(times):.1f}–{max(times):.1f}")
            for k in ("cpu_ms", "rss_mib"):
                values.append(
                    " / ".join(f"{median(r[side][k] for r in samples):.1f}" for side in ("sender", "receiver"))
                )
            print(f"| {mode} | {size} | " + " | ".join(values) + " |")
