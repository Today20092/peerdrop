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
}


def pages():
    import registry

    library = tomllib.loads((registry.ROOT / "crates/peerdrop/Cargo.toml").read_text("utf-8"))
    cli = tomllib.loads((registry.ROOT / "crates/peerdrop-cli/Cargo.toml").read_text("utf-8"))
    version = library["package"]["version"]
    if not re.fullmatch(r"0\.[0-9]+\.[0-9]+", version):
        raise ValueError("1.0.0 needs the owner's decision in docs/versioning.md")
    if not version == cli["package"]["version"] == cli["dependencies"]["peerdrop"]["version"]:
        raise ValueError("the command, library and dependency must have the same version")

    result = {}
    for name, prefixes in REFERENCES.items():
        path = registry.ROOT / name
        text = path.read_text("utf-8")
        for prefix in prefixes:
            text, count = re.subn(re.escape(prefix) + r"[0-9]+\.[0-9]+\.[0-9]+", prefix + version, text)
            if count != 1:
                raise ValueError(f"expected one version after {prefix!r} in {name}")
        result[path] = text
    result[registry.OUT / "dashboard.md"] = "\n".join(registry.table(registry.directory())) + "\n"
    return result


if __name__ == "__main__":
    argparse.ArgumentParser(description=__doc__).parse_args()
    for path, content in pages().items():
        if content != path.read_text("utf-8"):
            path.write_text(content, encoding="utf-8", newline="\n")
