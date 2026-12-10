//! A list a screen reader can read: run it on a Linux desktop with Orca on.
//!
//! ```text
//! cargo run -p tuika-accesskit --example orca_list
//! ```
//!
//! Up/Down (or j/k) move the selection, Enter picks, q/Esc quits. Orca speaks
//! each item as the selection moves, from the AT-SPI tree this crate publishes
//! rather than from the terminal's text.

use std::io;
use std::sync::Arc;

use tuika::access::{self, Semantic};
use tuika::prelude::*;
use tuika_accesskit::AccessKitBridge;

const ITEMS: [&str; 4] = ["Apples", "Bananas", "Cherries", "Dates"];

struct Picker {
    selection: SelectState,
    picked: Option<usize>,
}

fn scene(state: &Picker) -> Element {
    let rows = ITEMS.iter().map(|item| Line::from(*item)).collect();
    let status = match state.picked {
        Some(index) => format!("Picked {}", ITEMS[index]),
        None => "Pick a fruit".to_owned(),
    };
    view! {
        col {
            fixed(1) { node(Semantic::new(Text::raw(status)).role(access::Role::Status)) }
            fixed(4) { node(SelectList::new(rows, &state.selection)) }
            fixed(1) { node(Text::raw("↑↓ move · Enter pick · q quit")) }
        }
    }
}

fn update(state: &mut Picker, signal: Signal) -> UpdateResult {
    let Signal::Event(Event::Key(key)) = signal else {
        return UpdateResult::Clean;
    };
    let len = ITEMS.len();
    let at = state.selection.selected().unwrap_or(0);
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return UpdateResult::Exit,
        KeyCode::Down | KeyCode::Char('j') => state.selection.select(Some((at + 1).min(len - 1))),
        KeyCode::Up | KeyCode::Char('k') => state.selection.select(Some(at.saturating_sub(1))),
        KeyCode::Enter => state.picked = Some(at),
        _ => return UpdateResult::Clean,
    }
    UpdateResult::Dirty
}

fn main() -> io::Result<()> {
    let mut state = Picker {
        selection: SelectState::new(),
        picked: None,
    };
    let theme = Theme::default();
    Runner::new(RunnerConfig::default())
        .with_access_bridge(Arc::new(AccessKitBridge::new("Fruit picker")))
        .run(&theme, from_fn(&mut state, |state, _| scene(state), update))
}
