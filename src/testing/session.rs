use std::{cell::Cell, convert::Infallible, rc::Rc, time::Duration};

use super::{TestHarness, grid, render_with_context};
use crate::access::{AccessFrame, Document};
use crate::{Application, Event, Key, KeyCode, RenderCtx, Signal, UpdateResult, buffer::Buffer};

/// Read-only virtual time shared with an application by [`TestSession::new`].
/// Clones see the same elapsed time. No process clock or executor is changed.
#[derive(Clone, Default)]
pub struct TestClock(Rc<Cell<Duration>>);

impl TestClock {
    /// Elapsed time since this session started.
    pub fn elapsed(&self) -> Duration {
        self.0.get()
    }
}

/// One replayable input. A tick carries the elapsed time since the previous tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestStep<M = Infallible> {
    /// A translated terminal event, including mouse and focus reports.
    Event(Event),
    /// A deterministic substitute for a background worker's output.
    Message(M),
    /// Advance the clock and deliver one tick, even for a zero duration.
    Tick(Duration),
}

/// Drive a synchronous [`Application`] through a recorded sequence of inputs.
///
/// Frame zero is painted immediately. Cells and accessibility information are
/// captured together, so a clean update cannot accidentally expose new state.
/// The recording includes literal input and messages. Use synthetic data only.
pub struct TestSession<A, M = Infallible> {
    harness: TestHarness<A>,
    clock: TestClock,
    buffer: Buffer,
    document: Document,
    steps: Vec<TestStep<M>>,
    exited: bool,
}

impl<A: Application<M>, M: Clone> TestSession<A, M> {
    /// Create an isolated session. Use [`TestHarness::with_theme`] in the factory
    /// for a custom theme, or ignore the clock for a tick-counting application.
    pub fn new(build: impl FnOnce(TestClock) -> TestHarness<A>) -> Self {
        let clock = TestClock::default();
        let mut harness = build(clock.clone());
        let (buffer, document) = Self::paint(&mut harness);
        Self {
            harness,
            clock,
            buffer,
            document,
            steps: vec![],
            exited: false,
        }
    }

    fn paint(h: &mut TestHarness<A>) -> (Buffer, Document) {
        let access = AccessFrame::new();
        let ctx = RenderCtx::new(&h.theme).with_access(&access);
        let view = h.state.view(h.frame);
        let buffer = render_with_context(view.as_ref(), h.width, h.height, &ctx);
        h.frame = h.frame.wrapping_add(1);
        let document = access.document(&buffer);
        (buffer, document)
    }

    /// Start an application that does not need an injected clock.
    ///
    /// ```
    /// use tuika::prelude::*;
    /// use tuika::testing::TestSession;
    /// struct Counter(u32);
    /// impl Application for Counter {
    ///     fn update(&mut self, _: Signal) -> UpdateResult {
    ///         self.0 += 1;
    ///         UpdateResult::Dirty
    ///     }
    ///     fn view(&self, _: u64) -> ScopedElement<'_> {
    ///         element(Text::raw(self.0.to_string()))
    ///     }
    /// }
    /// let mut app = TestSession::from_app(Counter(0), 10, 1);
    /// app.press(KeyCode::Enter);
    /// app.assert_visible("1");
    /// ```
    pub fn from_app(app: A, width: u16, height: u16) -> Self {
        Self::new(|_| TestHarness::new(app, width, height))
    }

    /// Assert a probe's full rectangle is visible inside the viewport.
    /// Pass pre-clipping geometry. Deliberate scroll overflow is host policy.
    #[track_caller]
    pub fn assert_in_bounds(&self, area: crate::geometry::Rect) {
        let viewport = self.buffer.area;
        assert!(
            !area.is_empty() && area.intersection(viewport) == area,
            "{area:?} outside {viewport:?} at {:?}\n{}",
            self.clock.elapsed(),
            self.snapshot()
        );
    }

    /// Deliver one input. After exit no more inputs are recorded or delivered.
    pub fn step(&mut self, step: TestStep<M>) -> UpdateResult {
        if self.exited {
            return UpdateResult::Exit;
        }
        self.steps.push(step.clone());
        let signal = match step {
            TestStep::Tick(delta) => {
                self.clock.0.set(self.clock.elapsed() + delta);
                Signal::Tick
            }
            TestStep::Event(event) => Signal::Event(event),
            TestStep::Message(message) => Signal::Message(message),
        };
        let (result, redraw) = self.harness.dispatch(signal, Application::update);
        self.exited = result == UpdateResult::Exit;
        if redraw {
            (self.buffer, self.document) = Self::paint(&mut self.harness);
        }
        result
    }

    /// Deliver one unmodified key. Use [`Self::step`] for modifiers and mouse.
    pub fn press(&mut self, code: KeyCode) -> UpdateResult {
        self.step(TestStep::Event(Event::Key(Key::new(code))))
    }

    /// Deliver one character key per scalar, stopping on exit.
    pub fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            if self.press(KeyCode::Char(ch)) == UpdateResult::Exit {
                break;
            }
        }
    }

    /// Deliver a single bracketed paste.
    pub fn paste(&mut self, text: impl Into<String>) -> UpdateResult {
        self.step(TestStep::Event(Event::Paste(text.into())))
    }

    /// Send a resize through update and force layout unless the app exits.
    pub fn resize(&mut self, width: u16, height: u16) -> UpdateResult {
        self.step(TestStep::Event(Event::Resize { width, height }))
    }

    /// Advance virtual time by `delta`, delivering exactly one tick.
    pub fn advance(&mut self, delta: Duration) -> UpdateResult {
        self.step(TestStep::Tick(delta))
    }

    /// Inputs accepted up to and including the exit signal.
    pub fn recording(&self) -> &[TestStep<M>] {
        &self.steps
    }

    /// Apply a recording from the current state. For reproduction start fresh.
    pub fn replay(&mut self, steps: &[TestStep<M>]) {
        for step in steps {
            if self.step(step.clone()) == UpdateResult::Exit {
                break;
            }
        }
    }

    /// Read the application, including state that has not requested a repaint.
    pub fn state(&self) -> &A {
        self.harness.state()
    }

    /// Last painted cells, including styles.
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Last painted semantic document in reading order.
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Plain cell grid with trailing spaces preserved.
    pub fn snapshot(&self) -> String {
        grid(&self.buffer)
    }

    /// Assert a contiguous run of text is on screen.
    #[track_caller]
    pub fn assert_visible(&self, text: &str) {
        let screen = self.snapshot();
        assert!(
            screen.contains(text),
            "missing {text:?} at {:?}\n{screen}",
            self.clock.elapsed()
        );
    }

    /// Assert exactly one visible semantic node reports focus and has this label.
    #[track_caller]
    pub fn assert_focused(&self, label: &str) {
        let focused: Vec<_> = self
            .document
            .lines()
            .iter()
            .filter_map(|line| line.node.as_ref())
            .filter(|node| node.focused)
            .map(|node| node.label.as_str())
            .collect();
        assert_eq!(
            focused,
            [label],
            "at {:?}\n{}",
            self.clock.elapsed(),
            self.snapshot()
        );
    }
}
