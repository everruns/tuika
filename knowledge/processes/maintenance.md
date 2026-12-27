---
type: Process Specification
title: Maintenance Specification
description: Defines the success criteria for tuika's repository maintenance and release readiness.
---

# Maintenance Specification

## Abstract

This specification defines goal-oriented maintenance for tuika. Maintenance
improves release readiness and repository health with evidence, not by
mechanically executing a fixed checklist.

The canonical agent workflow lives in
[`.agents/skills/maintenance/SKILL.md`](../../.agents/skills/maintenance/SKILL.md).
That skill is user-invocable so maintenance can be requested directly as
`/maintenance`.

## Design Goals

1. Make the maintenance scope explicit.
2. Improve the repository in concrete ways or produce crisp findings with
   evidence.
3. Match validation depth to the actual risk surface.
4. Keep release claims honest.
5. Detect surface drift: capability that exists in one place (API, rustdoc,
   README, guide, demo scene, spec, test) but is missing or stale in another.
6. Keep the dependency set as small as the design promises.
7. Reduce accidental complexity: remove over-abstraction, dead code, and
   premature generalization the codebase no longer earns.

## Ownership Boundary

- This spec owns the maintenance intent, constraints, and success bar.
- The skill owns the execution workflow, heuristics, and example commands.

## Constraints

- Maintenance is risk-proportional, not sweep-proportional.
- The selected scope must be explained, including what was skipped and why.
- If maintenance changes code or behavior, affected artifacts must stay in sync:
  `README.md`, `docs/`, rustdoc, `AGENTS.md`, `knowledge/`, and generated
  demo assets.
- Maintenance prefers concrete fixes over ceremonial audits when a safe local fix
  exists.
- Dependency upgrades should respect a short release-age floor (≥1 day for
  patch, ≥7 days for minor/major) to avoid landing same-day yanks.

## CI Health Gate

GitHub Actions on `main` is the CI source of truth. The latest run on `main` must
be green before a maintenance pass is reported complete:

- A red `main` is the first maintenance item, ahead of any other scope.
- If the pass cannot fix the failure, it must open a tracked issue and report the
  pass as **blocked**, not complete.

The nightly cross-terminal workflow is a separate signal. Its tmux leg asserts
and a failure there is a real regression; the GUI legs are best-effort artifacts
and a red one is not, by itself, a blocker.

## Deferred Findings

Findings too large to fix inline (multi-file refactors, upgrades needing
non-trivial rework) are deferred, not dropped:

- each deferred finding becomes a GitHub issue with scope and reproduction
- the issue numbers appear in the maintenance report

Deferred items are not failures. Untracked ones are.

## Surface Drift

A capability is not complete merely because the code exists. tuika's surfaces are
the public API, rustdoc, `README.md`, the guides in `docs/`, the demo scene
registry, `knowledge/`, and the test suite. Maintenance should catch:

- `pub` items with no rustdoc, or rustdoc that no longer matches behavior
  (`#![warn(missing_docs)]` catches absence, not staleness)
- components present in the API but absent from the `docs/components.md` index,
  absent from its family pages, or without a demo scene
- guides or specs describing behavior the crate no longer has
- demo recordings that no longer look like what the code renders
- shipped behavior with no test exercising it
- rendering behavior tested only through escape bytes instead of cells

The outcome is either a small fix that reconnects the surfaces or a crisp finding
naming the missing surface and its user-visible impact — not a generic "tech
debt" note.

## Dependency Discipline

The small dependency set is a designed property, not an accident
([goal.md](../specs/goal.md)). Maintenance defends it:

- **No new runtime dependency without an explicit justification in the PR.** The
  default answer for a heavy concern is a trait the host implements, or a
  separately published companion crate.
- The `ratatui-core` and `crossterm` versions must stay mutually consistent
  with what a host's `ratatui` umbrella resolves to. A split here silently
  doubles the backend, and splits the `Buffer` type on the interop boundary.
- **A dependency tuika could own in a page of code is one it should own.** The
  test is not whether a crate is small but whether its job is small *for tuika*:
  a crate reached from two call sites, or one supplying a single trait impl over
  a dependency tuika already has, is carrying transitive weight for work the
  crate can do itself. Owning it must not mean re-implementing a domain — a
  Unicode table, a CommonMark parser, a spec-compliant tree builder stays
  delegated, however tempting — and must come with a test that pins the
  behavior being replaced, ideally differential against the crate removed.
- `ratatui` stays a dev-dependency only. If it appears under `[dependencies]`,
  the umbrella has crept back in.
- Feature flags stay off by default when they add a runtime (`async` adds Tokio).
- No known CVEs in the tree (`cargo audit` when available, plus Dependabot
  alerts); duplicate transitive versions reviewed (`cargo tree --duplicates`) and
  either fixed or noted as unfixable.
- A major-version bump of `ratatui-core` is an interoperability event, not a
  routine upgrade: it changes the `Buffer` type on the public boundary, so hosts must
  move in lockstep. Treat it as a breaking release.

## Binary Size Discipline

tuika is a library, so its size cost is not a number it owns — it is what a
*host binary* pays for linking it. That reframes the goal: the target is not a
smaller `.rlib` but **pay-for-use**, so a host that never renders markdown,
places no image, or draws no chart carries none of that code.

The linker already delivers most of this. Dead-code elimination works at symbol
granularity, so a feature a host does not reach is dropped even though it is
compiled into the crate — measurements on a real host confirm the markdown
stack, `pulldown-cmark` included, costs a non-markdown host nothing.
**The corollary is what maintenance must watch:** DCE only reaches what
nothing references. A feature stops being pay-for-use the moment code on the
*unconditional* path names it — most easily by a `match` in a per-frame
function, which anchors every arm into every binary.

So the rule is about the shape of the reference, not the size of the code:

- **Runtime dispatch on the always-linked path anchors every arm.** Prefer
  resolving the choice where the feature is *used* and carrying the result
  forward — a function pointer stored at record time, a trait object the host
  supplies — over matching on a capability enum inside the per-frame emitter.
  `ImageLayer::emit` is the worked example: it once matched `ImageSupport` and
  so linked the Kitty, iTerm2, and Sixel encoders plus the PNG writer into every
  binary; storing the encoder chosen in `record` (whose only caller is the
  `Image` view) made all four pay-for-use.
- **A cargo feature is the last resort, not the first.** It splits the build
  matrix and the support burden. Reach for one only when the cost is genuinely
  unconditional and no reference-graph change can make it optional.
- **Verify before believing.** "This must be costing hosts" is a hypothesis; the
  reference graph decides. Two of the three most plausible size levers here
  measured at exactly zero. Measure first, change second.

### Every published member, not just the root

The root crate is the *smallest* part of this question. tuika core costs a
minimal host ~64 KiB; the companion crates exist precisely because they carry
the heavy dependencies, so that is where the megabytes are. Measured per crate,
for a host that uses each one:

| crate | host binary | dominated by |
|---|---:|---|
| `tuika` alone | 925 KiB | — |
| `tuika-charts` | 730 KiB | nothing heavy; it depends only on tuika |
| `tuika-html` | 1.7 MiB | html5ever's tree builder |
| `tuika-mermaid` | 5.5 MiB | mmdflux's layout engine (`.text`, not data) |
| `tuika-accesskit` | 6.6 MiB | zbus and zvariant, AccessKit's D-Bus transport to AT-SPI |
| `tuika-codeformatters` | 24.0 MiB | fourteen tree-sitter parse tables |

The first four are the cost of the thing the crate exists to do, and the
boundary is already drawn correctly — that weight is in a companion crate rather
than in tuika, which is the whole point of
[the dependency rule](../specs/goal.md). `tuika-mermaid` already takes mmdflux
with `default-features = false`; there is nothing left to trim.

`tuika-codeformatters` was the outlier, and it is the case that justifies the
last-resort lever. Grammars are selected by a **runtime** language string, so
unlike graphics protocols there is no use site to move the choice to:
`build_configuration` must name every grammar, which anchored ~21 MiB of parse
tables into any binary that highlighted anything at all — C# ~5 MiB, Scala
~3.9 MiB, TypeScript ~2.9 MiB, and so on down to HTML at ~19 KiB. One cargo
feature per grammar, **all on by default**, leaves existing dependants
unchanged while letting a host that knows its languages drop the rest: a
Rust-and-Python host goes from 24.0 MiB to 4.8 MiB.

Two properties make that acceptable rather than a support burden, and both are
worth preserving in any similar split:

- **Default-on**, so no existing dependant changes behavior by upgrading.
- **A disabled grammar is indistinguishable from an unsupported one** — it
  returns `None` and the block renders plain. No new failure mode, and the empty
  configuration still builds, lints, and tests clean.

### Build levers belong to the host

Build-level levers — `opt-level="z"`, `panic="abort"`, `lto="fat"`,
`codegen-units=1` — belong to the host's profile, not to tuika. They are worth
knowing (each is worth roughly 7-10% of a shipped binary) so a host asking about
size can be pointed at its own `[profile.release]`, but tuika neither sets nor
recommends them for anyone else's build.

Binary size is **not** a CI gate. It is a periodic maintenance check and a
review question for changes that add an unconditional code path, in the spirit
of [Dependency Discipline](#dependency-discipline): the point is to notice the
regression, not to defend a byte count.

## Release Readiness Standard

Before tagging a release:

- `cargo test --all-features` is green on `main`
- `cargo clippy --all-targets --all-features -- -D warnings` is clean
- the MSRV job passes, and the declared `rust-version` still matches reality
- `cargo run --example demo -- check` passes and the committed recordings match
  current rendering
- `cargo publish --dry-run` succeeds for the root and every companion crate
- the iai baseline is current for the released code
- the README's component table and guide links match the API

## Security And Threat Posture

tuika performs no network or filesystem I/O, spawns no processes, and holds no
credentials, so the surface is narrow and specific:

- **Escape emission** — every out-of-band sequence must come from tuika's own
  encoder, never from interpolated caller text. Maintenance verifies that
  property still holds ([out-of-band.md](../specs/out-of-band.md)).
- **Untrusted content** — markdown and code passed to `Markdown`/`CodeBlock` must
  degrade rather than panic or allocate unboundedly. The property tests and size
  sweeps are the standing defense; keep them running over the parsers.
- **Terminal state** — a path that leaves the alternate screen, cursor, or mouse
  capture unrestored is a user-visible failure the PTY smoke exists to catch.

[`SECURITY.md`](../../SECURITY.md) is the public statement of this posture and
must stay consistent with it.

## Code Simplification And De-Abstraction

Complexity accretes: an abstraction added for a second caller that never arrived,
a trait with one impl, a knob nobody sets. A deep maintenance pass treats
removing that complexity as real work. The bias is toward deletion.

Maintenance should look for and collapse:

- single-use abstractions (one-impl traits, forwarding wrappers,
  single-instantiation generics, builders for trivial structs) — unless the boundary
  is load-bearing
- premature generalization shaped for hypothetical futures, not current callers
- indirection with no payoff: helpers that only rename a stdlib call, modules
  that re-export one item, always-default knobs
- under-abstraction: the same block pasted across components where a shared
  helper genuinely reduces total code
- deep nesting and long match arms that a flatten or extraction makes legible
- names that hide intent

Constraints:

- A simplification must preserve behavior, verified by build, clippy, and the
  test suite. A behavior change disguised as cleanup is a regression.
- Keep simplifications small and independently reviewable.
- **Removing a `pub` item is a breaking change**, not cleanup. It must be called
  out and released as such.
- A simplification too large to land inline is deferred to a tracked issue naming
  the abstraction and why it no longer pays its way.

## Spec Hygiene

Specs preserve design intent, rationale, and constraints — not implementation
details readable from code. Maintenance should:

- replace duplicated struct/enum/field tables with links to source
- replace exhaustive component or feature lists with links to source
- keep the "why" and constraints; link to code for the "what"

## Related

- [shipping.md](./shipping.md)
- [release.md](./release.md)
- [documentation.md](../specs/documentation.md)
- [testing.md](./testing.md)
