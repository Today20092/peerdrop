# PeerDrop brand

<p align="center"><img src="png/social.png" width="640" height="320" alt="The peerdrop name in white on blue, with a drop in place of the o, above the words An open file transfer protocol."></p>

The brand is one name, one symbol and one blue. Use the **name** wherever it fits. Use the **symbol** only where the name is too small to read, such as an avatar or a browser tab. Show one at a time, because the symbol and the drop compete when they sit side by side.

- **The name** is the command people type, `peerdrop`, in a typeface made for terminals. The o is a drop.
- **The symbol** is a p and a d. Both are the same shape, and one is turned upside down, because the two peers in a transfer are equal.

In text, write PeerDrop for the project and `peerdrop` for the command or the package. At first mention, say what it is: "PeerDrop, an open file transfer protocol".

## Choose a file

| Use | File |
| --- | --- |
| README, website or document on a light background | [wordmark-color.svg](svg/wordmark-color.svg) or [PNG](png/wordmark.png) |
| The same on a dark background | [wordmark-reverse.svg](svg/wordmark-reverse.svg) |
| One colour only | [wordmark-black.svg](svg/wordmark-black.svg), [wordmark-white.svg](svg/wordmark-white.svg) |
| Symbol, 32 px and larger | [color](svg/symbol-color.svg), [reverse](svg/symbol-reverse.svg), [black](svg/symbol-black.svg), [white](svg/symbol-white.svg) or [PNG](png/symbol.png) |
| Symbol, 24 px and smaller | [color](svg/symbol-small-color.svg), [reverse](svg/symbol-small-reverse.svg), [black](svg/symbol-small-black.svg), [white](svg/symbol-small-white.svg) |
| Avatar | [avatar.png](png/avatar.png), 1024 × 1024, safe to crop to a circle |
| Browser tab | [favicon.svg](svg/favicon.svg) and [favicon.ico](png/favicon.ico) |
| GitHub social preview | [social.png](png/social.png), 1280 × 640 |

The small symbol has thicker lines and a wider gap, so the two shapes stay separate.

## Colour

| Role | Light background | Dark background |
| --- | --- | --- |
| Blue: the drop and the p | `#2453E6` | `#5E86FF` |
| Sky: the d | `#7FA8FF` | `#B3CBFF` |
| Lettering | `#111827` | `#F3F6FF` |

Sky is for shapes. It is too light for text on white.

## Type

The name is drawn from Geist Mono SemiBold with letters set slightly tighter. The line on the social preview is Geist SemiBold. Both typefaces use the SIL Open Font License. All lettering here is saved as shapes, so nobody needs to install a font.

## Placement

- Leave clear space of at least the width of the drop on every side.
- Keep the name at least 80 px wide and the symbol at least 16 px high.
- Keep the shapes, colours and letter spacing as they are in the files.

## Change it

Edit the colours or symbol in [build.py](build.py), then run this from the repository root. It rewrites every file in `svg/` and `png/`.

```sh
uv run brand/build.py
```

The lettering is stored in [paths.json](paths.json). The options we looked at first are in [explorations](explorations/).
