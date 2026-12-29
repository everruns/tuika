//! One state, three looks: a region list and a replica slider drawn by three
//! host-written views that share tuika's input state.
//!
//! Run with:
//!
//! ```text
//! cargo run --example restyle
//! ```
//!
//! None of the panels uses `SelectList` or `Slider`. Each draws its own rows
//! and track, and the keyboard, typeahead, clicks, and drags still come from
//! `SelectState`, `Typeahead`, and `SliderState`, because those own the
//! behavior and the views only paint it. Every panel records where it painted
//! (`OptionHits::record`, `RectProbe::wrap`), so a click or drag in any of them
//! lands on the option or value under the pointer.
//!
//! Tab switches between the list and the slider. In the list: arrows move,
//! letters jump (`s`, `sy`), Enter picks. On the slider: arrows step,
//! Home/End snap. Click a row, or press and drag on any track. `Esc` quits.
//! `--dump` prints one frame as text.

use std::io;
use std::time::Instant;

use tuika::prelude::*;
use tuika::probe::RectProbe;

mod support;

const REGIONS: [(&str, &str); 7] = [
    ("Tokyo", "hnd1"),
    ("Dublin", "dub1"),
    ("Frankfurt", "fra1"),
    ("Seoul", "icn1"),
    ("Singapore", "sin1"),
    ("Sydney", "syd1"),
    ("Washington", "iad1"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Skin {
    Paper,
    Amber,
    Glass,
}

const SKINS: [Skin; 3] = [Skin::Paper, Skin::Amber, Skin::Glass];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Region,
    Replicas,
}

struct Restyle {
    region: SelectState,
    chosen: usize,
    typeahead: Typeahead,
    replicas: SliderState,
    focus: Focus,
    /// One hit map and one track probe per panel: each records its own paint.
    hits: [OptionHits; 3],
    tracks: [RectProbe; 3],
    /// The panel whose track took the press, so the drag follows that track.
    dragging: Option<usize>,
}

impl Restyle {
    fn new() -> Self {
        Self {
            region: SelectState::new(),
            chosen: 0,
            typeahead: Typeahead::new(),
            replicas: SliderState::new(1.0, 20.0, 12.0).step(1.0),
            focus: Focus::Region,
            hits: Default::default(),
            tracks: Default::default(),
            dragging: None,
        }
    }
}

/// The palette and glyphs one skin paints with.
struct Look {
    text: Style,
    muted: Style,
    highlight: Style,
    accent: Style,
    background: Style,
    upper: bool,
}

impl Skin {
    fn look(self) -> Look {
        match self {
            Skin::Paper => {
                let ink = Color::Rgb(30, 30, 30);
                let paper = Color::Rgb(250, 250, 247);
                Look {
                    text: Style::default().fg(ink).bg(paper),
                    muted: Style::default().fg(Color::Rgb(140, 140, 135)).bg(paper),
                    highlight: Style::default().fg(paper).bg(ink),
                    accent: Style::default().fg(ink).bg(paper),
                    background: Style::default().bg(paper),
                    upper: false,
                }
            }
            Skin::Amber => {
                let amber = Color::Rgb(255, 176, 0);
                let black = Color::Rgb(18, 14, 8);
                Look {
                    text: Style::default().fg(Color::Rgb(200, 140, 20)).bg(black),
                    muted: Style::default().fg(Color::Rgb(110, 76, 10)).bg(black),
                    highlight: Style::default()
                        .fg(amber)
                        .bg(black)
                        .add_modifier(Modifier::BOLD),
                    accent: Style::default().fg(amber).bg(black),
                    background: Style::default().bg(black),
                    upper: true,
                }
            }
            Skin::Glass => {
                let blue = Color::Rgb(24, 92, 230);
                let white = Color::Rgb(255, 255, 255);
                Look {
                    text: Style::default().fg(white).bg(blue),
                    muted: Style::default().fg(Color::Rgb(170, 200, 255)).bg(blue),
                    highlight: Style::default()
                        .fg(white)
                        .bg(Color::Rgb(70, 130, 245))
                        .add_modifier(Modifier::BOLD),
                    accent: Style::default().fg(white).bg(blue),
                    background: Style::default().bg(blue),
                    upper: false,
                }
            }
        }
    }
}

fn cased(look: &Look, text: &str) -> String {
    if look.upper {
        text.to_uppercase()
    } else {
        text.to_string()
    }
}

/// A host-drawn region list. It paints from `SelectState` and records each row
/// into `OptionHits`, which is all `handle_click` needs.
struct RegionRows {
    skin: Skin,
    selected: Option<usize>,
    chosen: usize,
    focused: bool,
    hits: OptionHits,
}

impl View for RegionRows {
    fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
        Size::new(available.width, REGIONS.len() as u16)
    }

    fn render(&self, area: Rect, surface: &mut Surface, _ctx: &RenderCtx) {
        self.hits.clear();
        let look = self.skin.look();
        for (index, (name, code)) in REGIONS.iter().enumerate().take(area.height.into()) {
            let row = Rect::new(area.x, area.y + index as u16, area.width, 1);
            let current = self.selected == Some(index) && self.focused;
            let style = if current { look.highlight } else { look.text };
            for x in row.x..row.right() {
                surface.set(x, row.y, ' ', style);
            }
            let (mark, filler) = match self.skin {
                Skin::Paper => (if index == self.chosen { "•" } else { " " }, ' '),
                Skin::Amber => (if current { "›" } else { " " }, '·'),
                Skin::Glass => (if index == self.chosen { "✓" } else { " " }, ' '),
            };
            let name = cased(&look, name);
            let code = cased(&look, code);
            let left = format!("{mark}{name} ");
            let right = format!(" {code} ");
            let gap = usize::from(area.width)
                .saturating_sub(left.chars().count() + right.chars().count());
            let line = format!("{left}{}{right}", filler.to_string().repeat(gap));
            surface.set_string(row.x, row.y, &line, style);
            self.hits.record(row, surface.area(), index);
        }
    }
}

/// A host-drawn track. The panel wraps it in a `RectProbe`, so the cells it
/// was given are where `SliderState::handle_mouse` maps the pointer.
struct ReplicaTrack {
    skin: Skin,
    ratio: f32,
    focused: bool,
}

impl View for ReplicaTrack {
    fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
        Size::new(available.width, 1)
    }

    fn render(&self, area: Rect, surface: &mut Surface, _ctx: &RenderCtx) {
        if area.is_empty() {
            return;
        }
        let look = self.skin.look();
        let last = area.width - 1;
        let thumb = (self.ratio * f32::from(last)).round() as u16;
        let on = if self.focused {
            look.highlight
        } else {
            look.accent
        };
        for i in 0..area.width {
            let (glyph, style) = match self.skin {
                Skin::Paper if i == thumb => ('○', on),
                Skin::Paper => ('─', look.text),
                Skin::Amber if i <= thumb => ('▮', on),
                Skin::Amber => ('▯', look.muted),
                Skin::Glass if i <= thumb => ('█', on),
                Skin::Glass => ('░', look.muted),
            };
            surface.set(area.x + i, area.y, glyph, style);
        }
    }
}

fn label(look: &Look, text: &str, focused: bool) -> Element {
    let style = if focused {
        look.accent.add_modifier(Modifier::BOLD)
    } else {
        look.muted
    };
    element(Text::new(vec![Line::styled(cased(look, text), style)]))
}

fn panel(state: &Restyle, index: usize) -> Element {
    let skin = SKINS[index];
    let look = skin.look();
    let list_focused = state.focus == Focus::Region;
    let slider_focused = state.focus == Focus::Replicas;
    let replicas = state.replicas.value() as u32;
    let total = cased(&look, &format!("Total ${} / mo", replicas * 40));

    let body = Flex::column()
        .fixed(1, label(&look, "Region", list_focused))
        .fixed(
            REGIONS.len() as u16,
            element(RegionRows {
                skin,
                selected: state.region.selected(),
                chosen: state.chosen,
                focused: list_focused,
                hits: state.hits[index].clone(),
            }),
        )
        .fixed(1, element(Spacer))
        .fixed(1, label(&look, "Replicas", slider_focused))
        .fixed(
            1,
            element(Text::new(vec![Line::styled(
                replicas.to_string(),
                look.accent.add_modifier(Modifier::BOLD),
            )])),
        )
        .fixed(
            1,
            state.tracks[index].wrap(ReplicaTrack {
                skin,
                ratio: state.replicas.ratio(),
                focused: slider_focused,
            }),
        )
        .grow(1, element(Spacer))
        .fixed(1, element(Text::new(vec![Line::styled(total, look.text)])));

    let content = match skin {
        Skin::Glass => element(
            Boxed::new(body)
                .border(BorderStyle::Rounded)
                .border_color(Color::Rgb(170, 200, 255))
                .padding(Padding::symmetric(1, 0)),
        ),
        _ => element(body),
    };
    element(
        Flex::column()
            .background(look.background)
            .padding(Padding::symmetric(2, 1))
            .grow(1, content),
    )
}

fn scene(state: &Restyle) -> Element {
    let panels = Flex::row()
        .gap(1)
        .grow(1, panel(state, 0))
        .grow(1, panel(state, 1))
        .grow(1, panel(state, 2));
    element(Flex::column().grow(1, element(panels)).fixed(
        1,
        element(Text::raw(
            "tab list/slider · arrows · type to jump · click/drag · esc quit",
        )),
    ))
}

fn outcome(outcome: InputOutcome) -> UpdateResult {
    match outcome {
        InputOutcome::Ignored | InputOutcome::Consumed => UpdateResult::Clean,
        _ => UpdateResult::Dirty,
    }
}

fn update(state: &mut Restyle, event: &Event, now: Instant) -> UpdateResult {
    match event {
        Event::Key(key) if key.plain() && key.code == KeyCode::Esc => UpdateResult::Exit,
        Event::Key(key) if key.plain() && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) => {
            state.focus = match state.focus {
                Focus::Region => Focus::Replicas,
                Focus::Replicas => Focus::Region,
            };
            UpdateResult::Dirty
        }
        Event::Key(_) if state.focus == Focus::Region => {
            let labels = REGIONS.map(|(name, _)| name);
            match state.region.handle(event, REGIONS.len()) {
                InputOutcome::Submitted => {
                    state.chosen = state.region.selected().unwrap_or(state.chosen);
                    UpdateResult::Dirty
                }
                InputOutcome::Cancelled => UpdateResult::Exit,
                InputOutcome::Ignored => outcome(state.region.handle_typeahead(
                    event,
                    &mut state.typeahead,
                    &labels,
                    now,
                )),
                other => outcome(other),
            }
        }
        Event::Key(_) => outcome(state.replicas.handle(event)),
        Event::Mouse(mouse) => {
            if let MouseKind::Down(_) = mouse.kind {
                for hits in &state.hits {
                    let result =
                        state
                            .region
                            .handle_click(event, REGIONS.len(), hits, ClickAction::Choose);
                    if result != InputOutcome::Ignored {
                        state.focus = Focus::Region;
                        state.chosen = state.region.selected().unwrap_or(state.chosen);
                        return UpdateResult::Dirty;
                    }
                }
                for (index, track) in state.tracks.iter().enumerate() {
                    if state.replicas.handle_mouse(event, track.rect()) != InputOutcome::Ignored {
                        state.focus = Focus::Replicas;
                        state.dragging = Some(index);
                        return UpdateResult::Dirty;
                    }
                }
                return UpdateResult::Clean;
            }
            let Some(index) = state.dragging else {
                return UpdateResult::Clean;
            };
            let result = state
                .replicas
                .handle_mouse(event, state.tracks[index].rect());
            if !state.replicas.is_dragging() {
                state.dragging = None;
            }
            outcome(result)
        }
        _ => UpdateResult::Clean,
    }
}

fn main() -> io::Result<()> {
    let cli = support::Cli::parse()?;
    let theme = cli.theme;
    let mut state = Restyle::new();
    if cli.args.iter().any(|argument| argument == "--dump") {
        // One frame as text, after typing "sy" so a highlight shows.
        for c in ['s', 'y'] {
            let _ = update(
                &mut state,
                &Event::Key(Key::new(KeyCode::Char(c))),
                Instant::now(),
            );
        }
        let buffer = tuika::testing::render(scene(&state).as_ref(), 92, 20, &theme);
        println!("{}", tuika::testing::grid(&buffer));
        return Ok(());
    }
    let runner = Runner::new(RunnerConfig {
        screen_mode: ScreenMode::Alternate.with_mouse_capture(),
        ..RunnerConfig::default()
    });
    runner.run(
        &theme,
        from_fn(
            &mut state,
            |state, _frame| scene(state),
            |state, signal| match signal {
                Signal::Event(event) => update(state, &event, Instant::now()),
                Signal::Tick => UpdateResult::Clean,
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuika::event::{Mouse, MouseButton};
    use tuika::testing::{grid, render};

    fn paint(state: &Restyle) -> String {
        grid(&render(scene(state).as_ref(), 92, 20, &Theme::default()))
    }

    fn find(screen: &str, needle: &str, nth: usize) -> (u16, u16) {
        screen
            .lines()
            .enumerate()
            .flat_map(|(row, line)| {
                line.match_indices(needle)
                    .map(move |(byte, _)| (line[..byte].chars().count() as u16, row as u16))
            })
            .nth(nth)
            .unwrap_or_else(|| panic!("{needle:?} #{nth} on screen:\n{screen}"))
    }

    #[test]
    fn every_skin_takes_keys_typeahead_clicks_and_drags() {
        let mut state = Restyle::new();
        let now = Instant::now();
        let key = |code| Event::Key(Key::new(code));

        // Typeahead reaches Sydney in all three panels at once.
        let _ = update(&mut state, &key(KeyCode::Char('s')), now);
        let _ = update(&mut state, &key(KeyCode::Char('y')), now);
        assert_eq!(state.region.selected(), Some(5));

        // A click on the amber panel's "FRANKFURT" chooses it.
        let screen = paint(&state);
        let (column, row) = find(&screen, "FRANKFURT", 0);
        let click = Event::Mouse(Mouse::at(MouseKind::Down(MouseButton::Left), column, row));
        assert_eq!(update(&mut state, &click, now), UpdateResult::Dirty);
        assert_eq!(state.chosen, 2);

        // Press the glass track's first cell and drag to the far right.
        let screen = paint(&state);
        let track = state.tracks[2].rect();
        assert!(track.width > 0, "glass track painted:\n{screen}");
        let at = |kind, column| Event::Mouse(Mouse::at(kind, column, track.y));
        let _ = update(
            &mut state,
            &at(MouseKind::Down(MouseButton::Left), track.x),
            now,
        );
        assert_eq!(state.replicas.value(), 1.0);
        assert_eq!(state.focus, Focus::Replicas);
        let _ = update(
            &mut state,
            &at(MouseKind::Drag(MouseButton::Left), 200),
            now,
        );
        assert_eq!(state.replicas.value(), 20.0);
        let _ = update(&mut state, &at(MouseKind::Up(MouseButton::Left), 200), now);
        assert_eq!(state.dragging, None);

        // Keys on the focused slider step it.
        let _ = update(&mut state, &key(KeyCode::Left), now);
        assert_eq!(state.replicas.value(), 19.0);
        assert!(paint(&state).contains("$760 / MO"), "amber panel");
        assert!(paint(&state).contains("$760 / mo"), "paper panel");
    }
}
