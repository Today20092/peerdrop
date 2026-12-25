"""Scan repository files or staged changes for leaked PeerDrop secrets.

Usage:
    python scripts/check_secrets.py                # scan tracked + untracked repo files
    python scripts/check_secrets.py --staged       # scan staged index entries (pre-commit)
    python scripts/check_secrets.py FILE [FILE...] # scan explicit file paths
"""

from __future__ import annotations

import argparse
import dataclasses
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent

# Canonical synthetic protocol test vector: base64url(bytes(range(32))).
KNOWN_TEST_TOKENS = frozenset({"pdt_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"})

# Path prefixes whose files intentionally hold synthetic token fixtures or tests.
TOKEN_ALLOWLIST_PREFIXES = (
    "docs/protocol/fixtures/",
    "interop/python/tests/",
    "interop/clean-room/",
)
TOKEN_ALLOWLIST_FILES = frozenset({"scripts/test_check_secrets.py"})
CRATE_TEST_PATH_RE = re.compile(r"^crates/[^/]+/tests/")

HOME_PATH_ALLOWLIST_PREFIXES = (
    "docs/",
    "examples/",
)
HOME_PATH_ALLOWLIST_FILES = frozenset({"scripts/test_check_secrets.py"})
PLACEHOLDER_USERS = frozenset({"a", "alice", "bob", "example", "test", "user", "username", "you"})

TOKEN_RE = re.compile(r"pdt(?:_|%5[fF])[A-Za-z0-9_-]{16,}")
PEM_PRIVATE_KEY_RE = re.compile(r"-----BEGIN (?:OPENSSH |RSA |EC |DSA |ENCRYPTED )?PRIVATE KEY-----")
HOME_PEERDROP_RE = re.compile(
    r"""(?P<prefix>/home/|/Users/|[A-Za-z]:[/\\]Users[/\\])"""
    r"""(?P<user>[^/\\\s"'`<>]+)[/\\]\.peerdrop(?=[/\\]|$|[\s"'`<>),;:])"""
)

TEACHING_MESSAGE = """\
Blocked by secret scanner (scripts/check_secrets.py).

How to fix:
  1. Never commit secrets: remove any `pdt_...` tokens, `*.secret` files,
     `.peerdrop/` contents, private keys, or personal `.peerdrop` paths.
  2. If a live PeerDrop token was exposed or pushed, revoke it immediately:
       peerdrop token revoke <id>
  3. To share diagnostics safely without secrets, use:
       peerdrop doctor   or   --trace-out <file>
  4. Keep secrets outside the repo (or in temporary test homes) and pass
     token files by path only."""


@dataclasses.dataclass(frozen=True)
class Finding:
    path: str
    line: int | None
    kind: str
    detail: str

    def format(self) -> str:
        loc = f"{self.path}:{self.line}" if self.line is not None else self.path
        return f"  {loc}: [{self.kind}] {self.detail}"


def normalize_rel_path(path: pathlib.Path, root: pathlib.Path) -> str:
    try:
        return path.resolve().relative_to(root.resolve()).as_posix()
    except ValueError:
        return path.as_posix()


def is_token_allowlisted_path(rel_path: str) -> bool:
    if rel_path in TOKEN_ALLOWLIST_FILES:
        return True
    if rel_path.startswith(TOKEN_ALLOWLIST_PREFIXES):
        return True
    return bool(CRATE_TEST_PATH_RE.match(rel_path))


def is_home_path_allowlisted(rel_path: str) -> bool:
    if rel_path in HOME_PATH_ALLOWLIST_FILES:
        return True
    if rel_path.startswith(HOME_PATH_ALLOWLIST_PREFIXES):
        return True
    parts = pathlib.PurePosixPath(rel_path).parts
    return "examples" in parts


def check_path(rel_path: str) -> list[Finding]:
    parts = pathlib.PurePosixPath(rel_path).parts
    if rel_path.lower().endswith(".secret"):
        return [
            Finding(
                path=rel_path,
                line=None,
                kind="secret-file",
                detail="tracked or staged `.secret` file is not allowed",
            )
        ]
    if ".peerdrop" in parts:
        return [
            Finding(
                path=rel_path,
                line=None,
                kind="secret-store",
                detail="path inside `.peerdrop/` secret store is not allowed",
            )
        ]
    return []


def decode_scannable_text(data: bytes) -> str:
    """Decode UTF-8 or UTF-16 text (PowerShell '>' writes UTF-16LE with NUL bytes)."""
    if data.startswith((b"\xff\xfe", b"\xfe\xff")):
        return data.decode("utf-16", errors="replace")
    if b"\x00" in data[:8192]:
        # UTF-16 without BOM or mixed text/binary: strip NUL bytes so embedded ASCII
        # tokens, PEM headers, and personal paths are still caught.
        return data.replace(b"\x00", b"").decode("utf-8", errors="ignore")
    return data.decode("utf-8", errors="replace")


def scan_bytes(rel_path: str, data: bytes) -> list[Finding]:
    findings = check_path(rel_path)
    text = decode_scannable_text(data)
    token_allowed = is_token_allowlisted_path(rel_path)
    home_allowed = is_home_path_allowlisted(rel_path)

    for lineno, line in enumerate(text.splitlines(), start=1):
        if not token_allowed:
            for match in TOKEN_RE.finditer(line):
                canonical = re.sub(r"^pdt%5[fF]", "pdt_", match.group(0))
                if canonical in KNOWN_TEST_TOKENS:
                    continue
                findings.append(
                    Finding(
                        path=rel_path,
                        line=lineno,
                        kind="bearer-token",
                        detail="live PeerDrop bearer token (pdt_*** redacted)",
                    )
                )
                break

        if PEM_PRIVATE_KEY_RE.search(line):
            findings.append(
                Finding(
                    path=rel_path,
                    line=lineno,
                    kind="private-key",
                    detail="PEM private key header detected",
                )
            )

        if not home_allowed:
            for match in HOME_PEERDROP_RE.finditer(line):
                user = match.group("user").lower()
                if user in PLACEHOLDER_USERS:
                    continue
                findings.append(
                    Finding(
                        path=rel_path,
                        line=lineno,
                        kind="personal-home-path",
                        detail="hardcoded personal home path to `.peerdrop` store",
                    )
                )
                break

    return findings


def git_bytes(root: pathlib.Path, *args: str) -> bytes:
    done = subprocess.run(["git", *args], cwd=root, capture_output=True, check=True)
    return done.stdout


def scan_repo(root: pathlib.Path) -> tuple[list[Finding], int]:
    raw = git_bytes(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z")
    rel_paths = [p.decode("utf-8", errors="surrogateescape") for p in raw.split(b"\x00") if p]
    findings: list[Finding] = []
    scanned = 0
    for rel_path in rel_paths:
        full_path = root / rel_path
        if full_path.is_symlink() or not full_path.is_file():
            continue
        scanned += 1
        findings.extend(scan_bytes(rel_path, full_path.read_bytes()))
    return findings, scanned


def scan_staged(root: pathlib.Path) -> tuple[list[Finding], int]:
    raw = git_bytes(root, "diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z")
    rel_paths = [p.decode("utf-8", errors="surrogateescape") for p in raw.split(b"\x00") if p]
    findings: list[Finding] = []
    scanned = 0
    for rel_path in rel_paths:
        blob = git_bytes(root, "show", f":{rel_path}")
        scanned += 1
        findings.extend(scan_bytes(rel_path, blob))
    return findings, scanned


def scan_files(paths: list[pathlib.Path], root: pathlib.Path) -> tuple[list[Finding], int]:
    findings: list[Finding] = []
    scanned = 0
    for path in paths:
        if path.is_symlink() or not path.is_file():
            continue
        rel_path = normalize_rel_path(path, root)
        scanned += 1
        findings.extend(scan_bytes(rel_path, path.read_bytes()))
    return findings, scanned


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check repository files for leaked PeerDrop secrets.")
    parser.add_argument("--staged", action="store_true", help="scan staged index entries only (for pre-commit)")
    parser.add_argument("--root", type=pathlib.Path, default=ROOT, help="repository root (default: auto-detected)")
    parser.add_argument("files", nargs="*", type=pathlib.Path, help="explicit file paths to scan")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    if args.staged and args.files:
        parser.error("cannot combine --staged with explicit file paths")

    if args.staged:
        findings, scanned = scan_staged(root)
    elif args.files:
        findings, scanned = scan_files(args.files, root)
    else:
        findings, scanned = scan_repo(root)

    if findings:
        print(f"FAIL secrets ({len(findings)} finding(s) across {scanned} file(s)):", file=sys.stderr)
        for finding in findings:
            print(finding.format(), file=sys.stderr)
        print(file=sys.stderr)
        print(TEACHING_MESSAGE, file=sys.stderr)
        return 1

    print(f"ok   secrets ({scanned} file(s) scanned)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
