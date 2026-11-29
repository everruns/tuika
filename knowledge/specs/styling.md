---
type: Product Specification
title: Theming and styling
description: Defines the two-layer look model — themes as color tokens, stylesheets as semantic rules — and why component code never hard-codes a color.
---

# Theming and styling

## Why

A terminal application's look has to be changeable in two different ways, and
conflating them makes both hard. Users want to swap a *palette* — gruvbox,
solarized, a light variant — without any component knowing which palette is
active. Application authors want to change what a *kind of thing* looks like —
"links are green and bold here" — without editing every component that can draw
a link.

One flat set of colors solves the first and not the second. A per-component
style parameter solves the second and not the first, and pushes the same
decision to dozens of call sites.

## What

Two layers, resolved at render time:

- A **`Theme`** is the token layer: a plain `Copy` struct of named colors
  (`background`, `accent`, `border`, the markdown/code palette). It is passed
  through the render context, and **no component hard-codes a color**, so
  swapping the theme handed to `paint` restyles the whole tree at once. Bundled
  palettes are `const Theme` values reachable as structs, by named constructor,
  or by string (`theme_by_name`, for a `--theme` flag or config value);
  `themes::PRESETS` enumerates them for a picker.
- A **`StyleSheet`** is the rule layer: a mapping from a semantic *role*
  (heading, link, inline code, toast severity, diff row, key hint) onto a
  `StyleBundle` of color plus text attributes. Overriding one role restyles
  every element with that role.
- A **`StyleResolver`** is the open extension layer. Tuika publishes typed
  `StyleRole` constants for built-ins; a host or companion crate defines stable,
  namespaced constants for its own views. Resolver results partially overlay the
  sheet, so an extension can change one attribute without copying defaults.

`StyleSheet::from_theme` derives all built-in roles from the palette. This is the
unification invariant: adding a component must not require a host to discover a
literal color hidden in its renderer.

Generic status roles (`success`, `warning`, `danger`, `info`) are additive
`Theme` helpers derived from the existing code palette. They deliberately do
not add required fields to `Theme`: downstream themes commonly use public
struct literals, so adding fields would turn a semantic addition into a
source-breaking migration.

A third source sits beside the bundled palettes and the host's own literal: the
**terminal itself**. A `Theme` can be inherited from the colors the user already
configured, either implicitly (`themes::TERMINAL`, whose slots are ANSI indices
and `Reset`) or by querying the terminal and deriving one (`Theme::from_terminal`,
over `term::palette`). Both produce an ordinary `Theme`, so nothing downstream
knows the difference.

The theme can also change **while the app runs**. `follow_color_scheme(light,
dark)` on the runners swaps between two host-chosen themes as the terminal
reports the OS appearance (mode 2031). The choice is a `Live<Option<ColorScheme>>`
that triggers a redraw, so the host can read it or set it by hand with the same
effect; until a report arrives the theme handed to `run` stays. The runner owns
the swap so that every frame, including split-footer scrollback, paints with one
theme; a host that wants more than two looks maps the scheme itself.

## Design

### Bundles are partial overlays

A `StyleBundle` contributes only the attributes it sets. A bundle with no color
(the default emphasis rule, which adds italic) leaves the surrounding text's
color alone. This is what makes struct-update syntax the natural authoring form:
name the roles you care about, and everything unnamed keeps tracking the theme.

### One policy per tree

A host installs a single sheet for the whole render rather than passing styles
down through view constructors. The optional resolver is installed on the same
`RenderCtx`, and its identity plus explicit revision participates in measurement
caches. Styling is a cross-cutting policy; threading it
through the tree would put a style parameter on every component and make "change
all links" an N-call-site edit — precisely the problem the layer exists to
remove.

Per-instance styles remain appropriate when appearance carries local state
rather than global policy. A table or list selection can encode which pane is
focused, hovered, or inactive, so its explicit `selection_style` overlays the
theme default for that instance. The theme still supplies the default; the
instance override is the same narrow escape hatch as a semantic box border.

### Inheritance reports, then derives

A terminal can report its foreground, its background, and sixteen ANSI entries.
It has no notion of a raised panel, a rule, a selection band, or a *brand* color,
so an inherited theme is necessarily part report and part invention, and the line
between them is a policy worth stating:

- **Reported colors are used verbatim.** The user's foreground is `text` and
  their background is `background`, unmodified. Adjusting them would defeat the
  purpose — the app would no longer match the terminal it is sitting in.
- **Derived colors are blends, and are contrast-guarded.** The in-between tones
  come from blending the reported foreground and background, which makes light
  and dark palettes one code path instead of two. A user's palette may put two
  colors on top of each other; a UI assembled from it may not, so every derived
  color is held to a minimum contrast ratio against the background.
- **Invented colors follow convention, not taste.** No terminal reports an
  accent, so tuika takes the conventional interactive hue (blue, then cyan)
  rather than picking a signature color on the user's behalf.

Blending is a plain sRGB lerp. A perceptual space would be more correct in
general, but every blend here is between two colors the user already chose to sit
together, and the alternative is a color-science dependency in a toolkit that
deliberately has none.

The two mechanisms are not redundant: the ANSI-slot theme is the one that cannot
fail, so it is also the fallback when a terminal answers nothing. What it cannot
do is express a tone *between* two slots, which is exactly what the derived
theme exists to supply.

### Themes are written once, at full depth

A theme states the colors it wants; it does not carry a 256- or 16-color variant.
What the terminal can show is decided at the last moment, in the backend, which
maps each emitted color to the nearest one at the detected `ColorDepth`. Keeping
the reduction out of the cell grid is the point: the buffer, snapshots, and every
test that reads cells see the theme's own colors at every depth, and a component
never branches on the terminal.

The mapping targets the 256-color cube and gray ramp, never slots 0–15, because
those are the user's theme rather than fixed values; only a terminal limited to
sixteen colors gets named ANSI colors, written as classic `30`–`37`/`90`–`97`
SGR codes since such a terminal may not parse the `38;5;n` form. The 256-color
match is nearest by the cheap "redmean" distance rather than a perceptual space,
for the same no-color-science-dependency reason as blending. The 16-color match
is deliberately *not* nearest-distance: against sixteen saturated candidates,
distance sends every muted theme color to gray and a warm theme comes out
monochrome, so hue and lightness are judged separately — low-chroma colors pick
a gray by lightness, the rest keep their hue.

Detection reduces only on positive evidence. Downsampling a theme on a terminal
that could have shown it is a worse miss than the reverse, and true color is
near-universal, so only terminals known to be limited (16-color `TERM` names,
Apple Terminal) are reduced. The absence of `COLORTERM` is deliberately *not*
evidence: SSH does not forward it, and treating it as a limit would flatten
every remote session on a modern terminal.

### Open roles remain flat

Open roles are stable identifiers, not CSS selectors or terminal content. They
do not cascade, allocate, or perform string matching beyond equality. The sheet
owns tuika's typed built-in data; the resolver owns external vocabulary. This
avoids adding a required `Theme` or `StyleSheet` field for every companion view
while keeping the common built-ins discoverable.

### The gallery is the proof

The theme and stylesheet galleries (`docs/themes.md`, `docs/styling.md`) are
recordings of *one shared scene* rendered under each palette and each sheet, so
the comparison is honest rather than a hand-staged screenshot per variant. The
theme list comes from `themes::PRESETS` and the variant list from the styling
example, so a new palette or role cannot be documented into existence without
existing in code. Regenerating them is `scripts/gen-theme-demos.sh` and
`scripts/gen-styling-demos.sh`.

## Constraints

- Palette regressions are caught by pinning themed cells to their `Theme` slot in
  the unit tests: a component that reaches for a literal color, or the wrong
  slot, fails a test rather than merely looking wrong.
- Themes are values, not configuration. Parsing a user's theme file is the
  host's job; tuika only accepts the resulting struct or a bundled name.
- Inheriting the terminal's palette is **opt-in and host-initiated**. tuika never
  probes a terminal, or changes a default, unless the host asks; the default
  theme is unaffected by what terminal an application is launched in.
- Reading a terminal's configuration *file* is out of scope in every case. The
  escape query is the supported interface; parsing Ghostty's or kitty's config
  would couple tuika to another project's format and its theme-resolution rules.

## Non-goals

- No cascade or selectors in the rule layer — roles are flat and resolved
  directly. (Distinct from *terminal inheritance* above, which produces a plain
  `Theme` and involves no cascade.)
- No runtime stylesheet *format*; a sheet is Rust data.
- No generic per-component style map layered on top of the sheet. Purpose-built
  instance overrides remain valid when local state or one exceptional view owns
  the decision; they take precedence over global policy.

## Public surface

- [`docs/styling.md`](../../docs/styling.md)
- [`docs/themes.md`](../../docs/themes.md)
