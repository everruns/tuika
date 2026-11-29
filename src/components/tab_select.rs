//! [`TabSelect`] — a horizontal segmented control that *selects a value*.
//!
//! Where [`Tabs`](crate::Tabs) is navigation chrome (a strip you move a focus
//! ring across, the host deciding what a switch means), `TabSelect` is an input:
//! moving the cursor changes the selected value immediately, and Enter/Space
//! activates it. Its [`handle`](TabSelectState::handle) returns the shared
//! [`InputOutcome`] contract so the host can react to a change versus an
//! activation — the value-select analog of OpenTUI's `TabSelect`.

use crate::access::{Node, Role, line_text};
use crate::geometry::Rect;
use crate::style::{Modifier, Style};
use crate::text::Line;

use crate::components::text::line_width;
use crate::components::{ClickAction, OptionHits};
use crate::event::{Event, InputOutcome, KeyCode};
use crate::geometry::Size;
use crate::surface::Surface;
use crate::view::{RenderCtx, View};

/// Host-owned selected-option state for a [`TabSelect`].
#[derive(Clone, Copy, Debug, Default)]
pub struct TabSelectState {
    selected: usize,
}

impl TabSelectState {
    /// A state with the first option selected.
    pub fn new() -> Self {
        Self::default()
    }

    /// A state with `index` selected.
    pub fn with_selected(index: usize) -> Self {
        Self { selected: index }
    }

    /// The selected option index.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Select `index`, clamped to `len` options.
    pub fn select(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
    }

    /// Apply a key over `len` options: Left/BackTab and Right/Tab move the
    /// selection (wrapping), Enter/Space activates the current option. Wrapping
    /// navigation reports [`InputOutcome::Changed`]; activation reports
    /// [`InputOutcome::Submitted`]; anything else is [`InputOutcome::Ignored`].
    pub fn handle(&mut self, event: &Event, len: usize) -> InputOutcome {
        if len == 0 {
            return InputOutcome::Ignored;
        }
        let Event::Key(key) = event else {
            return InputOutcome::Ignored;
        };
        if !key.plain() {
            return InputOutcome::Ignored;
        }
        let before = self.selected;
        match key.code {
            KeyCode::Left | KeyCode::BackTab => {
                self.selected = self.selected.min(len - 1);
                self.selected = self.selected.checked_sub(1).unwrap_or(len - 1);
            }
            KeyCode::Right | KeyCode::Tab => {
                self.selected = self.selected.min(len - 1);
                self.selected = (self.selected + 1) % len;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.selected = self.selected.min(len - 1);
                return InputOutcome::Submitted;
            }
            _ => return InputOutcome::Ignored,
        }
        if self.selected == before {
            InputOutcome::Consumed
        } else {
            InputOutcome::Changed
        }
    }

    /// Resolve a click against the pills a [`TabSelect`] painted into `hits`.
    ///
    /// A click on another pill selects it ([`Changed`](InputOutcome::Changed)),
    /// or selects and activates it under [`ClickAction::Choose`]
    /// ([`Submitted`](InputOutcome::Submitted)); a click on the selected pill
    /// activates it. Anything else is [`Ignored`](InputOutcome::Ignored).
    pub fn handle_click(
        &mut self,
        event: &Event,
        len: usize,
        hits: &OptionHits,
        action: ClickAction,
    ) -> InputOutcome {
        let Some(index) = hits.hit(event).filter(|&index| index < len) else {
            return InputOutcome::Ignored;
        };
        let activate = action == ClickAction::Choose || self.selected == index;
        self.selected = index;
        if activate {
            InputOutcome::Submitted
        } else {
            InputOutcome::Changed
        }
    }
}

/// A one-row segmented control derived from a [`TabSelectState`]: each option is
/// a padded pill, the selected one drawn in the theme's selection style.
///
/// ```
/// use tuika::prelude::*;
/// let mut state = TabSelectState::default();
/// let right = Event::Key(Key::new(KeyCode::Right));
/// assert_eq!(state.handle(&right, 3), InputOutcome::Changed);
/// let enter = Event::Key(Key::new(KeyCode::Enter));
/// assert_eq!(state.handle(&enter, 3), InputOutcome::Submitted);
/// ```
pub struct TabSelect {
    labels: Vec<Line<'static>>,
    selected: usize,
    hits: Option<OptionHits>,
    buttons: bool,
}

impl TabSelect {
    /// Build the control, snapshotting the selected index for this frame.
    pub fn new(labels: Vec<Line<'static>>, state: &TabSelectState) -> Self {
        Self {
            labels,
            selected: state.selected(),
            hits: None,
            buttons: false,
        }
    }

    /// Read the pills as a row of buttons rather than a tab list.
    ///
    /// Paint and input are unchanged. A screen reader hears `Cancel, button`
    /// for each pill instead of `Cancel, tab, 1 of 2`, and the selected pill
    /// is the focused button — the reading for an action row such as a
    /// dialog's confirm and cancel, where the pills run commands rather than
    /// pick a value.
    ///
    /// ```
    /// use tuika::prelude::*;
    ///
    /// let state = TabSelectState::with_selected(1);
    /// let actions = TabSelect::new(vec!["Cancel".into(), "Delete".into()], &state).buttons();
    /// let spoken = tuika::testing::screen_reader(&actions, 20, 1, &Theme::default());
    /// assert_eq!(spoken, "Cancel, button\nDelete, button");
    /// ```
    pub fn buttons(mut self) -> Self {
        self.buttons = true;
        self
    }

    /// Record where each pill is painted, for [`TabSelectState::handle_click`].
    pub fn hits(mut self, hits: &OptionHits) -> Self {
        self.hits = Some(hits.clone());
        self
    }
}

/// One cell of horizontal padding on each side of a pill's label.
const PILL_PAD: u16 = 1;

impl View for TabSelect {
    fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
        // Each pill is label width plus a cell of padding on each side; pills abut
        // with no separator.
        let width = self
            .labels
            .iter()
            .map(|l| line_width(l).saturating_add(PILL_PAD * 2))
            .fold(0u16, u16::saturating_add);
        Size::new(width.min(available.width), u16::from(available.height > 0))
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        if let Some(hits) = &self.hits {
            hits.clear();
        }
        if area.is_empty() {
            return;
        }
        let clip = surface.area().intersection(area);
        if !self.buttons {
            ctx.record_access(|| {
                Node::new(Role::TabList, "").area(area.intersection(surface.area()))
            });
        }
        let mut x = area.x;
        for (index, label) in self.labels.iter().enumerate() {
            if x >= area.right() {
                break;
            }
            let start = x;
            let selected = index == self.selected;
            let base = if selected {
                ctx.theme.selection_style()
            } else {
                Style::default().fg(ctx.theme.muted)
            };
            // Leading pad.
            x = surface.set_string(x, area.y, " ", base);
            for span in &label.spans {
                if x >= area.right() {
                    break;
                }
                let style = if selected {
                    base.add_modifier(Modifier::BOLD)
                } else {
                    span.style.patch(base)
                };
                x = surface.set_string(x, area.y, span.content.as_ref(), style);
            }
            // Trailing pad.
            x = surface.set_string(x, area.y, " ", base);
            if let Some(hits) = &self.hits {
                hits.record(Rect::new(start, area.y, x - start, 1), clip, index);
            }
            ctx.record_access(|| {
                let width = x.saturating_sub(start);
                let pill = Rect::new(start, area.y, width, 1).intersection(surface.area());
                if self.buttons {
                    // A button has no "selected" or position: the highlight is
                    // where Enter goes, which is what focus says.
                    Node::new(Role::Button, line_text(label))
                        .area(pill)
                        .focused(selected && ctx.focused)
                } else {
                    Node::new(Role::Tab, line_text(label))
                        .area(pill)
                        .position(index + 1, self.labels.len())
                        .selected(selected)
                        .focused(selected && ctx.focused)
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, Key, KeyCode};
    use crate::style::Theme;
    use crate::tests::support::{rainbow_theme, row};
    use crate::text::Line;

    fn key(code: KeyCode) -> Event {
        Event::Key(Key::new(code))
    }

    #[test]
    fn navigation_changes_value_and_wraps() {
        let mut s = TabSelectState::default();
        assert_eq!(s.handle(&key(KeyCode::Right), 3), InputOutcome::Changed);
        assert_eq!(s.selected(), 1);
        assert_eq!(s.handle(&key(KeyCode::Right), 3), InputOutcome::Changed);
        assert_eq!(s.selected(), 2);
        // Wraps forward past the end...
        assert_eq!(s.handle(&key(KeyCode::Right), 3), InputOutcome::Changed);
        assert_eq!(s.selected(), 0);
        // ...and backward past the start.
        assert_eq!(s.handle(&key(KeyCode::Left), 3), InputOutcome::Changed);
        assert_eq!(s.selected(), 2);
    }

    #[test]
    fn enter_and_space_activate_without_moving() {
        let mut s = TabSelectState::with_selected(1);
        assert_eq!(s.handle(&key(KeyCode::Enter), 3), InputOutcome::Submitted);
        assert_eq!(
            s.handle(&key(KeyCode::Char(' ')), 3),
            InputOutcome::Submitted
        );
        assert_eq!(s.selected(), 1);
        // Unhandled keys bubble.
        assert_eq!(s.handle(&key(KeyCode::Char('x')), 3), InputOutcome::Ignored);
        assert_eq!(s.handle(&key(KeyCode::Up), 0), InputOutcome::Ignored);
    }

    #[test]
    fn renders_pills_with_selected_highlight() {
        let t = rainbow_theme();
        let state = TabSelectState::with_selected(1);
        let view = TabSelect::new(
            vec![Line::from("low"), Line::from("mid"), Line::from("high")],
            &state,
        );
        let buf = crate::testing::render(&view, 30, 1, &t);
        let line = row(&buf, 0);
        assert!(line.contains("low"));
        assert!(line.contains("mid"));
        assert!(line.contains("high"));
        // The selected pill ("mid") paints the selection background somewhere.
        let has_selection_bg = (0..buf.area.width).any(|x| buf[(x, 0)].bg == t.selection_bg);
        assert!(has_selection_bg, "selected pill uses selection bg");
    }

    #[test]
    fn empty_and_narrow_do_not_panic() {
        let theme = Theme::default();
        let state = TabSelectState::default();
        let _ = crate::testing::render(&TabSelect::new(vec![], &state), 10, 1, &theme);
        let view = TabSelect::new(vec![Line::from("wide-label")], &state);
        let _ = crate::testing::render(&view, 3, 1, &theme);
    }
}
