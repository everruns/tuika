---
type: Architecture Specification
title: Accessibility
description: Defines how a tuika frame is read by a screen reader — semantic nodes recorded during paint, a cell fallback for unlabelled views, and a linear plain-text document in reading order.
---

# Accessibility

## Why

A screen reader reads a terminal as a stream of text. A cell-grid UI defeats it:
every repaint is cursor-addressed, borders and spinners are read as glyphs, and
nothing says what has focus or what changed. Ink is the only TUI framework with
an answer; no Rust library had one. tuika owns the paint, so it is the layer that
can say what a frame *means* without each host writing a second UI.

## What

- **Semantics travel with the paint.** `RenderCtx` optionally carries an
  `access::AccessFrame`. While painting, a view records an `access::Node`: the
  cells it covers, a `Role`, a label, a value, and state (focused, selected,
  checked, expanded, disabled, busy, position in its set). Recording takes a
  closure, so a paint without a collector builds nothing.
- **Leaf versus container.** A leaf node replaces the text of the cells it
  covers. A container node (list, tab list, table, tree, dialog, group) is a
  header: everything painted inside its rect is read after it, together.
- **A fallback for unlabelled views.** Cells no leaf node covers are read as
  text, one run per row, with box-drawing, block, Braille, and sextant glyphs
  dropped and blank runs collapsed. Every existing app produces readable output;
  labels improve it. A run stops at a container edge, so side-by-side panels are
  not read as one line.
- **Overlays occlude.** An overlay drops the nodes it fully covers. A scene
  overlay with a dimmed backdrop is modal: everything outside it is inert.
- **Apps label their own views** with `access::Semantic`, a layout-transparent
  wrapper in the shape of `probe::Probe`; `Semantic::hidden` marks decoration.
- **Screen-reader mode.** `Runner` and `AsyncRunner` speak instead of
  painting when `with_screen_reader` is active — by default
  `ScreenReader::Auto`, which follows `TUIKA_SCREEN_READER`, so a user turns it
  on for any app without the app's help. The loop is the same one (ticks,
  events, redraw scheduling, `update`); only its terminal differs: an
  off-screen sink at the real size, a session with raw input, no alternate
  screen, no mouse capture, and a visible cursor. Published scrollback blocks
  are spoken whole, in the order a split footer would commit them.
- **Narration speaks only changes.** `access::Narrator` keeps the previous
  document and writes new alerts first, then the newly focused node when focus
  moved, then every other new or changed line. A focused text input is
  rewritten in place (carriage return, clear line) while typing and committed
  with a newline when focus leaves. Lines end in `\r\n` for raw mode.
- **Reduced motion.** `RenderCtx::reduced_motion` asks animated views to hold
  a resting frame; runners set it from `TUIKA_REDUCED_MOTION` or an active
  screen reader. It is a paint-time flag rather than a frame-counter rewrite,
  because hosts own their frame counters and easing.
- **Platform bridges.** `Runner::with_access_bridge` hands each frame's
  document to an `access::AccessBridge`, reports terminal focus to it, and
  delivers the inputs it injects. The bridge publishes to the OS
  accessibility API from a companion crate.
- **Testing.** `testing::screen_reader` returns a frame's spoken text, so hosts
  assert it the way they assert cells; `demo -- <scene> --screen-reader` prints
  it for a gallery scene.

## Constraints

- Output is data written to a terminal: labels and cell text are stripped of
  control characters before they reach a `Document`.
- No new required `View` method. Semantics are opt-in recording, so third-party
  views keep compiling and are read through the cell fallback.
- OS accessibility APIs (AT-SPI, UIA, NSAccessibility) stay out of core. A
  terminal process *can* reach the desktop's AT-SPI bus on Linux, and Orca
  will speak a tree it publishes (verified 2026-12 in xterm and a VTE
  terminal), but the adapters are heavy (D-Bus, async runtimes), so core
  defines `access::AccessBridge` and `tuika-accesskit` implements it over
  AccessKit's AT-SPI adapter. The macOS and Windows adapters attach to a
  native window a terminal process does not have, so the bridge is inert there.
- A bridge must follow the terminal's real focus. A windowless process that
  claims focus for its whole run pulls the screen reader back into the app
  while the user works in another window. The runner therefore turns on focus
  reporting (`CSI ? 1004`) whenever a bridge is attached and reports each
  change to the bridge before the application sees `Event::FocusGained` or
  `Event::FocusLost`.
- A bridge needs the frame's structure and stable identity, not just its
  text: `Line::depth` carries the container nesting the document already
  computes, and `Node::id` lets a host pin identity where the label changes.
  Unset, identity is derived from tree position, role, and set position.
- Orca acts on a selection change from a window that is not active, so
  `tuika-accesskit` holds frames back while the terminal is unfocused and
  publishes the latest when focus returns.
- `tuika-accesskit` maps platform actions to keys rather than adding an action
  event: Focus on a member of the focused set becomes the arrow keys that move
  the selection there, Click adds Enter. Components stay unaware of bridges;
  hosts override the mapping per action.
- Bridge input (a screen reader pressing a button) is injected between frames
  as ordinary `Event`s, so applications need no new handling path. A bridge
  wakes the loop through the `RedrawHandle` it is given at attach.
- `Event` became `#[non_exhaustive]` with the focus variants, so later
  terminal reports do not break host `match`es again.
- The `access` module stays behind its own path, like `probe`: hosts name it
  when they opt in, not on every frame.
- The switch is a runner builder method, not a `RunnerConfig` field: hosts
  build that struct literally, so a new field would break them for a setting
  most never touch.
- The renderer flattens markdown blocks into styled lines before paint, which
  drops heading identity. The `Markdown` view keeps it by collecting heading
  runs during flattening — only while an access frame is installed, so an
  ordinary paint pays nothing — and records a heading node over each one.
  `MarkdownState` hands hosts plain lines, so streamed headings still read as
  text.
- An action row is read as buttons, not tabs: `TabSelect::buttons` changes only
  the recorded roles, and `ConfirmDialog` uses it for confirm and cancel.
- The only escape the mode writes itself is clear-line, for the input line;
  no cursor addressing and no colour reach the terminal.

## Related

- [architecture.md](./architecture.md)
- [api-surface.md](./api-surface.md)
- [screen-modes.md](./screen-modes.md)
