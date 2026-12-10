//! Small full-screen run loops.
//!
//! Both runners tie the same host primitives together — [`TerminalSession`] for
//! the screen, [`translate_event`] for input, [`crate::paint`] for the frame — so a
//! host that wants lifecycle, redraw scheduling, and event translation in one
//! place does not have to assemble them itself. Either [`ScreenMode`] works:
//! pick one in [`RunnerConfig::screen_mode`] and the loop reserves, keeps, and
//! releases a split footer for you.
//! On real terminals they also detect image support, supply a per-frame image
//! layer through [`RenderCtx`], emit it after the cell frame, and bound resize
//! redraws to one frame every 16 ms.
//! When their session captures the mouse, they also restore plain drag text
//! selection over the final rendered cells and copy it through OSC 52.
//!
//! [`Runner`] is the synchronous loop and is always available. [`AsyncRunner`]
//! (`feature = "async"`) is the same loop for hosts already on Tokio; it lives
//! behind the feature so a sync-only host never pulls a runtime into its build.
//! They are one module because they are one concept — picking between them is a
//! question about the host's existing runtime, not about which part of tuika to
//! reach for.
//!
//! A host with its own event loop needs neither: call [`crate::paint`] directly.
//!
//! # Choosing a `run` method
//!
//! There is one loop and one boundary, so the surface is small. Every run method
//! takes a [`FrameSource`] — `&mut app` for an [`Application`], or [`from_fn`]
//! for the closure form — and the remaining names say only where the terminal
//! and the input come from:
//!
//! | Method | Terminal | Input |
//! | --- | --- | --- |
//! | [`Runner::run`] / [`AsyncRunner::run`] | the runner enters a [`TerminalSession`] | terminal events and ticks |
//! | [`Runner::run_with_backend`] / [`AsyncRunner::run_with_backend`] | the runner enters a session over your backend | terminal events and ticks |
//! | [`AsyncRunner::run_with_messages`] | the runner enters a session | plus a typed application stream |
//! | [`Runner::run_driven_by`] / [`AsyncRunner::run_driven_by`] | yours, no lifecycle | your event source (async: your event and message streams) |
//!
//! The runtime axis is the runner you construct, and everything else — screen
//! mode, tick rate, session policy, text selection — is [`RunnerConfig`] or a
//! builder method rather than another name.
//!
//! `run_driven_by` is the loop with nothing around it: no session, no terminal
//! construction, no stdout-facing work. Both runners build their other entry
//! points on it, and a test can drive a whole application through it over a
//! [`TestBackend`](crate::term::testbackend::TestBackend) — with
//! [`scripted_events`] on the synchronous side — so the loop is testable
//! without a tty.
//!
//! Messages ride the same [`Signal`] the loop always delivered:
//! `Signal<M>::Message` carries them, and `M` defaults to the uninhabited
//! [`Infallible`], so a source that never sees a message stream has no variant
//! to handle. That is also why the message axis is [`AsyncRunner`]-only — it
//! needs a Tokio `Stream` to select over, and a synchronous loop has nothing to
//! select with. A synchronous host whose background work produces data keeps
//! that data behind a [`Live`](crate::live::Live) (or any shared value) and
//! marks the frame stale through [`Runner::redraw_handle`]; both runners expose
//! that handle.
//!
//! # The two frame sources
//!
//! [`FrameSource`] has exactly two implementors, and neither is legacy:
//!
//! - **An application** — [`Application`] (or [`AsyncApplication`]), passed as
//!   `&mut app`. `view(&self)` returns a [`ScopedElement<'_>`](crate::ScopedElement):
//!   a tree that borrows the application for the frame, so a large transcript,
//!   table, or log is painted in place instead of being cloned into an owned
//!   tree or shared through `Rc<RefCell<_>>`. The `&self` receiver also states
//!   the contract the closure form only documents: rendering is pure.
//! - **Closures** — [`from_fn`]`(&mut state, view, update)`. It renders an
//!   *owned* [`Element`], but the view closure is `FnMut`, so it may keep
//!   scratch state of its own.
//!
//! Since `Element` is `ScopedElement<'static>`, the application form is the more
//! general of the two in what it can *return*; the closure form is the more
//! permissive in how the view may *capture*. Start with closures, implement
//! [`Application`] when a frame wants to borrow host data.

#[cfg(feature = "async")]
mod asynchronous;
mod clipboard_read;
mod hooks;
mod screen_reader;
mod status;
#[cfg(feature = "async")]
mod stream;

#[cfg(feature = "async")]
#[allow(deprecated)]
pub use asynchronous::AsyncSignal;
#[cfg(feature = "async")]
pub use asynchronous::{
    AsyncApplication, AsyncFrameSource, AsyncFromFn, AsyncRunner, async_from_fn, no_messages,
};
pub use clipboard_read::ClipboardHandle;

use std::convert::Infallible;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::buffer::Buffer;
use crate::geometry::Rect;
use crate::term::backend::CrosstermBackend;
use crate::term::terminal::{Terminal, TerminalOptions};
use crate::term::traits::Backend;
use crossterm::event;

use crate::host::paint_with_context_and_selection;
use crate::live::RedrawHandle;
use crate::mouse::{
    ContentSelection, ContentWindow, SelectionState, paint_selection, selected_text_from_sources,
};
use crate::screen::{ScreenMode, Scrollback, close_footer, pin_footer};
use crate::term::attention::FocusReporting;
use crate::term::clipboard;
use crate::term::color_scheme::{self, ColorScheme};
use crate::term::image::{ImageLayer, ImageSupport, KittyPlacement};
use crate::term::program_status::Report;
use crate::term::text_size::TextSizing;
use crate::view::SelectionFrame;
use crate::{
    Clock, Element, Event, RenderCtx, ScopedElement, SystemClock, TerminalSession, Theme, View,
    translate_event,
};
use hooks::FrameHooks;
use screen_reader::{ScreenReaderSink, SinkBackend};
use status::{RunnerStatus, StatusSession};

/// Receives a frame's root view for painting.
///
/// A frame source hands its root to this callback instead of returning it,
/// which is what lets one loop serve an owned [`Element`] and a tree that
/// borrows application state: the borrow only has to outlive the call.
pub(crate) type PaintRoot<'a> = &'a mut dyn FnMut(&dyn View);

/// The process's motion preference, read once: the environment does not
/// change under a running app, and a frame should not pay for the lookup.
fn reduced_motion() -> bool {
    static REDUCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REDUCED.get_or_init(crate::access::prefers_reduced_motion)
}

const RESIZE_FRAME_INTERVAL: Duration = Duration::from_millis(16);

fn resize_redraw_at(last_frame: Instant, now: Instant) -> Instant {
    last_frame
        .checked_add(RESIZE_FRAME_INTERVAL)
        .map_or(now, |deadline| deadline.max(now))
}

fn schedule_redraw(deadline: &mut Option<Instant>, at: Instant) {
    *deadline = Some(deadline.map_or(at, |current| current.min(at)));
}

struct FrameGraphics {
    support: ImageSupport,
    layer: ImageLayer,
    /// The terminal's screen epoch as of the last frame, so a clear, scroll,
    /// or resize in between makes the layer put its images back.
    screen_epoch: std::cell::Cell<Option<u64>>,
    text_sizing: TextSizing,
}

impl FrameGraphics {
    fn new(support: ImageSupport) -> Self {
        Self {
            support,
            layer: ImageLayer::new(),
            screen_epoch: std::cell::Cell::new(None),
            text_sizing: TextSizing::detect(),
        }
    }

    /// `depth` is the backend's resolved color depth: a placeholder cell names
    /// its image in a 24-bit foreground, so a backend that downsamples colors
    /// would point every cell at the wrong image. Below truecolor, place
    /// images directly instead.
    fn detected(depth: crate::term::capabilities::ColorDepth) -> Self {
        let graphics = Self::new(ImageSupport::detect());
        if graphics.support == ImageSupport::Kitty {
            let placement = if depth == crate::term::capabilities::ColorDepth::TrueColor {
                KittyPlacement::detect()
            } else {
                KittyPlacement::Direct
            };
            graphics.layer.set_kitty_placement(placement);
        }
        graphics
    }

    /// Invalidate the layer if the screen was disturbed since the last frame.
    fn observe_screen(&self, epoch: u64) {
        if self.screen_epoch.replace(Some(epoch)) != Some(epoch) {
            self.layer.invalidate();
        }
    }

    fn render_context<'a>(&'a self, theme: &'a Theme) -> RenderCtx<'a> {
        RenderCtx::new(theme)
            .with_image_graphics(self.support, &self.layer)
            .with_text_sizing(self.text_sizing)
    }

    fn finish_frame(&self) -> io::Result<()> {
        let mut output = io::stdout();
        self.finish_frame_to(&mut output)
    }

    fn finish_frame_to(&self, output: &mut impl Write) -> io::Result<()> {
        self.layer.emit(output)?;
        output.flush()?;
        self.layer.clear();
        Ok(())
    }
}

struct FrameGraphicsCleanup<'a>(&'a FrameGraphics);

impl Drop for FrameGraphicsCleanup<'_> {
    fn drop(&mut self) {
        let _ = self.0.finish_frame();
    }
}

/// The light/dark theme pair a runner switches between, and the scheme the
/// terminal last reported. Shared by both runners.
#[derive(Clone)]
pub(crate) struct SchemeFollow {
    themes: Option<(Theme, Theme)>,
    scheme: crate::live::Live<Option<ColorScheme>>,
}

impl SchemeFollow {
    pub(crate) fn new(redraw: RedrawHandle) -> Self {
        Self {
            themes: None,
            scheme: crate::live::Live::with_redraw(None, redraw),
        }
    }

    pub(crate) fn enable(&mut self, light: Theme, dark: Theme) {
        self.themes = Some((light, dark));
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.themes.is_some()
    }

    /// Whether this run reads input with tuika's decoder and subscribes to
    /// reports. Never outside the alternate screen: an inline viewport anchors
    /// itself with `CSI 6n`, whose reply crossterm reads straight from the tty,
    /// and a reader of our own would take it (and see `CSI r ; c R` as F3).
    pub(crate) fn decodes_input(&self, mode: ScreenMode) -> bool {
        self.is_enabled() && mode.is_alternate()
    }

    pub(crate) fn scheme(&self) -> crate::live::Live<Option<ColorScheme>> {
        self.scheme.clone()
    }

    /// The theme to paint with: the pair's member for the reported scheme, or
    /// the theme the host passed to `run` until a report arrives.
    pub(crate) fn active(&self, base: &Theme) -> Theme {
        match (self.themes, self.scheme.with(|scheme| *scheme)) {
            (Some((light, _)), Some(ColorScheme::Light)) => light,
            (Some((_, dark)), Some(ColorScheme::Dark)) => dark,
            _ => *base,
        }
    }
}

/// Subscribes to color-scheme reports for the life of a run and unsubscribes
/// on every exit path. Declared after the terminal session so it runs first.
pub(crate) struct SchemeSubscription;

impl SchemeSubscription {
    pub(crate) fn start() -> io::Result<Self> {
        let mut out = io::stdout();
        out.write_all(color_scheme::SUBSCRIBE.as_bytes())?;
        out.write_all(color_scheme::QUERY.as_bytes())?;
        out.flush()?;
        Ok(Self)
    }
}

impl Drop for SchemeSubscription {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = out.write_all(color_scheme::UNSUBSCRIBE.as_bytes());
        let _ = out.flush();
    }
}

/// Terminal input read by tuika's own decoder, publishing color-scheme
/// reports to the runner, handing clipboard replies to its broker, and
/// everything else to `translate_event`.
#[cfg(unix)]
pub(crate) struct DecodedEvents {
    input: crate::term::input::TtyInput,
    scheme: crate::live::Live<Option<ColorScheme>>,
    clipboard: ClipboardHandle,
}

#[cfg(unix)]
impl DecodedEvents {
    pub(crate) fn open(
        scheme: crate::live::Live<Option<ColorScheme>>,
        clipboard: &ClipboardHandle,
    ) -> io::Result<Self> {
        let input = crate::term::input::TtyInput::open()?;
        clipboard.set_live(true);
        Ok(Self {
            input,
            scheme,
            clipboard: clipboard.clone(),
        })
    }

    /// Wait up to `timeout`; `Ok(None)` also covers a scheme report, which
    /// the runner observes through the shared value and its redraw request.
    pub(crate) fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        use crate::term::input::Decoded;
        Ok(match self.input.poll(timeout)? {
            Some(Decoded::Event(raw)) => translate_event(raw),
            Some(Decoded::ColorScheme(scheme)) => {
                if self.scheme.with(|current| *current) != Some(scheme) {
                    self.scheme.set(Some(scheme));
                }
                None
            }
            Some(Decoded::Clipboard(frame)) => self.clipboard.reply(&frame, Instant::now()),
            None => None,
        })
    }
}

#[cfg(unix)]
impl Drop for DecodedEvents {
    fn drop(&mut self) {
        // Replies stop reaching the broker; a read still waiting fails now
        // rather than at its timeout.
        self.clipboard.set_live(false);
    }
}

/// Whether a run reads input with tuika's decoder: to follow the color
/// scheme, or because the app took a [`ClipboardHandle`]. Alternate screen
/// only, for the reason [`SchemeFollow::decodes_input`] gives.
fn decodes_input(follow: &SchemeFollow, clipboard: &ClipboardHandle, mode: ScreenMode) -> bool {
    follow.decodes_input(mode) || (clipboard.is_wanted() && mode.is_alternate())
}

/// The input a real-terminal run reads: crossterm's, or tuika's decoder while
/// following the color scheme.
enum TerminalEvents {
    Crossterm(CrosstermEvents),
    #[cfg(unix)]
    Decoded(DecodedEvents),
}

impl EventSource<io::Error> for TerminalEvents {
    fn poll_event(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        match self {
            Self::Crossterm(events) => events.poll_event(timeout),
            #[cfg(unix)]
            Self::Decoded(events) => events.poll(timeout),
        }
    }
}

#[derive(Clone, Copy, Debug)]
/// Options for [`Runner`] and [`AsyncRunner`].
pub struct RunnerConfig {
    /// Maximum time between frames and data-driven redraw checks.
    pub tick_rate: Duration,
    /// Which part of the terminal the frame owns. Defaults to
    /// [`ScreenMode::Alternate`].
    pub screen_mode: ScreenMode,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            tick_rate: Duration::from_millis(100),
            screen_mode: ScreenMode::default(),
        }
    }
}

/// Why a runner is calling `update`: a tick, terminal input, or a value the
/// host's own program produced.
///
/// `M` is that last one's type, for a loop that also selects over a message
/// stream. It defaults to [`Infallible`], the uninhabited type: a plain
/// `Signal` therefore *has* no [`Message`](Self::Message) variant to construct
/// or match, and code that handles only ticks and events stays exhaustive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal<M = Infallible> {
    /// The configured tick interval elapsed.
    Tick,
    /// A translated terminal input event arrived. Resize events force a redraw
    /// after the update unless it exits, even when the update is clean.
    Event(Event),
    /// A value from the host's own program — a background task, a worker, a
    /// feed — delivered through the runner's message stream. Unreachable unless
    /// the runner was given one.
    ///
    /// **This is not the Elm/Iced `Msg`.** There, one message type carries
    /// *everything* that reaches `update`, key presses included. Here a key
    /// press is [`Event`](Self::Event) and the clock is [`Tick`](Self::Tick);
    /// this variant is only for what the terminal did not produce. See
    /// [`AsyncRunner::run_with_messages`] for when to reach for it.
    Message(M),
}

impl<M> Signal<M> {
    fn requires_redraw(&self) -> bool {
        matches!(self, Self::Event(Event::Resize { .. }))
    }
}

/// What a runner should do after an update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateResult {
    /// The signal was not handled. Keep waiting without rebuilding or
    /// repainting; the runner may apply a default interaction such as text
    /// selection.
    #[default]
    Clean,
    /// The signal was handled without changing persistent state or repainting.
    /// This prevents runner-provided default interactions.
    Consumed,
    /// The signal was handled and the view must be rebuilt and repainted.
    Dirty,
    /// Stop the runner without painting another frame.
    Exit,
}

/// A data-driven terminal application: what [`Runner::run`] drives.
///
/// [`AsyncApplication`] is the same boundary for a host whose `update` awaits;
/// the split exists because only the runtime differs, not the contract.
///
/// The runner mutably borrows the application only while delivering a
/// [`Signal`], then immutably borrows it to build the next frame. Because the
/// returned tree is scoped to that immutable borrow, custom views can read
/// application data directly without cloning it into an owned [`Element`] or
/// sharing it through `Rc<RefCell<_>>`.
///
/// Rendering should be pure: persistent UI and domain state belongs on the
/// application and changes only in [`update`](Self::update).
pub trait Application<M = Infallible> {
    /// Update application state in response to a tick, terminal event, or
    /// message. Return [`UpdateResult::Clean`] only when the signal was
    /// unhandled, or [`UpdateResult::Consumed`] when it was handled without a
    /// repaint.
    fn update(&mut self, signal: Signal<M>) -> UpdateResult;

    /// Build the ephemeral view tree for one numbered frame.
    fn view(&self, frame: u64) -> ScopedElement<'_>;
}

/// What a run loop pulls frames and update decisions from.
///
/// This is the runner's single boundary, and the reason there is no separate `run`
/// method per frame source. Two things implement it:
///
/// - `&mut A` where `A: Application` — the borrowed-view boundary. Its `view(&self)`
///   may return a tree that borrows the application for the frame.
/// - [`from_fn`] — a `state` value beside `view`/`update` closures, for a host
///   that would rather not name a type.
///
/// The painting callback is what unifies them: a source hands its root to the
/// runner instead of returning it, so a borrowed tree only has to outlive the
/// call. Implement [`Application`] rather than this trait; this one exists to
/// be *dispatched* on.
pub trait FrameSource<M = Infallible> {
    /// Deliver one signal.
    fn update(&mut self, signal: Signal<M>) -> UpdateResult;

    /// Build one numbered frame and hand its root to `paint`.
    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>);
}

impl<M, A: Application<M>> FrameSource<M> for &mut A {
    fn update(&mut self, signal: Signal<M>) -> UpdateResult {
        Application::update(*self, signal)
    }

    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>) {
        paint(Application::view(*self, frame).as_ref());
    }
}

/// A [`FrameSource`] built from a state value and a pair of closures.
///
/// Returned by [`from_fn`]; see it for the trade against implementing
/// [`Application`].
pub struct FromFn<'state, S, V, U> {
    state: &'state mut S,
    view: V,
    update: U,
}

/// Build a [`FrameSource`] from `state` and closures over it.
///
/// The closure form of the boundary. State is a separate argument rather than a
/// capture because one closure needs `&state` while the other needs
/// `&mut state`, and a single closure cannot hold both.
///
/// It renders an *owned* [`Element`], so a frame that wants to borrow host data
/// wants [`Application`] instead. In exchange the view closure is `FnMut`, so
/// it may keep scratch state of its own.
///
/// ```no_run
/// use tuika::prelude::*;
/// use tuika::runner::from_fn;
///
/// # fn main() -> std::io::Result<()> {
/// let mut count = 0u32;
/// Runner::new(RunnerConfig::default()).run(
///     &Theme::default(),
///     from_fn(
///         &mut count,
///         |count, _frame| element(Text::raw(format!("count: {count}"))),
///         |count, signal| match signal {
///             Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => UpdateResult::Exit,
///             Signal::Event(Event::Key(_)) => {
///                 *count += 1;
///                 UpdateResult::Dirty
///             }
///             _ => UpdateResult::Clean,
///         },
///     ),
/// )
/// # }
/// ```
pub fn from_fn<S, V, U, M>(state: &mut S, view: V, update: U) -> FromFn<'_, S, V, U>
where
    V: FnMut(&S, u64) -> Element,
    U: FnMut(&mut S, Signal<M>) -> UpdateResult,
{
    FromFn {
        state,
        view,
        update,
    }
}

impl<M, S, V, U> FrameSource<M> for FromFn<'_, S, V, U>
where
    V: FnMut(&S, u64) -> Element,
    U: FnMut(&mut S, Signal<M>) -> UpdateResult,
{
    fn update(&mut self, signal: Signal<M>) -> UpdateResult {
        (self.update)(self.state, signal)
    }

    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>) {
        paint((self.view)(self.state, frame).as_ref());
    }
}

/// Where a synchronous [`Runner`] gets its terminal input.
///
/// [`Runner::run`] uses the real terminal; [`Runner::run_driven_by`] takes one
/// of these instead, which is what lets a host — or a test — drive the loop
/// without a tty. The asynchronous runner takes a
/// [`Stream`](futures_core::Stream) for the same reason.
///
/// An implementation must **consume the timeout** when it has nothing to
/// deliver: the loop uses this call as its only sleep, so returning `Ok(None)`
/// immediately would spin the CPU. [`scripted_events`] handles that for a
/// finite script.
/// `Er` is the run's error type, shared with the backend: for the real terminal
/// that is [`io::Error`], but leaving it generic lets an infallible backend
/// ([`TestBackend`](crate::term::testbackend::TestBackend), whose error is
/// [`Infallible`]) pair with an infallible source.
pub trait EventSource<Er = io::Error> {
    /// Wait up to `timeout` for the next event.
    ///
    /// `Ok(None)` means the timeout elapsed with nothing to report, which is
    /// how a source stays idle without ending the run.
    fn poll_event(&mut self, timeout: Duration) -> Result<Option<Event>, Er>;
}

/// The real terminal, read through crossterm. What [`Runner::run`] uses.
struct CrosstermEvents;

impl EventSource<io::Error> for CrosstermEvents {
    fn poll_event(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        if event::poll(timeout)? {
            // A crossterm event tuika does not model is not an idle timeout —
            // report it as nothing this round and let the loop re-poll.
            return Ok(translate_event(event::read()?));
        }
        Ok(None)
    }
}

/// A finite [`EventSource`] over a known sequence of events.
///
/// Returned by [`scripted_events`].
pub struct ScriptedEvents<I> {
    events: I,
    idle: fn(Duration),
}

/// Build an [`EventSource`] that replays `events` in order.
///
/// Each call takes the next event immediately, ignoring the timeout — a
/// scripted run should not wait on a clock. That also means there is no idle
/// gap *between* events, so a repaint the loop defers (the one a resize
/// schedules) may not land before the next event arrives; implement
/// [`EventSource`] yourself when a test needs that gap. Once the script is
/// exhausted the
/// source goes idle like a quiet terminal, sleeping out each timeout, so tick
/// pacing is unchanged and the loop still exits only on
/// [`UpdateResult::Exit`]. End a script with an event that exits, or set a
/// short [`RunnerConfig::tick_rate`] and exit on a tick.
///
/// ```
/// use tuika::prelude::*;
/// use tuika::runner::scripted_events;
/// use tuika::term::testbackend::TestBackend;
/// use tuika::term::terminal::Terminal;
///
/// # fn main() {
/// let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
/// let mut count = 0u32;
///
/// Runner::new(RunnerConfig::default())
///     .run_driven_by(
///         &mut terminal,
///         &Theme::default(),
///         from_fn(
///             &mut count,
///             |count, _frame| element(Text::raw(format!("count: {count}"))),
///             |count, signal| match signal {
///                 Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => {
///                     UpdateResult::Exit
///                 }
///                 Signal::Event(Event::Key(_)) => {
///                     *count += 1;
///                     UpdateResult::Dirty
///                 }
///                 _ => UpdateResult::Clean,
///             },
///         ),
///         scripted_events([
///             Event::Key(Key::new(KeyCode::Char('j'))),
///             Event::Key(Key::new(KeyCode::Esc)),
///         ]),
///     )
///     .unwrap();
///
/// assert_eq!(count, 1, "the whole loop ran with no terminal at all");
/// # }
/// ```
pub fn scripted_events<I>(events: I) -> ScriptedEvents<I::IntoIter>
where
    I: IntoIterator<Item = Event>,
{
    ScriptedEvents {
        events: events.into_iter(),
        idle: std::thread::sleep,
    }
}

impl<I: Iterator<Item = Event>, Er> EventSource<Er> for ScriptedEvents<I> {
    fn poll_event(&mut self, timeout: Duration) -> Result<Option<Event>, Er> {
        match self.events.next() {
            Some(event) => Ok(Some(event)),
            None => {
                (self.idle)(timeout);
                Ok(None)
            }
        }
    }
}

/// Runtime-neutral decision produced by [`RunnerCore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerAction {
    /// Wait for another signal or an external redraw request.
    Wait,
    /// Render the given animation frame number.
    Render(u64),
    /// End the application loop.
    Exit,
}

/// Pure runner state machine shared by the synchronous and async runners and
/// available to custom runtimes and test hosts.
///
/// It knows nothing about Crossterm, Tokio, clocks, sleeping, or backends. A
/// host supplies signals to application code, passes the resulting
/// [`UpdateResult`] here, and performs the returned [`RunnerAction`].
#[derive(Clone, Debug)]
pub struct RunnerCore {
    next_frame: u64,
    dirty: bool,
    exited: bool,
}

impl Default for RunnerCore {
    fn default() -> Self {
        Self::new()
    }
}

impl RunnerCore {
    /// Create a core that requests an initial frame.
    pub const fn new() -> Self {
        Self {
            next_frame: 0,
            dirty: true,
            exited: false,
        }
    }

    /// Apply an application's update result.
    pub fn apply(&mut self, result: UpdateResult) {
        match result {
            UpdateResult::Clean | UpdateResult::Consumed => {}
            UpdateResult::Dirty => self.dirty = true,
            UpdateResult::Exit => self.exited = true,
        }
    }

    /// Request a frame independently of an application signal.
    pub fn request_redraw(&mut self) {
        self.dirty = true;
    }

    /// Whether an exit result has made this core terminal.
    pub const fn is_exited(&self) -> bool {
        self.exited
    }

    /// Take the next action. A render consumes the dirty flag and advances the
    /// wrapping animation frame counter.
    pub fn next_action(&mut self) -> RunnerAction {
        if self.exited {
            return RunnerAction::Exit;
        }
        if self.dirty {
            self.dirty = false;
            let frame = self.next_frame;
            self.next_frame = self.next_frame.wrapping_add(1);
            RunnerAction::Render(frame)
        } else {
            RunnerAction::Wait
        }
    }
}

/// A synchronous Crossterm event and rendering loop.
pub struct Runner {
    config: RunnerConfig,
    clock: Arc<dyn Clock + Send + Sync>,
    redraw: RedrawHandle,
    footer_height: crate::live::Live<u16>,
    scrollback: Scrollback,
    session_config: Option<crate::host::TerminalSessionConfig>,
    text_selection: bool,
    hooks: FrameHooks,
    color_depth: Option<crate::term::capabilities::ColorDepth>,
    status: RunnerStatus,
    screen_reader: crate::access::ScreenReader,
    follow: SchemeFollow,
    clipboard: ClipboardHandle,
    focus_reporting: bool,
}

impl Runner {
    /// Create a runner without touching the terminal.
    pub fn new(config: RunnerConfig) -> Self {
        Self::with_clock(config, SystemClock)
    }

    /// Create a runner driven by an explicit monotonic clock.
    ///
    /// The system clock remains the default. Supplying a virtual clock makes
    /// tick scheduling deterministic for replayable hosts and tests; advance a
    /// shared clock while the runner is waiting so time can progress.
    pub fn with_clock(mut config: RunnerConfig, clock: impl Clock + Send + Sync + 'static) -> Self {
        // A zero interval would busy-spin even when the application has no
        // events or updates. Keep the public config ergonomic while enforcing
        // a safe scheduling floor at the boundary.
        config.tick_rate = config.tick_rate.max(Duration::from_millis(1));
        let redraw = RedrawHandle::default();
        let follow_redraw = redraw.clone();
        let footer_height = crate::live::Live::with_redraw(
            config.screen_mode.footer_height().unwrap_or(1),
            redraw.clone(),
        );
        Self {
            config,
            clock: Arc::new(clock),
            status: RunnerStatus::new(redraw.clone()),
            redraw,
            footer_height,
            scrollback: Scrollback::new(),
            session_config: None,
            text_selection: true,
            hooks: FrameHooks::default(),
            color_depth: None,
            screen_reader: crate::access::ScreenReader::default(),
            follow: SchemeFollow::new(follow_redraw),
            clipboard: ClipboardHandle::default(),
            focus_reporting: false,
        }
    }

    /// Report terminal focus to the application as
    /// [`Event::FocusGained`] and [`Event::FocusLost`].
    ///
    /// Off by default. When on, a run that owns its terminal session turns on
    /// the terminal's focus reporting (`CSI ? 1004 h`) and turns it off again
    /// on every exit path. A terminal that does not support it simply sends
    /// nothing, so the application must treat focus as unknown until the
    /// first report. [`with_access_bridge`](Self::with_access_bridge) turns it
    /// on by itself.
    pub fn with_focus_reporting(mut self, enabled: bool) -> Self {
        self.focus_reporting = enabled;
        self
    }

    /// Publish every frame to a platform accessibility API through `bridge`.
    ///
    /// See [`AccessBridge`](crate::access::AccessBridge) for what the runner
    /// does on the bridge's behalf. Works alongside screen-reader mode: the
    /// narrated document is the one published.
    pub fn with_access_bridge(mut self, bridge: Arc<dyn crate::access::AccessBridge>) -> Self {
        self.hooks.access = Some(hooks::Bridge(bridge));
        self
    }

    /// Focus reporting for a run that entered its own session, when wanted.
    fn focus_reports(&self) -> io::Result<Option<FocusReporting<io::Stdout>>> {
        if self.focus_reporting || self.hooks.wants_focus_reports() {
            FocusReporting::enable(io::stdout()).map(Some)
        } else {
            Ok(None)
        }
    }

    /// A handle for reading the clipboard from inside the running app
    /// (Kitty's OSC 5522: any MIME type, images included). Each
    /// [`ClipboardHandle::read`] is answered by one
    /// [`Event::Clipboard`] delivered to `update`.
    ///
    /// Taking a handle makes the runner read terminal input with tuika's own
    /// decoder, as [`follow_color_scheme`](Self::follow_color_scheme) does,
    /// because only that reader can tell the terminal's reply from typed keys.
    /// That needs a Unix terminal and
    /// [`ScreenMode::Alternate`];
    /// elsewhere every read is answered with
    /// [`ReadError::Unavailable`](crate::term::clipboard_read::ReadError::Unavailable).
    pub fn clipboard_handle(&self) -> ClipboardHandle {
        self.clipboard.mark_wanted();
        self.clipboard.clone()
    }

    /// Attach a devtools [`Inspector`](crate::devtools::Inspector): the runner
    /// gives it first refusal of every event (its toggle chord never reaches the
    /// application), logs each delivered event with the [`UpdateResult`] it
    /// produced, times the paint, counts the damaged cells, and paints the
    /// inspector over every frame.
    #[cfg(feature = "devtools")]
    #[cfg_attr(docsrs, doc(cfg(feature = "devtools")))]
    pub fn with_inspector(mut self, inspector: crate::devtools::Inspector) -> Self {
        self.hooks.inspector = Some(inspector);
        self
    }

    /// Switch between `light` and `dark` as the terminal's color scheme
    /// changes, while the app runs.
    ///
    /// The runner subscribes to the terminal's dark/light reports (mode 2031:
    /// kitty, Ghostty, Contour, foot, recent WezTerm), asks for the current
    /// scheme at start, and repaints with the matching theme on every change.
    /// Until a report arrives — and on a terminal that never sends one — it
    /// paints with the theme passed to [`run`](Self::run). Read the reported
    /// scheme with [`color_scheme`](Self::color_scheme).
    ///
    /// While this is on, the runner reads terminal input with tuika's own
    /// decoder instead of crossterm's, because crossterm cannot decode the
    /// report (see [`term::color_scheme`](crate::term::color_scheme)). Reports
    /// are only followed in [`ScreenMode::Alternate`]: a split footer anchors
    /// itself with cursor-position queries that crossterm reads directly, so
    /// there the runner keeps crossterm's reader and the scheme changes only
    /// when the host sets [`color_scheme`](Self::color_scheme). On a non-Unix
    /// platform it likewise keeps crossterm and the startup theme.
    pub fn follow_color_scheme(mut self, light: Theme, dark: Theme) -> Self {
        self.follow.enable(light, dark);
        self
    }

    /// The color scheme the terminal last reported, `None` until it reports
    /// one. Setting it repaints with the matching theme from
    /// [`follow_color_scheme`](Self::follow_color_scheme), which is also how a
    /// host can switch the theme itself.
    pub fn color_scheme(&self) -> crate::live::Live<Option<ColorScheme>> {
        self.follow.scheme()
    }

    /// Requested split-footer height. Calling `set` requests a redraw; the
    /// runner applies it before publishing or painting on its next iteration.
    /// A synchronous terminal poll can wait until the next event or tick.
    /// Rendered heights clamp to at least one row; alternate-screen mode ignores it.
    pub fn footer_height(&self) -> crate::live::Live<u16> {
        self.footer_height.clone()
    }

    /// Return a handle for publishing content above a
    /// [`ScreenMode::SplitFooter`] — see [`Scrollback`]. Blocks queued while
    /// running in [`ScreenMode::Alternate`] are discarded, since there is no
    /// scrollback of the host's to write into.
    pub fn scrollback(&self) -> Scrollback {
        self.scrollback.clone()
    }

    /// Return a handle that background producers can use to request redraws.
    ///
    /// A request says only *the next frame is stale*, and requests coalesce: the
    /// handle is a flag, so a burst produces one repaint. Pair it with a
    /// [`Live`](crate::live::Live) (or any shared value) the view re-reads each
    /// frame.
    ///
    /// When each arrival instead needs `update` to decide something, an
    /// [`AsyncRunner`] can deliver it as a [`Signal::Message`] through
    /// [`run_with_messages`](AsyncRunner::run_with_messages). The synchronous
    /// loop has no equivalent: it blocks in `crossterm::event::poll`, which a
    /// channel send cannot wake, so a message would arrive no sooner than the
    /// next tick. A synchronous host wanting that shape drives its own loop with
    /// [`crate::paint`].
    pub fn redraw_handle(&self) -> RedrawHandle {
        self.redraw.clone()
    }

    /// The program's status, reported to the terminal as OSC 7501 for the
    /// record the value names (the root record unless it sets an
    /// [`id`](Report::id)).
    ///
    /// Set it whenever the program's activity changes; `None`, the default,
    /// reports nothing. The runner owns the protocol around that one value:
    ///
    /// - a report goes out only when the value changes, however often the
    ///   loop runs, and setting it from another thread wakes the loop;
    /// - on exit the record is cleared only if it was last `working` or
    ///   `blocked`, so a `done` or `error` record stays for the user to find,
    ///   as the spec asks;
    /// - when the user cancels work, set [`Report::cancelled`] — the spec's
    ///   `idle` for an interrupted program, keeping the record's app and title.
    ///
    /// The session-owning entry points report to stdout; [`run_driven_by`]
    /// reports only to a [`with_status_output`] destination. With
    /// [`with_native_progress`] the same value also drives OSC 9;4.
    ///
    /// [`run_driven_by`]: Self::run_driven_by
    /// [`with_status_output`]: Self::with_status_output
    /// [`with_native_progress`]: Self::with_native_progress
    pub fn program_status(&self) -> crate::live::Live<Option<Report>> {
        self.status.value()
    }

    /// Tasks reported as child records of [`program_status`](Self::program_status)
    /// — an agent's sub-agents, a pipeline's jobs — so a terminal such as Rex
    /// can show each one under the program.
    ///
    /// Set the whole tree whenever it changes; ids come from the task keys
    /// (`agent-1/search`, see [`StatusTask`](crate::term::program_status::StatusTask)).
    /// The runner sends only records whose report changed, clears tasks that
    /// left the tree, and on exit clears the ones still `working` or
    /// `blocked`. Reports go wherever `program_status` reports go.
    pub fn task_status(&self) -> crate::live::Live<Vec<crate::term::program_status::StatusTask>> {
        self.status.tasks()
    }

    /// The window (and tab) title, as OSC 2. `None`, the default, leaves the
    /// terminal's title alone.
    ///
    /// The first title saves the terminal's own on the xterm title stack, and
    /// the run restores it on exit — or as soon as this is set back to `None`
    /// — so the user's tab is not left named after a program that has ended.
    /// Titles are sent only on change; control characters are replaced. It
    /// goes wherever [`program_status`](Self::program_status) reports go.
    pub fn window_title(&self) -> crate::live::Live<Option<String>> {
        self.status.title()
    }

    /// Queue desktop notifications (OSC 99, 777, or 9) from `update` or any
    /// thread; sending wakes the loop.
    ///
    /// The runner rate-limits them — within two seconds of the last one, a
    /// new notification waits and replaces any already waiting, so a burst
    /// of changes becomes one popup carrying the latest news. The protocol is
    /// detected from the environment, and a terminal that cannot be placed
    /// gets none: notifications are dropped rather than guessed at. Pick one
    /// with [`with_notify_protocol`](Self::with_notify_protocol).
    pub fn notifications(&self) -> crate::term::attention::Notifications {
        self.status.notifications()
    }

    /// Choose the notification protocol instead of detecting it; `None`
    /// turns notifications off.
    pub fn with_notify_protocol(
        mut self,
        protocol: Option<crate::term::attention::Protocol>,
    ) -> Self {
        self.status.set_notify_protocol(protocol);
        self
    }

    /// Also drive the terminal's OSC 9;4 progress indicator from
    /// [`program_status`](Self::program_status), mapped by
    /// [`Report::native_progress`], so the two never disagree. Off by default.
    /// The indicator is hidden when the run ends.
    pub fn with_native_progress(mut self, enabled: bool) -> Self {
        self.status.set_native_progress(enabled);
        self
    }

    /// Send [`program_status`](Self::program_status) reports to `output`
    /// instead of stdout, including from [`run_driven_by`](Self::run_driven_by),
    /// which otherwise writes none.
    pub fn with_status_output(mut self, output: impl Write + Send + 'static) -> Self {
        self.status.set_output(output);
        self
    }

    /// Adapt [`program_status`](Self::program_status) reports to what the
    /// terminal said it accepts — from [`program_status::query`] or a parsed
    /// [`StatusSupport::parse`] reply — so a missing state is sent as its
    /// nearest supported one rather than dropped by the terminal.
    ///
    /// [`program_status::query`]: crate::term::program_status::query
    /// [`StatusSupport::parse`]: crate::term::program_status::StatusSupport::parse
    pub fn with_status_support(
        mut self,
        support: crate::term::program_status::StatusSupport,
    ) -> Self {
        self.status.set_support(support);
        self
    }

    /// Override terminal lifecycle policy while retaining the runner's loop.
    pub fn with_session_config(mut self, config: crate::host::TerminalSessionConfig) -> Self {
        self.config.screen_mode = config.screen_mode;
        self.footer_height
            .set(config.screen_mode.footer_height().unwrap_or(1));
        self.session_config = Some(config);
        self
    }

    /// Enable or disable runner-provided drag selection over the final cell
    /// frame. It is enabled by default whenever the terminal session captures
    /// the mouse. Applications claim a gesture by returning
    /// [`UpdateResult::Consumed`] or [`UpdateResult::Dirty`] for its events.
    pub fn with_text_selection(mut self, enabled: bool) -> Self {
        self.text_selection = enabled;
        self
    }

    /// Set how many colors the terminal can show, overriding the
    /// environment-based guess.
    ///
    /// By default the run methods that own stdout detect it with
    /// [`ColorDepth::from_env`](crate::term::capabilities::ColorDepth::from_env)
    /// and map every truecolor cell to the nearest color the terminal has, so a
    /// hex theme degrades to its closest 256- or 16-color rendering instead of
    /// garbling. Pass [`ColorDepth::TrueColor`](crate::term::capabilities::ColorDepth::TrueColor)
    /// to emit 24-bit color regardless. A caller-supplied backend
    /// (`*_with_backend`, `run_driven_by`) is the caller's to configure, with
    /// [`CrosstermBackend::with_color_depth`](crate::term::backend::CrosstermBackend::with_color_depth).
    pub fn with_color_depth(mut self, depth: crate::term::capabilities::ColorDepth) -> Self {
        self.color_depth = Some(depth);
        self
    }

    fn stdout_backend(&self) -> CrosstermBackend<io::Stdout> {
        let depth = self
            .color_depth
            .unwrap_or_else(crate::term::capabilities::ColorDepth::from_env);
        CrosstermBackend::new(io::stdout()).with_color_depth(depth)
    }

    /// Choose whether to speak to a screen reader instead of painting cells.
    ///
    /// The default, [`ScreenReader::Auto`](crate::access::ScreenReader::Auto),
    /// follows the `TUIKA_SCREEN_READER` environment variable, so a user can
    /// turn the mode on for any app. While it is active the configured screen
    /// mode and session policy are set aside: the run stays on the main
    /// screen with the cursor visible, paints off screen, and writes only what
    /// changed as plain lines. See [`crate::access`].
    pub fn with_screen_reader(mut self, screen_reader: crate::access::ScreenReader) -> Self {
        self.screen_reader = screen_reader;
        self
    }

    fn selects_text(&self) -> bool {
        self.text_selection
            && self.session_config.map_or_else(
                || self.config.screen_mode.captures_mouse(),
                crate::host::TerminalSessionConfig::captures_mouse,
            )
    }

    /// Run until the frame source returns [`UpdateResult::Exit`].
    ///
    /// `frames` is either `&mut app` for an [`Application`] or [`from_fn`] over
    /// a state value and closures — see [`FrameSource`].
    ///
    /// The runner paints once initially. It then delivers input and periodic
    /// [`Signal::Tick`] values, repainting only on [`UpdateResult::Dirty`] or
    /// when a [`RedrawHandle`] requests it.
    pub fn run<F: FrameSource>(&self, theme: &Theme, mut frames: F) -> io::Result<()> {
        let backend = self.stdout_backend();
        let graphics = FrameGraphics::detected(backend.color_depth());
        self.run_inner(theme, backend, &mut frames, Some(&graphics))
    }

    /// Run with a caller-provided backend, such as
    /// [`HyperlinkBackend`](crate::term::hyperlink::HyperlinkBackend).
    pub fn run_with_backend<F, B>(&self, theme: &Theme, backend: B, mut frames: F) -> io::Result<()>
    where
        F: FrameSource,
        B: Backend<Error = io::Error>,
    {
        self.run_inner(theme, backend, &mut frames, None)
    }

    /// Run a data-driven [`Application`] on the real terminal.
    #[deprecated(since = "0.9.0", note = "use `run(theme, &mut app)` instead")]
    pub fn run_app<A: Application>(&self, theme: &Theme, app: &mut A) -> io::Result<()> {
        self.run(theme, app)
    }

    /// Run a data-driven [`Application`] with a caller-provided backend.
    #[deprecated(
        since = "0.9.0",
        note = "use `run_with_backend(theme, backend, &mut app)` instead"
    )]
    pub fn run_app_with_backend<A, B>(
        &self,
        theme: &Theme,
        backend: B,
        app: &mut A,
    ) -> io::Result<()>
    where
        A: Application,
        B: Backend<Error = io::Error>,
    {
        self.run_with_backend(theme, backend, app)
    }

    /// Run against a caller-owned terminal and event source, with no terminal
    /// lifecycle of the runner's own.
    ///
    /// This is the loop itself, and what [`run`](Self::run) builds on — the
    /// synchronous counterpart to
    /// [`AsyncRunner::run_driven_by`](crate::AsyncRunner::run_driven_by). A host
    /// that already owns its terminal and input can call it directly, and a test
    /// can drive a whole application over a
    /// [`TestBackend`](crate::term::testbackend::TestBackend) with
    /// [`scripted_events`] — no tty, no raw mode, no real clock.
    ///
    /// It enters no [`TerminalSession`], so raw mode, the alternate screen, and
    /// mouse capture are the caller's to arrange. It also performs no graphics
    /// or clipboard I/O, since both target the process's own stdout.
    pub fn run_driven_by<F, B, E, Er>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        mut frames: F,
        mut events: E,
    ) -> Result<(), Er>
    where
        F: FrameSource,
        B: Backend<Error = Er>,
        E: EventSource<Er>,
    {
        let status = self.status.session(false);
        self.drive(
            terminal,
            theme,
            &mut frames,
            &mut events,
            None,
            &status,
            None,
            |_| Ok(()),
        )
    }

    fn run_inner<F, B>(
        &self,
        theme: &Theme,
        backend: B,
        frames: &mut F,
        graphics: Option<&FrameGraphics>,
    ) -> io::Result<()>
    where
        F: FrameSource,
        B: Backend<Error = io::Error>,
    {
        if self.screen_reader.is_active() {
            return self.run_screen_reader(theme, frames);
        }
        let mode = self.config.screen_mode;
        let split = !mode.is_alternate();
        let _session = if let Some(config) = self.session_config {
            TerminalSession::enter_config(config)?
        } else {
            TerminalSession::enter_with(mode)?
        };
        // After the session, so it is switched off before the session restores.
        let _focus = self.focus_reports()?;
        let mut terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: mode.viewport(),
            },
        )?;
        // Declared after the session so cleanup runs first on every exit path,
        // while placements still belong to the screen on which they were made.
        let _graphics_cleanup = graphics.map(FrameGraphicsCleanup);
        // Also after the session: the exit report goes out while the terminal
        // is still the program's.
        let status = self.status.session(true);
        // Subscribe after the session is entered (so the reports reach raw
        // mode, not the shell) and unsubscribe before it is restored.
        let (mut events, _subscription) = self.terminal_events()?;
        // This entry point owns the process's stdout, so it is the one that may
        // emit the image layer and the OSC 52 copy after each frame.
        let result = self.drive(
            &mut terminal,
            theme,
            frames,
            &mut events,
            graphics,
            &status,
            None,
            |copied| {
                if let Some(graphics) = graphics {
                    graphics.finish_frame()?;
                }
                if let Some(text) = copied {
                    let _ = clipboard::write(&mut io::stdout(), &text)?;
                }
                Ok(())
            },
        );

        // Some terminal emulators do not answer the cursor-position query used
        // by `clear`. Session restoration must still succeed and a cosmetic
        // cleanup failure must not turn a completed run into an application
        // error.
        if split {
            let _ = close_footer(&mut terminal);
        } else {
            let _ = terminal.clear();
        }
        result
    }

    /// Screen-reader mode: the same loop over an off-screen terminal, with
    /// each frame's changes spoken to stdout. No graphics and no clipboard
    /// copy — neither means anything as speech.
    fn run_screen_reader<F: FrameSource>(&self, theme: &Theme, frames: &mut F) -> io::Result<()> {
        let _session = TerminalSession::enter_config(screen_reader::session_config())?;
        let _focus = self.focus_reports()?;
        let mut terminal = Terminal::with_options(
            SinkBackend,
            TerminalOptions {
                viewport: crate::term::terminal::Viewport::Fullscreen,
            },
        )?;
        let reader = ScreenReaderSink::new(io::stdout());
        // No program-status report either: it is an escape sequence, and the
        // narrator owns stdout.
        let status = self.status.session(false);
        let result = self.drive(
            &mut terminal,
            theme,
            frames,
            &mut CrosstermEvents,
            None,
            &status,
            Some(&reader),
            |_| Ok(()),
        );
        let finished = reader.finish();
        result.and(finished)
    }

    /// The input source for a real-terminal run, plus the color-scheme
    /// subscription when the runner follows it.
    fn terminal_events(&self) -> io::Result<(TerminalEvents, Option<SchemeSubscription>)> {
        #[cfg(unix)]
        if decodes_input(&self.follow, &self.clipboard, self.config.screen_mode) {
            let events = DecodedEvents::open(self.follow.scheme(), &self.clipboard)?;
            let subscription = if self.follow.decodes_input(self.config.screen_mode) {
                Some(SchemeSubscription::start()?)
            } else {
                None
            };
            return Ok((TerminalEvents::Decoded(events), subscription));
        }
        Ok((TerminalEvents::Crossterm(CrosstermEvents), None))
    }

    /// The loop shared by every entry point: no session, no terminal
    /// construction, no cleanup — those belong to whoever owns the terminal.
    #[allow(clippy::too_many_arguments)]
    fn drive<F, B, E, Er, Finish>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        frames: &mut F,
        events: &mut E,
        graphics: Option<&FrameGraphics>,
        status: &StatusSession<'_>,
        reader: Option<&ScreenReaderSink>,
        mut finish_frame: Finish,
    ) -> Result<(), Er>
    where
        F: FrameSource,
        B: Backend<Error = Er>,
        E: EventSource<Er>,
        Finish: FnMut(Option<String>) -> Result<(), Er>,
    {
        // A screen-reader run never pins a footer: nothing is painted on screen.
        let split = reader.is_none() && !self.config.screen_mode.is_alternate();
        let mut core = RunnerCore::new();
        let mut selection = RunnerSelection::new(reader.is_none() && self.selects_text());
        let mut last_tick = self.clock.now();
        self.hooks.attach(&self.redraw);

        if split {
            // Same order as every later pin: the terminal may already have been
            // resized between its construction and this first frame, and
            // `pin_footer` inserts rows at the geometry the terminal last knew.
            terminal.autoresize()?;
            terminal.set_footer_height(self.footer_height.with(|height| *height))?;
            pin_footer(terminal)?;
        }
        let base_theme = theme;
        let mut current = self.follow.active(base_theme);
        if let RunnerAction::Render(frame) = core.next_action() {
            let copied = draw(
                terminal,
                &current,
                frames,
                frame,
                graphics,
                reader,
                &mut selection,
                &self.hooks,
            )?;
            finish_frame(copied)?;
        }
        status.sync();
        let mut last_frame = self.clock.now();
        let mut redraw_at = None;

        'running: loop {
            // A reported scheme change swaps the theme; every cell's colors
            // change with it, and the redraw request it raised paints them.
            current = self.follow.active(base_theme);
            let theme = &current;
            let now = self.clock.now();
            if self.redraw.take() {
                core.request_redraw();
                schedule_redraw(&mut redraw_at, now);
            }
            if split {
                // A block is rendered and inserted at the width the terminal
                // last knew, so an unobserved resize would publish it at the
                // old one. Learn the size before committing, not after.
                terminal.autoresize()?;
                // Publishing scrolls the terminal and may clear the viewport,
                // so a committed block always makes the footer dirty.
                if terminal.set_footer_height(self.footer_height.with(|height| *height))? {
                    core.request_redraw();
                    schedule_redraw(&mut redraw_at, now);
                }
                if self.scrollback.flush(terminal, theme)? {
                    core.request_redraw();
                    schedule_redraw(&mut redraw_at, now);
                }
            } else if let Some(reader) = reader {
                // Published blocks are spoken whole, once, as they would have
                // been committed above a footer.
                if !self.scrollback.is_empty() {
                    let width = terminal.size()?.width;
                    reader.announce(&self.scrollback.take_documents(width, theme));
                }
            } else {
                self.scrollback.clear();
            }

            if now.saturating_duration_since(last_tick) >= self.config.tick_rate {
                last_tick = now;
                let result = frames.update(Signal::Tick);
                status.sync();
                core.apply(result);
                if core.is_exited() {
                    break;
                }
                if result == UpdateResult::Dirty {
                    schedule_redraw(&mut redraw_at, now);
                }
            }

            if redraw_at.is_some_and(|deadline| deadline <= now) {
                if let RunnerAction::Render(frame) = core.next_action() {
                    if split {
                        terminal.autoresize()?;
                        terminal.set_footer_height(self.footer_height.with(|height| *height))?;
                        pin_footer(terminal)?;
                    }
                    let copied = draw(
                        terminal,
                        theme,
                        frames,
                        frame,
                        graphics,
                        reader,
                        &mut selection,
                        &self.hooks,
                    )?;
                    finish_frame(copied)?;
                    last_frame = self.clock.now();
                }
                status.sync();
                redraw_at = None;
            }

            let elapsed = self.clock.now().saturating_duration_since(last_tick);
            let tick_timeout = self.config.tick_rate.saturating_sub(elapsed);
            let redraw_timeout = redraw_at.map_or(tick_timeout, |deadline| {
                deadline.saturating_duration_since(self.clock.now())
            });
            let mut timeout = tick_timeout.min(redraw_timeout);
            if let Some(deadline) = self.clipboard.deadline() {
                timeout = timeout.min(deadline.saturating_duration_since(Instant::now()));
            }
            // Clipboard requests go out between frames; an answer that needs no
            // reply (offline, busy, timed out) is delivered like an input.
            // So is an input an access bridge holds for the application.
            let polled = match self.clipboard.pump(&mut io::stdout(), Instant::now()) {
                Some(event) => Some(event),
                None => match self.hooks.poll_access() {
                    Some(event) => Some(event),
                    None => events.poll_event(timeout)?,
                },
            };
            if let Some(event) = polled {
                self.hooks.observe(&event);
                if self.hooks.intercept(&event) {
                    core.request_redraw();
                    schedule_redraw(&mut redraw_at, self.clock.now());
                    continue;
                }
                let delivered = event.clone();
                let signal = Signal::Event(event);
                let requires_redraw = signal.requires_redraw();
                if requires_redraw {
                    terminal.invalidate();
                }
                let selection_event = match &signal {
                    Signal::Event(event) => Some(event.clone()),
                    _ => None,
                };
                let result = frames.update(signal);
                status.sync();
                core.apply(result);
                if core.is_exited() {
                    break 'running;
                }
                let inspected = self.hooks.delivered(&delivered, result);
                let selection_changed = selection_event.is_some_and(|event| {
                    selection.handle_event(&event, result, self.clock.as_ref())
                });
                if requires_redraw
                    || result == UpdateResult::Dirty
                    || selection_changed
                    || inspected
                {
                    core.request_redraw();
                    let now = self.clock.now();
                    let deadline = if requires_redraw {
                        resize_redraw_at(last_frame, now)
                    } else {
                        now
                    };
                    schedule_redraw(&mut redraw_at, deadline);
                }
            }
        }

        Ok(())
    }
}

/// Paint one numbered frame from immutable state.
///
/// Emitting the image layer and the OSC 52 copy is deliberately *not* done
/// here: both target the process's own stdout, which only an entry point that
/// owns the terminal may write to. `draw` reports the copied text and lets the
/// caller decide.
#[allow(clippy::too_many_arguments)]
fn draw<F, B, Er>(
    terminal: &mut Terminal<B>,
    theme: &Theme,
    frames: &mut F,
    frame: u64,
    graphics: Option<&FrameGraphics>,
    reader: Option<&ScreenReaderSink>,
    selection: &mut RunnerSelection,
    hooks: &FrameHooks,
) -> Result<Option<String>, Er>
where
    B: Backend<Error = Er>,
    F: FrameSource,
{
    let mut copied = None;
    let mut paint = Duration::ZERO;
    let selection_frame = SelectionFrame::default();
    terminal.draw(|terminal_frame| {
        let area = terminal_frame.area();
        let ctx = graphics.map_or_else(|| RenderCtx::new(theme), |g| g.render_context(theme));
        let started = hooks.begin_frame();
        let bridged = hooks.access_frame(reader.is_some());
        let ctx = match (reader, &bridged) {
            (Some(reader), _) => reader.install(ctx),
            (None, Some(frame)) => ctx.with_access(frame),
            (None, None) => ctx,
        }
        .with_reduced_motion(reader.is_some() || reduced_motion());
        frames.frame(frame, &mut |root| {
            paint_with_context_and_selection(
                terminal_frame.buffer_mut(),
                area,
                &ctx,
                root,
                &[],
                &selection_frame,
            );
        });
        paint = started.elapsed();
        if let Some(reader) = reader {
            hooks.publish(&reader.capture(terminal_frame.buffer_mut()));
        } else if let Some(frame) = &bridged {
            hooks.publish(&frame.document(terminal_frame.buffer_mut()));
        }
        copied = selection.finish_frame(terminal_frame.buffer_mut(), area, theme, &selection_frame);
        // Last, so the inspector sits over the selection highlight too and its
        // own cells never land in copied text.
        hooks.paint(terminal_frame.buffer_mut(), area, theme);
    })?;
    hooks.finish_frame(paint, terminal.last_damage());
    if let Some(graphics) = graphics {
        graphics.observe_screen(terminal.screen_epoch());
    }
    Ok(copied)
}

struct RunnerSelection {
    enabled: bool,
    state: SelectionState,
    pending_copy: bool,
    /// Panel regions from the last painted frame, resolved on the next `Down`.
    regions: Vec<Rect>,
    /// Scrolled-content windows from the last painted frame.
    windows: Vec<ContentWindow>,
    /// A gesture that started in a scrolled view: kept in content rows so it
    /// survives scrolling, keyed by the view's screen rect (stable while the
    /// view scrolls, which is what identifies it from one frame to the next).
    content: Option<(Rect, ContentSelection)>,
}

impl RunnerSelection {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            state: SelectionState::new(),
            pending_copy: false,
            regions: Vec::new(),
            windows: Vec::new(),
            content: None,
        }
    }

    fn handle_event(&mut self, event: &Event, result: UpdateResult, clock: &dyn Clock) -> bool {
        if !self.enabled {
            return false;
        }
        let Event::Mouse(mouse) = event else {
            if matches!(event, Event::Resize { .. }) {
                return self.clear();
            }
            return false;
        };
        if !mouse.plain() {
            return false;
        }

        if matches!(
            mouse.kind,
            crate::MouseKind::ScrollUp
                | crate::MouseKind::ScrollDown
                | crate::MouseKind::ScrollLeft
                | crate::MouseKind::ScrollRight
        ) && result == UpdateResult::Dirty
        {
            // A content-anchored selection is the point of scrolling under
            // it; a screen-space one would now cover different text.
            if self.content.is_some() {
                return false;
            }
            return self.clear();
        }

        let left_gesture = matches!(
            mouse.kind,
            crate::MouseKind::Down(crate::MouseButton::Left)
                | crate::MouseKind::Drag(crate::MouseButton::Left)
                | crate::MouseKind::Up(crate::MouseButton::Left)
        );
        if !left_gesture {
            return false;
        }
        if result != UpdateResult::Clean {
            return self.clear();
        }

        if matches!(mouse.kind, crate::MouseKind::Down(crate::MouseButton::Left)) {
            // A gesture belongs to the panel it starts in, for its whole life.
            let region = crate::mouse::region_at(&self.regions, mouse.column, mouse.row);
            // Inside a scrolled view, anchor to its content. The view wins over
            // panels drawn inside it (a transcript of boxed entries), because
            // only the view's rows stay put as it scrolls.
            let window = self
                .windows
                .iter()
                .rev()
                .find(|window| {
                    window
                        .area
                        .contains(crate::geometry::Position::new(mouse.column, mouse.row))
                })
                .copied();
            if let Some(window) = window {
                let had = self.state.is_active()
                    || self.content.as_ref().is_some_and(|(_, c)| c.is_active());
                self.state.clear();
                // Keep multi-click history only within one scrolled view.
                if self
                    .content
                    .as_ref()
                    .is_none_or(|(area, _)| *area != window.area)
                {
                    self.content = Some((window.area, ContentSelection::new()));
                }
                let (_, content) = self.content.as_mut().expect("set above");
                return content.handle_with_clock(mouse, window, clock) || had;
            }
            let had = self.content.take().is_some_and(|(_, c)| c.is_active());
            self.state.confine(region);
            return self.state.handle_with_clock(mouse, clock) || had;
        }
        if let Some((area, content)) = &mut self.content {
            let Some(window) = self.windows.iter().rev().find(|w| w.area == *area).copied() else {
                return self.clear();
            };
            let changed = content.handle_with_clock(mouse, window, clock);
            if changed && matches!(mouse.kind, crate::MouseKind::Up(crate::MouseButton::Left)) {
                self.pending_copy = true;
            }
            return changed;
        }
        let changed = self.state.handle_with_clock(mouse, clock);
        if changed && matches!(mouse.kind, crate::MouseKind::Up(crate::MouseButton::Left)) {
            self.pending_copy = true;
        }
        changed
    }

    fn finish_frame(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        theme: &Theme,
        frame: &crate::view::SelectionFrame,
    ) -> Option<String> {
        if !self.enabled {
            return None;
        }
        self.regions = frame.take_regions();
        self.windows = frame.take_windows();
        let sources = frame.take_sources();
        if let Some((view_area, content)) = &mut self.content {
            // The scrolled view must still be on screen in the same place; a
            // layout change means the content mapping no longer holds.
            let Some(window) = self
                .windows
                .iter()
                .rev()
                .find(|window| window.area == *view_area)
                .map(|window| window.clip(area))
            else {
                self.clear();
                return None;
            };
            content.resolve(buffer, window);
            content.capture(buffer, window);
            if !content.is_active() {
                self.pending_copy = false;
                return None;
            }
            let copied = if self.pending_copy {
                content.text()
            } else {
                None
            };
            self.pending_copy = false;
            content.paint(buffer, window, theme.selection_style());
            return copied;
        }
        // A confined gesture reads, wraps, and paints inside its panel. The
        // region was recorded by the previous frame, so intersect it with this
        // one: a layout change between the press and this paint must not point
        // the selection at geometry that no longer exists.
        let area = self
            .state
            .region()
            .map(|panel| panel.intersection(area))
            .filter(|panel| panel.width > 0 && panel.height > 0)
            .unwrap_or(area);
        self.state.resolve(buffer, area);
        let Some(range) = self.state.range() else {
            self.pending_copy = false;
            return None;
        };
        let copied = self
            .pending_copy
            .then(|| selected_text_from_sources(buffer, area, range, &sources));
        self.pending_copy = false;
        paint_selection(buffer, area, range, theme.selection_style());
        copied
    }

    fn clear(&mut self) -> bool {
        let changed =
            self.state.is_active() || self.content.as_ref().is_some_and(|(_, c)| c.is_active());
        self.state.clear();
        self.content = None;
        self.pending_copy = false;
        changed
    }
}

#[cfg(test)]
mod tests {
    use crate::term::terminal::Viewport;
    use std::time::Instant;

    use super::*;

    #[derive(Clone, Copy)]
    struct FixedClock(Instant);

    impl Clock for FixedClock {
        fn now(&self) -> Instant {
            self.0
        }
    }

    #[test]
    fn color_depth_override_reaches_the_stdout_backend() {
        use crate::term::capabilities::ColorDepth;
        for depth in [
            ColorDepth::Ansi16,
            ColorDepth::Ansi256,
            ColorDepth::TrueColor,
        ] {
            let runner = Runner::new(RunnerConfig::default()).with_color_depth(depth);
            assert_eq!(runner.stdout_backend().color_depth(), depth);
        }
        // Without an override the environment decides.
        assert_eq!(
            Runner::new(RunnerConfig::default())
                .stdout_backend()
                .color_depth(),
            ColorDepth::from_env()
        );
    }

    #[test]
    fn zero_tick_rate_is_clamped() {
        let runner = Runner::new(RunnerConfig {
            tick_rate: Duration::ZERO,
            ..RunnerConfig::default()
        });
        assert_eq!(runner.config.tick_rate, Duration::from_millis(1));
    }

    #[test]
    fn explicit_clock_drives_the_runner() {
        let now = Instant::now();
        let runner = Runner::with_clock(RunnerConfig::default(), FixedClock(now));
        assert_eq!(runner.clock.now(), now);
    }

    #[test]
    fn resize_redraws_are_limited_to_one_frame_interval() {
        let last_frame = Instant::now();
        let during_frame = last_frame + Duration::from_millis(4);
        let after_frame = last_frame + Duration::from_millis(20);

        assert_eq!(
            resize_redraw_at(last_frame, during_frame),
            last_frame + RESIZE_FRAME_INTERVAL
        );
        assert_eq!(resize_redraw_at(last_frame, after_frame), after_frame);
    }

    #[test]
    fn finishing_a_graphics_frame_emits_and_clears_placements() {
        let graphics = FrameGraphics::new(ImageSupport::Kitty);
        let data = crate::term::image::ImageData::from_rgba(1, 1, vec![1, 2, 3, 255]).unwrap();
        graphics.layer.record(
            crate::geometry::Rect::new(2, 3, 4, 5),
            data,
            graphics.support,
        );
        let mut output = Vec::new();

        graphics.finish_frame_to(&mut output).unwrap();

        assert!(!output.is_empty());
        assert!(graphics.layer.is_empty());
    }

    #[test]
    fn kitty_images_are_sent_once_and_put_back_after_the_screen_is_disturbed() {
        use crate::components::Image;
        use crate::term::testbackend::TestBackend;
        use crate::view::element;

        let graphics = FrameGraphics::new(ImageSupport::Kitty);
        let data = crate::term::image::ImageData::from_rgba(1, 1, vec![1, 2, 3, 255]).unwrap();
        let mut state = ();
        let mut frames = from_fn(
            &mut state,
            |(), _| element(Image::new(data.clone(), 4, 2)),
            |(), _: Signal| UpdateResult::Clean,
        );
        let mut terminal = Terminal::new(TestBackend::new(10, 4)).unwrap();
        let mut selection = RunnerSelection::new(false);
        let theme = Theme::default();
        let mut frame = |terminal: &mut Terminal<TestBackend>, n| {
            draw::<_, _, Infallible>(
                terminal,
                &theme,
                &mut frames,
                n,
                Some(&graphics),
                None,
                &mut selection,
                &FrameHooks::default(),
            )
            .unwrap();
            let mut output = Vec::new();
            graphics.finish_frame_to(&mut output).unwrap();
            String::from_utf8(output).unwrap()
        };

        let first = frame(&mut terminal, 0);
        assert_eq!(first.matches("a=t,").count(), 1, "{first:?}");
        assert!(
            frame(&mut terminal, 1).is_empty(),
            "an unchanged frame re-sent the image"
        );

        // A resize (or any clear) may have erased the placement.
        terminal.invalidate();
        let after = frame(&mut terminal, 2);
        assert_eq!(after.matches("a=t,").count(), 1, "{after:?}");
        assert!(after.contains("a=p,"), "{after:?}");
        assert!(frame(&mut terminal, 3).is_empty());
    }

    #[test]
    fn runner_core_is_deterministic_and_runtime_free() {
        let mut core = RunnerCore::new();
        assert_eq!(core.next_action(), RunnerAction::Render(0));
        assert_eq!(core.next_action(), RunnerAction::Wait);
        core.apply(UpdateResult::Dirty);
        assert_eq!(core.next_action(), RunnerAction::Render(1));
        core.apply(UpdateResult::Consumed);
        assert_eq!(core.next_action(), RunnerAction::Wait);
        core.apply(UpdateResult::Exit);
        assert_eq!(core.next_action(), RunnerAction::Exit);
    }

    #[test]
    fn default_selection_highlights_and_returns_dragged_text() {
        let clock = FixedClock(Instant::now());
        let mut selection = RunnerSelection::new(true);
        let mut buffer =
            crate::testing::render(&Text::raw("hello world"), 11, 1, &Theme::default());
        let area = buffer.area;
        let down = crate::Mouse::at(crate::MouseKind::Down(crate::MouseButton::Left), 0, 0);
        let drag = crate::Mouse::at(crate::MouseKind::Drag(crate::MouseButton::Left), 4, 0);
        let up = crate::Mouse::at(crate::MouseKind::Up(crate::MouseButton::Left), 4, 0);

        assert!(!selection.handle_event(&Event::Mouse(down), UpdateResult::Clean, &clock));
        assert!(selection.handle_event(&Event::Mouse(drag), UpdateResult::Clean, &clock));
        assert!(selection.handle_event(&Event::Mouse(up), UpdateResult::Clean, &clock));

        let copied = selection.finish_frame(
            &mut buffer,
            area,
            &Theme::default(),
            &crate::view::SelectionFrame::default(),
        );
        assert_eq!(copied.as_deref(), Some("hello"));
        for column in 0..=4 {
            assert_eq!(buffer[(column, 0)].bg, Theme::default().selection_bg);
        }
    }

    #[test]
    fn multi_click_selection_only_copies_on_release() {
        let clock = FixedClock(Instant::now());
        let mut selection = RunnerSelection::new(true);
        let theme = Theme::default();
        let area = Rect::new(0, 0, 13, 1);
        for kind in [
            crate::MouseKind::Down(crate::MouseButton::Left),
            crate::MouseKind::Up(crate::MouseButton::Left),
            crate::MouseKind::Down(crate::MouseButton::Left),
        ] {
            selection.handle_event(
                &Event::Mouse(crate::Mouse::at(kind, 5, 0)),
                UpdateResult::Clean,
                &clock,
            );
            let mut buffer = crate::testing::render(&Text::raw("one two three"), 13, 1, &theme);
            assert!(
                selection
                    .finish_frame(
                        &mut buffer,
                        area,
                        &theme,
                        &crate::view::SelectionFrame::default()
                    )
                    .is_none()
            );
        }
        selection.handle_event(
            &Event::Mouse(crate::Mouse::at(
                crate::MouseKind::Up(crate::MouseButton::Left),
                10,
                0,
            )),
            UpdateResult::Clean,
            &clock,
        );
        let mut buffer = crate::testing::render(&Text::raw("one two three"), 13, 1, &theme);
        assert_eq!(
            selection
                .finish_frame(
                    &mut buffer,
                    area,
                    &theme,
                    &crate::view::SelectionFrame::default()
                )
                .as_deref(),
            Some("two three")
        );
    }

    #[test]
    fn footer_height_handle_repaints_after_a_clean_update() {
        let runner = Runner::new(RunnerConfig {
            screen_mode: ScreenMode::split_footer(2),
            ..RunnerConfig::default()
        });
        let height = runner.footer_height();
        let mut terminal = Terminal::with_options(
            TestBackend::new(12, 8),
            TerminalOptions {
                viewport: Viewport::Inline(2),
            },
        )
        .unwrap();
        let frames = std::cell::Cell::new(0);
        let mut state = ();
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _| {
                        frames.set(frames.get() + 1);
                        element(Text::raw("footer"))
                    },
                    |(), signal| match signal {
                        Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Key(_)) => {
                            height.set(4);
                            UpdateResult::Clean
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Char('+')), key_event(KeyCode::Esc)]),
            )
            .unwrap();
        assert_eq!(terminal.viewport(), Viewport::Inline(4));
        assert_eq!(frames.get(), 2);
    }

    #[derive(Clone, Default)]
    struct SharedOut(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for SharedOut {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_screen_reader_run_speaks_changes_and_published_blocks_only() {
        let runner = Runner::new(RunnerConfig {
            screen_mode: ScreenMode::split_footer(2),
            ..RunnerConfig::default()
        });
        let scrollback = runner.scrollback();
        let mut terminal = Terminal::with_options(
            TestBackend::new(20, 4),
            TerminalOptions {
                viewport: Viewport::Fullscreen,
            },
        )
        .unwrap();
        let out = SharedOut::default();
        let reader = ScreenReaderSink::new(out.clone());
        let status = runner.status.session(false);
        let mut count = 0u32;
        runner
            .drive(
                &mut terminal,
                &Theme::default(),
                &mut from_fn(
                    &mut count,
                    |count, _| element(Text::raw(format!("count {count}"))),
                    |count, signal| match signal {
                        Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Key(_)) => {
                            *count += 1;
                            scrollback.write_lines(vec![crate::text::Line::from("published")]);
                            UpdateResult::Dirty
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                &mut scripted_events([
                    key_event(KeyCode::Char('+')),
                    key_event(KeyCode::Char('+')),
                    key_event(KeyCode::Esc),
                ]),
                None,
                &status,
                Some(&reader),
                |_: Option<String>| Ok::<(), std::convert::Infallible>(()),
            )
            .unwrap();
        reader.finish().unwrap();
        // A published block is spoken before the frame that follows it, the
        // order a split footer commits them in.
        let spoken = String::from_utf8(out.0.borrow().clone()).unwrap();
        assert_eq!(
            spoken,
            "count 0\r\npublished\r\ncount 1\r\npublished\r\ncount 2\r\n"
        );
    }

    /// Records what a runner hands an access bridge, and holds one input.
    #[derive(Default)]
    struct RecordingBridge {
        attached: std::sync::atomic::AtomicBool,
        documents: std::sync::Mutex<Vec<String>>,
        focus: std::sync::Mutex<Vec<bool>>,
        pending: std::sync::Mutex<Vec<Event>>,
    }

    impl crate::access::AccessBridge for RecordingBridge {
        fn attach(&self, _redraw: RedrawHandle) {
            self.attached
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }

        fn frame(&self, document: &crate::access::Document) {
            self.documents.lock().unwrap().push(document.to_string());
        }

        fn terminal_focus(&self, focused: bool) {
            self.focus.lock().unwrap().push(focused);
        }

        fn poll_event(&self) -> Option<Event> {
            self.pending.lock().unwrap().pop()
        }
    }

    #[test]
    fn an_access_bridge_sees_every_frame_focus_report_and_injects_input() {
        let bridge = Arc::new(RecordingBridge::default());
        bridge
            .pending
            .lock()
            .unwrap()
            .push(key_event(KeyCode::Char('+')));
        let runner = Runner::new(RunnerConfig::default()).with_access_bridge(bridge.clone());
        let mut terminal = Terminal::with_options(
            TestBackend::new(20, 2),
            TerminalOptions {
                viewport: Viewport::Fullscreen,
            },
        )
        .unwrap();
        // (count, focus events the application saw)
        let mut state = (0u32, Vec::new());
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(count, _), _| {
                        element(
                            crate::access::Semantic::new(Text::raw(format!("[{count}]")))
                                .role(crate::access::Role::Button)
                                .label(format!("Count {count}")),
                        )
                    },
                    |(count, seen), signal| match signal {
                        Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Key(_)) => {
                            *count += 1;
                            UpdateResult::Dirty
                        }
                        Signal::Event(event @ (Event::FocusGained | Event::FocusLost)) => {
                            seen.push(event);
                            UpdateResult::Clean
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([
                    Event::FocusLost,
                    Event::FocusGained,
                    key_event(KeyCode::Esc),
                ]),
            )
            .unwrap();
        assert!(bridge.attached.load(std::sync::atomic::Ordering::Relaxed));
        // The injected key arrived before any terminal input and was painted.
        assert_eq!(
            *bridge.documents.lock().unwrap(),
            ["Count 0, button", "Count 1, button"]
        );
        assert_eq!(*bridge.focus.lock().unwrap(), [false, true]);
        // The application still gets the focus reports.
        assert_eq!(state.1, [Event::FocusLost, Event::FocusGained]);
    }

    /// Two bordered panels side by side, each with its own text.
    struct TwoPanels;

    impl crate::View for TwoPanels {
        fn measure(&self, available: crate::Size, _ctx: &crate::RenderCtx) -> crate::Size {
            available
        }

        fn render(&self, _area: Rect, surface: &mut crate::Surface, ctx: &crate::RenderCtx) {
            for (rect, label) in [
                (Rect::new(0, 0, 10, 3), "alpha"),
                (Rect::new(10, 0, 10, 3), "bravo"),
            ] {
                let panel = crate::components::Boxed::new(crate::element(Text::raw(label)));
                let mut child = surface.child(rect);
                crate::View::render(&panel, rect, &mut child, ctx);
            }
        }
    }

    fn paint_panels(selection: &mut RunnerSelection, theme: &Theme) -> (Buffer, Option<String>) {
        let area = Rect::new(0, 0, 20, 3);
        let mut buffer = Buffer::empty(area);
        let frame = crate::view::SelectionFrame::default();
        crate::host::paint_with_context_and_selection(
            &mut buffer,
            area,
            &crate::RenderCtx::new(theme),
            &TwoPanels,
            &[],
            &frame,
        );
        let copied = selection.finish_frame(&mut buffer, area, theme, &frame);
        (buffer, copied)
    }

    #[test]
    fn selection_stays_inside_the_panel_it_started_in() {
        let clock = FixedClock(Instant::now());
        let theme = Theme::default();
        let mut selection = RunnerSelection::new(true);
        // A first frame publishes the panels' regions.
        paint_panels(&mut selection, &theme);

        // Press inside the left panel, drag deep into the right one.
        for mouse in [
            crate::Mouse::at(crate::MouseKind::Down(crate::MouseButton::Left), 2, 1),
            crate::Mouse::at(crate::MouseKind::Drag(crate::MouseButton::Left), 16, 1),
            crate::Mouse::at(crate::MouseKind::Up(crate::MouseButton::Left), 16, 1),
        ] {
            selection.handle_event(&Event::Mouse(mouse), UpdateResult::Clean, &clock);
        }

        let (buffer, copied) = paint_panels(&mut selection, &theme);
        assert_eq!(copied.as_deref(), Some("alpha"));
        for column in 2..8 {
            assert_eq!(
                buffer[(column, 1)].bg,
                theme.selection_bg,
                "left panel cell {column} is selected"
            );
        }
        for column in 8..20 {
            assert_ne!(
                buffer[(column, 1)].bg,
                theme.selection_bg,
                "cell {column} outside the panel is untouched"
            );
        }
    }

    fn paint_log(
        selection: &mut RunnerSelection,
        theme: &Theme,
        offset: usize,
    ) -> (Buffer, Option<String>) {
        let area = Rect::new(0, 0, 12, 3);
        let mut buffer = Buffer::empty(area);
        let frame = crate::view::SelectionFrame::default();
        let lines = (0..30)
            .map(|index| crate::text::Line::from(format!("entry {index:02}")))
            .collect();
        let mut state = crate::components::ScrollState::new();
        state.set_offset(offset);
        let log = crate::components::Scroll::new(lines, &state);
        crate::host::paint_with_context_and_selection(
            &mut buffer,
            area,
            &crate::RenderCtx::new(theme),
            &log,
            &[],
            &frame,
        );
        let copied = selection.finish_frame(&mut buffer, area, theme, &frame);
        (buffer, copied)
    }

    #[test]
    fn selection_in_a_scrolled_view_survives_scrolling_and_spans_screens() {
        let clock = FixedClock(Instant::now());
        let theme = Theme::default();
        let mut selection = RunnerSelection::new(true);
        paint_log(&mut selection, &theme, 0);

        let left = |kind| crate::Mouse::at(kind, 0, 0);
        let down = crate::MouseKind::Down(crate::MouseButton::Left);
        let drag = crate::MouseKind::Drag(crate::MouseButton::Left);
        let up = crate::MouseKind::Up(crate::MouseButton::Left);
        // Press on "entry 01" (screen row 1, column 6) and drag down a row.
        let mut press = left(down);
        (press.column, press.row) = (6, 1);
        selection.handle_event(&Event::Mouse(press), UpdateResult::Clean, &clock);
        let mut moved = left(drag);
        (moved.column, moved.row) = (7, 2);
        selection.handle_event(&Event::Mouse(moved), UpdateResult::Clean, &clock);
        let (buffer, _) = paint_log(&mut selection, &theme, 0);
        assert_eq!(buffer[(6, 1)].bg, theme.selection_bg);

        // The app scrolls the log ten rows; the selection is kept, not cleared.
        let wheel = crate::Mouse::at(crate::MouseKind::ScrollDown, 4, 1);
        assert!(!selection.handle_event(&Event::Mouse(wheel), UpdateResult::Dirty, &clock));
        let (buffer, _) = paint_log(&mut selection, &theme, 10);
        // Content rows 1..=2 are off screen now, so nothing on screen is painted.
        for row in 0..3 {
            for column in 0..12 {
                assert_ne!(buffer[(column, row)].bg, theme.selection_bg);
            }
        }

        // Releasing on "entry 11" extends the same selection across screens.
        let mut release = left(up);
        (release.column, release.row) = (7, 1);
        selection.handle_event(&Event::Mouse(release), UpdateResult::Clean, &clock);
        let (buffer, copied) = paint_log(&mut selection, &theme, 10);
        assert_eq!(buffer[(0, 0)].bg, theme.selection_bg, "pinned to the top");
        assert_eq!(buffer[(7, 1)].bg, theme.selection_bg);
        assert_ne!(buffer[(8, 1)].bg, theme.selection_bg);
        // Rows 3..=9 were never on screen while selected, so they copy empty.
        assert_eq!(
            copied.as_deref(),
            Some("01\nentry 02\n\n\n\n\n\n\n\nentry 10\nentry 11")
        );

        // Scrolling back shows the start of the selection where it was made.
        let (buffer, _) = paint_log(&mut selection, &theme, 0);
        assert_eq!(buffer[(6, 1)].bg, theme.selection_bg);
        assert_ne!(buffer[(5, 1)].bg, theme.selection_bg);
    }

    #[test]
    fn selection_outside_every_panel_still_spans_the_screen() {
        let clock = FixedClock(Instant::now());
        let theme = Theme::default();
        let mut selection = RunnerSelection::new(true);
        paint_panels(&mut selection, &theme);

        // Row 0 is the panels' borders — no region covers it.
        for mouse in [
            crate::Mouse::at(crate::MouseKind::Down(crate::MouseButton::Left), 1, 0),
            crate::Mouse::at(crate::MouseKind::Drag(crate::MouseButton::Left), 15, 0),
            crate::Mouse::at(crate::MouseKind::Up(crate::MouseButton::Left), 15, 0),
        ] {
            selection.handle_event(&Event::Mouse(mouse), UpdateResult::Clean, &clock);
        }

        assert!(selection.state.region().is_none());
        let (buffer, _) = paint_panels(&mut selection, &theme);
        assert_eq!(buffer[(15, 0)].bg, theme.selection_bg);
    }

    #[test]
    fn consumed_mouse_gesture_is_not_selected() {
        let clock = FixedClock(Instant::now());
        let mut selection = RunnerSelection::new(true);
        let down = crate::Mouse::at(crate::MouseKind::Down(crate::MouseButton::Left), 0, 0);
        let drag = crate::Mouse::at(crate::MouseKind::Drag(crate::MouseButton::Left), 4, 0);

        assert!(!selection.handle_event(&Event::Mouse(down), UpdateResult::Consumed, &clock,));
        assert!(!selection.handle_event(&Event::Mouse(drag), UpdateResult::Consumed, &clock,));
        assert!(selection.state.range().is_none());
    }

    #[test]
    fn the_default_config_owns_the_alternate_screen() {
        assert_eq!(RunnerConfig::default().screen_mode, ScreenMode::Alternate);
    }

    #[test]
    fn text_selection_follows_capture_and_can_be_disabled() {
        assert!(!Runner::new(RunnerConfig::default()).selects_text());
        assert!(
            Runner::new(RunnerConfig {
                screen_mode: ScreenMode::Alternate.with_mouse_capture(),
                ..RunnerConfig::default()
            })
            .selects_text()
        );
        assert!(
            !Runner::new(RunnerConfig {
                screen_mode: ScreenMode::split_footer(3),
                ..RunnerConfig::default()
            })
            .selects_text()
        );
        assert!(
            !Runner::new(RunnerConfig::default())
                .with_text_selection(false)
                .selects_text()
        );
        assert!(
            !Runner::new(RunnerConfig::default())
                .with_session_config(crate::TerminalSessionConfig {
                    mouse_capture: crate::MouseCapture::Disabled,
                    ..crate::TerminalSessionConfig::default()
                })
                .selects_text()
        );
    }

    #[test]
    fn the_scrollback_handle_shares_one_queue() {
        let runner = Runner::new(RunnerConfig {
            screen_mode: ScreenMode::split_footer(4),
            ..RunnerConfig::default()
        });
        let handle = runner.scrollback();
        assert!(handle.is_empty());
        handle.write(|_width| crate::element(Text::raw("queued")));
        assert!(
            !runner.scrollback().is_empty(),
            "every handle sees the same queue"
        );
    }

    // ---- End-to-end loop coverage, via `run_driven_by`. ----
    //
    // Before this boundary existed the synchronous loop had no test at all: every
    // entry point reached crossterm and a real terminal, so only its pieces
    // (`RunnerCore`, the clock, `RunnerSelection`) could be exercised. These
    // drive the whole thing over a `TestBackend`.

    use crate::term::testbackend::TestBackend;

    use crate::components::Text;
    use crate::event::KeyCode;
    use crate::view::element;

    /// Paints its whole area in the active theme's background.
    struct Backdrop;

    impl crate::View for Backdrop {
        fn measure(&self, available: crate::Size, _ctx: &crate::RenderCtx) -> crate::Size {
            available
        }

        fn render(&self, _area: Rect, surface: &mut crate::Surface, ctx: &crate::RenderCtx) {
            surface.fill(crate::ui::Style::default().bg(ctx.theme.background));
        }
    }

    #[test]
    fn a_reported_color_scheme_repaints_with_the_matching_theme() {
        use crate::style::Color;
        let base = Theme::default();
        let light = Theme {
            background: Color::Rgb(250, 250, 250),
            ..base
        };
        let dark = Theme {
            background: Color::Rgb(10, 10, 10),
            ..base
        };
        let runner = Runner::new(RunnerConfig::default()).follow_color_scheme(light, dark);
        let scheme = runner.color_scheme();
        assert_eq!(scheme.with(|s| *s), None);
        let mut terminal = terminal(4, 1);
        let mut state = ();
        runner
            .run_driven_by(
                &mut terminal,
                &base,
                from_fn(
                    &mut state,
                    |(), _| element(Backdrop),
                    |(), signal| match signal {
                        Signal::Event(Event::Key(key)) => match key.code {
                            KeyCode::Char('d') => {
                                scheme.set(Some(ColorScheme::Dark));
                                UpdateResult::Clean
                            }
                            KeyCode::Char('l') => {
                                scheme.set(Some(ColorScheme::Light));
                                UpdateResult::Clean
                            }
                            _ => UpdateResult::Exit,
                        },
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([
                    key_event(KeyCode::Char('d')),
                    key_event(KeyCode::Char('l')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .unwrap();
        // The last report wins, and it reached the screen without the
        // application returning Dirty.
        assert_eq!(terminal.backend().buffer()[(0, 0)].bg, light.background);
    }

    #[test]
    fn scheme_reports_are_only_decoded_on_the_alternate_screen() {
        let follow = SchemeFollow::new(RedrawHandle::default());
        assert!(!follow.decodes_input(ScreenMode::Alternate));
        let mut follow = follow;
        follow.enable(Theme::default(), Theme::default());
        assert!(follow.decodes_input(ScreenMode::Alternate));
        assert!(!follow.decodes_input(ScreenMode::split_footer(2)));
    }

    #[test]
    fn scheme_follow_keeps_the_base_theme_until_a_report() {
        use crate::style::Color;
        let base = Theme::default();
        let light = Theme {
            background: Color::Rgb(250, 250, 250),
            ..base
        };
        let mut follow = SchemeFollow::new(RedrawHandle::default());
        assert_eq!(follow.active(&base), base);
        follow.scheme().set(Some(ColorScheme::Light));
        // Not enabled: a report alone changes nothing.
        assert_eq!(follow.active(&base), base);
        follow.enable(light, base);
        assert_eq!(follow.active(&base), light);
    }

    fn key_event(code: KeyCode) -> Event {
        Event::Key(crate::event::Key::new(code))
    }

    fn terminal(width: u16, height: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(width, height)).expect("test terminal")
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(crate::buffer::Cell::symbol)
            .collect()
    }

    /// A quiet runner: the tick timer is far enough out that only scripted
    /// events drive these tests.
    fn quiet_runner() -> Runner {
        Runner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        })
    }

    #[test]
    fn the_initial_frame_paints_before_any_event() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _frame| element(Text::raw("ready")),
                    |(), signal| match signal {
                        Signal::Event(Event::Key(_)) => UpdateResult::Exit,
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Esc)]),
            )
            .expect("run");

        assert!(
            buffer_text(&terminal).contains("ready"),
            "a frame is painted before the first signal: {:?}",
            buffer_text(&terminal)
        );
    }

    #[test]
    fn events_drive_state_and_exit_ends_the_run() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let mut count = 0u32;

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut count,
                    |count, _frame| element(Text::raw(format!("n={count}"))),
                    |count, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Key(_)) => {
                            *count += 1;
                            UpdateResult::Dirty
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([
                    key_event(KeyCode::Char('a')),
                    key_event(KeyCode::Char('a')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .expect("run");

        assert_eq!(count, 2, "both keys counted, Esc exited");
        assert!(buffer_text(&terminal).contains("n=2"));
    }

    #[test]
    fn clean_updates_neither_rebuild_nor_repaint() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let views = std::cell::Cell::new(0usize);
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _frame| {
                        views.set(views.get() + 1);
                        element(Text::raw("idle"))
                    },
                    |(), signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Char('a')), key_event(KeyCode::Esc)]),
            )
            .expect("run");

        assert_eq!(views.get(), 1, "only the initial frame was built");
    }

    /// The borrowed boundary over the synchronous loop: no clone into an owned tree.
    struct Notes {
        title: String,
        hits: Vec<char>,
    }

    struct NotesView<'app> {
        title: &'app str,
        hits: &'app [char],
    }

    impl View for NotesView<'_> {
        fn measure(&self, available: crate::Size, _ctx: &RenderCtx) -> crate::Size {
            crate::Size::new(available.width, 1.min(available.height))
        }

        fn render(&self, area: Rect, surface: &mut crate::Surface, ctx: &RenderCtx) {
            let line = format!("{}:{}", self.title, self.hits.iter().collect::<String>());
            surface.set_string(area.x, area.y, &line, ctx.theme.text_style());
        }
    }

    impl Application for Notes {
        fn update(&mut self, signal: Signal) -> UpdateResult {
            match signal {
                Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => UpdateResult::Exit,
                Signal::Event(Event::Key(crate::event::Key {
                    code: KeyCode::Char(c),
                    ..
                })) => {
                    self.hits.push(c);
                    UpdateResult::Dirty
                }
                _ => UpdateResult::Clean,
            }
        }

        fn view(&self, _frame: u64) -> ScopedElement<'_> {
            element(NotesView {
                title: &self.title,
                hits: &self.hits,
            })
        }
    }

    #[test]
    fn an_application_paints_a_borrowed_view() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let mut app = Notes {
            title: "n".into(),
            hits: Vec::new(),
        };

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                &mut app,
                scripted_events([
                    key_event(KeyCode::Char('a')),
                    key_event(KeyCode::Char('b')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .expect("run");

        assert_eq!(app.hits, vec!['a', 'b']);
        assert!(
            buffer_text(&terminal).contains("n:ab"),
            "the frame borrows application data: {:?}",
            buffer_text(&terminal)
        );
    }

    #[test]
    fn a_redraw_request_repaints_without_an_event() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let redraw = runner.redraw_handle();
        let value = std::cell::Cell::new(0u32);
        let views = std::cell::Cell::new(0usize);
        let mut state = ();

        // A background producer's write, landing before the loop starts: the
        // handle is a flag, so when it is set does not matter, only that the
        // loop notices it without an event of its own.
        value.set(41);
        redraw.request();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _frame| {
                        views.set(views.get() + 1);
                        element(Text::raw(format!("v={}", value.get())))
                    },
                    |(), signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Esc)]),
            )
            .expect("run");

        assert_eq!(views.get(), 2, "initial frame plus the requested repaint");
        assert!(buffer_text(&terminal).contains("v=41"));
    }

    /// A script that goes quiet for one round between events, the way a real
    /// terminal is quiet between keystrokes.
    ///
    /// [`scripted_events`] delivers back-to-back, which is what a test usually
    /// wants; a repaint the loop *defers* needs an idle gap to land in, and
    /// waiting out the loop's own timeout is what creates one. Implementing
    /// [`EventSource`] for that is the intended escape hatch.
    struct QuietBetween<I> {
        events: I,
        idle_next: bool,
    }

    impl<I: Iterator<Item = Event>, Er> EventSource<Er> for QuietBetween<I> {
        fn poll_event(&mut self, timeout: Duration) -> Result<Option<Event>, Er> {
            if self.idle_next {
                self.idle_next = false;
                std::thread::sleep(timeout);
                return Ok(None);
            }
            match self.events.next() {
                Some(event) => {
                    self.idle_next = true;
                    Ok(Some(event))
                }
                None => {
                    std::thread::sleep(timeout);
                    Ok(None)
                }
            }
        }
    }

    #[test]
    fn a_resize_repaints_even_when_the_update_stays_clean() {
        let runner = quiet_runner();
        let mut terminal = terminal(12, 1);
        let views = std::cell::Cell::new(0usize);
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _frame| {
                        views.set(views.get() + 1);
                        element(Text::raw("sized"))
                    },
                    |(), signal| match signal {
                        Signal::Event(Event::Key(_)) => UpdateResult::Exit,
                        // Deliberately clean: layout must still be repainted.
                        _ => UpdateResult::Clean,
                    },
                ),
                // The idle round after the resize waits out exactly the loop's
                // own redraw deadline, so the deferred frame lands before the
                // quit key regardless of how loaded the machine is.
                QuietBetween {
                    events: [
                        Event::Resize {
                            width: 12,
                            height: 1,
                        },
                        key_event(KeyCode::Esc),
                    ]
                    .into_iter(),
                    idle_next: false,
                },
            )
            .expect("run");

        assert_eq!(
            views.get(),
            2,
            "the initial frame plus one forced by the resize, despite a clean update"
        );
    }

    #[test]
    fn a_split_footer_publishes_above_the_pinned_footer() {
        use crate::geometry::Position;

        let runner = Runner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            screen_mode: ScreenMode::split_footer(2),
        });
        let scrollback = runner.scrollback();
        let mut backend = TestBackend::new(12, 6);
        backend
            .set_cursor_position(Position::new(0, 0))
            .expect("place cursor");
        let mut terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: runner.config.screen_mode.viewport(),
            },
        )
        .expect("inline terminal");
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut state,
                    |(), _frame| {
                        element(Text::new(vec![
                            crate::text::Line::from("FOOTER"),
                            crate::text::Line::from("FOOTER"),
                        ]))
                    },
                    |(), signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Char('q') => {
                            UpdateResult::Exit
                        }
                        Signal::Event(_) => {
                            scrollback.write(|_width| element(Text::raw("published")));
                            UpdateResult::Dirty
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Char('a')), key_event(KeyCode::Char('q'))]),
            )
            .expect("run");

        let buffer = terminal.backend().buffer();
        let lines: Vec<String> = (0..6)
            .map(|y| crate::tests::support::row(buffer, y))
            .collect();
        assert_eq!(
            &lines[3..],
            &["published", "FOOTER", "FOOTER"],
            "the block sits directly above the repainted footer: {lines:?}"
        );
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn an_attached_inspector_owns_its_chord_logs_events_and_paints_last() {
        use crate::devtools::{Inspector, InspectorMode};

        let inspector = Inspector::new();
        let runner = quiet_runner().with_inspector(inspector.clone());
        let mut terminal = terminal(80, 20);
        let mut seen = Vec::new();
        let alt_i = Event::Key(crate::event::Key {
            code: KeyCode::Char('i'),
            ctrl: false,
            alt: true,
            shift: false,
        });

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut seen,
                    |_, _frame| element(Text::raw("app")),
                    |seen, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(event) => {
                            seen.push(event);
                            UpdateResult::Clean
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([
                    alt_i.clone(),
                    key_event(KeyCode::Char('x')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .expect("run");

        assert_eq!(
            seen,
            vec![key_event(KeyCode::Char('x'))],
            "the toggle chord never reaches the application"
        );
        assert_eq!(inspector.mode(), InspectorMode::Panel);
        let screen = buffer_text(&terminal);
        assert!(screen.contains("app"), "the application still paints");
        assert!(screen.contains("inspector"), "the panel paints over it");
        // A clean update still repaints while the panel is open, so the log
        // shows the event that was just delivered.
        assert!(screen.contains("x clean"), "{screen}");
        let stats = inspector.last_frame();
        assert!(stats.frames >= 2, "every frame is recorded: {stats:?}");
        assert!(
            stats.damage > 0,
            "opening the panel changed cells: {stats:?}"
        );
    }

    /// A `Write` the test keeps a handle to after the runner owns a clone.
    #[derive(Clone, Default)]
    struct SharedBytes(Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for SharedBytes {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SharedBytes {
        fn sequences(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .split("\x1b]")
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.trim_end_matches("\x1b\\")
                        .trim_end_matches('\x07')
                        .to_string()
                })
                .collect()
        }
    }

    /// `w` reports working, `d` done, `c` cancels, Esc exits — each update
    /// returning `Clean`, so no report depends on a repaint.
    fn run_status_script(runner: Runner, keys: &[KeyCode]) -> Vec<String> {
        use crate::term::program_status::State;

        let out = SharedBytes::default();
        let runner = runner.with_status_output(out.clone());
        let status = runner.program_status();
        let mut terminal = terminal(8, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), signal| {
                        let Signal::Event(Event::Key(key)) = signal else {
                            return UpdateResult::Clean;
                        };
                        let job = Report::new(State::Working).app("job").title("Job");
                        match key.code {
                            KeyCode::Char('w') => status.set(Some(job)),
                            KeyCode::Char('d') => status.set(Some(Report::new(State::Done))),
                            KeyCode::Char('c') => status.set(Some(job.cancelled())),
                            KeyCode::Esc => return UpdateResult::Exit,
                            _ => {}
                        }
                        UpdateResult::Clean
                    },
                ),
                scripted_events(keys.iter().map(|code| key_event(*code))),
            )
            .expect("run");
        out.sequences()
    }

    #[test]
    fn program_status_reports_changes_and_clears_working_on_exit() {
        let sent = run_status_script(
            quiet_runner(),
            &[KeyCode::Char('w'), KeyCode::Char('w'), KeyCode::Esc],
        );
        assert_eq!(
            sent,
            ["7501;state=working:app=job:title=Sm9i", "7501;state=clear"],
            "one report per change, and working is cleared on exit"
        );
    }

    #[test]
    fn program_status_leaves_done_for_the_user() {
        let sent = run_status_script(
            quiet_runner(),
            &[KeyCode::Char('w'), KeyCode::Char('d'), KeyCode::Esc],
        );
        assert_eq!(
            sent,
            ["7501;state=working:app=job:title=Sm9i", "7501;state=done"]
        );
    }

    #[test]
    fn program_status_cancel_reports_idle_and_keeps_it() {
        let sent = run_status_script(
            quiet_runner(),
            &[KeyCode::Char('w'), KeyCode::Char('c'), KeyCode::Esc],
        );
        assert_eq!(
            sent,
            [
                "7501;state=working:app=job:title=Sm9i",
                "7501;state=idle:app=job:title=Sm9i"
            ]
        );
    }

    #[test]
    fn program_status_set_before_the_run_is_reported_first() {
        let runner = quiet_runner();
        runner.program_status().set(Some(Report::new(
            crate::term::program_status::State::Blocked,
        )));
        let sent = run_status_script(runner, &[KeyCode::Esc]);
        assert_eq!(sent, ["7501;state=blocked", "7501;state=clear"]);
    }

    #[test]
    fn program_status_can_mirror_native_progress() {
        let sent = run_status_script(
            quiet_runner().with_native_progress(true),
            &[KeyCode::Char('w'), KeyCode::Char('d'), KeyCode::Esc],
        );
        assert_eq!(
            sent,
            [
                "7501;state=working:app=job:title=Sm9i",
                "9;4;3;0",
                "7501;state=done",
                "9;4;0;0"
            ]
        );
    }

    #[test]
    fn program_status_is_silent_without_an_output_in_driven_runs() {
        // No output configured and `run_driven_by` owns no stdout: setting a
        // status must not panic or write anywhere.
        let runner = quiet_runner();
        runner.program_status().set(Some(Report::new(
            crate::term::program_status::State::Working,
        )));
        let mut terminal = terminal(4, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), _signal| UpdateResult::Exit,
                ),
                scripted_events([key_event(KeyCode::Esc)]),
            )
            .expect("run");
    }

    #[test]
    fn program_status_adapts_to_terminal_support() {
        let support =
            crate::term::program_status::StatusSupport::parse(b"\x1b]7501;?:states=idle\x1b\\")
                .unwrap();
        let sent = run_status_script(
            quiet_runner().with_status_support(support),
            &[KeyCode::Char('w'), KeyCode::Esc],
        );
        assert_eq!(
            sent,
            ["7501;state=idle:app=job:title=Sm9i"],
            "working went out as idle, which the exit rule leaves alone"
        );
    }

    #[test]
    fn task_status_reports_child_records() {
        use crate::term::program_status::{State, StatusTask};

        let out = SharedBytes::default();
        let runner = quiet_runner().with_status_output(out.clone());
        let tasks = runner.task_status();
        let mut terminal = terminal(8, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), signal| {
                        let Signal::Event(Event::Key(key)) = signal else {
                            return UpdateResult::Clean;
                        };
                        match key.code {
                            KeyCode::Char('s') => tasks.set(vec![
                                StatusTask::new(
                                    "agent 1",
                                    Report::new(State::Working).title("Plan"),
                                )
                                .child(StatusTask::new(
                                    "search",
                                    Report::new(State::Blocked).title("Search"),
                                )),
                                StatusTask::new("agent 2", Report::new(State::Done).title("Done")),
                            ]),
                            KeyCode::Char('t') => tasks.set(vec![StatusTask::new(
                                "agent 1",
                                Report::new(State::Working).title("Plan"),
                            )]),
                            _ => return UpdateResult::Exit,
                        }
                        UpdateResult::Clean
                    },
                ),
                scripted_events([
                    key_event(KeyCode::Char('s')),
                    key_event(KeyCode::Char('t')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .expect("run");
        assert_eq!(
            out.sequences(),
            [
                "7501;state=working:id=agent-1:title=UGxhbg==",
                "7501;state=blocked:id=agent-1/search:title=U2VhcmNo",
                "7501;state=done:id=agent-2:title=RG9uZQ==",
                "7501;state=clear:id=agent-1/search",
                "7501;state=clear:id=agent-2",
                "7501;state=clear:id=agent-1",
            ],
            "changes only, vanished tasks cleared, live tasks cleared on exit"
        );
    }

    #[test]
    fn window_title_is_set_on_change_and_restored_on_exit() {
        let out = SharedBytes::default();
        let runner = quiet_runner().with_status_output(out.clone());
        let title = runner.window_title();
        let mut terminal = terminal(8, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), signal| match signal {
                        Signal::Event(Event::Key(key)) => match key.code {
                            KeyCode::Char(c) => {
                                title.set(Some(format!("job {c}")));
                                UpdateResult::Clean
                            }
                            _ => UpdateResult::Exit,
                        },
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([
                    key_event(KeyCode::Char('a')),
                    key_event(KeyCode::Char('a')),
                    key_event(KeyCode::Char('b')),
                    key_event(KeyCode::Esc),
                ]),
            )
            .expect("run");
        let bytes = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            bytes, "\x1b[22;0t\x1b]2;job a\x1b\\\x1b]2;job b\x1b\\\x1b[23;0t",
            "saved once, set on change, restored on exit"
        );
    }

    #[test]
    fn notifications_are_sent_through_the_chosen_protocol() {
        use crate::term::attention::{Notification, Protocol};

        let out = SharedBytes::default();
        let runner = quiet_runner()
            .with_status_output(out.clone())
            .with_notify_protocol(Some(Protocol::Osc777));
        let notes = runner.notifications();
        let mut terminal = terminal(8, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), signal| match signal {
                        Signal::Event(Event::Key(key)) if key.code == KeyCode::Enter => {
                            notes.send(Notification::new("Build").body("done"));
                            // A second one inside the interval waits; the run
                            // ends before it is due, so it is never sent.
                            notes.send(Notification::new("Later"));
                            UpdateResult::Clean
                        }
                        Signal::Event(Event::Key(_)) => UpdateResult::Exit,
                        _ => UpdateResult::Clean,
                    },
                ),
                scripted_events([key_event(KeyCode::Enter), key_event(KeyCode::Esc)]),
            )
            .expect("run");
        assert_eq!(out.sequences(), ["777;notify;Build;done"]);
    }

    #[test]
    fn notifications_are_dropped_without_a_protocol() {
        use crate::term::attention::Notification;

        let out = SharedBytes::default();
        let runner = quiet_runner()
            .with_status_output(out.clone())
            .with_notify_protocol(None);
        runner.notifications().send(Notification::new("x"));
        let mut terminal = terminal(4, 1);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    |(), _signal| UpdateResult::Exit,
                ),
                scripted_events([key_event(KeyCode::Esc)]),
            )
            .expect("run");
        assert!(out.sequences().is_empty());
    }
}
