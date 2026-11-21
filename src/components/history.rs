//! Prompt history for text inputs: Up/Down recall that keeps the draft, and
//! reverse incremental search.
//!
//! [`InputHistory`] sits *in front of* an input state. A host routes each event
//! to the history first and hands the rest to the input:
//!
//! ```
//! use tuika::prelude::*;
//!
//! let mut history = InputHistory::new();
//! history.push("cargo test");
//! history.push("cargo build");
//!
//! let mut input = TextAreaState::from_text("draft");
//! let up = Event::Key(Key::new(KeyCode::Up));
//! assert_eq!(history.handle(&mut input, &up), InputOutcome::Changed);
//! assert_eq!(input.text(), "cargo build");
//!
//! // Down past the newest entry brings the draft back.
//! let down = Event::Key(Key::new(KeyCode::Down));
//! let _ = history.handle(&mut input, &down);
//! assert_eq!(input.text(), "draft");
//! ```
//!
//! Where entries persist is the host's choice: tuika does no file I/O, so a
//! [`HistoryStore`] the host implements loads them at startup and saves each new
//! one.

use super::{SingleLineInputState, TextAreaState, TextInputState};
use crate::event::{Event, InputOutcome, Key, KeyCode};

/// Entries kept by default; the oldest go first.
const DEFAULT_LIMIT: usize = 1000;

/// Where an [`InputHistory`]'s entries live between runs — a file, a database,
/// a per-project key. The host implements it; tuika never touches storage.
pub trait HistoryStore {
    /// Every stored entry, oldest first.
    fn load(&mut self) -> Vec<String>;
    /// Persist one newly submitted entry.
    fn save(&mut self, entry: &str);
}

/// An input whose text [`InputHistory`] can replace and whose cursor it can
/// ask about. Implemented for [`TextInputState`], [`TextAreaState`], and
/// [`SingleLineInputState`].
pub trait HistoryTarget {
    /// The current text.
    fn history_text(&self) -> String;
    /// Replace the text, cursor at the end.
    fn set_history_text(&mut self, text: &str);
    /// Whether the cursor is on the first and the last row, so Up and Down
    /// recall history only from the input's edges and move the cursor
    /// otherwise.
    fn cursor_on_edges(&self) -> (bool, bool);
    /// Pass an event the history did not take to the input.
    fn handle_input(&mut self, event: &Event) -> InputOutcome;
}

impl HistoryTarget for TextInputState {
    fn history_text(&self) -> String {
        self.text()
    }
    fn set_history_text(&mut self, text: &str) {
        self.set_text(text);
    }
    fn cursor_on_edges(&self) -> (bool, bool) {
        let row = self.cursor().0;
        (row == 0, row + 1 == self.line_count())
    }
    fn handle_input(&mut self, event: &Event) -> InputOutcome {
        self.handle(event)
    }
}

impl HistoryTarget for TextAreaState {
    fn history_text(&self) -> String {
        self.text()
    }
    fn set_history_text(&mut self, text: &str) {
        // Through `set_text`, so a recall is one undo step like any edit.
        self.set_text(text);
    }
    fn cursor_on_edges(&self) -> (bool, bool) {
        self.cursor_on_edge_rows()
    }
    fn handle_input(&mut self, event: &Event) -> InputOutcome {
        self.handle(event)
    }
}

impl HistoryTarget for SingleLineInputState {
    fn history_text(&self) -> String {
        self.text().to_string()
    }
    fn set_history_text(&mut self, text: &str) {
        self.set_text(text);
    }
    fn cursor_on_edges(&self) -> (bool, bool) {
        (true, true)
    }
    fn handle_input(&mut self, event: &Event) -> InputOutcome {
        self.handle(event)
    }
}

/// An in-progress reverse search.
#[derive(Clone, Debug, Default)]
struct Search {
    query: String,
    /// Index of the entry shown, if the query matches one.
    found: Option<usize>,
}

/// Submitted entries plus the browse and search position over them.
///
/// - **Recall.** `↑` on the input's first row steps to older entries and `↓`
///   on its last row to newer ones. The text being written is kept as a draft
///   and comes back past the newest entry. Editing a recalled entry makes it
///   the new draft.
/// - **Reverse search.** `Ctrl+R` starts it; typing narrows it, and each
///   further `Ctrl+R` finds an older match (`Ctrl+S` a newer one). The match
///   shows in the input as it is found. `Enter` keeps it, `Esc` or `Ctrl+G`
///   restores the draft, and any other key keeps it and goes on to the input.
///   Render the prompt from [`search_query`](Self::search_query) and
///   [`search_failed`](Self::search_failed).
///
/// [`push`](Self::push) records a submitted entry, skipping blank text and an
/// exact repeat of the newest entry.
///
/// ![input history demo](https://raw.githubusercontent.com/everruns/tuika/main/docs/demos/input_history.gif)
pub struct InputHistory {
    entries: Vec<String>,
    limit: usize,
    /// Entry being shown while browsing.
    browsing: Option<usize>,
    /// Text the user was writing before browsing or searching began.
    draft: Option<String>,
    search: Option<Search>,
    store: Option<Box<dyn HistoryStore + Send>>,
}

impl Default for InputHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for InputHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputHistory")
            .field("entries", &self.entries.len())
            .field("limit", &self.limit)
            .field("browsing", &self.browsing)
            .field("searching", &self.search.is_some())
            .field("store", &self.store.is_some())
            .finish()
    }
}

impl InputHistory {
    /// An empty history kept in memory.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            limit: DEFAULT_LIMIT,
            browsing: None,
            draft: None,
            search: None,
            store: None,
        }
    }

    /// A history seeded from `store`, which also receives every new entry.
    pub fn with_store(store: impl HistoryStore + Send + 'static) -> Self {
        let mut store = Box::new(store);
        let mut history = Self::new();
        history.entries = store.load();
        history.trim();
        history.store = Some(store);
        history
    }

    /// Keep at most `limit` entries (at least one); older ones are dropped.
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit.max(1);
        self.trim();
        self
    }

    fn trim(&mut self) {
        if self.entries.len() > self.limit {
            let extra = self.entries.len() - self.limit;
            self.entries.drain(..extra);
        }
    }

    /// Every entry, oldest first.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Record a submitted entry and stop browsing. Returns whether it was
    /// added: blank text and a repeat of the newest entry are not.
    pub fn push(&mut self, entry: &str) -> bool {
        self.reset();
        if entry.trim().is_empty() || self.entries.last().is_some_and(|last| last == entry) {
            return false;
        }
        self.entries.push(entry.to_string());
        self.trim();
        if let Some(store) = &mut self.store {
            store.save(entry);
        }
        true
    }

    /// Stop browsing or searching without touching the input. Call it after a
    /// submit if the host does not [`push`](Self::push).
    pub fn reset(&mut self) {
        self.browsing = None;
        self.draft = None;
        self.search = None;
    }

    /// Whether a recalled entry is showing.
    pub fn is_browsing(&self) -> bool {
        self.browsing.is_some()
    }

    /// Whether a reverse search is in progress.
    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    /// The reverse-search query, while searching.
    pub fn search_query(&self) -> Option<&str> {
        self.search.as_ref().map(|s| s.query.as_str())
    }

    /// Whether the current search query matches nothing — the cue a prompt
    /// shows as `failing reverse-i-search`.
    pub fn search_failed(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|s| !s.query.is_empty() && s.found.is_none())
    }

    /// The entry the current search shows, if any.
    pub fn search_match(&self) -> Option<&str> {
        let found = self.search.as_ref()?.found?;
        self.entries.get(found).map(String::as_str)
    }

    /// The entry before the one showing (the newest when not browsing),
    /// saving `current` as the draft when browsing starts. `None` at the
    /// oldest entry or with no history.
    pub fn previous(&mut self, current: &str) -> Option<&str> {
        self.sync_draft(current);
        let index = match self.browsing {
            Some(0) => return None,
            Some(i) => i - 1,
            None => self.entries.len().checked_sub(1)?,
        };
        if self.browsing.is_none() {
            self.draft = Some(current.to_string());
        }
        self.browsing = Some(index);
        Some(&self.entries[index])
    }

    /// The entry after the one showing, or the saved draft past the newest.
    /// `None` when not browsing.
    pub fn next(&mut self, current: &str) -> Option<String> {
        self.sync_draft(current);
        let index = self.browsing?;
        if index + 1 < self.entries.len() {
            self.browsing = Some(index + 1);
            Some(self.entries[index + 1].clone())
        } else {
            self.browsing = None;
            Some(self.draft.take().unwrap_or_default())
        }
    }

    /// An edited recall stops being a recall: it becomes the new draft.
    fn sync_draft(&mut self, current: &str) {
        if let Some(i) = self.browsing
            && self.entries.get(i).is_none_or(|entry| entry != current)
        {
            self.browsing = None;
            self.draft = None;
        }
    }

    /// Route `event` through history, then on to `target` if history does not
    /// take it.
    ///
    /// Returns [`InputOutcome::Changed`] when history replaced the text or
    /// changed the search, [`InputOutcome::Consumed`] when a history key was at
    /// its bound (Up at the oldest entry), and otherwise whatever `target`
    /// returned.
    pub fn handle<T: HistoryTarget + ?Sized>(
        &mut self,
        target: &mut T,
        event: &Event,
    ) -> InputOutcome {
        if self.search.is_some() {
            return self.handle_search(target, event);
        }
        let Event::Key(key) = event else {
            return target.handle_input(event);
        };
        let plain = !key.ctrl && !key.alt && !key.shift;
        match key.code {
            KeyCode::Char('r') if key.ctrl && !key.alt => {
                self.start_search(target);
                InputOutcome::Changed
            }
            KeyCode::Up if plain && target.cursor_on_edges().0 => {
                let current = target.history_text();
                match self.previous(&current).map(str::to_string) {
                    Some(entry) => {
                        target.set_history_text(&entry);
                        InputOutcome::Changed
                    }
                    None if self.browsing.is_some() => InputOutcome::Consumed,
                    None => target.handle_input(event),
                }
            }
            KeyCode::Down if plain && self.browsing.is_some() && target.cursor_on_edges().1 => {
                let current = target.history_text();
                match self.next(&current) {
                    Some(entry) => {
                        target.set_history_text(&entry);
                        InputOutcome::Changed
                    }
                    None => target.handle_input(event),
                }
            }
            _ => target.handle_input(event),
        }
    }

    fn start_search<T: HistoryTarget + ?Sized>(&mut self, target: &T) {
        let current = target.history_text();
        self.sync_draft(&current);
        if self.browsing.is_none() {
            self.draft = Some(current);
        }
        self.browsing = None;
        self.search = Some(Search::default());
    }

    fn handle_search<T: HistoryTarget + ?Sized>(
        &mut self,
        target: &mut T,
        event: &Event,
    ) -> InputOutcome {
        let Event::Key(key) = event else {
            // A paste or click ends the search on the match, then applies.
            self.finish_search();
            return target.handle_input(event);
        };
        let Key { ctrl, alt, .. } = *key;
        match key.code {
            KeyCode::Char('r') if ctrl && !alt => self.step_search(target, true),
            KeyCode::Char('s') if ctrl && !alt => self.step_search(target, false),
            KeyCode::Char('g') if ctrl && !alt => {
                self.cancel_search(target);
                InputOutcome::Changed
            }
            KeyCode::Esc => {
                self.cancel_search(target);
                InputOutcome::Changed
            }
            KeyCode::Enter if !ctrl && !alt => {
                self.finish_search();
                InputOutcome::Changed
            }
            KeyCode::Backspace if !ctrl && !alt => {
                let mut search = self.search.take().unwrap_or_default();
                if search.query.pop().is_none() {
                    self.search = Some(search);
                    return InputOutcome::Consumed;
                }
                // A shorter query matches at least what the longer one did;
                // search again from the newest so the best match shows.
                search.found = None;
                self.search = Some(search);
                self.find(target, None, true);
                InputOutcome::Changed
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                let from = self.search.as_ref().and_then(|s| s.found);
                if let Some(search) = &mut self.search {
                    search.query.push(c);
                }
                // Typing narrows from the current match, so it stays put
                // while it still fits.
                self.find(target, from.map(|i| i + 1), true);
                InputOutcome::Changed
            }
            _ => {
                self.finish_search();
                target.handle_input(event)
            }
        }
    }

    fn step_search<T: HistoryTarget + ?Sized>(
        &mut self,
        target: &mut T,
        older: bool,
    ) -> InputOutcome {
        let Some(found) = self.search.as_ref().map(|s| s.found) else {
            return InputOutcome::Ignored;
        };
        let start = match (found, older) {
            (Some(i), true) => Some(i),
            (Some(i), false) => Some(i + 1),
            (None, _) => None,
        };
        let before = found;
        self.find(target, start, older);
        let after = self.search.as_ref().and_then(|s| s.found);
        if after == before || after.is_none() {
            // Nothing further: keep showing the last match.
            if let Some(search) = &mut self.search {
                search.found = before.or(after);
            }
            InputOutcome::Consumed
        } else {
            InputOutcome::Changed
        }
    }

    /// Find the nearest entry containing the query, searching older entries
    /// from just below `before` (newest when `None`), or newer ones from
    /// `before`, and show it in `target`.
    fn find<T: HistoryTarget + ?Sized>(
        &mut self,
        target: &mut T,
        before: Option<usize>,
        older: bool,
    ) {
        let Some(search) = &mut self.search else {
            return;
        };
        let query = search.query.as_str();
        let len = self.entries.len();
        let hit = if older {
            let end = before.unwrap_or(len).min(len);
            (0..end).rev().find(|&i| self.entries[i].contains(query))
        } else {
            let start = before.unwrap_or(len).min(len);
            (start..len).find(|&i| self.entries[i].contains(query))
        };
        search.found = hit;
        if let Some(i) = hit {
            target.set_history_text(&self.entries[i]);
        }
    }

    fn finish_search(&mut self) {
        self.search = None;
        self.draft = None;
        self.browsing = None;
    }

    fn cancel_search<T: HistoryTarget + ?Sized>(&mut self, target: &mut T) {
        let draft = self.draft.take().unwrap_or_default();
        let showing_match = self.search.as_ref().is_some_and(|s| s.found.is_some());
        self.search = None;
        self.browsing = None;
        if showing_match || target.history_text() != draft {
            target.set_history_text(&draft);
        }
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
