"""python -m unittest scripts/test_bench_data.py  (small files only, in a temporary directory)"""

import os
import sys
import tempfile
import unittest
import zlib
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_data  # noqa: E402
from bench_data import DataMismatch, create_data, verify_data  # noqa: E402


class BenchDataTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.root = self.tmp / "data"

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_round_trip_names_and_sizes(self) -> None:
        create_data(self.root, 3, 5000)
        verify_data(self.root, 3, 5000)
        self.assertEqual(sorted(os.listdir(self.root)), [f"file-0000000{i}.bin" for i in range(3)])
        self.assertEqual({p.stat().st_size for p in self.root.iterdir()}, {5000})

    def test_deterministic_and_distinct(self) -> None:
        other = self.tmp / "other"
        create_data(self.root, 2, 4096)
        create_data(other, 2, 4096)
        for n in ("file-00000000.bin", "file-00000001.bin"):
            self.assertEqual((self.root / n).read_bytes(), (other / n).read_bytes())
        first, second = ((self.root / n).read_bytes() for n in ("file-00000000.bin", "file-00000001.bin"))
        self.assertNotEqual(first, second)

    def test_size_changes_content(self) -> None:
        other = self.tmp / "other"
        create_data(self.root, 1, 64)
        create_data(other, 1, 65)
        shorter = (self.root / "file-00000000.bin").read_bytes()
        self.assertNotEqual(shorter, (other / "file-00000000.bin").read_bytes()[:64])

    def test_incompressible(self) -> None:
        create_data(self.root, 1, 65536)
        data = (self.root / "file-00000000.bin").read_bytes()
        self.assertGreater(len(zlib.compress(data, 9)), len(data) * 0.99)

    def test_zero_size_and_chunk_boundaries(self) -> None:
        create_data(self.root, 2, 0)
        verify_data(self.root, 2, 0)
        with mock.patch.object(bench_data, "CHUNK", 7):
            for size in (6, 7, 8, 21, 23):
                root = self.tmp / f"c{size}"
                create_data(root, 2, size)
                verify_data(root, 2, size)
                (root / "file-00000001.bin").write_bytes(os.urandom(size))
                if size:
                    with self.assertRaises(DataMismatch):
                        verify_data(root, 2, size)

    def test_root_must_be_absent(self) -> None:
        self.root.mkdir()
        with self.assertRaises(FileExistsError):
            create_data(self.root, 1, 1)
        with self.assertRaises(FileNotFoundError):
            create_data(self.tmp / "no" / "parent", 1, 1)

    def test_bad_arguments(self) -> None:
        for count, size, error in ((0, 1, ValueError), (1, -1, ValueError), (True, 1, TypeError), (1, 1.0, TypeError)):
            with self.subTest(count=count, size=size), self.assertRaises(error):
                create_data(self.root, count, size)  # ty: ignore[invalid-argument-type]
        self.assertFalse(self.root.exists())

    def _mismatch(self, damage, root: Path | None = None) -> None:
        root = root or self.root
        create_data(root, 2, 100)
        damage(root / "file-00000001.bin")
        with self.assertRaises(DataMismatch):
            verify_data(root, 2, 100)

    def test_flipped_byte(self) -> None:
        def flip(path: Path) -> None:
            data = bytearray(path.read_bytes())
            data[99] ^= 1
            path.write_bytes(bytes(data))

        self._mismatch(flip)

    def test_truncated_and_extended(self) -> None:
        self._mismatch(lambda p: p.write_bytes(p.read_bytes()[:99]))
        self._mismatch(lambda p: p.write_bytes(p.read_bytes() + b"x"), self.tmp / "longer")

    def test_missing_extra_and_wrong_count(self) -> None:
        create_data(self.root, 2, 10)
        for count in (1, 3):
            with self.assertRaises(DataMismatch):
                verify_data(self.root, count, 10)
        (self.root / "stray").write_bytes(b"")
        with self.assertRaises(DataMismatch):
            verify_data(self.root, 2, 10)
        (self.root / "stray").unlink()
        (self.root / "file-00000000.bin").unlink()
        with self.assertRaises(DataMismatch):
            verify_data(self.root, 2, 10)

    def test_symlinks_and_directories_rejected(self) -> None:
        create_data(self.root, 2, 10)
        real = self.tmp / "real.bin"
        target = self.root / "file-00000001.bin"
        target.rename(real)
        try:
            target.symlink_to(real)
        except OSError as exc:
            if getattr(exc, "winerror", None) == 1314:
                self.skipTest("Windows requires permission to create symlinks")
            raise
        with self.assertRaises(DataMismatch):
            verify_data(self.root, 2, 10)
        target.unlink()
        target.mkdir()
        with self.assertRaises(DataMismatch):
            verify_data(self.root, 2, 10)
        link = self.tmp / "link"
        link.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(DataMismatch):
            verify_data(link, 2, 10)
        with self.assertRaises(DataMismatch):
            verify_data(self.tmp / "absent", 2, 10)


if __name__ == "__main__":
    unittest.main()
