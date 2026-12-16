# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11", "resvg-py>=0.2"]
# ///
"""Build every PeerDrop brand file from the locked artwork. Run: uv run brand/build.py"""

import io
import json
from pathlib import Path

import resvg_py
from PIL import Image

HERE = Path(__file__).parent
PATHS = json.loads((HERE / "paths.json").read_text(encoding="utf-8"))
BLUE, SKY, INK = "#2453E6", "#7FA8FF", "#111827"
BLUE_DARK, SKY_DARK, PAPER = "#5E86FF", "#B3CBFF", "#F3F6FF"

# One peer. The other is the same path turned 180 degrees about (48, 48).
PEER = "M22 48A26 26 0 0 1 57.75 23.9V39.4A13 13 0 0 0 35 48V85A6.5 6.5 0 0 1 22 85Z"
# For 24 px and below: thicker line, shorter stem, wider gap.
PEER_SMALL = "M17 48A31 31 0 0 1 57 18.34V37.28A14 14 0 0 0 34 48V83A8.5 8.5 0 0 1 17 83Z"


def symbol(p, d, path=PEER):
    return f'<path fill="{p}" d="{path}"/><path fill="{d}" d="{path}" transform="rotate(180 48 48)"/>'


def wordmark(ink, drop):
    w = PATHS["wordmark"]
    o = w["drop"]
    return f'<path fill="{ink}" d="{w["letters"]}"/><path fill="{drop}" d="{o["d"]}" transform="rotate(225 {o["cx"]:.2f} {o["cy"]:.2f})"/>'


def svg(body, box, title="PeerDrop"):
    x, y, w, h = box
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x:g} {y:g} {w:g} {h:g}" width="{w:g}" height="{h:g}" role="img">'
        f"<title>{title}</title>{body}</svg>\n"
    )


def png(text, width):
    return Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=text, width=width)))).convert("RGBA")


def save(name, text):
    path = HERE / "svg" / name
    path.parent.mkdir(exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


left, t, r, b = PATHS["wordmark"]["box"]
t = min(t, PATHS["wordmark"]["drop"]["tip"])
WORD = (round(left, 2), round(t, 2), round(r - left, 2), round(b - t, 2))
SQUARE = (0, 0, 96, 96)

for kind, (p, d, ink, drop) in {
    "color": (BLUE, SKY, INK, BLUE),
    "reverse": (BLUE_DARK, SKY_DARK, PAPER, BLUE_DARK),
    "black": ("#000",) * 4,
    "white": ("#fff",) * 4,
}.items():
    save(f"symbol-{kind}.svg", svg(symbol(p, d), SQUARE))
    save(f"symbol-small-{kind}.svg", svg(symbol(p, d, PEER_SMALL), SQUARE))
    save(f"wordmark-{kind}.svg", svg(wordmark(ink, drop), WORD))

avatar = svg(
    f'<path fill="{BLUE}" d="M0 0H160V160H0Z"/><g transform="translate(32 32)">{symbol("#fff", SKY_DARK)}</g>',
    (0, 0, 160, 160),
)
save("avatar.svg", avatar)

# Cropped close so it fills a browser tab.
TIGHT = (4, 4, 88, 88)
favicon = svg(symbol(BLUE, SKY, PEER_SMALL), TIGHT)
save("favicon.svg", favicon)

# GitHub social preview: 1280 x 640, name and one line.
x, y, w, h = WORD
k = 760 / w
a, c, e, f = PATHS["tagline"]["box"]
social = svg(
    f'<path fill="{BLUE}" d="M0 0H1280V640H0Z"/>'
    f'<g transform="translate({640 - (x + w / 2) * k:.2f} {282 - (y + h / 2) * k:.2f}) scale({k:.4f})">{wordmark("#fff", SKY_DARK)}</g>'
    f'<path fill="#fff" transform="translate({640 - (a + e) / 2:.2f} 478)" d="{PATHS["tagline"]["letters"]}"/>',
    (0, 0, 1280, 640),
    "PeerDrop, an open file transfer protocol",
)
save("social.svg", social)

out = HERE / "png"
out.mkdir(exist_ok=True)
png(avatar, 1024).convert("RGB").save(out / "avatar.png", optimize=True)
png(social, 1280).convert("RGB").save(out / "social.png", optimize=True)
png(svg(symbol(BLUE, SKY), SQUARE), 1024).save(out / "symbol.png", optimize=True)
png(svg(wordmark(INK, BLUE), WORD), 1600).save(out / "wordmark.png", optimize=True)
icons = [png(favicon, s) for s in (48, 32, 16)]
icons[0].save(out / "favicon.ico", sizes=[i.size for i in icons], append_images=icons[1:])

assert Image.open(out / "social.png").size == (1280, 640)
assert Image.open(out / "favicon.ico").info["sizes"] == {(16, 16), (32, 32), (48, 48)}
assert not [p for p in (HERE / "svg").glob("*.svg") if "<text" in p.read_text(encoding="utf-8")], (
    "lettering must be outlines"
)
