# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools", "brotli"]
# ///
"""Round 3: how A2 and H0 work together, and the typeface. Run: uv run build_03.py <font-cache-dir>"""
from build import HERE, svg, wordmark
from build_02 import V, mask

GAP = 'fill="none" stroke="#000" stroke-width="27"'
# Small cut of A2 for 16 to 24 px: thicker line, shorter stems, wider gap.
SMALL = (mask("s1", f'<path {GAP} d="M70.5 0V50"/>') + mask("s2", f'<path {GAP} d="M25.5 96V46"/>')
         + '<g fill="none" stroke-width="17"><path class="s1" stroke-linecap="round" d="M25.5 83V62"/><path class="s2" stroke-linecap="round" d="M70.5 13V34"/>'
         '<path class="s1" mask="url(#s1)" d="M25.5 83V48A22.5 22.5 0 0 1 70.5 48"/><path class="s2" mask="url(#s2)" d="M70.5 13V48A22.5 22.5 0 0 1 25.5 48"/></g>')

FONTS = [
    ("Geist Mono", 600, -.045, "Even and quiet, with round bowls that match the drop. The r has a clear foot, so it looks like a terminal without trying hard."),
    ("JetBrains Mono", 700, -.045, "Compact and very familiar to programmers. It looks more like a code editor than a logo."),
    ("Red Hat Mono", 600, -.045, "Rounder and friendlier. Already linked to another company's brand."),
    ("Spline Sans Mono", 600, -.045, "Compact and dark, with tighter curves. It is close to Geist Mono, but less open."),
    ("Martian Mono", 600, -.06, "Heavy and slightly square, with the most personality. The squarer bowls match the round drop less well."),
    ("Sono", 600, -.03, "The softest and widest. Its rounded ends match the symbol best, but it feels a little informal."),
]


def name(fam, wt, tr, drop, xh_target=54.0):
    body, l, t, w, h, xh = wordmark("peerdrop", fam, wt, tr, drop)
    k = xh_target / xh  # same x-height for every face, so the letters compare fairly
    return f'<g class="ink" transform="translate({-l * k:.2f} 0) scale({k:.4f})">{body}</g>', w * k


def alone(fam, wt, tr, h=64, drop=True):
    body, w = name(fam, wt, tr, drop)
    return svg(body, f"-2 -86 {w + 4:.1f} 112", (w + 4) * h / 112, h, "peerdrop", "lock")


def beside(drop, h=64):
    body, w = name("Geist Mono", 600, -.045, drop)
    return svg(f'<g transform="translate(-100 -75)">{V["A2"]}</g>' + body, f"-82 -90 {84 + w:.1f} 120", (84 + w) * h / 112, h * 120 / 112, "peerdrop", "lock")


L, K = "--c1:#2453E6;--c2:#7FA8FF;--ink:#111827", "--c1:#5E86FF;--c2:#B3CBFF;--ink:#F3F6FF"
TAG = '<p class="tag">Send files and folders between independent apps.</p>'
pair = lambda f: f'<div class="pair"><div class="head light" style="{L}">{f()}{TAG}</div><div class="head dark" style="{K}">{f()}{TAG}</div></div>'
sec = lambda i, t, d, f, extra="": f'<section id="{i}"><h2><span>{i}</span>{t}</h2><p class="idea">{d}</p>{pair(f)}{extra}</section>'
small = "".join(f'<span class="sz">{svg(SMALL if s < 32 else V["A2"], "0 0 96 96", s, s)}<small>{s}</small></span>' for s in (48, 32, 24, 16))
avatar = lambda bg, st: f'<span class="av" style="background:{bg};{st}">{svg(V["A2"], "0 0 96 96", 60, 60)}</span>'
icons = (f'<div class="strip one"><div class="cell light" style="{L}">{avatar("#E8EEFF", "")}{avatar("#2453E6", "--c1:#fff;--c2:#B3CBFF")}{small}</div></div>')

use = (sec("U1", "Name on top, symbol for small spaces", "<b>Recommended.</b> The README shows only the name. The symbol appears where the name cannot fit: the avatar, the favicon and the package page. You never see two ideas at once.", lambda: alone("Geist Mono", 600, -.045), icons)
       + sec("U2", "Symbol beside a plain name", "The usual logo. The symbol is always next to the name, so people learn it faster. The drop is gone.", lambda: beside(False))
       + sec("U3", "Symbol beside the drop name", "Everything in one line. The symbol and the drop compete, and this is the busy feeling you described in A4.", lambda: beside(True)))
types = "".join(f'<div class="face light" style="{L}"><div>{alone(f, w, t, 58)}</div><p><b>T{i} {f}</b><br>{why}</p></div>' for i, (f, w, t, why) in enumerate(FONTS, 1))

page = (HERE / "01-directions.html").read_text(encoding="utf-8")
css = page[page.index("<style>") + 7:page.index("</style>")] + """
h1{font-size:26px;line-height:1.2;letter-spacing:-.015em;margin:0 0 4px}h1:not(:first-child){margin-top:72px}h1+section{margin-top:24px}
.one{grid-template-columns:1fr}.cell{flex-wrap:wrap}.av{display:grid;place-items:center;width:84px;height:84px;border-radius:50%}.sz{display:grid;justify-items:center;gap:8px}small{font-size:11px;color:#59636e}
.faces{display:grid;gap:1px;background:#d1d9e0;border:1px solid #d1d9e0;border-radius:12px;overflow:hidden;margin-top:20px}.face{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr);gap:24px;align-items:center;padding:26px 24px}.face p{margin:0;font-size:14px;color:#1f2328;text-wrap:pretty}
@media(max-width:560px){.strip.one{grid-template-columns:1fr}.face{grid-template-columns:1fr;gap:14px}}"""
(HERE / "03-system-and-type.html").write_text(
    f'<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>PeerDrop logo, round 3</title><style>{css}</style>'
    f'<body><h1>How they work together</h1>{use}<h1>Typeface for the name</h1><div class="faces">{types}</div></body></html>', encoding="utf-8")
