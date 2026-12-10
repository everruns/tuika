# tuika-accesskit

Platform accessibility for [`tuika`](https://crates.io/crates/tuika) apps,
through [AccessKit](https://accesskit.dev). Every frame is published to the
desktop's accessibility tree, so a screen reader such as Orca reads a tuika app
the way it reads a native one: a list box and its options, which one is
selected, where focus is. The screen reader can also act on it.

```rust,no_run
use std::sync::Arc;
use tuika::prelude::*;
use tuika_accesskit::AccessKitBridge;

let runner = Runner::new(RunnerConfig::default())
    .with_access_bridge(Arc::new(AccessKitBridge::new("My app")));
# let _ = runner;
```

Nothing else changes in the app. tuika's components already record what they
mean while they paint, and anything unlabelled is published as its text. Label
your own views with `tuika::access::Semantic`.

## How it fits with screen-reader mode

tuika's built-in screen-reader mode (`TUIKA_SCREEN_READER=1`) speaks through the
terminal as plain lines. It works anywhere, SSH included. This crate takes the
other road, and both can run at once:

| | Screen-reader mode | `tuika-accesskit` |
| --- | --- | --- |
| Reaches the reader through | the terminal's text | the desktop accessibility bus (AT-SPI) |
| Structure and focus | spoken as lines | real objects: roles, states, focus |
| Screen-reader actions | keys only | Focus and Click on items, buttons, fields |
| Works over SSH or in a container | yes | no |
| Platforms | any terminal | Linux and the BSDs |

## Focus

A terminal app has no window of its own. The runner turns on terminal focus
reporting for an attached bridge, and the bridge tells the screen reader when
the terminal gains or loses focus. While the terminal is unfocused, new frames
are held back and the latest is published when focus returns, so a background
repaint never pulls the screen reader back into the app.

## Actions

A screen reader's actions come back to the app as ordinary key presses,
through the same `update`:

- **Focus** on another item of the focused list or tab row sends the arrow
  keys that move the selection there.
- **Click** does the same and then presses Enter. On the focused button, link,
  or field it just presses Enter.

`AccessKitBridge::with_actions` overrides that mapping per action.

## Platforms

Only the AT-SPI adapter works without a window, so the bridge is active on
Linux and the BSDs. On macOS and Windows it does nothing, so hosts can attach
it unconditionally.

## Example

```sh
cargo run -p tuika-accesskit --example orca_list
```

Run it on a Linux desktop with Orca on. Orca reads "Fruit picker, List with 4
items, Bananas" as the selection moves, and "Picked Bananas" from the status
line when you press Enter.
