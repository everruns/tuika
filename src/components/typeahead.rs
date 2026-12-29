//! Type-to-jump for lists: [`Typeahead`].
//!
//! Typing a letter in a picker moves the highlight to the next option whose
//! label starts with it; typing quickly builds a longer prefix (`"sy"` reaches
//! Sydney past Seoul and Singapore), and pressing the same letter again cycles
//! through the options that start with it. The state is only the typed prefix
//! and when it was last extended, so it works for any list a host draws:
//! [`SelectState::handle_typeahead`](super::SelectState::handle_typeahead)
//! wires it to a select list, and [`feed`](Typeahead::feed) plus
//! [`find`](Typeahead::find) serve any other indexed list.

use std::time::{Duration, Instant};

use crate::event::{Event, KeyCode};

/// How long a pause ends the typed prefix unless [`Typeahead::timeout`] says
/// otherwise — the common platform default for list typeahead.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest prefix kept. Labels are short, and a held key that never pauses
/// should not grow the query (and every search over it) without bound.
const MAX_QUERY_CHARS: usize = 64;

/// The prefix typed into a list, and when it was last extended.
///
/// Time comes from the caller, so a host's [`Clock`](crate::Clock) keeps it
/// deterministic in tests. Matching is case-insensitive and ignores a label's
/// leading whitespace.
///
/// ```
/// use std::time::{Duration, Instant};
/// use tuika::prelude::*;
///
/// let labels = ["Dublin", "Seoul", "Singapore", "Sydney", "Tokyo"];
/// let mut state = SelectState::new();
/// let mut typeahead = Typeahead::new();
/// let now = Instant::now();
/// let key = |c| Event::Key(Key::new(KeyCode::Char(c)));
///
/// // "s" jumps to the first S; "sy" extends the prefix to Sydney.
/// state.handle_typeahead(&key('s'), &mut typeahead, &labels, now);
/// assert_eq!(state.selected(), Some(1));
/// state.handle_typeahead(&key('y'), &mut typeahead, &labels, now);
/// assert_eq!(state.selected(), Some(3));
///
/// // After a pause, "t" starts over.
/// let later = now + Duration::from_secs(2);
/// state.handle_typeahead(&key('t'), &mut typeahead, &labels, later);
/// assert_eq!(state.selected(), Some(4));
/// ```
#[derive(Clone, Debug)]
pub struct Typeahead {
    query: String,
    last: Option<Instant>,
    timeout: Duration,
}

impl Default for Typeahead {
    fn default() -> Self {
        Self::new()
    }
}

impl Typeahead {
    /// An empty prefix that resets after a one-second pause.
    pub fn new() -> Self {
        Self {
            query: String::new(),
            last: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Reset the prefix after `timeout` without a keystroke instead of one second.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The prefix typed so far (lowercased), for a host that shows it.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Forget the typed prefix, e.g. when the list closes or its items change.
    pub fn clear(&mut self) {
        self.query.clear();
        self.last = None;
    }

    /// Take a keystroke into the prefix. Returns `true` when `event` was a
    /// typeahead key, so the caller should [`find`](Self::find) and treat the
    /// key as handled.
    ///
    /// Only a printable character without Ctrl or Alt counts. A space counts
    /// only inside a prefix already being typed, so a lone Space keeps its
    /// usual meaning (toggle, confirm). A pause longer than the timeout starts
    /// a new prefix.
    pub fn feed(&mut self, event: &Event, now: Instant) -> bool {
        let Event::Key(key) = event else {
            return false;
        };
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        if !key.plain() || c.is_control() {
            return false;
        }
        let expired = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) > self.timeout);
        if expired {
            self.query.clear();
        }
        if c == ' ' && self.query.is_empty() {
            return false;
        }
        if self.query.chars().count() < MAX_QUERY_CHARS {
            self.query.extend(c.to_lowercase());
        }
        self.last = Some(now);
        true
    }

    /// The option the current prefix reaches, searching from `current` and
    /// wrapping past the end, or `None` when nothing matches.
    ///
    /// A longer prefix keeps the current option while it still matches, so
    /// typing `"sy"` after `"s"` refines rather than skips. A prefix of one
    /// letter repeated (`"s"`, `"ss"`) moves past the current option to the next
    /// one starting with that letter, which is how repeated presses cycle.
    pub fn find<S: AsRef<str>>(&self, labels: &[S], current: Option<usize>) -> Option<usize> {
        let mut chars = self.query.chars();
        let first = chars.next()?;
        let len = labels.len();
        if len == 0 {
            return None;
        }
        let cycling = chars.all(|c| c == first);
        let mut one = [0u8; 4];
        let (needle, start) = if cycling {
            let needle: &str = first.encode_utf8(&mut one);
            (needle, current.map_or(0, |current| current + 1))
        } else {
            (self.query.as_str(), current.unwrap_or(0))
        };
        (0..len)
            .map(|offset| (start + offset) % len)
            .find(|&index| starts_with_ignore_case(labels[index].as_ref(), needle))
    }
}

/// Whether `label`, past its leading whitespace, starts with the lowercased
/// `prefix`, comparing case-insensitively one character at a time.
fn starts_with_ignore_case(label: &str, prefix: &str) -> bool {
    let mut label = label.trim_start().chars().flat_map(char::to_lowercase);
    prefix.chars().all(|want| label.next() == Some(want))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Key, KeyCode};

    const CITIES: [&str; 6] = [
        "Tokyo",
        "Dublin",
        "Frankfurt",
        "Seoul",
        "Singapore",
        "Sydney",
    ];

    fn key(c: char) -> Event {
        Event::Key(Key::new(KeyCode::Char(c)))
    }

    fn typed(typeahead: &mut Typeahead, text: &str, now: Instant) {
        for c in text.chars() {
            assert!(typeahead.feed(&key(c), now), "{c:?} is a typeahead key");
        }
    }

    #[test]
    fn prefix_refines_from_the_current_option() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        typed(&mut typeahead, "s", now);
        assert_eq!(typeahead.find(&CITIES, Some(0)), Some(3));
        typed(&mut typeahead, "i", now);
        assert_eq!(typeahead.find(&CITIES, Some(3)), Some(4));
        typed(&mut typeahead, "n", now);
        assert_eq!(
            typeahead.find(&CITIES, Some(4)),
            Some(4),
            "still matches, stays"
        );
    }

    #[test]
    fn repeated_letter_cycles_and_wraps() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        let mut at = Some(0);
        let mut seen = Vec::new();
        for _ in 0..4 {
            typed(&mut typeahead, "s", now);
            at = typeahead.find(&CITIES, at);
            seen.push(at.unwrap());
        }
        assert_eq!(seen, [3, 4, 5, 3]);
    }

    #[test]
    fn pause_starts_a_new_prefix() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new().timeout(Duration::from_millis(500));
        typed(&mut typeahead, "s", now);
        typed(&mut typeahead, "d", now + Duration::from_millis(600));
        assert_eq!(typeahead.query(), "d");
        assert_eq!(typeahead.find(&CITIES, Some(3)), Some(1));
    }

    #[test]
    fn case_and_leading_space_are_ignored() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        typed(&mut typeahead, "FR", now);
        assert_eq!(typeahead.query(), "fr");
        assert_eq!(typeahead.find(&["  alpha", "  frankfurt"], None), Some(1));
    }

    #[test]
    fn non_typeahead_keys_are_left_alone() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        assert!(!typeahead.feed(&Event::Key(Key::new(KeyCode::Down)), now));
        assert!(!typeahead.feed(
            &Event::Key(Key {
                ctrl: true,
                ..Key::new(KeyCode::Char('s'))
            }),
            now
        ));
        // A lone space keeps its meaning; inside a prefix it is part of it.
        assert!(!typeahead.feed(&key(' '), now));
        typed(&mut typeahead, "new", now);
        assert!(typeahead.feed(&key(' '), now));
        assert_eq!(typeahead.find(&["New Delhi", "New York"], None), Some(0));
        typed(&mut typeahead, "y", now);
        assert_eq!(typeahead.find(&["New Delhi", "New York"], Some(0)), Some(1));
    }

    #[test]
    fn query_length_is_bounded() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        typed(&mut typeahead, &"a".repeat(MAX_QUERY_CHARS + 10), now);
        assert_eq!(typeahead.query().chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn no_match_and_empty_lists_find_nothing() {
        let now = Instant::now();
        let mut typeahead = Typeahead::new();
        assert_eq!(typeahead.find(&CITIES, Some(0)), None, "empty prefix");
        typed(&mut typeahead, "zz", now);
        assert_eq!(typeahead.find(&CITIES, Some(0)), None);
        let none: [&str; 0] = [];
        assert_eq!(typeahead.find(&none, None), None);
    }
}
