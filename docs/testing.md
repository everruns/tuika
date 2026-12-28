---
title: Testing applications
description: Drive terminal applications with virtual time and recorded input, then verify the visible cells and accessible focus on each frame.
sidebar:
  order: 13
---

# Testing an application without a terminal

Use `testing::render` to check one view and `testing::TestHarness` for a single
update or a host with its own render loop. Use `testing::TestSession` to ask
what a person would still see after a sequence of inputs to an `Application`.
It accepts typed worker messages as well as ordinary terminal events.

```rust
use std::time::Duration;
use tuika::prelude::*;
use tuika::testing::{TestClock, TestHarness, TestSession, TestStep};

struct Search {
    time: TestClock,
    query: String,
}

impl Application for Search {
    fn update(&mut self, signal: Signal) -> UpdateResult {
        match signal {
            Signal::Event(Event::Key(key)) => match key.code {
                KeyCode::Char(c) => self.query.push(c),
                _ => return UpdateResult::Clean,
            },
            Signal::Event(Event::Paste(s)) => self.query.push_str(&s),
            Signal::Tick if self.time.elapsed() >= Duration::from_millis(200) => {}
            _ => return UpdateResult::Clean,
        }
        UpdateResult::Dirty
    }

    fn view(&self, _: u64) -> ScopedElement<'_> {
        let label = if self.time.elapsed().as_millis() >= 200 { "Find" } else { "Edit" };
        element(Text::raw(format!("{label} {}", self.query)))
    }
}

let start = || TestSession::new(|time| {
    TestHarness::new(Search { time, query: String::new() }, 24, 2)
});
let mut app = start();
app.type_text("ra");
app.paste("in");
app.advance(Duration::from_millis(199));
app.assert_visible("Edit rain");
app.advance(Duration::from_millis(1));
app.resize(12, 1);
app.assert_visible("Find rain");
app.step(TestStep::Event(Event::FocusLost));

let mut replay = start();
replay.replay(app.recording());
assert_eq!(app.snapshot(), replay.snapshot());
```

## Choose the boundary

- `press(KeyCode::Enter)` sends one plain key. `type_text` emits character keys.
  Use `paste` to exercise a single bracketed paste. For pointer input use
  `app.step(TestStep::Event(Event::Mouse(Mouse::at(MouseKind::Moved, 1, 0))))`.
  Send modified keys through the same event path.
- `advance(delta)` adds the interval and delivers **one** tick. Drive several
  ticks explicitly when cadence matters. Inject the clock into deadline logic.
  System time, Tokio timers, I/O and spawned work continue independently.
  For `Application<M>`, inject completed work with `TestStep::Message(value)`.
  Messages must be cloneable for recording. The clock is local to one thread.
- Frame zero is immediately available. Dirty updates and resizes paint.
  Clean and consumed updates keep the previous frame. Exit freezes the
  recording and display. A fresh session needs the same state, viewport,
  theme and deterministic dependencies to reproduce the recording.
- `snapshot()` preserves blank cells. Use `buffer()` to check styles and
  `document().lines()` for accessible names, values and selection.
  `assert_focused("Search")` expects exactly one visible focused semantic
  node. A custom input can supply it with `Semantic::new(view).node(
  Node::new(Role::TextInput, "Search").focused(true))` from `tuika::access`.
  Focus reports alone cannot prove keyboard routing. Send a key and check
  which field changed.
- Use `assert_in_bounds(rect)` on a probe before clipping. Check layout by asserting expected content and geometry at each size,
  including narrow and zero sizes. A grid cannot distinguish a deliberately
  elided label from lost content by itself.
- Recordings retain every input, including pasted text. Use synthetic fixtures.
  Keep the sequence bounded. Replaying appends to the receiving session.
  A recording is an in-memory test value with no stable wire format.

Use a PTY for terminal decoding, real timeouts, escape sequences, screen
ownership and teardown. A headless session exercises the synchronous
application contract, including borrowed views. It does not drive a custom
async event loop or emulate a terminal.
