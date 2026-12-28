---
type: Process Specification
title: Testing Specification
description: Defines how tuika's rendering is tested hermetically and which performance measurements gate a change.
---

# Testing Specification

## Abstract

tuika is a rendering library, so "does it work" means "did the right cells get
painted". This spec defines the test layers, what each is responsible for, and
which measurements are gates versus archives.

## Principle: assert cells, not bytes

Layout and rendering are tested by painting into an in-memory ratatui `Buffer`
and reading the cells back — no real terminal, no PTY, no timing. This is the
reason nearly every behavior in the crate is testable in a unit test, and it is
why the input path translates crossterm events into tuika's own types at the
boundary: everything above that line takes synthetic events.

A test that asserts on a raw byte stream instead of cells is testing the
terminal encoder, not the component, and belongs in the PTY layer.

## Layers

| Layer | Location | Responsible for |
| --- | --- | --- |
| Unit | each module's `#[cfg(test)] mod tests` | layout math, component rendering, interactive state, keymap dispatch, compositor, easing, OSC encoders, palette slots |
| Cross-module | `src/tests/integration.rs` | behavior spanning several modules with no single owner: composed trees, degenerate screens where scroll and overlay interact |
| Property | `src/tests/proptests.rs` | solver and overlay invariants for *any* input — children stay in bounds, flex fills exactly |
| Fuzz | `src/tests/fuzz.rs` | adversarial text and event streams through the wrap solver, composed trees, stateful components, and the parsers that read untrusted bytes |
| Black-box sweep | `tests/robustness.rs` | every component × adversarial corpus × degenerate size, through the published API only |
| Session stress | `tests/stress_ui.rs` | a whole *session* rather than one component: every screen mode driven through the published runners — synchronous and async — over a screen that resizes between frames, plus mode changes mid-session, adversarial publishing, and shell/overlay/dock composition at degenerate sizes |
| Golden snapshot | `src/tests/snapshots.rs` | whole screens diffed against checked-in glyph grids |
| Size sweep | unit | no panic and no out-of-clip writes from `0×0` upward |
| PTY smoke | `tests/pty_smoke.rs` | the terminal-facing protocol in both screen modes: alt-screen and cursor/mouse lifecycle pairs, runner selection through OSC 52, OSC 9;4, OSC 8, truecolor and Braille cells through a reference terminal parser, resize survival, clean exit; and for a split footer, that it stays off the alternate screen, pins to the bottom, publishes above itself, and releases its rows |
| Packaging | `tests/packaging.rs` | what the published `.crate` contains |

Snapshots refresh with `UPDATE_SNAPSHOTS=1`. A snapshot diff is a prompt to
look, not a prompt to bless: regenerate only after confirming the new grid is
what the change intended.

Snapshot grids are LF-only: the comparison is byte-exact against a grid built
with `\n`, so a CRLF checkout would fail every snapshot with a diff that reads
identically. `.gitattributes` pins the files to LF and the comparison normalizes
line endings, so neither a Windows CI leg nor a contributor's `core.autocrlf`
can turn a green suite red.

The consumer-facing subset of this machinery — `testing::{render,
render_with_sheet, render_sizes, grid}` plus `TestHarness` — is public API, so
hosts test their views and full state/update/view applications with the same
signals, theme, and stylesheet contexts used in production. The harness owns
no terminal or runtime; a dirty update returns an in-memory frame. Changes to
this surface are API changes.

Out-of-band output gets the same treatment where it carries meaning a host
asserts on. `StatusRecorder` reads OSC 7501 program-status reports back into
values and replays them into the records a terminal would keep, so a host
asserts "the run left a `done` record" rather than matching escape bytes.

## Why a session layer exists beside the component sweep

`tests/robustness.rs` answers "does this component survive being painted into a
hostile rect". It cannot answer "does this *program* survive being used",
because everything that makes a session hard is outside one paint: a terminal
that changes size between frames, a footer that has to be re-pinned into the new
geometry, a queue committed before the next frame, state built against a
collection that has since changed shape, and a frame tree that swaps while the
state under it does not.

`tests/stress_ui.rs` models exactly that. Its backend is a screen two renderers
can share and that resizes *inside* a size query — the moment a real window
drag lands — so the loop meets the same stale-geometry window a user does. That
is what caught the pin and publish orderings recorded in the screen-modes spec;
neither is reachable from a test that paints into a fixed buffer.

Its storms are seeded and replayable, and `TUIKA_STRESS_EVENTS` raises the
event count the way `PROPTEST_CASES` raises the case count.

## Why fuzzing is a layer, not a mood

A property test asks whether a solver's *answer* is right. The fuzz layer asks
whether a component survives input it was never designed for, because that is
the failure mode a user experiences as a crash rather than a wrong pixel: text a
host pasted, a screen dragged to one column, a terminal reply from a mangled
`ssh` session, a list that shrank while someone was scrolling it.

Three kinds of assertion carry it, and none of them require knowing what the
right output is:

- **It must not panic.** Untrusted text and degenerate geometry degrade, never
  crash the host. This is the class the wrap solver's column-counter overflow at
  `AvailableSpace::MaxContent` belonged to.
- **It must stay inside its rect.** Views are rendered into an inset area of a
  larger buffer, so a write past the rect lands on a margin the test owns rather
  than on a neighbour that would have repainted it.
- **Two paths that claim to agree must agree.** Differential properties are
  where the subtle bugs live: streamed markdown against a one-shot render, the
  styled wrap against the plain one, a re-wrap after a resize against a fresh
  state. Both of the streaming/one-shot divergences fixed alongside this layer
  were invisible to every example-based test, because they depended on *where
  the chunk boundaries fell*.

Fuzzing stays deterministic: proptest seeds from its committed regression files,
the black-box sweep enumerates fixed combinations, and the storms use a seeded
PRNG. A failure is replayable from the seed printed with it, and case counts can
be raised locally (`PROPTEST_CASES=…`) when hunting.

PR runs use proptest's default case count, which keeps the suite fast enough to
run on every change and is enough to *replay* a known counterexample — the
regression files are committed and replayed first. It is not enough to *find* a
new one: both streaming divergences needed thousands of cases to surface. The
depth is bought nightly instead, by `.github/workflows/nightly-fuzz.yml`, which
re-runs the fuzz, property, and black-box suites at a much higher case count and
uploads any new regression seed as an artifact. Commit that seed with the fix,
so the cheap PR run guards it from then on.

A counterexample is a bug report about the *component*, not about the test. The
fix belongs beside the code with a focused regression test; narrowing the
property is a last resort, and when it happens the reason belongs in the
property's own comment (a stale index a host reconciles with `clamp`, a
2-column grapheme that cannot fit a 1-column row).

## Why a PTY layer exists at all

Cell assertions cannot see the alternate screen, cursor visibility, mouse
capture, or out-of-band escapes, because none of those are cells. The PTY smoke
drives real examples under a pseudo-terminal and replays the byte
stream through a reference terminal (vt100), so the assertions still read a cell
grid rather than a byte soup.

A split footer is asserted by its *absences* too — no alternate screen, no mouse
capture — because those are the neighbours the mode promises not to disturb, and
by what the user is left with after exit. That layer earns its keep beyond
protocol pairs: `TestBackend` models rows scrolled out of a DECSTBM region as
entering its scrollback, and a real terminal discards them, so only a reference
terminal on the other end of a pty could catch the difference (see
[screen-modes.md](../specs/screen-modes.md)). The harness answers the
cursor-position report an inline viewport is anchored with, from a vt100 model of
the same byte stream — a fixed row would silently test a fiction.

It asserts *pairs*: every enter has its matching restore, including the explicit
mouse-capture path; the default alternate-screen path asserts that capture is
never enabled. A renderer that leaves the terminal in the alternate screen,
with the cursor hidden or mouse capture on, is the failure mode a user notices
most and a buffer test can never catch.

Because it launches a *built example* rather than calling into the library, the
`gallery` binary must exist beside the test binary. That constrains how coverage
runs: `cargo llvm-cov` builds only test targets into its own instrumented target
directory, so CI exports the instrumentation environment (`llvm-cov show-env`)
and builds the examples there before running the suite. A coverage step that
shells out to `cargo llvm-cov` directly leaves the example unbuilt and the smoke
test fails on a missing binary, not on real behavior.

Because the assertions read the gallery's on-screen text, that example's box
titles, spinner style, and footer URL are load-bearing — changing them means
updating `scripts/assert-gallery.sh` too.

## Cross-terminal checks

In-repo tests prove tuika emits the right bytes. Whether a specific emulator
*paints* them correctly is a different question, answered by
`.github/workflows/nightly-terminals.yml`: the tmux leg asserts on captured
text; the GUI legs (kitty under Xvfb, iTerm2, Windows Terminal) capture
artifacts best-effort and do not fail the nightly. Promote a best-effort leg to
asserting once its capture is proven stable on the runner.

## Platform coverage

Cross-terminal checks ask what an emulator paints; this asks what compiles and
passes off Unix. CI's `cross-platform` job builds and runs the suite on macOS
and Windows, so a Unix-only assumption fails there rather than in a downstream
host. `tests/pty_smoke.rs` is `#![cfg(unix)]` and compiles to nothing on
Windows; the cell-based layers run everywhere.

Those legs must be scoped to the **workspace**, not the root package. Cargo
defaults to the root, which silently exempts `tuika-codeformatters` — the one
member that compiles C, through tree-sitter's grammars — from every non-Unix
platform it is published for. This is the same class of blind spot as the MSRV
below: local development never reveals it, so the CI invocation is the only
thing holding the guarantee.

## Performance: one gate, one archive

Two benchmark families with deliberately different standing:

- **Criterion** (`benches/*.rs`, not `*_iai`) measures wall-clock. Shared CI
  runners are too noisy to gate on, so CI runs these only on `main` and on
  demand, and uploads the output as an artifact. Regression-checking is local
  and baseline-to-baseline (`--save-baseline` / `--baseline`). They still
  *compile* on every PR, so they cannot rot.
- **iai-callgrind** (`benches/*_iai.rs`) counts CPU instructions under Valgrind.
  Counts are deterministic and machine-independent for a fixed toolchain and
  libc, so the numbers are committed to `*/benches/iai-baseline.json` and CI
  **fails** past the tolerance. This is a real gate.

The baseline is a snapshot test: when a change legitimately shifts counts — a
renderer change, a dependency bump, a toolchain upgrade — regenerate with
`python3 benches/check_iai.py --update` and commit it *with* the code change. A
baseline updated in a separate commit hides which change moved the numbers. To
refresh from CI's exact environment, dispatch the workflow manually and commit
the uploaded `iai-baseline` artifact.

Those committed baselines are repository CI inputs, not crate contents. Package
manifests exclude `benches/*.json` while retaining benchmark source, and the
packaging test guards both the committed snapshots and generated `target/`
results across every published workspace member.

**Adding code to the library counts as a legitimate shift, even code the
benchmark never calls.** rustc partitions a crate into codegen units, so a new
module changes which functions share a unit and therefore which ones get inlined;
a hot path whose source did not change can move several percent. Adding
`ItemScroll` and the composer token boundaries moved the *markdown* benches — whose
whole measured path was byte-identical — by 3–5%. Before blessing that, confirm
it is what it looks like: measure the parent commit (it should reproduce the
committed baseline exactly), then re-add one file at a time until the counts
move. If the increase tracks the size of unrelated additions rather than any
change on the measured path, it is codegen layout, not work. A shift that
survives that isolation is a real regression and needs a fix, not a blessing.

Blessing locally is legitimate when the toolchain matches CI's: counts measured
on a matching local toolchain have landed bit-identical on the scroll benches and
inside 0.2% on the markdown and highlighter ones — far under the ±2% tolerance.
Treat a *pattern* in the drift as the signal worth reading: an environment
difference moves everything, while one bench family moving alone is the code.

## MSRV

The MSRV (1.90) is compiled by its own CI job, because `rust-toolchain.toml`
pins a newer toolchain for development and an MSRV break therefore never shows
up locally. Raising the MSRV is a deliberate, changelog-worthy decision, not a
side effect of reaching for a new language feature.

That job must *prove* which toolchain it is running. `rust-toolchain.toml`
outranks `rustup default`, so installing the MSRV and making it the default is
not enough to select it — the job pins `RUSTUP_TOOLCHAIN` and asserts the active
version against `rust-version` before checking anything. A gate that cannot fail
is worse than no gate: it reports the floor is held while nothing tests it.

The MSRV is also a *manifest* constraint, not only a language one. Cargo parses
`Cargo.toml` before it compiles, so a manifest using syntax newer than the floor
fails the whole workspace with an error that names no code — the multi-line
inline table, which TOML 1.0 forbids and newer Cargo accepts, is the trap that
actually sprang. `tests/manifest.rs` rejects that shape on any toolchain, so the
break surfaces locally instead of waiting for CI.

## Requirements

- Every behavior change carries a test that exercises the changed behavior
  through its real entry point.
- A bug fix prefers a failing test before the fix when practical.
- A rendering change asserts cells, not escape bytes, unless the change *is* to
  the escape encoder.
- A change touching the published file set updates `tests/packaging.rs`
  expectations in the same commit.

## Related

- [shipping.md](./shipping.md)
- [architecture.md](../specs/architecture.md)
- [out-of-band.md](../specs/out-of-band.md)

## Application sequences

A headless session reuses the harness for theme, viewport, state and frame
numbering. A session adds a last painted frame and an ordered input record.
A snapshot must never force a redraw. Render the accessibility document and
cells in the same pass, since rendering twice can alter probes or animation.
Capture typed worker messages at the application boundary. Recording effects
or arbitrary host state would make replay dependent on external resources.

Time moves only on an explicit tick. The application decides what an elapsed
interval means. This keeps deadlines and event ordering reproducible without
imposing a scheduler, global clock, or tick cadence on hosts. Test the same
sequence against a fresh application and compare cells and semantic outcomes.
See [the testing guide](../../docs/testing.md).
