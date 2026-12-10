//! An asynchronous full-screen runner (`feature = "async"`).
//!
//! [`AsyncRunner`] ties tuika's public host primitives — [`TerminalSession`],
//! [`paint`], [`translate_event`] — to crossterm's async
//! [`EventStream`] and a tick timer in a single
//! `tokio::select!` loop. An application that already has a Tokio runtime (it is
//! doing network or disk I/O) gets lifecycle, redraw scheduling, and event
//! translation in one place, and its data becomes a plain local value the loop
//! owns — no `spawn_blocking`, no shared `RwLock`/`Notify`/stop flag bolted onto
//! the synchronous [`Runner`](crate::Runner) just to feed it.
//!
//! The loop pulls every frame and update decision from one
//! [`AsyncFrameSource`]: either `&mut app` for an [`AsyncApplication`], or
//! [`async_from_fn`] over a state value and a pair of closures. In the closure
//! form `view` builds the frame from `&state` while `update` mutates
//! `&mut state` and may `.await`; state is an argument rather than a capture
//! because a closure cannot hold `&state` and `&mut state` at once.
//!
//! ```no_run
//! use std::time::Duration;
//! use tuika::prelude::*;
//!
//! # async fn fetch_stats() -> std::io::Result<u64> { Ok(0) }
//! // Call from inside your own `#[tokio::main]` (or any Tokio runtime).
//! async fn dashboard() -> std::io::Result<()> {
//!     let runner = AsyncRunner::new(RunnerConfig {
//!         tick_rate: Duration::from_secs(2),
//!         ..RunnerConfig::default()
//!     });
//!     let mut requests = 0u64;
//!
//!     runner
//!         .run(
//!             &Theme::default(),
//!             async_from_fn(
//!                 &mut requests,
//!                 |requests, _frame| element(Text::raw(format!("requests: {requests}"))),
//!                 async |requests, signal| match signal {
//!                     // Poll on every tick and on `r`; both may await.
//!                     Signal::Tick => {
//!                         *requests = fetch_stats().await.unwrap_or(*requests);
//!                         UpdateResult::Dirty
//!                     }
//!                     Signal::Event(Event::Key(k)) if k.plain() => match k.code {
//!                         KeyCode::Char('q') | KeyCode::Esc => UpdateResult::Exit,
//!                         KeyCode::Char('r') => {
//!                             *requests = fetch_stats().await.unwrap_or(*requests);
//!                             UpdateResult::Dirty
//!                         }
//!                         _ => UpdateResult::Clean,
//!                     },
//!                     _ => UpdateResult::Clean,
//!                 },
//!             ),
//!         )
//!         .await
//! }
//! ```

use std::convert::Infallible;
use std::io::{self, Write};
use std::time::Duration;

use super::stream::{self, Stream};
use crate::term::backend::CrosstermBackend;
use crate::term::terminal::{Terminal, TerminalOptions};
use crate::term::traits::Backend;
use crossterm::event::EventStream;
use tokio::time::{Instant as TokioInstant, MissedTickBehavior, interval, sleep_until};

#[cfg(unix)]
use super::DecodedEvents;
use super::screen_reader::{self, ScreenReaderSink, SinkBackend};
use super::status::{RunnerStatus, StatusSession};
use super::{ClipboardHandle, SchemeFollow, SchemeSubscription};
use super::{
    FrameGraphics, FrameGraphicsCleanup, PaintRoot, RESIZE_FRAME_INTERVAL, RunnerAction,
    RunnerCore, RunnerSelection, Signal,
};
use crate::host::paint_with_context_and_selection;
use crate::live::RedrawHandle;
use crate::screen::{Scrollback, close_footer, pin_footer};
use crate::term::color_scheme::ColorScheme;
use crate::term::program_status::Report;
use crate::view::{ScopedElement, SelectionFrame};
use crate::{
    Element, Event, RenderCtx, RunnerConfig, SystemClock, TerminalSession, Theme, UpdateResult,
    translate_event,
};

/// The signal type an [`AsyncRunner`] delivers when it also listens to a typed
/// application message stream.
#[deprecated(since = "0.9.0", note = "use `Signal<M>`, which now carries messages")]
pub type AsyncSignal<M> = Signal<M>;

/// A data-driven asynchronous terminal application.
///
/// The asynchronous counterpart to [`Application`](crate::runner::Application),
/// with the same contract: the runner mutably borrows the application to deliver
/// a signal, then immutably borrows it to build the next frame, so a frame can
/// read application data directly instead of cloning it into an owned
/// [`Element`] or sharing it through `Rc<RefCell<_>>`. Only `update` may
/// `.await`; rendering stays pure and synchronous.
///
/// `M` is the application-message type, and defaults to the uninhabited
/// [`Infallible`] — so an application that consumes a message stream is this
/// same trait at `AsyncApplication<MyMessage>`, not a different one.
///
/// ```no_run
/// use tuika::prelude::*;
///
/// struct Counter {
///     hits: Vec<String>,
/// }
///
/// impl AsyncApplication for Counter {
///     async fn update(&mut self, signal: Signal) -> UpdateResult {
///         match signal {
///             Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => UpdateResult::Exit,
///             Signal::Event(Event::Key(_)) => {
///                 self.hits.push("hit".into());
///                 UpdateResult::Dirty
///             }
///             _ => UpdateResult::Clean,
///         }
///     }
///
///     // The frame borrows `self.hits` — no clone, no `'static` bound.
///     fn view(&self, _frame: u64) -> ScopedElement<'_> {
///         element(Text::raw(format!("{} hits", self.hits.len())))
///     }
/// }
/// ```
pub trait AsyncApplication<M = Infallible> {
    /// Update application state in response to a signal, possibly awaiting.
    fn update(&mut self, signal: Signal<M>) -> impl Future<Output = UpdateResult>;

    /// Build the ephemeral view tree for one numbered frame.
    fn view(&self, frame: u64) -> ScopedElement<'_>;
}

/// What an [`AsyncRunner`] pulls frames and update decisions from.
///
/// The asynchronous [`FrameSource`](crate::runner::FrameSource): `&mut app` for
/// an [`AsyncApplication`], or [`async_from_fn`] for the closure form.
/// Implement [`AsyncApplication`] rather than this trait.
pub trait AsyncFrameSource<M = Infallible> {
    /// Deliver one signal, possibly awaiting.
    fn update(&mut self, signal: Signal<M>) -> impl Future<Output = UpdateResult>;

    /// Build one numbered frame and hand its root to `paint`.
    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>);
}

impl<M, A: AsyncApplication<M>> AsyncFrameSource<M> for &mut A {
    async fn update(&mut self, signal: Signal<M>) -> UpdateResult {
        AsyncApplication::update(*self, signal).await
    }

    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>) {
        paint(AsyncApplication::view(*self, frame).as_ref());
    }
}

/// An [`AsyncFrameSource`] built from a state value and a pair of closures.
///
/// Returned by [`async_from_fn`].
pub struct AsyncFromFn<'state, S, V, U> {
    state: &'state mut S,
    view: V,
    update: U,
}

/// Build an [`AsyncFrameSource`] from `state` and closures over it.
///
/// The asynchronous [`from_fn`](crate::runner::from_fn): `view` stays a
/// synchronous `FnMut` returning an owned [`Element`], while `update` may
/// `.await`.
pub fn async_from_fn<S, V, U, M>(state: &mut S, view: V, update: U) -> AsyncFromFn<'_, S, V, U>
where
    V: FnMut(&S, u64) -> Element,
    U: AsyncFnMut(&mut S, Signal<M>) -> UpdateResult,
{
    AsyncFromFn {
        state,
        view,
        update,
    }
}

impl<M, S, V, U> AsyncFrameSource<M> for AsyncFromFn<'_, S, V, U>
where
    V: FnMut(&S, u64) -> Element,
    U: AsyncFnMut(&mut S, Signal<M>) -> UpdateResult,
{
    async fn update(&mut self, signal: Signal<M>) -> UpdateResult {
        (self.update)(&mut *self.state, signal).await
    }

    fn frame(&mut self, frame: u64, paint: PaintRoot<'_>) {
        paint((self.view)(self.state, frame).as_ref());
    }
}

/// An asynchronous Crossterm event and rendering loop.
///
/// See the [module documentation](crate::runner) for the full picture,
/// including how the `run*` names are composed from the loop's axes. Construct
/// one with a [`RunnerConfig`], then pick a method by what you are departing
/// from the default on: `_app` for an [`AsyncApplication`] whose frame borrows
/// itself instead of a view closure returning an owned tree,
/// `_with_backend` for a caller-supplied backend (such as
/// [`HyperlinkBackend`](crate::term::hyperlink::HyperlinkBackend)),
/// `_with_events` for a caller-owned terminal *and* event stream (tests and
/// hosts that own the terminal lifecycle), and `_with_messages` /
/// `_and_messages` to select over a typed application stream as well.
pub struct AsyncRunner {
    config: RunnerConfig,
    redraw: RedrawHandle,
    footer_height: crate::live::Live<u16>,
    scrollback: Scrollback,
    session_config: Option<crate::TerminalSessionConfig>,
    text_selection: bool,
    hooks: super::hooks::FrameHooks,
    color_depth: Option<crate::term::capabilities::ColorDepth>,
    status: RunnerStatus,
    screen_reader: crate::access::ScreenReader,
    follow: SchemeFollow,
    clipboard: ClipboardHandle,
    focus_reporting: bool,
}

impl AsyncRunner {
    /// Create a runner without touching the terminal.
    pub fn new(mut config: RunnerConfig) -> Self {
        // A zero interval would busy-spin the `select!` even when the app has no
        // events or updates. Enforce the same scheduling floor the synchronous
        // `Runner` does.
        config.tick_rate = config.tick_rate.max(Duration::from_millis(1));
        let redraw = RedrawHandle::default();
        let footer_height = crate::live::Live::with_redraw(
            config.screen_mode.footer_height().unwrap_or(1),
            redraw.clone(),
        );
        let follow = SchemeFollow::new(redraw.clone());
        Self {
            config,
            status: RunnerStatus::new(redraw.clone()),
            redraw,
            footer_height,
            scrollback: Scrollback::new(),
            session_config: None,
            text_selection: true,
            hooks: super::hooks::FrameHooks::default(),
            color_depth: None,
            screen_reader: crate::access::ScreenReader::default(),
            follow,
            clipboard: ClipboardHandle::default(),
            focus_reporting: false,
        }
    }

    /// Report terminal focus to the application, exactly as
    /// [`Runner::with_focus_reporting`](crate::Runner::with_focus_reporting)
    /// documents.
    pub fn with_focus_reporting(mut self, enabled: bool) -> Self {
        self.focus_reporting = enabled;
        self
    }

    /// Publish every frame through an accessibility bridge, exactly as
    /// [`Runner::with_access_bridge`](crate::Runner::with_access_bridge)
    /// documents.
    pub fn with_access_bridge(
        mut self,
        bridge: std::sync::Arc<dyn crate::access::AccessBridge>,
    ) -> Self {
        self.hooks.access = Some(super::hooks::Bridge(bridge));
        self
    }

    fn focus_reports(
        &self,
    ) -> io::Result<Option<crate::term::attention::FocusReporting<io::Stdout>>> {
        if self.focus_reporting || self.hooks.wants_focus_reports() {
            crate::term::attention::FocusReporting::enable(io::stdout()).map(Some)
        } else {
            Ok(None)
        }
    }

    /// A handle for reading the clipboard from inside the running app, exactly
    /// as [`Runner::clipboard_handle`](crate::Runner::clipboard_handle)
    /// documents. Input is then read by tuika's decoder on a background
    /// thread instead of crossterm's `EventStream`.
    pub fn clipboard_handle(&self) -> ClipboardHandle {
        self.clipboard.mark_wanted();
        self.clipboard.clone()
    }

    /// Attach a devtools [`Inspector`](crate::devtools::Inspector), exactly as
    /// [`Runner::with_inspector`](crate::Runner::with_inspector) does.
    #[cfg(feature = "devtools")]
    #[cfg_attr(docsrs, doc(cfg(feature = "devtools")))]
    pub fn with_inspector(mut self, inspector: crate::devtools::Inspector) -> Self {
        self.hooks.inspector = Some(inspector);
        self
    }

    /// Switch between `light` and `dark` as the terminal's color scheme
    /// changes, while the app runs — the counterpart to
    /// [`Runner::follow_color_scheme`](crate::Runner::follow_color_scheme),
    /// which documents the behavior (including why reports are only followed
    /// in [`ScreenMode::Alternate`](crate::screen::ScreenMode::Alternate)).
    /// Input is then read by tuika's decoder on a background thread instead of
    /// crossterm's `EventStream`.
    pub fn follow_color_scheme(mut self, light: Theme, dark: Theme) -> Self {
        self.follow.enable(light, dark);
        self
    }

    /// The color scheme the terminal last reported, `None` until it reports
    /// one. Setting it wakes the runner and repaints with the matching theme.
    pub fn color_scheme(&self) -> crate::live::Live<Option<ColorScheme>> {
        self.follow.scheme()
    }

    /// Terminal input for a real-terminal run: crossterm's `EventStream`, or
    /// tuika's decoder while following the color scheme.
    fn terminal_events(&self) -> io::Result<(TerminalStream, Option<SchemeSubscription>)> {
        #[cfg(unix)]
        if super::decodes_input(&self.follow, &self.clipboard, self.config.screen_mode) {
            let events = DecodedEvents::open(self.follow.scheme(), &self.clipboard)?;
            let subscription = if self.follow.decodes_input(self.config.screen_mode) {
                Some(SchemeSubscription::start()?)
            } else {
                None
            };
            return Ok((
                TerminalStream::Decoded(DecodedStream::spawn(events)),
                subscription,
            ));
        }
        let events = stream::filter_map(EventStream::new(), crossterm_event as fn(_) -> _);
        Ok((TerminalStream::Crossterm(events), None))
    }

    /// Requested split-footer height. Calling `set` on this shared value wakes
    /// the runner and applies the latest height before publishing or painting.
    /// Rendered heights clamp to at least one row; alternate-screen mode ignores it.
    pub fn footer_height(&self) -> crate::live::Live<u16> {
        self.footer_height.clone()
    }

    /// Return a handle that background producers can use to request redraws.
    ///
    /// The counterpart to [`Runner::redraw_handle`](crate::Runner::redraw_handle),
    /// so a [`Live`](crate::live::Live) value works the same on either runner —
    /// here it wakes the parked `select!` rather than waiting for the next tick.
    ///
    /// A request says only *the next frame is stale*, and requests coalesce: the
    /// handle is a flag, so a burst produces one repaint. That is the right
    /// primitive when the producer owns data the view re-reads each frame. When
    /// each arrival instead needs `update` to decide something — mutate specific
    /// state, open a dialog, exit — send it as a message and let the runner
    /// deliver it: see [`run_with_messages`](Self::run_with_messages).
    pub fn redraw_handle(&self) -> RedrawHandle {
        self.redraw.clone()
    }

    /// The program's status, reported to the terminal as OSC 7501. Setting it
    /// wakes the parked loop. Same contract as
    /// [`Runner::program_status`](crate::Runner::program_status): reports only
    /// on change, clears only `working`/`blocked` on exit, and
    /// [`Report::cancelled`] for a cancel.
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

    /// Also drive OSC 9;4 from [`program_status`](Self::program_status). See
    /// [`Runner::with_native_progress`](crate::Runner::with_native_progress).
    pub fn with_native_progress(mut self, enabled: bool) -> Self {
        self.status.set_native_progress(enabled);
        self
    }

    /// Send status reports to `output` instead of stdout, including from
    /// [`run_driven_by`](Self::run_driven_by), which otherwise writes none.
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

    /// Override terminal lifecycle policy while retaining the async loop.
    pub fn with_session_config(mut self, config: crate::TerminalSessionConfig) -> Self {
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
    /// See [`Runner::with_screen_reader`](crate::Runner::with_screen_reader).
    pub fn with_screen_reader(mut self, screen_reader: crate::access::ScreenReader) -> Self {
        self.screen_reader = screen_reader;
        self
    }

    fn selects_text(&self) -> bool {
        self.text_selection
            && self.session_config.map_or_else(
                || self.config.screen_mode.captures_mouse(),
                crate::TerminalSessionConfig::captures_mouse,
            )
    }

    /// Return a handle for publishing content above a
    /// [`ScreenMode::SplitFooter`](crate::ScreenMode::SplitFooter) — see
    /// [`Scrollback`]. Blocks queued while running in
    /// [`ScreenMode::Alternate`](crate::ScreenMode::Alternate) are discarded,
    /// since there is no scrollback of the host's to write into.
    pub fn scrollback(&self) -> Scrollback {
        self.scrollback.clone()
    }

    /// Run on the real terminal until the frame source returns
    /// [`UpdateResult::Exit`].
    ///
    /// `frames` is either `&mut app` for an [`AsyncApplication`] or
    /// [`async_from_fn`] over a state value and closures. Enters a
    /// [`TerminalSession`] (restored on return, including on error or panic) and
    /// reads input from crossterm's async [`EventStream`].
    pub async fn run<F: AsyncFrameSource>(&self, theme: &Theme, frames: F) -> io::Result<()> {
        self.run_with_messages(theme, frames, no_messages()).await
    }

    /// Run on the real terminal, waking on values from the host's own program
    /// as well as on input.
    ///
    /// # When to use this
    ///
    /// Ask one question: **does `update` need to decide something about each
    /// arrival, or does the frame just need to re-read the newest value?**
    ///
    /// - *Re-read* — the producer owns a value the view reads every frame (a
    ///   gauge, a cached snapshot). Keep it in a [`Live`](crate::live::Live)
    ///   and mark the frame stale with [`redraw_handle`](Self::redraw_handle).
    /// - *Decide* — reach for this. Each item becomes one
    ///   [`Signal::Message`] and one `update` call, so it can mutate specific
    ///   state, open a dialog, or return [`UpdateResult::Exit`].
    ///
    /// The sharp difference: **redraw requests coalesce, messages do not.** A
    /// [`RedrawHandle`] is a flag, so five requests between frames make one
    /// repaint. Every message gets its own `update`, which is what lets each
    /// arrival mean something different.
    ///
    /// Typical producers:
    ///
    /// - a child process's stdout, where each line appends to a transcript and
    ///   some lines also change state
    /// - a model or agent token stream, where tokens feed a
    ///   [`MarkdownState`](crate::components::markdown::MarkdownState) and a
    ///   final `Done` re-enables input
    /// - a websocket or SSE feed — CI results, prices, chat
    /// - a worker reporting `Progress` / `Failed` / `Finished`, the last of
    ///   which may end the run
    /// - another task asking the UI to do something ("open settings", "quit"),
    ///   which is otherwise faked with a synthetic key event
    ///
    /// Do *not* use it to poll on a schedule; that is what [`Signal::Tick`] is
    /// for.
    ///
    /// # Mechanics
    ///
    /// The producer sends through any [`Stream`](futures_core::Stream) — a
    /// `tokio_stream` wrapper, a `futures` channel, anything implementing the
    /// trait — so no shared mutable
    /// state, synthetic terminal events, or short polling interval is needed.
    /// The frame source is the one [`run`](Self::run) takes, at `M` instead of
    /// the default [`Infallible`]. A completed message stream disables only
    /// that input — ticks and terminal events continue, so a finite producer
    /// does not end the UI. A stream error ends the run and is propagated after
    /// terminal cleanup.
    ///
    /// ```no_run
    /// # use tuika::prelude::*;
    /// # use tokio_stream::wrappers::ReceiverStream;
    /// # struct Tail { lines: Vec<String>, failed: bool }
    /// impl AsyncApplication<String> for Tail {
    ///     async fn update(&mut self, signal: Signal<String>) -> UpdateResult {
    ///         match signal {
    ///             // Every line is seen, and one of them means more than "repaint".
    ///             Signal::Message(line) => {
    ///                 self.failed |= line.starts_with("error:");
    ///                 self.lines.push(line);
    ///                 UpdateResult::Dirty
    ///             }
    ///             Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => UpdateResult::Exit,
    ///             _ => UpdateResult::Clean,
    ///         }
    ///     }
    ///
    ///     fn view(&self, _frame: u64) -> ScopedElement<'_> {
    ///         element(Text::raw(format!("{} lines", self.lines.len())))
    ///     }
    /// }
    ///
    /// # async fn run(runner: AsyncRunner, mut app: Tail,
    /// #     rx: tokio::sync::mpsc::Receiver<std::io::Result<String>>) -> std::io::Result<()> {
    /// runner
    ///     .run_with_messages(&Theme::default(), &mut app, ReceiverStream::new(rx))
    ///     .await
    /// # }
    /// ```
    pub async fn run_with_messages<M, F, MS>(
        &self,
        theme: &Theme,
        mut frames: F,
        messages: MS,
    ) -> io::Result<()>
    where
        F: AsyncFrameSource<M>,
        MS: Stream<Item = io::Result<M>> + Unpin,
    {
        if self.screen_reader.is_active() {
            return self.run_screen_reader(theme, &mut frames, messages).await;
        }
        let graphics = FrameGraphics::detected(self.stdout_backend().color_depth());
        let mode = self.config.screen_mode;
        let _session = if let Some(config) = self.session_config {
            TerminalSession::enter_config(config)?
        } else {
            TerminalSession::enter_with(mode)?
        };
        let _focus = self.focus_reports()?;
        let mut terminal = Terminal::with_options(
            self.stdout_backend(),
            TerminalOptions {
                viewport: mode.viewport(),
            },
        )?;
        let _graphics_cleanup = FrameGraphicsCleanup(&graphics);
        let status = self.status.session(true);
        let (events, _subscription) = self.terminal_events()?;
        let result = self
            .run_inner(
                &mut terminal,
                theme,
                &mut frames,
                events,
                messages,
                Some(&graphics),
                &status,
                None,
                |copied| {
                    graphics.finish_frame()?;
                    if let Some(text) = copied {
                        let _ = crate::term::clipboard::write(&mut io::stdout(), text)?;
                    }
                    Ok(())
                },
            )
            .await;

        // Some terminal emulators do not answer the cursor-position query used
        // by `clear`; a cosmetic cleanup failure must not turn a completed run
        // into an application error. (Session restoration is the `_session`
        // guard's job and happens regardless.) A split footer gives its rows
        // back instead — the scrollback above it is the user's.
        if mode.is_alternate() {
            let _ = terminal.clear();
        } else {
            let _ = close_footer(&mut terminal);
        }
        result
    }

    /// Run with a caller-provided backend, such as
    /// [`HyperlinkBackend`](crate::term::hyperlink::HyperlinkBackend). Otherwise
    /// identical to [`run`](Self::run): it owns the [`TerminalSession`] and the
    /// [`EventStream`].
    pub async fn run_with_backend<F, B>(
        &self,
        theme: &Theme,
        backend: B,
        mut frames: F,
    ) -> io::Result<()>
    where
        F: AsyncFrameSource,
        B: Backend<Error = io::Error>,
    {
        if self.screen_reader.is_active() {
            return self
                .run_screen_reader(theme, &mut frames, no_messages())
                .await;
        }
        let mode = self.config.screen_mode;
        let _session = if let Some(config) = self.session_config {
            TerminalSession::enter_config(config)?
        } else {
            TerminalSession::enter_with(mode)?
        };
        let _focus = self.focus_reports()?;
        let mut terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: mode.viewport(),
            },
        )?;
        let status = self.status.session(true);
        let (events, _subscription) = self.terminal_events()?;
        let result = self
            .run_inner(
                &mut terminal,
                theme,
                &mut frames,
                events,
                no_messages(),
                None,
                &status,
                None,
                |_| Ok(()),
            )
            .await;
        if mode.is_alternate() {
            let _ = terminal.clear();
        } else {
            let _ = close_footer(&mut terminal);
        }
        result
    }

    /// Run against a caller-owned terminal and input streams, with no terminal
    /// lifecycle of the runner's own.
    ///
    /// This is the loop itself, and what [`run`](Self::run) builds on. The boundary
    /// tests drive it against a
    /// [`TestBackend`](crate::term::testbackend::TestBackend) with scripted
    /// streams; hosts that already own their terminal and event source (or want
    /// a non-crossterm one) can call it directly. Pass [`no_messages`] when
    /// there is no application stream.
    ///
    /// The backend error and both stream errors share one type `Er`, which is
    /// the run's error type: for the real terminal that is [`io::Error`], but
    /// leaving it generic lets an infallible backend
    /// ([`TestBackend`](crate::term::testbackend::TestBackend), whose error is
    /// [`Infallible`]) pair with infallible streams.
    ///
    /// `events` yields already-translated tuika [`Event`]s. An `Err` item from
    /// either stream ends the run by propagating out; `None` (a finite stream
    /// running dry) stops that source but leaves the tick timer running, so the
    /// loop still exits only on [`UpdateResult::Exit`].
    pub async fn run_driven_by<M, F, B, E, MS, Er>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        mut frames: F,
        events: E,
        messages: MS,
    ) -> Result<(), Er>
    where
        F: AsyncFrameSource<M>,
        B: Backend<Error = Er>,
        E: Stream<Item = Result<Event, Er>> + Unpin,
        MS: Stream<Item = Result<M, Er>> + Unpin,
    {
        let status = self.status.session(false);
        self.run_inner(
            terminal,
            theme,
            &mut frames,
            events,
            messages,
            None,
            &status,
            None,
            |_| Ok(()),
        )
        .await
    }

    /// Screen-reader mode: the same loop over an off-screen terminal, with
    /// each frame's changes spoken to stdout. See the synchronous runner's
    /// counterpart.
    async fn run_screen_reader<M, F, MS>(
        &self,
        theme: &Theme,
        frames: &mut F,
        messages: MS,
    ) -> io::Result<()>
    where
        F: AsyncFrameSource<M>,
        MS: Stream<Item = io::Result<M>> + Unpin,
    {
        let _session = TerminalSession::enter_config(screen_reader::session_config())?;
        let _focus = self.focus_reports()?;
        let mut terminal = Terminal::with_options(
            SinkBackend,
            TerminalOptions {
                viewport: crate::term::terminal::Viewport::Fullscreen,
            },
        )?;
        let events = stream::filter_map(EventStream::new(), |result| match result {
            Ok(raw) => translate_event(raw).map(Ok),
            Err(error) => Some(Err(error)),
        });
        let reader = ScreenReaderSink::new(io::stdout());
        // No program-status report either: it is an escape sequence, and the
        // narrator owns stdout.
        let status = self.status.session(false);
        let result = self
            .run_inner(
                &mut terminal,
                theme,
                frames,
                events,
                messages,
                None,
                &status,
                Some(&reader),
                |_| Ok(()),
            )
            .await;
        let finished = reader.finish();
        result.and(finished)
    }

    /// Run with caller-owned terminal and event stream.
    #[deprecated(
        since = "0.9.0",
        note = "use `run_driven_by(terminal, theme, async_from_fn(state, view, update), events, no_messages())`"
    )]
    pub async fn run_with_events<S, B, V, U, E, Er>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        state: &mut S,
        events: E,
        view: V,
        update: U,
    ) -> Result<(), Er>
    where
        B: Backend<Error = Er>,
        E: Stream<Item = Result<Event, Er>> + Unpin,
        V: FnMut(&S, u64) -> Element,
        U: AsyncFnMut(&mut S, Signal) -> UpdateResult,
    {
        self.run_driven_by(
            terminal,
            theme,
            async_from_fn(state, view, update),
            events,
            no_messages(),
        )
        .await
    }

    /// Run with caller-owned terminal, terminal-event stream, and typed
    /// application-message stream.
    #[deprecated(
        since = "0.9.0",
        note = "use `run_driven_by(terminal, theme, async_from_fn(state, view, update), events, messages)`"
    )]
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_events_and_messages<S, M, B, V, U, E, MS, Er>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        state: &mut S,
        events: E,
        messages: MS,
        view: V,
        update: U,
    ) -> Result<(), Er>
    where
        B: Backend<Error = Er>,
        E: Stream<Item = Result<Event, Er>> + Unpin,
        MS: Stream<Item = Result<M, Er>> + Unpin,
        V: FnMut(&S, u64) -> Element,
        U: AsyncFnMut(&mut S, Signal<M>) -> UpdateResult,
    {
        self.run_driven_by(
            terminal,
            theme,
            async_from_fn(state, view, update),
            events,
            messages,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_inner<M, S, B, E, MS, Er, Finish>(
        &self,
        terminal: &mut Terminal<B>,
        theme: &Theme,
        frames: &mut S,
        mut events: E,
        mut messages: MS,
        graphics: Option<&FrameGraphics>,
        status: &StatusSession<'_>,
        reader: Option<&ScreenReaderSink>,
        mut finish_frame: Finish,
    ) -> Result<(), Er>
    where
        S: AsyncFrameSource<M>,
        B: Backend<Error = Er>,
        E: Stream<Item = Result<Event, Er>> + Unpin,
        MS: Stream<Item = Result<M, Er>> + Unpin,
        Finish: FnMut(Option<&str>) -> Result<(), Er>,
    {
        let base_theme = theme;
        let mut events_done = false;
        let mut messages_done = false;
        let mut core = RunnerCore::new();
        let mut selection = RunnerSelection::new(reader.is_none() && self.selects_text());
        // A screen-reader run never pins a footer: nothing is painted on screen.
        let split = reader.is_none() && !self.config.screen_mode.is_alternate();
        let mut ticker = interval(self.config.tick_rate);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.hooks.attach(&self.redraw);

        if split {
            // Same order as every later pin: the terminal may already have been
            // resized between its construction and this first frame, and
            // `pin_footer` inserts rows at the geometry the terminal last knew.
            terminal.autoresize()?;
            terminal.set_footer_height(self.footer_height.with(|height| *height))?;
            pin_footer(terminal)?;
        }
        if let RunnerAction::Render(frame) = core.next_action() {
            let copied = draw(
                terminal,
                &self.follow.active(base_theme),
                frames,
                frame,
                graphics,
                reader,
                &mut selection,
                &self.hooks,
            )?;
            finish_frame(copied.as_deref())?;
        }
        status.sync();
        let mut last_frame = TokioInstant::now();
        let mut redraw_at = None;

        loop {
            enum Wake<M> {
                Tick,
                Event(Event),
                Message(M),
                /// A scheduled repaint deadline came due.
                Redraw,
                /// A background producer asked for one through a
                /// [`RedrawHandle`].
                Requested,
            }

            let deadline = redraw_at.unwrap_or_else(TokioInstant::now);
            // Clipboard requests go out between frames; an answer that needs no
            // reply (offline, busy, timed out) is delivered like an input. A
            // stalled read is expired here, so on the next tick at the latest.
            let answered = self
                .clipboard
                .pump(&mut io::stdout(), std::time::Instant::now());
            // So is an input an access bridge holds for the application; the
            // bridge wakes the `select!` through the redraw handle.
            let wake = if let Some(event) = answered.or_else(|| self.hooks.poll_access()) {
                Wake::Event(event)
            } else {
                tokio::select! {
                _ = sleep_until(deadline), if redraw_at.is_some() => Wake::Redraw,
                () = self.redraw.requested() => Wake::Requested,
                _ = ticker.tick() => Wake::Tick,
                item = stream::next(&mut events), if !events_done => match item {
                    Some(Ok(event)) => Wake::Event(event),
                    Some(Err(error)) => return Err(error),
                    None => {
                        events_done = true;
                        continue;
                    }
                },
                item = stream::next(&mut messages), if !messages_done => match item {
                    Some(Ok(message)) => Wake::Message(message),
                    Some(Err(error)) => return Err(error),
                    None => {
                        messages_done = true;
                        continue;
                    }
                },
                }
            };

            // An external request only marks the frame stale; the repaint
            // itself goes through the same deadline path as every other one, so
            // a burst of requests still coalesces into one frame.
            if matches!(&wake, Wake::Requested) {
                core.request_redraw();
                let now = TokioInstant::now();
                redraw_at = Some(redraw_at.map_or(now, |current: TokioInstant| current.min(now)));
                continue;
            }

            if matches!(&wake, Wake::Redraw) {
                if let RunnerAction::Render(frame) = core.next_action() {
                    if split {
                        terminal.autoresize()?;
                        terminal.set_footer_height(self.footer_height.with(|height| *height))?;
                        pin_footer(terminal)?;
                    }
                    let copied = draw(
                        terminal,
                        &self.follow.active(base_theme),
                        frames,
                        frame,
                        graphics,
                        reader,
                        &mut selection,
                        &self.hooks,
                    )?;
                    finish_frame(copied.as_deref())?;
                    last_frame = TokioInstant::now();
                }
                status.sync();
                redraw_at = None;
                continue;
            }

            let (signal, selection_event) = match wake {
                Wake::Tick => (Signal::Tick, None),
                Wake::Event(event) => {
                    self.hooks.observe(&event);
                    if self.hooks.intercept(&event) {
                        core.request_redraw();
                        let now = TokioInstant::now();
                        redraw_at = Some(redraw_at.map_or(now, |current| current.min(now)));
                        continue;
                    }
                    let selection = Some(event.clone());
                    (Signal::Event(event), selection)
                }
                Wake::Message(message) => (Signal::Message(message), None),
                Wake::Redraw | Wake::Requested => unreachable!("handled above"),
            };
            let requires_redraw = signal.requires_redraw();
            if requires_redraw {
                terminal.invalidate();
            }
            let result = frames.update(signal).await;
            status.sync();
            core.apply(result);
            if core.is_exited() {
                break;
            }
            let inspected = selection_event
                .as_ref()
                .is_some_and(|event| self.hooks.delivered(event, result));
            let selection_changed = selection_event
                .is_some_and(|event| selection.handle_event(&event, result, &SystemClock));
            if requires_redraw || result == UpdateResult::Dirty || selection_changed || inspected {
                core.request_redraw();
                let now = TokioInstant::now();
                let deadline = if requires_redraw {
                    (last_frame + RESIZE_FRAME_INTERVAL).max(now)
                } else {
                    now
                };
                redraw_at =
                    Some(redraw_at.map_or(deadline, |current: TokioInstant| current.min(deadline)));
            }
            if split {
                // A block is rendered and inserted at the width the terminal
                // last knew, so an unobserved resize would publish it at the
                // old one. Learn the size before committing, not after.
                terminal.autoresize()?;
                if terminal.set_footer_height(self.footer_height.with(|height| *height))? {
                    core.request_redraw();
                    let now = TokioInstant::now();
                    redraw_at = Some(redraw_at.map_or(now, |current| current.min(now)));
                }
                if self
                    .scrollback
                    .flush(terminal, &self.follow.active(base_theme))?
                {
                    core.request_redraw();
                    let now = TokioInstant::now();
                    redraw_at = Some(redraw_at.map_or(now, |current| current.min(now)));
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
            if redraw_at.is_some_and(|deadline| deadline <= TokioInstant::now()) {
                if let RunnerAction::Render(frame) = core.next_action() {
                    if split {
                        terminal.autoresize()?;
                        terminal.set_footer_height(self.footer_height.with(|height| *height))?;
                        pin_footer(terminal)?;
                    }
                    let copied = draw(
                        terminal,
                        &self.follow.active(base_theme),
                        frames,
                        frame,
                        graphics,
                        reader,
                        &mut selection,
                        &self.hooks,
                    )?;
                    finish_frame(copied.as_deref())?;
                    last_frame = TokioInstant::now();
                }
                redraw_at = None;
            }
        }

        Ok(())
    }
}

fn crossterm_event(result: io::Result<crossterm::event::Event>) -> Option<io::Result<Event>> {
    match result {
        Ok(raw) => translate_event(raw).map(Ok),
        Err(error) => Some(Err(error)),
    }
}

type CrosstermStream = stream::FilterMap<
    EventStream,
    fn(io::Result<crossterm::event::Event>) -> Option<io::Result<Event>>,
>;

/// The input stream of a real-terminal async run.
enum TerminalStream {
    Crossterm(CrosstermStream),
    #[cfg(unix)]
    Decoded(DecodedStream),
}

impl Stream for TerminalStream {
    type Item = io::Result<Event>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.get_mut() {
            Self::Crossterm(events) => std::pin::Pin::new(events).poll_next(cx),
            #[cfg(unix)]
            Self::Decoded(events) => std::pin::Pin::new(events).poll_next(cx),
        }
    }
}

/// tuika's decoder on a background thread, as a stream.
///
/// The thread waits on the tty in short slices and checks a stop flag between
/// them, so dropping the stream ends it within one slice instead of leaving a
/// reader behind to swallow the next keystroke the shell expects.
#[cfg(unix)]
struct DecodedStream {
    shared: std::sync::Arc<DecodedShared>,
}

#[cfg(unix)]
#[derive(Default)]
struct DecodedShared {
    queue: std::sync::Mutex<DecodedQueue>,
    stop: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
#[derive(Default)]
struct DecodedQueue {
    items: std::collections::VecDeque<io::Result<Event>>,
    waker: Option<std::task::Waker>,
    finished: bool,
}

#[cfg(unix)]
impl DecodedStream {
    /// How long the reader thread waits before re-checking the stop flag.
    const SLICE: Duration = Duration::from_millis(50);

    fn spawn(mut events: DecodedEvents) -> Self {
        use std::sync::atomic::Ordering;
        let shared = std::sync::Arc::new(DecodedShared::default());
        let thread_shared = std::sync::Arc::clone(&shared);
        std::thread::spawn(move || {
            let push = |item: Option<io::Result<Event>>, finished: bool| {
                let mut queue = thread_shared
                    .queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                queue.items.extend(item);
                queue.finished |= finished;
                if let Some(waker) = queue.waker.take() {
                    waker.wake();
                }
            };
            while !thread_shared.stop.load(Ordering::Relaxed) {
                match events.poll(Self::SLICE) {
                    Ok(Some(event)) => push(Some(Ok(event)), false),
                    Ok(None) => {}
                    Err(error) => {
                        push(Some(Err(error)), true);
                        return;
                    }
                }
            }
            push(None, true);
        });
        Self { shared }
    }
}

#[cfg(unix)]
impl Stream for DecodedStream {
    type Item = io::Result<Event>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = queue.items.pop_front() {
            return std::task::Poll::Ready(Some(item));
        }
        if queue.finished {
            return std::task::Poll::Ready(None);
        }
        queue.waker = Some(cx.waker().clone());
        std::task::Poll::Pending
    }
}

#[cfg(unix)]
impl Drop for DecodedStream {
    fn drop(&mut self) {
        self.shared
            .stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Paint one numbered frame from the current frame source.
#[allow(clippy::too_many_arguments)]
fn draw<M, S, B, Er>(
    terminal: &mut Terminal<B>,
    theme: &Theme,
    frames: &mut S,
    frame: u64,
    graphics: Option<&FrameGraphics>,
    reader: Option<&ScreenReaderSink>,
    selection: &mut RunnerSelection,
    hooks: &super::hooks::FrameHooks,
) -> Result<Option<String>, Er>
where
    B: Backend<Error = Er>,
    S: AsyncFrameSource<M>,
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
        .with_reduced_motion(reader.is_some() || super::reduced_motion());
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
        hooks.paint(terminal_frame.buffer_mut(), area, theme);
    })?;
    hooks.finish_frame(paint, terminal.last_damage());
    Ok(copied)
}

/// An empty application-message stream, for a loop that has none.
///
/// The message type is [`Infallible`], so [`Signal::Message`] is uninhabited and
/// an `update` that handles only ticks and events stays exhaustive.
pub fn no_messages<Er>() -> impl Stream<Item = Result<Infallible, Er>> + Unpin {
    stream::empty()
}

#[cfg(test)]
mod tests {
    use crate::term::terminal::Viewport;
    use std::convert::Infallible;

    use super::*;
    use crate::ScreenMode;
    use crate::components::Text;
    use crate::event::{Key, KeyCode, Mouse, MouseButton, MouseKind};
    use crate::geometry::Rect;
    use crate::term::testbackend::TestBackend;
    use crate::view::element;

    use crate::View;
    use crate::geometry::Size;
    use crate::surface::Surface;

    /// A key event as the infallible-stream item the `TestBackend` tests use.
    fn key(code: KeyCode) -> Result<Event, Infallible> {
        Ok(Event::Key(Key {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }))
    }

    fn mouse(kind: MouseKind, column: u16, row: u16) -> Result<Event, Infallible> {
        Ok(Event::Mouse(Mouse::at(kind, column, row)))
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
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn color_depth_override_reaches_the_stdout_backend() {
        use crate::term::capabilities::ColorDepth;
        for depth in [
            ColorDepth::Ansi16,
            ColorDepth::Ansi256,
            ColorDepth::TrueColor,
        ] {
            let runner = AsyncRunner::new(RunnerConfig::default()).with_color_depth(depth);
            assert_eq!(runner.stdout_backend().color_depth(), depth);
        }
        // Without an override the environment decides.
        assert_eq!(
            AsyncRunner::new(RunnerConfig::default())
                .stdout_backend()
                .color_depth(),
            ColorDepth::from_env()
        );
    }

    #[test]
    fn zero_tick_rate_is_clamped() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::ZERO,
            ..RunnerConfig::default()
        });
        assert_eq!(runner.config.tick_rate, Duration::from_millis(1));
    }

    #[tokio::test]
    async fn footer_height_handle_repaints_after_a_clean_update() {
        let runner = AsyncRunner::new(RunnerConfig {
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
                async_from_fn(
                    &mut state,
                    |(), _| {
                        frames.set(frames.get() + 1);
                        element(Text::raw("footer"))
                    },
                    async |(), signal| match signal {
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
                stream::iter([key(KeyCode::Char('+')), key(KeyCode::Esc)]),
                no_messages(),
            )
            .await
            .unwrap();
        assert_eq!(terminal.viewport(), Viewport::Inline(4));
        assert_eq!(frames.get(), 2);
    }

    // Events flow through `update`, mutate the owned local state, and a quit key
    // breaks the loop with `Ok(())`. A far-off tick rate keeps the timer out of
    // this test so it stays timing-independent.
    #[tokio::test]
    async fn events_drive_state_and_quit_breaks() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(24, 1);
        let mut count = 0u64;
        let events = stream::iter([
            key(KeyCode::Char('a')),
            key(KeyCode::Char('a')),
            key(KeyCode::Char('q')),
        ]);

        let result = runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut count,
                    |count, _frame| element(Text::raw(format!("count={count}"))),
                    async |count, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Char('q') => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Key(_)) => {
                            *count += 1;
                            UpdateResult::Dirty
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await;

        assert!(result.is_ok());
        assert_eq!(count, 2, "both 'a' presses counted, 'q' quit");
        assert!(
            buffer_text(&terminal).contains("count=2"),
            "final frame reflects state: {:?}",
            buffer_text(&terminal)
        );
    }

    #[tokio::test]
    async fn clean_updates_do_not_rebuild_or_repaint() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(16, 1);
        let mut state = 0u8;
        let views = std::cell::Cell::new(0usize);
        let events = stream::iter([key(KeyCode::Char('a')), key(KeyCode::Esc)]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |state, _frame| {
                        views.set(views.get() + 1);
                        element(Text::raw(format!("state={state}")))
                    },
                    async |_state, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert_eq!(
            views.get(),
            1,
            "clean input leaves the initial frame intact"
        );
    }

    #[tokio::test]
    async fn clean_mouse_drag_uses_selection_when_mouse_is_captured() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            screen_mode: ScreenMode::Alternate.with_mouse_capture(),
        });
        let mut terminal = terminal(11, 1);
        let mut mouse_events = 0usize;
        let events = stream::iter([
            mouse(MouseKind::Down(MouseButton::Left), 0, 0),
            mouse(MouseKind::Drag(MouseButton::Left), 4, 0),
            key(KeyCode::Esc),
        ]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut mouse_events,
                    |_state, _frame| element(Text::raw("hello world")),
                    async |mouse_events, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Mouse(_)) => {
                            *mouse_events += 1;
                            UpdateResult::Clean
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert_eq!(
            mouse_events, 2,
            "selection does not hide events from the app"
        );
        let buffer = terminal.backend().buffer();
        for column in 0..=4 {
            assert_eq!(
                buffer[(column, 0)].bg,
                Theme::default().selection_bg,
                "dragged cell {column} is highlighted"
            );
        }
    }

    #[tokio::test]
    async fn consumed_mouse_drag_claims_the_gesture() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(11, 1);
        let mut state = ();
        let events = stream::iter([
            mouse(MouseKind::Down(MouseButton::Left), 0, 0),
            mouse(MouseKind::Drag(MouseButton::Left), 4, 0),
            key(KeyCode::Esc),
        ]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _frame| element(Text::raw("hello world")),
                    async |_state, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Mouse(_)) => UpdateResult::Consumed,
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        let buffer = terminal.backend().buffer();
        assert!(
            (0..=4).all(|column| buffer[(column, 0)].bg != Theme::default().selection_bg),
            "claimed drag is left entirely to the application"
        );
    }

    #[tokio::test]
    async fn mouse_wheel_still_drives_application_scrolling() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(12, 1);
        let mut scrolled = false;
        let events = stream::iter([mouse(MouseKind::ScrollDown, 0, 0), key(KeyCode::Esc)]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut scrolled,
                    |scrolled, _frame| {
                        element(Text::raw(if *scrolled { "line two" } else { "line one" }))
                    },
                    async |scrolled, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        Signal::Event(Event::Mouse(Mouse {
                            kind: MouseKind::ScrollDown,
                            ..
                        })) => {
                            *scrolled = true;
                            UpdateResult::Dirty
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert!(buffer_text(&terminal).contains("line two"));
    }

    #[tokio::test(start_paused = true)]
    async fn resize_bursts_share_one_repaint() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_millis(20),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(16, 1);
        let mut state = ();
        let views = std::cell::Cell::new(0usize);
        let events = stream::iter((0..3).map(|_| {
            Ok(Event::Resize {
                width: 16,
                height: 1,
            })
        }));

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _frame| {
                        views.set(views.get() + 1);
                        element(Text::raw("frame"))
                    },
                    async |_state, signal| match signal {
                        Signal::Tick if views.get() >= 2 => UpdateResult::Exit,
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert_eq!(
            views.get(),
            2,
            "three queued resizes share one frame after the initial paint"
        );
    }

    // The initial frame is painted before any signal is handled, so a run that
    // quits on the very first event still shows state on screen.
    #[tokio::test]
    async fn initial_frame_paints_before_first_signal() {
        let runner = AsyncRunner::new(RunnerConfig::default());
        let mut terminal = terminal(16, 1);
        let mut state = "hello";
        let events = stream::iter([key(KeyCode::Esc)]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |state, _frame| element(Text::raw(*state)),
                    async |_state, _signal| UpdateResult::Exit,
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert!(buffer_text(&terminal).contains("hello"));
    }

    // Ticks fire on the interval and can await. Under a paused clock the runtime
    // auto-advances time whenever it goes idle, so the interval fires
    // deterministically with no wall-clock wait; the empty event stream runs dry
    // and the tick-only loop keeps going until the third tick breaks it.
    #[tokio::test(start_paused = true)]
    async fn ticks_fire_and_can_await() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_millis(50),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(20, 1);
        let mut ticks = 0u64;
        let events = stream::iter(Vec::<Result<Event, Infallible>>::new());

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut ticks,
                    |ticks, _frame| element(Text::raw(format!("ticks={ticks}"))),
                    async |ticks, signal| {
                        if let Signal::Tick = signal {
                            // Prove an await inside tick handling is fine.
                            tokio::task::yield_now().await;
                            *ticks += 1;
                        }
                        if *ticks >= 3 {
                            UpdateResult::Exit
                        } else {
                            UpdateResult::Dirty
                        }
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        assert_eq!(ticks, 3);
        // The break tick is not painted (the loop exits before the redraw), so
        // the last frame on screen is the preceding tick's `ticks=2`. This is
        // the same "no redraw after Break" rule the event test relies on.
        assert!(
            buffer_text(&terminal).contains("ticks=2"),
            "last painted frame: {:?}",
            buffer_text(&terminal)
        );
    }

    // The whole split-footer loop, hermetically: the footer is pinned to the
    // bottom rows, a block published from the update callback is committed to
    // the scrollback above it, and the footer is repainted afterwards.
    #[tokio::test]
    async fn split_footer_publishes_above_a_pinned_footer() {
        use crate::geometry::Position;
        use crate::screen::ScreenMode;

        let runner = AsyncRunner::new(RunnerConfig {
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
        let events = stream::iter([key(KeyCode::Char('a')), key(KeyCode::Char('q'))]);
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _frame| {
                        element(Text::new(vec![
                            crate::text::Line::from("FOOTER"),
                            crate::text::Line::from("FOOTER"),
                        ]))
                    },
                    async |_state, signal| match signal {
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
                events,
                no_messages(),
            )
            .await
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

    // A producer running beside the loop — the shape every real host has — gets
    // its blocks published without touching the runner's state.
    #[tokio::test]
    async fn a_background_task_publishes_while_the_loop_runs() {
        use crate::geometry::Position;
        use crate::screen::ScreenMode;

        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_millis(5),
            screen_mode: ScreenMode::split_footer(2),
        });
        let scrollback = runner.scrollback();
        let mut backend = TestBackend::new(14, 8);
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

        // The producer is a task, not the update callback: it publishes on its
        // own schedule and the loop picks the blocks up on its next tick.
        let producer = scrollback.clone();
        tokio::spawn(async move {
            for i in 0..3u32 {
                producer.write(move |_width| element(Text::raw(format!("task-{i}"))));
                tokio::task::yield_now().await;
            }
        });

        let mut ticks = 0u32;
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut ticks,
                    |_ticks, _frame| element(Text::raw("FOOTER")),
                    async |ticks, _signal| {
                        *ticks += 1;
                        // Enough ticks for the spawned task to be polled and its
                        // blocks flushed.
                        if *ticks >= 8 {
                            UpdateResult::Exit
                        } else {
                            UpdateResult::Clean
                        }
                    },
                ),
                stream::iter(Vec::<Result<Event, Infallible>>::new()),
                no_messages(),
            )
            .await
            .expect("run");

        let buffer = terminal.backend().buffer();
        let lines: Vec<String> = (0..8)
            .map(|y| crate::tests::support::row(buffer, y))
            .collect();
        for i in 0..3 {
            assert!(
                lines.contains(&format!("task-{i}")),
                "block {i} from the background task reached the scrollback: {lines:?}"
            );
        }
        assert!(scrollback.is_empty(), "the queue drains as the loop runs");
    }

    // Nothing above the frame owns scrollback on the alternate screen, so a
    // queued block is dropped instead of accumulating for a flush that can
    // never happen.
    #[tokio::test]
    async fn alternate_screen_discards_queued_blocks() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let scrollback = runner.scrollback();
        scrollback.write(|_width| element(Text::raw("dropped")));
        let mut terminal = terminal(16, 2);
        let events = stream::iter([key(KeyCode::Char('a')), key(KeyCode::Esc)]);
        let mut state = ();

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _frame| element(Text::raw("frame")),
                    async |_state, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .expect("run");

        assert!(scrollback.is_empty(), "the queue is drained, not retained");
        assert!(!buffer_text(&terminal).contains("dropped"));
    }

    // A read error from the event stream propagates out of the run. This uses a
    // real `io::Error` backend (crossterm over a `Vec` sink) so the run's error
    // type is `io::Error` rather than the `Infallible` of `TestBackend`. A fixed
    // viewport is required: `Terminal::new`/`Fullscreen` queries the terminal
    // size, which has no TTY to answer under CI and would panic; `Fixed` uses the
    // given rect and never touches the terminal.
    #[tokio::test]
    async fn stream_error_propagates() {
        use crate::geometry::Rect;
        use crate::term::backend::CrosstermBackend;

        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(Vec::<u8>::new()),
            TerminalOptions {
                viewport: crate::term::terminal::Viewport::Fixed(Rect::new(0, 0, 10, 1)),
            },
        )
        .expect("test terminal");
        let mut state = ();
        let events = stream::iter([Err::<Event, io::Error>(io::Error::other("boom"))]);

        let result = runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _frame| element(Text::raw("x")),
                    async |_state, _signal| UpdateResult::Dirty,
                ),
                events,
                no_messages(),
            )
            .await;

        let error = result.expect_err("stream error should propagate");
        assert_eq!(error.to_string(), "boom");
    }

    // The run ends when the tally is complete, not on a third `Exit` message:
    // `tokio::select!` polls its branches in a random order, so nothing orders
    // the message stream against the event stream, and an `Exit` racing the key
    // event ended the loop with the key still unconsumed. Exiting on the total
    // makes the outcome the same for every interleaving.
    //
    // The frame is deliberately not asserted here. `Exit` breaks the loop
    // before the repaint it scheduled, so the last update is not on screen —
    // whether that is the behavior hosts want is a question about the runner,
    // not about this test, and `renders_the_initial_frame_before_any_signal`
    // and the redraw tests cover the drawing path.
    #[tokio::test]
    async fn terminal_events_and_external_messages_share_one_loop() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Message {
            Add(u64),
        }

        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(24, 1);
        let mut count = 0u64;
        let events = stream::iter([key(KeyCode::Char('a'))]);
        let messages = stream::iter([Ok::<_, Infallible>(Message::Add(7))]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut count,
                    |count, _| element(Text::raw(format!("count={count}"))),
                    async |count, signal| {
                        // Both inputs are in once the tally reaches 8, whichever
                        // of them the loop happened to poll first.
                        let done = |count: u64| {
                            if count == 8 {
                                UpdateResult::Exit
                            } else {
                                UpdateResult::Dirty
                            }
                        };
                        match signal {
                            Signal::Event(Event::Key(_)) => {
                                *count += 1;
                                done(*count)
                            }
                            Signal::Message(Message::Add(value)) => {
                                *count += value;
                                done(*count)
                            }
                            Signal::Tick | Signal::Event(_) => UpdateResult::Clean,
                        }
                    },
                ),
                events,
                messages,
            )
            .await
            .unwrap();

        assert_eq!(count, 8);
    }

    #[tokio::test(start_paused = true)]
    async fn completed_message_stream_leaves_ticks_active() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_millis(20),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(16, 1);
        let mut ticks = 0u8;

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut ticks,
                    |ticks, _| element(Text::raw(format!("ticks={ticks}"))),
                    async |ticks, signal| match signal {
                        Signal::Tick => {
                            *ticks += 1;
                            if *ticks == 2 {
                                UpdateResult::Exit
                            } else {
                                UpdateResult::Dirty
                            }
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                stream::empty::<Result<Event, Infallible>>(),
                stream::empty::<Result<(), Infallible>>(),
            )
            .await
            .unwrap();

        assert_eq!(ticks, 2);
    }

    #[tokio::test]
    async fn message_redraw_and_exit_results_are_respected() {
        #[derive(Clone, Copy)]
        enum Message {
            Clean,
            Dirty,
            Exit,
        }

        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(16, 1);
        let views = std::cell::Cell::new(0usize);
        let mut state = 0u8;
        let messages = stream::iter([
            Ok::<_, Infallible>(Message::Clean),
            Ok(Message::Dirty),
            Ok(Message::Exit),
        ]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |state, _| {
                        views.set(views.get() + 1);
                        element(Text::raw(format!("state={state}")))
                    },
                    async |state, signal| match signal {
                        Signal::Message(Message::Clean) => {
                            *state = 1;
                            UpdateResult::Clean
                        }
                        Signal::Message(Message::Dirty) => {
                            *state = 2;
                            UpdateResult::Dirty
                        }
                        Signal::Message(Message::Exit) => {
                            *state = 3;
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                stream::empty::<Result<Event, Infallible>>(),
                messages,
            )
            .await
            .unwrap();

        assert_eq!(views.get(), 2, "initial frame plus the dirty message");
        assert!(buffer_text(&terminal).contains("state=2"));
        assert_eq!(state, 3, "exit mutates state but does not repaint");
    }

    #[tokio::test]
    async fn message_stream_error_propagates() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(Vec::<u8>::new()),
            TerminalOptions {
                viewport: crate::term::terminal::Viewport::Fixed(Rect::new(0, 0, 10, 1)),
            },
        )
        .expect("test terminal");
        let mut state = ();
        let messages = stream::iter([Err::<(), io::Error>(io::Error::other("message boom"))]);

        let result = runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |_state, _| element(Text::raw("x")),
                    async |_state, _signal| UpdateResult::Clean,
                ),
                stream::empty::<Result<Event, io::Error>>(),
                messages,
            )
            .await;

        assert_eq!(
            result.expect_err("message error").to_string(),
            "message boom"
        );
    }

    /// An application whose frame borrows its own data, used to prove the
    /// borrowed boundary reaches the async loop unchanged.
    struct Notes {
        title: String,
        hits: Vec<char>,
    }

    struct NotesView<'app> {
        title: &'app str,
        hits: &'app [char],
    }

    impl View for NotesView<'_> {
        fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
            Size::new(available.width, 1.min(available.height))
        }

        fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
            let line = format!("{}:{}", self.title, self.hits.iter().collect::<String>());
            surface.set_string(area.x, area.y, &line, ctx.theme.text_style());
        }
    }

    impl AsyncApplication for Notes {
        async fn update(&mut self, signal: Signal) -> UpdateResult {
            match signal {
                Signal::Event(Event::Key(key)) if key.code == KeyCode::Esc => UpdateResult::Exit,
                Signal::Event(Event::Key(Key {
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

    // The async runner drives the same `Application`-shaped boundary the sync runner
    // does: events mutate through `&mut self`, and the frame borrows `&self`
    // without cloning into an owned tree.
    #[tokio::test]
    async fn an_application_paints_a_borrowed_view() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(12, 1);
        let mut app = Notes {
            title: "n".into(),
            hits: Vec::new(),
        };
        let events = stream::iter([
            key(KeyCode::Char('a')),
            key(KeyCode::Char('b')),
            key(KeyCode::Esc),
        ]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                &mut app,
                events,
                no_messages(),
            )
            .await
            .expect("run");

        assert_eq!(app.hits, vec!['a', 'b']);
        assert!(
            buffer_text(&terminal).contains("n:ab"),
            "final frame borrows application data: {:?}",
            buffer_text(&terminal)
        );
    }

    /// The message-carrying twin of `Notes`: the same boundary with a different
    /// signal type rather than a different trait.
    struct Feed {
        items: Vec<u8>,
    }

    impl AsyncApplication<u8> for Feed {
        async fn update(&mut self, signal: Signal<u8>) -> UpdateResult {
            match signal {
                Signal::Message(0) => UpdateResult::Exit,
                Signal::Message(item) => {
                    self.items.push(item);
                    UpdateResult::Dirty
                }
                _ => UpdateResult::Clean,
            }
        }

        fn view(&self, _frame: u64) -> ScopedElement<'_> {
            element(Text::raw(format!("items={}", self.items.len())))
        }
    }

    #[tokio::test]
    async fn an_application_receives_messages_through_the_same_channel() {
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(12, 1);
        let mut app = Feed { items: Vec::new() };
        let messages = stream::iter([Ok::<u8, Infallible>(7), Ok(9), Ok(0)]);

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                &mut app,
                stream::empty::<Result<Event, Infallible>>(),
                messages,
            )
            .await
            .expect("run");

        assert_eq!(app.items, vec![7, 9]);
        assert!(buffer_text(&terminal).contains("items=2"));
    }

    // A background producer that only owns a `RedrawHandle` — the `Live` case —
    // must be able to wake the select loop, which has no polling iteration of
    // its own to notice the flag from. Time is paused, so the producer's sleep
    // cannot advance until the runner is parked again: the repaint is ordered
    // before the quit key without a wall-clock race.
    #[tokio::test(start_paused = true)]
    async fn redraw_handle_wakes_the_loop_and_repaints() {
        use tokio_stream::wrappers::ReceiverStream;

        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        });
        let mut terminal = terminal(12, 1);
        let redraw = runner.redraw_handle();
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let views = std::cell::Cell::new(0usize);
        let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(4);

        let producer = {
            let counter = std::sync::Arc::clone(&counter);
            tokio::spawn(async move {
                counter.store(41, std::sync::atomic::Ordering::Release);
                redraw.request();
                tokio::time::sleep(Duration::from_millis(1)).await;
                sender.send(key(KeyCode::Esc)).await.expect("send quit");
            })
        };

        let mut state = std::sync::Arc::clone(&counter);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut state,
                    |state, _frame| {
                        views.set(views.get() + 1);
                        let value = state.load(std::sync::atomic::Ordering::Acquire);
                        element(Text::raw(format!("value={value}")))
                    },
                    async |_state, signal| match signal {
                        Signal::Event(Event::Key(k)) if k.code == KeyCode::Esc => {
                            UpdateResult::Exit
                        }
                        _ => UpdateResult::Clean,
                    },
                ),
                ReceiverStream::new(receiver),
                no_messages(),
            )
            .await
            .expect("run");
        producer.await.expect("producer");

        assert_eq!(views.get(), 2, "initial frame plus the requested repaint");
        assert!(
            buffer_text(&terminal).contains("value=41"),
            "the requested repaint shows the producer's data: {:?}",
            buffer_text(&terminal)
        );
    }

    #[cfg(feature = "devtools")]
    #[tokio::test]
    async fn an_attached_inspector_owns_its_chord_and_paints_last() {
        use crate::devtools::{Inspector, InspectorMode};

        let inspector = Inspector::new();
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        })
        .with_inspector(inspector.clone());
        let mut terminal = terminal(80, 20);
        let mut seen = Vec::new();
        let alt_i = Ok(Event::Key(Key {
            code: KeyCode::Char('i'),
            ctrl: false,
            alt: true,
            shift: false,
        }));

        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut seen,
                    |_, _frame| element(Text::raw("app")),
                    async |seen, signal| match signal {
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
                stream::iter([alt_i, key(KeyCode::Char('x')), key(KeyCode::Esc)]),
                no_messages(),
            )
            .await
            .unwrap();

        assert_eq!(
            seen.len(),
            1,
            "the toggle chord never reaches the application"
        );
        assert_eq!(inspector.mode(), InspectorMode::Panel);
        let screen = buffer_text(&terminal);
        assert!(screen.contains("inspector"), "{screen}");
        assert!(screen.contains("x clean"), "{screen}");
        assert!(inspector.last_frame().damage > 0);
    }

    #[tokio::test]
    async fn program_status_reports_on_change_and_applies_the_exit_rule() {
        use crate::term::program_status::{Report, State};

        #[derive(Clone, Default)]
        struct SharedBytes(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for SharedBytes {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let out = SharedBytes::default();
        let runner = AsyncRunner::new(RunnerConfig {
            tick_rate: Duration::from_secs(3600),
            ..RunnerConfig::default()
        })
        .with_status_output(out.clone());
        let status = runner.program_status();
        let mut terminal = terminal(8, 1);
        let events = stream::iter([
            key(KeyCode::Char('w')),
            key(KeyCode::Char('w')),
            key(KeyCode::Char('d')),
            key(KeyCode::Char('e')),
        ]);
        runner
            .run_driven_by(
                &mut terminal,
                &Theme::default(),
                async_from_fn(
                    &mut (),
                    |(), _frame| element(Text::raw("x")),
                    async |(), signal| {
                        let Signal::Event(Event::Key(k)) = signal else {
                            return UpdateResult::Clean;
                        };
                        match k.code {
                            KeyCode::Char('w') => status.set(Some(Report::new(State::Working))),
                            KeyCode::Char('d') => status.set(Some(Report::new(State::Done))),
                            // Set and exit in the same update: still reported.
                            _ => {
                                status.set(Some(Report::new(State::Error)));
                                return UpdateResult::Exit;
                            }
                        }
                        UpdateResult::Clean
                    },
                ),
                events,
                no_messages(),
            )
            .await
            .unwrap();

        let bytes = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            bytes,
            "\x1b]7501;state=working\x1b\\\x1b]7501;state=done\x1b\\\x1b]7501;state=error\x1b\\"
        );
    }
}
