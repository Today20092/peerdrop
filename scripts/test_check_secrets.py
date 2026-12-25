"""Unit tests for scripts/check_secrets.py."""

from __future__ import annotations

import os
import pathlib
import subprocess

import check_secrets

# Build test patterns dynamically so static scans never confuse test fixtures with live secrets.
LIVE_TOKEN = "pdt_" + "9kLmNpQrStUvWxYz0123456789abcdefghijk"
ENCODED_LIVE_TOKEN = "pdt%5F" + "9kLmNpQrStUvWxYz0123456789abcdefghijk"
CANONICAL_VECTOR = "pdt_" + "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
PEM_OPENSSH = "-----BEGIN " + "OPENSSH PRIVATE KEY-----"
PEM_RSA = "-----BEGIN " + "RSA PRIVATE KEY-----"
PEM_EC = "-----BEGIN " + "EC PRIVATE KEY-----"
PEM_GENERIC = "-----BEGIN " + "PRIVATE KEY-----"


def test_blocks_live_bearer_token_and_redacts_secret(tmp_path: pathlib.Path, capsys) -> None:
    leaked = tmp_path / "notes.md"
    leaked.write_text(f"share link: peerdrop://v2/abc#{LIVE_TOKEN}\n", encoding="utf-8")

    rc = check_secrets.main(["--root", str(tmp_path), str(leaked)])
    captured = capsys.readouterr()

    assert rc == 1
    assert "bearer-token" in captured.err
    assert "peerdrop token revoke" in captured.err
    assert "peerdrop doctor" in captured.err
    assert "--trace-out" in captured.err
    # Must never echo the raw token back to terminal logs.
    assert LIVE_TOKEN not in captured.err
    assert LIVE_TOKEN not in captured.out


def test_blocks_url_encoded_live_bearer_token() -> None:
    findings = check_secrets.scan_bytes("README.md", f"url=foo%23{ENCODED_LIVE_TOKEN}\n".encode())
    assert len(findings) == 1
    assert findings[0].kind == "bearer-token"
    assert findings[0].line == 1


def test_blocks_secret_extension_and_peerdrop_store_paths() -> None:
    secret_file = check_secrets.scan_bytes("config/identity.secret", b"anything\n")
    assert [f.kind for f in secret_file] == ["secret-file"]

    store_file = check_secrets.scan_bytes(".peerdrop/tokens.json", b"{}\n")
    assert [f.kind for f in store_file] == ["secret-store"]

    nested_store = check_secrets.scan_bytes("tmp/.peerdrop/state.db", b"\x00\x01binary")
    assert [f.kind for f in nested_store] == ["secret-store"]


def test_blocks_pem_private_key_headers() -> None:
    for header in (PEM_OPENSSH, PEM_RSA, PEM_EC, PEM_GENERIC):
        findings = check_secrets.scan_bytes("deploy/key.txt", f"{header}\nbody\n".encode())
        assert len(findings) == 1
        assert findings[0].kind == "private-key"
        assert findings[0].line == 1


def test_blocks_personal_home_peerdrop_paths() -> None:
    for sample in (
        "home = '/home/jdoe/.peerdrop/tokens.json'\n",
        'dir = "/Users/jdoe/.peerdrop/"\n',
        r'dir = "C:\Users\jdoe\.peerdrop\identity"',
    ):
        findings = check_secrets.scan_bytes("scripts/run.py", sample.encode())
        assert len(findings) == 1, sample
        assert findings[0].kind == "personal-home-path"


def test_allows_doc_placeholders_and_test_fixtures() -> None:
    # Short doc placeholders do not match live tokens.
    assert check_secrets.scan_bytes("README.md", b"Keep `pdt_...` and `pdt_short` out of logs.\n") == []

    # Canonical spec vector bytes(range(32)) is allowed in source unit tests.
    assert check_secrets.scan_bytes("crates/peerdrop-cli/src/trace.rs", f'"{CANONICAL_VECTOR}"\n'.encode()) == []

    # Fixtures and test directories allow synthetic tokens.
    for path in (
        "docs/protocol/fixtures/tokens-v2.json",
        "crates/peerdrop-cli/tests/cli.rs",
        "interop/python/tests/test_tokens.py",
        "scripts/test_check_secrets.py",
    ):
        assert check_secrets.scan_bytes(path, f'"{LIVE_TOKEN}"\n'.encode()) == []

    # Docs/examples and placeholder users allow example .peerdrop paths.
    assert check_secrets.scan_bytes("docs/commands.md", b"Default: /home/jdoe/.peerdrop/\n") == []
    assert (
        check_secrets.scan_bytes("crates/peerdrop-cli/src/relay/service.rs", b'Path::new("/Users/a/.peerdrop")\n') == []
    )
    assert (
        check_secrets.scan_bytes("crates/peerdrop-cli/src/relay/service.rs", rb'Path::new(r"C:\Users\a\.peerdrop")')
        == []
    )


def test_blocks_utf16_bearer_tokens() -> None:
    for encoding in ("utf-16", "utf-16-le", "utf-16-be"):
        payload = f"share=peerdrop://v2/abc#{LIVE_TOKEN}\n".encode(encoding)
        findings = check_secrets.scan_bytes("notes.txt", payload)
        assert len(findings) == 1, encoding
        assert findings[0].kind == "bearer-token"
        assert findings[0].line == 1


def test_staged_mode_scans_index_blob(tmp_path: pathlib.Path, capsys, monkeypatch) -> None:
    # Simulate running inside a git hook in a linked worktree: strip all GIT_* vars
    # so neither git subprocesses nor check_secrets.main can touch the real repo.
    for key in [k for k in os.environ if k.startswith("GIT_")]:
        monkeypatch.delenv(key, raising=False)

    def run_git(*args: str) -> None:
        subprocess.run(["git", *args], cwd=tmp_path, check=True, capture_output=True)

    run_git("init")
    run_git("config", "user.email", "test@example.com")
    run_git("config", "user.name", "Test")

    # Stage a clean file -> passes.
    clean = tmp_path / "clean.txt"
    clean.write_text("hello world\n", encoding="utf-8")
    run_git("add", "clean.txt")
    assert check_secrets.main(["--root", str(tmp_path), "--staged"]) == 0
    capsys.readouterr()

    # Stage a leaked token, then scrub working copy without re-staging -> staged scan MUST still block!
    leaked = tmp_path / "leaked.txt"
    leaked.write_text(f"token={LIVE_TOKEN}\n", encoding="utf-8")
    run_git("add", "leaked.txt")
    leaked.write_text("clean now\n", encoding="utf-8")

    rc = check_secrets.main(["--root", str(tmp_path), "--staged"])
    err = capsys.readouterr().err
    assert rc == 1
    assert "leaked.txt:1" in err
    assert "bearer-token" in err

    # Re-stage the clean file -> passes again.
    run_git("add", "leaked.txt")
    assert check_secrets.main(["--root", str(tmp_path), "--staged"]) == 0


def test_repo_itself_is_clean() -> None:
    findings, scanned = check_secrets.scan_repo(check_secrets.ROOT)
    assert scanned > 0
    assert findings == []
