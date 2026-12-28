use std::time::Duration;
use tuika::access::{Node, Role, Semantic};
use tuika::prelude::*;
use tuika::testing::{TestClock, TestHarness, TestSession, TestStep};

struct Prompt {
    time: TestClock,
    draft: String,
}

impl Application<String> for Prompt {
    fn update(&mut self, signal: Signal<String>) -> UpdateResult {
        match signal {
            Signal::Tick => self
                .draft
                .push_str(&self.time.elapsed().as_millis().to_string()),
            Signal::Event(Event::Key(key)) => match key.code {
                KeyCode::Char(ch) => self.draft.push(ch),
                _ => return UpdateResult::Exit,
            },
            Signal::Event(Event::Paste(text)) => self.draft.push_str(&text),
            Signal::Message(text) => self.draft = text,
            Signal::Event(Event::Mouse(_)) => {
                self.draft.clear();
                return UpdateResult::Consumed;
            }
            _ => return UpdateResult::Clean,
        }
        UpdateResult::Dirty
    }
    fn view(&self, frame: u64) -> ScopedElement<'_> {
        element(
            Semantic::new(Text::raw(format!("{frame} {}", self.draft))).node(
                Node::new(Role::TextInput, "Draft")
                    .focused(true)
                    .value(&self.draft),
            ),
        )
    }
}

fn session() -> TestSession<Prompt, String> {
    TestSession::new(|time| {
        TestHarness::new(
            Prompt {
                time,
                draft: String::new(),
            },
            16,
            1,
        )
    })
}

#[test]
fn replay_matches_cells_and_focus_through_exit() {
    let mut app = session();
    app.assert_visible("0 ");
    app.assert_in_bounds(Rect::new(0, 0, 16, 1));
    app.step(TestStep::Message("A".into()));
    app.type_text("bc");
    app.paste("dé");
    app.advance(Duration::from_millis(25));
    app.advance(Duration::from_millis(7));
    app.assert_visible("6 Abcdé2532");
    app.assert_focused("Draft");
    assert_eq!(
        app.document().focused().unwrap().value.as_deref(),
        Some("Abcdé2532")
    );
    let before = app.snapshot();
    app.step(TestStep::Event(Event::Mouse(Mouse::at(
        MouseKind::Moved,
        0,
        0,
    ))));
    assert!(app.state().draft.is_empty());
    assert_eq!(app.snapshot(), before);
    app.resize(4, 1);
    assert_eq!(app.snapshot(), "7   ");
    assert_eq!(app.press(KeyCode::Enter), UpdateResult::Exit);
    app.type_text("ignored");
    assert_eq!(app.recording().len(), 9);
    let mut fresh = session();
    fresh.replay(app.recording());
    assert_eq!(fresh.snapshot(), app.snapshot());
    assert_eq!(fresh.document(), app.document());
    assert_eq!(fresh.state().time.elapsed(), Duration::from_millis(32));
}

#[test]
fn zero_size_drops_focus_until_repaint() {
    let mut app = session();
    app.resize(0, 0);
    assert!(app.document().focused().is_none());
    app.resize(16, 1);
    app.assert_focused("Draft");
}

#[test]
#[should_panic(expected = "outside")]
fn detects_partial_clipping_after_resize() {
    let mut app = session();
    app.resize(3, 1);
    app.assert_in_bounds(Rect::new(2, 0, 2, 1));
}
