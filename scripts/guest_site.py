"""Add download links and script-free npm packages to a clean guest web build."""

import argparse
import json
from pathlib import Path
import re
import shutil
import tarfile
import tempfile

from guest_pack import SOURCE, VERSION, sha
from package import unpack

PLATFORMS = {
    "win32-x64": "Windows x64",
    "darwin-arm64": "Mac · Apple silicon",
    "darwin-x64": "Mac · Intel",
    "linux-x64": "Linux x64",
    "linux-arm64": "Linux arm64",
}


def anonymous(member):
    member.uname = member.gname = ""
    member.uid = member.gid = member.mtime = 0
    return member


def pack(folder, destination, manifest):
    (folder / "package.json").write_text(
        json.dumps({"version": VERSION, "private": True, "license": "MIT OR Apache-2.0", **manifest})
    )
    with tarfile.open(destination, "w:gz", compresslevel=5) as tar:
        for path in sorted(folder.rglob("*")):
            if path.is_file():
                tar.add(
                    path, arcname="package/" + path.relative_to(folder).as_posix(), recursive=False, filter=anonymous
                )


def stage(site: Path, kits: Path, origin: str):
    if not re.fullmatch(r"https://[a-z0-9.-]+", origin):
        raise ValueError("Expected an HTTPS origin without a trailing slash")
    packages = site / "kits"
    packages.mkdir()
    dependencies = {}
    hashes = {}
    links = []
    with tempfile.TemporaryDirectory() as tmp:
        for platform, label in PLATFORMS.items():
            system, arch = platform.split("-")
            windows = system == "win32"
            archive = kits / ("PeerDrop-Check-" + platform + (".zip" if windows else ".tar.gz"))
            folder = unpack(archive, Path(tmp) / platform)
            if folder.name != platform:
                raise ValueError("Unexpected platform")
            exe = folder / ("PeerDrop Check.exe" if windows else "PeerDrop Check")
            hashes[platform] = sha(exe)
            # Package only verified release files. Do not publish the local build account.
            public = packages / archive.name
            if windows:
                shutil.copyfile(archive, public)
            else:
                with tarfile.open(public, "w:gz", compresslevel=5) as tar:
                    tar.add(folder, arcname=platform, filter=anonymous)
            (packages / (archive.name + ".sha256")).write_text(f"{sha(public)}  {archive.name}\n", encoding="ascii")
            name = "peerdrop-check-" + platform
            package = packages / (name + "-" + hashes[platform][:12] + ".tgz")
            pack(folder, package, {"name": name, "os": [system], "cpu": [arch]})
            dependencies[name] = origin + "/kits/" + package.name
            links.append(
                f'<li><a href="./kits/{archive.name}">{label}</a> · <a href="./kits/{archive.name}.sha256" aria-label="{label} checksum">SHA-256</a></li>'
            )
        root = Path(tmp) / "launcher"
        root.mkdir()
        shutil.copyfile(SOURCE / "hosted.cjs", root / "run.cjs")
        (root / "run.cjs").chmod(0o755)
        (root / "launchers.json").write_text(json.dumps(hashes))
        pack(
            root,
            site / "check.tgz",
            {
                "name": "peerdrop-check-hosted",
                "bin": {"peerdrop-check": "run.cjs"},
                "optionalDependencies": dependencies,
            },
        )
    html = site / "index.html"
    extra = f"""<details>
<summary>Host a test or download a desktop kit</summary>
<p>Run this command with Node.js 18 or newer, or download a kit below. Select Host and privately send the invitation file to your tester.</p>
<code>npx {origin}/check.tgz</code>
<ul>{"".join(links)}</ul>
<p>Extract the whole kit. Open PeerDrop Check or Start.command on Mac. The builds are unsigned. Keep your system protections on. Linux requires glibc 2.35 or newer.</p>
</details>"""
    html.write_text(html.read_text(encoding="utf-8").replace("</main>", extra + "\n</main>"), encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("site", type=Path)
    parser.add_argument("kits", type=Path)
    parser.add_argument("origin")
    args = parser.parse_args()
    stage(args.site, args.kits, args.origin)
