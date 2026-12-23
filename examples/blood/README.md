# tuika from Blood

A [Blood](https://github.com/anomalyco/blood) program with a tuika front end,
in Blood's own colors.

<img src="blood.gif" alt="A Blood program running four number-crunching jobs while tuika draws a red-on-black dashboard: a BLOOD banner, job progress bars, and a results table with timings" width="880">

Blood owns the loop and the work. `main.blood` runs four jobs (counting
primes, the longest Collatz chain, π from the Leibniz series, and happy
numbers) in small slices against a 16 ms frame budget, and describes each
frame to tuika. tuika owns
the terminal: the alternate screen, raw mode, layout, components, and the
repaint. The two meet at a small C ABI in [`bridge/`](bridge/src/lib.rs), a
Rust static library that Blood links like any other C library.

The palette is Blood's, taken from [blood-lang.org](https://blood-lang.org):
the near-black `#0a0a0a` ground, `#f2f2f2` ink, the logo's `#dc1f3a` red, and
dried-blood `#4b1a26` for tracks and the selection. Blood passes it to tuika as
a `@repr(C)` struct, and the bridge maps it onto tuika's `Theme` slots.

## Run it

You need Blood 0.0.19 or newer (Linux x86-64 or arm64, or macOS on Apple
Silicon, with Clang 16+). See Blood's
[Get started](https://github.com/anomalyco/blood#get-started) for the install.
From the repository root:

```sh
cargo build --release -p tuika-blood-bridge
cd examples/blood
LIBRARY_PATH=../../target/release blood run
```

Press `space` to pause, `r` to start over, and `q` or `esc` to quit. The jobs
finish in about half a second; `blood run -- --slow` gives them only a sliver of
each frame so you can watch them go, which is how the recording runs.
`blood test` runs the jobs' own tests, with the same `LIBRARY_PATH`.

## How it fits together

| File | What it shows |
|---|---|
| `main.blood` | An `extern service Tuika` that declares the bridge's functions, the palette as a `@repr(C)` struct, and the program's loop |
| `package.blood` | `symbols: ["tuika_*"]` lets the program call the bridge, and `libs` links it with what Rust's standard library needs |
| `bridge/src/lib.rs` | The C ABI: `tuika_open` and `tuika_close` around the session, calls that describe one frame, `tuika_present` to paint it, and `tuika_poll_key` to wait for a key |

The bridge is immediate mode on purpose. Blood can hand C a slice or a flat
struct, but not a closure for C to keep, so the program refills a small frame
model before each `tuika_present`, and tuika repaints only the cells that
changed.

The loop does no work it doesn't need to:

- It repaints only when something changed: a slice of work ran, a key was
  pressed, or the terminal was resized (`tuika_poll_key` reports that too).
- With nothing running (paused, or every job done) it blocks in
  `tuika_poll_key` until a key or a resize arrives, so it uses no CPU while
  idle.
- It works through a frame's time budget rather than a fixed amount, so a
  slow slice never delays keys by more than one small slice.
- It takes every queued key before the next frame, and `defer` closes the
  terminal on every way out of the loop.

The recording comes from the real program:
[`scripts/gen-blood-demo.sh`](../../scripts/gen-blood-demo.sh) builds both
halves and records the binary under VHS.
