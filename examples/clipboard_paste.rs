//! Read the clipboard from inside a running app.
//!
//! Run with `cargo run --example clipboard_paste` in a terminal that speaks the
//! OSC 5522 clipboard protocol (Kitty). Press `v` to read the clipboard: text
//! is shown, an image is reported by type and size. Type anything else to see
//! it echoed, which shows the runner's own input reader at work. `q` or `Esc`
//! quits.

use std::io;

use tuika::prelude::*;
use tuika::runner::ClipboardHandle;
use tuika::term::clipboard_read::{ClipboardData, ReadError, ReadRequest};

mod support;

struct App {
    clipboard: ClipboardHandle,
    status: String,
    typed: String,
}

fn describe(data: &ClipboardData) -> String {
    if let Some(text) = data.text() {
        let first = text.lines().next().unwrap_or("");
        return format!("text: {first}");
    }
    let types = data.mime_types();
    match types.first() {
        Some(mime) => format!("{mime}: {} bytes", data.get(mime).map_or(0, <[u8]>::len)),
        None => "the clipboard is empty".into(),
    }
}

fn explain(error: &ReadError) -> String {
    match error {
        ReadError::Denied => "the read was not allowed".into(),
        ReadError::Unavailable => "this terminal cannot read the clipboard".into(),
        ReadError::Busy => "a read is already in progress".into(),
        ReadError::Timeout => "the terminal did not answer".into(),
        other => format!("read failed: {other:?}"),
    }
}

fn main() -> io::Result<()> {
    let cli = support::Cli::parse()?;
    let runner = Runner::new(RunnerConfig::default());
    let mut app = App {
        clipboard: runner.clipboard_handle(),
        status: "press v to read the clipboard".into(),
        typed: String::new(),
    };

    runner.run(
        &cli.theme,
        from_fn(
            &mut app,
            |app, _frame| {
                let status = app.status.clone();
                let typed = format!("typed: {}", app.typed);
                view! {
                    col(padding = Padding::all(1)) {
                        fixed(3) {
                            boxed(title = " clipboard ") { text(status) }
                        }
                        fixed(1) { text(typed) }
                        grow(1) { spacer() }
                        fixed(1) { text("v reads the clipboard · q or esc quits") }
                    }
                }
            },
            |app, signal| match signal {
                Signal::Event(Event::Key(key)) if key.plain() => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => UpdateResult::Exit,
                    KeyCode::Char('v') => {
                        app.clipboard
                            .read(ReadRequest::mime_types(["text/plain", "image/png"]));
                        app.status = "reading…".into();
                        UpdateResult::Dirty
                    }
                    KeyCode::Char(c) => {
                        app.typed.push(c);
                        UpdateResult::Dirty
                    }
                    _ => UpdateResult::Clean,
                },
                Signal::Event(Event::Clipboard(result)) => {
                    app.status = match &result {
                        Ok(data) => describe(data),
                        Err(error) => explain(error),
                    };
                    UpdateResult::Dirty
                }
                _ => UpdateResult::Clean,
            },
        ),
    )
}
