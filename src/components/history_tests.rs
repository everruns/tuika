use super::*;
use std::sync::{Arc, Mutex};

fn key(code: KeyCode) -> Event {
    Event::Key(Key::new(code))
}

fn ctrl(c: char) -> Event {
    Event::Key(Key {
        code: KeyCode::Char(c),
        ctrl: true,
        alt: false,
        shift: false,
    })
}

fn history(entries: &[&str]) -> InputHistory {
    let mut history = InputHistory::new();
    for entry in entries {
        assert!(history.push(entry));
    }
    history
}

#[test]
fn up_and_down_walk_entries_and_restore_the_draft() {
    let mut history = history(&["one", "two", "three"]);
    let mut input = TextInputState::from_text("draft");
    let up = key(KeyCode::Up);
    let down = key(KeyCode::Down);

    assert_eq!(history.handle(&mut input, &up), InputOutcome::Changed);
    assert_eq!(input.text(), "three");
    assert!(history.is_browsing());
    let _ = history.handle(&mut input, &up);
    let _ = history.handle(&mut input, &up);
    assert_eq!(input.text(), "one");
    assert_eq!(history.handle(&mut input, &up), InputOutcome::Consumed);
    assert_eq!(input.text(), "one");

    let _ = history.handle(&mut input, &down);
    assert_eq!(input.text(), "two");
    let _ = history.handle(&mut input, &down);
    let _ = history.handle(&mut input, &down);
    assert_eq!(input.text(), "draft");
    assert!(!history.is_browsing());
    // Down with nothing to recall goes to the input (the cursor moves).
    assert_eq!(input.cursor(), (0, 5));
    input.set_cursor(0, 0);
    assert_eq!(history.handle(&mut input, &down), InputOutcome::Changed);
    assert_eq!(input.cursor(), (0, 5));
}

#[test]
fn up_with_no_history_moves_the_cursor_instead() {
    let mut history = InputHistory::new();
    let mut input = TextInputState::from_text("abc");
    assert_eq!(
        history.handle(&mut input, &key(KeyCode::Up)),
        InputOutcome::Changed
    );
    assert_eq!(input.cursor(), (0, 0));
}

#[test]
fn recall_only_leaves_a_multi_line_input_from_its_edges() {
    let mut history = history(&["old"]);
    let mut input = TextAreaState::from_text("line one\nline two");
    // Cursor on the last row: Up moves within the text.
    let _ = history.handle(&mut input, &key(KeyCode::Up));
    assert_eq!(input.text(), "line one\nline two");
    assert_eq!(input.cursor().0, 0);
    // From the first row it recalls.
    let _ = history.handle(&mut input, &key(KeyCode::Up));
    assert_eq!(input.text(), "old");
    // Recall is one undo step on a TextArea.
    assert!(input.undo());
    assert_eq!(input.text(), "line one\nline two");
}

#[test]
fn editing_a_recalled_entry_makes_it_the_draft() {
    let mut history = history(&["one", "two"]);
    let mut input = TextInputState::new();
    let _ = history.handle(&mut input, &key(KeyCode::Up));
    let _ = history.handle(&mut input, &key(KeyCode::Char('!')));
    assert_eq!(input.text(), "two!");
    // Up now starts browsing afresh with "two!" as the draft.
    let _ = history.handle(&mut input, &key(KeyCode::Up));
    assert_eq!(input.text(), "two");
    let _ = history.handle(&mut input, &key(KeyCode::Down));
    assert_eq!(input.text(), "two!");
}

#[test]
fn push_skips_blanks_and_repeats_and_respects_the_limit() {
    let mut history = InputHistory::new().with_limit(2);
    assert!(!history.push("   "));
    assert!(history.push("a"));
    assert!(!history.push("a"));
    assert!(history.push("b"));
    assert!(history.push("a"));
    assert_eq!(history.entries(), ["b", "a"]);
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<String>>>);

impl HistoryStore for Shared {
    fn load(&mut self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn save(&mut self, entry: &str) {
        self.0.lock().unwrap().push(entry.to_string());
    }
}

#[test]
fn a_store_seeds_and_receives_entries() {
    let store = Shared::default();
    store
        .0
        .lock()
        .unwrap()
        .extend(["x".to_string(), "y".to_string()]);
    let mut history = InputHistory::with_store(store.clone());
    assert_eq!(history.entries(), ["x", "y"]);
    history.push("z");
    assert_eq!(*store.0.lock().unwrap(), ["x", "y", "z"]);
}

#[test]
fn reverse_search_narrows_steps_and_accepts() {
    let mut history = history(&["cargo build", "git status", "cargo test", "ls"]);
    let mut input = SingleLineInputState::from_text("draft");

    assert_eq!(
        history.handle(&mut input, &ctrl('r')),
        InputOutcome::Changed
    );
    assert_eq!(history.search_query(), Some(""));
    for c in "car".chars() {
        let _ = history.handle(&mut input, &key(KeyCode::Char(c)));
    }
    assert_eq!(input.text(), "cargo test");
    assert_eq!(history.search_match(), Some("cargo test"));
    // Ctrl+R again: the older match.
    assert_eq!(
        history.handle(&mut input, &ctrl('r')),
        InputOutcome::Changed
    );
    assert_eq!(input.text(), "cargo build");
    // No older match: stays put.
    assert_eq!(
        history.handle(&mut input, &ctrl('r')),
        InputOutcome::Consumed
    );
    assert_eq!(input.text(), "cargo build");
    // Ctrl+S goes back to the newer one.
    let _ = history.handle(&mut input, &ctrl('s'));
    assert_eq!(input.text(), "cargo test");

    assert_eq!(
        history.handle(&mut input, &key(KeyCode::Enter)),
        InputOutcome::Changed
    );
    assert!(!history.is_searching());
    assert_eq!(input.text(), "cargo test");
    // Enter after the search is an ordinary submit.
    assert_eq!(
        history.handle(&mut input, &key(KeyCode::Enter)),
        InputOutcome::Submitted
    );
}

#[test]
fn reverse_search_failure_backspace_and_cancel() {
    let mut history = history(&["alpha", "beta"]);
    let mut input = TextInputState::from_text("draft");
    let _ = history.handle(&mut input, &ctrl('r'));
    for c in "alz".chars() {
        let _ = history.handle(&mut input, &key(KeyCode::Char(c)));
    }
    assert!(history.search_failed());
    assert_eq!(input.text(), "alpha", "the last match stays visible");
    let _ = history.handle(&mut input, &key(KeyCode::Backspace));
    assert!(!history.search_failed());
    assert_eq!(history.search_query(), Some("al"));

    assert_eq!(
        history.handle(&mut input, &key(KeyCode::Esc)),
        InputOutcome::Changed
    );
    assert!(!history.is_searching());
    assert_eq!(input.text(), "draft");
}

#[test]
fn another_key_ends_the_search_and_reaches_the_input() {
    let mut history = history(&["hello"]);
    let mut input = TextAreaState::new();
    let _ = history.handle(&mut input, &ctrl('r'));
    let _ = history.handle(&mut input, &key(KeyCode::Char('h')));
    assert_eq!(input.text(), "hello");
    let _ = history.handle(&mut input, &key(KeyCode::Home));
    assert!(!history.is_searching());
    assert_eq!(input.cursor(), (0, 0));
    // A paste also ends it and applies.
    let _ = history.handle(&mut input, &ctrl('r'));
    let _ = history.handle(&mut input, &Event::Paste("> ".into()));
    assert!(!history.is_searching());
    assert_eq!(input.text(), "> hello");
}

#[test]
fn ctrl_r_without_history_still_opens_an_empty_search() {
    let mut history = InputHistory::new();
    let mut input = TextInputState::from_text("x");
    let _ = history.handle(&mut input, &ctrl('r'));
    let _ = history.handle(&mut input, &key(KeyCode::Char('q')));
    assert!(history.search_failed());
    assert_eq!(input.text(), "x");
    let _ = history.handle(&mut input, &ctrl('g'));
    assert_eq!(input.text(), "x");
}

#[test]
fn push_resets_browsing() {
    let mut history = history(&["a", "b"]);
    let mut input = TextInputState::new();
    let _ = history.handle(&mut input, &key(KeyCode::Up));
    history.push(&input.text());
    assert!(!history.is_browsing());
    assert_eq!(history.entries(), ["a", "b"]);
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            prop::sample::select(vec!['a', 'b', ' ', '世']).prop_map(|c| key(KeyCode::Char(c))),
            Just(key(KeyCode::Up)),
            Just(key(KeyCode::Down)),
            Just(key(KeyCode::Enter)),
            Just(key(KeyCode::Esc)),
            Just(key(KeyCode::Backspace)),
            Just(ctrl('r')),
            Just(ctrl('s')),
            Just(ctrl('g')),
            Just(Event::Paste("x\ny".into())),
        ]
    }

    proptest! {
        /// Any key stream leaves the input's cursor addressable and the search
        /// match, when there is one, a real entry.
        #[test]
        fn history_never_corrupts_the_input(events in prop::collection::vec(event(), 0..60)) {
            let mut history = history(&["ab", "b a", "世界", "a\nb"]);
            let mut input = TextAreaState::new();
            for event in &events {
                if history.handle(&mut input, event) == InputOutcome::Submitted {
                    history.push(&input.text());
                    input.clear();
                }
                let (row, col) = input.cursor();
                prop_assert!(row < input.line_count());
                let text = input.text();
                prop_assert!(col <= text.split('\n').nth(row).unwrap().chars().count());
                if let Some(found) = history.search_match() {
                    prop_assert!(history.entries().iter().any(|e| e == found));
                }
            }
        }
    }
}
