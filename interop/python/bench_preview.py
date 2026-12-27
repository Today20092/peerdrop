"""bench_preview.py - Cost of the existing x-preview codec and in-memory file read. Only public header vectors.

uv run --frozen --project interop/python python interop/python/bench_preview.py
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import io
import json
from pathlib import Path
from statistics import median
import sys
from time import perf_counter_ns
import tracemalloc

if __name__ == "__main__" and {"-h", "--help"} & set(sys.argv[1:]):
    print(__doc__)
    print("    uv run --frozen --project interop/python python interop/python/bench_preview.py")
    sys.exit(0)

from peerdrop_py.v2 import frames, hello, messages, preview

PICTURES = Path(__file__).resolve().parents[2] / "docs/protocol/fixtures/preview-v2.json"
LIMITS = hello.frame_limits(hello.OURS)


async def once(budget, picture):
    answer = await budget.answer("t", "i", lambda: io.BytesIO(picture), len(picture))
    wire = frames.encode(answer, LIMITS)
    reply = messages.decode(wire[4:], LIMITS)
    shown = preview.shown(reply)
    if isinstance(shown, str) or shown[1] != picture:
        raise ValueError("preview round trip failed")
    return len(wire)


async def measure(picture):
    wire = await once(preview.Budget(), picture)
    budget = preview.Budget()
    elapsed = []
    for _ in range(preview.PER_SESSION):
        start = perf_counter_ns()
        await once(budget, picture)
        elapsed.append((perf_counter_ns() - start) / 1_000)
    # Measure allocation separately so tracing overhead does not skew the latency samples.
    tracemalloc.start()
    try:
        await once(preview.Budget(), picture)
        _, peak = tracemalloc.get_traced_memory()
    finally:
        tracemalloc.stop()
    return {
        "format": preview.check(picture)["format"],
        "bytes": len(picture),
        "frame_bytes": wire,
        "samples": len(elapsed),
        "median_us": round(median(elapsed), 1),
        "p95_us": round(sorted(elapsed)[(95 * len(elapsed) - 1) // 100], 1),
        "python_peak_bytes": peak,
    }


async def main():
    cases = {row["name"]: row for row in json.loads(PICTURES.read_text("utf-8"))["pictures"]}
    for name in ("a whole PNG of one pixel", "a JPEG", "a lossy WebP", "a PNG of the most bytes"):
        case = cases[name]
        data = bytes.fromhex(case["hex"])
        print(json.dumps(await measure(data.ljust(case.get("pad_to", len(data)), b"\0"))))


if __name__ == "__main__":
    asyncio.run(main())
