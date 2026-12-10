---
title: Accessibility
description: Screen-reader mode, semantic labels, reduced motion, and testing what a screen reader hears in tuika apps.
sidebar:
  order: 12
---

# Accessibility

A screen reader reads a terminal as a stream of text. A full-screen TUI defeats
that: every repaint moves the cursor around, borders and spinners are read out
glyph by glyph, and nothing says what has focus or what just changed. tuika
gives every app a second way to reach the terminal, built for a screen reader,
without the app writing a second UI.

## Screen-reader mode

Set `TUIKA_SCREEN_READER=1` and run any app built on tuika's `Runner` or
`AsyncRunner`:

```sh
TUIKA_SCREEN_READER=1 cargo run --example select
```

In this mode the app:

- stays on the main screen, so the screen reader's review buffer is the real
  scrollback, with the cursor visible and no mouse capture;
- paints each frame off screen at the real terminal size, so layout is
  unchanged;
- writes only what changed, as plain lines with no colour or cursor movement.
  New alerts come first, then the item that just took focus, then everything
  else that is new or changed;
- rewrites a focused text input in place on one line as you type, and keeps
  its final text when focus moves on;
- reads blocks published to the scrollback whole, once.

The first frame is read whole. After that, moving down a list prints just the
item that is now selected and the one that was:

```
list
Build release, 1 of 7, selected
Run test suite, 2 of 7
…
Run test suite, 2 of 7, selected
Build release, 1 of 7
```

The environment variable accepts `1`, `true`, `yes`, or `on`. An app can make
the choice itself instead:

```rust
use tuika::access::ScreenReader;
use tuika::{Runner, RunnerConfig};

let runner = Runner::new(RunnerConfig::default())
    .with_screen_reader(ScreenReader::On); // or Off, or Auto (the default)
```

`Auto` follows the environment variable, so a user can turn the mode on for
any tuika app without the app's help. Leave it there unless the app has its own
setting to map onto `On` or `Off`.

## What gets read

Built-in components describe themselves while they paint: a role, a label, a
value, and state. You get these lines without writing any code:

| Component | Read as |
| --- | --- |
| `SelectList` | `Sonnet, 2 of 5, selected` |
| `Tabs`, `TabSelect` | `Diff, tab, 2 of 4, selected` |
| `TextInput` | `Ask anything, text input, blank` (placeholder as the label) |
| `ProgressBar` | `Build, progress bar, 40%`, or `busy` when indeterminate |
| `ToastList` | errors and warnings as `Disk full, alert`, read first |
| `TreeList` | `src, level 2, 2 of 4, collapsed` |
| `Table`, `KeyedTable` | each row as its cells: `a.rs, 3 KB, row, 1 of 2` |
| titled `Boxed`, `Form` fields | the title or field label once, then the content |
| `Dialog` | `Apply changes?, dialog`; with a dimmed backdrop, only the dialog is read |
| `Spinner` | nothing: the text beside it says what is busy |

Anything else is read from the cells it painted, with box-drawing, block, and
Braille glyphs dropped. An app with no labels still gets readable output;
labels make it better.

## Labelling your own views

Wrap a view in `access::Semantic` to say what it is. It measures and paints
exactly as the wrapped view does.

```rust
use tuika::access::{Role, Semantic};
use tuika::components::Text;

// Painted as "[ ⏎ ]", read as "Send, button".
let send = Semantic::new(Text::raw("[ ⏎ ]")).role(Role::Button).label("Send");

// A group: its label is read once, then everything painted inside it.
let sidebar = Semantic::new(sidebar_view).role(Role::Group).label("Files");

// Decoration: painted, never read.
let flourish = Semantic::hidden(banner_art);
```

A custom `View` can record its own node while it paints. The closure runs only
when a screen reader is listening, so an ordinary paint pays nothing:

```rust
use tuika::access::{Node, Role};

fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
    // ...paint...
    ctx.record_access(|| {
        Node::new(Role::Checkbox, "Remember me")
            .checked(self.checked)
            .focused(ctx.focused)
            .area(area.intersection(surface.area()))
    });
}
```

Leaf roles (button, checkbox, list item, text input, and so on) replace the
text of the cells they cover. Container roles (list, tab list, table, tree,
dialog, group) are read as a header followed by what they contain.

## Reduced motion

Set `TUIKA_REDUCED_MOTION=1` to ask for less motion. Spinners, activity glyphs,
and indeterminate progress bars then hold one still frame instead of changing
on every tick. Screen-reader mode turns this on too. Custom views can follow the
same preference through `RenderCtx::reduced_motion()`.

## Testing what a screen reader hears

`testing::screen_reader` renders a view and returns the text a screen reader
would hear, so you can assert it the way you assert cells:

```rust
use tuika::access::{Role, Semantic};
use tuika::components::Text;
use tuika::{testing, Theme};

let send = Semantic::new(Text::raw("[ ⏎ ]")).role(Role::Button).label("Send");
assert_eq!(testing::screen_reader(&send, 10, 1, &Theme::default()), "Send, button");
```

The gallery prints the same for any scene:

```sh
cargo run --example demo -- tabs --screen-reader
```

## Your own loop

Hosts that drive their own loop use the same parts the runners do. Install an
`access::AccessFrame` with `RenderCtx::with_access`, paint, read the frame back
with `AccessFrame::document`, and hand the document to an `access::Narrator`,
which writes only what changed. Call `Narrator::announce` for one-off output
and `Narrator::finish` before exit.

## Platform accessibility bridges

Screen-reader mode speaks through the terminal. A bridge takes the other route:
it publishes each frame to the operating system's accessibility tree, so a
screen reader such as Orca reads the app as structured objects (a list, its
items, which one has focus) the way it reads a native application.

tuika defines the boundary as the `access::AccessBridge` trait, and
[`tuika-accesskit`](https://crates.io/crates/tuika-accesskit) implements it over
AccessKit's AT-SPI adapter (Linux and the BSDs). The platform code lives in that
companion crate, so tuika itself takes on no platform dependencies.
Attach a bridge with `Runner::with_access_bridge` or
`AsyncRunner::with_access_bridge`. The runner then:

- paints every frame with an access collector installed and hands the bridge
  the frame's `Document`. Each line carries its nesting `depth`, so the bridge
  can rebuild the tree;
- turns on terminal focus reporting, and tells the bridge when the terminal
  window gains or loses focus. A terminal app has no window of its own, so
  without this a screen reader would follow it while the user works elsewhere;
- delivers the inputs the bridge asks for (a screen reader pressing a button)
  through the same `update` as a key press.

Give a node a stable identity with `Node::id` or `Semantic::id` when its label
changes from frame to frame, such as a counter or an edited field. Otherwise a
bridge derives identity from where the node sits in the tree.

Focus reports are also available on their own:
`Runner::with_focus_reporting(true)` delivers `Event::FocusGained` and
`Event::FocusLost` to the application.

## Limits

- Platform bridges reach only the local desktop's accessibility bus. Over SSH
  or in a container, screen-reader mode is the way in.
- `Markdown` announces its headings with their level ("Install, heading level
  1"). Lines a host paints itself from a streaming `MarkdownState` are read as
  their text, without heading identity.

## See also

- [Terminal features](features.md): screen modes and the other terminal
  integrations.
- [Components](components.md): every built-in component.
