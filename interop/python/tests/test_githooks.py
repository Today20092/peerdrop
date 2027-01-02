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
    dev = tomllib.loads((tree / ".cargo/config.toml").read_text(encoding="utf-8"))["profile"]["dev"]
    assert dev["package"] == {"*": {"codegen-units": 16}}
    return dev["codegen-units"]


def test_each_worktree_gets_its_own_build(tmp_path):
    main = tmp_path / "main"
    (main / ".githooks").mkdir(parents=True)
    shutil.copy(ROOT / ".githooks/post-checkout", main / ".githooks")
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
    # From all 32 bits, not a small range: separate clones cannot see each other's number.
    assert min(first, second) > 999

    git(trees[0], "checkout", "--detach", "HEAD")
    assert units(trees[0]) == first
    git(trees[0], "add", ".")
    git(trees[0], "diff", "--cached", "--exit-code")
