# Knowledge Log

## 2026-12-29

- [Architecture](specs/architecture.md) records that behavior is separable from drawing: host-drawn views reuse component state for keys, typeahead, clicks, and drags.

## 2026-12-28

- [Adaptive charts](specs/charts.md) define an opt-in ChartSpec v1 interchange format with Channelkit and mirrored conformance examples.

- [Application testing](processes/testing.md) pairs cell and semantic assertions on one paint, with explicit virtual ticks and replay.

## 2026-12-10

- **Platform accessibility bridges**
  - `access::AccessBridge` lets a companion crate publish each frame to the OS
    accessibility API. Terminal focus reporting became `Event::FocusGained` /
    `Event::FocusLost`, because a windowless bridge must follow the
    terminal's focus. See [Accessibility](specs/accessibility.md).
  - `tuika-accesskit` implements it over AccessKit's AT-SPI adapter, verified
    against Orca 46: items are spoken as the selection moves, the status line
    is a live region, an AT-SPI click becomes arrow keys plus Enter, and a
    background repaint no longer pulls Orca back into the app.

## 2026-11-29

- **Markdown headings and dialog buttons for screen readers**
  - `Markdown` records heading nodes from runs collected while flattening, and
    `ConfirmDialog` reads its actions as buttons through `TabSelect::buttons`.
    See [Accessibility](specs/accessibility.md).

- **Clipboard reads over OSC 5522**
  - `term::clipboard_read` asks the terminal for clipboard data by MIME type
    and decodes the chunked reply. Inside a runner, a `ClipboardHandle` sends
    requests between frames and the shared `term::input` decoder routes the
    replies back as `Event::Clipboard`. See [Out-of-band](specs/out-of-band.md).

- **Chips as single characters**
  - Long pastes and host mentions become atomic `TextChip`s stored as one
    private-use char each, so existing edit and undo logic treats them as a
    unit. See [Architecture](specs/architecture.md).

- **Prompt history in front of the input**
  - `InputHistory` recalls and reverse-searches entries for any text input
    through `HistoryTarget`, and persists through a host `HistoryStore`. See
    [Architecture](specs/architecture.md).

- **Follow the OS dark/light setting**
  - The runners can switch between a light and a dark theme on the terminal's
    mode 2031 reports. Because the reports arrive among keystrokes and
    crossterm stalls on them, input goes through a tuika-owned decoder while
    following. See [Out-of-band escapes](specs/out-of-band.md) and
    [Theming and styling](specs/styling.md).

## 2026-11-26

- **Program resume (OSC 7577)**
  - `term::program_resume` signs resume reports with the terminal's per-pty
    token and ships the terminal-side `verify`, so the PTY suite can act as a
    restoring terminal end to end. See
    [Out-of-band escapes](specs/out-of-band.md).

## 2026-11-24

- Desktop attention protocols

Added opt-in bounded OSC 9 and OSC 777 notifications and scoped focus reporting.
Hosts retain notification policy, consent and unread state. Prepared the 0.14
minor release for the accumulated public API changes.

## 2026-11-21

- **Command palette and prompts**
  - `components::Prompt` brings Rex's `ui.input` / `ui.pick` model to tuika as
    host-owned state with a fixed set of no-answer reasons; the command
    palette is a pick prompt over the keymap catalog. See
    [Keymap engine](specs/keymap.md).

- **Keymap key modes**
  - Bindings can live in named modes on a stack checked newest first, with
    exclusive modes, blocked keys, Escape-to-leave, and once-modes;
    `Dispatch::Consumed` reports keys the keymap used itself. See
    [Keymap engine](specs/keymap.md).

- **Keymap catalog, diagnostics, leader, and dump**
  - The keymap gains a command catalog searched with the shared fuzzy
    ranking, static diagnostics that separate dead bindings from intended
    overrides, a dispatch-time `<leader>`, and a source-located dump. See
    [Keymap engine](specs/keymap.md).

- **Downsample colors at the backend, not in themes**
  - Runners detect a `ColorDepth` and the backend maps truecolor cells to the
    nearest 256- or 16-color value as it writes them; buffers keep theme
    colors. Detection reduces only on positive evidence of a limited terminal. See
    [Styling](specs/styling.md).

- **Frames carry screen-reader semantics**
  - Views may record role, label, value, and state while painting; unlabelled
    cells are read back as text, and container nodes group what they hold.
    This is the base of the accessibility mode. See
    [Accessibility](specs/accessibility.md).

- **Kitty images can be cells (Unicode placeholders)**
  - On Kitty and Ghostty the `Image` view paints placeholder cells naming its
    image id, so pictures scroll, clip, and sit under overlays like text, and
    tmux works through passthrough. Ids are assigned at record time and
    survive `invalidate`. See [Image rendering](specs/images.md).

- **Probe Kitty keyboard support**
  - The startup probe also asks `CSI ? u`; its answer, not the environment,
    decides `Capabilities::kitty_keyboard`. The fence is now DA1's CSI final
    byte specifically, since the keyboard answer is a CSI frame too. See
    [Out-of-band escapes](specs/out-of-band.md).

- **A devtools inspector behind a feature**
  - `tuika::devtools` paints traced layout rects, focus and route, the pending
    key sequence, frame time, damaged cells, and an event log over the frame.
    The runner supplies what it owns; the host supplies what only it has. See
    [Devtools inspector](specs/devtools.md).

- **Kitty images are sent once and placed by id**
  - The image layer now keeps what the terminal holds between frames, so a
    frame where no image changed or moved writes nothing; the runner
    invalidates it from the terminal's screen epoch. Replaces the
    "re-transmit every frame" design. See [Image rendering](specs/images.md).
- **Runners own OSC 7501 program status**
  - A host sets one status value and the runner reports it on change, clears
    only `working`/`blocked` on exit, and can mirror OSC 9;4 from it. See
    [Out-of-band terminal escapes](specs/out-of-band.md).
- **OSC 7501 detection is read, and reports adapt to it**
  - The `?` reply is parsed behind the DA1 fence; missing states fall back to
    the nearest meaning.
- **Task trees report as OSC 7501 child records**
  - The runner diffs a host's task tree into `parent/child` records.
- **Program status is assertable in tests**
  - `testing::StatusRecorder` reads reports back as values; see
    [Testing](processes/testing.md).
- **Window titles are borrowed and restored**
  - `term::title` pushes the terminal's title before the first change and pops
    it on exit; Rex is detected from `REX_BLOCK`.
- **Desktop notifications pick a protocol and rate-limit**
  - `term::attention` gains OSC 99; the runner chooses OSC 99/777/9 from the
    environment (none when unsure) and sends at most one per interval.

- **Shortcuts on non-Latin layouts**
  - Unmatched Ctrl/Alt chords retry as the QWERTY key in the same position;
    plain characters stay text and explicit bindings win. A built-in table
    stands in for Kitty's base-layout key, which crossterm drops. See
    [Keymap](specs/keymap.md).
- **Sized text through OSC 66**
  - Kitty's text sizing protocol joins the out-of-band set as the first escape
    that carries its own text, so it is detection-gated with a normal-size
    fallback, and it lives in the cell grid (origin cell plus `Skip` block)
    rather than in a post-frame layer. Markdown can lay level-one headings out
    for it. See [Out-of-band escapes](specs/out-of-band.md) and
    [Markdown](specs/markdown.md).

- **Split-footer hosts can lay out before they publish**
  - `probe::resolve_layout` runs a view tree's layout without painting, so a
    footer can size its transcript region from the tree it paints and publish
    the overflow first. It closes the gap that kept yolop's inline renderer on
    hand-written layouts. See [Screen modes](specs/screen-modes.md).

- **Translucent overlays**
  - Overlays can tint the layers behind them or be semi-transparent. Alpha is a
    layer property resolved into opaque cells at composite time, with a dim or
    opaque fallback for colors that have no RGB value. See
    [Architecture](specs/architecture.md).

- **Sextant and octant blitters**
  - `Blitter` names the sub-cell glyph sets (half-block, quadrant, sextant,
    octant, Braille) shared by `FrameBufferView`, an opt-in `Image` mosaic
    fallback, and chart lines. Finer sets stay opt-in because terminal fonts
    may lack them. See [Images](specs/images.md) and
    [Adaptive charts](specs/charts.md).

- **A real editor beside the composer**
  - `TextArea` adds selection, row-local undo, word and visual-row motion, and
    mouse input over the shared `TextInputState` buffer; the view records its
    frame into the state so input needs no host-supplied size. See
    [Architecture](specs/architecture.md).

- **Chart annotations join the portable grammar**
  - Bands, value/position reference lines, dashed strokes, grid lines, axis
    titles, and per-series legend visibility are now part of `tuika-charts`'
    shared grammar, each with a parity rule for both renderers; grid lines
    leave the non-goals. Graphics plots map onto cell centres so tick labels
    sit level with their pixels. See [Adaptive charts](specs/charts.md).

## 2026-11-15

- **Publish through crates.io trusted publishing**
  - `publish.yml` now trades its GitHub OIDC token for a run-scoped crates.io
    token instead of reading a stored `CARGO_REGISTRY_TOKEN`, after that secret
    expired and failed a publish. See [Release](processes/release.md).

## 2026-10-09

- **Bound work at existing ownership boundaries**
  - Syntax limits and caching wrap the host highlighter trait; measurement
    needs geometry alone. Paste splices once. Footer height changes keep the
    terminal backend and scrollback, while resize input invalidates assumptions
    about physical cells even at unchanged final geometry. Captured selection
    expands by words/rows and copies on release. Clipboard transport framing
    belongs beside the OSC encoder. See [Markdown](specs/markdown.md),
    [Screen modes](specs/screen-modes.md),
    [Architecture](specs/architecture.md), and
    [Out-of-band escapes](specs/out-of-band.md).

## 2026-10-08

- **One application-layout primitive, explicit host policy**
  - Removed the public `AppShell` preset: its single-growing-body allocation
    duplicated Flex while fixing a chrome policy that general multi-pane
    applications need to choose themselves. `view!` exposes `FlexItemStyle`
    through `styled(style)` so sizing constraints do not require abandoning
    declarative composition. SelectionScreen remains a useful picker preset:
    it owns viewport derivation, not host state or general application layout.
    See [Architecture](specs/architecture.md).

## 2026-10-07

- **Some examples only prove themselves in a terminal**
  - OSC 7501 program status changes nothing in tuika's own grid, so the
    `program_status` recording runs the example in a tuios pane beside
    `tuios get-agent-state`, embedded in the terminal features guide while the
    README links to it. Checking against tuios also found two
    reports tuika encoded but every conforming terminal discards (ids over the
    128-byte or 8-level limits, C1 controls in text); they now encode to `None`.
    See [Documentation](specs/documentation.md).

## 2026-09-15

- **A dependency is not dropped until its documentation is**
  - tuika stopped depending on ratatui one release earlier, but the public
    guides still imported `ratatui::style::Color`, the getting-started page
    still said ratatui "remains underneath", and three companion crates still
    declared a `ratatui-core` they no longer referenced — `tuika-codeformatters`
    still declared the whole `ratatui` umbrella and named it public interface.
    All of it was corrected before 0.12.0 shipped. See
    [Architecture](specs/architecture.md) and
    [Documentation](specs/documentation.md).
  - Worth keeping because nothing failed: the code compiled, the tests passed,
    and the only readers who would have noticed were new users following an
    import that no longer exists. A removal has a documentation and manifest
    tail, and the release that announces it is the deadline for clearing it.

- **A demo recording can fail without anything failing**
  - `docs/demos/scroll.gif` never showed the Scroll scene: the demo process was
    suspended during the capture, so every frame was a bash prompt carrying a
    maintainer's absolute path — and `demo -- check`, which asks only that an
    asset exist at the right size, passed it. Re-recorded, and the class is now
    closed from two sides: the generated tape keeps the recording host off the
    screen, and `scripts/gen-demos.sh` fails when an asset was not rewritten by
    the run. See [Documentation](specs/documentation.md).
  - Worth keeping because both defects were invisible to the integrity gate that
    exists to catch stale assets: what a recording *depicts* is outside what the
    check can see, so the guards belong at capture time.

## 2026-09-14

- **A CI gate that cannot fail is worse than no gate**
  - The MSRV job reported green for weeks while never running the MSRV: it
    installed 1.88 and set it as the `rustup` default, which
    `rust-toolchain.toml`'s development pin silently outranks, so every check
    ran on the newer toolchain. A multi-line inline table then reached `main`
    and left the workspace unable to parse `Cargo.toml` on its own declared
    floor. The job now pins `RUSTUP_TOOLCHAIN` and asserts the active version
    against `rust-version` before it checks anything.
    See [Testing](processes/testing.md).
  - Worth keeping because the failure was in the *evidence*, not the code: the
    signal everyone trusted was measuring the wrong thing, so the bug it existed
    to catch was the one it let through. Any job pinning a toolchain, platform,
    or feature set should prove what it selected rather than assume the request
    took effect.
  - The MSRV is also a manifest constraint. Cargo parses before it compiles, so
    manifest syntax newer than the floor fails the workspace with an error that
    names no code; `tests/manifest.rs` now rejects that shape on any toolchain.

## 2026-08-22

- **Published guides share one checked route inventory**
  - The input-routing guide existed in `docs/` but remained unreachable on
    tuika.dev because separate worker, link-rewrite, verification, and deployment
    allowlists omitted it. The worker, link rewriting, and build verification
    now share one inventory, checked against every public guide and
    component-family source; a regression test pins deployment routing to it.

- **Selection is scoped by what the frame drew, not by the screen**
  - Runner-provided drag selection streamed across the whole cell grid, so a
    drag inside a sidebar picked up whatever pane sat beside it. Panels are the
    unit a reader means: a bordered `Boxed` now records its inner rect while
    rendering, and the gesture is confined to the innermost region under the
    press. See [Architecture](specs/architecture.md).
  - Worth keeping because it sets a precedent: render-time regions (like the
    text sources behind copy) are how the selection layer learns structure a
    flat cell buffer has thrown away.

- **A link's underline is a whitespace question, not a link question**
  - The reported bug was a bold bare URL whose underline ran past the URL. The
    cause was in the wrap pass: the space re-inserted between two words inherited
    the style and href of the preceding word, so any span boundary that happened
    to be a link leaked one cell. [Markdown](specs/markdown.md) now states the
    rule the fix restored — the collapsed separator carries the style of the
    source whitespace, and a boundary with no whitespace behind it gets no space.
  - Worth keeping because the symptom and the cause sat in different concepts:
    nothing about link handling was wrong.

- **Runnable-first example commands**
  - Standardized examples that also generate assets: their no-argument form now
    renders in a real terminal, an explicit SVG path selects offline output, and
    `--theme <name>` applies to both paths. Demo generators pass committed output
    paths explicitly.
- **HiDPI recording density needs an integer display scale**
  - The demo family was recorded around 1800 px and displayed at 880 px. Although
    that supplied more than two source pixels per displayed pixel, the fractional
    ratio forced browser resampling across terminal glyph edges and made the GIFs
    look softer than the live application.
  - Repository-owned 880 px embeds now record at exactly 1760 px, with even-sized
    fonts for full-screen scenes. The component-gallery integrity check reads GIF
    and PNG headers and rejects any recording that drifts from that width.
- **Repository-owned documentation captures use Solarized Dark**
  - Component scenes, the hero, styling gallery, the Codex whole-app example,
    companion integrations, chart screenshots, and generated image SVG receive
    the bundled `solarized-dark` theme explicitly from their generators. A
    shared shell palette keeps VHS padding and window chrome aligned with the
    cells the application paints.
  - The per-theme comparison gallery remains one capture per bundled theme, and
    palette showcases retain what they demonstrate: external hosts keep their
    real palette, and the in-repo Workbench keeps its original warm
    copper-and-plum identity. Interactive example defaults are unchanged; this
    is a documentation identity choice.

- **README demo assets track the current repository captures**
  - Release-pinning the root README's hero and image demo made every regenerated
    visual invisible there until the next version tag. Those two embeds now
    track `main`, while the stable logo and public guide links remain pinned to
    the release and release-note screenshots remain immutable historical proof.

- **Application-scale examples belong beside the products in the showcase**
  - `workbench_demo` is a deterministic in-repo application shell, recorded from
    its real binary and presented beside host applications rather than split
    into the component gallery. Its source, recording, and generator follow the
    same co-location rule as the Codex replica.
  - The showcase is composed from tuika views rather than buffer-painted
    facsimiles: native bordered panels preserve framework behavior such as
    panel-confined drag selection, while the chart and syntax highlighter come
    from tuika's published companion crates.
  - Application showcases may define an intentional palette; the recorder must
    use the same background so terminal padding remains part of one surface.

## 2026-08-21

- **tuika owns the cell grid; ratatui is now optional interop**
  - The `ratatui-core` dependency was removed. tuika owns `Rect`/`Position`,
    `Color`/`Modifier`/`Style`, `Line`/`Span`, `Buffer`/`Cell`, the `Backend`
    trait, `TestBackend`, and the `Terminal` render loop including the inline
    viewport. The default graph went from 55 crates to 32, and the cold
    dependency build from ~32s to ~6s. See
    [architecture.md](specs/architecture.md#why-tuika-owns-the-cell-grid).
  - The trigger was not size but **version coupling**: every `View` signature
    named a `ratatui-core` type, so a major bump there was a breaking release
    for tuika, all four companion crates, and every host simultaneously. The
    maintenance process already recorded that as "an interoperability event, not
    a routine upgrade" — owning the vocabulary removes the event.
  - Roughly half the removed weight was for code tuika never called: `kasuari`
    (a Cassowary solver), `lru`, and a second `hashbrown` exist for
    `ratatui_core::layout::Layout`, which tuika replaced with its own flex
    solver on day one.
  - **Interop survived the removal**, behind an off-by-default `ratatui`
    feature, because `Surface::render_ratatui` was *already* a scratch-buffer
    round trip — cells were copied in and back out to enforce the clip. Only the
    conversion in the middle is new. The general escape hatch split off as
    `Surface::render_scratch`, which needs no feature.
  - **The instruction-count gate earned its keep.** The first working version
    regressed the render benchmarks by 72%, because `Cell` held a `String` and
    so heap-allocated per cell; ratatui used `compact_str` for exactly this
    reason. Storing short clusters inline fixed it and ended ~7% *faster* than
    the old baseline. A second ~10% came from not re-validating UTF-8 on every
    symbol read — the one place in this change where `unsafe` was worth it, with
    the invariant documented and a `debug_assert!` behind it.
  - The residual +2% on the markdown benchmarks is deliberate: `Span::width` now
    counts grapheme-aware display columns, so it agrees with what `Surface`
    actually paints. That is the same class of bug the `textwrap` removal fixed
    for `Paragraph`.
  - **The positioning claim changed and had to be rewritten, not quietly
    dropped.** `goal.md` said "additive, never a replacement… with ratatui still
    underneath". That is no longer true. The replacement wording is deliberately
    non-adversarial: tuika is an alternative in dependency terms, ratatui is why
    the ecosystem exists, and its widgets still compose. A maintainer changing
    this again should change it in `goal.md`, the README lede, and the
    Compatibility section together — they are one claim in three places.
- **A session is a test subject the component sweep cannot reach**
  - `tests/stress_ui.rs` drives whole sessions — every `ScreenMode`, both
    runners, shell chrome and overlays — over an in-memory screen that changes
    size *inside* a size query, the moment a real window drag lands. It is
    recorded as its own layer in [Testing](processes/testing.md).
  - It found two orderings in the split-footer loop that no fixed-buffer test
    could: the first pin and the scrollback flush both ran before the terminal
    had observed a resize, so rows were inserted, and blocks rendered, at a
    width that no longer existed. Publishing a line *about* a resize is the most
    ordinary case of the second. Both runners now learn the size first; see
    [Screen modes](specs/screen-modes.md).
  - The lesson worth keeping is about the harness rather than the bugs: a test
    backend that only resizes between runs cannot express the window a real
    resize opens. Making the resize land inside `Backend::size` is what turned
    an invisible ordering into a reproducible failure.

- **Fuzzing is where the streaming markdown cache's rules actually came from**
  - A wrap-solver panic at max-content width prompted a dedicated fuzz layer
    (`src/tests/fuzz.rs`) and a black-box sweep of every component against
    adversarial corpora at degenerate sizes (`tests/robustness.rs`). Both are
    recorded in [Testing](processes/testing.md).
  - The panic-hunting found no further panics. What it found instead were three
    correctness bugs no example-based test could have reached, because each
    depended on a *combination*: an OSC 8 link marker written outside the
    component's own rect (clipped to the buffer instead of the area), and two
    streaming markdown boundaries that diverged from a one-shot render depending
    on where the chunk boundaries fell — a fence line with an info string read as
    a closer, and a blank line between list items settling the prefix and
    restarting the numbering.
  - The general lesson worth keeping: a *differential* property (two paths that
    claim to agree) is worth more than any number of "does not panic" assertions
    on a component whose whole contract is that streaming looks like not
    streaming. The markdown spec had already written down the intended rule
    ("a list that may still gain items stays in the re-parsed tail"); only the
    differential proved the implementation did not follow it.

- **A dependency whose job tuika can do in a page of code belongs in tuika**
  - Auditing the dependency set for removals turned up three crates whose job
    was small *for tuika* even though the crates themselves are not: `textwrap`
    (two call sites), `ratatui-crossterm` (one `Backend` impl), and
    `tokio-stream` (three adapters). Removing all three took the default
    consumer graph from 66 crates to 55, and the `async` graph from 71 to 59,
    with no public API change.
  - The test that separates a removable dependency from a load-bearing one is
    not size. `unicode-width` and `unicode-segmentation` look like the obvious
    targets and are the worst possible ones: they are Unicode tables tracking a
    moving standard, and `ratatui-core` depends on both anyway, so dropping them
    from the manifest would remove nothing from any graph. `pulldown-cmark` is
    32k lines because CommonMark is 32k lines' worth of specification. What
    made the three above removable was that tuika already owned the surrounding
    layer: two in-house wrapping engines beside `textwrap`, a complete
    `Backend` impl (`HyperlinkBackend`) wrapping `ratatui-crossterm`, and a
    `Stream` trait already in the graph via `crossterm/event-stream`.
  - Two of the removals were also correctness work, which is the usual sign the
    boundary was in the wrong place. `Paragraph` wrapped with textwrap's
    per-`char` width model and then *measured* the result with tuika's
    grapheme-aware `str_cols`, so a ZWJ emoji wrapped early; routing it through
    the same solver as `Wrap` makes wrap and measurement agree by construction,
    and lets a link's source byte range be carried onto the wrapped row instead
    of recovered by searching the row's text back through the source. The
    visible cost is a deliberate behavior change: greedy first-fit instead of
    textwrap's optimal-fit, whitespace runs collapsed, and no break inside a
    URL.
  - Owning terminal-protocol code is only safe with a test that pins what was
    replaced. tuika's `Backend` is held byte-for-byte identical to
    `ratatui-crossterm`'s by a differential unit test that draws one corpus
    through both — `ratatui` is already a dev-dependency, so the crate being
    removed stays available to prove the removal. Generalized into
    [Dependency Discipline](processes/maintenance.md#dependency-discipline).
  - Consolidating two wrap implementations into one solver surfaced a panic
    neither had been audited for: `Availability::MaxContent` measures at
    `u16::MAX` columns, and prose long enough to fill a row at that width
    overflowed the column counter. Untrusted text must degrade, not panic
    (TM-PARSE) — the arithmetic is saturating now. The lesson is about method:
    merging two copies of a routine is when its edge cases finally get read.
  - Cargo's one-way feature unification survives the removal as the one residue:
    `scrolling-regions` still declares an *optional* `ratatui-crossterm` purely
    to forward the flag, because turning it on adds two required `Backend`
    methods and would otherwise break a host's own copy of that crate.

## 2026-08-19

- **A host pays for a tuika feature only if something references it**
  - Binary size for a library is not the crate's size; it is what a host binary
    links. Measured on real hosts, the linker already makes most of tuika
    pay-for-use: the markdown stack and `pulldown-cmark` cost a non-markdown
    host nothing, and `textwrap`'s `smawk` / `unicode-linebreak` tables never
    reach the binary at all. Two of the three most plausible size levers
    measured at exactly zero, so the measurement, not the intuition, decides.
  - What defeats dead-code elimination is a reference on the always-linked path.
    `ImageLayer::emit` runs every frame in every `Runner` host and matched on
    `ImageSupport`, which anchored the Kitty, iTerm2, and Sixel encoders plus
    the PNG writer into binaries that place no image. Resolving the encoder in
    `record` — reachable only from the `Image` view — and carrying it as a
    function pointer moved all four behind actual use.
  - The root crate turned out to be the *smallest* part of the question. Probing
    every published member showed tuika core costs a minimal host ~64 KiB while
    `tuika-codeformatters` cost 24 MiB — fourteen tree-sitter parse tables, all
    of them linked because grammars are chosen by a runtime language string, so
    `build_configuration` must name every one. That is the case with no use site
    to move the choice to, and therefore the case that justifies the last-resort
    lever: one cargo feature per grammar, all default-on, taking a
    Rust-and-Python host from 24.0 MiB to 4.8 MiB. A disabled grammar is
    indistinguishable from an unsupported one, so no new failure mode appears.
  - Generalized as [Binary Size Discipline](processes/maintenance.md#binary-size-discipline):
    prefer resolving a capability where it is *used* over matching on it in a
    per-frame function, and treat a cargo feature as the last resort. Build
    levers (`opt-level="z"`, `panic="abort"`, `lto`) belong to the host's
    profile, not to tuika.

- **Delivering an event is toolkit policy, not host glue**
  - The registry knowing who owns input, and the owner's state receiving the
    event, were separated by host code written per surface *and per event kind*.
    Two paths for two kinds is how a paste reached the composer behind an open
    prompt while the key path honored the overlay.
  - Routing therefore joins layout, focus, and painting: one registration per
    surface covers every `Event` variant, and reaching a surface that does not
    own input is a named exception rather than an omitted check.
  - The router reads the focus registry instead of holding it, so stage closures
    can still take `&mut` on the host. An API that forced `Rc<RefCell<_>>` on
    host state would not have been adopted, and an unadopted route is the same
    hole under a new name.

## 2026-08-16

- **A chart's geometry is resolved once, before either renderer runs**
  - Stacking, bar group slotting, percent scaling, and category placement all
    turn series into shapes. Deciding them inside the renderers would mean two
    implementations of every rule, and two chances for the cell and graphics
    paths to state different things about the same data.
  - Domains are sized from the resolved geometry rather than from raw points,
    which is why bars and areas reach the zero baseline without a separate rule:
    each carries its baseline as its own low edge. It is also why a bar position
    keeps the whole band it owns, so an edge bar keeps its gutter.

- **Chrome and annotations yield to data, and never sit on top of it**
  - An unlabelled plot states a shape without stating a scale, so both axes are
    labelled by default. When space runs short the labels go, not the plot: the
    y gutter is dropped whole rather than taking half the width, and colliding
    x labels are thinned left to right.
  - A value label annotates a reading and may never cover one. Each is tried in
    a few positions around its mark and dropped when none is clear; losing a
    label is a smaller loss than obscuring the value it describes.

- **What the adaptive contract excludes is as load-bearing as what it carries**
  - The donut is the only polar shape in the grammar, and only as a ring with
    centre text. Filled pie wedges and radar webs look right in graphics and
    wrong in cells, and a feature surviving only one renderer is exactly the
    divergence the contract exists to prevent.
  - Graphics images are transparent where nothing is drawn. The terminal
    composites them over the cell grid, so an opaque background would hide the
    cell-drawn text beneath — which is what lets value labels and a donut's
    centre text stay cells in graphics mode, as tick labels already do.

## 2026-08-15

- **Native terminal links own the default mouse path**
  - Both screen modes leave mouse reporting disabled by default, so emulators
    retain OSC 8 modifier-click activation, selection, and scrolling.
  - Application mouse capture is explicit because terminal reporting is global:
    opting in gives pointer and wheel events to the host and necessarily takes
    those native behaviors away. Runner selection and `ctrl_click_url` remain
    available as application-side fallbacks for captured sessions.
  - Streaming markdown retains hyperlink runs alongside cached lines; backend
    inference cannot recover a URL emitted across several incremental terminal
    diffs, so hosts apply `MarkdownState::links` after viewporting instead.

- **A stateless component still owes a choice of windowing policy**
  - `VirtualWindow::around` was the only policy a component could reach without
    host state, so the more common list behaviour — scroll only when the
    selection leaves the window — was available exclusively through
    `SelectViewportState`, i.e. by threading persistent state and a known pane
    height through a host's model. That is the custom-`View` cost the
    render-height windowing was added to remove.
  - The two policies were never different math, only different memory:
    `VirtualWindow::keeping` takes the caller's current start (`0` for a
    stateless caller) and `around` recenters unconditionally. `SelectViewportState`
    now uses `keeping`, so there is one implementation and `SelectionAnchor`
    exposes the choice on `Table` and `SelectList`.
  - Component chrome overridable "everywhere except one place" is a defect, not
    a gap: `ProgressBar` could recolor its fill and track but pinned the caption
    to the theme, which silently dropped a host's configured caption color. Each
    visual property a component paints needs its own override, and semantically
    distinct chrome (the caption vs the `NN%` suffix) keeps distinct knobs.

- **The generated website is not part of the published crate**
  - `site/` mirrors public documentation and bundles generated assets for the
    tuika.dev deployment; crates.io renders `README.md` directly and cannot use
    it. The first 0.9.0 release attempt included that tree and exceeded
    crates.io's 10 MiB archive limit, so the package boundary now excludes it
    and tests that boundary explicitly. The root copy of the companion chart
    screenshots follows the same GitHub-only rule. Root README images now use
    release-tag-pinned absolute URLs, allowing every image asset to stay out of
    the crate without making past crates.io pages drift. The public Markdown
    guides follow the same rule: the README pins them to the release tag and the
    incomplete image-less `docs/` copy no longer ships. Committed IAI
    baselines remain repository CI inputs but are excluded from the two crates
    that own them; a workspace-wide packaging test rejects benchmark results.

- **A run loop that cannot be driven without a terminal cannot be tested**
  - The synchronous loop had no end-to-end coverage for as long as every entry
    point reached crossterm; only its extracted pieces were testable. Giving it
    the same caller-owned-terminal boundary the async runner already had made the
    loop itself assertable, and the tests followed immediately.
  - Input is a trait (`EventSource`) rather than a stream on this side, because
    a blocking loop consumes a timeout instead of selecting. An implementation
    owes that timeout: returning "nothing" without waiting would spin.

## 2026-08-14

- **One boundary, named axes only for what the names must carry**
  - `FrameSource` makes the frame source an argument, and a message type
    parameter on `Signal` makes the message stream a type rather than a method
    name. The `run*` surface collapses to terminal ownership plus the presence
    of a stream, and the combinations that were missing cannot recur.
  - An uninhabited default message type is what keeps that unification cheap for
    callers: existing matches stay exhaustive, so the generalization is a
    compile-time no-op unless a host actually wants messages.

- **The application boundary is a runner axis, not a synchronous privilege**
  - `AsyncApplication` gives the async runner the borrowed-view boundary the sync
    runner already had, and carries its signal type as a parameter so a
    message-consuming application is the same boundary with a different signal
    rather than a third trait.
  - Both frame sources are kept deliberately: the application boundary is the more
    general in what a frame returns and states render purity in its receiver,
    while the closure boundary's `FnMut` view is the more permissive in what it
    captures. Neither is legacy.

- **A redraw request must reach a parked loop**
  - `RedrawHandle` registers the waiting task's waker, making it a runner-neutral
    wakeup rather than a flag only a polling loop can notice, and both runners
    expose one. It stays executor-agnostic: the wait is a plain `poll_fn`, not a
    Tokio primitive.

## 2026-08-11

- **Collection interaction state owns the window hosts need to preserve**
  - Selectable lists and tables can resolve an explicit persistent window and
    reuse it for rendering and mouse mapping instead of deriving a centered
    slice independently each frame.
  - Trees keep domain traversal in the host while Tuika owns stable-id
    selection, expansion, ancestry fallback, navigation, and viewport behavior.
  - Async hosts can deliver typed producer messages through the runner's event
    wait, so data arrival itself wakes the UI without shared mutation or polling.

- **Prose owns hyperlinks; literal text does not**
  - `Paragraph`, like `Markdown`, retains complete bare-URL targets before
    wrapping and emits them through the buffer-link path under a web-only
    default policy.
  - `Text`, `Wrap`, `CodeBlock`, and `Console` remain literal. Backend-wide URL
    inference remains an explicit host choice because it cannot distinguish
    prose from logs, source code, or diagnostics.

## 2026-08-10

- **Mouse capture does not remove basic text selection from runner apps**
  - Synchronous and asynchronous runners apply unclaimed plain left drags to
    the final rendered cell buffer, paint the theme selection style, and copy
    through OSC 52 on release while continuing to route wheel input normally.
  - `UpdateResult` now distinguishes unhandled clean input from handled input
    that needs no repaint, giving draggable controls explicit ownership without
    requiring every read-only view to rebuild terminal selection itself.
  - Custom-loop hosts retain the lower-level `SelectionState` path; selection
    remains runner policy rather than hidden component state.

- **A workaround is carried, then dropped; containment is kept**
  - mmdflux 2.6.1 fixes the multi-line decision-node defect
    ([mmdflux#387](https://github.com/kevinswiber/mmdflux/issues/387)), so
    `tuika-mermaid` requires it and renders those fences as diagrams instead of
    recognising the shape up front and degrading them to the code block.
  - The shape-recognition guard was scar tissue tied to one upstream release
    window and left with it. The `catch_unwind` around the layout engine did
    not: it is an unconditional property of the adapter boundary, owed to the frame
    whether or not a reachable panic is known.
  - The regression test inverts with the fix — the same inputs now assert every
    label line lands inside the diamond, so a re-broken upstream is caught by
    the test that used to pin the workaround.

## 2026-08-09

- **Paired adaptive chart gallery**
  - Replaced the single portable chart screenshot with matched cell and
    graphics captures for every supported series kind.
  - Documented the pinned Ghostty VHS path that makes adaptive rendering
    visible and reproducible rather than terminal-dependent prose.

- **Runners own adaptive graphics and resize scheduling**
  - Synchronous and asynchronous real-terminal runners detect graphics support,
    inject the per-frame image layer through `RenderCtx`, and emit and clear it
    after Ratatui flushes the cell frame.
  - Images and charts inherit that context automatically; explicit support and
    layers remain available for custom hosts and deterministic tests.
  - Resize bursts update application state immediately but share a 16 ms frame
    deadline, preventing one full image upload per queued resize event.
  - The image and chart examples now describe application content through
    `Runner` instead of reimplementing terminal and graphics lifecycles; the
    chart gallery uses a declarative `view!` flex tree instead of manual `Rect`
    partitioning.

- **Automatic bar domains preserve full edge bars**
  - Automatic x bounds reserve half a bar interval beyond the outermost values;
    explicit domains remain exact clipping bounds.

## 2026-08-08

- **Kitty images remain viewport-neutral**
  - Kitty placements explicitly disable post-display cursor movement. Saving
    and restoring the cursor alone cannot reverse a scroll when a bottom-edge
    image advances past the viewport.

- **Expanded adaptive chart grammar**
  - Added filled-area, scatter, and stepped-line series to both renderers.
  - Expanded the real adaptive example and committed screenshot into a four-chart
    gallery covering every supported series kind.
  - Raised portable geometry above one mark per cell: connected line, step, and
    area edges use dense quadrant subcells, scatter uses Braille point placement,
    and bars and fills remain cell-shaped.
  - Composed portable area fill and edge into one quadrant mask, avoiding both
    whole-cell fill above diagonal edges and gaps immediately below them.

- **tuika.dev uses the public guides as its only documentation source**

- Added a minimal Nimbus website deployed as Cloudflare Worker static assets.
- Site guide routes are generated from public Markdown below `docs/`; generated Markdown is
  ignored so edits cannot fork into a second source of truth.
- Split the component gallery into a complete index and family subpages so a
  reader does not have to load or navigate one thousand-line page.
- Published HTML and Markdown representations, sitemap and structured metadata,
  plus `llms.txt` discovery surfaces for search engines and coding agents.

- **Adaptive charts companion**

- Added `tuika-charts` as a separately published companion so raster charting
  stays out of core.
- Defined one portable numeric grammar (line/bar series, domains, title, legend,
  colors) shared by the graphics and Unicode-cell renderers.
- Reused core `ImageSupport`/`ImageLayer` for capability selection and protocol
  lifecycle; incomplete graphics configuration deliberately falls back to cells.
- Added a generated portable-renderer screenshot beside the runnable example and
  embedded it in the crate README, public chart guide, and `Chart` rustdoc.

## 2026-08-07

- **A block renderer owes the frame totality and a width budget**

- An unrenderable fence is a `None` and the code-block fallback, never an
  unwind: `tuika-mermaid` contains mmdflux's panics rather than assuming a
  third-party layout engine is total. Containment stops at the panic hook,
  which a per-frame renderer must not swap.
- `catch_unwind` is not by itself a workaround for an upstream defect. The
  multi-line decision-node bug ([mmdflux#387](https://github.com/kevinswiber/mmdflux/issues/387))
  also fails silently — a dropped label, a label painted over its own borders —
  so the adapter recognises the shape up front rather than only containing the
  loud case.
- `MarkdownBlockContext::width` is a budget to spend, not decoration. A diagram
  engine sized for vector output overflows a pane, and `Markdown` clips rather
  than scrolls, so the adapter re-lays out at tighter separations until it fits
  — best-effort, since a graph can be irreducibly wider than the terminal.

- **Inline custom regions remain ordinary borrowed views**

- Separate `Fn` measurement and rendering closures adapt into the existing
  `View` contract without a region-specific API or secondary layout language.
- Closures may borrow frame state, but the resulting lifetime still flows
  through `ScopedElement`; owned `Element` cannot hide or extend that borrow.
- The adapter allocates nothing and retains no identity. Heterogeneous
  containers box it exactly as they box named views.

- **Repeated selection pages share one responsive composition**

- Action, agent, permission, and resume pages can reuse one shell preset while
  keeping `SelectState` and input policy in the host.
- Borrowed rows and allocation-derived windowing avoid per-frame collection
  clones and keep the selected row visible after short-height chrome collapse.

## 2026-08-06

- **Application frames may borrow application state**

- The synchronous runner accepts an `Application` whose pure frame builder
  returns `ScopedElement<'_>` from `&self`; persistent mutations remain confined
  to signal updates through `&mut self`.
- Resize signals always invalidate the frame because terminal geometry changes
  layout even when application data does not change. The owned-element closure
  runner remains compatible.

- **Virtual collections keep domain identity in host-owned keys**

- Borrowed keyed tables adapt application rows directly and render only the
  resolved viewport, avoiding a cloned cell model for large tool collections.
- Single and multi-selection store stable row keys rather than indexes. A key
  remains selected while filtered out; hosts explicitly reconcile against an
  authoritative collection when deletion should remove it.
- These keys are domain identity only. Views remain ephemeral and Tuika gains
  no virtual DOM, keyed lifecycle, or retained row components.
- Indirect keyed row sources project visible indices into authoritative storage,
  compare computed composite identity without allocation, and join parallel
  metadata through indexed cells. Owned keys are created only on selection
  changes, not during frame rendering.

- **Composable application chrome remains frame-scoped**

- `AppShell` records one growing main view plus optional ordinary view regions;
  its short-height behavior reuses flex allocation and adds no retained screen,
  navigation, input, or host policy.

## 2026-08-05

- **Agent interaction primitives remain host-owned compositions**

- Filter-ranked completions retain only query and selection state; candidate
  sources, trigger meaning, and accepted replacement behavior remain in the
  host.
- Confirm, choice, multi-choice, and input dialogs assemble existing selection,
  text-input, overlay, and focus primitives instead of adding a modal manager.
- Activity lists describe lifecycle across steps and optionally compose the
  existing progress bar for a measurable running step. They own no scheduler.

## 2026-08-01

- **Markdown block parsing has one open contract**

- Fenced diagrams and raw HTML now arrive as `MarkdownBlock` variants through
  one `MarkdownBlockRenderer` trait and one width/theme/stylesheet context.
- Renderer registration is an ordered chain in one-shot and streaming paths;
  adding another parser-backed block no longer grows parallel component fields
  and methods. HTML fences now inherit the active host stylesheet.

- **Application and layout foundations remain integer-native and runtime-neutral**

- Flex now owns wrapped lines, grow and shrink distribution, cross-line
  alignment, per-child styles, and exact boundary rounding. Intrinsic `Flow`
  and an intentionally small equal-column `Grid` cover common terminal layouts
  without adopting Taffy or CSS Grid.
- Measurement accepts non-exhaustive known-axis and intrinsic-sizing requests;
  existing views adapt through the original method.
- One pure runner state machine drives sync and async shells. Terminal lifecycle
  policies are independently configurable, and a headless application harness
  drives the same signal/update contract without a runtime or terminal.
- Static views can be emitted once as ANSI-styled ordinary output; the DSL now
  composes conditional and repeated children.

- **Character key bindings use logical text**

- Keymap character specs now name the exact Unicode result after keyboard
  layout (`A`, `?`, `ctrl+R`) and reject layout-dependent
  `shift+character` spellings; non-character Shift chords remain explicit.

- **Monotonic time is injectable**

- `Clock` gives gesture recognition and synchronous runner scheduling one
  replaceable monotonic source while preserving system-clock conveniences.
- Animation, toast expiry, and keymap timeout policy remain host-driven; the
  async runner retains Tokio's independently controllable time source.

- **Virtualized collections share one range and scrollbar model**

- `VirtualWindow` now supplies clamped, selection-centered absolute ranges,
  and one `Scrollbar` view draws either axis with overflow-safe geometry.
- Line scroll, item scroll, arbitrary viewports, lists, and tables use those
  primitives. Lists and tables can receive only their visible records while
  retaining absolute selection and full-collection bar position.

- **Interactive components share one state contract**

- Selection, multi-selection, tabs, segmented selection, sliders, scrolling,
  forms, and text input now report one `InputOutcome` vocabulary. Hosts can
  route every component consistently while reading values from the state they
  already own.
- `Default` and zero-argument `new()` no longer disagree about initial
  selection or bottom-follow behavior. Alternate starts are named explicitly,
  and handled boundary keys are distinguishable from events a host may reuse.

## 2026-07-31

- **Async runner uses explicit invalidation**
  - Awaited updates return the same clean/dirty/exit result as synchronous
    updates, so idle ticks and handled-but-invisible events do not rebuild or
    repaint the view.
  - State/view/update semantics are now symmetric across both runner variants.

- **Responsive auxiliary panels stay host-owned**

- A small dock state now resolves one panel to wide dock, narrow focused
  drawer, or hidden passive geometry. It owns no view tree or application data,
  so hosts can reuse the lifecycle without adopting a retained window manager.
- Focused panels are always assigned a visible rectangle; passive panels may
  remain logically open through narrow resizes and reappear when space returns.

- **Overlay placement can follow laid-out targets**

- Popovers, menus, and tooltips can resolve on any side of a probed root view,
  align on the cross axis, keep a gap, and flip when the terminal edge leaves
  more room on the opposite side. Placement remains a scene concern; the
  trigger and overlay do not depend on each other's component types.
- The root paints before scene overlays, so a target uses current-frame layout
  rather than a retained geometry cache. Every result is finally clamped to the
  screen, including tiny and degenerate sizes.

- **A composable visual identity**

- Added tuika's first logo: two offset interface panels meet at a gold anchor,
  pairing the toolkit's base-view/overlay model with Everruns' navy-and-gold
  visual language. The authored SVG is the canonical source and ships with the
  crate because the crates.io README embeds it by relative path.
- Added exact-geometry dark-surface and monochrome SVG variants plus generated
  1024 px PNG exports. Only the README's primary SVG ships in the crate; the
  alternate brand assets remain repository-only.

- **Semantic styling is open and complete**

- Toasts, diffs, and keymap hints now join markdown and panels under one
  stylesheet policy; their palette defaults come from the active theme, while
  existing purpose-built instance overrides remain the final local layer.
- `StyleRole` and `StyleResolver` let hosts and companion crates add namespaced
  semantics without adding fields to tuika. Resolver bundles overlay built-in
  data, and an explicit revision keeps measurement caches correct when a live
  policy changes.

- **Measurement and rendering share one frame context**

- `View::measure` now receives the active `RenderCtx`, and composition helpers
  forward it through the whole tree. Layout can no longer use the default theme
  or stylesheet while the same view renders with host policy.
- Markdown and the companion HTML view resolve one theme/stylesheet pair for
  both halves. `Boxed` now treats stylesheet panel padding as real geometry,
  with an explicit instance padding as the local override.
- Consumer tests can use `testing::render_with_sheet`, so a custom stylesheet is
  asserted through the same in-memory buffer path as production rendering.

- **Borrowed views compose inside ordinary component trees**

- `Element` remains the owned default, while `ScopedElement` carries a frame
  borrow through the same `element`, `view!`, Flex, Boxed, form, viewport, and
  collection composition paths. Hosts no longer need a custom root `View` just
  to nest a borrowed renderer or large model reference.

- **Component geometry uses the grid's real constraints**

- Padded flex containers now measure children against the same inner box they
  later assign, and a flex container's own intrinsic measurement respects its
  declared fixed and percent dimensions. This restores one measure/solve
  contract instead of letting padding and nesting create a second geometry.
- Text input now shares the crate's grapheme-aware terminal-width model for
  wrapping, painting, and cursor placement. Its public coordinates stay as char
  indices, while cursor motion and deletion snap to grapheme boundaries so an
  editing operation cannot split a visible cell.
- Per-frame focus rings discard ids that disappeared and commit the fallback at
  the following frame boundary. Dynamic component trees therefore cannot keep
  routing input to a stale target or resurrect it when it later returns.
- **Single-line input and custom-view vocabulary**
  - Search/command state normalizes newline-bearing setters, paste, and key input
    and exposes borrowed text, keeping render paths allocation-free and pure.
  - `tuika::ui` provides the backend value types required to implement `View`,
    avoiding an otherwise redundant direct host dependency.

- **Keymap-derived responsive help**
  - Active labeled bindings drive whole-item, priority-aware footer fitting and
    a complete scrollable help view.
  - Layer priority is display priority, keeping contextual/modal actions visible
    before global actions when width is constrained.

- **Configurable selection behavior**
  - Selection state now supports opt-in terminal-picker aliases, explicit mouse
    hit-testing, and a separate multiple-selection state.
  - Policies and bounds remain host inputs so reusable state does not assume a
    particular keymap or layout.

- **Synchronous runner state and invalidation model**
  - `Runner` now mirrors the asynchronous runner's owned-state split: immutable
    view construction and mutable signal updates.
  - Repainting is explicit (`UpdateResult::Dirty`) or externally requested;
    periodic ticks alone no longer repaint. This keeps rendering pure and makes
    idle CPU/terminal work proportional to actual changes.

- **Internal follow-ups stay out of GitHub issues**

- Work discovered during maintainer or agent tasks stays in the current PR,
  durable knowledge, or local planning. A new GitHub issue requires an explicit
  maintainer request; existing externally reported issues may still be updated.
  This keeps the public tracker for intentional external coordination rather
  than exposing internal scratch queues.

- **The split-footer demo is a VHS recording in the default palette**

- The asset was drawn on a cold gray of its own — terminal background, window
  chrome, and shell prompt all hand-picked — while every other asset in `docs/`
  is captured against `Theme::default()`. Beside them it read as a screenshot of
  a different program. Every generator now takes its palette from the theme,
  recorded in [Documentation](specs/documentation.md#capture-palette).
- It was a hand-rolled SVG because VHS was assumed to be unable to record
  the mode. It can: ttyd runs the session in a real terminal, and the scrollback
  above the footer — and what is left after `q` — comes through intact. Only the
  image demo genuinely defeats a recorder, because `xterm.js` implements no
  graphics protocol.
- `docs/split-footer.gif` is now captured by
  `scripts/gen-split-footer-demo.sh` at the component gallery's density, so it
  sits beside the demos instead of at its own scale. The PTY/SVG generator stays
  as the recorder-free path and its output is no longer committed.
- It lives at `docs/split-footer.gif`, beside the hero rather than in
  `docs/demos/`: that directory belongs to the `DEMOS` registry — `demo -- check`
  rejects an asset there with no scene behind it — and is excluded from the
  `.crate`, which this recording must be in for the crates.io README to render.

## 2026-07-30

- **Render-time facts stay in render-time components**

- Tables now derive their default row window from the assigned rectangle, and
  wrapped scrolling reflows owned lines at render width. Requiring either
  height or width at construction forced hosts to create wrapper `View`s whose
  only purpose was to pass geometry back into a component.
- Selection state is optional, matching ratatui's model, and per-instance
  selection styles represent local focus/hover/inactive state without turning
  those stateful distinctions into global theme policy.
- ratatui `Line` style remains the base layer under each `Span` style throughout
  these render paths, and boxed titles follow ratatui's inset and truncation.
  These details are part of the interoperability promise, not cosmetic
  preferences.

- **Inline HTML renders; HTML documents remain a non-goal**

- Raw HTML in markdown was dropped whole, so `<b>bold</b>` rendered flat and
  `a<br>b` silently joined two lines — the markup *and* its meaning were lost.
- A fixed whitelist of presentational inline tags now resolves the same
  `StyleSheet` roles as the markdown constructs it mirrors. This adds no
  dependency and no DOM: it is tag-name matching over the string pulldown-cmark
  already isolated, so the crate stays a markdown renderer.
- The markdown non-goal was narrowed rather than deleted. Block-level HTML and
  document layout (DOM, CSS) stay out of core; a host that wants them supplies
  the parser behind a boundary, as `FencedBlockRenderer` already allows for a
  fenced `html` block.
- Inline-HTML scopes close at every block end. That is both the sane reading of
  an unclosed tag and what keeps the settled-prefix cache honest — a scope
  outliving a block boundary broke the streamed-equals-one-shot invariant in
  *styles* while the text still matched, which the streaming test now covers.

- **Block HTML renders through a boundary, with tuika-html behind it**

- The inline whitelist left `<details>`, `<table>`, and `<div>` blocks dropped,
  which is the majority of the HTML that actually appears in READMEs.
- `HtmlBlockRenderer` follows `FencedBlockRenderer`'s shape but also carries the
  `StyleSheet`, so an implementation resolves the same roles the surrounding
  markdown does rather than inventing colors. `Renderers` bundles both block
  boundaries so the free functions did not grow a second renderer argument each.
- `tuika-html` is the implementation: html5ever for the tree, tuika's own
  wrapping and stylesheet for the presentation, plus a standalone `Html` view.
  It is a fourth published crate rather than an optional feature, for the same
  reason the other two are.
- Its example runs as a real app rather than printing a rendered grid: styling
  is half of what the crate does, and a plain-text dump discards all of it. The
  recording is a screenshot, since the scene is settled.
- **Documentation placement is a rule, not a habit.** HTML landed correctly and
  was documented by accretion: the block-boundary recording sat as an unlabeled hero
  above the crate README's first section, the `Html` component was missing from
  the gallery entirely, and the root README grew code samples and screenshots
  that belong in a guide. Every individual edit looked reasonable; the shape was
  wrong. [Documentation](specs/documentation.md) now states the four rules that
  were only ever implicit — every component appears in the gallery including
  companion-crate ones, the README indexes while guides explain, a demo sits with
  what it demonstrates, and rustdoc carries both a compiling example and the
  demo. Written down because the gallery's own integrity check enforces asset
  *existence*, never placement, so nothing failed while the docs drifted.
- Two renderers for one vocabulary need one *observable* result: the crate's
  own `<sub>`/`<sup>` were left untransliterated, so the same document rendered
  `H₂O` through markdown and `H2O` through tuika-html. Separate implementations
  are fine; a visible divergence is not, and only an example exercising the
  component surfaced it.
- Bounding a *parser* means bounding its input, not its traversal. html5ever
  builds and drops its tree recursively, so deeply nested markup overflows the
  stack before any traversal begins — a capped walk is no defense. Nesting is
  therefore measured on the source bytes and over-nested fragments are refused.
  Found by the shipping security review, not by the test suite, which had only
  probed nesting the input-size bound already rejected.

## 2026-07-25

- **OKF v0.2 compliance**: Declared the bundle version, normalized this log
  into date groups, and extended the validator to enforce reserved-file
  structure.

- **Demo format follows whether motion carries information**

- Component recordings treated GIF as a universal container even when a scene
  never moved. That needlessly quantized font antialiasing and themed colors to
  a 256-color palette. Settled scenes now use full-color PNG screenshots; motion
  scenes remain GIFs because their transitions demonstrate behavior.
- The scene registry declares the format through its existing `animated`
  property, and the integrity check rejects both stale formats and references
  that disagree with the registry. Capture geometry uses VHS's own default
  monospace rather than a locally installed font, and every generator clears
  `NO_COLOR`; neither choice changes tuika's palette or host-agnostic boundary.
- Added one repository-wide regeneration entry point so “all demos” includes
  generated SVGs, companion crates, the Codex example, and external showcases,
  rather than meaning only the component registry by accident.

- **Borrowing stops at the scene root**

- `Element = Box<dyn View>` deliberately remains owned and `'static`, but that
  forced a live application root either to clone large host models each frame or
  to retain its own compositor beside Tuika's owned `Scene`.
- Added `ScopedScene<'_, V>` as the narrow borrowing boundary: one concrete root
  is borrowed for the frame, while overlays remain owned `SceneOverlay`s. Owned
  and scoped scenes share rendering and focus-owner resolution so backdrop,
  clipping, placement, ordering, and focus behavior cannot drift.
- Recorded the choice in [Rendering architecture](specs/architecture.md).
  Lifetime-generic elements would make every container and component carry the
  borrowing policy even though the motivating state naturally belongs at the
  frame root.
- Superseded on 2026-07-31 by `ScopedElement`: containers now stay generic over
  their child type, so borrowed subtrees compose without forcing lifetime
  parameters onto the ordinary owned `Element` path.

- **Positioned as the default Rust TUI application framework**

- The project's goal is to become the default framework Rust developers build
  terminal *applications* on, but public material described a "small composable
  toolkit" — accurate about the code, silent about the ambition, and easy to
  read as one more widget crate.
- Recorded the positioning in [Product goal](specs/goal.md) and led with it in
  the README and the crates.io description/keywords, with the guard rails that
  keep the claim honest: additive to ratatui rather than competing with it, and
  backed by runnable examples and the showcases rather than asserted popularity.

- **Screen modes: a split footer over live scrollback**

- tuika could only own the whole terminal. That rules out the shape a
  long-running CLI wants: a live footer over output the user keeps — scrollable,
  selectable, still there after the tool exits.
- Added `ScreenMode` (`Alternate` | `SplitFooter`) as the host's first decision,
  and two publishing paths above a footer, since the footer owns the cursor and
  `println!` would land anywhere: `Scrollback` for producers on another thread,
  `publish_block` for the render loop itself, whose blocks may hold caches that
  are not `Send`. Blocks are committed once and never repainted, which is what
  makes them the terminal's content rather than tuika's.
- Judgement calls recorded in [Screen modes](specs/screen-modes.md): a split
  footer does not capture the mouse by default, the footer is pinned to the
  bottom rather than left where ratatui anchors an inline viewport, and its
  height is fixed for the terminal's life.
- Driving the mode through a real pty overturned an assumption worth recording:
  ratatui's `scrolling-regions` looked like the obvious optimization (no
  viewport repaint per published block) and is the wrong trade — a terminal
  discards rows scrolled out of a DECSTBM region instead of adding them to its
  scrollback. `TestBackend` models it the other way, so only the PTY layer could
  have caught it. The feature stays declared as a compatibility mirror, and CI
  now runs the suite on the default feature set too, which it previously only
  compiled.

- **docs.rs is a build CI has to rehearse, not assume**

- 0.4.0 shipped with no documentation on docs.rs: `src/lib.rs` gated on
  `feature(doc_auto_cfg)`, removed in Rust 1.92, behind `cfg_attr(docsrs, …)`.
  That attribute exists only under `--cfg docsrs`, which nothing outside docs.rs
  sets — so `cargo doc` was green everywhere while the one build that matters
  failed in twelve seconds.
- [Documentation](specs/documentation.md) now records docs.rs as a *different*
  build rather than a stricter one, and CI builds the docs twice: once the way a
  consumer does, once the way docs.rs does. Recorded because the failure mode is
  silence — a library's documentation surface can be entirely absent while every
  gate reports success.

- **The tag history starts after the extraction**

- tuika 0.1.0–0.4.0 and `tuika-codeformatters` 0.1.0–0.2.0 were all published
  from the yolop workspace: every publish timestamp on crates.io precedes this
  repository's first content commit, and the published 0.4.0 tarball still
  carries `AGENTS.md` and `scripts/` because it predates the `exclude` list. The
  extraction also reworded documentation as it moved the sources, so no tree in
  this history matches a published one.
- [Release](processes/release.md) now states that those versions intentionally
  have no tag and no GitHub Release here, and that "no previous tag" is a
  legitimate state for release tooling rather than a shallow clone. Recorded
  because the temptation to backfill tags will recur, and the reason not to —
  a tag is a provenance claim that `git describe`, compare links, and tag-pinned
  demo URLs all trust — is not recoverable from the tag list itself.
- [Documentation](specs/documentation.md): the crate/GitHub asset split is a rule
  per *published crate*, not per repository, and what decides it is how that
  crate's own README reaches the asset — relative path means crates.io renders
  from the tarball and it must ship, an absolute `raw.githubusercontent.com` URL
  means the packaged copy is never read and must not. `tuika-codeformatters` was
  shipping 428 KiB the second way, 94% of its download, while `tuika-mermaid`'s
  small recording is correctly kept. Stated as the criterion rather than as
  "every member excludes its GIFs", which would have been wrong for the very next
  member added.

- **Non-Unix CI covered the workspace, not just the root package**

- CI's macOS and Windows legs ran Cargo's default package scope, which quietly
  exempted `tuika-codeformatters` — the only member that compiles C — from every
  non-Unix platform it is published for. Scoped both legs to `--workspace`.
- [Testing](processes/testing.md) gained a *Platform coverage* section recording
  why: this is the same blind spot as the MSRV, where local development cannot
  reveal the break and the CI invocation is the entire guarantee. Worth stating
  because the failure mode is silence — a too-narrow scope reports green.

- **TerminalSession makes modified keys real**

- `TextInputMode` already assigned different behavior to `Enter` and
  `Shift+Enter`, but the full terminal session never requested a protocol that
  could distinguish them. The advertised composer behavior therefore did not
  work end to end.
- `TerminalSession` now owns enhanced keyboard reporting as part of the same
  lifecycle as raw mode, mouse capture, and the alternate screen. The transport
  policy follows the compatibility constraints proven by Codex: suppress event
  types for iTerm2 and tmux's xterm format, and enable `modifyOtherKeys` for
  tmux CSI-u.
- Teardown pops exactly the level tuika pushed instead of globally resetting
  keyboard reporting, preserving a mode installed by an embedding host.

- **Markdown fences can replace source with rich blocks**

- Split fenced-block extension into two contracts: `Highlighter` remains
  line-preserving token styling, while `FencedBlockRenderer` may replace a
  fence with width-aware styled lines. Conflating them would either break the
  highlighter invariant or make every syntax highlighter implement diagram
  layout concerns.
- Kept parsed fences width-independent by retaining source plus the normal code
  fallback and invoking rich rendering during flattening. This preserves
  `MarkdownState`'s settled-prefix cache: a settled diagram renders once per
  width, while resize correctly relays it out.
- Added `tuika-mermaid` as a separate mmdflux-backed crate. Mermaid parsing and
  layout are useful but heavyweight and independently versioned, so they follow
  the same companion-crate boundary as tree-sitter highlighting.

- **A theme can be inherited from the terminal**

- Added a third source for a `Theme`, beside the bundled presets and a host's own
  literal: the terminal the application was launched in. [Styling](specs/styling.md)
  now states where the line falls between what an inherited theme *reports* and
  what it *derives* — reported colors verbatim, derived tones blended and
  contrast-guarded, invented hues by convention — because that boundary is the
  whole design and is not recoverable from the code.
- Recorded the constraint that reading a terminal's configuration file is out of
  scope. The escape query is the supported interface; parsing Ghostty's or
  kitty's config would couple tuika to another project's format and its
  theme-resolution rules.
- [Out-of-band escapes](specs/out-of-band.md) gained a third family, and
  `term::palette` alongside `term::capabilities` to hold it. The other five
  capabilities *tell* the terminal something; a query is *asked*, and its answer
  arrives on stdin among the user's keystrokes. That difference carries two rules
  worth keeping: a probe is fenced by the Device Attributes request so an
  unsupported query costs a round-trip rather than a timeout, and it must run
  once at startup and stop reading at the fence so it cannot eat input.
- Restated a term that now means two things in this repository. The styling
  non-goal "no cascade, inheritance, or selectors" was about the *rule* layer;
  terminal inheritance produces a plain `Theme` and involves no cascade.

- **Markdown's two passes become its file layout**

- Splitting the 2293-line markdown module surfaced the invariant that made the
  split obvious: rendering is parse-then-flatten, separated by *what they know
  about width*. Parsing is width-independent; flattening fits lines to a width.
- Recorded that in [Markdown](specs/markdown.md), because it is the reason both
  caches work: the settled-prefix cache can hold parsed blocks across frames
  only because they carry no width, and a resize re-flattens without
  re-tokenizing. A parser that wrapped as it went would make every resize a full
  re-parse.
- The files now follow the passes rather than the vocabulary. Submodules stay
  private per [Public API surface](specs/api-surface.md) — the split is an
  implementation detail, and `components::markdown` remains the one path in.
- **Markdown gets a guide of its own**

- The component gallery is one entry per component, but markdown's user-facing
  surface is much larger than one entry: streaming, GFM table fitting, the
  highlighter boundary, link policy, and images. The table renderer in particular
  had no recording at all, so the feature was documented in prose and ASCII art
  while every other component had a demo.
- Added `docs/markdown.md` and recorded a `markdown_table` scene. Recorded the
  precedent in [Documentation](specs/documentation.md): a component earns a
  guide when its surface outgrows a gallery entry, the gallery keeps the entry
  and links out, and such a guide reuses `DEMOS` scenes rather than owning
  parallel assets — which puts it inside the `demo -- check` reference gate.

- **The crate root becomes a decision, not an accumulation**

- The public tree had grown by accretion: 30 flat public modules plus 167 names
  re-exported to the crate root, so nearly every type had two equally valid
  paths and neither was canonical. Symptoms were hand-prefixed names
  (`ASCII_FONT_HEIGHT`, `qr_encode`), a `highlight` module and a `highlight`
  function colliding at the root, and `Overlay`/`OverlaySpec` living in
  different modules.
- Wrote [Public API surface](specs/api-surface.md) to state what each level
  owns — root = framework spine, `components` = widgets, `term` = escapes
  outside the cell grid, `prelude` = the one-line import — and the rules that
  place a new item: one canonical path per item, a module goes public only when
  the flat namespace fails a name it owns, and a `cfg` is never a reason to
  split a module.
- Consequences recorded in the affected concepts: the out-of-band escapes are
  now one family under `term` ([Out-of-band](specs/out-of-band.md)), images
  split protocol from view along that same line ([Images](specs/images.md)), and
  test scaffolding moved out of the crate root into `src/tests/`
  ([Testing](processes/testing.md)).

- **The bundle now states and enforces its own upkeep**

- The rule that concepts are updated by the change that invalidates them lived in
  `AGENTS.md`, three skills, and the pull-request template — everywhere except
  the bundle it governs. `index.md` read as consumption-only, so an agent that
  arrived by a grep hit or a link, rather than through `AGENTS.md`, got the read
  contract and no write contract. The index now carries the maintenance rule
  itself, which also gives the concepts a single stated update trigger instead of
  twelve unstated ones.
- `scripts/validate_okf.py` fails on a concept the index does not list. This
  enforces only the mechanical half — a moved or added file cannot become
  unreachable — deliberately leaving "did this change need a concept update?" to
  review, because a diff-shaped check for it would fire on the majority of
  changes that legitimately need nothing and train people to ignore it.
- `CONTRIBUTING.md` explains the template's Knowledge section; before, an
  external contributor met that checkbox with no explanation anywhere in their
  path. [Documentation](specs/documentation.md) now classifies `CONTRIBUTING.md`
  as contributor material and states that the no-internal-links rule covers
  `README.md` and `docs/` and nothing else — previously that scope was only
  discoverable by reading the CI grep.

- **Process concepts split out of `specs/`**

- The bundle mixed two kinds of knowledge under one directory: what tuika *is*
  (goal, architecture, and the capability concepts) and how maintainers *work on
  it*. The frontmatter already said so — four concepts carried
  `type: Process Specification` — but the directory did not, so an agent reading
  `knowledge/specs/` had no way to tell a product invariant from a workflow
  requirement without opening each file.
- [Testing](processes/testing.md), [Shipping](processes/shipping.md),
  [Maintenance](processes/maintenance.md), and [Release](processes/release.md)
  now live in `knowledge/processes/`. `specs/` holds product and architecture
  concepts only, plus the [Documentation](specs/documentation.md) policy, which
  governs the published surface rather than a maintainer workflow.
- Content is unchanged; this is a reclassification. The OKF validator walks the
  bundle recursively and does not care about directory names, so the split is a
  readability contract rather than a tooling one.

- **Codegen shifts the instruction-count gate**

- Landing `ItemScroll` and the composer token boundaries turned the `iai` gate red on
  `main`: seven of nine benchmarks up 3.7–5.5%, including the markdown ones,
  whose measured path (`markdown.rs`, `text.rs`, `style.rs`, `surface.rs`) was
  byte-identical to the parent commit.
- Isolating it showed why: the parent reproduced the committed baseline
  *exactly*, `textinput.rs` alone accounted for ~2.8%, and adding `ItemScroll`
  took it to ~4.5%. Growing the crate re-partitions its codegen units, so
  unrelated modules change what gets inlined on a hot path. The `scroll.rs`
  refactor in the same change cost one instruction.
- Recorded the isolation procedure in [Testing](processes/testing.md) so the
  next red gate is diagnosed rather than blessed on a hunch — a shift that
  survives the isolation is a real regression.

## 2026-07-24

- **Element viewports and composer token boundaries**

- Building a coding-agent TUI as an example (`examples/codex/`) surfaced two
  places where the toolkit forced a host to hand-draw: a transcript could only
  hold pre-wrapped lines, and a composer could only paint one uniform style with
  no notion of the `@`/`/` tokens every such app needs.
- Closed both as *boundaries*, not features: `ItemScroll` (a viewport over
  `Element`s, scrolled by row) and `Trigger`/`Token`/`TextSpan` (tuika delimits
  tokens and paints host-computed ranges; the meaning of a trigger character
  stays with the application). See [architecture.md](specs/architecture.md).
- Recorded the constraint that made `ItemScroll`'s API shape non-obvious: item
  heights depend on the render width, so the scrollbar column is reserved
  whenever the bar is enabled, and `measure_height` takes the same `scrollbar`
  flag — otherwise a host's clamp and the paint would disagree about content
  height.

- **Owned composition primitives**

- Added owned scenes and dialogs, arbitrary-child two-axis viewports,
  responsive forms, and a closure-backed drawing view. Persistent input and
  control state remains host-owned; the additions are frame descriptions over
  the existing `View`, `Surface`, `OverlaySpec`, `FocusRegistry`, and
  `ScrollState` boundaries.
- Added semantic success/warning/danger/info styles without expanding the
  public `Theme` struct. The roles derive from each theme's existing syntax
  colors, preserving source compatibility for downstream struct literals.

- **Demo recordings can no longer be silently clipped**

- Six gallery GIFs (`qr`, `ascii_font`, `diff`, `slider`, `timeline`,
  `hyperlink`) shipped with content cut off: each scene's recorded height is a
  hand-picked number in the `DEMOS` registry, and outgrowing it clips the
  recording without failing anything.
- Root cause: the tape heights were computed from a cell size the recorder did
  not actually use, so a scene's `rows` was never the number of rows it got. The
  harness now pins each scene to a fixed frame and the tapes ask for slightly
  more room than that, making font metrics irrelevant to what a demo shows.
- `demo -- check` now asserts a scene fits the frame it records into, and scenes
  that overflow by design declare it in the registry. `--dump` renders at the
  scene's recorded geometry, so the pre-record preview shows the real framing
  instead of a roomier one. See [Documentation](specs/documentation.md).

- **Showcases**

- Added `docs/showcases.md`: applications built on tuika (yolop, LLMSim), each
  with a recording of its real UI. It answers a question the component gallery
  cannot — what the toolkit looks like carrying a product — and gives the
  README's *Used in* list somewhere to point.
- Recorded it as an explicit exception to the "every visual is generated from
  checked-in code" rule, with two constraints written into
  [Documentation](specs/documentation.md): a showcase must record
  deterministically and offline, and it must not misrepresent the host. Both
  scenes are driven by a local LLMSim, so no provider key or live model is
  involved.

- **Changelog format: demos in, commit links out**

- Release notes now **show** the release: `### Highlights` embeds a VHS
  recording of the one or two most TUI-centric features. The recordings are
  ordinary `DEMOS` gallery scenes — a release improves the permanent gallery
  rather than leaving one-off assets behind — and they are the single place that
  pins a `raw.githubusercontent.com` URL to the release tag instead of `main`,
  so re-recording a scene cannot rewrite what a past release appeared to ship.
  Consequently `CHANGELOG.md` stays outside the `demo -- check` reference gate.
- Highlights are ordered user-facing functionality first, then a one-line
  performance note and a one-line security note, each carrying a number or a
  stated impact.
- Dropped commit links and the `compare/vA.B.C...vX.Y.Z` line from
  `### What's Changed`. This repository rewrites history when it has to, which
  rots every SHA-based URL baked into a published release note; pull-request
  references survive a rewrite, so a bare `(#42)` is still allowed.
- Contributor attribution is now the exception rather than the rule: ` by
  @handle` appears only for authors other than @chaliy, since the maintainer is
  the default and repeating it is noise.

- **Signed history, signing identities, PR policy**

- Rewrote the repository's history so every commit is signed and verifies.
  Signing is now a hard requirement rather than a convention; a rewrite that
  drops signatures is a defect, since a later commit cannot restore them.
- Maintainers use their existing GitHub-recognized SSH or OpenPGP identity.
  Doppler (`everruns-dev` / `dev`) holds a backup OpenPGP key, not a mandatory
  signing path. Shared repository secrets remain in Doppler; personal SSH
  identities remain in their normal OS/Git setup.
- Narrowed the pull-request requirement to **external contributions**.
  Maintainers land directly on `main`. The bar for a change is unchanged either
  way, so the shipping outcomes were reworded around "landing" rather than
  "merging" a PR.

- **First green CI after extraction**

- The `iai-baseline.json` files carried over from yolop measured yolop's copy of
  the code, not this repository's: the scroll benches sat 15–80% above them at
  import, while the markdown and highlighter benches matched. Re-blessed both
  baselines against the imported code. The invariants those benches exist to
  guard — windowed render is O(viewport), paging is O(1) per event — hold at the
  new counts; only the constants moved.
- Recorded two constraints the extraction exposed: snapshot grids are LF-only
  (see [Testing](processes/testing.md)), and the PTY smoke needs the `gallery`
  example built inside the coverage run's instrumented target directory.

- **Extraction from yolop**

- tuika and `tuika-codeformatters` moved out of the `everruns/yolop` workspace
  into this repository. tuika is now the root package of its own workspace; yolop
  consumes both crates from crates.io like any other host.
- Established `knowledge/` as tuika's OKF bundle, seeded from the tuika-owned
  concepts that previously lived in yolop's bundle (keymap, image rendering) plus
  newly written concepts for the toolkit's goal, architecture, markdown,
  styling, out-of-band escapes, and testing.
- Rewrote the shipping, maintenance, release, and documentation process specs
  for a published-library repository: no provider credentials, no Homebrew tap,
  two crates published in dependency order, and a real MSRV gate.
- Added a repository-owned PTY smoke test (`tests/pty_smoke.rs`) driving the
  `gallery` example, replacing the equivalent coverage that lived in yolop's
  test suite and could not follow the crate.
