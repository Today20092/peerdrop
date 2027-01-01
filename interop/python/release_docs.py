"""Refresh the live package references without rewriting examples from older releases."""

import argparse
import re
import tomllib

REFERENCES = {
    "crates/peerdrop/README.md": ("https://crates.io/crates/peerdrop/", 'peerdrop = "'),
    "crates/peerdrop-cli/README.md": ("https://crates.io/crates/peerdrop-cli/", "--tag v", "--version '="),
    "docs/versioning.md": ("`peerdrop` and `peerdrop-cli` ", ", tag `v", "| `peerdrop-local` | "),
    "docs/bindings/packages.md": ("pnpm add ./peerdrop-local-",),
    "site/src/data/compare.ts": ('release: "PeerDrop ',),
    "site/src/data/build.ts": ('peerdrop = "',),
    # Every version in the first guide is the release that it tells people to install.
    "docs/protocol/minimal-v2.md": (),
}


def with_version(text, prefix, version, name):
    text, count = re.subn(re.escape(prefix) + r"[0-9]+\.[0-9]+\.[0-9]+", prefix + version, text)
    if count != 1:
        raise ValueError(f"expected one version after {prefix!r} in {name}")
    return text


def pages():
    import registry

    library = tomllib.loads((registry.ROOT / "crates/peerdrop/Cargo.toml").read_text("utf-8"))
    cli = tomllib.loads((registry.ROOT / "crates/peerdrop-cli/Cargo.toml").read_text("utf-8"))
    version = library["package"]["version"]
    if not re.fullmatch(r"0\.[0-9]+\.[0-9]+", version):
        raise ValueError("1.0.0 needs the owner's decision in docs/versioning.md")
    # The command uses unstable features of the library, so it takes exactly this one, its tests too.
    needs = {cli[table]["peerdrop"]["version"] for table in ("dependencies", "dev-dependencies")}
    if version != cli["package"]["version"] or needs != {f"={version}"}:
        raise ValueError("the command, library and dependency must have the same version")

    result = {}
    for name, prefixes in REFERENCES.items():
        path = registry.ROOT / name
        text = path.read_text("utf-8")
        for prefix in prefixes:
            text = with_version(text, prefix, version, name)
        if name == "docs/versioning.md":
            for crate in (
                "peerdrop-web",
                "peerdrop-altersend",
                "peerdrop-localsend",
                "peerdrop-sendme",
                "peerdrop-wormhole",
            ):
                manifest = tomllib.loads((registry.ROOT / "crates" / crate / "Cargo.toml").read_text("utf-8"))
                text = with_version(text, f"| `{crate}` | ", manifest["package"]["version"], name)
            peer = tomllib.loads((registry.ROOT / "interop/python/pyproject.toml").read_text("utf-8"))
            text = with_version(text, "| `peerdrop-py` | ", peer["project"]["version"], name)
        if name == "docs/protocol/minimal-v2.md":
            text = re.sub(r"(?<![0-9.])0\.[0-9]+\.[0-9]+\b", version, text)
        result[path] = text
    result[registry.OUT / "dashboard.md"] = "\n".join(registry.table(registry.directory())) + "\n"
    return result


if __name__ == "__main__":
    argparse.ArgumentParser(description=__doc__).parse_args()
    for path, content in pages().items():
        if content != path.read_text("utf-8"):
            path.write_text(content, encoding="utf-8", newline="\n")
