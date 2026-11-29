//! Terminal capabilities that live outside the cell grid.
//!
//! Everything above this module works in cells: a view measures in cells, paints
//! through a [`Surface`](crate::surface::Surface), and ratatui diffs the result.
//! A handful of terminal features do not fit that model at all — a clipboard
//! write, a hyperlink, the window's own progress indicator, the mouse pointer's
//! shape. They are *out-of-band*: the host writes an escape sequence directly to
//! the stream, the terminal acts on it, and no cell changes.
//!
//! Grouping them here is the point. They share one shape, so they should share
//! one place:
//!
//! - a pure `encode` that builds the sequence and does no I/O, so it is
//!   unit-testable without a terminal, and
//! - a thin writer over `impl Write` for hosts that just want it sent.
//!
//! | Module | Sequence | What the terminal does |
//! | --- | --- | --- |
//! | [`clipboard`] | OSC 52 | puts text on the system clipboard |
//! | [`clipboard_read`] | OSC 5522 | hands back clipboard contents, any MIME type |
//! | [`attention`] | OSC 99 / 777 / 9, CSI ? 1004 | sends desktop notifications and enables focus reports |
//! | [`hyperlink`] | OSC 8 | makes a text run clickable |
//! | [`progress`] | OSC 9;4 | lights its own progress bar or taskbar |
//! | [`program_status`] | OSC `7501` | reports program activity: idle, working, done, blocked, error, clear |
//! | [`program_resume`] | OSC `7577` | records the command that would resume the program after a restart (signed with a per-pty token) |
//! | [`mod@pointer`] | OSC 22 | changes the mouse pointer shape |
//! | [`text_size`] | OSC 66 | draws text two to seven cells tall |
//! | [`title`] | OSC 2, CSI 22/23 t | names the window or tab, and restores the old name |
//! | [`capabilities`] | DA1 | answers what it supports |
//! | [`palette`] | OSC 10 / 11 / 4 | reports the colors it was configured with |
//! | [`color_scheme`] | mode 2031 | reports dark/light changes as they happen |
//!
//! Terminals silently swallow an OSC they do not understand, so emitting one is
//! safe everywhere — except [`text_size`], whose escape carries the text itself,
//! so a terminal that swallows it loses the words; [`capabilities`] exists for the cases where the host wants to
//! know before it commits to a richer rendering path (pixels versus text).
//!
//! The last two, and [`clipboard_read`], are a shape of their own: they *ask* rather than tell, so their
//! answer arrives on stdin among the user's keystrokes. That is why both are
//! host-initiated, run once at startup in raw mode, and share a single fenced
//! round-trip — see [`capabilities::Capabilities::query_with_palette`].

pub mod attention;
pub mod backend;
pub mod capabilities;
pub mod clipboard;
pub mod clipboard_read;
pub mod color_scheme;
pub mod hyperlink;
pub mod image;
pub(crate) mod input;
pub mod palette;
pub mod pointer;
pub mod program_resume;
pub mod program_status;
pub mod progress;
pub mod terminal;
pub mod testbackend;
pub mod text_size;
pub mod title;
pub mod traits;
