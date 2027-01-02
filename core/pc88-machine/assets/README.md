# Redistributable character fallbacks

- `ank.bin` is the 8×8 ANK font drawn for Bubilator88, generated from
  `scripts/font/ank.txt` at Bubilator88 revision
  `1bfceda858d5bbfef22283fef3beac172889b1f6`. It is covered by this
  repository's [LICENSE](../../../LICENSE). 26 half-width katakana (A7h, ADh,
  AEh, B1h-B5h, B8h, C6h-C9h, CDh-D9h) are redrawn here: at that revision most
  of them hold the shape of a neighboring letter.
- `kanji1.bin` and `kanji2.bin` are the substitute kanji ROMs from the same
  Bubilator88 revision (`Shared/SubstituteKanji/`). The kanji and 8×16
  glyphs come from the Shinonome fonts; see
  [Shinonome-LICENSE.txt](Shinonome-LICENSE.txt). `kanji1.bin` holds
  `ank.bin` at 0x1000-0x17FF.
