//! A small C ABI over tuika for the Blood example in `examples/blood`.
//!
//! Blood calls in through `extern service` declarations: it owns the event loop
//! and the work, describes each frame with a handful of calls, and asks for the
//! next key. tuika owns everything terminal-shaped: the alternate screen, raw
//! mode, layout, components, and the diffed repaint.
//!
//! The surface is immediate-mode on purpose. Blood can hand C a slice or a flat
//! `@repr(C)` struct, but not a closure it keeps, so a retained tree or a
//! callback-driven `Runner` would need far more glue than one frame model that
//! Blood refills before each `tuika_present`.
//!
//! Every entry point runs on the thread that called `tuika_open`. None of them
//! unwinds into Blood: failures come back as a non-zero status.

use std::io::{self, Stdout};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event as CtEvent, KeyCode as CtKeyCode, KeyEventKind, KeyModifiers};
use tuika::prelude::*;
use tuika::term::backend::CrosstermBackend;
use tuika::term::terminal::{Terminal, TerminalOptions, Viewport};

/// The palette Blood passes in, one `0xRRGGBB` per slot. The layout matches the
/// `@repr(C) struct Palette` in `examples/blood/main.blood`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Page ground.
    pub ground: u32,
    /// Raised panels.
    pub surface: u32,
    /// Body text.
    pub ink: u32,
    /// Secondary text.
    pub ink_2: u32,
    /// Faint text and hints.
    pub ink_3: u32,
    /// The Blood red.
    pub red: u32,
    /// The brighter red Blood uses for emphasis.
    pub kick: u32,
    /// The pale pink Blood uses on dark grounds.
    pub pink: u32,
    /// Hairlines and borders.
    pub rule: u32,
    /// Dried blood: progress tracks and the selection fill.
    pub clot: u32,
}

fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Palette {
    /// Map the palette onto tuika's theme slots.
    pub fn theme(&self) -> Theme {
        Theme {
            background: rgb(self.ground),
            surface: rgb(self.surface),
            text: rgb(self.ink),
            muted: rgb(self.ink_2),
            dim: rgb(self.clot),
            accent: rgb(self.red),
            accent_alt: rgb(self.kick),
            border: rgb(self.rule),
            border_focused: rgb(self.red),
            selection_bg: rgb(self.clot),
            selection_fg: rgb(self.ink),
            code: CodeTheme {
                heading: rgb(self.ink),
                link: rgb(self.pink),
                background: rgb(self.surface),
                text: rgb(self.ink),
                label: rgb(self.ink_3),
                keyword: rgb(self.red),
                function: rgb(self.kick),
                type_name: rgb(self.pink),
                constant: rgb(self.kick),
                // `string` doubles as the success color: pale pink, never green.
                string: rgb(self.pink),
                comment: rgb(self.ink_3),
                punctuation: rgb(self.ink_2),
            },
        }
    }
}

/// One job row, as Blood last described it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    /// What the job computes.
    pub label: String,
    /// A live detail line, such as a running count.
    pub detail: String,
    /// 0 queued, 1 running, 2 done, 3 failed.
    pub status: u32,
    /// Work units finished.
    pub done: u64,
    /// Work units in total.
    pub total: u64,
}

/// Everything one frame shows. Blood clears and refills it before each present.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// The line beside the banner.
    pub tagline: String,
    /// Jobs, in run order.
    pub jobs: Vec<Job>,
    /// Finished results: name, value, and time taken.
    pub results: Vec<[String; 3]>,
    /// One status line above the key hints.
    pub status: String,
}

/// Build the frame for `model`. Pure, so tests can render it into a buffer.
pub fn scene(model: &Model, frame: u64, theme: &Theme) -> Element {
    let title = |label: &str| Line::from(Span::styled(format!(" {label} "), theme.accent_style()));
    let items = model
        .jobs
        .iter()
        .map(|job| {
            let status = match job.status {
                1 => ActivityStatus::Running,
                2 => ActivityStatus::Succeeded,
                3 => ActivityStatus::Failed,
                _ => ActivityStatus::Queued,
            };
            let mut item = ActivityItem::new(job.label.clone(), status);
            if !job.detail.is_empty() {
                item = item.detail(job.detail.clone());
            }
            if job.status == 1 && job.total > 0 {
                item = item.progress(job.done as f32 / job.total as f32);
            }
            item
        })
        .collect();
    let rows: Vec<Vec<Line<'static>>> = model
        .results
        .iter()
        .map(|[name, value, time]| {
            vec![
                Line::from(Span::styled(name.clone(), theme.muted_style())),
                Line::from(Span::styled(value.clone(), theme.text_style())),
                Line::from(Span::styled(time.clone(), theme.accent_style())),
            ]
        })
        .collect();
    // The newest result wears the selection fill, so each finish reads as an event.
    let mut newest = SelectState::unselected();
    newest.select(rows.len().checked_sub(1));
    let table = Table::new(
        vec![
            Column::auto("job"),
            Column::flex("result", 1),
            Column::auto("time"),
        ],
        rows,
        &newest,
    )
    .gutter(false);
    let banner = LargeText::new("BLOOD").style(theme.accent_style());
    let tagline = Text::new(vec![
        Line::from(Span::styled(model.tagline.clone(), theme.text_style())),
        Line::from(Span::styled("drawn by tuika over C", theme.muted_style())),
    ]);
    let status = Text::new(vec![Line::from(Span::styled(
        model.status.clone(),
        theme.semantic_style(SemanticRole::Success),
    ))]);
    let hints = KeyHints::new([("space", "pause"), ("r", "restart"), ("q", "quit")]);
    let bg = Style::default().bg(theme.background);

    view! {
        col(padding = Padding::symmetric(2, 1), gap = 1, background = bg) {
            fixed(5) {
                row(gap = 3) {
                    fixed(32) { node(banner) }
                    grow(1) { col { grow(1) { spacer() } fixed(2) { node(tagline) } } }
                }
            }
            grow(1) {
                row(gap = 2) {
                    grow(3) {
                        boxed(title = title("jobs"), border = BorderStyle::Rounded,
                              padding = Padding::symmetric(1, 0)) {
                            node(ActivityList::new(items).frame(frame).gap(1).percent(true))
                        }
                    }
                    grow(3) {
                        boxed(title = title("results"), border = BorderStyle::Rounded,
                              padding = Padding::symmetric(1, 0)) {
                            node(table)
                        }
                    }
                }
            }
            fixed(1) {
                row(gap = 2) {
                    grow(1) { node(status) }
                    fixed(36) { node(hints) }
                }
            }
        }
    }
}

struct Ui {
    // Field order is drop order: the terminal lets go of stdout before the
    // session leaves the alternate screen and raw mode.
    terminal: Terminal<CrosstermBackend<Stdout>>,
    _session: TerminalSession,
    theme: Theme,
    model: Model,
    opened: Instant,
}

/// How long each spinner glyph shows.
const SPINNER_STEP_MS: u128 = 80;

static UI: Mutex<Option<Ui>> = Mutex::new(None);

fn with_ui(f: impl FnOnce(&mut Ui) -> io::Result<()>) -> i32 {
    let Ok(mut guard) = UI.lock() else { return -1 };
    match guard.as_mut() {
        Some(ui) => match f(ui) {
            Ok(()) => 0,
            Err(_) => -1,
        },
        None => -2,
    }
}

/// Read a Blood `[u8]` (pointer, length). Invalid UTF-8 is replaced, not trusted.
///
/// # Safety
/// `ptr` must point at `len` readable bytes, or be null with `len == 0`.
unsafe fn text(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    // SAFETY: the caller passes a live Blood slice for the duration of the call.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Enter the alternate screen and raw mode, themed from `palette`.
///
/// # Safety
/// `palette` must point at a valid [`Palette`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuika_open(palette: *const Palette) -> i32 {
    if palette.is_null() {
        return -1;
    }
    // SAFETY: checked non-null above; Blood passes a `const Palette *`.
    let theme = unsafe { *palette }.theme();
    let Ok(mut guard) = UI.lock() else { return -1 };
    if guard.is_some() {
        return 0;
    }
    let open = || -> io::Result<Ui> {
        let session = TerminalSession::enter()?;
        let terminal = Terminal::with_options(
            CrosstermBackend::new(io::stdout()),
            TerminalOptions {
                viewport: Viewport::Fullscreen,
            },
        )?;
        Ok(Ui {
            terminal,
            _session: session,
            theme,
            model: Model::default(),
            opened: Instant::now(),
        })
    };
    match open() {
        Ok(ui) => {
            *guard = Some(ui);
            0
        }
        Err(_) => -1,
    }
}

/// Leave the alternate screen and restore the terminal.
#[unsafe(no_mangle)]
pub extern "C" fn tuika_close() {
    if let Ok(mut guard) = UI.lock()
        && let Some(mut ui) = guard.take()
    {
        let _ = ui.terminal.clear();
    }
}

/// Start describing a new frame.
#[unsafe(no_mangle)]
pub extern "C" fn tuika_clear() -> i32 {
    with_ui(|ui| {
        ui.model = Model::default();
        Ok(())
    })
}

/// Set the line beside the banner.
///
/// # Safety
/// See [`text`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuika_tagline(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: forwarded from the caller's contract.
    let tagline = unsafe { text(ptr, len) };
    with_ui(|ui| {
        ui.model.tagline = tagline;
        Ok(())
    })
}

/// Add a job row.
///
/// # Safety
/// See [`text`], for both strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuika_job(
    label: *const u8,
    label_len: usize,
    detail: *const u8,
    detail_len: usize,
    status: u32,
    done: u64,
    total: u64,
) -> i32 {
    // SAFETY: forwarded from the caller's contract.
    let (label, detail) = unsafe { (text(label, label_len), text(detail, detail_len)) };
    with_ui(|ui| {
        ui.model.jobs.push(Job {
            label,
            detail,
            status,
            done,
            total,
        });
        Ok(())
    })
}

/// Add a result row.
///
/// # Safety
/// See [`text`], for all three strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuika_result(
    name: *const u8,
    name_len: usize,
    value: *const u8,
    value_len: usize,
    time: *const u8,
    time_len: usize,
) -> i32 {
    // SAFETY: forwarded from the caller's contract.
    let row = unsafe {
        [
            text(name, name_len),
            text(value, value_len),
            text(time, time_len),
        ]
    };
    with_ui(|ui| {
        ui.model.results.push(row);
        Ok(())
    })
}

/// Set the status line.
///
/// # Safety
/// See [`text`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuika_status(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: forwarded from the caller's contract.
    let status = unsafe { text(ptr, len) };
    with_ui(|ui| {
        ui.model.status = status;
        Ok(())
    })
}

/// Paint the described frame. Only changed cells reach the terminal.
#[unsafe(no_mangle)]
pub extern "C" fn tuika_present() -> i32 {
    with_ui(|ui| {
        ui.terminal.autoresize()?;
        // Animation follows the clock, not the present count, so the spinner
        // turns at the same speed however often the caller repaints.
        let frame = (ui.opened.elapsed().as_millis() / SPINNER_STEP_MS) as u64;
        let root = scene(&ui.model, frame, &ui.theme);
        let theme = ui.theme;
        ui.terminal.draw(|f| {
            let area = f.area();
            paint(f.buffer_mut(), area, &theme, root.as_ref(), &[]);
        })?;
        Ok(())
    })
}

/// What [`tuika_poll_key`] returns when nothing arrived before the timeout.
pub const KEY_NONE: u32 = 0;
/// Key code [`tuika_poll_key`] returns for Escape.
pub const KEY_ESC: u32 = 27;
/// Returned when the terminal changed size, so the caller repaints. It sits
/// past the last Unicode scalar, so it never collides with a character.
pub const KEY_RESIZE: u32 = 0x11_0001;

/// Map one terminal event to a key code, or `None` for events the caller
/// does not care about (releases, mouse, focus, paste).
fn key_code(event: CtEvent) -> Option<u32> {
    match event {
        CtEvent::Resize(..) => Some(KEY_RESIZE),
        CtEvent::Key(key) if key.kind != KeyEventKind::Release => match key.code {
            CtKeyCode::Esc => Some(KEY_ESC),
            // Raw mode turns Ctrl-C into an ordinary key, so read it as quit.
            CtKeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some('q' as u32)
            }
            CtKeyCode::Char(c) => Some(c as u32),
            _ => None,
        },
        _ => None,
    }
}

/// Wait up to `timeout_ms` for a key press or a resize. Returns the key's
/// character as a Unicode scalar, [`KEY_ESC`], [`KEY_RESIZE`], or
/// [`KEY_NONE`] once the timeout passes. Events nobody asked for are skipped
/// without ending the wait early, so `KEY_NONE` always means the queue is
/// empty: a caller drains pending keys with a timeout of 0.
#[unsafe(no_mangle)]
pub extern "C" fn tuika_poll_key(timeout_ms: u32) -> u32 {
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        match event::poll(wait) {
            Ok(true) => {
                if let Some(code) = event::read().ok().and_then(key_code) {
                    return code;
                }
            }
            _ => return KEY_NONE,
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    const BLOOD: Palette = Palette {
        ground: 0x0a0a0a,
        surface: 0x161616,
        ink: 0xf2f2f2,
        ink_2: 0xa2a2a2,
        ink_3: 0x686868,
        red: 0xdc1f3a,
        kick: 0xf4475f,
        pink: 0xf1d5e3,
        rule: 0x262626,
        clot: 0x4b1a26,
    };

    fn model() -> Model {
        Model {
            tagline: "a stupidly fast language".into(),
            jobs: vec![
                Job {
                    label: "count primes".into(),
                    detail: "9,592 so far".into(),
                    status: 2,
                    done: 10,
                    total: 10,
                },
                Job {
                    label: "longest collatz chain".into(),
                    detail: String::new(),
                    status: 1,
                    done: 3,
                    total: 10,
                },
            ],
            results: vec![["primes".into(), "9,592".into(), "1 ms".into()]],
            status: "running".into(),
        }
    }

    #[test]
    fn palette_maps_onto_theme_slots() {
        let theme = BLOOD.theme();
        assert_eq!(theme.accent, Color::Rgb(0xdc, 0x1f, 0x3a));
        assert_eq!(theme.background, Color::Rgb(0x0a, 0x0a, 0x0a));
        assert_eq!(
            theme.semantic_color(SemanticRole::Success),
            Color::Rgb(0xf1, 0xd5, 0xe3)
        );
    }

    #[test]
    fn scene_shows_jobs_results_and_banner_in_blood_red() {
        let theme = BLOOD.theme();
        let root = scene(&model(), 0, &theme);
        let buffer = tuika::testing::render(root.as_ref(), 96, 26, &theme);
        let grid = tuika::testing::grid(&buffer);
        for needle in [
            "jobs",
            "results",
            "count primes",
            "longest collatz",
            "9,592",
            "quit",
        ] {
            assert!(grid.contains(needle), "{needle:?} missing from\n{grid}");
        }
        let red = buffer
            .content()
            .iter()
            .filter(|cell| cell.fg == theme.accent)
            .count();
        assert!(red > 20, "the banner and titles should be blood red");
    }

    #[test]
    fn scene_survives_degenerate_sizes() {
        let theme = BLOOD.theme();
        for (w, h) in [(0, 0), (1, 1), (10, 3), (40, 8)] {
            let root = scene(&model(), 0, &theme);
            let _ = tuika::testing::render(root.as_ref(), w, h, &theme);
        }
    }

    #[test]
    fn events_map_to_key_codes() {
        let press = |code, modifiers| CtEvent::Key(KeyEvent::new(code, modifiers));
        assert_eq!(
            key_code(press(CtKeyCode::Char('r'), KeyModifiers::NONE)),
            Some('r' as u32)
        );
        assert_eq!(
            key_code(press(CtKeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some('q' as u32)
        );
        assert_eq!(
            key_code(press(CtKeyCode::Esc, KeyModifiers::NONE)),
            Some(KEY_ESC)
        );
        assert_eq!(key_code(CtEvent::Resize(80, 24)), Some(KEY_RESIZE));
        assert_eq!(key_code(CtEvent::FocusGained), None);
        assert!(char::from_u32(KEY_RESIZE).is_none());
    }

    #[test]
    fn calls_without_open_report_not_open() {
        assert_eq!(tuika_clear(), -2);
        assert_eq!(tuika_present(), -2);
    }
}
