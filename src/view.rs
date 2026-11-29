//! The `View` trait — the extensibility boundary for components.
//!
//! Design note (why not a React-style reconciler): `tuika` rebuilds the view
//! tree from application state every frame, which is cheap because ratatui
//! already diffs the resulting cell buffer against the terminal. So views are
//! ephemeral *render descriptions* (immediate-mode structure), while the
//! interactive state that must survive across frames — scroll offset, current
//! selection, editor cursor — lives in host-persisted `State` structs (the
//! ratatui `StatefulWidget` idiom). Adding a component means implementing
//! `View` for its render, and, if interactive, a small state struct with an
//! event handler. No trait-object tree to reconcile.

use std::cell::RefCell;

use crate::geometry::Rect;

use super::geometry::Size;
use super::style::{StyleBundle, StyleResolver, StyleRole, StyleSheet, Theme};

/// The space available to a view on one axis during intrinsic measurement.
///
/// Most callers have a concrete cell extent and use [`Definite`](Self::Definite).
/// Layout containers with intrinsic track sizing can instead ask for the
/// smallest unwrapped contribution or the preferred unconstrained extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AvailableSpace {
    /// A concrete number of terminal cells.
    Definite(u16),
    /// The smallest extent the content can occupy without avoidable overflow.
    MinContent,
    /// The preferred extent when the axis is unconstrained.
    MaxContent,
}

impl AvailableSpace {
    const fn fallback(self) -> u16 {
        match self {
            Self::Definite(cells) => cells,
            Self::MinContent => 0,
            Self::MaxContent => u16::MAX,
        }
    }
}

/// A layout engine's complete measurement request for a view.
///
/// `known_*` means the layout algorithm has already resolved that axis. The
/// default [`View::measure_request`] implementation adapts this richer request
/// to the original [`View::measure`] method, so existing third-party views keep
/// working. Width-sensitive built-ins can override it when min/max-content or
/// one-known-axis measurement materially changes their intrinsic contribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MeasureRequest {
    /// Width already fixed by the parent layout pass.
    pub known_width: Option<u16>,
    /// Height already fixed by the parent layout pass.
    pub known_height: Option<u16>,
    /// Width constraint when the width is not already known.
    pub available_width: AvailableSpace,
    /// Height constraint when the height is not already known.
    pub available_height: AvailableSpace,
}

impl MeasureRequest {
    /// Measure within a concrete cell rectangle, with neither axis pre-resolved.
    pub const fn new(available: Size) -> Self {
        Self {
            known_width: None,
            known_height: None,
            available_width: AvailableSpace::Definite(available.width),
            available_height: AvailableSpace::Definite(available.height),
        }
    }

    /// Supply a width the parent has already resolved.
    pub const fn with_known_width(mut self, width: u16) -> Self {
        self.known_width = Some(width);
        self
    }

    /// Supply a height the parent has already resolved.
    pub const fn with_known_height(mut self, height: u16) -> Self {
        self.known_height = Some(height);
        self
    }

    /// Change the width sizing mode used when width is not known.
    pub const fn with_available_width(mut self, available: AvailableSpace) -> Self {
        self.available_width = available;
        self
    }

    /// Change the height sizing mode used when height is not known.
    pub const fn with_available_height(mut self, available: AvailableSpace) -> Self {
        self.available_height = available;
        self
    }

    /// The concrete fallback passed to legacy [`View::measure`] implementations.
    pub fn fallback_available(self) -> Size {
        Size::new(
            match self.known_width {
                Some(width) => width,
                None => self.available_width.fallback(),
            },
            match self.known_height {
                Some(height) => height,
                None => self.available_height.fallback(),
            },
        )
    }

    pub(crate) fn resolve(self, measured: Size) -> Size {
        Size::new(
            resolve_axis(self.known_width, self.available_width, measured.width),
            resolve_axis(self.known_height, self.available_height, measured.height),
        )
    }
}

fn resolve_axis(known: Option<u16>, available: AvailableSpace, measured: u16) -> u16 {
    known.unwrap_or(match available {
        AvailableSpace::Definite(limit) => measured.min(limit),
        AvailableSpace::MinContent | AvailableSpace::MaxContent => measured,
    })
}
use super::surface::Surface;
use crate::access::{AccessFrame, Node};
use crate::mouse::ContentWindow;
use crate::term::image::{ImageLayer, ImageSupport};
use crate::term::text_size::TextSizing;

/// Original text rendered in a frame, used to preserve source line breaks when copying.
#[derive(Clone, Debug, Default)]
pub(crate) struct SelectionSource {
    pub(crate) area: Rect,
    pub(crate) text: String,
}

/// Per-frame selection metadata collected while rendering: the original text
/// behind rendered paragraphs, and the panel regions a drag selection is
/// confined to.
#[derive(Debug, Default)]
pub(crate) struct SelectionFrame {
    sources: RefCell<Vec<SelectionSource>>,
    regions: RefCell<Vec<Rect>>,
    windows: RefCell<Vec<ContentWindow>>,
}

impl SelectionFrame {
    pub(crate) fn clear(&self) {
        self.sources.borrow_mut().clear();
        self.regions.borrow_mut().clear();
        self.windows.borrow_mut().clear();
    }

    pub(crate) fn push_source(&self, area: Rect, text: String) {
        self.sources
            .borrow_mut()
            .push(SelectionSource { area, text });
    }

    /// Record a selectable panel. Regions are pushed parent-before-child, so
    /// the *last* one containing a cell is the innermost panel there.
    pub(crate) fn push_region(&self, area: Rect) {
        self.regions.borrow_mut().push(area);
    }

    /// Record a scrolled view's content mapping (and its panel region).
    pub(crate) fn push_window(&self, window: ContentWindow) {
        self.regions.borrow_mut().push(window.area);
        self.windows.borrow_mut().push(window);
    }

    /// Take the frame's scrolled-content windows, leaving it empty.
    pub(crate) fn take_windows(&self) -> Vec<ContentWindow> {
        std::mem::take(&mut self.windows.borrow_mut())
    }

    /// Take the frame's text sources, leaving it empty (the next paint clears
    /// it anyway, so nothing needs a copy).
    pub(crate) fn take_sources(&self) -> Vec<SelectionSource> {
        std::mem::take(&mut self.sources.borrow_mut())
    }

    /// Take the frame's panel regions, leaving it empty.
    pub(crate) fn take_regions(&self) -> Vec<Rect> {
        std::mem::take(&mut self.regions.borrow_mut())
    }
}

/// Context threaded to every [`View::measure`] and [`View::render`] call.
#[derive(Clone)]
pub struct RenderCtx<'a> {
    /// The active theme supplying colors for this frame.
    pub theme: &'a Theme,
    /// The active stylesheet mapping semantic roles to styles. Defaults to
    /// [`StyleSheet::from_theme`] (owned by value, so a plain
    /// [`RenderCtx::new`] needs no separate sheet); a host centralizes styling
    /// by installing its own with [`with_sheet`](Self::with_sheet) or
    /// [`paint_with_sheet`](crate::host::paint_with_sheet).
    pub sheet: StyleSheet,
    /// Optional host policy for built-in and application-defined semantic
    /// styles. Resolver results overlay the active stylesheet.
    style_resolver: Option<&'a dyn StyleResolver>,
    /// Graphics protocol and per-frame placement collector supplied by a host.
    image_graphics: Option<(ImageSupport, &'a ImageLayer)>,
    /// Whether the terminal draws OSC 66 sized text, supplied by a host.
    text_sizing: TextSizing,
    selection: Option<&'a SelectionFrame>,
    /// Screen-reader collector supplied by a host; `None` on an ordinary paint.
    access: Option<&'a AccessFrame>,
    layout_pass: bool,
    /// Paint motion as its resting frame; see [`reduced_motion`](Self::reduced_motion).
    reduced_motion: bool,
    /// Whether the focused component of the frame is this one. Containers pass
    /// this down unchanged; focus-aware leaves use it to highlight borders.
    pub focused: bool,
}

impl<'a> RenderCtx<'a> {
    /// A root context for `theme`, unfocused, with the theme's default stylesheet.
    pub fn new(theme: &'a Theme) -> Self {
        Self {
            theme,
            sheet: StyleSheet::from_theme(theme),
            style_resolver: None,
            image_graphics: None,
            text_sizing: TextSizing::Unsupported,
            selection: None,
            access: None,
            layout_pass: false,
            reduced_motion: false,
            focused: false,
        }
    }

    /// Replace the stylesheet, keeping the theme and focus.
    pub fn with_sheet(mut self, sheet: StyleSheet) -> Self {
        self.sheet = sheet;
        self
    }

    /// Install a host resolver for built-in and application-defined roles.
    pub fn with_style_resolver(mut self, resolver: &'a dyn StyleResolver) -> Self {
        self.style_resolver = Some(resolver);
        self
    }

    /// Install the graphics protocol and placement layer for this frame.
    ///
    /// [`Runner`](crate::Runner) supplies this automatically on a real
    /// terminal. Custom hosts can use it with
    /// [`paint_with_context`](crate::paint_with_context), then emit and clear
    /// the layer after flushing the cell frame.
    pub fn with_image_graphics(mut self, support: ImageSupport, layer: &'a ImageLayer) -> Self {
        self.image_graphics = Some((support, layer));
        self
    }

    /// Install a screen-reader collector for this frame.
    ///
    /// Views then record [`Node`]s into it through
    /// [`record_access`](Self::record_access); read the frame back with
    /// [`AccessFrame::document`] once it is painted. See [`crate::access`].
    pub fn with_access(mut self, frame: &'a AccessFrame) -> Self {
        self.access = Some(frame);
        self
    }

    /// Ask views to paint motion as a still frame.
    ///
    /// Runners set this from
    /// [`access::prefers_reduced_motion`](crate::access::prefers_reduced_motion);
    /// custom hosts can do the same.
    pub fn with_reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced_motion = reduced;
        self
    }

    /// Whether the user asked for less motion. Animated views (spinners,
    /// indeterminate progress) then hold one resting frame instead of
    /// changing every tick; a frame counter the host passes in is ignored.
    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    /// The screen-reader collector installed for this frame, if any.
    pub fn access(&self) -> Option<&'a AccessFrame> {
        self.access
    }

    /// Record a screen-reader [`Node`] built by `node`.
    ///
    /// `node` runs only when a collector is installed, so an ordinary paint
    /// pays nothing for labels it would never read. Give the node the area it
    /// covers clipped to the surface (`area.intersection(surface.area())`).
    pub fn record_access(&self, node: impl FnOnce() -> Node) {
        if let Some(frame) = self.access {
            frame.record(node());
        }
    }

    /// This context with no screen-reader collector, for decoration.
    pub(crate) fn without_access(&self) -> RenderCtx<'a> {
        let mut ctx = self.clone();
        ctx.access = None;
        ctx
    }

    /// Tell the collector an overlay is about to paint over `area`.
    pub(crate) fn begin_access_overlay(&self, area: Rect, modal: bool) {
        if let Some(frame) = self.access {
            frame.begin_overlay(area, modal);
        }
    }

    /// Declare whether the terminal draws OSC 66 sized text.
    ///
    /// [`Runner`](crate::Runner) supplies [`TextSizing::detect`] automatically;
    /// custom hosts opt in here. Views that scale text
    /// ([`LargeText`](crate::components::LargeText), markdown's large headings)
    /// fall back to normal-size rendering while this is unsupported.
    pub fn with_text_sizing(mut self, sizing: TextSizing) -> Self {
        self.text_sizing = sizing;
        self
    }

    /// Whether the host declared OSC 66 sized text support.
    pub fn text_sizing(&self) -> TextSizing {
        self.text_sizing
    }

    /// This context marked as a layout-only pass (see
    /// [`is_layout_pass`](Self::is_layout_pass)).
    pub(crate) fn for_layout_pass(&self) -> RenderCtx<'a> {
        // The screen-reader collector is withheld as well: the paint that
        // follows records the frame's nodes, and recording them here too would
        // describe the screen twice.
        RenderCtx {
            layout_pass: true,
            access: None,
            ..self.clone()
        }
    }

    /// Whether this render is a layout-only pass from
    /// [`probe::resolve_layout`](crate::probe::resolve_layout): its cells are
    /// discarded, and a view must not record anything that outlives the frame
    /// towards the terminal, such as an image placement. Ordinary views need
    /// not check it; only views with such side effects do.
    pub fn is_layout_pass(&self) -> bool {
        self.layout_pass
    }

    pub(crate) fn with_selection(mut self, selection: &'a SelectionFrame) -> Self {
        self.selection = Some(selection);
        self
    }

    pub(crate) fn record_selection_source(&self, area: Rect, source: String) {
        if let Some(selection) = self.selection {
            selection.push_source(area, source);
        }
    }

    /// Mark `area` as a selectable panel: a drag that starts inside it selects
    /// only within it, instead of streaming across the whole screen.
    pub(crate) fn record_selection_region(&self, area: Rect) {
        if let Some(selection) = self.selection {
            selection.push_region(area);
        }
    }

    /// Report that `window.area` shows scrolled content starting at
    /// `window.first_row`.
    ///
    /// The runner's built-in text selection anchors a drag that starts here to
    /// content rows rather than screen rows, so the selection survives the
    /// view scrolling and can span more than one screen (see
    /// [`ContentSelection`](crate::mouse::ContentSelection)). The area also
    /// becomes a selectable panel, like a bordered box. `Scroll`, `Viewport`,
    /// and `ItemScroll` call this themselves; a custom scrolling view calls it
    /// from [`View::render`] with the rect its content occupies (scrollbar
    /// excluded). Outside a runner with text selection it does nothing.
    pub fn record_scrolled_content(&self, window: ContentWindow) {
        if let Some(selection) = self.selection
            && !window.area.is_empty()
        {
            selection.push_window(window);
        }
    }

    /// Graphics protocol and placement layer supplied by the current host.
    pub fn image_graphics(&self) -> Option<(ImageSupport, &'a ImageLayer)> {
        self.image_graphics
    }

    /// Resolve a semantic style from the stylesheet and optional host policy.
    ///
    /// Unknown roles start empty, so companion crates and applications can
    /// define their own [`StyleRole`] constants without extending tuika.
    pub fn style(&self, role: StyleRole) -> StyleBundle {
        let base = self.sheet.resolve_style(role).unwrap_or_default();
        self.style_resolver
            .and_then(|resolver| resolver.resolve(role))
            .map_or(base, |override_bundle| base.overlay(override_bundle))
    }

    pub(crate) fn style_resolver_key(&self) -> Option<(usize, u64)> {
        self.style_resolver.map(|resolver| {
            let identity = std::ptr::from_ref(resolver).cast::<()>() as usize;
            (identity, resolver.revision())
        })
    }

    /// A child context with an explicit focus flag.
    pub fn with_focus(&self, focused: bool) -> RenderCtx<'a> {
        RenderCtx {
            theme: self.theme,
            sheet: self.sheet,
            style_resolver: self.style_resolver,
            image_graphics: self.image_graphics,
            text_sizing: self.text_sizing,
            selection: self.selection,
            access: self.access,
            layout_pass: self.layout_pass,
            reduced_motion: self.reduced_motion,
            focused,
        }
    }
}

/// A drawable, measurable UI element.
///
/// `measure` reports the intrinsic content size the view would like given
/// `available` and the same active theme, stylesheet, and focus state that its
/// render will receive; the flex solver uses it for `Dimension::Auto` sizing.
/// `render` paints into the `area` the layout assigned, through the clipped
/// `surface`. A view may borrow application state; use it as the root of a
/// [`ScopedScene`](crate::ScopedScene) when it needs Tuika-owned overlays.
pub trait View {
    /// Report the intrinsic content size wanted given `available` and `ctx`.
    fn measure(&self, available: Size, ctx: &RenderCtx) -> Size;
    /// Answer a measurement request with optional known axes and intrinsic
    /// sizing modes.
    ///
    /// The compatibility implementation delegates to [`measure`](Self::measure).
    /// Override this only when the distinction between definite,
    /// minimum-content, and maximum-content measurement affects the result.
    fn measure_request(&self, request: MeasureRequest, ctx: &RenderCtx) -> Size {
        request.resolve(self.measure(request.fallback_available(), ctx))
    }
    /// Paint the view into the assigned `area` through `surface`.
    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx);
}

/// A boxed view that may borrow data for `'view`.
///
/// Composition containers are generic over their child view type and default
/// to owned [`Element`]s. Use `ScopedElement<'_>` when a heterogeneous subtree
/// contains frame-borrowed views.
pub type ScopedElement<'view> = Box<dyn View + 'view>;

/// Boxed owned view used by retained values and cross-thread host boundaries.
pub type Element = ScopedElement<'static>;

impl View for Box<dyn View + '_> {
    fn measure(&self, available: Size, ctx: &RenderCtx) -> Size {
        (**self).measure(available, ctx)
    }

    fn measure_request(&self, request: MeasureRequest, ctx: &RenderCtx) -> Size {
        (**self).measure_request(request, ctx)
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        (**self).render(area, surface, ctx)
    }
}

/// Box a view while preserving any data it borrows.
///
/// A `'static` view naturally produces an owned [`Element`]. A borrowed view
/// produces a [`ScopedElement`] whose lifetime cannot escape the current frame.
pub fn element<'view, V: View + 'view>(view: V) -> ScopedElement<'view> {
    Box::new(view)
}

/// Build a view from separate measurement and rendering closures.
///
/// This is the concise form of a one-off [`View`] implementation. Both
/// callbacks are `Fn`, may borrow application state for the lifetime of the
/// returned view, and may be called more than once in any order during a
/// frame. They must therefore describe the same immutable state without
/// relying on call counts. Rendering receives an already-clipped [`Surface`],
/// including when the assigned area is empty.
///
/// The adapter itself does not allocate. Boxing it with [`element`] or placing
/// it in a heterogeneous container allocates exactly as any other view does.
///
/// ```
/// use tuika::prelude::*;
///
/// fn status<'state>(message: &'state str) -> ScopedElement<'state> {
///     element(view_fn(
///         |available, _ctx| Size::new(available.width, available.height.min(1)),
///         move |area, surface, ctx| {
///             surface.set_string(area.x, area.y, message, ctx.theme.muted_style());
///         },
///     ))
/// }
/// # let message = String::from("ready");
/// # let _status = status(&message);
/// ```
///
/// A borrowed view cannot escape into an owned element:
///
/// ```compile_fail
/// use tuika::prelude::*;
///
/// fn invalid(message: &str) -> Element {
///     element(view_fn(
///         |available, _ctx| available,
///         move |area, surface, ctx| {
///             surface.set_string(area.x, area.y, message, ctx.theme.text_style());
///         },
///     ))
/// }
/// ```
pub fn view_fn<M, R>(measure: M, render: R) -> impl View
where
    M: Fn(Size, &RenderCtx<'_>) -> Size,
    R: Fn(Rect, &mut Surface<'_>, &RenderCtx<'_>),
{
    ClosureView { measure, render }
}

struct ClosureView<M, R> {
    measure: M,
    render: R,
}

impl<M, R> View for ClosureView<M, R>
where
    M: Fn(Size, &RenderCtx<'_>) -> Size,
    R: Fn(Rect, &mut Surface<'_>, &RenderCtx<'_>),
{
    fn measure(&self, available: Size, ctx: &RenderCtx) -> Size {
        (self.measure)(available, ctx)
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        (self.render)(area, surface, ctx);
    }
}

/// A closure-backed view for custom terminal-cell drawing.
///
/// The callback receives the assigned area, an already-clipped [`Surface`],
/// and the current [`RenderCtx`]. It is the small escape hatch for charts,
/// terminal grids, and incremental migrations that do not warrant a named
/// component.
///
/// ![custom drawing demo](https://raw.githubusercontent.com/everruns/tuika/main/docs/demos/primitives.gif)
pub struct DrawView<F> {
    intrinsic: Size,
    draw: F,
}

impl<F> DrawView<F> {
    /// Create a draw view that measures to all available space.
    pub fn new(draw: F) -> Self {
        Self {
            intrinsic: Size::new(u16::MAX, u16::MAX),
            draw,
        }
    }

    /// Set the intrinsic size reported by [`View::measure`].
    pub fn intrinsic_size(mut self, size: Size) -> Self {
        self.intrinsic = size;
        self
    }
}

impl<F> View for DrawView<F>
where
    F: Fn(Rect, &mut Surface<'_>, &RenderCtx<'_>),
{
    fn measure(&self, available: Size, _ctx: &RenderCtx) -> Size {
        Size::new(
            self.intrinsic.width.min(available.width),
            self.intrinsic.height.min(available.height),
        )
    }

    fn render(&self, area: Rect, surface: &mut Surface, ctx: &RenderCtx) {
        (self.draw)(area, surface, ctx);
    }
}

/// Alias for [`DrawView`] emphasizing free-form canvas-style drawing.
pub type CanvasView<F> = DrawView<F>;

#[cfg(test)]
mod draw_view_tests {
    use super::*;
    use crate::Theme;
    use crate::style::Color;
    use crate::style::{StyleBundle, StyleResolver, StyleRole};
    use crate::testing::{grid, render, render_with_context};

    const METRIC: StyleRole = StyleRole::new("example.metric");

    struct AppStyles;

    impl StyleResolver for AppStyles {
        fn resolve(&self, role: StyleRole) -> Option<StyleBundle> {
            match role {
                METRIC => Some(StyleBundle::new().fg(Color::Green).bold()),
                StyleRole::KEY_HINT_KEY => Some(StyleBundle::new().fg(Color::Yellow)),
                _ => None,
            }
        }
    }

    #[test]
    fn draw_view_is_clipped_and_reports_intrinsic_size() {
        let view = DrawView::new(
            |area: Rect, surface: &mut Surface<'_>, ctx: &RenderCtx<'_>| {
                surface.set_string(area.x, area.y, "canvas", ctx.theme.text_style());
                surface.set(area.right(), area.bottom(), 'x', ctx.theme.text_style());
            },
        )
        .intrinsic_size(Size::new(20, 3));

        let theme = Theme::default();
        assert_eq!(
            view.measure(Size::new(4, 1), &RenderCtx::new(&theme)),
            Size::new(4, 1)
        );
        assert_eq!(grid(&render(&view, 4, 1, &Theme::default())), "canv");
    }

    #[test]
    fn context_resolves_application_roles_and_overlays_built_in_defaults() {
        let view = DrawView::new(
            |area: Rect, surface: &mut Surface<'_>, ctx: &RenderCtx<'_>| {
                surface.set(area.x, area.y, 'm', ctx.style(METRIC).to_style());
                surface.set(
                    area.x + 1,
                    area.y,
                    'k',
                    ctx.style(StyleRole::KEY_HINT_KEY).to_style(),
                );
            },
        );
        let theme = Theme::default();
        let styles = AppStyles;
        let ctx = RenderCtx::new(&theme).with_style_resolver(&styles);
        let buffer = render_with_context(&view, 2, 1, &ctx);

        assert_eq!(buffer[(0, 0)].fg, Color::Green);
        assert!(
            buffer[(0, 0)]
                .modifier
                .contains(crate::style::Modifier::BOLD)
        );
        assert_eq!(buffer[(1, 0)].fg, Color::Yellow);
        assert_eq!(
            buffer[(1, 0)].bg,
            theme.accent,
            "unset resolver bg inherits"
        );
    }

    #[test]
    fn view_fn_borrows_state_and_repeats_measure_and_render() {
        let label = String::from("ready");
        let label_ref = label.as_str();
        let view = view_fn(
            move |available, _ctx| {
                Size::new(
                    available.width.min(label_ref.len() as u16),
                    available.height.min(1),
                )
            },
            move |area, surface, ctx| {
                surface.set_string(area.x, area.y, label_ref, ctx.theme.text_style());
            },
        );
        let theme = Theme::default();
        let ctx = RenderCtx::new(&theme);

        assert_eq!(view.measure(Size::new(8, 2), &ctx), Size::new(5, 1));
        assert_eq!(view.measure(Size::new(3, 1), &ctx), Size::new(3, 1));
        assert_eq!(grid(&render(&view, 5, 1, &theme)), "ready");
        assert_eq!(grid(&render(&view, 5, 1, &theme)), "ready");
    }

    #[test]
    fn view_fn_is_clipped_at_degenerate_sizes() {
        let view = view_fn(
            |available, _ctx| available,
            |area, surface, ctx| {
                surface.set_string(area.x, area.y, "borrowed region", ctx.theme.text_style());
                surface.set(area.right(), area.bottom(), 'x', ctx.theme.text_style());
            },
        );

        for width in 0..=3 {
            for height in 0..=2 {
                let buffer = render(&view, width, height, &Theme::default());
                assert_eq!(buffer.area.width, width);
                assert_eq!(buffer.area.height, height);
            }
        }
        assert_eq!(grid(&render(&view, 3, 1, &Theme::default())), "bor");
    }
}
