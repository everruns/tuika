//! Terminal-protocol smoke for the host, in both screen modes.
//!
//! Unit, property, and snapshot tests render into an in-memory ratatui `Buffer`
//! and never touch a real terminal. This drives real examples under a
//! pseudo-terminal (`portable-pty`) and asserts the terminal-facing behavior a
//! buffer test cannot see: entering and restoring the alternate screen, enhanced
//! keyboard reporting, native mouse defaults and explicit capture lifecycle,
//! runner-provided OSC 52 text selection, the native OSC 9;4 progress indicator, OSC 8 hyperlinks,
//! truecolor and Braille cells surviving a reference terminal parser, resize
//! survival, and a clean exit — `hello` and `gallery` for the alternate screen,
//! and `split_footer` for a footer over live scrollback.
//!
//! This covers the *protocol* a terminal receives. Whether a specific emulator
//! paints those bytes correctly is the cross-terminal nightly plus the manual
//! matrix in `knowledge/processes/release.md`.
#![cfg(unix)]

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};
use tuika::term::program_resume;

/// The URL rendered in the gallery footer, emitted as an OSC 8 hyperlink target.
const GALLERY_URL: &str = "https://github.com/everruns/tuika";
const MARKDOWN_URL: &str = "https://docs.rs/tuika";

/// A terminal dimension for `vt100`, which takes them as `NonZeroU16`.
fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).expect("terminal dimension is non-zero")
}

/// Locate a compiled example binary.
///
/// Examples get no `CARGO_BIN_EXE_*` env var, but `cargo test` builds them, and
/// they land in `examples/` next to this test binary's own directory
/// (`target/<profile>/deps/<test>` → `target/<profile>/examples/<name>`).
fn example_bin(name: &str) -> PathBuf {
    let test_bin = std::env::current_exe().expect("test binary path");
    let profile_dir = test_bin
        .parent()
        .and_then(|deps| deps.parent())
        .expect("target/<profile> directory");
    let bin = profile_dir.join("examples").join(name);
    assert!(
        bin.is_file(),
        "the `{name}` example was not built at {} — `cargo test` should build \
         examples; run `cargo build --example {name}` if invoking the test \
         binary directly",
        bin.display()
    );
    bin
}

struct ExampleRun {
    /// Everything the terminal received, through clean exit. Its final vt100
    /// state is the *restored* main screen, so byte-level assertions use this
    /// but grid assertions must use `live` (see below).
    output: Vec<u8>,
    /// A snapshot of the byte stream taken while the example was still painting,
    /// i.e. before `q`. Parsing this into a vt100 screen reconstructs the live
    /// grid; for an alternate-screen example, parsing `output` would instead
    /// show the blank main screen the teardown restores.
    live: Vec<u8>,
    exited_ok: bool,
    rows: u16,
    cols: u16,
}

impl ExampleRun {
    /// Reconstruct the live grid: a reference terminal (vt100) applies every
    /// escape, so assertions read the resulting cell grid rather than the raw
    /// byte stream.
    fn live_screen(&self) -> vt100::Parser {
        let mut parser = vt100::Parser::new(nz(self.rows), nz(self.cols), 0);
        parser.process(&self.live);
        parser
    }

    /// The grid the user is left with after the example exits — for a split
    /// footer, the published scrollback with the footer's rows handed back.
    fn final_screen(&self) -> vt100::Parser {
        let mut parser = vt100::Parser::new(nz(self.rows), nz(self.cols), 0);
        parser.process(&self.output);
        parser
    }

    /// Everything the terminal *holds* at the end: the visible screen plus its
    /// scrollback buffer. Published output that scrolled off the top is still
    /// the user's — reading it back is how "this really is terminal scrollback"
    /// is asserted, rather than "it happened to still be on screen".
    fn scrollback_text(&self) -> String {
        const PAGES: usize = 12;
        let mut parser =
            vt100::Parser::new(nz(self.rows), nz(self.cols), PAGES * self.rows as usize);
        parser.process(&self.output);
        let mut text = String::new();
        for page in (0..=PAGES).rev() {
            parser
                .screen_mut()
                .set_scrollback(page * self.rows as usize);
            text.push_str(&parser.screen().contents());
            text.push('\n');
        }
        text
    }
}

/// A scripted run of one example under a pty.
///
/// Defaults are the gallery's: a 24×80 screen, a second or so of painting, and
/// `q` to quit. Anything else — a flag, a resize, keys typed mid-run, a
/// different quit key — is a builder call, so each test reads as the session it
/// drives.
struct Script {
    name: &'static str,
    args: Vec<String>,
    /// Extra environment, set after the inherited-variable scrub.
    env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
    /// End the session the way closing a terminal does — the child is killed
    /// instead of being sent the quit key.
    hang_up: bool,
    rows: u16,
    cols: u16,
    settle: Duration,
    /// After the settle, keep waiting (up to the limit) until the stream
    /// contains these bytes. For output a slow runner produces late — a
    /// fixed settle alone flakes on loaded CI machines.
    settle_until: Option<(&'static [u8], Duration)>,
    resize_to: Option<(u16, u16)>,
    /// Bytes to type after the settle, each followed by a pause.
    keys: Vec<(&'static [u8], Duration)>,
    quit: &'static [u8],
}

impl Script {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
            hang_up: false,
            rows: 24,
            cols: 80,
            settle: Duration::from_millis(1200),
            settle_until: None,
            resize_to: None,
            keys: Vec::new(),
            quit: b"q",
        }
    }

    fn size(mut self, rows: u16, cols: u16) -> Self {
        (self.rows, self.cols) = (rows, cols);
        self
    }

    fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    fn env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_string(), value.to_string()));
        self
    }

    fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Kill the child instead of quitting: the terminal went away.
    fn hang_up(mut self) -> Self {
        self.hang_up = true;
        self
    }

    fn settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// Extend the settle until `needle` has been written, or `limit` passes.
    fn settle_until(mut self, needle: &'static [u8], limit: Duration) -> Self {
        self.settle_until = Some((needle, limit));
        self
    }

    /// Resize the pty mid-run to `cols × rows`.
    fn resize_to(mut self, cols: u16, rows: u16) -> Self {
        self.resize_to = Some((cols, rows));
        self
    }

    fn key(mut self, bytes: &'static [u8], pause: Duration) -> Self {
        self.keys.push((bytes, pause));
        self
    }

    fn quit_with(mut self, bytes: &'static [u8]) -> Self {
        self.quit = bytes;
        self
    }

    /// Spawn the example, follow the script, then collect everything the
    /// terminal received.
    fn run(self) -> ExampleRun {
        // These are timing-sensitive interactive sessions. Running two Codex
        // examples concurrently can starve their scripted streams long enough
        // for one test to snapshot before its turn starts.
        static PTY_RUN: OnceLock<Mutex<()>> = OnceLock::new();
        let _serial = PTY_RUN
            .get_or_init(|| Mutex::new(()))
            .lock()
            .expect("serialize PTY examples");
        let pty = NativePtySystem::default();
        let pair = pty
            .openpty(PtySize {
                rows: self.rows,
                cols: self.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");

        let mut cmd = CommandBuilder::new(example_bin(self.name));
        for arg in &self.args {
            cmd.arg(arg);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // The recorder's own environment must not leak into the child: an
        // inherited `TMUX` or `TERM_PROGRAM` would change which keyboard and
        // palette protocols the session negotiates.
        for inherited in [
            "NO_COLOR",
            "TERM_PROGRAM",
            "LC_TERMINAL",
            "TMUX",
            "TMUX_PANE",
            "OSC7577_TOKEN",
            "TUIKA_SCREEN_READER",
            "TUIKA_REDUCED_MOTION",
        ] {
            cmd.env_remove(inherited);
        }
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        if let Some(dir) = &self.cwd {
            cmd.cwd(dir);
        }

        let mut child = pair.slave.spawn_command(cmd).expect("spawn example");
        drop(pair.slave);

        // One writer, shared: the reader thread answers cursor-position queries
        // on it, and this thread types the script.
        let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("pty writer")));
        // The size the reader's reference terminal models, updated on resize.
        let size = Arc::new(Mutex::new((self.rows, self.cols)));

        // Reader thread accumulates all bytes until the pty closes (child exit),
        // and plays enough of a terminal to keep the child running: an inline
        // viewport is anchored with a DSR cursor-position query (`ESC [ 6 n`),
        // and an unanswered query is a hard error inside ratatui's
        // initialization. The reply has to be *truthful* — the viewport is
        // placed at the row it reports — so the answer comes from a vt100 parser
        // fed the same byte stream, rather than a fixed row.
        let reader = pair.master.try_clone_reader().expect("clone reader");
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let reader_buffer = Arc::clone(&buffer);
        let reader_writer = Arc::clone(&writer);
        let reader_size = Arc::clone(&size);
        let (rows, cols) = (self.rows, self.cols);
        let reader_handle = thread::spawn(move || {
            let mut reader = reader;
            let mut parser = vt100::Parser::new(nz(rows), nz(cols), 0);
            let mut modeled = (rows, cols);
            let mut chunk = [0u8; 8192];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let bytes = &chunk[..n];
                reader_buffer
                    .lock()
                    .expect("lock read buffer")
                    .extend_from_slice(bytes);

                let current = *reader_size.lock().expect("lock size");
                if current != modeled {
                    parser.screen_mut().set_size(nz(current.0), nz(current.1));
                    modeled = current;
                }
                parser.process(bytes);
                if let Some(reply) = clipboard_reply(bytes) {
                    let mut writer = reader_writer.lock().expect("lock pty writer");
                    let _ = writer.write_all(&reply);
                    let _ = writer.flush();
                }
                if contains(bytes, b"\x1b[6n") {
                    let (row, col) = parser.screen().cursor_position();
                    let reply = format!("\x1b[{};{}R", row + 1, col + 1);
                    let mut writer = reader_writer.lock().expect("lock pty writer");
                    let _ = writer.write_all(reply.as_bytes());
                    let _ = writer.flush();
                }
            }
        });

        let send = |bytes: &[u8]| {
            let mut writer = writer.lock().expect("lock pty writer");
            writer.write_all(bytes).expect("send input");
            writer.flush().expect("flush input");
        };

        // Let it paint a few frames, then follow the script.
        thread::sleep(self.settle);
        if let Some((needle, limit)) = self.settle_until {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline
                && !contains(&buffer.lock().expect("lock read buffer"), needle)
            {
                thread::sleep(Duration::from_millis(50));
            }
        }
        for (bytes, pause) in &self.keys {
            send(bytes);
            thread::sleep(*pause);
        }

        let (mut live_rows, mut live_cols) = (self.rows, self.cols);
        if let Some((c, r)) = self.resize_to {
            *size.lock().expect("lock size") = (r, c);
            pair.master
                .resize(PtySize {
                    rows: r,
                    cols: c,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .expect("resize pty");
            (live_rows, live_cols) = (r, c);
            thread::sleep(Duration::from_millis(800));
        }

        // Snapshot the byte stream while the example is still painting, before
        // the quit key tears the frame down — this is what live grid assertions
        // parse.
        let live = buffer.lock().expect("lock read buffer").clone();

        if self.hang_up {
            let _ = child.kill();
        } else {
            send(self.quit);
        }

        // Wait for a clean exit.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut exited_ok = false;
        loop {
            match child.try_wait().expect("poll child") {
                Some(status) => {
                    exited_ok = status.success();
                    break;
                }
                None if Instant::now() > deadline => {
                    let _ = child.kill();
                    break;
                }
                None => thread::sleep(Duration::from_millis(100)),
            }
        }

        // The child has exited, so the reader hits EOF; join it and take the
        // bytes.
        drop(pair.master);
        let _ = reader_handle.join();
        let output = Arc::try_unwrap(buffer)
            .expect("reader thread finished")
            .into_inner()
            .expect("read buffer");
        ExampleRun {
            output,
            live,
            exited_ok,
            rows: live_rows,
            cols: live_cols,
        }
    }
}

/// The gallery at a given size, optionally resized mid-run.
fn run_gallery(rows: u16, cols: u16, resize_to: Option<(u16, u16)>) -> ExampleRun {
    let script = Script::new("gallery").size(rows, cols);
    match resize_to {
        Some((c, r)) => script.resize_to(c, r).run(),
        None => script.run(),
    }
}

/// The split-footer example, painting long enough for its worker to publish.
fn run_split_footer() -> ExampleRun {
    Script::new("split_footer")
        .size(20, 80)
        .settle(Duration::from_millis(1600))
        .run()
}

/// Answer an OSC 5522 clipboard read the way Kitty does: the DECRQM support
/// reply, then OK, the data in chunks per MIME type, and DONE, each echoing the
/// request's id. The "clipboard" holds a line of text and a tiny PNG header.
fn clipboard_reply(bytes: &[u8]) -> Option<Vec<u8>> {
    let needle = b"\x1b]5522;type=read";
    let start = bytes.windows(needle.len()).position(|w| w == needle)?;
    let request = &bytes[start..];
    let end = request.windows(2).position(|w| w == b"\x1b\\")?;
    let meta = std::str::from_utf8(&request[7..end]).ok()?;
    let meta = meta.split(';').next()?;
    let id = meta
        .split(':')
        .find_map(|field| field.strip_prefix("id="))
        .map(|id| format!(":id={id}"))
        .unwrap_or_default();
    let frame = |meta: String, payload: String| format!("\x1b]5522;{meta};{payload}\x1b\\");
    let mut reply = String::new();
    if contains(bytes, b"\x1b[?5522$p") {
        reply.push_str("\x1b[?5522;1$y");
    }
    reply.push_str(&frame(format!("type=read:status=OK{id}"), String::new()));
    for (mime, data) in [
        ("text/plain", &b"pasted from the terminal"[..]),
        ("image/png", &b"\x89PNG"[..]),
    ] {
        reply.push_str(&frame(
            format!("type=read:status=DATA{id}:mime={}", b64(mime.as_bytes())),
            b64(data),
        ));
    }
    reply.push_str(&frame(format!("type=read:status=DONE{id}"), String::new()));
    Some(reply.into_bytes())
}

fn b64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Whether `text` contains a codepoint from the U+2800 Braille block — what the
/// gallery's default (Braille) spinner draws.
fn has_braille(text: &str) -> bool {
    text.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
}

/// Whether any cell in the parsed screen is painted with a 24-bit RGB color
/// (foreground or background) — proof the truecolor theme survived a real
/// terminal parser, not just that RGB bytes appeared in the stream.
fn has_rgb_cell(screen: &vt100::Screen) -> bool {
    let (rows, cols) = screen.size();
    (0..rows.get()).any(|r| {
        (0..cols.get()).any(|c| {
            screen.cell(r, c).is_some_and(|cell| {
                matches!(cell.fgcolor(), vt100::Color::Rgb(..))
                    || matches!(cell.bgcolor(), vt100::Color::Rgb(..))
            })
        })
    })
}

/// Strip CSI/OSC sequences so we can look for rendered text.
fn visible_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Skip an escape sequence: ESC [ ... <final>, or ESC ] ... BEL/ST.
            match chars.next() {
                Some('[') => {
                    for e in chars.by_ref() {
                        if e.is_ascii_alphabetic() || e == '~' {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC ends with BEL or ST (ESC backslash); program_status uses ST.
                    let mut prev_esc = false;
                    for e in chars.by_ref() {
                        if e == '\u{7}' || (prev_esc && e == '\\') {
                            break;
                        }
                        prev_esc = e == '\u{1b}';
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn gallery_drives_altscreen_and_native_progress() {
    let run = run_gallery(24, 80, None);
    let out = &run.output;

    assert!(
        run.exited_ok,
        "gallery should exit cleanly on `q`: {}",
        visible_text(out)
    );
    assert!(
        contains(out, b"\x1b[?1049h"),
        "should enter the alternate screen"
    );
    assert!(
        contains(out, b"\x1b[?1049l"),
        "should restore the main screen on exit"
    );
    assert!(contains(out, b"\x1b[?25l"), "should hide the cursor");
    assert!(
        contains(out, b"\x1b[?25h"),
        "should restore the cursor on exit"
    );
    assert!(
        !contains(out, b"\x1b[?1000h"),
        "native terminal mouse handling should remain enabled"
    );
    assert!(
        !contains(out, b"\x1b[?1000l"),
        "uncaptured mouse needs no teardown"
    );
    assert!(
        contains(out, b"\x1b[>7u"),
        "should request modified-key and key-event reporting"
    );
    assert!(
        contains(out, b"\x1b[<1u"),
        "should pop enhanced keyboard reporting on exit"
    );
    // OSC 9;4: indeterminate on start, cleared on exit.
    assert!(
        contains(out, b"\x1b]9;4;3"),
        "should emit the native indeterminate progress sequence"
    );
    assert!(
        contains(out, b"\x1b]7501;state=working:app=gallery"),
        "should emit the OSC 7501 program status sequence"
    );
    assert!(
        contains(out, b"\x1b]9;4;0"),
        "should clear the native progress indicator on exit"
    );
    assert!(
        contains(out, b"\x1b]7501;state=clear"),
        "should clear the OSC 7501 program status on exit"
    );

    let text = visible_text(out);
    assert!(
        text.contains("spinners") && text.contains("progress"),
        "gallery chrome should render: {text:?}"
    );
}

#[test]
fn runner_drag_selection_copies_the_rendered_cells() {
    // `Hello` begins at zero-based cell (3, 2). SGR mouse coordinates are
    // one-based: press on H, drag through o, then release there.
    let drag_hello = b"\x1b[<0;4;3M\x1b[<32;8;3M\x1b[<0;8;3m";
    let run = Script::new("hello")
        .arg("--mouse")
        .size(8, 40)
        .settle(Duration::from_millis(500))
        .key(drag_hello, Duration::from_millis(500))
        .run();

    assert!(run.exited_ok, "hello should exit cleanly after selection");
    assert!(
        contains(&run.output, b"\x1b]52;c;SGVsbG8=\x1b\\"),
        "drag release should copy `Hello` through OSC 52"
    );
}

#[test]
fn runner_drag_selection_stops_at_the_panel_edge() {
    // Press on `H` inside the bordered panel (zero-based cell (3, 2)), then
    // drag to the bottom-right corner of an 8x40 screen — past the panel on
    // both axes, across the footer line outside it. SGR coordinates are
    // one-based.
    let drag_out_of_the_panel = b"\x1b[<0;4;3M\x1b[<32;40;8M\x1b[<0;40;8m";
    let run = Script::new("hello")
        .arg("--mouse")
        .size(8, 40)
        .settle(Duration::from_millis(500))
        .key(drag_out_of_the_panel, Duration::from_millis(500))
        .run();

    assert!(run.exited_ok, "hello should exit cleanly after selection");
    assert!(
        contains(
            &run.output,
            b"\x1b]52;c;SGVsbG8gZnJvbSB0aGUgdGVybWluYWw=\x1b\\"
        ),
        "a drag out of the panel copies only the panel's own line"
    );
    assert!(
        !contains(&run.output, b"cSBvciBlc2MgdG8gcXVpdA=="),
        "the footer outside the panel must never join the selection"
    );
}

#[test]
fn workbench_demo_drag_selection_stops_at_the_code_panel_edge() {
    // The first code line begins on zero-based row 4, with `use` at column 27.
    // Dragging into the metrics column must clamp to the code panel's interior.
    let drag_into_metrics = b"\x1b[<0;28;5M\x1b[<32;81;5M\x1b[<0;81;5m";
    let run = Script::new("workbench_demo")
        .size(27, 96)
        .settle(Duration::from_millis(500))
        .key(drag_into_metrics, Duration::from_millis(500))
        .run();

    assert!(
        run.exited_ok,
        "workbench_demo should exit cleanly after selection"
    );
    assert!(
        contains(
            &run.output,
            b"\x1b]52;c;dXNlIHR1aWthOjpwcmVsdWRlOjoqOw==\x1b\\"
        ),
        "dragging out of the code panel should copy only its first code line"
    );
}

#[test]
fn gallery_can_opt_into_mouse_capture_without_leaking_terminal_state() {
    let run = Script::new("gallery")
        .arg("--mouse")
        .size(24, 80)
        .settle(Duration::from_millis(900))
        .run();
    let out = &run.output;
    assert!(run.exited_ok, "configured gallery should exit cleanly");
    assert!(
        contains(out, b"\x1b[?1049h"),
        "should enter alternate screen"
    );
    assert!(contains(out, b"\x1b[?1049l"), "should restore main screen");
    assert!(
        contains(out, b"\x1b[?1000h"),
        "explicit mouse capture must be honored"
    );
    assert!(
        contains(out, b"\x1b[?1000l"),
        "captured mouse must be restored on exit"
    );
    assert!(
        contains(out, b"\x1b[?25l"),
        "should hide cursor while active"
    );
    assert!(contains(out, b"\x1b[?25h"), "should restore cursor on exit");
}

#[test]
fn gallery_paints_truecolor_and_braille() {
    let run = run_gallery(24, 80, None);
    assert!(
        run.exited_ok,
        "gallery should exit cleanly: {}",
        visible_text(&run.output)
    );

    // Assert against the parsed grid — a reference terminal (vt100) applies
    // every escape — so these cover the matrix rows at the cell level, not just
    // as a substring in the byte stream a real emulator might interpret away.
    let parser = run.live_screen();
    let screen = parser.screen();

    // Truecolor: the default theme is 24-bit RGB, so at least one painted cell
    // must carry an RGB color after parsing — the "truecolor" matrix row.
    assert!(
        has_rgb_cell(screen),
        "expected a 24-bit truecolor cell from the RGB theme:\n{}",
        screen.contents()
    );

    // Braille: the default spinner draws from the U+2800 block, so a Braille
    // glyph must land in a grid cell — the "Braille glyphs" matrix row.
    assert!(
        has_braille(&screen.contents()),
        "expected Braille spinner glyphs on screen:\n{}",
        screen.contents()
    );
}

#[test]
fn gallery_survives_resize() {
    // Start wide, shrink to a small size mid-run.
    let run = run_gallery(24, 100, Some((40, 12)));
    assert!(
        run.exited_ok,
        "gallery should survive a resize and exit cleanly: {}",
        visible_text(&run.output)
    );
    assert!(
        contains(&run.output, b"\x1b[?1049l"),
        "should still restore the screen after a resize"
    );
}

#[test]
fn gallery_emits_osc8_hyperlink() {
    // Taller than the other cases on purpose: the footer sits below every demo
    // panel, so on a short screen the layout clips it away and there is no URL
    // run for the backend to wrap. 44 rows leaves headroom above the ~38 the
    // gallery needs to reach the footer.
    let run = run_gallery(44, 100, None);
    assert!(run.exited_ok, "gallery should exit cleanly");
    // The gallery wraps its footer URL through `HyperlinkBackend`, so the byte
    // stream must carry `ESC ] 8 ; ; <url> ST` targeting the URL itself —
    // proven end-to-end through a real terminal, not just the unit tests.
    let osc8 = format!("\x1b]8;;{GALLERY_URL}\x1b\\");
    assert!(
        contains(&run.output, osc8.as_bytes()),
        "expected an OSC 8 hyperlink for {GALLERY_URL}"
    );

    // vt100 does not expose OSC 8 targets, but it does prove the wrapping left
    // the surrounding footer text intact — the "surrounding text/wrapping
    // undamaged" concern in the OSC 8 matrix row. The footer reads
    // `docs <url>  ·  …`, so both the label and the full URL survive on one row.
    let parser = run.live_screen();
    let footer = parser
        .screen()
        .contents()
        .lines()
        .find(|line| line.contains(GALLERY_URL))
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    assert!(
        footer.contains("docs") && footer.contains(GALLERY_URL),
        "OSC 8 wrapping should leave the footer text intact: {footer:?}"
    );
}

#[test]
fn markdown_emits_native_link_without_capturing_the_mouse() {
    const OSC8: &[u8] = b"\x1b]8;;https://docs.rs/tuika\x1b\\";
    let run = Script::new("markdown")
        .size(30, 100)
        .settle(Duration::from_millis(2200))
        // The link arrives mid-stream; a loaded macOS runner can take longer
        // than the fixed settle to reach it.
        .settle_until(OSC8, Duration::from_secs(10))
        .run();
    assert!(run.exited_ok, "markdown should exit cleanly");
    let osc8 = format!("\x1b]8;;{MARKDOWN_URL}\x1b\\");
    assert_eq!(osc8.as_bytes(), OSC8, "OSC8 mirrors MARKDOWN_URL");
    assert!(
        contains(&run.output, osc8.as_bytes()),
        "expected an OSC 8 hyperlink for {MARKDOWN_URL}"
    );
    assert!(
        !contains(&run.output, b"\x1b[?1000h"),
        "native link activation requires mouse capture to stay disabled"
    );
}

/// Rows the `split_footer` example reserves (`FOOTER_ROWS` in that example).
const FOOTER_ROWS: u16 = 5;

/// The last `FOOTER_ROWS` rows of a parsed screen, joined for assertions.
fn footer_rows(screen: &vt100::Screen, rows: u16) -> String {
    screen
        .contents()
        .lines()
        .skip(rows.saturating_sub(FOOTER_ROWS) as usize)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rows above the footer: the terminal's own scrollback while tuika runs.
fn scrollback_rows(screen: &vt100::Screen, rows: u16) -> String {
    screen
        .contents()
        .lines()
        .take(rows.saturating_sub(FOOTER_ROWS) as usize)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn split_footer_stays_on_the_main_screen_and_leaves_the_mouse_alone() {
    let run = run_split_footer();
    let out = &run.output;

    assert!(
        run.exited_ok,
        "split_footer should exit cleanly on `q`: {}",
        visible_text(out)
    );
    // The whole point of the mode: the user's screen and scrollback are never
    // swapped out from under them.
    assert!(
        !contains(out, b"\x1b[?1049h"),
        "a split footer must not enter the alternate screen"
    );
    // Nor is the wheel and drag-selection taken away from the terminal, which
    // is what would make the preserved scrollback unusable.
    assert!(
        !contains(out, b"\x1b[?1000h"),
        "a split footer must not capture the mouse by default"
    );
    assert!(contains(out, b"\x1b[?25l"), "should hide the cursor");
    assert!(
        contains(out, b"\x1b[?25h"),
        "should restore the cursor on exit"
    );
}

#[test]
fn split_footer_pins_the_footer_and_publishes_above_it() {
    let run = run_split_footer();
    assert!(
        run.exited_ok,
        "split_footer should exit cleanly: {}",
        visible_text(&run.output)
    );

    let parser = run.live_screen();
    let screen = parser.screen();

    // The footer is pinned to the bottom rows, not left floating where the
    // shell prompt happened to be.
    let footer = footer_rows(screen, run.rows);
    assert!(
        footer.contains("split footer"),
        "the footer box should occupy the last {FOOTER_ROWS} rows:\n{}",
        screen.contents()
    );

    // Published blocks land above it, as ordinary terminal lines.
    let above = scrollback_rows(screen, run.rows);
    assert!(
        above.contains("build finished in"),
        "published output should sit above the footer:\n{}",
        screen.contents()
    );
    assert!(
        !above.contains("split footer"),
        "the footer must not be duplicated into the scrollback:\n{}",
        screen.contents()
    );
}

#[test]
fn split_footer_hands_its_rows_back_and_keeps_the_scrollback_on_exit() {
    let run = run_split_footer();
    assert!(run.exited_ok, "split_footer should exit cleanly");

    // Unlike the alternate screen, what the app published is still on screen
    // after it exits — that is the scrollback the user keeps.
    let parser = run.final_screen();
    let screen = parser.screen();
    assert!(
        screen.contents().contains("build finished in"),
        "published scrollback should survive the exit:\n{}",
        screen.contents()
    );
    // The reserved rows are given back blank, so the shell prompt does not
    // print over a leftover frame.
    assert!(
        !screen.contents().contains("split footer"),
        "the footer's rows should be released on exit:\n{}",
        screen.contents()
    );
}

#[test]
fn split_footer_survives_resize() {
    let run = Script::new("split_footer")
        .size(24, 100)
        .resize_to(60, 14)
        .run();
    assert!(
        run.exited_ok,
        "split_footer should survive a resize and exit cleanly: {}",
        visible_text(&run.output)
    );

    // Re-pinned against the new height rather than left where the old bottom
    // was: the footer is still on the last rows after the resize.
    let parser = run.live_screen();
    let screen = parser.screen();
    assert!(
        footer_rows(screen, run.rows).contains("split footer"),
        "the footer should be re-pinned to the bottom after a resize:\n{}",
        screen.contents()
    );
}

#[test]
fn split_footer_changes_height_while_publishing_and_releases_the_new_rows() {
    let run = Script::new("split_footer")
        .size(14, 80)
        .key(b"+", Duration::from_millis(1000))
        .key(b"+", Duration::from_millis(2000))
        .key(b"-", Duration::from_millis(1000))
        .key(b"-", Duration::from_millis(2000))
        .run();
    assert!(run.exited_ok);
    let live = run.live_screen();
    let rows = live.screen().contents();
    let rows = rows.lines().collect::<Vec<_>>();
    let footer_top = (run.rows - 5) as usize;
    assert!(
        rows[footer_top].contains("split footer"),
        "{}",
        live.screen().contents()
    );
    assert!(
        !rows[..footer_top]
            .iter()
            .any(|r| r.contains("split footer"))
    );
    assert!(
        rows[..footer_top]
            .iter()
            .any(|r| r.contains("build finished in"))
    );
    // Every published row must survive intact, including those displaced by
    // footer growth. Merely finding one log line misses partial erasure.
    let history = run.scrollback_text();
    for row in history.lines().filter(|row| row.starts_with('[')) {
        assert!(row.contains("] build finished in "), "damaged row: {row:?}");
    }
    for row in run.final_screen().screen().contents().lines() {
        if !row.trim().is_empty() {
            assert!(
                row.starts_with('[') && row.contains("] build finished in "),
                "unexpected output after releasing the footer: {row:?}"
            );
        }
    }
    assert!(
        !run.final_screen()
            .screen()
            .contents()
            .contains("split footer")
    );
}

#[test]
fn split_footer_captures_the_mouse_only_when_asked() {
    let run = Script::new("split_footer")
        .arg("--mouse")
        .size(20, 80)
        .settle(Duration::from_millis(900))
        .run();
    assert!(
        run.exited_ok,
        "split_footer --mouse should exit cleanly: {}",
        visible_text(&run.output)
    );
    // The opt-in is a real capture/release pair, so a footer that wants mouse
    // input gets it — and still hands it back on exit.
    assert!(
        contains(&run.output, b"\x1b[?1000h"),
        "`--mouse` should enable mouse capture"
    );
    assert!(
        contains(&run.output, b"\x1b[?1000l"),
        "`--mouse` should disable mouse capture on exit"
    );
    // Opting into the mouse must not opt into the alternate screen.
    assert!(
        !contains(&run.output, b"\x1b[?1049h"),
        "still a main-screen footer"
    );
}

/// Rows the `codex` example reserves in split-footer mode (`FOOTER_ROWS`).
const CODEX_FOOTER_ROWS: u16 = 12;

/// The codex example in split-footer mode: type a prompt, let the scripted turn
/// stream for a while, `Esc` to end it (so the run does not depend on how long
/// the streamed answer takes), then `⌃C` to quit from idle.
fn run_codex_split_footer() -> ExampleRun {
    Script::new("codex")
        .arg("--split-footer")
        .size(24, 84)
        .settle(Duration::from_millis(900))
        .key(b"explain this repo\r", Duration::from_millis(5000))
        .key(b"\x1b", Duration::from_millis(600))
        .quit_with(b"\x03")
        .run()
}

#[test]
fn codex_publishes_its_transcript_and_keeps_the_composer_pinned() {
    let run = run_codex_split_footer();
    assert!(
        run.exited_ok,
        "codex --split-footer should exit cleanly on ⌃C: {}",
        visible_text(&run.output)
    );
    assert!(
        !contains(&run.output, b"\x1b[?1049h"),
        "a split footer must not enter the alternate screen"
    );

    let parser = run.live_screen();
    let screen = parser.screen();
    let contents = screen.contents();
    let footer: String = contents
        .lines()
        .skip((run.rows - CODEX_FOOTER_ROWS) as usize)
        .collect::<Vec<_>>()
        .join("\n");
    let above: String = contents
        .lines()
        .take((run.rows - CODEX_FOOTER_ROWS) as usize)
        .collect::<Vec<_>>()
        .join("\n");

    // The composer and its footer own the reserved rows, and only those...
    assert!(
        footer.contains("Ask Codex") && footer.contains("context left"),
        "the composer should own the footer rows:\n{contents}"
    );
    assert!(
        !above.contains("Ask Codex"),
        "nothing of the composer may leak above the footer:\n{contents}"
    );
    // ...while the turn's finished entries went to the terminal, where this app
    // can no longer repaint them.
    let held = run.scrollback_text();
    assert!(
        held.contains("Interrupted"),
        "the turn's last entry should be published above the footer:\n{contents}"
    );
    // Everything before it has scrolled off the visible screen by now, so
    // finding those rows proves the stronger claim: published output entered the
    // terminal's *scrollback buffer*, not merely the last screenful.
    if SCROLLBACK_IS_KEPT {
        assert!(
            held.contains("explain this repo") && held.contains("Read README.md"),
            "the whole session should be in the terminal's scrollback:\n{held}"
        );
    }
}

/// Whether rows that scroll off the top reach the terminal's scrollback buffer.
///
/// They do on the portable publish path, which scrolls the whole screen. They do
/// *not* under `feature = "scrolling-regions"`: a DECSTBM region discards what
/// scrolls out of it, so published output survives only while it is on screen.
/// That is why the feature is a compatibility mirror rather than an optimization
/// a split footer should reach for — see `Cargo.toml` and
/// `knowledge/specs/screen-modes.md`.
const SCROLLBACK_IS_KEPT: bool = !cfg!(feature = "scrolling-regions");

#[test]
fn codex_leaves_the_session_in_the_scrollback_after_exit() {
    let run = run_codex_split_footer();
    assert!(run.exited_ok, "codex --split-footer should exit cleanly");

    // What a coding agent's split-footer mode is *for*: the transcript is still
    // in the terminal after the tool exits.
    let held = run.scrollback_text();
    assert!(
        held.contains("Interrupted"),
        "the session should survive the exit:\n{held}"
    );
    if SCROLLBACK_IS_KEPT {
        assert!(
            held.contains("explain this repo") && held.contains("Read README.md"),
            "the whole transcript should survive, not just the last screen:\n{held}"
        );
    }
    // And the reserved rows are gone with it.
    let parser = run.final_screen();
    let contents = parser.screen().contents();
    assert!(
        !contents.contains("Ask Codex"),
        "the composer's rows should be released:\n{contents}"
    );
}

#[test]
fn attention_notifications_and_focus_reporting_restore_in_a_real_pty() {
    let run = Script::new("attention")
        .settle(Duration::from_millis(100))
        .quit_with(b"")
        .run();
    assert!(run.exited_ok);
    assert!(contains(&run.output, b"\x1b[?1004h"));
    assert!(contains(
        &run.output,
        b"\x1b]777;notify;Tuika;Attention protocol smoke test\x1b\\"
    ));
    assert!(contains(&run.output, b"\x1b[?1004l"));
    assert!(
        run.final_screen()
            .screen()
            .contents()
            .contains("Cleanup restores focus reporting")
    );
}

// ---------------------------------------------------------------------------
// OSC 7577 program resume: this harness plays the terminal. It hands the
// example a token, checks every report the way a conforming terminal must
// (`program_resume::verify`), and then *restores*: it relaunches the recorded
// argv, in the recorded directory, on a fresh pty with a fresh token — the
// whole round trip a terminal like Rex performs after a restart.

const RESUME_TOKEN: &str = "pty-smoke-resume-token-0123456789";
const RESUME_TOKEN_AFTER_RESTART: &str = "a-different-token-after-restart";

/// Every `ESC ] 7577 ; … ST` in a byte stream, terminator included.
fn resume_reports(stream: &[u8]) -> Vec<&[u8]> {
    const PREFIX: &[u8] = b"\x1b]7577;";
    let mut out = Vec::new();
    let mut rest = stream;
    while let Some(start) = rest.windows(PREFIX.len()).position(|w| w == PREFIX) {
        let tail = &rest[start..];
        let end = tail
            .iter()
            .enumerate()
            .find_map(|(i, &b)| match b {
                0x07 => Some(i + 1),
                b'\\' if i > 0 && tail[i - 1] == 0x1b => Some(i + 1),
                _ => None,
            })
            .expect("a 7577 report is terminated");
        out.push(&tail[..end]);
        rest = &tail[end..];
    }
    out
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs()
}

fn verify_all(stream: &[u8], token: &str) -> Vec<program_resume::Record> {
    let token = program_resume::Token::new(token).expect("test token is valid");
    let now = unix_now();
    resume_reports(stream)
        .into_iter()
        .map(|seq| match program_resume::verify(seq, &token, now) {
            program_resume::Verdict::Accepted(record) => record,
            other => panic!(
                "a conforming terminal would not accept {:?}: {other:?}",
                String::from_utf8_lossy(seq)
            ),
        })
        .collect()
}

#[test]
fn program_resume_round_trips_through_a_terminal_restart() {
    use program_resume::Action;

    let start_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("manifest dir");

    // First life: open chapter 4, then the terminal goes away.
    let first = Script::new("program_resume")
        .env(program_resume::TOKEN_ENV, RESUME_TOKEN)
        .cwd(&start_dir)
        .settle_until(b"\x1b]7577;", Duration::from_secs(10))
        .key(b"j", Duration::from_millis(300))
        .key(b"j", Duration::from_millis(300))
        .key(b"j", Duration::from_millis(800))
        .hang_up()
        .run();

    // The token authenticates; it is never echoed.
    assert!(
        !contains(&first.output, RESUME_TOKEN.as_bytes()),
        "the token must never reach the screen"
    );
    let records = verify_all(&first.output, RESUME_TOKEN);
    assert_eq!(
        records.len(),
        4,
        "one report per chapter shown (1 → 4), none for unchanged frames"
    );
    // A forged copy — same bytes, another terminal's token — is ignored.
    let other = program_resume::Token::new(RESUME_TOKEN_AFTER_RESTART).unwrap();
    let first_report = resume_reports(&first.output)[0];
    assert_eq!(
        program_resume::verify(first_report, &other, unix_now()),
        program_resume::Verdict::Ignored(program_resume::Ignored::BadMac)
    );
    assert!(
        records
            .iter()
            .all(|r| matches!(r.action, Action::Resume { .. })),
        "a hang-up is not the user quitting: no clear may be sent"
    );
    let last = records.last().expect("at least one record");
    let Action::Resume { argv, cwd } = &last.action else {
        unreachable!()
    };
    let program = std::path::Path::new(&argv[0]);
    assert!(
        program.is_absolute(),
        "argv[0] must not need PATH: {argv:?}"
    );
    assert_eq!(
        program.canonicalize().expect("argv[0] exists"),
        example_bin("program_resume").canonicalize().unwrap()
    );
    assert_eq!(&argv[1..], ["--chapter", "4"]);
    let cwd = cwd.as_ref().expect("the reader reports its directory");
    assert_eq!(cwd.canonicalize().unwrap(), start_dir);

    // Restore: exactly the recorded argv, one argument each, in the recorded
    // directory, with a fresh token. Then the user quits on purpose.
    let mut second = Script::new("program_resume")
        .env(program_resume::TOKEN_ENV, RESUME_TOKEN_AFTER_RESTART)
        .cwd(cwd)
        .settle_until(b"Resumed", Duration::from_secs(10));
    for arg in &argv[1..] {
        second = second.arg(arg.clone());
    }
    let second = second.run();
    assert!(second.exited_ok, "resumed reader exits cleanly on q");

    let screen = second.live_screen();
    let text = screen.screen().contents();
    assert!(
        text.contains("Resumed at chapter 4"),
        "the relaunched reader knows it was resumed:\n{text}"
    );
    assert!(
        text.contains("▸ 4. Rock pools"),
        "and opens chapter 4:\n{text}"
    );

    let records = verify_all(&second.output, RESUME_TOKEN_AFTER_RESTART);
    let (first_record, last_record) = (records.first().unwrap(), records.last().unwrap());
    assert_eq!(
        first_record.action, last.action,
        "the resumed process re-reports the same command, taking the record over"
    );
    assert_eq!(
        last_record.action,
        Action::Clear,
        "quitting with q clears the record"
    );
}

#[test]
fn program_resume_sends_nothing_without_a_token() {
    let run = Script::new("program_resume")
        .settle_until(b"OSC7577_TOKEN", Duration::from_secs(10))
        .run();
    assert!(run.exited_ok);
    assert!(
        resume_reports(&run.output).is_empty(),
        "no token means the terminal does not support resume: nothing may be sent"
    );
    let text = run.live_screen().screen().contents();
    assert!(text.contains("No OSC7577_TOKEN"), "{text}");
}
/// Every CSI sequence's final byte in `bytes`, in order.
fn csi_finals(bytes: &[u8]) -> Vec<(Vec<u8>, u8)> {
    let mut found = Vec::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let start = index + 2;
            let mut end = start;
            while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
                end += 1;
            }
            if end < bytes.len() {
                found.push((bytes[start..end].to_vec(), bytes[end]));
            }
            index = end;
        }
        index += 1;
    }
    found
}

#[test]
fn screen_reader_mode_speaks_plain_lines_without_painting() {
    let run = Script::new("select")
        .size(20, 60)
        .env("TUIKA_SCREEN_READER", "1")
        .key(b"\x1b[B", Duration::from_millis(400))
        .quit_with(b"\x1b")
        .run();
    let out = &run.output;
    let text = String::from_utf8_lossy(out);
    assert!(run.exited_ok, "select should exit cleanly: {text}");
    assert!(
        !contains(out, b"\x1b[?1049h"),
        "no alternate screen: {text:?}"
    );
    assert!(!contains(out, b"\x1b[?1000h"), "no mouse capture: {text:?}");
    assert!(
        !contains(out, b"\x1b[?25l"),
        "the cursor stays visible: {text:?}"
    );
    // No cursor addressing and no colour: a screen reader would read either as
    // noise. Clear-line (`K`) is the one sequence the mode writes itself, and
    // keyboard-protocol negotiation is not output a reader speaks.
    for (params, final_byte) in csi_finals(out) {
        // Private-parameter sequences (`>`, `<`, `?`, `=`) negotiate keyboard
        // and mode state; they are never painted.
        if params.first().is_some_and(|byte| b"<=>?".contains(byte)) {
            continue;
        }
        assert!(
            !matches!(
                final_byte,
                b'H' | b'f' | b'm' | b'A' | b'B' | b'C' | b'D' | b'J'
            ),
            "unexpected CSI {:?}{} in {text:?}",
            String::from_utf8_lossy(&params),
            final_byte as char
        );
    }
    // The first frame is spoken, then only what the key press changed.
    assert!(
        text.contains(", 1 of "),
        "items are spoken with positions: {text:?}"
    );
    let first = text.find("1 of").expect("first frame");
    assert!(
        text[first..].contains("2 of"),
        "the moved selection is spoken: {text:?}"
    );
}

#[test]
fn clipboard_paste_reads_the_clipboard_through_tuikas_own_reader() {
    // Typed keys, Kitty-encoded keys, and the clipboard reply all arrive on the
    // same stdin: the keys must reach the app as keys and the reply must not.
    let run = Script::new("clipboard_paste")
        .settle_until(b"press v", Duration::from_secs(5))
        .key(b"ab\x1b[99;1u", Duration::from_millis(300))
        .key(b"v", Duration::from_millis(1200))
        .run();
    assert!(run.exited_ok, "clipboard_paste should exit cleanly on q");
    let screen = run.live_screen();
    let text = screen.screen().contents();
    assert!(text.contains("text: pasted from the terminal"), "{text}");
    assert!(text.contains("typed: abc"), "{text}");
    assert!(
        !text.contains("5522") && !text.contains("status"),
        "no reply byte may leak into typed input: {text}"
    );
    assert!(
        contains(&run.output, b"\x1b]5522;type=read:id=tuika1;"),
        "the request is tagged with an id"
    );
}

#[test]
fn color_scheme_reports_switch_the_theme_without_eating_keys() {
    // The report arrives among keystrokes. crossterm would hold every byte
    // after it; tuika's decoder must hand `x` through and repaint light.
    let run = Script::new("color_scheme")
        .settle(Duration::from_millis(600))
        .settle_until(b"\x1b[?2031h", Duration::from_secs(10))
        .key(b"\x1b[?997;2n", Duration::from_millis(300))
        .key(b"x", Duration::from_millis(600))
        .run();
    assert!(run.exited_ok, "q after the report must still quit");
    assert!(contains(&run.output, b"\x1b[?2031h"), "subscribes");
    assert!(
        contains(&run.output, b"\x1b[?996n"),
        "asks for the current scheme"
    );
    let subscribed = run
        .output
        .windows(8)
        .position(|w| w == b"\x1b[?2031h")
        .expect("subscribed");
    assert!(
        run.output[subscribed..]
            .windows(8)
            .any(|w| w == b"\x1b[?2031l"),
        "unsubscribes on exit"
    );

    let parser = run.live_screen();
    let screen = parser.screen();
    let text = screen.contents();
    assert!(text.contains("Color scheme: light"), "{text}");
    assert!(text.contains("Last key: x"), "{text}");
    assert_eq!(
        screen.cell(0, 0).expect("cell").bgcolor(),
        vt100::Color::Rgb(253, 246, 227),
        "painted with the light theme"
    );
}

#[test]
fn tuikas_own_reader_reports_resizes() {
    let run = Script::new("clipboard_paste")
        .settle_until(b"press v", Duration::from_secs(5))
        .resize_to(100, 30)
        .run();
    assert!(
        run.exited_ok,
        "clipboard_paste should exit cleanly after a resize"
    );
    let mut parser = vt100::Parser::new(nz(30), nz(100), 0);
    parser.process(&run.live);
    let bottom = parser.screen().contents_between(28, 0, 28, 100);
    assert!(
        bottom.contains("v reads the clipboard"),
        "the footer follows the new height: {:?}",
        parser.screen().contents()
    );
}
