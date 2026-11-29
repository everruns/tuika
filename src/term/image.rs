//! Terminal image rendering via the Kitty, iTerm2, and Sixel graphics protocols.
//!
//! A cell in ratatui's buffer carries one grapheme plus a style and nothing
//! else, so a picture has no home there — the same wall [`crate::term::hyperlink`]
//! (OSC 8), [`crate::term::clipboard`] (OSC 52), and [`crate::term::progress`] (OSC 9;4) hit.
//! Like them, images are emitted out-of-band as an escape sequence, past the
//! cell buffer. Unlike them, the graphics escape is **not** cursor-neutral — it
//! paints at the cursor — so emission is split from layout:
//!
//! 1. An [`Image`](crate::components::Image) view reserves a `cols × rows` cell
//!    footprint via `View::measure`, so the flex solver lays out around it like
//!    any leaf.
//! 2. On `View::render` it records its absolute painted [`Rect`] plus a
//!    handle to its pixels into a shared [`ImageLayer`] (cheap to clone, cleared
//!    each frame — the ownership shape of [`RectProbe`](crate::probe::RectProbe)),
//!    and paints the reserved cells blank (or the alt-text placeholder when the
//!    terminal can't show the image) so ratatui's diff has stable content there.
//! 3. **After** the frame is painted, [`Runner`](crate::Runner) emits the layer,
//!    moving the cursor to each image's cell origin and writing its protocol's
//!    escape inside a cursor save/restore. Custom hosts perform the same step
//!    with [`ImageLayer::emit`].
//!
//! Decoding (PNG/JPEG → RGBA) is intentionally the host's job — it is a heavy
//! dependency, kept out of tuika exactly like syntax highlighting is (see
//! [`mod@crate::highlight`]). tuika owns presentation only: protocol encoding, cell
//! reservation, and the fallback. The host hands in raw RGBA via [`ImageData`].
//!
//! Graphics protocols do not degrade as harmlessly as an unknown OSC — an
//! unsupported terminal may paint the payload as garbage — so this is the first
//! tuika feature to gate on real capability detection ([`ImageSupport::detect`]).
//! See `knowledge/specs/images.md` for the full design and phased plan.
//!
//! The view half lives in [`components::image`](crate::components::Image); what
//! is here is everything that speaks to the terminal rather than to the cell
//! grid, which is why it sits beside the other out-of-band escapes.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::geometry::Rect;
use crate::style::{Color, Style};
use crate::surface::Surface;

/// String terminator for an APC sequence: `ESC \`.
const ST: &str = "\x1b\\";

/// Max base64 payload bytes per Kitty transmission chunk, per the protocol.
const CHUNK: usize = 4096;

/// Raw RGBA pixels plus their dimensions — the decoded image a host hands to an
/// [`Image`](crate::components::Image). Cheap to clone (the pixel buffer is shared via [`Arc`]), so the
/// same image can back several views or be re-recorded every frame for free.
#[derive(Clone, Debug)]
pub struct ImageData {
    rgba: Arc<[u8]>,
    pixel_width: u32,
    pixel_height: u32,
}

impl ImageData {
    /// Build image data from a `pixel_width × pixel_height` RGBA buffer (4 bytes
    /// per pixel, row-major, no stride padding).
    ///
    /// Returns `None` if the dimensions are zero or `rgba.len()` is not exactly
    /// `pixel_width * pixel_height * 4`, so a malformed buffer can never reach
    /// the encoder.
    pub fn from_rgba(
        pixel_width: u32,
        pixel_height: u32,
        rgba: impl Into<Arc<[u8]>>,
    ) -> Option<Self> {
        let rgba = rgba.into();
        let expected = (pixel_width as usize)
            .checked_mul(pixel_height as usize)?
            .checked_mul(4)?;
        if pixel_width == 0 || pixel_height == 0 || rgba.len() != expected {
            return None;
        }
        Some(Self {
            rgba,
            pixel_width,
            pixel_height,
        })
    }

    /// The image width in pixels.
    pub fn pixel_width(&self) -> u32 {
        self.pixel_width
    }

    /// The image height in pixels.
    pub fn pixel_height(&self) -> u32 {
        self.pixel_height
    }

    /// The `[r, g, b, a]` pixel at `(x, y)`, which must be in bounds.
    pub(crate) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y as usize) * (self.pixel_width as usize) + x as usize) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

/// Which graphics protocol a terminal is believed to speak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageSupport {
    /// No known graphics protocol — [`Image`](crate::components::Image) renders its text fallback.
    None,
    /// The Kitty graphics protocol (Kitty, Ghostty, WezTerm, Konsole). Transmits
    /// raw RGBA.
    Kitty,
    /// The iTerm2 inline-image protocol (iTerm2, WezTerm). Transmits an encoded
    /// image file — tuika PNG-encodes the RGBA for it.
    ITerm2,
    /// The Sixel protocol (foot, xterm +sixel, mlterm, contour, …). Transmits a
    /// palette-quantized bitmap. Reliable auto-detection isn't possible from the
    /// environment alone, so hosts on a Sixel terminal usually set this
    /// explicitly rather than relying on [`detect`](Self::detect).
    Sixel,
}

impl ImageSupport {
    /// Probe the environment for graphics support.
    ///
    /// Conservative by design: it reads `TERM`, `TERM_PROGRAM`,
    /// `KITTY_WINDOW_ID`, and the Ghostty resources marker, and returns
    /// [`ImageSupport::None`] when nothing matches, so a terminal that would
    /// paint the payload as garbage gets the text fallback instead. Kitty is
    /// preferred over iTerm2 where a terminal (WezTerm) speaks both, since Kitty
    /// carries raw RGBA and skips the PNG encode. A host that knows better can
    /// override with a literal variant.
    pub fn detect() -> Self {
        Self::detect_from(
            std::env::var("TERM").ok().as_deref(),
            std::env::var("TERM_PROGRAM").ok().as_deref(),
            std::env::var("KITTY_WINDOW_ID").ok().as_deref(),
            std::env::var("GHOSTTY_RESOURCES_DIR").ok().as_deref(),
        )
    }

    /// The pure core of [`detect`](Self::detect), taking the environment
    /// explicitly so the decision is unit-testable without touching the process
    /// environment.
    pub fn detect_from(
        term: Option<&str>,
        term_program: Option<&str>,
        kitty_window_id: Option<&str>,
        ghostty_resources_dir: Option<&str>,
    ) -> Self {
        let program = term_program.map(|p| p.to_ascii_lowercase());
        // Any of these is a positive signal for the Kitty graphics protocol.
        let kitty = kitty_window_id.is_some_and(|s| !s.is_empty())
            || ghostty_resources_dir.is_some_and(|s| !s.is_empty())
            || term.is_some_and(|t| t.contains("kitty"))
            || program
                .as_deref()
                .is_some_and(|p| p == "ghostty" || p == "wezterm");
        if kitty {
            return ImageSupport::Kitty;
        }
        // iTerm2 speaks its own inline-image protocol (TERM_PROGRAM=iTerm.app).
        if program.as_deref().is_some_and(|p| p.contains("iterm")) {
            return ImageSupport::ITerm2;
        }
        // Sixel has no reliable env signal (a DA1 query would be needed), so only
        // the few terminals that advertise themselves in `TERM` are matched here;
        // other Sixel terminals need an explicit `ImageSupport::Sixel`.
        if term.is_some_and(|t| t.contains("foot") || t.contains("mlterm") || t.contains("contour"))
        {
            return ImageSupport::Sixel;
        }
        ImageSupport::None
    }
}

/// How Kitty-protocol images are put on screen.
///
/// Both modes send each image once and refer to it by id afterwards; they
/// differ in what marks *where* it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum KittyPlacement {
    /// Place each image at its cell origin with a cursor move after the frame
    /// is drawn. Works on every Kitty-protocol terminal, but the picture is
    /// not part of the cell grid: it does not scroll with text, is drawn over
    /// anything painted on top of it, and is scaled into whatever part of its
    /// rect survived clipping.
    #[default]
    Direct,
    /// Paint the image's cells with Unicode placeholders (`U+10EEEE` plus
    /// row and column diacritics, the image id in the foreground color) and
    /// let the terminal draw the picture in their place. The image is then
    /// text as far as the screen is concerned: it scrolls, clips to the part
    /// that is visible, and is covered by whatever is painted over it. The
    /// picture is fit into its cells preserving aspect ratio. Needs Kitty
    /// 0.28+ or Ghostty.
    Placeholders,
    /// [`Placeholders`](Self::Placeholders) inside tmux: every graphics
    /// command is wrapped in tmux's DCS passthrough so it reaches the outer
    /// terminal, while the placeholder cells travel through tmux as ordinary
    /// text. Needs tmux 3.3+ with `allow-passthrough` on.
    TmuxPlaceholders,
}

impl KittyPlacement {
    /// Choose a mode for this process's terminal.
    ///
    /// Kitty and Ghostty get [`Placeholders`](Self::Placeholders). Inside tmux
    /// with Kitty or Ghostty outside, this asks tmux (running `tmux`, the one
    /// place tuika starts a process) whether `allow-passthrough` is on and
    /// whether the client passes 24-bit color, and picks
    /// [`TmuxPlaceholders`](Self::TmuxPlaceholders) only if both hold.
    /// Everything else — WezTerm, an unknown terminal, tmux without either —
    /// gets [`Direct`](Self::Direct).
    pub fn detect() -> Self {
        let var = |name| std::env::var(name).ok();
        let tmux = var("TMUX");
        let ask_tmux = |args: &[&str]| {
            std::process::Command::new("tmux")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
        };
        let in_tmux = tmux.as_deref().is_some_and(|s| !s.is_empty());
        let (passthrough, features) = if in_tmux {
            (
                ask_tmux(&["show-options", "-gv", "allow-passthrough"]),
                ask_tmux(&["display-message", "-p", "#{client_termfeatures}"]),
            )
        } else {
            (None, None)
        };
        Self::detect_from(
            var("TERM").as_deref(),
            var("TERM_PROGRAM").as_deref(),
            var("KITTY_WINDOW_ID").as_deref(),
            var("GHOSTTY_RESOURCES_DIR").as_deref(),
            tmux.as_deref(),
            passthrough.as_deref(),
            features.as_deref(),
        )
    }

    /// The pure core of [`detect`](Self::detect): the same environment as
    /// [`ImageSupport::detect_from`], plus `TMUX`, tmux's `allow-passthrough`
    /// option, and its `#{client_termfeatures}` (a placeholder cell carries
    /// the image id as a 24-bit color, so tmux must pass `RGB` through).
    pub fn detect_from(
        term: Option<&str>,
        term_program: Option<&str>,
        kitty_window_id: Option<&str>,
        ghostty_resources_dir: Option<&str>,
        tmux: Option<&str>,
        tmux_allow_passthrough: Option<&str>,
        tmux_client_features: Option<&str>,
    ) -> Self {
        let set = |value: Option<&str>| value.is_some_and(|s| !s.is_empty());
        let program = term_program.map(str::to_ascii_lowercase);
        // Signals that hold for Kitty and Ghostty only — not WezTerm, which
        // speaks the Kitty protocol without placeholders. Inside tmux the
        // window id and resources marker are inherited from the outer
        // terminal, which is the one that will draw.
        let placeholders = set(kitty_window_id)
            || set(ghostty_resources_dir)
            || term.is_some_and(|t| t.contains("kitty") || t.contains("ghostty"))
            || program.as_deref() == Some("ghostty");
        if !placeholders {
            return Self::Direct;
        }
        if set(tmux) {
            let passthrough = tmux_allow_passthrough
                .map(str::trim)
                .is_some_and(|value| value == "on" || value == "all");
            let rgb = tmux_client_features
                .is_some_and(|features| features.trim().split(',').any(|f| f == "RGB"));
            return if passthrough && rgb {
                Self::TmuxPlaceholders
            } else {
                Self::Direct
            };
        }
        Self::Placeholders
    }

    fn uses_placeholders(self) -> bool {
        matches!(self, Self::Placeholders | Self::TmuxPlaceholders)
    }
}

/// One image queued for emission this frame: where it landed, in cells, the
/// pixels to paint there, and which protocol to paint them with.
#[derive(Clone, Debug)]
struct Placement {
    rect: Rect,
    data: ImageData,
    /// How this placement reaches the terminal, chosen when it was recorded.
    protocol: Protocol,
}

/// The protocol half of a [`Placement`].
///
/// Holding an encoder here rather than matching on [`ImageSupport`] inside
/// [`ImageLayer::emit`] is what keeps graphics encoding **pay-for-use**:
/// `emit` runs on every frame of every host, so naming the encoders there
/// anchored all of them — Kitty, iTerm2, Sixel, and the PNG writer behind
/// iTerm2 — into any binary that links tuika at all. Reaching them only
/// through `record`, whose callers are the image views' `render`, lets the
/// linker drop the whole set for a host that places no images. Kitty goes
/// through the layer's [`KittyEmitter`], installed by the same `record`.
#[derive(Clone, Copy, Debug)]
enum Protocol {
    /// Repainted in full every frame (iTerm2, Sixel): the picture lives in
    /// the cells it covers, and a redraw of any of them erases that part.
    Cells(Encoder),
    /// Kitty image `id`, placed at the rect after the frame.
    Kitty { id: u32 },
    /// Kitty image `id`, shown by placeholder cells painted into the frame.
    KittyVirtual { id: u32 },
}

/// A cell-painting protocol encoder: writes one recorded placement's escape.
///
/// `&mut dyn Write` rather than a generic sink, because a function pointer
/// cannot be generic — and the indirection costs nothing measurable next to
/// transmitting the pixels themselves.
type Encoder = fn(&mut dyn Write, &Placement) -> io::Result<()>;

fn place_iterm2(mut out: &mut dyn Write, p: &Placement) -> io::Result<()> {
    write_iterm2(&mut out, &p.data, p.rect.width, p.rect.height)
}

fn place_sixel(out: &mut dyn Write, p: &Placement) -> io::Result<()> {
    out.write_all(encode_sixel(&p.data, p.rect.width, p.rect.height).as_bytes())
}

#[derive(Debug, Default)]
struct ImageLayerState {
    placements: Vec<Placement>,
    /// Installed by the first Kitty `record` and kept for the layer's life,
    /// since frames without Kitty images still have to retire earlier ones.
    kitty: Option<KittyEmitter>,
    kitty_placement: KittyPlacement,
}

/// What the terminal holds for one layer under the Kitty protocol.
///
/// Kitty stores transmitted pixels under an image id and draws them wherever
/// a placement of that id says, until told otherwise; writing cells over a
/// placement does not erase it. So the layer sends each distinct image once,
/// places it once, and on a frame where nothing moved writes nothing at all —
/// where re-sending `a=T` every frame base64-encoded and uploaded every pixel
/// on every redraw, a spinner tick included.
#[derive(Debug, Default)]
struct KittyState {
    /// Images the terminal holds (or is about to) for this layer.
    images: Vec<KittyImage>,
    /// Direct placements on screen after the last emit.
    shown: Vec<KittyShown>,
    /// Set by [`ImageLayer::invalidate`]: the screen may have been cleared or
    /// scrolled, so nothing the terminal held can be trusted.
    stale: bool,
}

#[derive(Debug)]
struct KittyImage {
    id: u32,
    /// Kept so a later record can tell whether its image is this one, and so
    /// the pixels stay alive exactly as long as the terminal holds them.
    data: ImageData,
    /// The cell grid of this image's virtual placement. Placeholder cells
    /// name only an image, so one image shown at two sizes is two ids.
    grid: Option<(u16, u16)>,
    /// Whether the pixels have been transmitted.
    sent: bool,
    /// Whether the virtual placement for `grid` exists.
    virtual_placed: bool,
    /// Whether this frame recorded it.
    used: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KittyShown {
    image: u32,
    /// Distinguishes several placements of one image in the same frame.
    placement: u32,
    rect: Rect,
}

/// One Kitty command a frame needs, in the order it must be written.
#[derive(Debug)]
enum KittyOp {
    Transmit {
        id: u32,
        data: ImageData,
    },
    Place {
        image: u32,
        placement: u32,
        rect: Rect,
    },
    PlaceVirtual {
        image: u32,
        cols: u16,
        rows: u16,
    },
    DeletePlacement {
        image: u32,
        placement: u32,
    },
    DeleteImage {
        id: u32,
    },
}

/// The Kitty half of a layer: its terminal-side state plus the two passes,
/// held as function pointers for the pay-for-use reason on [`Protocol`].
#[derive(Debug)]
struct KittyEmitter {
    state: KittyState,
    plan: fn(&[Placement], &mut KittyState) -> Vec<KittyOp>,
    write: fn(&mut dyn Write, &[KittyOp], bool) -> io::Result<()>,
}

impl KittyEmitter {
    fn new() -> Self {
        Self {
            state: KittyState::default(),
            plan: plan_kitty,
            write: write_kitty_ops,
        }
    }
}

/// Whether two images are the same pixels: the same shared buffer, or — for a
/// host that rebuilds its `ImageData` every frame, as a chart does — an equal
/// one. Comparing bytes is exact and far cheaper than re-sending them.
fn same_pixels(a: &ImageData, b: &ImageData) -> bool {
    Arc::ptr_eq(&a.rgba, &b.rgba)
        || (a.pixel_width == b.pixel_width && a.pixel_height == b.pixel_height && a.rgba == b.rgba)
}

impl KittyState {
    /// The id this layer holds `data` under (for a placeholder `grid`, at that
    /// size), registering it to be sent if it is new.
    fn image_id(&mut self, data: &ImageData, grid: Option<(u16, u16)>) -> u32 {
        let image = match self
            .images
            .iter_mut()
            .position(|image| image.grid == grid && same_pixels(&image.data, data))
        {
            Some(index) => &mut self.images[index],
            None => {
                self.images.push(KittyImage {
                    id: next_kitty_image_id(),
                    data: data.clone(),
                    grid,
                    sent: false,
                    virtual_placed: false,
                    used: false,
                });
                self.images.last_mut().expect("just pushed")
            }
        };
        image.used = true;
        image.id
    }
}

/// Work out the Kitty commands that turn what the terminal shows into this
/// frame, and record the result as what it shows now.
///
/// New pixels are transmitted before anything is placed, and old placements
/// and images are retired only after their replacements are placed, so an
/// ordinary redraw never shows a blank interval.
fn plan_kitty(placements: &[Placement], state: &mut KittyState) -> Vec<KittyOp> {
    let mut ops = Vec::new();
    if std::mem::take(&mut state.stale) {
        // The terminal may have dropped any of these. Ids stay — placeholder
        // cells painted this frame already name them — so delete what remains
        // and send it all again under the same ids.
        for image in &mut state.images {
            if image.sent {
                ops.push(KittyOp::DeleteImage { id: image.id });
            }
            image.sent = false;
            image.virtual_placed = false;
        }
        state.shown.clear();
    }
    for image in state
        .images
        .iter_mut()
        .filter(|image| image.used && !image.sent)
    {
        ops.push(KittyOp::Transmit {
            id: image.id,
            data: image.data.clone(),
        });
        image.sent = true;
    }

    let mut shown: Vec<KittyShown> = Vec::new();
    for p in placements {
        match p.protocol {
            Protocol::Kitty { id } => {
                let placement = 1 + shown.iter().filter(|s| s.image == id).count() as u32;
                let now = KittyShown {
                    image: id,
                    placement,
                    rect: p.rect,
                };
                // Placing an existing (image, placement) pair again moves it,
                // so a moved image needs no separate delete.
                if !state.shown.contains(&now) {
                    ops.push(KittyOp::Place {
                        image: id,
                        placement,
                        rect: p.rect,
                    });
                }
                shown.push(now);
            }
            Protocol::KittyVirtual { id } => {
                if let Some(image) = state
                    .images
                    .iter_mut()
                    .find(|image| image.id == id && !image.virtual_placed)
                {
                    let (cols, rows) = image.grid.unwrap_or((p.rect.width, p.rect.height));
                    ops.push(KittyOp::PlaceVirtual {
                        image: id,
                        cols,
                        rows,
                    });
                    image.virtual_placed = true;
                }
            }
            Protocol::Cells(_) => {}
        }
    }

    let mut retire = Vec::new();
    state.images.retain_mut(|image| {
        let keep = std::mem::take(&mut image.used);
        if !keep && image.sent {
            // Deleting the image takes all of its placements with it.
            retire.push(KittyOp::DeleteImage { id: image.id });
        }
        keep
    });
    for old in &state.shown {
        let alive = state.images.iter().any(|image| image.id == old.image);
        let still_placed = shown
            .iter()
            .any(|s| s.image == old.image && s.placement == old.placement);
        if alive && !still_placed {
            retire.push(KittyOp::DeletePlacement {
                image: old.image,
                placement: old.placement,
            });
        }
    }
    state.shown = shown;
    ops.extend(retire);
    ops
}

/// Write `ops`; with `tmux`, each graphics command goes through tmux's
/// passthrough to the outer terminal.
fn write_kitty_ops(out: &mut dyn Write, ops: &[KittyOp], tmux: bool) -> io::Result<()> {
    let mut out = Passthrough { out, tmux };
    for op in ops {
        match op {
            KittyOp::Transmit { id, data } => write_kitty_transmit(&mut out, data, *id)?,
            KittyOp::Place {
                image,
                placement,
                rect,
            } => {
                // CUP is 1-based; the reserved rect is 0-based screen coordinates.
                write!(out.out, "\x1b[{};{}H", rect.y + 1, rect.x + 1)?;
                write_kitty_place(&mut out, *image, *placement, rect.width, rect.height)?;
            }
            // `format!` then one `write_all`: a `write!` would reach the
            // passthrough in pieces, and each piece would be wrapped alone.
            KittyOp::PlaceVirtual { image, cols, rows } => out.write_all(
                format!("\x1b_Ga=p,U=1,i={image},c={cols},r={rows},q=2{ST}").as_bytes(),
            )?,
            KittyOp::DeletePlacement { image, placement } => {
                out.write_all(format!("\x1b_Ga=d,d=i,i={image},p={placement},q=2{ST}").as_bytes())?
            }
            KittyOp::DeleteImage { id } => {
                out.write_all(format!("\x1b_Ga=d,d=I,i={id},q=2{ST}").as_bytes())?
            }
        }
    }
    Ok(())
}

/// A sink for complete graphics commands that, inside tmux, wraps each one in
/// the DCS passthrough (`ESC P tmux; … ESC \`, every inner `ESC` doubled).
///
/// Every `write_all` call must carry whole commands (never `write!`, which
/// writes in fragments) — the Kitty writers here
/// always end a call on a command's `ST` — because the wrapping is per call.
struct Passthrough<'a> {
    out: &'a mut dyn Write,
    tmux: bool,
}

impl Write for Passthrough<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if !self.tmux {
            return self.out.write_all(buf);
        }
        self.out.write_all(b"\x1bPtmux;")?;
        for part in buf.split_inclusive(|&b| b == 0x1b) {
            self.out.write_all(part)?;
            if part.last() == Some(&0x1b) {
                self.out.write_all(b"\x1b")?;
            }
        }
        self.out.write_all(b"\x1b\\")
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Kitty image ids are kept to 24 bits: that is what a placeholder cell's
/// foreground color carries without an extra diacritic.
const KITTY_ID_MAX: u32 = 0x00FF_FFFF;

static NEXT_KITTY_IMAGE_ID: AtomicU32 = AtomicU32::new(0);

/// A fresh Kitty image id, never 0.
///
/// Ids live in the terminal and are shared by every program drawing on that
/// screen, so the sequence starts at a per-process offset rather than at 1:
/// a second tuika process (nested, or one that died without cleaning up)
/// would otherwise overwrite this one's images.
fn next_kitty_image_id() -> u32 {
    fn step(id: u32) -> u32 {
        if id == 0 {
            std::process::id().wrapping_mul(0x9E37_79B1) % KITTY_ID_MAX + 1
        } else {
            id % KITTY_ID_MAX + 1
        }
    }
    let previous = NEXT_KITTY_IMAGE_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| Some(step(id)))
        .expect("the update closure always returns a value");
    step(previous)
}

/// The Kitty protocol's Unicode placeholder character.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The row/column diacritics of the Kitty Unicode-placeholder protocol: the
/// combining mark at index `n` names row or column `n`. Copied from the
/// protocol's `rowcolumn-diacritics.txt`.
#[rustfmt::skip]
const DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}',
    '\u{082D}', '\u{0951}', '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}',
    '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}',
    '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}',
    '\u{1DC5}', '\u{1DC6}', '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}',
    '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}', '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}',
    '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}', '\u{1DE0}', '\u{1DE1}',
    '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}',
    '\u{20E9}', '\u{20F0}', '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}',
    '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}', '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}',
    '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}', '\u{2DF1}', '\u{2DF2}',
    '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}',
    '\u{A6F0}', '\u{A6F1}', '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}',
    '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}', '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}',
    '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}', '\u{AAB3}', '\u{AAB7}',
    '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}', '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}',
    '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}',
    '\u{1D188}', '\u{1D189}', '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}',
    '\u{1D244}',
];

/// The placeholder cell symbol for (`row`, `col`) of an image, or `None` past
/// the 297 rows and columns the diacritics can name.
fn placeholder_symbol(row: u16, col: u16) -> Option<String> {
    let row = *DIACRITICS.get(usize::from(row))?;
    let col = *DIACRITICS.get(usize::from(col))?;
    Some([PLACEHOLDER, row, col].iter().collect())
}

/// Paint `rect`'s cells as placeholders for Kitty image `id`: each cell holds
/// the placeholder plus its row and column diacritics, in a foreground color
/// that spells the id. Cells outside the surface's clip are skipped, which is
/// what crops the picture to its visible part.
pub(crate) fn paint_placeholders(surface: &mut Surface, rect: Rect, id: u32, background: Color) {
    let [_, r, g, b] = id.to_be_bytes();
    let style = Style::default().fg(Color::Rgb(r, g, b)).bg(background);
    for row in 0..rect.height {
        for col in 0..rect.width {
            let (x, y) = (rect.x.saturating_add(col), rect.y.saturating_add(row));
            if !surface
                .area()
                .contains(crate::geometry::Position::new(x, y))
            {
                continue;
            }
            if let Some(symbol) = placeholder_symbol(row, col) {
                // Through `buffer_mut`, not a `Surface` cell setter: a second
                // caller of the shared grapheme setter de-inlines it from the
                // text paint hot path (the scroll iai benches catch it).
                let cell = &mut surface.buffer_mut()[(x, y)];
                cell.set_symbol(&symbol);
                cell.set_style(style);
            }
        }
    }
}

/// A shared collector of the images placed during a frame, and the emitter that
/// paints them after the frame is drawn.
///
/// Cheap to clone (a shared handle), the way [`RectProbe`](crate::probe::RectProbe)
/// is: a host holds one, hands clones to its [`Image`](crate::components::Image) views via
/// [`Image::in_layer`](crate::components::Image::in_layer), then after `terminal.draw()` calls [`emit`](Self::emit)
/// and [`clear`](Self::clear) for the next frame.
///
/// Under the Kitty protocol the layer also remembers what the terminal holds
/// between frames, so it sends each image once and writes nothing on a frame
/// where no image changed or moved. Keep one layer for the life of a screen,
/// and call [`invalidate`](Self::invalidate) whenever that screen is cleared
/// or scrolled behind its back. How Kitty images are positioned is the
/// layer's [`KittyPlacement`].
#[derive(Clone, Debug, Default)]
pub struct ImageLayer(Rc<RefCell<ImageLayerState>>);

impl ImageLayer {
    /// Create an empty layer, placing Kitty images [directly](KittyPlacement::Direct).
    pub fn new() -> Self {
        Self::default()
    }

    /// Choose how this layer positions Kitty-protocol images.
    /// [`Runner`](crate::Runner) sets [`KittyPlacement::detect`]'s answer.
    /// Change it between frames, not during one.
    pub fn set_kitty_placement(&self, placement: KittyPlacement) {
        self.0.borrow_mut().kitty_placement = placement;
    }

    /// How this layer positions Kitty-protocol images.
    pub fn kitty_placement(&self) -> KittyPlacement {
        self.0.borrow().kitty_placement
    }

    /// Record an image at its painted cell rect, to be painted with `support`.
    /// Zero-area rects are dropped — a clipped-away image has nothing to paint.
    ///
    /// Returns the Kitty image id when the image is to be shown by placeholder
    /// cells, which the caller then paints over `rect` with
    /// [`paint_placeholders`].
    ///
    /// Crate-internal: the only caller is [`Image`](crate::components::Image)'s
    /// `render`, which is the one place that knows a rect has been painted.
    pub(crate) fn record(&self, rect: Rect, data: ImageData, support: ImageSupport) -> Option<u32> {
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        let mut guard = self.0.borrow_mut();
        let state = &mut *guard;
        // `None` shouldn't record, but Kitty is the safe default encoding.
        let protocol = match support {
            ImageSupport::ITerm2 => Protocol::Cells(place_iterm2),
            ImageSupport::Sixel => Protocol::Cells(place_sixel),
            _ => {
                let kitty = state.kitty.get_or_insert_with(KittyEmitter::new);
                if state.kitty_placement.uses_placeholders() {
                    let grid = (rect.width, rect.height);
                    Protocol::KittyVirtual {
                        id: kitty.state.image_id(&data, Some(grid)),
                    }
                } else {
                    Protocol::Kitty {
                        id: kitty.state.image_id(&data, None),
                    }
                }
            }
        };
        state.placements.push(Placement {
            rect,
            data,
            protocol,
        });
        match protocol {
            Protocol::KittyVirtual { id } => Some(id),
            _ => None,
        }
    }

    /// Drop all recorded placements. Call once per frame, after [`emit`](Self::emit),
    /// so the next frame starts clean.
    pub fn clear(&self) {
        self.0.borrow_mut().placements.clear();
    }

    /// Forget what the terminal is believed to hold, so the next
    /// [`emit`](Self::emit) sends and places every image afresh.
    ///
    /// Call it after anything that may have erased or moved images behind the
    /// layer's back: a terminal resize, a full-screen clear, or output
    /// scrolled through the rows an image occupies. [`Runner`](crate::Runner)
    /// does this itself. Only the Kitty protocol keeps such state; iTerm2 and
    /// Sixel images are repainted every frame regardless.
    pub fn invalidate(&self) {
        if let Some(kitty) = &mut self.0.borrow_mut().kitty {
            kitty.state.stale = true;
        }
    }

    /// Whether any image was placed this frame.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().placements.is_empty()
    }

    /// Number of images placed this frame.
    pub fn len(&self) -> usize {
        self.0.borrow().placements.len()
    }

    /// Write what the terminal needs to show this frame's images to `out`.
    ///
    /// Call this after `terminal.draw()` has flushed the frame, against the same
    /// sink as the terminal backend. iTerm2 and Sixel images are written in
    /// full at their cell origin every time. Kitty images are transmitted once
    /// and then only placed, moved, or deleted as the frames differ, so a frame
    /// whose images all stayed put writes no bytes at all.
    ///
    /// Whatever is written is wrapped in a cursor save/restore (`ESC 7` /
    /// `ESC 8`), and each directly placed image is positioned with a CUP
    /// (`ESC [ row ; col H`, 1-based) before its escape, so the cursor model
    /// of the terminal renderer is left exactly as it was. Kitty placements
    /// additionally suppress protocol cursor movement, which could otherwise
    /// scroll at the last row.
    pub fn emit(&self, out: &mut impl Write) -> io::Result<()> {
        let mut guard = self.0.borrow_mut();
        let ImageLayerState {
            placements,
            kitty,
            kitty_placement,
        } = &mut *guard;
        let kitty_ops = match kitty {
            Some(kitty) => (kitty.plan)(placements, &mut kitty.state),
            None => Vec::new(),
        };
        let mut cells = placements.iter().filter_map(|p| match p.protocol {
            Protocol::Cells(encode) => Some((p, encode)),
            _ => None,
        });
        let first_cells = cells.next();
        if kitty_ops.is_empty() && first_cells.is_none() {
            return Ok(());
        }
        // Save the cursor once, restore once, so nothing between shifts it.
        out.write_all(b"\x1b7")?;
        for (p, encode) in first_cells.into_iter().chain(cells) {
            // CUP is 1-based; the reserved rect is 0-based screen coordinates.
            let (row, col) = (p.rect.y + 1, p.rect.x + 1);
            write!(out, "\x1b[{row};{col}H")?;
            encode(out, p)?;
        }
        if let Some(kitty) = kitty {
            let tmux = *kitty_placement == KittyPlacement::TmuxPlaceholders;
            (kitty.write)(out, &kitty_ops, tmux)?;
        }
        out.write_all(b"\x1b8")?;
        out.flush()
    }
}

/// Write `data` as a Kitty transmit-only command (`a=t`) storing raw RGBA
/// (`f=32`) with its pixel dimensions (`s`/`v`) under image id `i`.
///
/// The base64 payload is split into [`CHUNK`]-sized pieces with the `m`
/// continuation key, and control keys ride only on the first. `q=2`
/// suppresses the terminal's acknowledgement replies so they can't be read as
/// input. Each chunk is one `write_all`, so a [`Passthrough`] wraps it whole.
fn write_kitty_transmit(out: &mut impl Write, data: &ImageData, id: u32) -> io::Result<()> {
    // 3072 input bytes become exactly one 4096-byte base64 protocol chunk.
    const RAW_CHUNK: usize = CHUNK / 4 * 3;
    let chunks = data.rgba.len().div_ceil(RAW_CHUNK);
    let mut command = Vec::with_capacity(CHUNK + 64);
    for (i, raw) in data.rgba.chunks(RAW_CHUNK).enumerate() {
        // `m=1` on every chunk but the last signals "more data follows".
        let more = u8::from(i + 1 != chunks);
        command.clear();
        command.extend_from_slice(b"\x1b_G");
        if i == 0 {
            write!(
                command,
                "a=t,f=32,s={},v={},i={id},q=2,m={more}",
                data.pixel_width, data.pixel_height
            )?;
        } else {
            write!(command, "m={more}")?;
        }
        command.push(b';');
        write_base64(&mut command, raw)?;
        command.extend_from_slice(ST.as_bytes());
        out.write_all(&command)?;
    }
    Ok(())
}

/// Write a Kitty placement (`a=p`) of image `image` at the cursor, scaled into
/// `cols × rows` cells. Re-sending the same `p` moves that placement instead
/// of adding one. `C=1` keeps the cursor where it is.
fn write_kitty_place(
    out: &mut impl Write,
    image: u32,
    placement: u32,
    cols: u16,
    rows: u16,
) -> io::Result<()> {
    out.write_all(
        format!("\x1b_Ga=p,i={image},p={placement},c={cols},r={rows},C=1,q=2{ST}").as_bytes(),
    )
}

#[cfg(test)]
fn base64_encode(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    write_base64(&mut out, bytes).expect("writing to Vec cannot fail");
    String::from_utf8(out).expect("base64 is ASCII")
}

fn write_base64(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const RAW_CHUNK: usize = 3 * 1024;
    let mut encoded = [0; RAW_CHUNK / 3 * 4];
    for chunk in bytes.chunks(RAW_CHUNK) {
        let mut len = 0;
        for group in chunk.chunks(3) {
            let b0 = u32::from(group[0]);
            let b1 = u32::from(*group.get(1).unwrap_or(&0));
            let b2 = u32::from(*group.get(2).unwrap_or(&0));
            let bits = (b0 << 16) | (b1 << 8) | b2;
            encoded[len] = ALPHABET[(bits >> 18) as usize & 0x3f];
            encoded[len + 1] = ALPHABET[(bits >> 12) as usize & 0x3f];
            encoded[len + 2] = if group.len() > 1 {
                ALPHABET[(bits >> 6) as usize & 0x3f]
            } else {
                b'='
            };
            encoded[len + 3] = if group.len() > 2 {
                ALPHABET[bits as usize & 0x3f]
            } else {
                b'='
            };
            len += 4;
        }
        out.write_all(&encoded[..len])?;
    }
    Ok(())
}

/// Encode `data` as an iTerm2 inline-image escape displayed across `cols × rows`
/// cells.
///
/// Pure and allocation-only, like the other encoders here. iTerm2 wants a full image
/// *file* rather than raw RGBA, so the pixels are PNG-encoded first (see
/// [`png_rgba`]); `width`/`height` are given in cells, `preserveAspectRatio=0`
/// makes the image fill the reserved box, and `inline=1` displays it at the
/// cursor. The sequence is `ESC ] 1337 ; File = <args> : <base64> BEL`.
#[cfg(test)]
fn encode_iterm2(data: &ImageData, cols: u16, rows: u16) -> String {
    let mut out = Vec::new();
    write_iterm2(&mut out, data, cols, rows).expect("writing to Vec cannot fail");
    String::from_utf8(out).expect("graphics escapes and base64 are ASCII")
}

fn write_iterm2(out: &mut impl Write, data: &ImageData, cols: u16, rows: u16) -> io::Result<()> {
    let png = png_rgba(data.pixel_width, data.pixel_height, &data.rgba);
    write!(
        out,
        "\x1b]1337;File=inline=1;width={cols};height={rows};preserveAspectRatio=0;size={}:",
        png.len()
    )?;
    write_base64(out, &png)?;
    out.write_all(b"\x07")
}

/// Assumed terminal cell pixel size, used only to scale a Sixel image into its
/// reserved `cols × rows` cells: unlike Kitty (`c`/`r`) and iTerm2
/// (`width`/`height`), the Sixel protocol has no cell-based sizing — it paints at
/// the bitmap's pixel size — so tuika resamples to an assumed cell geometry.
const SIXEL_CELL_W: u32 = 10;
const SIXEL_CELL_H: u32 = 20;

/// Encode `data` as a Sixel bitmap scaled to fill `cols × rows` cells.
///
/// Pure and allocation-only, like the other encoders here. The RGBA is nearest-neighbor
/// resampled to `cols*SIXEL_CELL_W × rows*SIXEL_CELL_H` pixels (Sixel can't scale
/// to cells itself), quantized to a fixed 6×6×6 color cube, and emitted band by
/// band (6 rows each), one color pass per band with run-length encoding. The
/// sequence is `ESC P q "1;1;W;H <palette><data> ESC \`.
fn encode_sixel(data: &ImageData, cols: u16, rows: u16) -> String {
    let tw = (cols as u32 * SIXEL_CELL_W).max(1);
    let th = (rows as u32 * SIXEL_CELL_H).max(1);
    let (sw, sh) = (data.pixel_width.max(1), data.pixel_height.max(1));

    // Nearest-neighbor resample into a target grid of 6×6×6-cube palette indices.
    let mut idx = vec![0u8; (tw * th) as usize];
    for ty in 0..th {
        let sy = ty * sh / th;
        for tx in 0..tw {
            let sx = tx * sw / tw;
            let p = ((sy * sw + sx) * 4) as usize;
            let q = |c: u8| (c as u32 * 5 + 127) / 255; // 0..=5
            idx[(ty * tw + tx) as usize] =
                (q(data.rgba[p]) * 36 + q(data.rgba[p + 1]) * 6 + q(data.rgba[p + 2])) as u8;
        }
    }

    let mut out = String::new();
    out.push_str("\x1bPq"); // DCS, default params
    out.push_str(&format!("\"1;1;{tw};{th}")); // raster: 1:1 aspect, W×H pixels
    // Define the 216-color cube once (channels scaled to Sixel's 0..=100).
    for i in 0u32..216 {
        let (r, g, b) = (i / 36 % 6, i / 6 % 6, i % 6);
        out.push_str(&format!("#{};2;{};{};{}", i, r * 20, g * 20, b * 20));
    }

    let bands = th.div_ceil(6);
    for band in 0..bands {
        let y0 = band * 6;
        // Which palette colors appear anywhere in this 6-row band.
        let mut present = [false; 216];
        for p in 0..6 {
            let y = y0 + p;
            if y >= th {
                break;
            }
            for tx in 0..tw {
                present[idx[(y * tw + tx) as usize] as usize] = true;
            }
        }
        let colors: Vec<usize> = (0..216).filter(|&c| present[c]).collect();
        for (ci, &c) in colors.iter().enumerate() {
            out.push_str(&format!("#{c}"));
            // One sixel char per column: bit p set when row y0+p is this color.
            let (mut run, mut len) = (0u8, 0u32);
            for tx in 0..tw {
                let mut bits = 0u8;
                for p in 0..6 {
                    let y = y0 + p;
                    if y < th && idx[(y * tw + tx) as usize] as usize == c {
                        bits |= 1 << p;
                    }
                }
                if bits == run {
                    len += 1;
                } else {
                    sixel_run(&mut out, run, len);
                    run = bits;
                    len = 1;
                }
            }
            sixel_run(&mut out, run, len);
            // Overlay the next color on the same band (`$`), else advance a band.
            if ci + 1 < colors.len() {
                out.push('$');
            }
        }
        if band + 1 < bands {
            out.push('-');
        }
    }
    out.push_str("\x1b\\");
    out
}

/// Emit a run of `len` copies of sixel value `bits` (0..=63), run-length-encoded
/// with `!` for runs of three or more.
fn sixel_run(out: &mut String, bits: u8, len: u32) {
    if len == 0 {
        return;
    }
    let ch = (0x3f + bits) as char;
    if len >= 3 {
        out.push_str(&format!("!{len}"));
        out.push(ch);
    } else {
        for _ in 0..len {
            out.push(ch);
        }
    }
}

/// Encode `rgba` (`w × h`, 8-bit RGBA) as a PNG, using stored (uncompressed)
/// DEFLATE blocks. Trivial and exact — and tuika stays dependency-free — at the
/// cost of no compression, which is fine for the small images terminals inline.
/// Used by the iTerm2 protocol, which transmits an image file rather than raw
/// pixels.
fn png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row = (w * 4) as usize;
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for y in 0..h as usize {
        raw.push(0); // filter type 0 (none) per scanline
        raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
    }

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit, RGBA, deflate, no filter/interlace
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &zlib_stored(&raw));
    png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Append a length-tagged, CRC-checked PNG chunk.
fn png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32([tag.as_slice(), data]).to_be_bytes());
}

/// Wrap `data` in a zlib stream of DEFLATE stored blocks (BTYPE 00).
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // zlib header: deflate, 32K window, no preset dict
    let mut i = 0;
    loop {
        let end = (i + 0xffff).min(data.len());
        let block = &data[i..end];
        let last = end == data.len();
        out.push(u8::from(last)); // BFINAL bit, BTYPE=00
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
        i = end;
        if last {
            break;
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// CRC-32 (IEEE polynomial), computed table-free for the PNG chunk checksum.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc32<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &byte in part {
            crc = CRC32_TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
        }
    }
    !crc
}

/// Adler-32 checksum for the zlib stream trailer.
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is the largest block that cannot overflow either accumulator.
    for block in data.chunks(5552) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny solid RGBA image: `w × h` pixels, all the same color.
    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> ImageData {
        let buf: Vec<u8> = std::iter::repeat_n(rgba, (w * h) as usize)
            .flatten()
            .collect();
        ImageData::from_rgba(w, h, buf).expect("valid rgba")
    }

    #[test]
    fn from_rgba_validates_length() {
        assert!(ImageData::from_rgba(2, 2, vec![0u8; 16]).is_some());
        // Wrong length, zero dimensions.
        assert!(ImageData::from_rgba(2, 2, vec![0u8; 15]).is_none());
        assert!(ImageData::from_rgba(0, 2, vec![0u8; 0]).is_none());
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn png_checksums_match_known_vectors() {
        assert_eq!(crc32([b"123456789".as_slice()]), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    fn transmit(data: &ImageData, id: u32) -> String {
        let mut out = Vec::new();
        write_kitty_transmit(&mut out, data, id).expect("writing to Vec cannot fail");
        String::from_utf8(out).expect("graphics escapes and base64 are ASCII")
    }

    /// Emit one frame of `placements` into a fresh buffer, then clear the
    /// layer the way a host does between frames.
    fn frame(layer: &ImageLayer, placements: &[(Rect, &ImageData)]) -> String {
        for (rect, data) in placements {
            layer.record(*rect, (*data).clone(), ImageSupport::Kitty);
        }
        let mut out = Vec::new();
        layer.emit(&mut out).expect("emit");
        layer.clear();
        String::from_utf8(out).expect("graphics commands are ASCII")
    }

    /// The value of `key` in the first Kitty command that has it.
    fn kitty_key(out: &str, key: &str) -> u32 {
        out.split("\x1b_G")
            .flat_map(|command| command.split(['\x1b', ';']).next())
            .flat_map(|keys| keys.split(','))
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("no {key}= in {out:?}"))
    }

    #[test]
    fn kitty_transmit_single_chunk_shape() {
        let img = solid(1, 1, [1, 2, 3, 4]);
        let out = transmit(&img, 7);
        // APC open + transmit-only with pixel dims, the image id, response
        // suppression, single-chunk (m=0), then payload and ST.
        assert!(out.starts_with("\x1b_Ga=t,f=32,s=1,v=1,i=7,q=2,m=0;"));
        assert!(out.ends_with("\x1b\\"));
        // One RGBA pixel [1,2,3,4] base64-encodes to "AQIDBA==".
        assert!(out.contains(";AQIDBA==\x1b\\"));
        assert_eq!(out.matches("\x1b_G").count(), 1);
    }

    #[test]
    fn kitty_transmit_chunks_large_payloads() {
        // Enough pixels that the base64 payload exceeds one CHUNK and must split.
        let img = solid(64, 64, [9, 9, 9, 9]);
        let out = transmit(&img, 7);
        let commands = out.matches("\x1b_G").count();
        assert!(commands > 1, "large image should span multiple chunks");
        // First chunk carries the control keys and m=1 (more follows).
        assert!(out.starts_with("\x1b_Ga=t,f=32,s=64,v=64,i=7,q=2,m=1;"));
        // Continuation chunks carry only the m key.
        assert!(out.contains("\x1b_Gm=1;"));
        // The final chunk closes with m=0.
        assert!(out.contains("\x1b_Gm=0;"));
        // Every command is ST-terminated.
        assert_eq!(out.matches("\x1b\\").count(), commands);
        // Every pixel arrives exactly once.
        let payload: String = out
            .split("\x1b_G")
            .filter_map(|command| command.split_once(';'))
            .map(|(_, rest)| rest.trim_end_matches("\x1b\\"))
            .collect();
        assert_eq!(b64_decode(&payload).len(), 64 * 64 * 4);
    }

    #[test]
    fn kitty_place_keeps_the_cursor_and_names_the_placement() {
        let mut out = Vec::new();
        write_kitty_place(&mut out, 7, 2, 4, 3).expect("writing to Vec cannot fail");
        assert_eq!(
            String::from_utf8(out).expect("ASCII"),
            "\x1b_Ga=p,i=7,p=2,c=4,r=3,C=1,q=2\x1b\\"
        );
    }

    #[test]
    fn kitty_sends_an_image_once_and_then_writes_nothing() {
        let layer = ImageLayer::new();
        let img = solid(4, 4, [1, 2, 3, 255]);
        let rect = Rect::new(2, 1, 4, 2);

        let first = frame(&layer, &[(rect, &img)]);
        assert_eq!(first.matches("a=t,").count(), 1, "{first:?}");
        assert!(first.contains("\x1b[2;3H\x1b_Ga=p,"), "{first:?}");

        for _ in 0..3 {
            let again = frame(&layer, &[(rect, &img)]);
            assert!(again.is_empty(), "an unchanged frame wrote {again:?}");
        }
    }

    #[test]
    fn kitty_recognizes_equal_pixels_in_a_new_buffer() {
        // A chart rebuilds its ImageData every frame; equal bytes are the
        // same image to the terminal.
        let layer = ImageLayer::new();
        let rect = Rect::new(0, 0, 4, 2);
        frame(&layer, &[(rect, &solid(4, 4, [1, 2, 3, 255]))]);
        let again = frame(&layer, &[(rect, &solid(4, 4, [1, 2, 3, 255]))]);
        assert!(again.is_empty(), "{again:?}");
    }

    #[test]
    fn kitty_moves_an_image_without_resending_it() {
        let layer = ImageLayer::new();
        let img = solid(4, 4, [1, 2, 3, 255]);
        let first = frame(&layer, &[(Rect::new(0, 0, 8, 4), &img)]);
        let id = kitty_key(&first, "i");

        let moved = frame(&layer, &[(Rect::new(3, 5, 4, 2), &img)]);
        assert!(
            !moved.contains("a=t,"),
            "moved image was re-sent: {moved:?}"
        );
        assert!(!moved.contains("a=d,"), "a move needs no delete: {moved:?}");
        assert!(
            moved.contains(&format!("\x1b[6;4H\x1b_Ga=p,i={id},p=1,c=4,r=2,")),
            "{moved:?}"
        );
    }

    #[test]
    fn kitty_replaces_changed_pixels_and_then_retires_the_old_image() {
        let layer = ImageLayer::new();
        let rect = Rect::new(0, 0, 8, 4);
        let first = frame(&layer, &[(rect, &solid(1, 1, [1, 2, 3, 255]))]);
        let old = kitty_key(&first, "i");

        let out = frame(&layer, &[(rect, &solid(1, 1, [4, 5, 6, 255]))]);
        let new = kitty_key(&out, "i");
        assert_ne!(old, new);
        let place = out.find("a=p,").expect("new image placed");
        let delete = out
            .find(&format!("a=d,d=I,i={old},q=2"))
            .expect("old image deleted");
        assert!(
            place < delete,
            "retire only after the replacement is up: {out:?}"
        );
    }

    #[test]
    fn kitty_retires_an_image_that_disappeared() {
        let layer = ImageLayer::new();
        let first = frame(
            &layer,
            &[(Rect::new(0, 0, 8, 4), &solid(1, 1, [1, 2, 3, 255]))],
        );
        let id = kitty_key(&first, "i");
        let out = frame(&layer, &[]);
        assert!(out.contains(&format!("a=d,d=I,i={id},q=2")), "{out:?}");
        assert!(frame(&layer, &[]).is_empty(), "retired once");
    }

    #[test]
    fn kitty_places_one_image_twice_from_one_transmission() {
        let layer = ImageLayer::new();
        let img = solid(2, 2, [1, 2, 3, 255]);
        let a = Rect::new(0, 0, 2, 1);
        let b = Rect::new(0, 4, 2, 1);
        let first = frame(&layer, &[(a, &img), (b, &img)]);
        assert_eq!(first.matches("a=t,").count(), 1, "{first:?}");
        assert!(
            first.contains(",p=1,") && first.contains(",p=2,"),
            "{first:?}"
        );

        // Dropping the second copy deletes that placement, not the image.
        let id = kitty_key(&first, "i");
        let out = frame(&layer, &[(a, &img)]);
        assert_eq!(out, format!("\x1b7\x1b_Ga=d,d=i,i={id},p=2,q=2\x1b\\\x1b8"));
    }

    #[test]
    fn kitty_invalidate_resends_under_the_same_id() {
        let layer = ImageLayer::new();
        let img = solid(1, 1, [1, 2, 3, 255]);
        let rect = Rect::new(0, 0, 8, 4);
        let first = frame(&layer, &[(rect, &img)]);
        let id = kitty_key(&first, "i");

        layer.invalidate();
        let out = frame(&layer, &[(rect, &img)]);
        // Placeholder cells already painted this frame name the id, so it is
        // kept: whatever the terminal still holds goes first, then a resend.
        let delete = out.find(&format!("a=d,d=I,i={id},q=2")).expect("deleted");
        let send = out
            .find(&format!("a=t,f=32,s=1,v=1,i={id},"))
            .expect("resent");
        let place = out.find(&format!("a=p,i={id},p=1,")).expect("re-placed");
        assert!(delete < send && send < place, "{out:?}");
        assert!(frame(&layer, &[(rect, &img)]).is_empty());
    }

    /// One frame under `placement`, returning each record's placeholder id
    /// and the bytes emitted.
    fn virtual_frame(
        layer: &ImageLayer,
        placements: &[(Rect, &ImageData)],
    ) -> (Vec<Option<u32>>, String) {
        let ids = placements
            .iter()
            .map(|(rect, data)| layer.record(*rect, (*data).clone(), ImageSupport::Kitty))
            .collect();
        let mut out = Vec::new();
        layer.emit(&mut out).expect("emit");
        layer.clear();
        (ids, String::from_utf8(out).expect("ASCII"))
    }

    #[test]
    fn placeholders_send_once_and_create_one_virtual_placement() {
        let layer = ImageLayer::new();
        layer.set_kitty_placement(KittyPlacement::Placeholders);
        let img = solid(4, 4, [1, 2, 3, 255]);
        let rect = Rect::new(3, 2, 6, 3);

        let (ids, out) = virtual_frame(&layer, &[(rect, &img)]);
        let id = ids[0].expect("a placeholder id for the view to paint");
        assert!(
            out.contains(&format!("a=t,f=32,s=4,v=4,i={id},")),
            "{out:?}"
        );
        assert!(
            out.contains(&format!("\x1b_Ga=p,U=1,i={id},c=6,r=3,q=2\x1b\\")),
            "{out:?}"
        );
        assert!(!out.contains("\x1b["), "no cursor positioning: {out:?}");

        // Moving the view moves its cells, not the image: nothing to send.
        let (again, out) = virtual_frame(&layer, &[(Rect::new(0, 9, 6, 3), &img)]);
        assert_eq!(again, ids);
        assert!(out.is_empty(), "{out:?}");

        // Gone from the frame: deleted with its virtual placement.
        let (_, out) = virtual_frame(&layer, &[]);
        assert!(out.contains(&format!("a=d,d=I,i={id},q=2")), "{out:?}");
    }

    #[test]
    fn placeholders_give_each_size_its_own_id() {
        let layer = ImageLayer::new();
        layer.set_kitty_placement(KittyPlacement::Placeholders);
        let img = solid(4, 4, [1, 2, 3, 255]);
        let (ids, out) = virtual_frame(
            &layer,
            &[(Rect::new(0, 0, 4, 2), &img), (Rect::new(0, 4, 8, 4), &img)],
        );
        assert_ne!(ids[0], ids[1], "cells name only an image, so sizes differ");
        assert_eq!(out.matches("a=t,").count(), 2, "{out:?}");
        assert_eq!(out.matches("U=1,").count(), 2, "{out:?}");
    }

    #[test]
    fn placeholders_survive_invalidate_under_the_same_id() {
        let layer = ImageLayer::new();
        layer.set_kitty_placement(KittyPlacement::Placeholders);
        let img = solid(1, 1, [1, 2, 3, 255]);
        let rect = Rect::new(0, 0, 4, 2);
        let (ids, _) = virtual_frame(&layer, &[(rect, &img)]);
        layer.invalidate();
        let (again, out) = virtual_frame(&layer, &[(rect, &img)]);
        assert_eq!(again, ids);
        let id = ids[0].expect("placeholder id");
        assert!(out.contains(&format!("a=d,d=I,i={id},")), "{out:?}");
        assert!(
            out.contains(&format!("a=t,f=32,s=1,v=1,i={id},")),
            "{out:?}"
        );
        assert!(out.contains(&format!("a=p,U=1,i={id},")), "{out:?}");
    }

    #[test]
    fn tmux_placeholders_wrap_every_command_in_passthrough() {
        let layer = ImageLayer::new();
        layer.set_kitty_placement(KittyPlacement::TmuxPlaceholders);
        let img = solid(64, 64, [9, 9, 9, 9]);
        let (ids, out) = virtual_frame(&layer, &[(Rect::new(0, 0, 4, 2), &img)]);
        let id = ids[0].expect("placeholder id");

        let body = out
            .strip_prefix("\x1b7")
            .and_then(|s| s.strip_suffix("\x1b8"))
            .expect("bracketed by save/restore");
        let wrapped: Vec<&str> = body.split_inclusive("\x1b\x1b\\\x1b\\").collect();
        assert!(
            wrapped.len() > 2,
            "several transmit chunks plus the placement"
        );
        for command in &wrapped {
            let inner = command
                .strip_prefix("\x1bPtmux;")
                .and_then(|s| s.strip_suffix("\x1b\\"))
                .unwrap_or_else(|| panic!("not a passthrough: {command:?}"));
            // Every inner ESC is doubled: undoubling yields one APC command.
            let apc = inner.replace("\x1b\x1b", "\x1b");
            assert!(
                apc.starts_with("\x1b_G") && apc.ends_with("\x1b\\"),
                "{apc:?}"
            );
            assert_eq!(apc.matches('\x1b').count(), 2, "{apc:?}");
        }
        assert!(
            wrapped
                .last()
                .expect("commands")
                .contains(&format!("a=p,U=1,i={id},c=4,r=2,q=2"))
        );
    }

    #[test]
    fn placeholder_cells_spell_the_id_row_and_column() {
        use crate::buffer::Buffer;
        let mut buffer = Buffer::empty(Rect::new(0, 0, 6, 4));
        // Only the bottom-right 3×2 of a 4×3 image is visible.
        let mut surface = Surface::new(&mut buffer, Rect::new(2, 2, 4, 2));
        paint_placeholders(
            &mut surface,
            Rect::new(1, 1, 4, 3),
            0x12_34_56,
            Color::Black,
        );

        assert_eq!(buffer[(0, 0)].symbol(), " ", "outside the clip");
        assert_eq!(buffer[(1, 1)].symbol(), " ", "clipped away");
        // Screen (2,2) is image row 1, column 1.
        let cell = &buffer[(2, 2)];
        let chars: Vec<char> = cell.symbol().chars().collect();
        assert_eq!(chars, [PLACEHOLDER, DIACRITICS[1], DIACRITICS[1]]);
        assert_eq!(cell.fg, Color::Rgb(0x12, 0x34, 0x56));
        // Screen (4,3) is image row 2, column 3.
        let chars: Vec<char> = buffer[(4, 3)].symbol().chars().collect();
        assert_eq!(chars, [PLACEHOLDER, DIACRITICS[2], DIACRITICS[3]]);
        assert_eq!(crate::width::str_cols(buffer[(4, 3)].symbol()), 1);
    }

    #[test]
    fn placeholder_symbols_stop_at_the_diacritic_table() {
        assert!(placeholder_symbol(296, 296).is_some());
        assert!(placeholder_symbol(297, 0).is_none());
        assert!(placeholder_symbol(0, 297).is_none());
        assert!(
            DIACRITICS.windows(2).all(|w| w[0] < w[1]),
            "sorted, distinct"
        );
        assert_eq!(DIACRITICS[0], '\u{305}');
        assert_eq!(DIACRITICS[296], '\u{1D244}');
    }

    #[test]
    fn kitty_placement_detection() {
        use KittyPlacement::{Direct, Placeholders, TmuxPlaceholders};
        let outside = |term, program, window, ghostty| {
            KittyPlacement::detect_from(term, program, window, ghostty, None, None, None)
        };
        assert_eq!(
            outside(Some("xterm-kitty"), None, Some("1"), None),
            Placeholders
        );
        assert_eq!(
            outside(None, Some("ghostty"), None, Some("/x")),
            Placeholders
        );
        // WezTerm speaks the Kitty protocol without placeholders.
        assert_eq!(outside(None, Some("WezTerm"), None, None), Direct);
        assert_eq!(outside(Some("xterm-256color"), None, None, None), Direct);

        // Inside tmux: only with passthrough allowed and 24-bit color.
        let inside = |window, passthrough, features| {
            KittyPlacement::detect_from(
                Some("tmux-256color"),
                Some("tmux"),
                window,
                None,
                Some("/tmp/tmux-0/default,1,0"),
                passthrough,
                features,
            )
        };
        let rgb = Some("256,RGB,title,usstyle\n");
        assert_eq!(inside(Some("1"), Some("on\n"), rgb), TmuxPlaceholders);
        assert_eq!(inside(Some("1"), Some("all"), rgb), TmuxPlaceholders);
        assert_eq!(inside(Some("1"), Some("off"), rgb), Direct);
        assert_eq!(inside(Some("1"), None, rgb), Direct);
        assert_eq!(inside(Some("1"), Some("on"), Some("256,title")), Direct);
        assert_eq!(inside(None, Some("on"), rgb), Direct);
    }

    #[test]
    fn kitty_image_ids_fit_a_placeholder_color_and_skip_zero() {
        for _ in 0..1000 {
            let id = next_kitty_image_id();
            assert!((1..=KITTY_ID_MAX).contains(&id), "{id}");
        }
    }

    #[test]
    fn cell_protocols_repaint_every_frame() {
        let layer = ImageLayer::new();
        for _ in 0..2 {
            layer.record(
                Rect::new(0, 0, 4, 2),
                solid(1, 1, [1, 2, 3, 4]),
                ImageSupport::ITerm2,
            );
            let mut out = Vec::new();
            layer.emit(&mut out).expect("emit");
            layer.clear();
            assert_eq!(
                String::from_utf8(out)
                    .expect("ASCII")
                    .matches("\x1b]1337;File=")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn detect_recognizes_kitty_signals() {
        let kitty = ImageSupport::Kitty;
        let none = ImageSupport::None;
        // Positive signals.
        assert_eq!(
            ImageSupport::detect_from(Some("xterm-kitty"), None, None, None),
            kitty
        );
        assert_eq!(
            ImageSupport::detect_from(Some("xterm-256color"), None, Some("1"), None),
            kitty
        );
        assert_eq!(
            ImageSupport::detect_from(None, Some("ghostty"), None, None),
            kitty
        );
        assert_eq!(
            ImageSupport::detect_from(None, Some("WezTerm"), None, None),
            kitty
        );
        assert_eq!(
            ImageSupport::detect_from(None, None, None, Some("/x")),
            kitty
        );
        // Nothing matches, and empty markers don't count.
        assert_eq!(
            ImageSupport::detect_from(Some("xterm-256color"), Some("Apple_Terminal"), None, None),
            none
        );
        assert_eq!(
            ImageSupport::detect_from(None, None, Some(""), Some("")),
            none
        );
    }

    #[test]
    fn emit_positions_each_image_and_brackets_with_cursor_save_restore() {
        let layer = ImageLayer::new();
        let k = ImageSupport::Kitty;
        layer.record(Rect::new(2, 1, 4, 2), solid(1, 1, [1, 2, 3, 4]), k);
        layer.record(Rect::new(0, 5, 3, 3), solid(1, 1, [5, 6, 7, 8]), k);
        let mut out: Vec<u8> = Vec::new();
        layer.emit(&mut out).expect("emit");
        let s = String::from_utf8(out).expect("utf8");
        // Bracketed by a single save / restore.
        assert!(s.starts_with("\x1b7"));
        assert!(s.ends_with("\x1b8"));
        // CUP is 1-based: rect (2,1) → row 2, col 3; rect (0,5) → row 6, col 1.
        assert!(s.contains("\x1b[2;3H\x1b_Ga=p,"));
        assert!(s.contains("\x1b[6;1H\x1b_Ga=p,"));
        assert_eq!(s.matches("a=p,").count(), 2, "one placement per image");
    }

    #[test]
    fn emit_dispatches_the_recorded_protocol() {
        let layer = ImageLayer::new();
        layer.record(
            Rect::new(0, 0, 4, 2),
            solid(1, 1, [1, 2, 3, 4]),
            ImageSupport::Kitty,
        );
        layer.record(
            Rect::new(0, 3, 4, 2),
            solid(1, 1, [5, 6, 7, 8]),
            ImageSupport::ITerm2,
        );
        let mut out: Vec<u8> = Vec::new();
        layer.emit(&mut out).expect("emit");
        let s = String::from_utf8(out).expect("utf8");
        // Each image is emitted with its own protocol's escape.
        assert_eq!(s.matches("a=p,").count(), 1, "one Kitty placement");
        assert_eq!(
            s.matches("\x1b]1337;File=").count(),
            1,
            "one iTerm2 command"
        );
    }

    #[test]
    fn emit_is_a_noop_when_empty() {
        let layer = ImageLayer::new();
        let mut out: Vec<u8> = Vec::new();
        layer.emit(&mut out).expect("emit");
        assert!(
            out.is_empty(),
            "no images → no bytes, no stray cursor moves"
        );
    }

    #[test]
    fn clear_resets_between_frames() {
        let layer = ImageLayer::new();
        layer.record(
            Rect::new(0, 0, 2, 2),
            solid(1, 1, [0, 0, 0, 0]),
            ImageSupport::Kitty,
        );
        assert_eq!(layer.len(), 1);
        layer.clear();
        assert!(layer.is_empty());
    }

    #[test]
    fn zero_area_placements_are_dropped() {
        let layer = ImageLayer::new();
        let k = ImageSupport::Kitty;
        layer.record(Rect::new(0, 0, 0, 3), solid(1, 1, [0, 0, 0, 0]), k);
        layer.record(Rect::new(0, 0, 3, 0), solid(1, 1, [0, 0, 0, 0]), k);
        assert!(
            layer.is_empty(),
            "clipped-away images have nothing to paint"
        );
    }

    #[test]
    fn encode_iterm2_wraps_a_png_file() {
        let img = solid(2, 2, [10, 20, 30, 255]);
        let out = encode_iterm2(&img, 8, 4);
        // iTerm2 File sequence with cell dims and a byte size, BEL-terminated.
        assert!(
            out.starts_with("\x1b]1337;File=inline=1;width=8;height=4;preserveAspectRatio=0;size=")
        );
        assert!(out.ends_with('\x07'));
        // The payload after the colon base64-decodes to a PNG (signature bytes).
        let payload = out
            .trim_end_matches('\x07')
            .rsplit(':')
            .next()
            .expect("payload");
        let decoded = b64_decode(payload);
        assert_eq!(
            &decoded[..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );
        // The declared size matches the actual PNG length.
        let size: usize = out
            .split("size=")
            .nth(1)
            .and_then(|s| s.split(':').next())
            .and_then(|n| n.parse().ok())
            .expect("size field");
        assert_eq!(size, decoded.len());
    }

    #[test]
    fn png_rgba_is_well_formed() {
        let img = solid(3, 2, [1, 2, 3, 4]);
        let png = png_rgba(img.pixel_width, img.pixel_height, &img.rgba);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        // IHDR carries the dimensions; IDAT and IEND are present.
        let s = String::from_utf8_lossy(&png);
        assert!(s.contains("IHDR") && s.contains("IDAT") && s.contains("IEND"));
    }

    #[test]
    fn encode_sixel_has_dcs_frame_palette_and_data() {
        let img = solid(2, 2, [255, 0, 0, 255]); // pure red
        let out = encode_sixel(&img, 1, 1);
        // DCS intro + `q`, raster attributes sized to cols*10 × rows*20 pixels.
        assert!(
            out.starts_with("\x1bPq\"1;1;10;20"),
            "intro/raster: {:?}",
            &out[..24]
        );
        assert!(out.ends_with("\x1b\\"), "ST terminated");
        // Pure red quantizes to cube index r=5,g=0,b=0 → 180, defined as RGB 100;0;0.
        assert!(out.contains("#180;2;100;0;0"), "red register defined");
        // The band data selects that register and run-length-encodes a full column
        // (all six rows set → value 63 → '~').
        assert!(out.contains("#180"), "red register selected in data");
        assert!(
            out.contains("!"),
            "run-length encoding used for the solid fill"
        );
        assert!(
            out.contains('~'),
            "a fully-set sixel column (0x3f+63) present"
        );
    }

    #[test]
    fn encode_sixel_bytes_stay_in_range() {
        // Every sixel data byte must be printable in the sixel range or a control
        // (#, !, $, -, digits, ;, ", ESC, P, q, backslash). Assert no stray bytes.
        let img = solid(3, 2, [0, 128, 255, 255]);
        let out = encode_sixel(&img, 2, 1);
        for b in out.bytes() {
            let ok = b == 0x1b
                || b == b'P'
                || b == b'q'
                || b == b'\\'
                || b == b'"'
                || b == b'#'
                || b == b'!'
                || b == b'$'
                || b == b'-'
                || b == b';'
                || b.is_ascii_digit()
                || (0x3f..=0x7e).contains(&b);
            assert!(ok, "unexpected sixel byte {b:#x}");
        }
    }

    #[test]
    fn detect_recognizes_sixel_terminals() {
        assert_eq!(
            ImageSupport::detect_from(Some("foot"), None, None, None),
            ImageSupport::Sixel
        );
        assert_eq!(
            ImageSupport::detect_from(Some("xterm-mlterm"), None, None, None),
            ImageSupport::Sixel
        );
    }

    #[test]
    fn emit_dispatches_sixel() {
        let layer = ImageLayer::new();
        layer.record(
            Rect::new(0, 0, 2, 1),
            solid(1, 1, [1, 2, 3, 255]),
            ImageSupport::Sixel,
        );
        let mut out: Vec<u8> = Vec::new();
        layer.emit(&mut out).expect("emit");
        let s = String::from_utf8(out).expect("utf8");
        assert!(s.contains("\x1bPq"), "sixel DCS emitted: {s:?}");
    }

    #[test]
    fn detect_recognizes_iterm2_and_prefers_kitty() {
        // iTerm2 advertises itself via TERM_PROGRAM.
        assert_eq!(
            ImageSupport::detect_from(Some("xterm-256color"), Some("iTerm.app"), None, None),
            ImageSupport::ITerm2
        );
        // WezTerm speaks both; Kitty wins (raw RGBA, no PNG encode).
        assert_eq!(
            ImageSupport::detect_from(None, Some("WezTerm"), None, None),
            ImageSupport::Kitty
        );
    }

    /// Minimal standard-base64 decoder for the iTerm2 round-trip test.
    fn b64_decode(s: &str) -> Vec<u8> {
        fn val(c: u8) -> Option<u32> {
            match c {
                b'A'..=b'Z' => Some((c - b'A') as u32),
                b'a'..=b'z' => Some((c - b'a' + 26) as u32),
                b'0'..=b'9' => Some((c - b'0' + 52) as u32),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        }
        let mut acc = 0u32;
        let mut bits = 0;
        let mut out = Vec::new();
        for &c in s.as_bytes() {
            let Some(v) = val(c) else { continue }; // skip '=' padding
            acc = (acc << 6) | v;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }
}
