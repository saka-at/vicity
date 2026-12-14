//! Panels the layer draws over the frame it presents: the settings menu
//! (`vicity_hle::settings`) in the middle, the performance panel ([`perf`])
//! in the top left corner, and the shaders' progress (`crate::pipeline`) and
//! the screenshot note in the middle of the top, each shown and hidden on its
//! own. The menu is a grid of text ([`Panel`]); the others are cards in the
//! launcher's look ([`card`]).
//! Drawn on the host side, at the output size, after the title's frame is
//! copied into the swap chain's buffer.
//!
//! A panel is opaque (a card's rounded corners are left out). It is drawn
//! into pixels on the processor once per change of its content, by a thread
//! of its own (`copy::drawer`), into an upload buffer of its own; each
//! present while it shows copies that buffer into the back buffer
//! (`CopyTextureRegion`), on either path a picture reaches the swap chain
//! by (`Host::present`, and frame generation's own presents), and does
//! nothing more. With none shown, the present reads one flag and nothing
//! else is done; nothing runs on the recording threads.

pub(crate) mod adlx;
pub(crate) mod card;
mod font;
pub mod perf;
mod gpuload;
pub(crate) mod threads;

/// Finish hardware sampling before a normal engine exit.
pub fn finish_sampling() {
    threads::stop();
}

pub(crate) use font::Weight as FontWeight;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands.
    Value,
    /// A value fixed elsewhere (by the environment).
    Fixed,
    /// "Takes effect at once".
    Now,
    /// "Takes effect at the next start".
    Later,
    /// A colour of its own (the performance panel's memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row.
    Title,
    /// The row the cursor is on.
    Selected,
    /// A thin row with a line across.
    Rule,
    /// A bar graph across the row, oldest bar first, the newest against
    /// the right margin: each bar's height (255 the row's) and colour.
    /// Its spans are not drawn.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the
    /// size (each of its characters takes two columns); the other spans
    /// stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a
    /// pixel below the row's top: a dim track, the parts laid on it from
    /// the left (each's length in 65,535ths of the track, and its colour),
    /// and a light mark across the row's height at `mark` (the same
    /// scale). The row is three pixels higher than the bar. Its spans are
    /// not drawn.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A panel: rows of spans on a grid `columns` characters wide (what is
/// past the edge is cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a panel of its own: the middle
/// of the output (the menu's, [`show`]), its top left corner
/// ([`show_in_corner`]) and the middle of its top ([`show_at_top`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
}

const PLACES: [Place; 3] = [Place::Middle, Place::Corner, Place::Top];

/// What a place shows: a grid of text, or a card.
#[derive(Debug, Clone, PartialEq)]
enum Content {
    Grid(Panel),
    Card(card::Card),
}

/// A place's panel: whether it shows, and the panel with its number (one
/// more at each show, over all places); the newest number, and the number it
/// was shown again from after it was hidden (a picture drawn before that is
/// not copied: it would flash the panel shown before).
struct Slot {
    shown: AtomicBool,
    panel: Mutex<Option<(u64, Content)>>,
    newest: AtomicU64,
    since: AtomicU64,
}

static SLOTS: [Slot; 3] = [const {
    Slot { shown: AtomicBool::new(false), panel: Mutex::new(None), newest: AtomicU64::new(0), since: AtomicU64::new(0) }
}; 3];
/// Whether any panel shows: the one thing the present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Held while a place's flag and [`SHOWN`] change together, so that one
/// place hiding does not clear [`SHOWN`] while the other is being shown.
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

fn put(place: Place, content: Content) -> u64 {
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.panel.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, content));
    {
        let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.shown.load(Ordering::Acquire) {
            slot.since.store(number, Ordering::Release);
        }
        slot.newest.store(number, Ordering::Release);
        slot.shown.store(true, Ordering::Release);
        SHOWN.store(true, Ordering::Release);
    }
    copy::wake();
    number
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows `panel` in the middle from the next present on, in place of the
/// one shown there.
pub fn show(panel: Panel) {
    put(Place::Middle, Content::Grid(panel));
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// Shows `card` in the top left corner from the next present on, in place
/// of the one shown there.
pub(crate) fn show_card_in_corner(card: card::Card) {
    put(Place::Corner, Content::Card(card));
}

/// Shows no panel in the corner from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Shows `card` in the middle of the top from the next present on, in place
/// of the one shown there; returns its panel number, so that the caller can
/// later hide only this one ([`hide_top_if`]).
pub(crate) fn show_card_at_top(card: card::Card) -> u64 {
    put(Place::Top, Content::Card(card))
}

/// Shows no panel at the top from the next present on.
pub(crate) fn hide_top() {
    take_away(Place::Top);
}

/// Shows no panel at the top from the next present on, only if the panel
/// currently stored there is still the one numbered `number`.
pub(crate) fn hide_top_if(number: u64) {
    let slot = &SLOTS[Place::Top as usize];
    let panel = slot.panel.lock().unwrap_or_else(|e| e.into_inner());
    if panel.as_ref().is_some_and(|(n, _)| *n == number) {
        take_away(Place::Top);
    }
}

/// Whether a panel is to be drawn.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// A cell of the grid before scaling: the smoothed glyph (10 x 18) and a
/// pixel of space on either side and below it.
const CELL_W: u32 = 12;
const GLYPH_H: u32 = 18;
/// Rows' heights before scaling, and the panel's margin.
const ROW_H: u32 = 26;
const TITLE_H: u32 = 34;
const RULE_H: u32 = 12;
const MARGIN: u32 = 20;

/// How a panel is drawn: the scale of its pixels, and its spacing before
/// scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    /// Pixels of the picture for one before scaling; need not be whole.
    scale: f32,
    /// Around the rows, and between the panel's sides and its text.
    margin: u32,
    /// A plain row's height.
    row: u32,
    /// A line around the panel.
    border: bool,
}

impl Look {
    /// The settings menu's, at a whole scale.
    fn menu(scale: u32) -> Look {
        Look { scale: scale as f32, margin: MARGIN, row: ROW_H, border: true }
    }

    /// A grid panel's away from the middle: closer set, with no line around it.
    fn corner(scale: f32) -> Look {
        Look { scale, margin: 12, row: 22, border: false }
    }

    /// A length before scaling, in the picture's pixels.
    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

/// The menu shares the HUD skin, with separate colours for editable values and changes deferred to the next start.
fn tone(tone: Tone) -> [u8; 3] {
    let t = card::theme();
    match tone {
        Tone::Heading => t.accent_text,
        Tone::Text => t.ink,
        Tone::Dim => t.dim,
        Tone::Value => t.sub,
        Tone::Fixed => t.text_in([152, 192, 230]),
        Tone::Now => t.good,
        Tone::Later => t.warn,
        Tone::Rgb(colour) => colour,
    }
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => TITLE_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected => look.row,
    }
}

/// Where the first row starts before scaling: a title row against the
/// border, any other a margin below it.
fn top(panel: &Panel, look: &Look) -> u32 {
    if panel.rows.first().is_some_and(|r| r.band == Band::Title) { 1 } else { look.margin }
}

/// The panel's size in pixels before scaling.
fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    let width = 2 * look.margin + u32::from(panel.columns) * CELL_W;
    let height = top(panel, look) + look.margin + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// The largest whole scale at which the menu's panel fits the output, from
/// one for each 1080 rows of it; 0 if it does not fit at 1.
fn scale(panel: &Panel, width: u32, height: u32) -> u32 {
    let (w, h) = size(panel, &Look::menu(1));
    let mut s = (height / 1080).max(1);
    while s > 0 && (w * s > width || h * s > height) {
        s -= 1;
    }
    s
}

/// A panel drawn: `width` x `height` pixels, RGB, rows top to bottom, and
/// the boxes of it to copy (left, top, right, bottom; none: all of it).
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 3]>,
    pub(crate) boxes: Vec<[u32; 4]>,
}

/// Draws `panel` as `look` has it. An edge is its place before scaling
/// times the look's scale, rounded to a pixel. A glyph's pixels are laid
/// over the picture by how much of each of the picture's they cover, so
/// text keeps its shape at a scale that is not whole; at a whole scale
/// every pixel is covered wholly or not at all.
fn raster(panel: &Panel, look: Look) -> Picture {
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v);
    let (width, height) = (px(w).max(1), px(h).max(1));
    let one = px(1).max(1);
    let t = card::theme();
    let mut pixels = vec![t.plate; (width * height) as usize];
    let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, colour: [u8; 3]| {
        let (x0, x1) = (x0.min(width), x1.min(width));
        for y in y0..y1.min(height) {
            let row = (y * width) as usize;
            if x0 < x1 {
                pixels[row + x0 as usize..row + x1 as usize].fill(colour);
            }
        }
    };
    if look.border {
        fill(0, 0, width, one, t.edge);
        fill(0, height - one, width, height, t.edge);
        fill(0, 0, one, height, t.edge);
        fill(width - one, 0, width, height, t.edge);
    }
    let mut y = top(panel, &look);
    // Text, drawn once the bands are down: column, top before scaling, the
    // glyphs' size (1, or 2 for a head row's first span), text, colour.
    let mut texts: Vec<(u32, u32, u32, &str, [u8; 3])> = Vec::new();
    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y), px(y + rh));
        match &row.band {
            Band::Title => {
                fill(one, y0, width - one, y1, card::mix(t.plate, t.ink, 0.045));
                for tab in row.spans.iter().filter(|span| span.tone == Tone::Value) {
                    let left = look.margin + u32::from(tab.column) * CELL_W;
                    let len = vicity_core::i18n::display_width(&tab.text) as u32 * CELL_W;
                    fill(px(left), y1.saturating_sub(2 * one), px(left + len), y1, t.accent_text);
                }
            }
            Band::Selected => {
                let x = px(look.margin / 2);
                fill(x, y0, width - x, y1, card::mix(t.plate, t.accent_text, 0.10));
                fill(x, y0, x + 3 * one, y1, t.accent_text);
            }
            Band::Rule => {
                let line = px(y + rh / 2);
                fill(px(look.margin), line, width - px(look.margin), line + one, t.edge);
            }
            Band::Bars(bars) => {
                // A baseline, and the bars standing on it in slots of three
                // (two of bar, one of gap) before scaling.
                let (left, right) = (look.margin, w - look.margin);
                let base = y + rh - 1;
                fill(px(left), px(base), px(right), y1, t.track);
                let shown = bars.len().min(((right - left) / 3) as usize);
                let mut x = right - shown as u32 * 3;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    fill(px(x), px(base - bar), px(x + 2), px(base), tone(tone_of));
                    x += 3;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(look.margin), px(w - look.margin));
                let (top, bottom) = (px(y + 1), px(y + 1 + u32::from(*thick)));
                let bottom = bottom.max(top + 1);
                fill(left, top, right, bottom, t.track);
                let along = |at: u64| left + (at * u64::from(right - left) / u64::from(u16::MAX)) as u32;
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    fill(along(at), top, along(next), bottom, colour);
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right - one);
                    fill(x, y0, x + one, y1, t.ink);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }
        // Glyphs sit in the middle of their row. In a head row the first
        // span's are twice the size and the others stand on its baseline (a
        // glyph's is 14 of its 18 rows down).
        let head = row.band == Band::Head;
        let first = y + rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
        for (n, span) in row.spans.iter().enumerate() {
            let (big, at) = match (head, n) {
                (true, 0) => (2, first),
                (true, _) => (1, first + 14),
                (false, _) => (1, first),
            };
            texts.push((u32::from(span.column), at, big, span.text.as_str(), tone(span.tone)));
        }
        y += rh;
    }
    let is_zh_tw = vicity_core::i18n::language() == "zh-TW";
    for (column, top, big, text, colour) in texts {
        let mut col = column;
        for c in text.chars() {
            let cw = vicity_core::i18n::char_width(c) as u32 * big;
            if col + cw > u32::from(panel.columns) {
                break;
            }
            if c == ' ' {
                col += cw;
                continue;
            }
            if c.is_ascii() {
                let left = look.margin + col * CELL_W + big;
                // The picture's pixels for one of the glyph's: the glyph's coverage depends on the character
                // and this alone (its corner is a whole pixel), so it is worked out once and kept.
                let k = look.scale * big as f32;
                let (x0, y0) = (px(left), px(top));
                let x1 = px(left + 2 * font::WIDTH as u32 * big).min(width);
                let y1 = px(top + GLYPH_H * big).min(height);
                let shape = glyph_cover(c, k);
                for y in y0..y1 {
                    for x in x0..x1 {
                        let cover = shape.at((x - x0) as usize, (y - y0) as usize);
                        if cover > 0.0 {
                            let at = (y * width + x) as usize;
                            let under = pixels[at];
                            pixels[at] = std::array::from_fn(|n| {
                                (f32::from(under[n]) + (f32::from(colour[n]) - f32::from(under[n])) * cover).round() as u8
                            });
                        }
                    }
                }
            } else {
                let left = look.margin + col * CELL_W;
                let (x0, y0) = (px(left), px(top));
                let cell_w_px = px(cw * CELL_W).max(1);
                let cell_h_px = px(GLYPH_H * big).max(1);
                if let Some(mask) = font::rasterize_unicode(c, cell_w_px, cell_h_px, is_zh_tw) {
                    let x1 = (x0 + cell_w_px).min(width);
                    let y1 = (y0 + cell_h_px).min(height);
                    for y in y0..y1 {
                        let my = (y - y0) as usize;
                        for x in x0..x1 {
                            let mx = (x - x0) as usize;
                            let alpha = mask[my * cell_w_px as usize + mx];
                            if alpha > 0 {
                                let cover = f32::from(alpha) / 255.0;
                                let at = (y * width + x) as usize;
                                let under = pixels[at];
                                pixels[at] = std::array::from_fn(|n| {
                                    (f32::from(under[n]) + (f32::from(colour[n]) - f32::from(under[n])) * cover).round()
                                        as u8
                                });
                            }
                        }
                    }
                }
            }
            col += cw;
        }
    }
    Picture {
        width,
        height,
        pixels,
        boxes: Vec::new(),
    }
}

/// A glyph's coverage of the picture's pixels at one scale ([`glyph_cover`]), row by row.
struct Cover {
    width: usize,
    cells: Vec<f32>,
}

impl Cover {
    fn at(&self, x: usize, y: usize) -> f32 {
        if x >= self.width { 0.0 } else { self.cells.get(y * self.width + x).copied().unwrap_or(0.0) }
    }
}

/// The coverage of ASCII `c`'s smoothed glyph over the pixels from its corner, `k` picture pixels to one of
/// the glyph's, kept per character and scale: the same sums the drawing made per pixel before.
fn glyph_cover(c: char, k: f32) -> std::sync::Arc<Cover> {
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock};
    static SHAPES: OnceLock<Mutex<HashMap<(char, u32), Arc<Cover>>>> = OnceLock::new();
    let shapes = SHAPES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = shapes.lock().unwrap_or_else(|e| e.into_inner()).get(&(c, k.to_bits())) {
        return hit.clone();
    }
    let glyph = font::glyph(c);
    let width = (glyph[0].len() as f32 * k).ceil() as usize + 1;
    let height = (glyph.len() as f32 * k).ceil() as usize + 1;
    let mut cells = vec![0.0f32; width * height];
    for y in 0..height {
        let (v0, v1) = (y as f32 / k, (y + 1) as f32 / k);
        for x in 0..width {
            let (u0, u1) = (x as f32 / k, (x + 1) as f32 / k);
            let mut cover = 0.0f32;
            for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                    if glyph[gy][gx] {
                        cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                    }
                }
            }
            cells[y * width + x] = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
        }
    }
    let shape = Arc::new(Cover { width, cells });
    shapes.lock().unwrap_or_else(|e| e.into_inner()).insert((c, k.to_bits()), shape.clone());
    shape
}

/// How a back buffer's texel is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Texel {
    Rgba8,
    Bgra8,
    Rgb10a2,
    /// Ten bits a channel, PQ on Rec.2020, for an HDR10 back buffer: display
    /// values are placed at paper white.
    Rgb10a2Pq,
    /// Four half floats; the colours are made linear.
    Rgba16f,
}

impl Texel {
    pub(crate) fn bytes(self) -> usize {
        if self == Texel::Rgba16f { 8 } else { 4 }
    }
}

/// An f32 in [0, 1] as an IEEE half (normal values and zero only).
fn half(v: f32) -> u16 {
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        return 0;
    }
    ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// Writes `picture` into `to`, rows `pitch` bytes apart, as `texel`s.
/// The colours are display values: stored as they are in the eight- and
/// ten-bit formats (which the title's frame fills with display values),
/// made linear for the float one.
///
/// # Safety
/// `to` must be writable for `pitch * picture.height` bytes, and `pitch`
/// at least `picture.width * texel.bytes()`.
pub(crate) unsafe fn encode(picture: &Picture, texel: Texel, to: *mut u8, pitch: usize) {
    let linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    // Each colour is worked out once: a panel has a few hundred colours but
    // hundreds of thousands of pixels, and the HDR10 code took 9 powf a pixel
    // (with HDR on, every F3 refresh was a frame-time spike of tens of ms).
    let linear: [f32; 256] = std::array::from_fn(|v| linear(v as u8));
    let linear = |v: u8| linear[v as usize];
    let white = crate::hdr::paper_white();
    let mut pq_codes: std::collections::HashMap<[u8; 3], u32> = std::collections::HashMap::new();
    for y in 0..picture.height as usize {
        let row = &picture.pixels[y * picture.width as usize..(y + 1) * picture.width as usize];
        // SAFETY: inside the caller's rows.
        let out = unsafe { to.add(y * pitch) };
        for (x, &[r, g, b]) in row.iter().enumerate() {
            // SAFETY: as above; `x` is below the width.
            unsafe {
                match texel {
                    Texel::Rgba8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([r, g, b, 255]),
                    Texel::Bgra8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([b, g, r, 255]),
                    Texel::Rgb10a2 => {
                        let ten = |v: u8| u32::from(v) * 1023 / 255;
                        let v = ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30;
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Rgb10a2Pq => {
                        // The panel is drawn as SDR display values: decode
                        // its sRGB, place them at paper white in Rec.2020, and
                        // write the PQ code.
                        let v = *pq_codes.entry([r, g, b]).or_insert_with(|| {
                            let (lr, lg, lb) = (linear(r), linear(g), linear(b));
                            let code = |nits: f32| {
                                (crate::hdr::pq_encode_nits(nits) * 1023.0).round().clamp(0.0, 1023.0) as u32
                            };
                            let r = (0.6274039 * lr + 0.3292830 * lg + 0.0433131 * lb) * white;
                            let g = (0.0690973 * lr + 0.9195404 * lg + 0.0113623 * lb) * white;
                            let b = (0.0163914 * lr + 0.0880133 * lg + 0.8955953 * lb) * white;
                            code(r) | code(g) << 10 | code(b) << 20 | 3 << 30
                        });
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Rgba16f => {
                        let v = [half(linear(r)), half(linear(g)), half(linear(b)), half(1.0)];
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned(v);
                    }
                }
            }
        }
    }
}

/// Between a panel away from the middle and the output's edges, before
/// scaling.
const CORNER_INSET: u32 = 16;

/// The scale a grid panel away from the middle is drawn at: the monitor's
/// scale for text (its DPI over 96) times how much the picture is stretched
/// into the window, so that the panel is as large on the screen as the
/// system's setting asks of text. At 96 DPI it is 3/4: the font's lines are
/// 18 pixels, a little above the system's own text. In eighths, so that the
/// panel's edges fall the same from one drawing to the next.
fn corner_scale(back_height: u32) -> f32 {
    const AT_96_DPI: f32 = 0.75;
    ((text_scale(back_height) * AT_96_DPI * 8.0).round() / 8.0).clamp(0.5, 4.0)
}

/// The monitor's scale for text (its DPI over 96) times how much the picture
/// is stretched into the window.
fn text_scale(back_height: u32) -> f32 {
    let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
    let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
    dpi as f32 / 96.0 * stretch
}

/// The scale a card is drawn at on a `width` x `height` output: its layout is
/// in pixels of a 1080-line picture at 96 DPI, so the larger of the system's
/// scale for text and the output's height over 1080 (the card is as large a
/// part of a 1440p or 4K picture as of a 1080p one, and never smaller than
/// the system's text), in eighths; smaller where the card would not fit
/// (`card` wide and high, `inset` from the edges before scaling).
fn card_scale(card: &card::Card, width: u32, height: u32) -> f32 {
    fit_scale(card, width, height, text_scale(height))
}

fn fit_scale(card: &card::Card, width: u32, height: u32, text: f32) -> f32 {
    let wanted = text.max(height as f32 / 1080.0);
    let wanted = ((wanted * 8.0).round() / 8.0).clamp(0.5, 6.0);
    // A few pixels to spare for the rounding of the card's size and inset; in 64ths, down.
    let room = |out: u32, size: f32| (out.saturating_sub(4) as f32 / (size + 2.0 * CORNER_INSET as f32)).max(0.25);
    let s = wanted.min(room(width, card.width)).min(room(height, card.height));
    ((s * 64.0).floor() / 64.0).max(0.25)
}

// Reserve enough width for both uploads, including their insets. Keep the top card
// centred whenever the actual corner picture leaves room (even during F3 changes).
fn available_width(place: Place, width: u32, paired: bool) -> u32 {
    let left = width / 5 * 2;
    match (paired, place) {
        (true, Place::Corner) => left,
        (true, Place::Top) => width - left,
        _ => width,
    }
}

fn top_x(width: u32, card_width: u32, corner_right: u32) -> u32 {
    ((width - card_width) / 2).max(corner_right)
}

/// The output's size the present last drew panels into (0 before), for the
/// performance panel's resolution row.
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// The size of the pictures the swap chain is given, as last drawn into while
/// a panel showed; `None` before.
pub(crate) fn output_size() -> Option<(u32, u32)> {
    let v = OUTPUT.load(Ordering::Relaxed);
    (v != 0).then_some(((v >> 32) as u32, v as u32))
}

/// The panel to draw at `place` for a `width` x `height` output: its number,
/// and its picture and where it goes in the output (its top left corner), or
/// `None` with the number if it does not fit; `None` if it is the one
/// numbered `drawn`. Drawn outside the place's lock, which [`show`] takes.
#[allow(clippy::type_complexity)]
fn picture(place: Place, drawn: u64, width: u32, height: u32) -> Option<(u64, Option<(Picture, (u32, u32))>)> {
    let (number, content) = {
        let panel = SLOTS[place as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
        let (number, content) = panel.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, content.clone())
    };
    let (picture, inset) = match (&content, place) {
        (Content::Grid(panel), Place::Middle) => {
            if let Some(menu) = card::settings(panel) {
                let s = card_scale(&menu, width, height);
                (menu.raster(s), 0)
            } else {
                let s = scale(panel, width, height);
                if s == 0 {
                    return Some((number, None));
                }
                (raster(panel, Look::menu(s)), 0)
            }
        }
        (Content::Grid(panel), _) => {
            let look = Look::corner(corner_scale(height));
            let (w, h) = size(panel, &look);
            if look.px(w + 2 * CORNER_INSET) > width || look.px(h + 2 * CORNER_INSET) > height {
                return Some((number, None));
            }
            (raster(panel, look), look.px(CORNER_INSET))
        }
        (Content::Card(card), _) => {
            let s = card_scale(card, width, height);
            let inset = (CORNER_INSET as f32 * s).round() as u32;
            let (w, h) = ((card.width * s).round().max(1.0) as u32, (card.height * s).round().max(1.0) as u32);
            if w + 2 * inset > width || h + inset > height {
                return Some((number, None));
            }
            (card.raster(s), inset)
        }
    };
    // Away from the middle the panel stands `inset` from the edges: it must fit with that.
    let fits = if place == Place::Middle {
        picture.width <= width && picture.height <= height
    } else {
        picture.width + 2 * inset <= width && picture.height + inset <= height
    };
    if !fits {
        return Some((number, None));
    }
    let at = match place {
        Place::Middle => ((width - picture.width) / 2, (height - picture.height) / 2),
        Place::Corner => (inset, inset),
        Place::Top => ((width - picture.width) / 2, inset),
    };
    Some((number, Some((picture, at))))
}

pub(crate) use copy::record;

/// The copy of the drawn panels into the back buffer (D3D12), and the thread
/// that draws them.
mod copy {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::Duration;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{OUTPUT, PLACES, Place, SLOTS, Texel, available_width, encode, picture, top_x};

    /// What the present draws into: the back buffer's size and format, and
    /// how its texels are written.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Output {
        width: u32,
        height: u32,
        format: i32,
        texel: Texel,
        // A visibility change can alter both cards' scales even at the same resolution.
        paired: bool,
    }

    impl Output {
        // The middle menu's dimensions never depend on the corner or top card.
        fn for_place(self, place: Place) -> Self {
            Self { paired: self.paired && place != Place::Middle, ..self }
        }
    }

    /// A place's panel drawn for an output: an upload buffer laid out as a
    /// texture of the output's format, the number of the panel in it, where
    /// it goes and the boxes of it to copy. A changed panel is drawn into a
    /// new buffer; the one before lives on with the lists that copy from it.
    struct Drawn {
        output: Output,
        number: u64,
        buffer: ID3D12Resource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        at: (u32, u32),
        boxes: Vec<[u32; 4]>,
    }

    static DRAWN: [Mutex<Option<Arc<Drawn>>>; 3] = [const { Mutex::new(None) }; 3];
    /// A place's panel that could not be drawn for an output (it does not
    /// fit, or no buffer was had): its number and the output, so that the
    /// present does not ask for it again until either changes.
    static REFUSED: [Mutex<Option<(u64, Output)>>; 3] = [const { Mutex::new(None) }; 3];
    /// The output the present last drew panels into.
    static WANTED: Mutex<Option<Output>> = Mutex::new(None);
    /// Whether the drawing thread has something to look at, and its wake-up.
    static ASKED: AtomicBool = AtomicBool::new(false);
    static WAKE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

    /// Asks the drawing thread to look at the panels (a panel changed, or the
    /// output did).
    pub(super) fn wake() {
        if !ASKED.swap(true, Ordering::AcqRel) {
            let _held = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
            WAKE.1.notify_one();
        }
    }

    fn texel(format: DXGI_FORMAT) -> Option<Texel> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_UNORM => Texel::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM => Texel::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Texel::Rgb10a2,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Texel::Rgba16f,
            _ => return None,
        })
    }

    /// Records into `list` the copies of the panels shown into `back` (in
    /// the copy-destination state, `width` x `height` of `format`). Returns
    /// the buffers copied from, which the caller keeps until the list has
    /// run; `None` if nothing was recorded. A panel not yet drawn for this
    /// output (just shown, changed in size, or the output changed) is asked
    /// of the drawing thread and copied from a later present on; a changed
    /// panel's picture before stays until its new one is drawn.
    pub(crate) fn record(
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<ID3D12Resource>> {
        let texel = texel(format)?;
        // A ten-bit HDR10 back buffer holds PQ, so the panel's SDR values
        // are placed at paper white instead of written as PQ codes.
        let texel = if crate::hdr::hdr_active() && texel == Texel::Rgb10a2 { Texel::Rgb10a2Pq } else { texel };
        // Use the same visibility snapshot when choosing the sizes and copying the pair.
        let shown = PLACES.map(|p| SLOTS[p as usize].shown.load(Ordering::Acquire));
        let paired = shown[Place::Corner as usize] && shown[Place::Top as usize];
        let output = Output { width, height, format: format.0, texel, paired };
        {
            let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
            if *wanted != Some(output) {
                *wanted = Some(output);
                OUTPUT.store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
                drawer();
                wake();
            }
        }
        let mut buffers = Vec::new();
        let mut corner_right = 0;
        for &place in &PLACES {
            let slot = &SLOTS[place as usize];
            if !shown[place as usize] {
                continue;
            }
            let output = output.for_place(place);
            let drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
            let newest = slot.newest.load(Ordering::Acquire);
            let refused = *REFUSED[place as usize].lock().unwrap_or_else(|e| e.into_inner()) == Some((newest, output));
            let Some(d) = drawn.filter(|d| d.output == output && d.number >= slot.since.load(Ordering::Acquire)) else {
                if !refused {
                    wake();
                }
                continue;
            };
            if d.number != newest && !refused {
                wake();
            }
            let mut at = d.at;
            if place == Place::Corner {
                // The reserved width includes an inset on each side.
                corner_right = 2 * at.0 + d.footprint.Footprint.Width;
            } else if place == Place::Top {
                at.0 = top_x(width, d.footprint.Footprint.Width, corner_right);
            }
            copy_one(list, back, &d, at);
            buffers.push(d.buffer.clone());
        }
        (!buffers.is_empty()).then_some(buffers)
    }

    fn copy_one(list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, d: &Drawn, (x, y): (u32, u32)) {
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&d.buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: d.footprint },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(back) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list; the back buffer is a copy destination and
        // holds the footprint at (x, y) (checked when it was drawn, for this
        // output); the caller keeps the buffer until the list has run.
        if d.boxes.is_empty() {
            unsafe { list.CopyTextureRegion(&to, x, y, 0, &from, None) };
        }
        // A card: its rounded corners' rows one by one, the rows between at once (about two dozen copies).
        for &[x0, y0, x1, y1] in &d.boxes {
            let src = D3D12_BOX { left: x0, top: y0, front: 0, right: x1, bottom: y1, back: 1 };
            // SAFETY: as above; the box lies inside the footprint.
            unsafe { list.CopyTextureRegion(&to, x + x0, y + y0, 0, &from, Some(&src)) };
        }
    }

    /// Starts the thread that draws the panels, once: it waits to be asked
    /// ([`wake`]), then draws each shown panel that is newer than its
    /// picture, or whose picture is for another output, into a new upload
    /// buffer, so that a present only copies.
    fn drawer() {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let spawned = std::thread::Builder::new().name("vicity-overlay".into()).spawn(|| {
                loop {
                    {
                        let held = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
                        if !ASKED.load(Ordering::Acquire) {
                            drop(WAKE.1.wait_timeout(held, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()));
                        }
                    }
                    if !ASKED.swap(false, Ordering::AcqRel) {
                        continue;
                    }
                    let Some(output) = *WANTED.lock().unwrap_or_else(|e| e.into_inner()) else { continue };
                    for &place in &PLACES {
                        if SLOTS[place as usize].shown.load(Ordering::Acquire) {
                            draw(place, output.for_place(place));
                        }
                    }
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "overlay: no thread to draw the panels; none is shown");
            }
        });
    }

    /// Draws the panel at `place` for `output` if its picture is older or
    /// for another output.
    fn draw(place: super::Place, output: Output) {
        let Some(host) = crate::host::host() else { return };
        let drawn = DRAWN[place as usize]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|d| d.output == output)
            .map_or(0, |d| d.number);
        let width = available_width(place, output.width, output.paired);
        let Some((number, drawn)) = picture(place, drawn, width, output.height) else { return };
        let refuse = || *REFUSED[place as usize].lock().unwrap_or_else(|e| e.into_inner()) = Some((number, output));
        let Some((picture, at)) = drawn else {
            refuse();
            return;
        };
        let pitch = (picture.width as u64 * output.texel.bytes() as u64)
            .next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
        let Some((buffer, data)) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))
        else {
            refuse();
            return;
        };
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT(output.format),
                Width: picture.width,
                Height: picture.height,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        // SAFETY: the new buffer, mapped, is `pitch` bytes a row for the
        // picture's rows, and nothing reads it yet.
        unsafe { encode(&picture, output.texel, data, pitch as usize) };
        let d = Drawn { output, number, buffer, footprint, at, boxes: picture.boxes };
        let mut slot = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        // A picture drawn meanwhile of a newer panel stays.
        if slot.as_ref().is_none_or(|old| old.output != output || old.number < number) {
            *slot = Some(Arc::new(d));
        }
    }
}
