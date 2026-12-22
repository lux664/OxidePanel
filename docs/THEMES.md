# Theme files

OxidePanel ships three themes: **Glass** (default; Mica, soft layers, rounded
cards, coloured icon badges, light and dark), **Graphite** (dark, neutral,
dense, opaque) and **Console** (flat, monospace, one colour, dark). You can
add your own: put a `.toml` file in `%APPDATA%\OxidePanel\themes\`, then
press **Reload** on the Appearance page (Appearance → Theme files → Open
folder).

To try a theme for one run without saving it, start OxidePanel with
`--theme <name>` (and `--mode light|dark`). With `--data-dir <folder>`, the
themes are read from `<folder>\themes\` instead.

A theme only needs the values it changes. Anything left out comes from Glass
in the same mode, so a two-line file is a valid theme. A file that fails to
parse is listed with its error on the Appearance page; it never stops the
app. A user theme with a built-in's name is ignored.

Glass is the fallback for *everything*, including its depth and decoration.
A theme that should look flat has to say so: see `[effects]` below, and
`console.toml` for a complete flat theme.

## Example

```toml
name = "Midnight"                 # required, shown in the theme picker
description = "Deep blue, compact"
density = "compact"               # compact | standard | comfortable (default for this theme)
backdrop = "none"                 # none | mica | mica-alt | acrylic

[font]
family = "Segoe UI"
mono = "Cascadia Mono"
size = 13                         # body text, in pixels

[radius]                          # pixels
small = 3
medium = 4
large = 6

[effects]
elevation = 0.5                   # 0 to 2; 0 = no shadows
selection_bar = false             # a thin accent bar on the selected item

[dark]                            # and/or [light]; a theme with one variant uses it in both modes
window = "#0b1020"
sheet = "#10162a"
surface = "#141a2e"
text = "#e8ecf8"
text_muted = "#9aa3bf"
accent_subtle = "accent/20"
```

The user's own choices on the Appearance page (mode, accent, density, font,
text size, translucency) are applied on top of the theme.

## How the window is layered

From back to front:

1. The **backdrop**: Mica or Acrylic, tinted by `window_backdrop`; or the
   opaque `window` colour when the backdrop is off. The native title bar is
   painted in `window` too, so it blends into the app.
2. The **sidebar** (`sidebar`, usually transparent) on the left, and the
   **sheet** (`sheet`, edged with `sheet_border`) holding the page on the
   right. With a non-zero `radius.large` the sheet has a rounded top-left
   corner and a top edge; with zero it only has a dividing line on its left.
3. **Cards** (`surface`, `border`, card shadow) on the sheet, and controls
   on the cards.
4. **Popups**: menus, dialogs and toasts (`surface_raised`, raised shadow).

## Settings

| Key | Meaning |
|---|---|
| `density` | `compact`, `standard` or `comfortable`: the spacing scale |
| `backdrop` | `none`, `mica`, `mica-alt` or `acrylic` |
| `[font] family`, `mono`, `size` | Text font, monospace font, body size in pixels (8–32). Title sizes follow from the body size |
| `[radius] small`, `medium`, `large` | Corner radii in pixels: badges and key caps; buttons, inputs and rows; cards, the sheet and dialogs. Glass uses 6 / 10 / 14. Chips and the search box are pills, capped at `large`. With `small = 0` a switch has a square track and knob and scrollbar thumbs are square; otherwise they are round |
| `[effects] elevation` | Shadow strength, 0 to 2 (Glass: 1). Scales the opacity of every shadow drawn in the `shadow` colour. 0 removes shadows entirely |
| `[effects] selection_bar` | `true`: the selected sidebar item and list row get a thin accent bar at their left edge, as well as the tinted fill |

## Colour values

| Form | Meaning |
|---|---|
| `#rrggbb`, `#rrggbbaa` | A fixed colour |
| `transparent` | Fully transparent |
| `accent` | The accent colour (Windows' or the user's), in the shade for the mode |
| `accent+20`, `accent-15` | The accent lightened / darkened by that many percent (0–100) |
| `on-accent` | Black or white, whichever reads best on the accent |
| any of the above + `/NN` | At NN percent opacity, e.g. `#000000/8`, `accent/90` |

## Tokens

| Token | Used for |
|---|---|
| `window` | Window fill when the backdrop is off, and the native title bar |
| `window_backdrop` | Window fill over Mica/Acrylic (`transparent` or a tint) |
| `sidebar` | Sidebar fill (usually `transparent`: the sidebar sits on the backdrop) |
| `sheet`, `sheet_border` | The content panel right of the sidebar, and its one-pixel edge |
| `surface`, `surface_hover`, `surface_active`, `surface_raised` | Cards and tiles, a hovered tile, pressed, popups |
| `subtle_hover`, `subtle_active` | Hover/press fill for flat items (sidebar items, rows) and the fill of quiet label chips |
| `border`, `border_strong`, `divider` | Card borders, emphasised borders (a hovered tile or button), separators |
| `outline` | The boundary of text fields, checkboxes and switch tracks, and the unfilled part of a slider. Must be visible on its own: 3:1 against what is around it |
| `text`, `text_muted`, `text_disabled`, `text_on_accent` | Text |
| `accent`, `accent_hover`, `accent_active`, `accent_subtle` | Accent fills, always one flat colour: a primary button, a switch that is on, the selected badge; `accent_subtle` for the selected item or row. A focused text field takes an `accent` border |
| `control`, `control_hover`, `control_active`, `control_border` | Buttons, clickable chips, key caps, select |
| `segment` | The selected option of a segmented control: a chip raised off the track (the track is `subtle_hover`), marked with a short `accent` bar |
| `input` | Text field fill |
| `focus_ring` | Keyboard focus ring |
| `selection` | Selected text |
| `match_highlight` | Search match highlight |
| `scrim` | Dimming behind dialogs |
| `shadow` | The colour of every shadow; its opacity is the strength at `elevation = 1`. A shadow is painted under the whole element, not only around it. A card or tile whose fill (`surface`, `surface_hover`) is less than half opaque therefore gets no shadow (it would show through as a darker rectangle inside the card); under a nearly opaque card it darkens the card slightly, so keep it light |
| `danger`, `success`, `warning` | Status colours, for text and icons. A banner takes its border and badge from its status colour; in light mode its fill is a faint tint of the same hue, in dark mode it is neutral (`subtle_hover`). An info banner is neutral in both modes (`subtle_hover`, `border_strong`), with the accent in its badge only. `danger` is also the label of a destructive row action ("Delete") and, at 80%, its outline: such a button has no fill, so the label must reach 4.5:1 on a card and on a hovered row (`subtle_hover` over the card) |
| `danger_fill`, `danger_hover` | The fill of a destructive button, at rest and hovered or pressed. Its label is white or near-black, whichever contrasts more with `danger_fill` |
| `tint_1` … `tint_6` | Icon badge colours, one per category in sidebar order (Network, Apps & startup, Power & system, Personal & devices, More settings, OxidePanel). The glyph is drawn in the tint on a low-alpha fill of the same tint |

A token you leave out comes from Glass in the same mode, with one
exception that keeps an older theme file looking as it did:

- Without `danger_fill`, a theme that sets `danger` or `danger_hover` gets
  `danger_fill` = `danger`; without `danger_hover` it is that fill at 90%.

There are no gradients and no glow: the accent gradient, the wash behind
the sidebar and the halo around a focused text field were removed. A theme
file written for them still loads: `accent_top`, `wash`, `focus_glow` and
`[effects] gradients` are accepted and ignored. Delete them when you next
edit the file.

Any other unknown colour token or `[effects]` key is an error (they are
usually typos). The built-in themes in `crates/op-ui/themes/` are complete
references; Glass defines every token and setting in both modes.

## Contrast

Built-in themes are tested for contrast on what is actually on screen: every
translucent token is composited, in paint order, over the opaque `window`
colour before it is measured. With the default
accent, in both modes:

- text and muted text reach 4.5:1 on the sidebar, the sheet, cards, hovered
  tiles and popups, on hovered, pressed and selected rows, in text fields,
  on buttons, key caps and segmented controls, and on banners; status
  colours reach it on the sheet, cards and popups; text on accent fills
  reaches it on every accent shade, and a destructive button's label on
  both of its fills;
- `outline`, `focus_ring`, the accent as a shape (also as the mark on the
  selected segment), each tint glyph on its own badge fill and each
  banner's glyph reach 3:1.

Keep yours readable too. The pairs most easily broken are a tint on its own
fill in light mode (the tint has to be fairly dark) and muted text on a
selected row (keep `accent_subtle` light).
