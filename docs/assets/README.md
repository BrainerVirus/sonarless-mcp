# Assets of the illustrated tour

`how-it-works.html` loads these from the same origin, so the GitHub Pages
site needs no third-party host. `.github/workflows/pages.yml` publishes this
directory next to the page.

| File | What | Source |
|---|---|---|
| `recursive-latin.woff2` | Recursive variable font, latin subset | Google Fonts' latin file of Recursive v1.085 (`fonts.gstatic.com/s/recursive/v44/…GEF4aw.woff2`), axes limited to `wght` 400..800 and `slnt` -6..0 (`CASL` and `MONO` stay 0..1) |
| `recursive-OFL.txt` | its license, SIL Open Font License 1.1 | [arrowtype/recursive](https://github.com/arrowtype/recursive) |
| `scroll-timeline.js` | CSS scroll-driven animations polyfill, loaded only by browsers without them | `flackr.github.io/scroll-timeline/dist/scroll-timeline.js` as of August 2024, without its source map comment |
| `scroll-timeline-LICENSE.txt` | its license, Apache 2.0 | [flackr/scroll-timeline](https://github.com/flackr/scroll-timeline) |
| `social-preview.png` | the card shown when the tour is shared; the repository uses the same one | rendered from `docs/img/social-preview.html` |

The font keeps only the weight and slant ranges the page uses. A new weight
below 400 or above 800, or a slant beyond -6, renders clamped: rebuild the
file from the Google Fonts original with a wider range (fontTools):

```python
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

font = TTFont("recursive-google-latin.woff2")
font = instancer.instantiateVariableFont(font, {"wght": (400, 800), "slnt": (-6, 0)})
font.flavor = "woff2"
font.save("recursive-latin.woff2")
```

and update the `@font-face` rule at the top of `how-it-works.html`.
