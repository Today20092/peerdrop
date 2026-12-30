"""The hook that keeps worktrees from using each other's builds (docs/branch-workflow.md)."""

import pathlib
import shutil
import subprocess
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[3]


def git(tree, *args):
    subprocess.run(
        ["git", "-c", "user.name=test", "-c", "user.email=test@example.com", *args],
        cwd=tree,
        check=True,
        capture_output=True,
    )


def units(tree):
    packages = tomllib.loads((tree / ".cargo/config.toml").read_text(encoding="utf-8"))["profile"]["dev"]["package"]
    assert set(packages) == {"one", "two"}
    (value,) = {package["codegen-units"] for package in packages.values()}
    return value


def test_each_worktree_gets_its_own_build(tmp_path):
    main = tmp_path / "main"
    (main / ".githooks").mkdir(parents=True)
    shutil.copy(ROOT / ".githooks/post-checkout", main / ".githooks")
    for crate in ("one", "two"):
        (main / "crates" / crate).mkdir(parents=True)
        (main / "crates" / crate / "Cargo.toml").write_text(f'[package]\nname = "{crate}"\n', encoding="utf-8")
    git(main, "init", "-q")
    git(main, "add", "--chmod=+x", ".githooks/post-checkout")
    git(main, "add", ".")
    git(main, "commit", "-qm", "start")
    git(main, "config", "core.hooksPath", ".githooks")

    trees = [tmp_path / name for name in ("a", "b")]
    for tree in trees:
        git(main, "worktree", "add", "--detach", str(tree))
    first, second = map(units, trees)
    assert first != second
    assert min(first, second) > 256

    git(trees[0], "checkout", "--detach", "HEAD")
    assert units(trees[0]) == first
