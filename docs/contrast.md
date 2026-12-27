# Contrast

The app offers six contrast levels so the interface stays readable in bright
rooms, dim rooms and for low-vision eyes, without changing what the theme is.

| Level | What it does |
|---|---|
| Softer | Tones glare down: text, headings, button text, secondary labels and borders move toward the background, stopping at 4.5:1 for primary text and 3:1 for secondary text on the card. A colour the theme already keeps below its floor is left alone. |
| Soft | The same tone-down, stopping at higher floors: 7:1 for primary text and 4.5:1 for secondary text on the card. |
| Standard | The theme exactly as it is (the default). |
| Enhanced | Every text colour pushed to at least 7:1, borders to at least 3:1, state colours used as text at least 4.5:1 — visibly different from Standard on every theme. |
| Strong | The surfaces move halfway toward High's pure black/white while the theme keeps its tint; text at least 10:1, borders at least 4.5:1 and a step thicker, state colours used as text at least 7:1. |
| High | The old High Contrast look: pure black or white surfaces, full-strength text, bold 2px outlines. |

- The six levels are in **Settings → Appearance → Contrast** and replace the
  old High Contrast switch, which is the one setting that used to compete with
  the level. A saved High Contrast `on` upgrades to **High**, `off` to
  **Standard**, and the switch is dropped from the file (an upgrade step, so
  old files keep their choice).
- The levels are strictly ordered: on every theme, dark and light, no text or
  structure colour loses contrast from one level to the next, and a test holds
  that for all six.
- Every level is computed in Rust from the theme palette, so desktop and the
  phone page share one source of truth, and it works with every theme
  including custom ones. Standard never alters a colour; High is the existing
  black/white palette with the theme's accent.
- The phone page's "This device" theme can follow the PC ("Same as PC") or pick
  its own theme, dark and high-contrast; its contrast control is device-local.

## Custom Themes

The app carries three custom theme slots besides the nine built-ins. A slot is
**one colour set**, not a dark/light pair: whether the app draws it dark or
light follows the background colour's luminance, so the Dark Mode switch does
not apply to a custom theme (the Settings page says so in place of the switch,
and the phone page hides its Dark Mode row while one is active).

- **Creating and copying.** Each slot is created by copying any built-in theme
  variant (nine themes × dark/light). "Copy from:" in the editor does that; the
  slot remembers the variant it was copied from, and "Reset to the copied
  theme" puts its colours back — your name survives the reset.
- **The eight colours.** Background, Card, Text, Secondary, Accent, Good,
  Warning and Error, each with a colour picker. Everything else — panel, stripe,
  button, hover and border shades — is derived from them, so one set drives the
  whole app. Good, Warning and Error really drive the state colours: status
  banners, badges, the Shot Optimizer's band and the state words all take them.
- **Live.** Every open window repaints while you drag a picker; the change is
  saved once when you release, like the rest of the Settings page, and the
  Undo bar takes it back.
- **Readable editor.** The editor draws itself in a fixed, readable palette, so
  it stays usable even if you pick an all-black set. A weak line under the
  pickers names any pair that reads poorly (text on card, secondary on card,
  accent on background) with its contrast ratio — it warns, it never blocks.
- **Names.** A slot shows under its own name in the Color Theme menu, on the
  desktop and on the phone page; a name is at most 32 characters and a long one
  is truncated, never allowed to widen a row.
- **Levels.** All six contrast levels work on a custom theme. High keeps the
  custom accent on pure black or white, like the built-ins' High.
- **File and phone.** The slots are new `Settings.json` keys (`CustomThemes`);
  an old file loads unchanged, and a damaged colour falls back alone to the
  copied variant's own. Export, Import and Restore Defaults carry the slots.
  The phone page offers the three slots in its Color Theme row, by name; their
  colours are edited on the computer only.
