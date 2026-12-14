//! Cards: the layer's panels in the launcher's look (the shader progress at the top, the performance panel in the
//! corner, the screenshot note). A card is a rounded plate of the theme's colours with the ViCity mark, text in the
//! system's UI font ([`font::ui_glyph`]) and bars, laid out in pixels of a 1080-line picture at 96 DPI and drawn at a
//! scale ([`Card::raster`]).
//!
//! The colours are the launcher's theme as it passes it (`VICITY_THEME_ACCENT`, `VICITY_THEME_BG`, `#RRGGBB`), or its
//! charcoal and orange if absent ([`theme`]). A light background gets dark text.
//!
//! The plate is opaque, so the text reads on any picture behind it. Its corners are left out of the copy into the
//! back buffer ([`super::Picture::boxes`]): the picture shows around them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::Picture;
use super::font::{self, Weight};

/// The launcher's colours as the cards use them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Theme {
    /// The theme's accent, and a second colour beside it for gradients.
    pub(crate) accent: [u8; 3],
    pub(crate) accent2: [u8; 3],
    /// The accent as text on the plate: the accent, or nearer the ink where the accent would not read on the plate.
    pub(crate) accent_text: [u8; 3],
    pub(crate) plate: [u8; 3],
    pub(crate) edge: [u8; 3],
    pub(crate) track: [u8; 3],
    pub(crate) ink: [u8; 3],
    pub(crate) sub: [u8; 3],
    pub(crate) dim: [u8; 3],
    pub(crate) good: [u8; 3],
    pub(crate) warn: [u8; 3],
    pub(crate) bad: [u8; 3],
}

/// Fallback for an engine started without an explicit overlay skin.
const DEFAULT_ACCENT: [u8; 3] = [0xFF, 0x80, 0x2B];
const DEFAULT_BG: [u8; 3] = [0x10, 0x10, 0x13];

/// The theme of this run, read once.
pub(crate) fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        // Older command lines pass just VICITY_THEME. Newer launchers send the selected colours directly.
        let legacy = match std::env::var("VICITY_THEME").ok().as_deref().map(str::trim) {
            Some(t) if t.eq_ignore_ascii_case("red") => Some(([237, 28, 36], [22, 22, 25])),
            Some(t) if t.eq_ignore_ascii_case("purple") => Some(([255, 168, 70], [58, 26, 92])),
            Some(t) if t.eq_ignore_ascii_case("mint") => Some(([98, 231, 197], [14, 17, 21])),
            _ => None,
        };
        Theme::of(
            std::env::var("VICITY_THEME_ACCENT").ok().as_deref().and_then(hex).or(legacy.map(|c| c.0)),
            std::env::var("VICITY_THEME_BG").ok().as_deref().and_then(hex).or(legacy.map(|c| c.1)),
        )
    })
}

/// `#RRGGBB` (the `#` optional).
pub(crate) fn hex(text: &str) -> Option<[u8; 3]> {
    let t = text.trim().trim_start_matches('#');
    if t.len() != 6 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&t[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// `a` moved `t` of the way to `b`.
pub(crate) fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|n| (f32::from(a[n]) + (f32::from(b[n]) - f32::from(a[n])) * t).round().clamp(0.0, 255.0) as u8)
}

/// Relative luminance (WCAG), 0..1.
fn luminance(c: [u8; 3]) -> f32 {
    let lin = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c` with its hue turned by `degrees`.
fn turn(c: [u8; 3], degrees: f32) -> [u8; 3] {
    let [r, g, b] = c.map(|v| f32::from(v) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-4 {
        return c;
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    let h = (h + degrees).rem_euclid(360.0) / 360.0;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)].map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// Keep small labels legible against either a dark or a light background.
fn readable(c: [u8; 3], ink: [u8; 3], plate: [u8; 3]) -> [u8; 3] {
    if contrast(c, plate) >= 4.5 {
        return c;
    }
    let mut moved = c;
    for step in 1..=10 {
        moved = mix(c, ink, step as f32 / 10.0);
        if contrast(moved, plate) >= 4.5 {
            break;
        }
    }
    moved
}

impl Theme {
    /// Text in the colour `c` (a memory pool's), made readable on the plate.
    pub(crate) fn text_in(&self, c: [u8; 3]) -> [u8; 3] {
        readable(c, self.ink, self.plate)
    }

    /// The cards' colours from the launcher's accent and background (each its default when not given).
    pub(crate) fn of(accent: Option<[u8; 3]>, bg: Option<[u8; 3]>) -> Theme {
        let accent = accent.unwrap_or(DEFAULT_ACCENT);
        let bg = bg.unwrap_or(DEFAULT_BG);
        let light = luminance(bg) > 0.4;
        // Anchor even saturated night themes in graphite, keeping the selected hue on highlights.
        let ember = accent == DEFAULT_ACCENT && !light;
        let (ink, sub, dim) = if ember {
            ([255, 249, 242], [225, 219, 214], [181, 176, 175])
        } else if light {
            ([0x13, 0x19, 0x20], [0x37, 0x40, 0x49], [0x56, 0x63, 0x6E])
        } else {
            ([0xF3, 0xF7, 0xFA], [0xC7, 0xD1, 0xDB], [0x9E, 0xAE, 0xBD])
        };
        let plate = if light { mix(bg, [255; 3], 0.55) } else { mix(DEFAULT_BG, bg, 0.30) };
        let accent_text = readable(accent, ink, plate);
        let (good, warn, bad) = if ember {
            ([255, 174, 114], [255, 214, 106], [255, 103, 103])
        } else if light {
            ([0x12, 0x7A, 0x55], [0x9A, 0x5B, 0x00], [0xC2, 0x26, 0x38])
        } else {
            (accent_text, [0xFF, 0xAF, 0x79], [0xFF, 0x76, 0x7E])
        };
        Theme {
            accent,
            // Neutral skins retain their silver text with a cool tint on the leading edge of progress.
            accent2: match accent {
                DEFAULT_ACCENT => [255, 170, 72],
                [0xCB, 0xD5, 0xE1] => [147, 177, 216],
                _ => turn(accent, 24.0),
            },
            accent_text,
            plate,
            edge: mix(plate, ink, 0.12),
            track: mix(plate, ink, 0.14),
            ink,
            sub: readable(sub, ink, plate),
            dim: readable(dim, ink, plate),
            good: readable(good, ink, plate),
            warn: readable(warn, ink, plate),
            bad: readable(bad, ink, plate),
        }
    }
}

/// How a run of text stands at its point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Right,
}

/// A piece of a line of text: its own size (pixels to the em), weight and colour.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Piece {
    pub(crate) text: String,
    pub(crate) size: f32,
    pub(crate) weight: Weight,
    pub(crate) colour: [u8; 3],
}

pub(crate) fn piece(text: impl Into<String>, size: f32, weight: Weight, colour: [u8; 3]) -> Piece {
    Piece { text: text.into(), size, weight, colour }
}

/// How a shape is filled: one colour, or a gradient from its left to its right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Fill {
    Solid([u8; 3]),
    Across([u8; 3], [u8; 3]),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item {
    /// A rectangle with rounded corners (`r`, at most half its height).
    Rect { x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill },
    /// A line of pieces on one baseline at `y`, starting (`Left`) or ending (`Right`) at `x`; cut with an
    /// ellipsis to `max` wide when it is wider (`max` 0: not cut).
    Text { x: f32, y: f32, align: Align, max: f32, pieces: Vec<Piece> },
    /// The ViCity mark, `size` square, its corner at (`x`, `y`).
    Mark { x: f32, y: f32, size: f32 },
    /// Frame times from left to right, each a fraction of the chart height and a colour.
    Trace { x: f32, y: f32, w: f32, h: f32, samples: Vec<(f32, [u8; 3])> },
    /// Clockwise progress around the mark in the in-game notification.
    Ring { x: f32, y: f32, radius: f32, share: f32 },
}

/// A card: its size and what is drawn on its plate, in pixels of a 1080-line picture.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Card {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) items: Vec<Item>,
}

/// Keep the menu's column and paging contract, with proportional text fitted between adjacent columns.
/// Other grid panels (including charts) continue through the grid painter.
pub(super) fn settings(panel: &super::Panel) -> Option<Card> {
    use super::{Band, Tone};
    if panel.columns < 40 || !panel.rows.first().is_some_and(|r| r.band == Band::Title) {
        return None;
    }
    let t = theme();
    let mut items = Vec::with_capacity(panel.rows.len() * 3);
    const PAD: f32 = 18.0;
    let at = |column| PAD + f32::from(column) * 10.5;
    let width = at(panel.columns) + PAD;
    let mut y = 0.0;
    let mut rules = 0;
    for row in &panel.rows {
        let selected = row.band == Band::Selected;
        let title = row.band == Band::Title;
        match row.band {
            Band::Title => {
                items.push(Item::Mark { x: 26.0, y: y + 16.0, size: 24.0 });
                items.push(Item::Rect { x: PAD, y: y + 55.0, w: width - 2.0 * PAD, h: 1.0, r: 0.0, fill: Fill::Solid(t.edge) });
            }
            Band::Selected => {
                items.push(Item::Rect {
                    x: PAD, y, w: width - 2.0 * PAD, h: 28.0, r: 5.0, fill: Fill::Solid(mix(t.plate, t.accent_text, 0.10)),
                });
                items.push(Item::Rect { x: PAD, y: y + 4.0, w: 3.0, h: 20.0, r: 1.5, fill: Fill::Solid(t.accent_text) });
            }
            Band::Rule => {
                items.push(Item::Rect { x: PAD, y: y + 7.0, w: width - 2.0 * PAD, h: 1.0, r: 0.0, fill: Fill::Solid(t.edge) });
                rules += 1;
                y += 16.0;
                continue;
            }
            Band::Plain => {}
            _ => return None,
        }
        // The two description lines, two effect lines and status under the table keep reserved space
        // so browsing settings never moves the panel. Give them closer leading than the controls.
        let height = if title { 64.0 } else if rules == 2 && row.band == Band::Plain { 21.0 } else { 28.0 };
        for (i, span) in row.spans.iter().enumerate() {
            let mut x = at(span.column);
            let mut text = span.text.as_str();
            let (size, weight, colour) = if title && i == 0 {
                x += 34.0;
                text = text.strip_prefix("vicity  ").unwrap_or(text);
                (19.0, Weight::Bold, t.ink)
            } else if title {
                let active = span.tone == Tone::Value;
                text = text.trim().trim_start_matches('[').trim_end_matches(']');
                (15.0, Weight::Semibold, if active { t.accent_text } else { t.dim })
            } else if selected || span.tone == Tone::Value {
                (16.0, Weight::Semibold, if selected && i == 0 { t.ink } else { super::tone(span.tone) })
            } else if span.tone == Tone::Text {
                (16.0, Weight::Regular, t.ink)
            } else {
                (14.0, Weight::Regular, super::tone(span.tone))
            };
            let right = row.spans.get(i + 1).map_or(width - PAD, |next| at(next.column) - 8.0);
            if text.is_empty() || right <= x {
                continue;
            }
            let baseline = y + if title { 28.0 } else { height * 0.5 } + size * 0.35;
            let words = vec![piece(text, size, weight, colour)];
            if title && span.tone == Tone::Value {
                let len = text_width(&words).min(right - x);
                items.push(Item::Rect { x, y: y + 53.0, w: len, h: 3.0, r: 1.5, fill: Fill::Solid(t.accent_text) });
            }
            items.push(Item::Text { x, y: baseline, align: Align::Left, max: right - x, pieces: words });
        }
        y += height;
    }
    Some(Card { width, height: y + 14.0, items })
}

/// The share made is the figure beside the title on both cards. Keep the in-play message small: the ring around
/// the mark is its bar, the numbers come second and the reason last, so a glance takes the first two lines. The
/// hold screen has more room, useful when building thousands of pipelines on the first launch: the reason stands
/// under the title and the numbers under a track across the card, as under a film's scrubber.
pub(crate) fn shader_progress(made: u64, total: u64, held: bool, eta: String) -> Card {
    use vicity_core::i18n::{format, text};
    let t = theme();
    let mut items = Vec::with_capacity(9);
    let (width, height) = if held { (504.0, 110.0) } else { (432.0, 88.0) };
    // Where the lines beside the mark start, and the right edge they share with the track.
    let (start, end) = if held { (68.0, width - 20.0) } else { (82.0, width - 18.0) };
    let share = made.min(total) as f32 / total.max(1) as f32;
    if held {
        items.push(Item::Mark { x: 20.0, y: 18.0, size: 36.0 });
        // One plain hairline, square as the launcher's: its length is the share made, with nothing laid over it.
        let (x, y, w) = (20.0, 70.0, end - 20.0);
        items.push(Item::Rect { x, y, w, h: 3.0, r: 0.0, fill: Fill::Solid(t.track) });
        // At startup the listing thread can still be discovering the first batch: nothing to mark yet.
        if total > 0 {
            // Whole pixels of the layout keep both ends sharp.
            let made_w = (w * share).round();
            if made_w > 0.0 {
                items.push(Item::Rect { x, y, w: made_w, h: 3.0, r: 0.0, fill: Fill::Across(t.accent2, t.accent) });
            }
            // The playhead ends what is made and stands at the start before the first pipeline, so the first few
            // of a long batch show.
            items.push(Item::Rect { x: x + (made_w - 2.0).max(0.0), y: y - 3.0, w: 2.0, h: 9.0, r: 0.0, fill: Fill::Solid(t.ink) });
        }
    } else {
        items.push(Item::Ring { x: 42.0, y: 44.0, radius: 25.0, share });
        items.push(Item::Mark { x: 29.0, y: 31.0, size: 26.0 });
    }

    let mut line = |x, y, align, max, part| items.push(Item::Text { x, y, align, max, pieces: vec![part] });
    let (y, title, figure) = if held { (34.0, 19.0, 26.0) } else { (28.0, 16.0, 21.0) };
    line(start, y, Align::Left, end - start - 78.0, piece(text("overlay.compiling_pipelines"), title, Weight::Semibold, t.ink));
    // Where the numbers start, their baseline and the reason's.
    let (x, numbers, reason) = if held { (20.0, height - 15.0, y + 20.0) } else { (start, y + 21.0, height - 16.0) };
    let hint = if held { "overlay.compile_hint_hold" } else { "overlay.compile_hint_play" };
    line(start, reason, Align::Left, end - start, piece(text(hint), 13.0, Weight::Regular, t.dim));
    let room = end - x;
    // At startup the listing thread can still be discovering the first batch. Zero known is not 100%.
    if total > 0 {
        let pct = (u128::from(made.min(total)) * 100) / u128::from(total);
        line(end, y, Align::Right, 74.0, piece(format!("{pct}%"), figure, Weight::Bold, t.accent_text));
        line(x, numbers, Align::Left, room * 0.4, piece(format("overlay.count", &[&made, &total]), 13.0, Weight::Regular, t.sub));
    }
    // Made of all on the left, the time left on the right: the one that is waited for is the brighter.
    let eta = if total > 0 { eta } else { text("overlay.left_unknown").to_owned() };
    line(end, numbers, Align::Right, room * 0.6 - 8.0, piece(eta, 13.0, Weight::Regular, t.ink));
    Card { width, height, items }
}

/// Modest radii keep the number of copies per frame low on high-DPI screens.
const RADIUS: f32 = 8.0;

/// Pixels of text a piece takes at scale `s`: the sum of its characters' advances.
fn piece_width(p: &Piece, s: f32) -> f32 {
    let px = (p.size * s).round().max(1.0) as u32;
    p.text.chars().map(|c| advance(c, px, p.weight)).sum()
}

/// The width a line of `pieces` takes in the layout's pixels (at scale 1), for laying a card out around its text.
pub(crate) fn text_width(pieces: &[Piece]) -> f32 {
    pieces.iter().map(|p| piece_width(p, 1.0)).sum()
}

fn advance(c: char, px: u32, weight: Weight) -> f32 {
    match font::ui_glyph(c, px, weight) {
        Some(g) => g.advance,
        None => fallback_k(px) * super::CELL_W as f32,
    }
}

/// The overlay's own glyphs where the system draws no text: the scale that makes their capitals about as tall as
/// the UI font's at `px` to the em (seven-tenths of it, over the 14 smoothed rows above the baseline).
fn fallback_k(px: u32) -> f32 {
    px as f32 * 0.7 / 14.0
}

impl Card {
    /// The card drawn at scale `s` (picture pixels to one of the layout's).
    pub(crate) fn raster(&self, s: f32) -> Picture {
        let theme = theme();
        let width = (self.width * s).round().max(1.0) as u32;
        let height = (self.height * s).round().max(1.0) as u32;
        // The outer corners are never uploaded to the screen. Start with the edge and fill only the interior.
        let mut c = Canvas { width, height, pixels: vec![theme.edge; (width * height) as usize] };
        let r = (RADIUS * s).round().max(2.0);
        let line = s.round().max(1.0);
        c.round_rect(line, line, width as f32 - 2.0 * line, height as f32 - 2.0 * line, (r - line).max(0.0), Fill::Solid(theme.plate), 1.0);
        for item in &self.items {
            match item {
                Item::Rect { x, y, w, h, r, fill } => c.round_rect(x * s, y * s, w * s, h * s, (r * s).min(h * s / 2.0), *fill, 1.0),
                Item::Text { x, y, align, max, pieces } => c.text(x * s, y * s, *align, max * s, pieces, s),
                Item::Mark { x, y, size } => c.mark((x * s).round() as i32, (y * s).round() as i32, (size * s).round().max(4.0) as u32),
                Item::Trace { x, y, w, h, samples } => c.trace(x * s, y * s, w * s, h * s, samples, s),
                Item::Ring { x, y, radius, share } => c.ring(x * s, y * s, radius * s, *share, s),
            }
        }
        let boxes = plate_boxes(width, height, r);
        Picture { width, height, pixels: c.pixels, boxes }
    }
}

/// The parts of a `width` x `height` plate with corners of radius `r` to copy: a box for each row of the corners
/// (each row's pixels whose middle is inside the corner's circle) and one for the rows between.
pub(crate) fn plate_boxes(width: u32, height: u32, r: f32) -> Vec<[u32; 4]> {
    let ri = (r.ceil() as u32).min(height / 2);
    let inset = |row: u32| -> u32 {
        // Distance of the row's middle from the corner circle's centre, up or down.
        let dy = r - (row as f32 + 0.5);
        if dy <= 0.0 {
            return 0;
        }
        let dx = (r * r - dy * dy).max(0.0).sqrt();
        // The first pixel whose middle is right of the circle's edge.
        (r - dx - 0.5).ceil().max(0.0) as u32
    };
    let mut boxes = Vec::with_capacity(2 * ri as usize + 1);
    for row in 0..ri {
        let i = inset(row).min(width / 2);
        boxes.push([i, row, width - i, row + 1]);
    }
    if height > 2 * ri {
        boxes.push([0, ri, width, height - ri]);
    }
    for row in (0..ri).rev() {
        let i = inset(row).min(width / 2);
        boxes.push([i, height - 1 - row, width - i, height - row]);
    }
    // Rows of the same span one after another are one box.
    let mut merged: Vec<[u32; 4]> = Vec::with_capacity(boxes.len());
    for b in boxes {
        match merged.last_mut() {
            Some(last) if last[0] == b[0] && last[2] == b[2] && last[3] == b[1] => last[3] = b[3],
            _ => merged.push(b),
        }
    }
    merged
}

struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 3]>,
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, colour: [u8; 3], cover: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || cover <= 0.0 {
            return;
        }
        let at = (y as u32 * self.width + x as u32) as usize;
        self.pixels[at] = if cover >= 1.0 { colour } else { mix(self.pixels[at], colour, cover) };
    }

    /// A rounded rectangle, smoothed at its edge.
    #[allow(clippy::too_many_arguments)]
    fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Fill, alpha: f32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let (cx, cy, hx, hy) = (x + w / 2.0, y + h / 2.0, w / 2.0 - r, h / 2.0 - r);
        let (x0, y0) = (x.floor().max(0.0) as i32, y.floor().max(0.0) as i32);
        let (x1, y1) = ((x + w).ceil().min(self.width as f32) as i32, (y + h).ceil().min(self.height as f32) as i32);
        for py in y0..y1 {
            // Inside the rounded corners, whole opaque scanlines need no per-pixel distance or blending.
            if let Fill::Solid(colour) = fill
                && alpha == 1.0 && x.fract() == 0.0 && w.fract() == 0.0
                && py as f32 >= y + r && py as f32 + 1.0 <= y + h - r && x0 < x1
            {
                let base = py as usize * self.width as usize;
                self.pixels[base + x0 as usize..base + x1 as usize].fill(colour);
                continue;
            }
            for px in x0..x1 {
                // The signed distance from the pixel's middle to the rounded rectangle's edge.
                let (qx, qy) = ((px as f32 + 0.5 - cx).abs() - hx, (py as f32 + 0.5 - cy).abs() - hy);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                let cover = (0.5 - outside).clamp(0.0, 1.0) * alpha;
                if cover > 0.0 {
                    let colour = match fill {
                        Fill::Solid(c) => c,
                        Fill::Across(a, b) => mix(a, b, ((px as f32 + 0.5 - x) / w).clamp(0.0, 1.0)),
                    };
                    self.blend(px, py, colour, cover);
                }
            }
        }
    }

    /// Draw a three-pixel loop from twelve o'clock. Only pixels touching the stroke need an angle.
    fn ring(&mut self, x: f32, y: f32, radius: f32, share: f32, s: f32) {
        use std::f32::consts::TAU;
        let t = theme();
        let half = (1.75 * s).max(0.5);
        let reach = radius + half + 0.5;
        for py in (y - reach).floor() as i32..(y + reach).ceil() as i32 {
            for px in (x - reach).floor() as i32..(x + reach).ceil() as i32 {
                let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
                let cover = half + 0.5 - ((dx * dx + dy * dy).sqrt() - radius).abs();
                if cover > 0.0 {
                    let at = dx.atan2(-dy).rem_euclid(TAU) / TAU;
                    let colour = if at < share { mix(t.accent2, t.accent, at) } else { t.track };
                    self.blend(px, py, colour, cover);
                }
            }
        }
    }

    fn text(&mut self, x: f32, baseline: f32, align: Align, max: f32, pieces: &[Piece], s: f32) {
        let total = |ps: &[Piece]| ps.iter().map(|p| piece_width(p, s)).sum::<f32>();
        let mut width = total(pieces);
        // Most labels fit. Borrow those pieces and reuse their measured width.
        let mut clipped;
        let pieces = if max > 0.0 && width > max {
            clipped = pieces.to_vec();
            // Characters off the end, and an ellipsis, until the line fits.
            while let Some(last) = clipped.last_mut() {
                if last.text.ends_with('\u{2026}') {
                    last.text.pop();
                }
                if last.text.pop().is_none() {
                    clipped.pop();
                    continue;
                }
                last.text = format!("{}\u{2026}", last.text.trim_end());
                width = total(&clipped);
                if width <= max {
                    break;
                }
            }
            clipped.as_slice()
        } else {
            pieces
        };
        let mut pen = match align {
            Align::Left => x,
            Align::Right => x - width,
        };
        let base = baseline.round() as i32;
        for p in pieces {
            let px = (p.size * s).round().max(1.0) as u32;
            for c in p.text.chars() {
                if c == ' ' {
                    pen += advance(c, px, p.weight);
                    continue;
                }
                match font::ui_glyph(c, px, p.weight) {
                    Some(g) => {
                        let gx = pen.round() as i32 + g.left;
                        let gy = base - g.ascent;
                        for yy in 0..g.height {
                            for xx in 0..g.width {
                                let a = g.mask[(yy * g.width + xx) as usize];
                                if a > 0 {
                                    self.blend(gx + xx as i32, gy + yy as i32, p.colour, f32::from(a) / 255.0);
                                }
                            }
                        }
                        pen += g.advance;
                    }
                    None => {
                        // The overlay's own glyphs, 14 smoothed rows above the baseline.
                        let k = fallback_k(px);
                        let shape = super::glyph_cover(if c.is_ascii() { c } else { '?' }, k);
                        let (gx, gy) = (pen.round() as i32, base - (14.0 * k).round() as i32);
                        let rows = (super::GLYPH_H as f32 * k).ceil() as i32 + 1;
                        for yy in 0..rows {
                            for xx in 0..shape.width as i32 {
                                self.blend(gx + xx, gy + yy, p.colour, shape.at(xx as usize, yy as usize));
                            }
                        }
                        pen += k * super::CELL_W as f32;
                    }
                }
            }
        }
    }

    /// One filled trace, with all samples represented regardless of DPI. Draw the span from each column to
    /// the next so even a single slow frame stands out on a mostly flat chart.
    fn trace(&mut self, x: f32, y: f32, w: f32, h: f32, samples: &[(f32, [u8; 3])], s: f32) {
        if samples.is_empty() || w < 1.0 {
            return;
        }
        let (left, bottom, cols) = (x.round() as i32, (y + h).round() as i32, w.round() as i32);
        let stroke = (0.8 * s).max(0.7);
        // Inspect every sample crossed by a column, including those between two pixel centres. Straight
        // interpolation alone would underestimate narrow spikes or lose them entirely on a small output.
        let step = (samples.len() - 1) as f32 / cols as f32;
        let mut previous = samples[0];
        for col in 0..cols {
            let at = (col + 1) as f32 * step;
            let i = (at as usize).min(samples.len() - 1);
            let j = (i + 1).min(samples.len() - 1);
            let value = samples[i].0 + (samples[j].0 - samples[i].0) * at.fract();
            let colour = if at.fract() < 0.5 { samples[i].1 } else { samples[j].1 };
            let first = ((col as f32 * step).ceil() as usize).min(i + 1);
            let mut peak = if previous.0 > value { previous } else { (value, colour) };
            let mut trough = value.min(previous.0);
            for &sample in &samples[first..i + 1] {
                if sample.0 > peak.0 {
                    peak = sample;
                }
                trough = trough.min(sample.0);
            }
            let lo = bottom as f32 - peak.0.clamp(0.0, 1.0) * h - stroke;
            let hi = bottom as f32 - trough.clamp(0.0, 1.0) * h + stroke;
            for py in lo.floor() as i32..bottom {
                let cover = ((py as f32 + 1.0).min(hi) - (py as f32).max(lo)).max(0.0);
                let tint = 0.28 * (bottom - py) as f32 / h.max(1.0);
                self.blend(left + col, py, peak.1, cover.max(tint));
            }
            previous = (value, colour);
        }
    }

    fn mark(&mut self, x: i32, y: i32, size: u32) {
        let mark = mark_picture(size);
        for yy in 0..size {
            for xx in 0..size {
                let [r, g, b, a] = mark[(yy * size + xx) as usize];
                if a > 0.0 {
                    // Premultiplied: back to straight colour for the blend.
                    let colour = [r / a, g / a, b / a].map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8);
                    self.blend(x + xx as i32, y + yy as i32, colour, a);
                }
            }
        }
    }
}

/// The ViCity mark (`docs/assets/logo.svg`) at `size` pixels square in the theme's gradient, as premultiplied RGBA
/// in 0..1; kept per size.
fn mark_picture(size: u32) -> Arc<Vec<[f32; 4]>> {
    static MARKS: OnceLock<Mutex<HashMap<u32, Arc<Vec<[f32; 4]>>>>> = OnceLock::new();
    let marks = MARKS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = marks.lock().unwrap_or_else(|e| e.into_inner()).get(&size) {
        return hit.clone();
    }
    let theme = theme();
    let k = size as f32 / 1024.0;
    let tile = cover(&[superellipse(512.0)], size, k);
    let inner = cover(&[superellipse(508.0)], size, k);
    let glyphs = cover(&MARK_SHAPES.map(|p| p.to_vec()), size, k);
    let mut out = vec![[0.0f32; 4]; (size * size) as usize];
    let over = |under: [f32; 4], colour: [u8; 3], a: f32| -> [f32; 4] {
        let c = colour.map(|v| f32::from(v) / 255.0);
        [c[0] * a + under[0] * (1.0 - a), c[1] * a + under[1] * (1.0 - a), c[2] * a + under[2] * (1.0 - a), a + under[3] * (1.0 - a)]
    };
    for yy in 0..size {
        for xx in 0..size {
            let i = (yy * size + xx) as usize;
            let (u, v) = ((xx as f32 + 0.5) / k, (yy as f32 + 0.5) / k);
            let gradient = mix(theme.accent2, theme.accent, ((u + v) / 2048.0).clamp(0.0, 1.0));
            let mut p = over([0.0; 4], gradient, tile[i]);
            p = over(p, [255; 3], tile[i] * 0.18 * (1.0 - v / 563.0).max(0.0));
            p = over(p, [0x14, 0x10, 0x1A], glyphs[i]);
            p = over(p, [255; 3], (tile[i] - inner[i]).max(0.0) * 0.16);
            out[i] = p;
        }
    }
    let out = Arc::new(out);
    marks.lock().unwrap_or_else(|e| e.into_inner()).insert(size, out.clone());
    out
}

/// The mark's V (two halves split by the stencil seam) and I, on its 1024 square.
const MARK_SHAPES: [[(f32, f32); 4]; 3] = [
    [(178.24, 274.56), (328.32, 274.56), (408.96, 440.32), (408.96, 749.44)],
    [(666.56, 274.56), (516.48, 274.56), (435.84, 440.32), (435.84, 749.44)],
    [(713.60, 274.56), (845.76, 274.56), (845.76, 749.44), (713.60, 749.44)],
];

/// The mark's tile: |x|^5 + |y|^5 = 1 around the 1024 square's middle, `radius` across.
fn superellipse(radius: f32) -> Vec<(f32, f32)> {
    (0..128)
        .map(|i| {
            let a = i as f32 * std::f32::consts::TAU / 128.0;
            let (s, c) = a.sin_cos();
            (512.0 + radius * c.signum() * c.abs().powf(0.4), 512.0 + radius * s.signum() * s.abs().powf(0.4))
        })
        .collect()
}

/// How much of each of `size` x `size` pixels the union of `polygons` (non-zero winding, on a square `k` pixels to
/// one of its units) covers: eight rows a pixel, exact across.
fn cover(polygons: &[Vec<(f32, f32)>], size: u32, k: f32) -> Vec<f32> {
    const SUB: u32 = 8;
    let mut edges = Vec::new();
    for poly in polygons {
        for i in 0..poly.len() {
            let ((x0, y0), (x1, y1)) = (poly[i], poly[(i + 1) % poly.len()]);
            if y0 == y1 {
                continue;
            }
            let (wind, (xa, ya), (xb, yb)) = if y1 > y0 { (1, (x0, y0), (x1, y1)) } else { (-1, (x1, y1), (x0, y0)) };
            edges.push((ya * k, yb * k, xa * k, (xb - xa) / (yb - ya), wind));
        }
    }
    let n = size as usize;
    let mut out = vec![0.0f32; n * n];
    let mut acc = vec![0.0f32; n + 1];
    let mut xs: Vec<(f32, i32)> = Vec::new();
    for py in 0..n {
        acc.iter_mut().for_each(|a| *a = 0.0);
        for sub in 0..SUB {
            let y = py as f32 + (sub as f32 + 0.5) / SUB as f32;
            xs.clear();
            xs.extend(edges.iter().filter(|e| e.0 <= y && y < e.1).map(|e| (e.2 + (y - e.0) * e.3, e.4)));
            xs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut wind = 0;
            for i in 0..xs.len().saturating_sub(1) {
                wind += xs[i].1;
                if wind != 0 {
                    let (a, b) = (xs[i].0.max(0.0), xs[i + 1].0.min(n as f32));
                    if b > a {
                        let (ia, ib) = (a as usize, b as usize);
                        if ia == ib {
                            acc[ia] += b - a;
                        } else {
                            acc[ia] += (ia + 1) as f32 - a;
                            for v in &mut acc[ia + 1..ib] {
                                *v += 1.0;
                            }
                            if ib < n {
                                acc[ib] += b - ib as f32;
                            }
                        }
                    }
                }
            }
        }
        for px in 0..n {
            out[py * n + px] = (acc[px] / SUB as f32).min(1.0);
        }
    }
    out
}

/// Writes `picture` as a 24-bit BMP onto a background of `bg` (its boxes drawn, the rest the background), for the
/// look's previews (`VICITY_CARD_PREVIEW`).
#[cfg(test)]
pub(crate) fn write_bmp(picture: &Picture, bg: [u8; 3], path: &std::path::Path) {
    let (w, h) = (picture.width + 40, picture.height + 40);
    let mut px = vec![bg; (w * h) as usize];
    let whole = [[0, 0, picture.width, picture.height]];
    let boxes: &[[u32; 4]] = if picture.boxes.is_empty() { &whole } else { &picture.boxes };
    for &[x0, y0, x1, y1] in boxes {
        for y in y0..y1 {
            for x in x0..x1 {
                px[((y + 20) * w + x + 20) as usize] = picture.pixels[(y * picture.width + x) as usize];
            }
        }
    }
    let row = (w * 3).next_multiple_of(4);
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + row * h).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in 0..h {
        let start = out.len();
        for x in 0..w {
            let [r, g, b] = px[(y * w + x) as usize];
            out.extend_from_slice(&[b, g, r]);
        }
        out.resize(start + row as usize, 0);
    }
    std::fs::write(path, out).expect("preview written");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Representative settings rows from the HLE menu, including a fixed value and the active control.
    #[test]
    #[ignore]
    fn preview_settings() {
        use super::super::{Band, Panel, Row, Span, Tone};
        use vicity_core::i18n::text;
        let Some(dir) = std::env::var_os("VICITY_CARD_PREVIEW") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for held in [false, true] {
            let pop = shader_progress(61_834, 112_787, held, "0:42".into());
            write_bmp(&pop.raster(1.0), [200, 205, 215], &dir.join(format!("shaders-{held}.bmp")));
        }
        let span = |column, s: &str, tone| Span { column, text: s.to_owned(), tone };
        let mut rows = vec![
            Row { band: Band::Title, spans: vec![
                span(1, text("menu.title"), Tone::Heading), span(40, "[Picture]", Tone::Value),
                span(51, " Controls ", Tone::Dim), span(63, " Untested ", Tone::Dim),
            ] },
            Row { band: Band::Plain, spans: vec![span(1, text("menu.page_about.picture"), Tone::Dim), span(66, "4/23", Tone::Dim)] },
            Row { band: Band::Rule, spans: vec![] },
        ];
        for (i, (name, value)) in [
            ("Resolution", "1920 x 1080"), ("Upscaler", "FSR"), ("Texture detail", "Full"),
            ("Object detail distance", "< 1.50 >"), ("Grass detail distance", "1.25"), ("Motion blur", "Off"),
            ("Frame generation", "Off"), ("Directional shadows", "High"), ("Reflections", "High"),
            ("Volumetrics", "High"), ("Particles", "High"), ("Depth of field", "On"), ("Film grain", "Off"), ("Vignette", "On"),
        ].into_iter().enumerate() {
            let selected = i == 3;
            let (when, colour) = match i {
                0 | 1 | 6 => ("menu.when.env", Tone::Fixed),
                2 | 9 => ("menu.when.start", Tone::Later),
                _ => ("menu.when.now", Tone::Now),
            };
            rows.push(Row {
                band: if selected { Band::Selected } else { Band::Plain },
                spans: vec![
                    span(2, name, if selected { Tone::Heading } else { Tone::Text }),
                    span(34, value, if colour == Tone::Fixed { Tone::Fixed } else { Tone::Value }),
                    span(60, text(when), colour),
                ],
            });
        }
        rows.extend([
            Row { band: Band::Rule, spans: vec![] },
            Row { band: Band::Plain, spans: vec![span(1, text("setting.lod_scale.about"), Tone::Text)] },
            Row { band: Band::Plain, spans: vec![] },
            Row { band: Band::Plain, spans: vec![span(1, text("menu.effect.now"), Tone::Now)] },
            Row { band: Band::Plain, spans: vec![] },
            Row { band: Band::Plain, spans: vec![] },
            Row { band: Band::Rule, spans: vec![] },
            Row { band: Band::Plain, spans: vec![span(1, text("menu.hints.browse"), Tone::Dim)] },
        ]);
        let card = settings(&Panel { columns: 76, rows }).unwrap();
        for s in [1.0, 1.375, 2.0] {
            let path = std::path::Path::new(&dir).join(format!("settings-{s}.bmp"));
            write_bmp(&card.raster(s), [200, 205, 215], &path);
        }
    }

    #[test]
    fn dark_defaults_and_light_skins_keep_text_contrast() {
        let t = Theme::of(None, None);
        assert_eq!(t.accent, DEFAULT_ACCENT);
        assert_eq!(t, Theme::of(hex("#FF802B"), hex("#101013")));
        for [r, g, b] in [t.accent, t.accent2, t.accent_text, t.good, t.warn] {
            assert!(r > g && g > b);
        }
        assert_eq!(Theme::of(hex("#62E7C5"), hex("#0E1115")).accent, [98, 231, 197]);
        // A dark theme has light text; a light one dark text, and an accent that still reads.
        assert!(luminance(t.ink) > 0.8);
        let light = Theme::of(hex("#CBD5E1"), hex("#F4F4F6"));
        assert!(luminance(light.ink) < 0.05);
        for skin in [t, light, Theme::of(hex("#ED1C24"), hex("#161619")), Theme::of(hex("#CBD5E1"), hex("#1C1D21"))] {
            for colour in [skin.ink, skin.sub, skin.dim, skin.good, skin.warn, skin.bad, skin.accent_text] {
                assert!(contrast(colour, skin.plate) >= 4.5);
            }
        }
        assert_eq!(hex("12ab"), None);
        assert_eq!(hex(" #0a0B0c "), Some([10, 11, 12]));
    }

    #[test]
    fn progress_distinguishes_discovery_from_a_completed_batch() {
        let labels = |card: &Card| card.items.iter().filter_map(|item| match item {
            Item::Text { pieces, .. } => Some(pieces[0].text.clone()),
            _ => None,
        }).collect::<Vec<_>>();
        let initial = shader_progress(0, 0, true, String::new());
        assert!(!labels(&initial).iter().any(|s| s.contains('%')));
        let held = shader_progress(1, 3, true, "ETA".into());
        let play = shader_progress(1, 3, false, "ETA".into());
        assert!(play.width < held.width && play.height < held.height);
        for card in [&held, &play] {
            let words = labels(card);
            assert!(words.iter().any(|s| s == "33%"));
            assert!(words.iter().any(|s| s == "ETA"));
        }
        assert!(play.items.iter().any(|item| matches!(item, Item::Ring { share, .. } if (*share - 1.0 / 3.0).abs() < 0.001)));
        let done = shader_progress(9, 9, true, String::new());
        assert!(labels(&done).iter().any(|s| s == "100%"));
    }

    #[test]
    fn a_single_hitch_survives_a_chart_narrower_than_its_samples() {
        let red = [255, 0, 0];
        let mut samples = vec![(0.10, [0, 255, 0]); 160];
        samples[31] = (1.0, red);
        for w in [48, 239, 470] {
            let mut canvas = Canvas { width: w, height: 40, pixels: vec![[0; 3]; w as usize * 40] };
            canvas.trace(0.0, 0.0, w as f32, 40.0, &samples, 1.0);
            assert!(canvas.pixels[..w as usize].contains(&red));
        }
    }

    #[test]
    fn turned_hue_keeps_greys_and_moves_colours() {
        assert_eq!(turn([128, 128, 128], -40.0), [128, 128, 128]);
        assert_eq!(turn([255, 0, 0], 120.0), [0, 255, 0]);
    }

    #[test]
    fn plate_boxes_cover_the_plate_once_and_leave_the_corners() {
        let (w, h) = (300u32, 120u32);
        let boxes = plate_boxes(w, h, 10.0);
        let mut seen = vec![0u8; (w * h) as usize];
        for [x0, y0, x1, y1] in &boxes {
            assert!(x0 < x1 && y0 < y1 && *x1 <= w && *y1 <= h);
            for y in *y0..*y1 {
                for x in *x0..*x1 {
                    seen[(y * w + x) as usize] += 1;
                }
            }
        }
        assert!(seen.iter().all(|&n| n <= 1));
        assert_eq!(seen[0], 0, "the corner is left out");
        assert_eq!(seen[(5 * w + 150) as usize], 1);
        assert_eq!(seen[(60 * w) as usize], 1, "the middle rows are whole");
        assert!(boxes.len() <= 2 * 10 + 1);
    }

    #[test]
    fn the_mark_is_covered_in_its_middle_and_empty_at_its_corner() {
        let c = cover(&[superellipse(512.0)], 32, 32.0 / 1024.0);
        assert!(c[16 * 32 + 16] > 0.99);
        assert!(c[0] < 0.01);
    }
}
