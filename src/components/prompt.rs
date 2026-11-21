//! Modal prompts: ask for a line of text ([`Prompt::input`]) or a choice from a
//! fuzzy-filtered list ([`Prompt::pick`]), and the command palette built on
//! the second ([`Prompt::commands`]).
//!
//! The shape follows Rex's `ui.input` / `ui.pick`: a title, a placeholder, a
//! starting value, and a confirm label; items with a subtitle, an icon, and a
//! detail; multi-select with pre-ticked items; free-text answers; and a fixed
//! set of reasons for no answer. tuika is immediate-mode, so a prompt is
//! host-owned state the host feeds events to, not a call that blocks: the
//! host keeps a [`Prompt`], routes input to [`Prompt::handle`] while it is
//! open, renders a [`PromptPanel`] in an overlay, and acts on the
//! [`PromptResult`] it returns.

use std::time::Duration;

use crate::event::{Event, InputOutcome, Key, KeyCode};
use crate::geometry::{Padding, Rect, Size};
use crate::keymap::{CommandInfo, Keymap};
use crate::style::{Modifier, Style};
use crate::surface::Surface;
use crate::view::{RenderCtx, View};
use crate::width::str_cols;

use super::{Boxed, Scrollbar, SelectState, SingleLineInputState, VirtualWindow};

/// One choice in a [`Prompt::pick`] list.
///
/// A plain string converts into an item whose id and title are that string,
/// so `Prompt::pick("Fruit", ["Apple", "Banana"])` works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptItem {
    id: String,
    title: String,
    subtitle: Option<String>,
    icon: Option<String>,
    detail: Option<String>,
    selected: bool,
    keywords: Vec<String>,
}

impl PromptItem {
    /// An item whose title is its id. The id is what an answer returns, so it
    /// must be unique in one prompt.
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            title: id.clone(),
            id,
            subtitle: None,
            icon: None,
            detail: None,
            selected: false,
            keywords: Vec::new(),
        }
    }

    /// Set the main text (defaults to the id).
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Set a quieter line of context drawn after the title.
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Set a short glyph drawn before the title (`"📄"`, `"⎇"`, `"+"`).
    /// Which glyphs to use is the host's choice; tuika ships no icon font.
    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Set short text drawn at the far end of the row (a key, a file status).
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Start the item ticked. Only meaningful in a
    /// [`multiple`](Prompt::multiple) prompt.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Add a search term that is not in the visible text.
    pub fn keyword(mut self, keyword: impl Into<String>) -> Self {
        self.keywords.push(keyword.into());
        self
    }

    /// The id an answer returns.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn score(&self, query: &str) -> Option<usize> {
        let fields = [(Some(self.title.as_str()), 0), (Some(self.id.as_str()), 50)]
            .into_iter()
            .chain(
                self.keywords
                    .iter()
                    .map(|keyword| (Some(keyword.as_str()), 100)),
            )
            .chain([
                (self.subtitle.as_deref(), 150),
                (self.detail.as_deref(), 200),
            ]);
        fields
            .filter_map(|(field, penalty)| {
                crate::fuzzy::score(field?, query).map(|score| score.saturating_add(penalty))
            })
            .min()
    }
}

impl From<&str> for PromptItem {
    fn from(id: &str) -> Self {
        Self::new(id)
    }
}

impl From<String> for PromptItem {
    fn from(id: String) -> Self {
        Self::new(id)
    }
}

impl<C> From<(&CommandInfo<C>, Vec<String>)> for PromptItem {
    /// A palette row for a catalog command: the command id, its title, its
    /// description as the subtitle, its current keys as the detail, and its
    /// category and keywords as search terms.
    fn from((info, keys): (&CommandInfo<C>, Vec<String>)) -> Self {
        let mut item = PromptItem::new(info.id.clone()).title(info.title.clone());
        if let Some(description) = &info.description {
            item = item.subtitle(description.clone());
        }
        if !keys.is_empty() {
            item = item.detail(keys.join(", "));
        }
        item.keywords = info
            .keywords
            .iter()
            .cloned()
            .chain(info.category.clone())
            .collect();
        item
    }
}

/// What a person answered.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PromptAnswer {
    /// The text of an [`input`](Prompt::input) prompt, exactly as typed —
    /// surrounding spaces included, possibly empty.
    Text(String),
    /// The id of the item chosen in a single-choice pick.
    Picked(String),
    /// The ids ticked in a [`multiple`](Prompt::multiple) pick, in item
    /// order. Empty when confirmed with nothing ticked.
    PickedMany(Vec<String>),
    /// Free text typed into an [`allow_other`](Prompt::allow_other) pick.
    Other(String),
}

/// Why a prompt closed without an answer. The set is fixed so a host can
/// match on it; it is `non_exhaustive` only so a future reason is not a
/// breaking change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NoAnswer {
    /// The person closed the prompt (Escape or Ctrl+C).
    Cancelled,
    /// The [`timeout`](Prompt::timeout) elapsed first.
    Timeout,
}

impl NoAnswer {
    /// The reason as a stable lowercase word (`"cancelled"`, `"timeout"`),
    /// matching Rex's prompt reasons, for logs and scripting bridges.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
        }
    }
}

/// How a prompt closed.
pub type PromptResult = Result<PromptAnswer, NoAnswer>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Input,
    Pick,
}

/// A row of a pick list: an item, or the free-text "other" answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Item(usize),
    Other,
}

/// Host-owned state for one modal prompt.
///
/// ```
/// use tuika::components::{NoAnswer, Prompt, PromptAnswer, PromptItem};
/// use tuika::event::{Event, Key, KeyCode};
///
/// let mut prompt = Prompt::pick(
///     "Switch branch",
///     [
///         PromptItem::new("main").icon("⎇").detail("default"),
///         PromptItem::new("feat/palette").icon("⎇"),
///     ],
/// )
/// .placeholder("Filter branches");
///
/// for c in "pal".chars() {
///     assert_eq!(prompt.handle(&Event::Key(Key::new(KeyCode::Char(c)))), None);
/// }
/// let answer = prompt.handle(&Event::Key(Key::new(KeyCode::Enter)));
/// assert_eq!(answer, Some(Ok(PromptAnswer::Picked("feat/palette".into()))));
///
/// let mut prompt = Prompt::input("New branch").value("feature/");
/// let answer = prompt.handle(&Event::Key(Key::new(KeyCode::Esc)));
/// assert_eq!(answer, Some(Err(NoAnswer::Cancelled)));
/// ```
#[derive(Clone, Debug)]
pub struct Prompt {
    kind: Kind,
    title: String,
    placeholder: Option<String>,
    confirm: Option<String>,
    multiple: bool,
    allow_other: bool,
    items: Vec<PromptItem>,
    ticked: Vec<bool>,
    query: SingleLineInputState,
    rows: Vec<Row>,
    cursor: SelectState,
    timeout: Option<Duration>,
    waited: Duration,
    closed: bool,
}

impl Prompt {
    /// Ask for one line of text. Enter answers [`PromptAnswer::Text`].
    pub fn input(title: impl Into<String>) -> Self {
        Self::new(Kind::Input, title.into())
    }

    /// Ask for a choice among `items`, filtered by what the person types.
    /// Enter answers [`PromptAnswer::Picked`] with the highlighted item's id.
    ///
    /// Items keep the first of any duplicate id. The list may be empty.
    pub fn pick<I>(title: impl Into<String>, items: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<PromptItem>,
    {
        Self::new(Kind::Pick, title.into()).source(items)
    }

    /// A command palette over `keymap`'s catalog: one item per registered
    /// [`CommandInfo`], titled and searched as
    /// [`Keymap::search_commands`] would, with the keys that currently run it
    /// as the detail. The answer is the command id; map it back with
    /// [`Keymap::find_command`].
    ///
    /// Add more sources — recent files, open buffers — with
    /// [`source`](Self::source).
    pub fn commands<C: Clone + PartialEq>(title: impl Into<String>, keymap: &Keymap<C>) -> Self {
        let items: Vec<PromptItem> = keymap
            .commands()
            .iter()
            .map(|info| PromptItem::from((info, keymap.keys_for(&info.command))))
            .collect();
        Self::pick(title, items)
    }

    fn new(kind: Kind, title: String) -> Self {
        let mut prompt = Self {
            kind,
            title,
            placeholder: None,
            confirm: None,
            multiple: false,
            allow_other: false,
            items: Vec::new(),
            ticked: Vec::new(),
            query: SingleLineInputState::new(),
            rows: Vec::new(),
            cursor: SelectState::new(),
            timeout: None,
            waited: Duration::ZERO,
            closed: false,
        };
        prompt.refilter(true);
        prompt
    }

    /// Append items from another source to a pick list — the way a palette
    /// mixes commands with files or buffers. An item whose id is already
    /// present is skipped, so ids stay unique.
    pub fn source<I>(mut self, items: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<PromptItem>,
    {
        for item in items {
            let item: PromptItem = item.into();
            if self.items.iter().any(|known| known.id == item.id) {
                continue;
            }
            self.ticked.push(item.selected);
            self.items.push(item);
        }
        self.refilter(true);
        self
    }

    /// Hint shown while the field is empty.
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    /// Starting text: the answer to edit for an input, the filter for a pick.
    pub fn value(mut self, value: &str) -> Self {
        self.query.set_text(value);
        self.refilter(true);
        self
    }

    /// Label for the confirming action. Without it, an input (and the
    /// free-text row of an [`allow_other`](Self::allow_other) pick) reads
    /// `Use "…"` with the typed text.
    pub fn confirm(mut self, label: impl Into<String>) -> Self {
        self.confirm = Some(label.into());
        self
    }

    /// Let the person tick any number of items (Tab toggles) and confirm the
    /// set with Enter. Turns off [`allow_other`](Self::allow_other): a
    /// free-text answer and a set of ids do not combine.
    pub fn multiple(mut self) -> Self {
        self.multiple = true;
        self.allow_other = false;
        self.refilter(true);
        self
    }

    /// Let the person answer with the typed text instead of an item: a
    /// `Use "…"` row follows the matches. Turns off
    /// [`multiple`](Self::multiple).
    pub fn allow_other(mut self) -> Self {
        self.allow_other = true;
        self.multiple = false;
        self.refilter(true);
        self
    }

    /// Close with [`NoAnswer::Timeout`] once [`elapse`](Self::elapse) has
    /// counted this much time. Without it a prompt waits forever.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The prompt's title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The current text of the field.
    pub fn text(&self) -> &str {
        self.query.text()
    }

    /// Whether the prompt has answered or been dismissed. A closed prompt
    /// ignores further input.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Count time toward the [`timeout`](Self::timeout). Call from the
    /// host's tick with the time since the last call; returns
    /// `Some(Err(NoAnswer::Timeout))` once, when the timeout passes.
    pub fn elapse(&mut self, elapsed: Duration) -> Option<PromptResult> {
        if self.closed {
            return None;
        }
        self.waited = self.waited.saturating_add(elapsed);
        match self.timeout {
            Some(limit) if self.waited >= limit => self.close(Err(NoAnswer::Timeout)),
            _ => None,
        }
    }

    /// Close the prompt from outside, for example when the app quits.
    pub fn cancel(&mut self) -> Option<PromptResult> {
        if self.closed {
            return None;
        }
        self.close(Err(NoAnswer::Cancelled))
    }

    /// Feed one event. Returns `Some` exactly once, when the prompt closes;
    /// `None` while it stays open. A prompt is modal: route every key to it
    /// while it is open.
    ///
    /// Keys: typing and the usual line-editing keys edit the field; Up/Down,
    /// Ctrl+P/Ctrl+N, and PageUp/PageDown move through the list; Tab ticks
    /// the highlighted item in a multiple pick; Enter answers; Escape and
    /// Ctrl+C cancel.
    pub fn handle(&mut self, event: &Event) -> Option<PromptResult> {
        if self.closed {
            return None;
        }
        if let Event::Key(key) = event
            && let Some(result) = self.handle_key(*key)
        {
            return result;
        }
        if self.query.handle(event) == InputOutcome::Changed {
            self.refilter(true);
        }
        None
    }

    /// Keys the prompt owns, before line editing sees them. `Some(result)`
    /// when the key was one of them.
    fn handle_key(&mut self, key: Key) -> Option<Option<PromptResult>> {
        let ctrl = key.ctrl && !key.alt;
        let plain = !key.ctrl && !key.alt;
        let page = 10;
        match key.code {
            KeyCode::Esc if plain => Some(self.close(Err(NoAnswer::Cancelled))),
            KeyCode::Char('c') if ctrl => Some(self.close(Err(NoAnswer::Cancelled))),
            KeyCode::Enter if plain => Some(self.submit()),
            KeyCode::Up if plain => Some(self.step(-1)),
            KeyCode::Char('p') if ctrl => Some(self.step(-1)),
            KeyCode::Down if plain => Some(self.step(1)),
            KeyCode::Char('n') if ctrl => Some(self.step(1)),
            KeyCode::PageUp if plain => Some(self.step(-page)),
            KeyCode::PageDown if plain => Some(self.step(page)),
            KeyCode::Tab if plain && self.multiple => {
                if let Some(Row::Item(index)) = self.current_row() {
                    self.ticked[index] = !self.ticked[index];
                }
                Some(self.step(1))
            }
            _ => None,
        }
    }

    fn step(&mut self, delta: isize) -> Option<PromptResult> {
        if self.kind == Kind::Input || self.rows.is_empty() {
            return None;
        }
        let last = self.rows.len() - 1;
        let current = self.cursor.selected().unwrap_or(0);
        let next = current.saturating_add_signed(delta).min(last);
        self.cursor.select(Some(next));
        None
    }

    fn current_row(&self) -> Option<Row> {
        self.cursor
            .selected()
            .and_then(|index| self.rows.get(index).copied())
    }

    fn submit(&mut self) -> Option<PromptResult> {
        let answer = match self.kind {
            Kind::Input => PromptAnswer::Text(self.query.text().to_string()),
            Kind::Pick if self.multiple => PromptAnswer::PickedMany(
                self.items
                    .iter()
                    .zip(&self.ticked)
                    .filter(|(_, ticked)| **ticked)
                    .map(|(item, _)| item.id.clone())
                    .collect(),
            ),
            Kind::Pick => match self.current_row() {
                Some(Row::Item(index)) => PromptAnswer::Picked(self.items[index].id.clone()),
                Some(Row::Other) => PromptAnswer::Other(self.query.text().to_string()),
                // Nothing to choose: Enter does nothing rather than invent an
                // answer.
                None => return None,
            },
        };
        self.close(Ok(answer))
    }

    fn close(&mut self, result: PromptResult) -> Option<PromptResult> {
        self.closed = true;
        Some(result)
    }

    /// Recompute the visible rows for the current query. A changed query
    /// moves the highlight back to the best match.
    fn refilter(&mut self, reset: bool) {
        if self.kind == Kind::Input {
            self.rows.clear();
            self.cursor.select(None);
            return;
        }
        let query = self.query.text();
        let mut ranked: Vec<(usize, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| item.score(query).map(|score| (score, index)))
            .collect();
        ranked.sort_unstable();
        self.rows = ranked
            .into_iter()
            .map(|(_, index)| Row::Item(index))
            .collect();
        if self.allow_other && !query.is_empty() {
            self.rows.push(Row::Other);
        }
        if self.rows.is_empty() {
            self.cursor.select(None);
        } else if reset || self.cursor.selected().is_none() {
            self.cursor.select(Some(0));
        } else {
            self.cursor.clamp(self.rows.len());
        }
    }

    fn other_label(&self) -> String {
        match &self.confirm {
            Some(label) => label.clone(),
            None => format!("Use \"{}\"", self.query.text()),
        }
    }

    fn ticked_count(&self) -> usize {
        self.ticked.iter().filter(|ticked| **ticked).count()
    }
}

/// The rendered form of a [`Prompt`]: a titled panel with the field, the
/// filtered list, and a footer. Place it with an overlay; it measures to its
/// content and fills the width it is given.
///
/// ![prompt demo](https://raw.githubusercontent.com/everruns/tuika/main/docs/demos/prompt.gif)
#[derive(Clone, Debug)]
pub struct PromptPanel {
    title: String,
    field: Field,
    rows: Vec<PanelRow>,
    selected: Option<usize>,
    viewport: u16,
    footer: Option<String>,
    empty: Option<String>,
}

#[derive(Clone, Debug)]
struct Field {
    text: String,
    cursor: usize,
    placeholder: Option<String>,
}

#[derive(Clone, Debug)]
struct PanelRow {
    tick: Option<bool>,
    icon: Option<String>,
    title: String,
    subtitle: Option<String>,
    detail: Option<String>,
}

impl PromptPanel {
    /// Snapshot `prompt` for rendering.
    pub fn new(prompt: &Prompt) -> Self {
        let rows = prompt
            .rows
            .iter()
            .map(|row| match *row {
                Row::Item(index) => {
                    let item = &prompt.items[index];
                    PanelRow {
                        tick: prompt.multiple.then(|| prompt.ticked[index]),
                        icon: item.icon.clone(),
                        title: item.title.clone(),
                        subtitle: item.subtitle.clone(),
                        detail: item.detail.clone(),
                    }
                }
                Row::Other => PanelRow {
                    tick: None,
                    icon: None,
                    title: prompt.other_label(),
                    subtitle: None,
                    detail: None,
                },
            })
            .collect();
        let footer = match prompt.kind {
            Kind::Input => Some(format!("Enter  {}", prompt.other_label())),
            Kind::Pick if prompt.multiple => Some(format!(
                "Tab tick · Enter {} · {} selected",
                prompt.confirm.as_deref().unwrap_or("confirm"),
                prompt.ticked_count()
            )),
            Kind::Pick => prompt
                .confirm
                .as_ref()
                .map(|label| format!("Enter  {label}")),
        };
        let empty = (prompt.kind == Kind::Pick).then(|| "No matches".to_string());
        Self {
            title: format!(" {} ", prompt.title),
            field: Field {
                text: prompt.query.text().to_string(),
                cursor: prompt.query.cursor(),
                placeholder: prompt.placeholder.clone(),
            },
            rows,
            selected: prompt.cursor.selected(),
            viewport: 10,
            footer,
            empty,
        }
    }

    /// Cap the number of visible list rows (default 10).
    pub fn viewport(mut self, rows: u16) -> Self {
        self.viewport = rows.max(1);
        self
    }

    fn panel(&self) -> Boxed<PromptBody<'_>> {
        Boxed::new(PromptBody { panel: self })
            .title(self.title.clone())
            .padding(Padding::symmetric(1, 0))
            .background(Style::default())
    }
}

impl View for PromptPanel {
    fn measure(&self, available: Size, ctx: &RenderCtx) -> Size {
        self.panel().measure(available, ctx)
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        self.panel().render(area, surface, ctx);
    }
}

struct PromptBody<'a> {
    panel: &'a PromptPanel,
}

impl PromptBody<'_> {
    fn window(&self) -> VirtualWindow {
        VirtualWindow::around(
            self.panel.rows.len(),
            usize::from(self.panel.viewport),
            self.panel.selected,
        )
    }

    /// Rows of the list area: the visible window, or one for the empty
    /// message, or none for an input.
    fn list_rows(&self) -> u16 {
        if self.panel.rows.is_empty() {
            u16::from(self.panel.empty.is_some())
        } else {
            self.window().len().min(usize::from(u16::MAX)) as u16
        }
    }

    fn row_width(row: &PanelRow) -> u16 {
        let mut width = 2u16; // caret
        if row.tick.is_some() {
            width = width.saturating_add(4);
        }
        if let Some(icon) = &row.icon {
            width = width.saturating_add(str_cols(icon)).saturating_add(1);
        }
        width = width.saturating_add(str_cols(&row.title));
        if let Some(subtitle) = &row.subtitle {
            width = width.saturating_add(2).saturating_add(str_cols(subtitle));
        }
        if let Some(detail) = &row.detail {
            width = width.saturating_add(2).saturating_add(str_cols(detail));
        }
        width
    }
}

impl View for PromptBody<'_> {
    fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
        let panel = self.panel;
        let field = str_cols(panel.field.placeholder.as_deref().unwrap_or(""))
            .max(str_cols(&panel.field.text).saturating_add(1))
            .saturating_add(2);
        let rows = panel.rows.iter().map(Self::row_width).max().unwrap_or(0);
        let footer = panel.footer.as_deref().map_or(0, str_cols);
        let empty = panel.empty.as_deref().map_or(0, str_cols);
        let width = field.max(rows).max(footer).max(empty).max(24);
        let height = 1u16
            .saturating_add(self.list_rows())
            .saturating_add(u16::from(panel.footer.is_some()));
        Size::new(width.min(available.width), height.min(available.height))
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        if area.is_empty() {
            return;
        }
        let panel = self.panel;
        let theme = &ctx.theme;

        // The field: a caret, then the text with a drawn cursor, or the
        // placeholder while empty.
        let x = surface.set_string(area.x, area.y, "› ", theme.accent_style());
        if panel.field.text.is_empty() {
            if let Some(placeholder) = &panel.field.placeholder {
                surface.set_string(x, area.y, placeholder, theme.muted_style());
            }
            draw_cursor(surface, x, area.y, theme.text_style());
        } else {
            surface.set_string(x, area.y, &panel.field.text, theme.text_style());
            let before: String = panel.field.text.chars().take(panel.field.cursor).collect();
            draw_cursor(
                surface,
                x.saturating_add(str_cols(&before)),
                area.y,
                theme.text_style(),
            );
        }

        let mut y = area.y.saturating_add(1);
        let footer_rows = u16::from(panel.footer.is_some());
        let list_bottom = area.bottom().saturating_sub(footer_rows).max(y);
        if panel.rows.is_empty() {
            if let Some(empty) = &panel.empty
                && y < list_bottom
            {
                surface.set_string(area.x, y, empty, theme.muted_style());
                y = y.saturating_add(1);
            }
        } else if y < list_bottom {
            let window = self.window();
            let list = Rect::new(area.x, y, area.width, list_bottom - y);
            let overflow = window.overflows() && list.width > 1;
            let row_width = if overflow { list.width - 1 } else { list.width };
            for (visible, index) in window.range().enumerate() {
                let row_y = list.y.saturating_add(visible as u16);
                if row_y >= list.bottom() {
                    break;
                }
                let selected = panel.selected == Some(index);
                render_row(
                    &panel.rows[index],
                    selected,
                    Rect::new(list.x, row_y, row_width, 1),
                    surface,
                    ctx,
                );
            }
            if overflow {
                Scrollbar::vertical(window).render(
                    Rect::new(
                        list.right() - 1,
                        list.y,
                        1,
                        list.height.min(window.len() as u16),
                    ),
                    surface,
                    ctx,
                );
            }
            y = list.bottom();
        }

        if let Some(footer) = &panel.footer {
            let footer_y = area.bottom().saturating_sub(1).max(y.min(area.bottom()));
            if footer_y < area.bottom() && footer_y > area.y {
                surface.set_string(area.x, footer_y, footer, theme.muted_style());
            }
        }
    }
}

/// Draw the field cursor as a reversed cell over whatever is painted there,
/// so it shows without the host placing the terminal cursor.
fn draw_cursor(surface: &mut Surface, x: u16, y: u16, style: Style) {
    let clip = surface.area();
    if x < clip.x || x >= clip.right() || y < clip.y || y >= clip.bottom() {
        return;
    }
    let symbol = surface.buffer_mut()[(x, y)].symbol().to_string();
    let symbol = if symbol.trim().is_empty() {
        " "
    } else {
        symbol.as_str()
    };
    surface.set_string(x, y, symbol, style.add_modifier(Modifier::REVERSED));
}

fn render_row(row: &PanelRow, selected: bool, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
    let theme = &ctx.theme;
    let base = if selected {
        theme.selection_style()
    } else {
        theme.text_style()
    };
    let quiet = if selected { base } else { theme.muted_style() };
    let mut row_surface = surface.child(area);
    if selected {
        row_surface.fill(base);
    }
    let right = area.right();
    // The detail sits at the far end; the rest is drawn up to it.
    let detail_x = row
        .detail
        .as_deref()
        .map(|detail| right.saturating_sub(str_cols(detail)));
    let mut x = row_surface.set_string(area.x, area.y, if selected { "› " } else { "  " }, base);
    if let Some(ticked) = row.tick {
        let (mark, style) = if ticked {
            ("[x] ", if selected { base } else { theme.accent_style() })
        } else {
            ("[ ] ", quiet)
        };
        x = row_surface.set_string(x, area.y, mark, style);
    }
    if let Some(icon) = &row.icon {
        x = row_surface.set_string(x, area.y, icon, base);
        x = row_surface.set_string(x, area.y, " ", base);
    }
    let limit = detail_x.map_or(right, |dx| dx.saturating_sub(2)).max(x);
    let mut text = row_surface.child(Rect::new(x, area.y, limit.saturating_sub(x), 1));
    let mut tx = text.set_string(x, area.y, &row.title, base);
    if let Some(subtitle) = &row.subtitle {
        tx = text.set_string(tx, area.y, "  ", quiet);
        text.set_string(tx, area.y, subtitle, quiet);
    }
    if let (Some(detail), Some(dx)) = (&row.detail, detail_x)
        && dx >= x
    {
        row_surface.set_string(dx, area.y, detail, quiet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Theme;
    use crate::keymap::Layer;
    use crate::testing::{grid, render, render_sizes};
    use crate::tests::support::rainbow_theme;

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

    fn typed(prompt: &mut Prompt, text: &str) {
        for c in text.chars() {
            assert_eq!(prompt.handle(&key(KeyCode::Char(c))), None);
        }
    }

    fn fruits() -> Prompt {
        Prompt::pick(
            "Fruit",
            [
                PromptItem::new("apple").title("Apple").subtitle("red"),
                PromptItem::new("banana").title("Banana").keyword("yellow"),
                PromptItem::new("cherry").title("Cherry").detail("2 left"),
            ],
        )
    }

    #[test]
    fn input_answers_the_text_exactly_as_typed() {
        let mut prompt = Prompt::input("Name").value("  ");
        typed(&mut prompt, "ada ");
        assert_eq!(prompt.text(), "  ada ");
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Text("  ada ".into())))
        );
        assert!(prompt.is_closed());
        // A closed prompt ignores further input.
        assert_eq!(prompt.handle(&key(KeyCode::Enter)), None);

        let mut empty = Prompt::input("Name");
        assert_eq!(
            empty.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Text(String::new())))
        );
    }

    #[test]
    fn escape_ctrl_c_and_cancel_close_without_an_answer() {
        assert_eq!(
            fruits().handle(&key(KeyCode::Esc)),
            Some(Err(NoAnswer::Cancelled))
        );
        assert_eq!(fruits().handle(&ctrl('c')), Some(Err(NoAnswer::Cancelled)));
        let mut prompt = fruits();
        assert_eq!(prompt.cancel(), Some(Err(NoAnswer::Cancelled)));
        assert_eq!(prompt.cancel(), None);
        assert_eq!(NoAnswer::Cancelled.as_str(), "cancelled");
        assert_eq!(NoAnswer::Timeout.as_str(), "timeout");
    }

    #[test]
    fn timeout_fires_once_after_enough_elapsed_time() {
        let mut prompt = Prompt::input("Name").timeout(Duration::from_secs(5));
        assert_eq!(prompt.elapse(Duration::from_secs(3)), None);
        assert_eq!(
            prompt.elapse(Duration::from_secs(2)),
            Some(Err(NoAnswer::Timeout))
        );
        assert_eq!(prompt.elapse(Duration::from_secs(9)), None);
        // Without a timeout a prompt waits forever.
        let mut forever = Prompt::input("Name");
        assert_eq!(forever.elapse(Duration::MAX), None);
    }

    #[test]
    fn pick_filters_ranks_and_answers_the_highlighted_id() {
        let mut prompt = fruits();
        assert_eq!(
            prompt.clone().handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("apple".into())))
        );
        // Keyword matches count.
        typed(&mut prompt, "yel");
        assert_eq!(
            prompt.clone().handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("banana".into())))
        );
        // Nothing matches: Enter does nothing.
        typed(&mut prompt, "zzz");
        assert_eq!(prompt.handle(&key(KeyCode::Enter)), None);
        assert!(!prompt.is_closed());
    }

    #[test]
    fn arrows_and_ctrl_n_p_move_and_clamp() {
        let mut prompt = fruits();
        prompt.handle(&key(KeyCode::Down));
        prompt.handle(&ctrl('n'));
        prompt.handle(&key(KeyCode::Down));
        assert_eq!(
            prompt.clone().handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("cherry".into())))
        );
        prompt.handle(&ctrl('p'));
        prompt.handle(&key(KeyCode::PageUp));
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("apple".into())))
        );
    }

    #[test]
    fn multiple_ticks_with_tab_and_answers_in_item_order() {
        let mut prompt = Prompt::pick(
            "Fruit",
            [
                PromptItem::new("apple"),
                PromptItem::new("banana").selected(true),
                PromptItem::new("cherry"),
            ],
        )
        .multiple();
        // Tick cherry (third) then untick banana.
        prompt.handle(&key(KeyCode::Down));
        prompt.handle(&key(KeyCode::Down));
        prompt.handle(&key(KeyCode::Tab));
        prompt.handle(&key(KeyCode::Up));
        prompt.handle(&key(KeyCode::Tab));
        let panel = grid(&render(
            &PromptPanel::new(&prompt),
            50,
            7,
            &Theme::default(),
        ));
        assert!(panel.contains("[x] cherry"), "{panel}");
        assert!(panel.contains("1 selected"), "{panel}");
        assert_eq!(
            prompt.clone().handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::PickedMany(vec!["cherry".into()])))
        );
        // Untick everything: an empty list is a valid answer.
        prompt.handle(&key(KeyCode::Down));
        prompt.handle(&key(KeyCode::Tab));
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::PickedMany(Vec::new())))
        );
    }

    #[test]
    fn allow_other_answers_free_text_from_its_own_row() {
        let mut prompt = fruits().allow_other();
        typed(&mut prompt, "kiwi");
        let panel = grid(&render(
            &PromptPanel::new(&prompt),
            40,
            6,
            &Theme::default(),
        ));
        assert!(panel.contains("Use \"kiwi\""), "{panel}");
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Other("kiwi".into())))
        );
        // Matches come first; the other row follows them.
        let mut prompt = fruits().allow_other().confirm("Add fruit");
        typed(&mut prompt, "ch");
        prompt.handle(&key(KeyCode::Down));
        let panel = grid(&render(
            &PromptPanel::new(&prompt),
            40,
            6,
            &Theme::default(),
        ));
        assert!(panel.contains("Add fruit"), "{panel}");
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Other("ch".into())))
        );
    }

    #[test]
    fn multiple_and_allow_other_do_not_combine() {
        let prompt = fruits().multiple().allow_other();
        assert!(prompt.allow_other && !prompt.multiple);
        let prompt = fruits().allow_other().multiple();
        assert!(prompt.multiple && !prompt.allow_other);
    }

    #[test]
    fn sources_append_and_keep_ids_unique() {
        let mut prompt = Prompt::pick("Open", ["a", "b"]).source(["b", "c"]);
        assert_eq!(prompt.items.len(), 3);
        typed(&mut prompt, "c");
        assert_eq!(
            prompt.handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("c".into())))
        );
        let empty = Prompt::pick("Nothing", Vec::<PromptItem>::new());
        let panel = grid(&render(&PromptPanel::new(&empty), 30, 4, &Theme::default()));
        assert!(panel.contains("No matches"), "{panel}");
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Action {
        Save,
        Quit,
    }

    #[test]
    fn command_palette_reads_the_keymap_catalog() {
        let keymap = Keymap::new()
            .layer(Layer::new("global").bind("ctrl+s", Action::Save))
            .command(
                CommandInfo::new("file.save", "Save file", Action::Save)
                    .description("Write the buffer")
                    .category("File"),
            )
            .command(CommandInfo::new("app.quit", "Quit", Action::Quit).keyword("exit"));
        let mut prompt = Prompt::commands("Commands", &keymap);
        let panel = grid(&render(
            &PromptPanel::new(&prompt),
            60,
            6,
            &Theme::default(),
        ));
        assert!(panel.contains("Save file  Write the buffer"), "{panel}");
        assert!(panel.contains("Ctrl+S"), "{panel}");
        // Category and keywords are searchable.
        typed(&mut prompt, "file");
        assert_eq!(
            prompt.clone().handle(&key(KeyCode::Enter)),
            Some(Ok(PromptAnswer::Picked("file.save".into())))
        );
        let mut prompt = Prompt::commands("Commands", &keymap);
        typed(&mut prompt, "exit");
        let Some(Ok(PromptAnswer::Picked(id))) = prompt.handle(&key(KeyCode::Enter)) else {
            panic!("expected a pick");
        };
        assert_eq!(keymap.find_command(&id).unwrap().command, Action::Quit);
    }

    #[test]
    fn panel_renders_field_rows_and_footer() {
        let prompt = Prompt::pick(
            "Switch branch",
            [
                PromptItem::new("main").icon("⎇").detail("default"),
                PromptItem::new("feat/palette")
                    .icon("⎇")
                    .subtitle("2 ahead"),
            ],
        )
        .placeholder("Filter branches")
        .confirm("Switch");
        let rows: Vec<String> = grid(&render(
            &PromptPanel::new(&prompt),
            40,
            6,
            &Theme::default(),
        ))
        .lines()
        .map(str::to_string)
        .collect();
        assert!(rows[0].contains(" Switch branch "), "{rows:?}");
        assert!(rows[1].contains("› Filter branches"), "{rows:?}");
        assert!(rows[2].contains("› ⎇ main"), "{rows:?}");
        assert!(rows[2].trim_end().ends_with("default │"), "{rows:?}");
        assert!(rows[3].contains("  ⎇ feat/palette  2 ahead"), "{rows:?}");
        assert!(rows[4].contains("Enter  Switch"), "{rows:?}");

        let input = Prompt::input("New branch").value("feature/");
        let text = grid(&render(&PromptPanel::new(&input), 40, 4, &Theme::default()));
        assert!(text.contains("› feature/"), "{text}");
        assert!(text.contains("Enter  Use \"feature/\""), "{text}");
    }

    #[test]
    fn panel_pins_theme_slots() {
        let theme = rainbow_theme();
        let prompt = fruits().placeholder("Find");
        let buffer = render(&PromptPanel::new(&prompt), 40, 6, &theme);
        // Border, accent caret, muted placeholder, selected row, muted subtitle.
        assert_eq!(buffer[(0, 0)].fg, theme.border);
        assert_eq!(buffer[(2, 1)].fg, theme.accent);
        assert_eq!(buffer[(5, 1)].fg, theme.muted);
        assert_eq!(buffer[(4, 2)].fg, theme.selection_fg);
        assert_eq!(buffer[(4, 2)].bg, theme.selection_bg);
        assert_eq!(buffer[(4, 3)].fg, theme.text);
        // Cherry's detail is muted when not selected.
        let row = (0..40)
            .map(|x| buffer[(x, 4)].symbol().to_string())
            .collect::<String>();
        let detail_x = row.find("2 left").unwrap() as u16;
        assert_eq!(buffer[(detail_x, 4)].fg, theme.muted);
    }

    #[test]
    fn panel_scrolls_long_lists_to_the_highlight() {
        let items: Vec<PromptItem> = (0..30)
            .map(|i| PromptItem::new(format!("item {i:02}")))
            .collect();
        let mut prompt = Prompt::pick("Many", items);
        for _ in 0..20 {
            prompt.handle(&key(KeyCode::Down));
        }
        let panel = grid(&render(
            &PromptPanel::new(&prompt).viewport(5),
            30,
            8,
            &Theme::default(),
        ));
        assert!(panel.contains("› item 20"), "{panel}");
        assert!(!panel.contains("item 00"), "{panel}");
    }

    #[test]
    fn panel_survives_degenerate_sizes() {
        let prompt = fruits()
            .multiple()
            .placeholder("a long placeholder that will not fit");
        let sizes = (0..12).flat_map(|w| (0..6).map(move |h| (w, h)));
        for buffer in render_sizes(&PromptPanel::new(&prompt), sizes, &Theme::default()) {
            let _ = grid(&buffer);
        }
        let input = Prompt::input("名前").value("日本語のテキスト");
        let sizes = (0..12).flat_map(|w| (0..5).map(move |h| (w, h)));
        for buffer in render_sizes(&PromptPanel::new(&input), sizes, &Theme::default()) {
            let _ = grid(&buffer);
        }
    }
}
