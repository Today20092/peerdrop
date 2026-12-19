"""Assemble a standalone HTTPS guest page from the existing PeerDrop browser build."""

import argparse
from pathlib import Path
import shutil
import tempfile

from bench_data import create_data


def bundle(engine: Path, out: Path):
    out.mkdir(parents=True, exist_ok=True)
    for name in ("peerdrop_web.js", "peerdrop_web_bg.wasm", "worker.js", "opfs.js", "downloads.js"):
        shutil.copyfile(engine / name, out / name)
    for name in ("_headers", "index.html", "guest.css", "join.js"):
        shutil.copyfile(Path(__file__).parent / "guest/web" / name, out / name)
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp) / "data"
        create_data(folder, 1, 1 << 20)
        shutil.copyfile(folder / "file-00000000.bin", out / "sample.bin")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    bundle(args.engine, args.out)
