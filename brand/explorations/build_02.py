# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools", "brotli"]
# ///
"""Round 2: variations of A and H. Run: uv run build_02.py <font-cache-dir>"""
import re
from build import HERE, MARKS, svg, tear, wordmark  # importing build also rewrites round 1

P, D = "M28.5 85V48A19.5 19.5 0 0 1 67.5 48", "M67.5 11V48A19.5 19.5 0 0 1 28.5 48"
LINE = 'fill="none" stroke-width="13" stroke-linecap="round"'


def mask(i, cut):
    return f'<mask id="{i}" maskUnits="userSpaceOnUse" x="0" y="0" width="96" height="96"><path fill="#fff" d="M0 0H96V96H0Z"/>{cut}</mask>'


def solid(i, hole):
    """The A shape with a filled bowl, so the hole can take any shape."""
    return (mask(i, hole) + f'<g mask="url(#{i})"><path class="c2" d="M61 48V11A6.5 6.5 0 0 1 74 11V48A26 26 0 0 1 22 48Z"/>'
            '<path class="c1" d="M35 48V85A6.5 6.5 0 0 1 22 85V48A26 26 0 0 1 74 48Z"/></g>')


GAP = 'fill="none" stroke="#000" stroke-width="19.5"'
V = {
    "A0": MARKS["A"],
    "A1": f'<g {LINE}><path class="s1" d="{P}"/><path class="s1" d="{D}"/></g>',
    "A2": mask("g1", f'<path {GAP} d="M67.5 0V50"/>') + mask("g2", f'<path {GAP} d="M28.5 96V46"/>')
          + f'<g {LINE}><path class="s1" d="M28.5 85V60"/><path class="s2" d="M67.5 11V36"/></g>'
          f'<g fill="none" stroke-width="13"><path class="s1" mask="url(#g1)" d="{P}"/><path class="s2" mask="url(#g2)" d="{D}"/></g>',
    "A3": '<g fill="none" stroke-width="16"><path class="s2" d="M71 48A23 23 0 0 1 25 48"/><path class="s2" stroke-linecap="round" d="M71 13V48"/>'
          '<path class="s1" d="M25 48A23 23 0 0 1 71 48"/><path class="s1" stroke-linecap="round" d="M25 83V48"/></g>',
    "A4": solid("h4", tear(48, 50.5, 13, 225, 1.5)),
    "A5": solid("h5", '<path d="M35 35H48A13 13 0 0 1 61 48V61H48A13 13 0 0 1 35 48Z"/>'),
    "A6": '<g fill="none" stroke-width="9"><path class="s2" d="M72.5 48A24.5 24.5 0 0 1 23.5 48"/><path class="s2" stroke-linecap="round" d="M72.5 9V48"/>'
          '<path class="s1" d="M23.5 48A24.5 24.5 0 0 1 72.5 48"/><path class="s1" stroke-linecap="round" d="M23.5 87V48"/></g>'
          f'<g class="c1">{tear(48, 50.5, 10, 225, 1.5)}</g>',
    "H": MARKS["H"],
    "H1": f'{mask("h1", tear(48, 51.5, 14, 225, 2))}<circle class="c1" mask="url(#h1)" cx="48" cy="48" r="34"/>',
}

# key, name, change, verdict, mark, font, weight, tracking, o
R = [
    ("A0", "Original", "The one you picked, for comparison.", "The two blues make it weave, but the ends touch, so the two pieces merge in one colour.", "A0", "Geist", 600, -.035, False),
    ("A1", "One Piece", "One colour and one continuous shape.", "The simplest. It can be stamped, engraved or printed anywhere. It loses the idea of two peers.", "A1", "Geist", 600, -.035, False),
    ("A2", "Two Peers", "A small gap where each piece passes the other.", "You can see two equal pieces even in solid black. The gap is thin at 16 px.", "A2", "Geist", 600, -.035, False),
    ("A3", "Compact", "Shorter stems and a thicker line, to fill a square.", "The clearest at 16 px, so the best favicon and avatar. The letters are a little harder to read.", "A3", "Geist", 600, -.035, False),
    ("A4", "Drop Inside", "A blend with H. The hole in the ring becomes a drop.", "It says p, d and drop in one shape. The drop points up, so it no longer matches when turned around.", "A4", "Geist", 600, -.035, False),
    ("A5", "Leaf", "The hole has two points, one toward each peer.", "Keeps the upside-down trick and adds a little sharpness. It reads as a leaf or an eye before a drop.", "A5", "Geist", 600, -.035, False),
    ("A6", "Carried", "A thin ring holding a solid drop.", "Shows something being carried between two sides. It has the most parts, and it is the busiest when small.", "A6", "Geist", 600, -.035, False),
    ("H0", "Original", "The plain drop in a typewriter-style name.", "Feels like a command line tool. The o reads as a drop first and a letter second.", "H", "Geist Mono", 600, -.045, "drop"),
    ("H1", "Drop in the o", "The o stays round, and the drop is the hole.", "Easier to read, and the icon is less ordinary than a plain drop.", "H1", "Geist Mono", 600, -.045, "hole"),
    ("H2", "Softer Letters", "The same solid drop in a rounder typeface.", "Friendlier and closer to A. It has less of the command line feel.", "H", "Geist", 600, -.035, "drop"),
    ("AH", "Both Together", "The A4 symbol beside the H1 style of name.", "The same drop appears in both, so the symbol and the name can be used apart and still match.", "A4", "Geist", 600, -.035, "hole"),
]


def name(fam, wt, tr, o):
    body, l, t, w, h, xh = wordmark("peerdrop", fam, wt, tr, o == "drop")
    if o == "hole":  # swap the o outline for a ring with a drop-shaped hole
        n = [m for m in re.finditer(r'<path transform="translate\(([\d.-]+) 0\) scale\(([\d.]+).*?/>', body)][6]
        _, ol, _, ow, oh, _ = wordmark("o", fam, wt, tr)
        cx, cy, r = float(n[1]) + ol + ow / 2, -xh / 2, oh / 2
        rx = ow / 2
        i = f"o{fam.replace(' ', '')}{len(used)}"; used.append(i)
        hole = f'<mask id="{i}" maskUnits="userSpaceOnUse" x="0" y="-100" width="600" height="130"><path fill="#fff" d="M0 -100H600V30H0Z"/><g fill="#000">{tear(cx, cy + 2.2, r * .43, 225, 1)}</g></mask>'
        body = body.replace(n[0], f'{hole}<ellipse class="c1" mask="url(#{i})" cx="{cx:.2f}" cy="{cy:.2f}" rx="{rx:.2f}" ry="{r:.2f}"/>')
    return f'<g class="ink">{body}</g>', l, w, xh


used = []


def lockup(d, h=64):
    body, l, w, xh = name(*d[5:9])
    if d[0][0] == "H":
        return svg(body, f"{l - 2:.1f} -86 {w + 4:.1f} 112", (w + 4) * h / 112, h, "peerdrop", "lock")
    body = f'<g transform="translate(-100 {-xh / 2 - 48:.1f})">{V[d[4]]}</g>' + body
    return svg(body, f"-82 -90 {84 + l + w:.1f} 120", (84 + l + w) * h / 112, h * 120 / 112, "peerdrop", "lock")


L, K = "--c1:#2453E6;--c2:#7FA8FF;--ink:#111827", "--c1:#5E86FF;--c2:#B3CBFF;--ink:#F3F6FF"
cards = []
for d in R:
    m = V[d[4]]
    head = lambda: f'{lockup(d)}<p class="tag">Send files and folders between independent apps.</p>'
    cards.append(f'''<section id="{d[0]}"><h2><span>{d[0]}</span>{d[1]}</h2><p class="idea"><b>{d[2]}</b> {d[3]}</p>
<div class="pair"><div class="head light" style="{L}">{head()}</div><div class="head dark" style="{K}">{head()}</div></div>
<div class="strip"><div class="cell light" style="{L}"><span class="tile">{svg(m, "0 0 96 96", 50, 50)}</span>{"".join(svg(m, "0 0 96 96", s, s) for s in (32, 24, 16))}</div>
<div class="cell light" style="--c1:#111;--c2:#111">{svg(m, "0 0 96 96", 44, 44)}</div><div class="cell black" style="--c1:#fff;--c2:#fff">{svg(m, "0 0 96 96", 44, 44)}</div></div></section>''')

grid = "".join(f'<a href="#{d[0]}" class="light" style="{L}">{svg(V[d[4]], "0 0 96 96", 76, 76)}<span><b>{d[0]}</b> {d[1]}</span></a>' for d in R if d[0] not in ("H2", "AH"))
names = "".join(f'<a href="#{d[0]}" class="light" style="{L}">{lockup(d, 52)}<span><b>{d[0]}</b> {d[1]}</span></a>' for d in R if d[0] in ("H0", "H1", "H2", "AH"))

page = (HERE / "01-directions.html").read_text(encoding="utf-8")
css = page[page.index("<style>") + 7:page.index("</style>")]
css += ".grid{grid-template-columns:repeat(3,1fr)}.names{grid-template-columns:1fr 1fr;margin-top:16px}.tile{width:64px;height:64px;border-radius:15px;background:#E8EEFF}@media(max-width:560px){.names{grid-template-columns:1fr}}"
(HERE / "02-variations.html").write_text(
    f'<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>PeerDrop logo variations, round 2</title><style>{css}</style>'
    f'<body><nav class="grid" aria-label="Symbols">{grid}</nav><nav class="grid names" aria-label="Names">{names}</nav>{"".join(cards)}</body></html>', encoding="utf-8")
