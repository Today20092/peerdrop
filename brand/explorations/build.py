# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools", "brotli"]
# ///
"""Round 1 of the PeerDrop logo exploration. Run: uv run build.py <font-cache-dir>"""
import html, re, sys, urllib.parse, urllib.request
from pathlib import Path
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont

HERE = Path(__file__).parent
CACHE = Path(sys.argv[1])
CACHE.mkdir(parents=True, exist_ok=True)


def font(family, weight):
    f = CACHE / f"{family.replace(' ', '')}-{weight}.ttf"
    if not f.exists():
        url = f"https://fonts.googleapis.com/css2?family={urllib.parse.quote(family)}:wght@{weight}"
        css = urllib.request.urlopen(url).read().decode()  # the default client is served static TTF
        f.write_bytes(urllib.request.urlopen(re.search(r"url\((.*?)\)", css)[1]).read())
    return TTFont(f)


def wordmark(text, family, weight, track, drop_o=False):
    """Outlined text. Returns (svg body, x0, y_top, width, height, x_height), baseline at y=0."""
    f = font(family, weight)
    gs, cmap, upm = f.getGlyphSet(), f.getBestCmap(), f["head"].unitsPerEm
    s, x, out, box = 100 / upm, 0, [], []
    xh = f["OS/2"].sxHeight * s
    for ch in text:
        g = gs[cmap[ord(ch)]]
        b = BoundsPen(gs); g.draw(b)
        x0, y0, x1, y1 = (v * s for v in b.bounds)
        if drop_o and ch == "o":
            r = (x1 - x0) / 2 * 0.98
            out.append(f'<g class="c1">{tear(x + (x0 + x1) / 2, -r + 1.2, r, 225, 3)}</g>')
        else:
            p = SVGPathPen(gs, ntos=lambda v: f"{v:g}"); g.draw(p)
            out.append(f'<path transform="translate({x:.2f} 0) scale({s:.5f} {-s:.5f})" d="{p.getCommands()}"/>')
        box.append((x + x0, -y1, x + x1, -y0))
        x += g.width * s + track * 100
    l, t = min(b[0] for b in box), min(b[1] for b in box)
    r, d = max(b[2] for b in box), max(b[3] for b in box)
    return "".join(out), l, t, r - l, d - t, xh


def tear(cx, cy, r, turn=0, t=2.5):
    """Circle with one squared corner. turn=0 points down-right; 225 points straight up."""
    a, b = cx + r, cy + r
    return (f'<path transform="rotate({turn} {cx:.2f} {cy:.2f})" d="M{a:.2f} {cy:.2f}A{r:.2f} {r:.2f} 0 1 0 {cx:.2f} {b:.2f}'
            f'H{a - t:.2f}Q{a:.2f} {b:.2f} {a:.2f} {b - t:.2f}Z"/>')


def g(cls, body):
    return f'<g class="{cls}">{body}</g>'


MARKS = {
    "A": '<g fill="none" stroke-width="13" stroke-linecap="round"><path class="s2" d="M67.5 11V48A19.5 19.5 0 0 1 28.5 48" stroke-linecap="butt"/>'
         '<path class="s2" d="M67.5 11V30"/><path class="s1" d="M28.5 85V66"/>'
         '<path class="s1" d="M28.5 85V48A19.5 19.5 0 0 1 67.5 48" stroke-linecap="butt"/></g>',
    "B": '<path class="c1" d="M60 34V36H36V60H34A26 26 0 1 1 60 34Z"/><path class="c2" d="M36 62V60H60V36H62A26 26 0 1 1 36 62Z"/>',
    "C": g("c1", tear(28, 59, 19, 225)) + g("c2", tear(68, 37, 19, 45)),
    "D": '<path class="c1" d="M46 15V63Q46 66 43 66A27 27 0 0 1 43 12Q46 12 46 15Z"/><path class="c2" d="M50 33V81Q50 84 53 84A27 27 0 0 0 53 30Q50 30 50 33Z"/>',
    "E": '<path class="c1" d="M45.5 11H29A18 18 0 0 0 11 29V67A18 18 0 0 0 29 85H45.5C11.5 60 79.5 36 45.5 11Z"/><path class="c2" transform="rotate(180 48 48)" d="M45.5 11H29A18 18 0 0 0 11 29V67A18 18 0 0 0 29 85H45.5C11.5 60 79.5 36 45.5 11Z"/>',
    "F": '<path class="c1" fill-rule="evenodd" d="M22 37A29 29 0 1 1 38 63V82A8 8 0 0 1 22 82ZM51 17.5L42.2 28.5A12.4 12.4 0 1 0 59.8 28.5Z"/>',
    "G": g("c1", tear(48, 55, 32, 225, 7)) + g("eye", '<ellipse cx="48" cy="53" rx="4.6" ry="7"/><ellipse cx="65" cy="53" rx="4.6" ry="7"/>'),
    "H": g("c1", tear(48, 56, 30, 225, 4)),
}

# key, name, idea, strength, risk, text, font, weight, tracking, light(c1,c2,ink), dark(c1,c2,ink), tile
D = [
    ("A", "Turnaround", "A p and a d sharing one bowl. Turn it upside down and you get the same shape, because both peers are equal.",
     "It comes from the name itself, and it only suits this name.", "Reads as an abstract symbol until you notice the letters.",
     "peerdrop", "Geist", 600, -.035, ("#2453E6", "#7FA8FF", "#111827"), ("#5E86FF", "#B3CBFF", "#F3F6FF"), "#E8EEFF"),
    ("B", "Shared Square", "Two drops meet. Where they overlap there is a small square: the file that both sides now hold.",
     "Says two peers and one file with only two shapes.", "The empty square starts to close up at 16 px.",
     "peerdrop", "Figtree", 700, -.03, ("#F26A3D", "#34317F", "#221F4F"), ("#FF8259", "#A5A1FF", "#F6F3FF"), "#FFEDE5"),
    ("C", "Give and Take", "One drop up, one drop down. A softer version of the usual upload and download arrows.",
     "The easiest one to understand at a glance.", "Can look like water or weather without the name.",
     "peerdrop", "Nunito", 800, -.02, ("#0B7A75", "#4FC3B5", "#0C302F"), ("#2FB3A6", "#9BE5DA", "#EFFBF9"), "#DFF5F1"),
    ("D", "Offset", "One circle, cut in half and shifted. Two halves in different places that still belong together.",
     "The boldest and simplest. It stays sharp at any size.", "The most abstract. It does not say files or drops.",
     "PeerDrop", "Instrument Sans", 600, -.035, ("#17181C", "#F0B400", "#17181C"), ("#FFFFFF", "#FFC933", "#FFFFFF"), "#FFF4CF"),
    ("E", "Interlock", "Two different pieces with one matching edge. The apps differ and the protocol is the line where they fit.",
     "The best match for a protocol and a library.", "Close to a puzzle piece or yin and yang.",
     "PeerDrop", "Outfit", 600, -.02, ("#6847E8", "#EE8DB8", "#231A4A"), ("#9179FF", "#FFABCF", "#F7F3FF"), "#F0EBFF"),
    ("F", "Letter Drop", "A solid p with a drop for the hole in the letter.",
     "A clear initial. Works well as an avatar or favicon.", "Letter logos are common, and it can hint at a map pin.",
     "peerdrop", "Manrope", 800, -.04, ("#0B7F49", "#0B7F49", "#10281C"), ("#3CC982", "#3CC982", "#F0FBF5"), "#E0F5E9"),
    ("G", "Peek", "A drop that is peering to the side. Peer also means to look.",
     "Friendly and memorable. It can grow into a mascot.", "Too playful if you want it to feel like infrastructure.",
     "peerdrop", "Rubik", 600, -.025, ("#FFC02E", "#FFC02E", "#2A2110"), ("#FFCB52", "#FFCB52", "#FFF8E6"), "#FFF3D1"),
    ("H", "Just the Name", "No separate symbol. The o becomes the drop, and that drop is the icon when you need one.",
     "The least branding. Suits a command line tool.", "A plain drop is not distinctive by itself.",
     "peerdrop", "Geist Mono", 600, -.045, ("#0A84E0", "#0A84E0", "#15181D"), ("#4DB2FF", "#4DB2FF", "#F4F7FA"), "#E2F2FF"),
]


def svg(body, box, w, h, label=None, cls=""):
    a = f'role="img" aria-label="{label}"' if label else 'aria-hidden="true"'
    return f'<svg class="{cls}" {a} viewBox="{box}" width="{w:g}" height="{h:g}">{body}</svg>'


def lockup(d, h=64):
    key, text, fam, wt, tr = d[0], *d[5:9]
    body, l, t, w, ht, xh = wordmark(text, fam, wt, tr, key == "H")
    body = f'<g class="ink">{body}</g>'
    if key == "H":
        return svg(body, f"{l - 2:.1f} -84 {w + 4:.1f} 112", (w + 4) * h / 112, h, "peerdrop", "lock")
    m = 1.0  # mark is 96 units beside a 100 unit em, centred between ascender and baseline
    mid = -xh / 2 if key == "A" else -36
    body = f'<g transform="translate({-112 - 0:.0f} {mid - 48 * m:.1f}) scale({m})">{MARKS[key]}</g>' + body
    return svg(body, f"-112 -90 {112 + l + w + 2:.1f} 120", (114 + l + w) * h / 112, h * 120 / 112, text, "lock")


cards = []
for d in D:
    key, name, idea, good, risk = d[:5]
    css = lambda c, eye: f"--c1:{c[0]};--c2:{c[1]};--ink:{c[2]};--eye:{eye}"
    light, dark, tile = d[9], d[10], d[11]
    icon = lambda s, r: f'<span class="tile" style="width:{s}px;height:{s}px;border-radius:{r}px;background:{tile}">{svg(MARKS[key], "0 0 96 96", s * .76, s * .76)}</span>'
    mono = lambda c, bg: svg(MARKS[key], "0 0 96 96", 44, 44)
    sizes = "".join(svg(MARKS[key], "0 0 96 96", s, s) for s in (32, 24, 16))
    head = lambda: f'{lockup(d)}<p class="tag">Send files and folders between independent apps.</p><p class="links"><b>Send a file</b> · Rust SDK · Command · Specification</p>'
    cards.append(f'''<section id="{key}"><h2><span>{key}</span>{name}</h2><p class="idea">{idea}</p>
<div class="pair"><div class="head light" style="{css(light, '#2A2110')}">{head()}</div><div class="head dark" style="{css(dark, '#2A2110')}">{head()}</div></div>
<div class="strip"><div class="cell light" style="{css(light, '#2A2110')}">{icon(64, 15)}{sizes}</div>
<div class="cell light" style="{css(('#111',) * 3, '#fff')}">{mono(0, 0)}</div><div class="cell black" style="{css(('#fff',) * 3, '#111')}">{mono(0, 0)}</div></div>
<dl><div><dt>Why it works</dt><dd>{good}</dd></div><div><dt>Watch out for</dt><dd>{risk}</dd></div></dl></section>''')

grid = "".join(f'<a href="#{d[0]}" class="light" style="--c1:{d[9][0]};--c2:{d[9][1]};--eye:#2A2110">{svg(MARKS[d[0]], "0 0 96 96", 72, 72)}<span><b>{d[0]}</b> {d[1]}</span></a>' for d in D)

(HERE / "01-directions.html").write_text(f'''<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>PeerDrop logo directions, round 1</title>
<style>
*{{box-sizing:border-box}}body{{margin:0;font-family:var(--font-sans,system-ui,sans-serif);color:var(--foreground,#1f2328);line-height:1.5}}
svg{{display:block;flex:none}}.c1{{fill:var(--c1)}}.c2{{fill:var(--c2)}}.s1{{stroke:var(--c1)}}.s2{{stroke:var(--c2)}}.ink{{fill:var(--ink)}}.eye{{fill:var(--eye)}}
.light{{background:#fff;color:#59636e}}.dark{{background:#0d1117;color:#9198a1}}.black{{background:#111}}
.grid{{display:grid;grid-template-columns:repeat(4,1fr);gap:1px;background:#d1d9e0;border:1px solid #d1d9e0;border-radius:12px;overflow:hidden}}
.grid a{{display:grid;justify-items:center;gap:14px;padding:26px 8px 16px;text-decoration:none;font-size:13px;color:#1f2328}}.grid a:focus-visible{{outline:3px solid #2453E6;outline-offset:-3px}}
section{{margin-top:56px;scroll-margin-top:16px}}h2{{margin:0;font-size:22px;line-height:1.2;letter-spacing:-.01em}}h2 span{{margin-right:10px;opacity:.6}}.idea{{margin:8px 0 18px;max-width:62ch}}
.pair{{display:grid;grid-template-columns:1fr 1fr;border:1px solid #8b949e55;border-radius:12px 12px 0 0;overflow:hidden}}
.head{{display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;padding:36px 14px 30px;min-width:0}}.lock{{max-width:100%;height:auto}}
.tag{{margin:16px 0 0;font-size:13.5px}}.links{{margin:8px 0 0;font-size:12px}}
.strip{{display:grid;grid-template-columns:1fr 96px 96px;border:1px solid #8b949e55;border-top:0;border-radius:0 0 12px 12px;overflow:hidden}}
.cell{{display:flex;align-items:center;justify-content:center;gap:24px;padding:18px 12px}}.tile{{display:grid;place-items:center}}
dl{{display:grid;grid-template-columns:1fr 1fr;gap:8px 24px;margin:16px 0 0;font-size:14px}}dt{{font-weight:600}}dd{{margin:0}}
@media(max-width:560px){{.grid{{grid-template-columns:1fr 1fr}}.pair,dl{{grid-template-columns:1fr}}.strip{{grid-template-columns:1fr 68px 68px}}.cell{{gap:14px}}}}
</style><body><nav class="grid" aria-label="All eight directions">{grid}</nav>{"".join(cards)}</body></html>''', encoding="utf-8")
