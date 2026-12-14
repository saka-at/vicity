//! The performance panel, in the output's top left corner
//! ([`super::show_card_in_corner`]), a card in the launcher's look
//! ([`super::card`]). F3 (`vicity_hle`'s gameinput) goes through its states:
//! compact, detailed, the frame rate alone, hidden, and around again;
//! `VICITY_PERF_OVERLAY=1` (the launcher's Overlay setting) shows it compact
//! from the start (`detail`: detailed, `fps`: the frame rate alone).
//!
//! Compact, for a player's report: the frame rate of the last second (with the
//! rate frame generation presents at, while it runs, beside it) and the
//! frame time, the 1% low of the last ten seconds, a graph of the last frames'
//! times, the measured loads (the card's 3D engine as this process uses it, the process's share of all cores), the
//! card's memory in use and its budget, the process's memory,
//! the picture's size before and after the upscaler and which upscaler, frame
//! generation, the shaders being compiled, and the release. Detailed adds the
//! processor, the card and the memory sticks, the session's length, the lows
//! of the last minute, the busiest threads, the card's memory by the layer's
//! pools (`crate::hostmem`), ray tracing, Anti-Lag 2 and the profile.
//!
//! Hidden, a present reads one atomic here. Shown, each of the title's frames
//! at the host's present notes its time ([`frame`]); twice a second a thread
//! of its own makes the card anew from counts kept elsewhere: atomics, the
//! frame line's per-second figures ([`second`]) and the system's memory
//! queries. No lock of the submission path is taken, and the present does
//! not wait on the making of the card.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::FontWeight as Weight;
use super::card::{Align, Card, Fill, Item, Piece, Theme, mix, piece, text_width, theme};

/// Toggles of the panel so far: its state is the count modulo 4 ([`Mode`]); [`UNREAD`] until the environment was
/// read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// What the panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Hidden,
    Compact,
    Detailed,
    FpsOnly,
}

impl Mode {
    fn of(toggles: u32) -> Mode {
        match toggles % 4 {
            0 => Mode::Hidden,
            1 => Mode::Compact,
            2 => Mode::Detailed,
            _ => Mode::FpsOnly,
        }
    }
}

/// The state `VICITY_PERF_OVERLAY` starts the panel in: unset, empty or 0 hidden; `detail` detailed; `fps` the
/// frame rate alone; anything else compact.
fn first_state(value: Option<&str>) -> u32 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "0" | "off") => 0,
        Some("2" | "detail" | "detailed" | "full") => 2,
        Some("3" | "fps") => 3,
        Some(_) => 1,
    }
}

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let first = first_state(std::env::var("VICITY_PERF_OVERLAY").ok().as_deref());
    let _ = TOGGLES.compare_exchange(UNREAD, first, Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// Whether the panel shows the threads' figures (compact and detailed): the threads and the card's 3D engine are
/// sampled while it does.
pub(super) fn sampling() -> bool {
    matches!(Mode::of(toggles()), Mode::Compact | Mode::Detailed)
}

/// F3: compact, detailed, the frame rate alone, hidden, and around again.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a card being made as it is hidden is
    // not shown after.
    let _sampler = sampler::lock();
    if Mode::of(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1)) == Mode::Hidden {
        super::hide_corner();
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// Pictures a present showed besides the title's own: XeSS frame generation's swap chain adds its generated frames
/// itself, behind the one present call ([`crate::xefg`]), so they are counted here.
pub(crate) fn presented_besides(pictures: u32) {
    PRESENTS.fetch_add(u64::from(pictures), Ordering::Relaxed);
}

/// The frame line's megabytes of title memory a frame copied in its last second, as f32 bits (NaN before the first).
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(copied_mb: f64) {
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

pub(crate) use sampler::frame;

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use super::{AtomicBool, Mode, Ordering, PRESENTS, TOGGLES, toggles};

    /// The frames the graph holds at most.
    pub(super) const GRAPH: usize = 160;
    /// How often the card is made anew.
    const REFRESH: Duration = Duration::from_millis(500);
    /// The frames the lows and the longest frame are of: the last minute's.
    pub(super) const LOWS_OVER_MS: f32 = 60_000.0;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 3;

    /// The frames' times, kept while the panel shows.
    pub(super) struct Sampler {
        /// The [`TOGGLES`] it was started at: shown again, it starts anew.
        pub(super) toggles: u32,
        /// The last frames' times, milliseconds, oldest first.
        pub(super) times: VecDeque<f32>,
        /// The times of the last [`LOWS_OVER_MS`] of frames, oldest first,
        /// and their sum.
        pub(super) minute: VecDeque<f32>,
        minute_ms: f32,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);
    /// The thread that makes the card runs.
    static RUNNING: AtomicBool = AtomicBool::new(false);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path): its time is noted, and the thread that makes the card started
    /// if it is not running.
    pub(crate) fn frame(interval: Option<u32>) {
        if Mode::of(toggles()) == Mode::Hidden {
            return;
        }
        {
            let mut held = lock();
            let t = TOGGLES.load(Ordering::Acquire);
            if Mode::of(t) == Mode::Hidden {
                return;
            }
            let fresh = held.as_ref().is_none_or(|s| s.toggles != t);
            if fresh {
                *held = Some(Sampler {
                    toggles: t,
                    times: VecDeque::with_capacity(GRAPH + 1),
                    minute: VecDeque::new(),
                    minute_ms: 0.0,
                });
            }
            let s = held.as_mut().expect("made above");
            // Share the present clock with perf.csv. Counting again after
            // logging would charge variable log work to a different frame.
            if let Some(us) = interval.filter(|_| !fresh) {
                let ms = us as f32 / 1000.0;
                s.times.push_back(ms);
                if s.times.len() > GRAPH {
                    s.times.pop_front();
                }
                // Changing mode starts a new sampler. Keep only the history the current view needs.
                if let Some(window) = match Mode::of(t) {
                    Mode::Compact => Some(10_000.0),
                    Mode::Detailed => Some(LOWS_OVER_MS),
                    _ => None,
                } {
                    s.minute.push_back(ms);
                    s.minute_ms += ms;
                    while s.minute.len() > 1 && s.minute_ms - s.minute[0] >= window {
                        s.minute_ms -= s.minute.pop_front().unwrap_or(0.0);
                    }
                }
            }
        }
        if !RUNNING.load(Ordering::Acquire) && RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            let spawned = std::thread::Builder::new().name("vicity-f3".into()).spawn(refresh);
            if let Err(e) = spawned {
                RUNNING.store(false, Ordering::Release);
                tracing::warn!(error = %e, "performance panel: no thread to make it");
            }
        }
    }

    /// What the card is made from, taken under the lock.
    pub(super) struct Snapshot {
        pub(super) mode: Mode,
        pub(super) times: Vec<f32>,
        pub(super) minute: Vec<f32>,
        /// All successful presents and the generated subset, in pictures per second.
        pub(super) presented: Option<(f64, f64)>,
    }

    /// Makes the card twice a second while the panel shows, then ends: the
    /// first at once, and soon after a change of state (the sampler is made
    /// anew at the next frame).
    fn refresh() {
        let mut presents: VecDeque<(Instant, u64, u64)> = VecDeque::with_capacity(PRESENT_SAMPLES + 1);
        let mut first = true;
        loop {
            if !first {
                std::thread::sleep(REFRESH);
            }
            first = false;
            let now = Instant::now();
            presents.push_back((now, PRESENTS.load(Ordering::Relaxed), crate::fgrate::generated_so_far()));
            if presents.len() > PRESENT_SAMPLES {
                presents.pop_front();
            }
            let presented = match (presents.front(), presents.back()) {
                (Some(&(t0, c0, g0)), Some(&(t1, c1, g1))) if t1 > t0 => {
                    super::measured_generation(c1.saturating_sub(c0), g1.saturating_sub(g0), t1.duration_since(t0).as_secs_f64())
                }
                _ => None,
            };
            let taken = {
                let held = lock();
                let t = TOGGLES.load(Ordering::Acquire);
                held.as_ref().filter(|s| s.toggles == t && Mode::of(t) != Mode::Hidden).map(|s| {
                    (t, Snapshot { mode: Mode::of(t), times: s.times.iter().copied().collect(), minute: s.minute.iter().copied().collect(), presented })
                })
            };
            let Some((t, snapshot)) = taken else {
                if Mode::of(toggles()) == Mode::Hidden {
                    RUNNING.store(false, Ordering::Release);
                    // Shown again between the look above and the store: no frame started another thread.
                    if Mode::of(toggles()) == Mode::Hidden
                        || RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err()
                    {
                        return;
                    }
                }
                // A new state: its card as soon as the next frame has made its sampler.
                std::thread::sleep(Duration::from_millis(40));
                first = true;
                continue;
            };
            let card = super::card_of(&snapshot);
            // Shown only if the panel was not hidden or moved on meanwhile (the toggle takes this lock).
            let held = lock();
            if TOGGLES.load(Ordering::Acquire) == t && held.is_some() {
                super::super::show_card_in_corner(card);
            }
        }
    }
}

/// The card's sides and its rows' heights, in the layout's pixels.
const PAD: f32 = 16.0;
const COMPACT_WIDTH: f32 = 264.0;
const ROW: f32 = 20.0;
const LABEL: f32 = 13.0;
const VALUE: f32 = 13.0;

/// A card being laid out from the top down.
struct Layout {
    width: f32,
    pad: f32,
    compact: bool,
    y: f32,
    items: Vec<Item>,
    t: &'static Theme,
}

impl Layout {
    fn new(mode: Mode) -> Layout {
        let compact = mode == Mode::Compact;
        let width = if compact { COMPACT_WIDTH } else { 360.0 };
        Layout { width, pad: if compact { 10.0 } else { PAD }, compact, y: 0.0, items: Vec::with_capacity(64), t: theme() }
    }

    /// Keep the native rate in the same position as frame generation starts and stops.
    fn head(&mut self, f: &Figures) {
        let t = self.t;
        let pad = self.pad;
        let end = self.width - pad;
        let (top, rate, size, time_size) = if self.compact { (19.0, 49.0, 26.0, 16.0) } else { (26.0, 70.0, 36.0, 20.0) };
        self.items.push(Item::Mark { x: pad, y: top - 14.0, size: 18.0 });
        self.items.push(Item::Text {
            x: pad + 24.0, y: top, align: Align::Left, max: 0.0,
            pieces: vec![piece("ViCity", 14.0, Weight::Bold, t.ink)],
        });
        self.items.push(Item::Text {
            x: end, y: top, align: Align::Right, max: end - pad - 84.0,
            pieces: vec![piece(release(), 12.0, Weight::Regular, t.dim)],
        });
        let pieces = rate_pieces(f, t, size);
        let mut room = end - pad;
        self.y = rate;
        if let Some(ms) = f.mean_ms {
            let time = vec![piece(format!("{ms:.1}"), time_size, Weight::Semibold, t.ink), piece(" ms", LABEL, Weight::Regular, t.sub)];
            let w = text_width(&time) + 6.0;
            if text_width(&pieces) + 8.0 + w <= room {
                room -= w + 6.0;
            } else {
                self.y += time_size + 3.0;
            }
            self.items.push(Item::Text { x: end, y: self.y, align: Align::Right, max: w, pieces: time });
        }
        self.items.push(Item::Text { x: pad, y: rate, align: Align::Left, max: room, pieces });
        self.y += if self.compact { 5.0 } else { 8.0 };
    }

    /// Compact keeps long values (including both resolutions) on a second line when needed.
    fn row(&mut self, label: &str, value: impl Into<String>, colour: [u8; 3]) {
        let step = if self.compact { 17.0 } else { ROW };
        self.y += step;
        let label = piece(label, LABEL, Weight::Regular, self.t.dim);
        let value = piece(value, VALUE, Weight::Semibold, colour);
        let inner = self.width - 2.0 * self.pad;
        let room = inner - if self.compact { 6.0 } else { 10.0 };
        let label_w = text_width(std::slice::from_ref(&label)) + 4.0;
        let wrap = self.compact && label_w + text_width(std::slice::from_ref(&value)) + 10.0 > room;
        let label_w = if wrap { inner } else if self.compact { label_w } else { label_w.min(room * 0.56) };
        self.items.push(Item::Text { x: self.pad, y: self.y, align: Align::Left, max: label_w, pieces: vec![label] });
        if wrap {
            self.y += step;
        }
        self.items.push(Item::Text {
            x: self.width - self.pad, y: self.y, align: Align::Right, max: if wrap { inner } else { room - label_w },
            pieces: vec![value],
        });
    }

    /// A thread or memory pool under its parent row.
    fn sub_row(&mut self, left: impl Into<String>, right: impl Into<String>, colour: [u8; 3]) {
        self.y += ROW - 2.0;
        let end = self.width - PAD;
        self.items.push(Item::Rect { x: PAD, y: self.y - 7.0, w: 5.0, h: 5.0, r: 2.5, fill: Fill::Solid(colour) });
        self.items.push(Item::Text {
            x: PAD + 12.0, y: self.y, align: Align::Left, max: end - PAD - 104.0,
            pieces: vec![piece(left, 12.0, Weight::Regular, self.t.sub)],
        });
        self.items.push(Item::Text {
            x: end, y: self.y, align: Align::Right, max: 84.0,
            pieces: vec![piece(right, 12.0, Weight::Semibold, self.t.sub)],
        });
    }

    /// A strip of figures side by side, each on a quiet ground of its own: a small caption, the figure with its
    /// unit, and what it is of. They share the card's width by their `share`s.
    fn tiles(&mut self, tiles: &[Tile]) {
        const GAP: f32 = 4.0;
        const HIGH: f32 = 48.0;
        let t = self.t;
        let shares = tiles.iter().map(|tile| tile.share).sum::<f32>().max(0.001);
        let room = self.width - 2.0 * self.pad - GAP * tiles.len().saturating_sub(1) as f32;
        let (mut x, y) = (self.pad, self.y + 2.0);
        for tile in tiles {
            let w = room * tile.share / shares;
            let (left, max) = (x + 4.0, w - 8.0);
            self.items.push(Item::Rect { x, y, w, h: HIGH, r: 6.0, fill: Fill::Solid(mix(t.plate, t.ink, 0.05)) });
            self.items.push(Item::Text {
                x: left, y: y + 13.0, align: Align::Left, max,
                pieces: vec![piece(tile.label.to_uppercase(), 11.0, Weight::Bold, t.dim)],
            });
            self.items.push(Item::Text {
                x: left, y: y + 30.0, align: Align::Left, max,
                pieces: vec![piece(tile.value.as_str(), 17.0, Weight::Semibold, tile.colour), piece(tile.unit, 12.0, Weight::Regular, t.sub)],
            });
            self.items.push(Item::Text {
                x: left, y: y + 43.0, align: Align::Left, max,
                pieces: vec![piece(tile.sub.as_str(), 11.0, Weight::Regular, t.dim)],
            });
            x += w + GAP;
        }
        self.y = y + HIGH;
    }

    fn section(&mut self, title: &str) {
        self.y += ROW + 8.0;
        let name = piece(title.to_uppercase(), 11.0, Weight::Bold, self.t.accent_text);
        let x = PAD + text_width(std::slice::from_ref(&name)) + 12.0;
        self.items.push(Item::Text { x: PAD, y: self.y, align: Align::Left, max: 0.0, pieces: vec![name] });
        self.items.push(Item::Rect { x, y: self.y - 5.0, w: self.width - PAD - x, h: 1.0, r: 0.0, fill: Fill::Solid(self.t.edge) });
    }

    /// A thin bar across the card: the parts laid on its track from the left (each a share of it), and a mark.
    fn meter(&mut self, parts: &[(f32, [u8; 3])], mark: Option<f32>) {
        let (x, w, y, h) = (self.pad, self.width - 2.0 * self.pad, self.y + 6.0, 5.0);
        self.items.push(Item::Rect { x, y, w, h, r: h / 2.0, fill: Fill::Solid(self.t.track) });
        let mut at = 0.0f32;
        for &(share, colour) in parts {
            let len = (share.clamp(0.0, 1.0 - at)) * w;
            if len >= 0.5 {
                self.items.push(Item::Rect { x: x + at * w, y, w: len, h, r: if at == 0.0 { h / 2.0 } else { 0.0 }, fill: Fill::Solid(colour) });
            }
            at = (at + share).min(1.0);
        }
        if let Some(m) = mark {
            self.items.push(Item::Rect { x: x + m.clamp(0.0, 1.0) * w - 1.0, y: y - 2.0, w: 2.0, h: h + 4.0, r: 0.0, fill: Fill::Solid(self.t.ink) });
        }
        self.y += 8.0;
    }

    /// Full rolling trace. The dashed guide stays at 16.7 ms as the scale expands to fit long frames.
    fn graph(&mut self, times: &[f32]) {
        let (x, w, y, h) = (self.pad, self.width - 2.0 * self.pad, self.y + 4.0, if self.compact { 29.0 } else { 40.0 });
        let t = self.t;
        let guide = BUDGET_60;
        // A single streaming hitch should leave the ordinary frames legible.
        // The clipped peak still gets the warning colour and the minute's
        // longest time below the graph still reports its full duration.
        let mut sorted = times.to_vec();
        let median = if times.is_empty() { guide } else { *sorted.select_nth_unstable_by(times.len() / 2, f32::total_cmp).1 };
        let top = times.iter().copied().fold(2.0 * guide, f32::max).min((2.5 * median).max(2.0 * guide));
        let reference = y + h * (1.0 - guide / top);
        self.items.push(Item::Rect { x, y: y - 2.0, w, h: h + 4.0, r: 4.0, fill: Fill::Solid(mix(t.plate, t.ink, 0.035)) });
        let mut tick = x + 5.0;
        while tick < x + w - 60.0 {
            self.items.push(Item::Rect { x: tick, y: reference, w: 5.0, h: 1.0, r: 0.0, fill: Fill::Solid(mix(t.plate, t.ink, 0.25)) });
            tick += 10.0;
        }
        self.items.push(Item::Text {
            x: x + w - 5.0, y: reference.clamp(y + 7.0, y + h - 7.0) + 4.0, align: Align::Right, max: 50.0,
            pieces: vec![piece("16.7ms", 11.0, Weight::Regular, t.dim)],
        });
        if !times.is_empty() {
            let samples = times.iter().map(|&ms| {
                let colour = if ms > 2.0 * median { t.bad } else if ms > 1.5 * median { t.warn } else { t.accent_text };
                ((ms / top).clamp(0.0, 1.0), colour)
            }).collect();
            self.items.push(Item::Trace { x: x + 3.0, y, w: w - 58.0, h, samples });
        }
        self.y += h + if self.compact { 8.0 } else { 12.0 };
    }

    fn card(mut self) -> Card {
        self.y += if self.compact { 10.0 } else { 14.0 };
        Card { width: self.width, height: self.y, items: self.items }
    }
}

/// A figure of the compact card's strip ([`Layout::tiles`]).
struct Tile {
    label: String,
    value: String,
    unit: &'static str,
    /// What the figure is of, under it.
    sub: String,
    colour: [u8; 3],
    /// Its part of the strip's width against the others'.
    share: f32,
}

/// The release the launcher names (`VICITY_RELEASE`, from version.txt); a build of the tree without one.
fn release() -> String {
    match std::env::var("VICITY_RELEASE").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
        Some(v) => format!("v{}", v.trim_start_matches('v')),
        None => "dev build".to_owned(),
    }
}

/// The figures of a snapshot: the last second's rate and mean frame time, and the presented rate while frame
/// generation runs.
struct Figures {
    rate: Option<f32>,
    mean_ms: Option<f32>,
    presented: Option<(f64, f64)>,
}

// The last SDK multiplier describes one present. Count actual generated pictures
// across the sample instead, including frames when generation paused.
fn measured_generation(all: u64, generated: u64, seconds: f64) -> Option<(f64, f64)> {
    (generated > 0 && seconds > 0.0 && all >= generated).then(|| (all as f64 / seconds, generated as f64 / seconds))
}

fn figures(s: &Snapshot) -> Figures {
    let (mut n, mut sum) = (0u32, 0.0f32);
    for &ms in s.times.iter().rev() {
        if sum >= 1000.0 {
            break;
        }
        (n, sum) = (n + 1, sum + ms);
    }
    Figures {
        rate: (n > 0).then(|| n as f32 * 1000.0 / sum),
        mean_ms: (n > 0).then(|| sum / n as f32),
        presented: s.presented,
    }
}

/// The title's rate, plus what the swap chain was given while frame generation runs.
fn rate_pieces(f: &Figures, t: &Theme, size: f32) -> Vec<Piece> {
    // When FG is active use one common time interval for all three counts.
    let real = f.presented.map(|(all, generated)| (all - generated) as f32).or(f.rate);
    let mut v = vec![
        piece(real.map_or("-".to_owned(), |r| format!("{r:.0}")), size, Weight::Bold, t.accent_text),
        piece(if f.presented.is_some() { " real" } else { " FPS" }, 12.0, Weight::Bold, t.sub),
    ];
    if let Some((shown, _)) = f.presented {
        v.push(piece(format!("  {shown:.0}"), 17.0, Weight::Semibold, t.ink));
        v.push(piece(" total", 12.0, Weight::Regular, t.sub));
    }
    v
}

/// Match the benchmark's percentile (vicity-gate board::nearest_rank) over
/// this panel's own rolling window. Select in linear time on its worker.
fn low(times: &[f32], share: f64) -> Option<(f32, f32)> {
    if times.len() < 100 {
        return None;
    }
    let mut values = times.to_vec();
    let k = ((values.len() as f64 * (1.0 - share)).floor() as usize).min(values.len() - 1);
    let ms = *values.select_nth_unstable_by(k, f32::total_cmp).1;
    Some((1000.0 / ms.max(0.001), ms))
}

// Rounded to the microsecond, matching vicity-gate board::within_60hz_pct.
const BUDGET_60: f32 = 16.667;

/// Count real frame intervals. A generator's inserted presents never
/// contribute to the share that fits in a 60 Hz refresh.
fn within_budget(times: &[f32]) -> Option<f32> {
    if times.len() < 100 {
        return None;
    }
    let made = times.iter().filter(|&&ms| ms <= BUDGET_60).count();
    Some(100.0 * made as f32 / times.len() as f32)
}

/// Never display a perfect run if even a single interval missed.
fn show_budget(pct: f32, places: usize) -> String {
    let number = format!("{pct:.places$}");
    if pct < 100.0 && number.starts_with("100") { "<100".to_owned() } else { number }
}

fn rate_and_time((rate, ms): (f32, f32)) -> String {
    format!("{rate:.0} fps  {ms:.1} ms")
}

/// The frames of the last `ms` of `times` (newest last).
fn last_ms(times: &[f32], ms: f32) -> &[f32] {
    let mut sum = 0.0;
    let mut from = times.len();
    while from > 0 && sum < ms {
        from -= 1;
        sum += times[from];
    }
    &times[from..]
}

/// A measured share in percent as a tile's figure and unit; a dash where nothing was measured (never a guess).
fn percent(v: Option<f32>) -> (String, &'static str) {
    match v {
        Some(v) => (format!("{v:.0}"), "%"),
        None => ("-".to_owned(), ""),
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// A size as the pools' rows give it: GB with a decimal from 1 GB on, else MB.
fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
}

/// A name cut to `max` characters.
fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The major version of a runtime's version ("4.1.2" -> "4").
fn major(v: &str) -> String {
    v.trim().split('.').next().unwrap_or("?").to_owned()
}

/// Only a successful dispatch identifies which upscaler produced a picture.
fn upscaler(answer: Option<&crate::dlss::Answer>, t: &Theme) -> (String, [u8; 3]) {
    let Some(a) = answer else {
        return (if crate::dlss::on() { "no dispatch" } else { "Off" }.to_owned(), t.dim);
    };
    let name = match a.upscaler {
        crate::dlss::DLSS => "DLSS",
        crate::dlss::XESS => "XeSS",
        crate::dlss::FSR => "FSR",
        _ => return ("unknown".to_owned(), t.dim),
    };
    (a.version.as_deref().map_or_else(|| name.to_owned(), |v| format!("{name} {v}")), t.good)
}

fn pixels([w, h]: [u32; 2]) -> String {
    format!("{w}x{h}")
}

/// The upscaler can feed a plane that is scaled again before presentation.
fn dimensions(l: &mut Layout, render: [u32; 2], upscale: [u32; 2], output: Option<[u32; 2]>) {
    let ink = l.t.ink;
    if !render.contains(&0) {
        l.row("Render", pixels(render), ink);
    }
    if !upscale.contains(&0) && upscale != render && Some(upscale) != output {
        l.row("Upscaled", pixels(upscale), ink);
    }
    if let Some(size) = output.filter(|s| !s.contains(&0)) {
        l.row("Output", pixels(size), ink);
    }
}

fn xess_label(asked: u32, proxy: bool, shown: u32, version: &str) -> String {
    if shown > 1 {
        if shown != asked {
            return format!("XeSS {shown}x ({asked}x requested)");
        }
        let suffix = if version.is_empty() { String::new() } else { format!(" v{version}") };
        return format!("XeSS {shown}x{suffix}");
    }
    let state = if proxy { "waiting" } else { "unavailable" };
    format!("XeSS {asked}x {state}")
}

/// Frame generation as presented now, with requested fallback information.
fn frame_gen(t: &Theme, xess: Option<&(String, u32)>) -> (String, [u8; 3]) {
    let each = crate::dlssfg::generated_each();
    if let Some((v, shown)) = xess {
        return (xess_label(crate::xefg::asked(), true, *shown, v), t.good);
    }
    match crate::dlssfg::running() {
        // VICITY_FG_LABEL: the launcher names a DLSS-G stand-in (ANR through OptiScaler) so the panel does not say DLSS.
        Some(crate::dlssfg::Generator::Dlss) if each > 0 => {
            let name = std::env::var("VICITY_FG_LABEL").unwrap_or_else(|_| "DLSS".to_owned());
            (format!("{name} {}x", each + 1), t.good)
        }
        Some(crate::dlssfg::Generator::Mv) if each > 0 => (format!("MV {}x", each + 1), t.good),
        Some(_) if each > 0 => {
            let v = crate::dlssfg::fsr_version();
            (format!("FSR {} ({v}) {}x", major(&v), each + 1), t.good)
        }
        _ if crate::xefg::on() => (xess_label(crate::xefg::asked(), crate::xefg::presents(), 0, ""), t.dim),
        _ => ("off".to_owned(), t.dim),
    }
}

/// The shaders: being compiled now and queued, while any are.
fn shaders_now() -> Option<String> {
    let [_, _, making, waiting] = crate::pipeline::host_counts();
    (waiting > 0).then(|| {
        vicity_core::i18n::format("perf.compiling_detail", &[&making, &waiting.saturating_sub(making)])
    })
}

/// The card for the panel's state.
fn card_of(s: &Snapshot) -> Card {
    let f = figures(s);
    card_with_rates(s, &f)
}

fn card_with_rates(s: &Snapshot, f: &Figures) -> Card {
    match s.mode {
        Mode::FpsOnly => {
            let t = theme();
            let pieces = rate_pieces(f, t, 24.0);
            let width = PAD + text_width(&pieces) + PAD + 2.0;
            Card { width, height: 44.0, items: vec![Item::Text { x: PAD, y: 31.0, align: Align::Left, max: 0.0, pieces }] }
        }
        Mode::Detailed => detailed(s, f),
        _ => compact(s, f),
    }
}

/// The compact card: what a player's report needs.
fn compact(s: &Snapshot, f: &Figures) -> Card {
    let threads = super::threads::figures(sampling);
    let mut l = compact_head(s, f, threads.as_ref());
    let t = l.t;
    vram(&mut l, false);
    l.row("RAM (game)", format!("{:.1} GB", gb(crate::host::private_resident())), t.ink);
    picture_rows(&mut l, false, f);
    if let Some(now) = shaders_now() {
        l.row(&format!("Shaders {}", vicity_core::i18n::text("perf.compiling")), now, t.warn);
    }
    l.card()
}

fn compact_head(s: &Snapshot, f: &Figures, threads: Option<&super::threads::Figures>) -> Layout {
    let mut l = Layout::new(Mode::Compact);
    let t = l.t;
    l.head(f);
    l.graph(&s.times);
    // The 1% low of the last ten seconds, and the measured loads: the card's 3D engine as this process uses it, and
    // the process's share of all logical processors. A busy card is the usual state in play, so only the
    // processor's figure warns.
    let recent = last_ms(&s.minute, 10_000.0);
    let low10 = low(recent, 0.01);
    let adapter = threads.and_then(|f| f.board?.load);
    let (label, sub, (gpu, gpu_unit)) = match (threads.and_then(|f| f.gpu), adapter) {
        (Some(v), _) => ("GPU 3D", "game", percent(Some(v))),
        (_, Some(v)) => ("GPU", "whole card", percent(Some(v))),
        _ => ("≤16.7ms", "last 10 s", within_budget(recent)
            .map_or_else(|| percent(None), |v| (show_budget(v, 0), "%"))),
    };
    let cpu = threads.map(|f| f.process);
    let (cpu_text, cpu_unit) = percent(cpu);
    let measured = |unit: &str| if unit.is_empty() { t.dim } else { t.ink };
    l.tiles(&[
        Tile {
            label: vicity_core::i18n::text("perf.1pct_low").to_owned(),
            value: low10.map_or("-".to_owned(), |(rate, _)| format!("{rate:.0}")),
            unit: if low10.is_some() { " fps" } else { "" },
            sub: low10.map_or("last 10 s".to_owned(), |(_, ms)| format!("{ms:.1}ms / 10s")),
            colour: if low10.is_some() { t.ink } else { t.dim },
            share: 1.4,
        },
        Tile { label: label.to_owned(), value: gpu, unit: gpu_unit, sub: sub.to_owned(), colour: measured(gpu_unit), share: 1.0 },
        Tile {
            label: "CPU".to_owned(),
            value: cpu_text,
            unit: cpu_unit,
            sub: "all cores".to_owned(),
            colour: if cpu.is_some_and(|c| c >= 90.0) { t.warn } else { measured(cpu_unit) },
            share: 1.0,
        },
    ]);
    l
}

/// The card's memory: in use against the budget, and the stacked meter of the layer's pools (detailed: a row for
/// each).
fn vram(l: &mut Layout, detailed: bool) {
    let t = l.t;
    let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) else {
        l.row("VRAM", "-", t.dim);
        return;
    };
    let (budget, used) = (g[0][0], g[0][1]);
    let over = if used > budget { t.warn } else { t.ink };
    if detailed {
        let target = crate::cardmem::figures().map_or(budget, |f| f.target());
        l.row("VRAM used / target / budget", format!("{:.1} / {:.1} / {:.1} GB", gb(used), gb(target), gb(budget)), over);
    } else {
        l.row("VRAM", format!("{:.1} / {:.1} GB", gb(used), gb(budget)), over);
    }
    if detailed {
        pools(l, budget, used);
    } else if budget > 0 {
        // No pool legend in compact mode. Show only the fraction of the card budget in use.
        l.meter(&[(used as f32 / budget as f32, if used > budget { t.warn } else { t.accent_text })], None);
    }
    if detailed && g[1][1] >= 1 << 29 {
        let over = if g[1][1] > g[1][0] { t.warn } else { t.ink };
        l.row(vicity_core::i18n::text("perf.shared"), format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])), over);
    }
}

/// The free space of the layer's heaps, what is under [`ROW_LEAST`] together, and the card's memory no pool names.
const FREE: [u8; 3] = [112, 132, 162];
const OTHER: [u8; 3] = [136, 140, 150];
const UNNAMED: [u8; 3] = [84, 92, 110];

/// A pool with less than this on the card has no row of its own.
const ROW_LEAST: u64 = 64 << 20;

/// The card's memory by the layer's pools: a bar of the pools and the free space of the layer's heaps stacked,
/// largest first, and the memory no pool names after them, on a scale whose whole width is the larger of `budget`
/// and `used` (or of what the pools hold), with a mark at the budget; detailed, then a row for each of these of
/// [`ROW_LEAST`] or more, largest first, its name in its colour and its size, and the smaller ones in one row.
fn pools(l: &mut Layout, budget: u64, used: u64) {
    use crate::hostmem::Place;
    let a = crate::hostmem::now();
    let mut parts: Vec<(&str, u64, [u8; 3])> = a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
    if a.free[Place::Card as usize] > 0 {
        parts.push((vicity_core::i18n::text("perf.heaps_free"), a.free[Place::Card as usize], FREE));
    }
    parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
    let named = a.total(Place::Card);
    let unnamed = used.saturating_sub(named);
    let scale = budget.max(used).max(named).max(1) as f32;
    let share = |bytes: u64| bytes as f32 / scale;
    let stacked: Vec<(f32, [u8; 3])> = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
    l.meter(&stacked, Some(share(budget)));
    if unnamed > 0 {
        let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
        parts.insert(at, (vicity_core::i18n::text("perf.unnamed_vram"), unnamed, UNNAMED));
    }
    let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
    parts.retain(|p| p.1 >= ROW_LEAST);
    if small > 0 {
        parts.push((vicity_core::i18n::text("perf.smaller_pools"), small, OTHER));
    }
    for (name, bytes, c) in parts {
        let c = if c == UNNAMED { l.t.dim } else { l.t.text_in(c) };
        l.sub_row(name, size(bytes), c);
    }
}

/// F3 and the log use the same snapshot of the measured picture.
fn picture_rows(l: &mut Layout, detailed: bool, f: &Figures) {
    let t = l.t;
    let answer = crate::dlss::answering();
    let (render, upscale) = answer.as_ref().map_or_else(|| (crate::draw::world_size(), [0; 2]), |a| {
        ([a.widths[0], a.heights[0]], [a.widths[1], a.heights[1]])
    });
    let output = super::output_size().map(|(w, h)| [w, h]);
    dimensions(l, render, upscale, output);
    let (up, c) = upscaler(answer.as_ref(), t);
    let native_aa = !render.contains(&0) && render == upscale;
    l.row(if native_aa { "Native AA" } else { "Upscaler" }, &up, c);
    if detailed && !native_aa && !render.contains(&0) && !upscale.contains(&0) {
        let ratio = f64::from(upscale[0]) / f64::from(render[0]);
        let mode = match answer.as_ref().map(|a| a.upscaler) {
            Some(crate::dlss::XESS) => crate::xess::mode().unwrap_or("?"),
            _ => crate::caption::mode_by_ratio(ratio),
        };
        l.row("Upscaler mode", format!("{mode} {ratio:.2}x"), t.ink);
    }
    let xess = crate::xefg::status();
    let (fg, c) = frame_gen(t, xess.as_ref());
    l.row(if detailed { "Frame generation" } else { "FG" }, &fg, c);
    if let Some((_, generated)) = f.presented {
        l.row("Generated", format!("+{generated:.0} fps"), t.ink);
    }

    // Only the sampler thread writes this, and only on a change of state.
    type PictureKey = ([u32; 2], [u32; 2], Option<[u32; 2]>, u32, u32);
    thread_local! {
        static LAST: std::cell::Cell<Option<PictureKey>> = const { std::cell::Cell::new(None) };
    }
    let shown = xess.as_ref().map_or(0, |(_, n)| *n);
    let key = (render, upscale, output, answer.as_ref().map_or(0, |a| a.upscaler), shown);
    if LAST.replace(Some(key)) != Some(key) {
        tracing::info!(
            ?render, ?upscale, ?output, upscaler = %up, frame_generation = %fg,
            xess_requested = crate::xefg::asked(), xess_presented = shown,
            "performance overlay: picture"
        );
    }
}

/// The detailed card: the compact one's figures, and the PC, the lows of the last minute, the threads, the card's
/// memory by pools and the picture's other settings.
fn detailed(s: &Snapshot, f: &Figures) -> Card {
    detailed_with(s, f, super::threads::figures(sampling))
}

fn detailed_with(s: &Snapshot, f: &Figures, threads: Option<super::threads::Figures>) -> Card {
    let mut l = Layout::new(Mode::Detailed);
    let t = l.t;
    l.head(f);
    l.graph(&s.times);
    l.y -= 4.0;
    let lows = [("perf.1pct_low", 0.01), ("perf.01pct_low", 0.001)];
    for (key, share) in lows {
        match low(&s.minute, share) {
            Some(v) => l.row(&format!("{} (1 min)", vicity_core::i18n::text(key)), rate_and_time(v), t.ink),
            None => l.row(&format!("{} (1 min)", vicity_core::i18n::text(key)), "-", t.dim),
        }
    }
    if let Some(pct) = within_budget(&s.minute) {
        l.row("Frames ≤16.7 ms (1 min)", format!("{}%", show_budget(pct, 1)), t.ink);
    }
    match s.minute.iter().copied().fold(None, |m: Option<f32>, v| Some(m.map_or(v, |m| m.max(v)))) {
        Some(ms) if s.minute.len() >= 100 => l.row(vicity_core::i18n::text("perf.longest"), rate_and_time((1000.0 / ms.max(0.001), ms)), t.sub),
        _ => l.row(vicity_core::i18n::text("perf.longest"), "-", t.dim),
    }

    l.section("Frame");
    let copied = f32::from_bits(COPIED.load(Ordering::Relaxed));
    if let Some(gpu) = threads.as_ref().and_then(|f| f.gpu) {
        l.row("GPU 3D engine (game)", format!("{gpu:.0}%"), t.ink);
    }
    if let Some(board) = threads.as_ref().and_then(|f| f.board) {
        let mut parts = Vec::new();
        if let Some(load) = board.load { parts.push(format!("{load:.0}%")); }
        if let Some(mhz) = board.mhz { parts.push(format!("{mhz} MHz")); }
        if !parts.is_empty() { l.row("GPU (whole card)", parts.join("  ·  "), t.ink); }
        if let (Some(w), Some(c)) = (board.watts, board.hotspot) {
            l.row("Board / hotspot", format!("{w:.0} W  ·  {c:.0} °C"), t.sub);
        }
    }
    match &threads {
        Some(th) => {
            l.row("CPU (game)", format!("{:.0}% of all cores", th.process), if th.process >= 90.0 { t.warn } else { t.ink });
            let mut shown: Vec<&super::threads::Busy> = th.top.iter().collect();
            if let Some(sub) = th.submitter.as_ref().filter(|sub| !th.top.iter().any(|b| b.id == sub.id)) {
                shown.push(sub);
            }
            for b in shown {
                let c = if b.percent >= 90.0 { t.warn } else { t.sub };
                l.sub_row(cut(&b.name, 28), format!("{:.0}%", b.percent), c);
            }
        }
        None => l.row("CPU (game)", "-", t.dim),
    }
    // The title's memory the frame line copied, not a load of the card: a row of its own.
    if !copied.is_nan() {
        l.row("Memory copied per frame", format!("{copied:.0} MB"), t.ink);
    }

    l.section("Memory");
    vram(&mut l, true);
    let (used, total) = system_ram();
    l.row("RAM (game)", format!("{:.1} GB", gb(crate::host::private_resident())), t.ink);
    l.row("RAM (system)", format!("{:.1} / {:.0} GB  {:.0}%", gb(used), gb(total), used as f64 * 100.0 / total.max(1) as f64), t.ink);

    l.section("Picture");
    picture_rows(&mut l, true, f);
    let (builds, host_rt) = crate::rt::activity();
    let rt_on = builds != RT_SEEN.swap(builds, Ordering::Relaxed);
    let rt = match (rt_on, host_rt) {
        (true, _) => ("on", t.good),
        (false, true) => ("idle", t.dim),
        (false, false) => ("off", t.dim),
    };
    l.row("Ray tracing", rt.0, rt.1);
    // Anti-Lag 2: on, with the driver's per-frame updates (they grow while it works, in the world only: the update
    // runs at the start of each simulation tick).
    let al = match crate::antilag::status() {
        (true, true, n) => (format!("on ({n})"), t.good),
        (true, false, _) => ("not in driver".to_owned(), t.dim),
        _ => ("off".to_owned(), t.dim),
    };
    l.row("Anti-Lag 2", al.0, al.1);
    if let Ok(console) = std::env::var("VICITY_CONSOLE_SHOWN") {
        l.row("Profile", console, t.ink);
    }

    l.section("Shaders");
    let [made, loaded, _, _] = crate::pipeline::host_counts();
    l.row(vicity_core::i18n::text("perf.pipelines"), format!("{}", made + loaded), t.ink);
    if let Some((ready, total)) = crate::pipeline::graphics_coverage() {
        l.row("Graphics ready at first use", format!("{ready} / {total}"), t.sub);
    }
    if let Some(now) = shaders_now() {
        l.row(vicity_core::i18n::text("perf.compiling"), now, t.warn);
    }
    // The performance log's marks (Ctrl+F3), once there is one.
    let marks = crate::perflog::marks();
    if marks > 0 {
        l.row("Log marks (Ctrl+F3)", format!("{marks}"), t.ink);
    }

    l.section("System");
    l.row("CPU", cut(cpu_name(), 34), t.ink);
    let gpu = crate::host::host().map(|h| h.adapter_name()).unwrap_or_default();
    l.row("GPU", cut(gpu.trim(), 34), t.ink);
    let (sticks, latency) = memory_kind();
    l.row("Memory", latency.map_or(sticks.to_owned(), |ns| format!("{sticks}  {ns:.0} ns latency")), t.ink);
    l.row("Session", session(), t.ink);
    l.card()
}

/// The ray-tracing build count at the card's last making ([`crate::rt::activity`]).
static RT_SEEN: AtomicU64 = AtomicU64::new(0);

use sampler::Snapshot;


/// A pool's colour, distinct from the others' on the panel's dark
/// ground.
fn colour(pool: crate::hostmem::Pool) -> [u8; 3] {
    use crate::hostmem::Pool;
    match pool {
        Pool::Streamed => [86, 156, 255],
        Pool::Textures => [255, 146, 72],
        Pool::Copies => [225, 174, 141],
        Pool::FedHeap => [236, 206, 76],
        Pool::Geometry => [184, 124, 255],
        Pool::RayTracing => [255, 98, 124],
        Pool::Bind => [136, 182, 230],
        Pool::FrameGen => [244, 124, 206],
        Pool::Sharpen => [240, 181, 215],
        Pool::Upload => [245, 188, 87],
        Pool::ReadBack => [204, 164, 126],
        Pool::Diagnostics => [164, 164, 196],
        Pool::AliasPool => [226, 232, 120],
    }
}

/// The CPU's brand name (CPUID), trimmed of core counts.
fn cpu_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let mut raw = [0u8; 48];
        for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            // CPUID leaves of the brand string exist on every x86-64 CPU this runs on.
            let r = std::arch::x86_64::__cpuid(leaf);
            raw[i * 16..i * 16 + 4].copy_from_slice(&r.eax.to_le_bytes());
            raw[i * 16 + 4..i * 16 + 8].copy_from_slice(&r.ebx.to_le_bytes());
            raw[i * 16 + 8..i * 16 + 12].copy_from_slice(&r.ecx.to_le_bytes());
            raw[i * 16 + 12..i * 16 + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
        let s = String::from_utf8_lossy(&raw).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_owned();
        let s = s.replace("(R)", "").replace("(TM)", "").replace("CPU", "");
        let s = s.split_whitespace().filter(|w| !w.ends_with("-Core") && *w != "Processor").collect::<Vec<_>>();
        s.join(" ")
    })
}

/// How long the game has run: since this process was made (its creation time), as h:mm:ss.
fn session() -> String {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    static STARTED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let mut now = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: fills a FILETIME.
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let now = ticks(now);
    let started = *STARTED.get_or_init(|| {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: our own process's times, into four FILETIMEs.
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut made, &mut ended, &mut kernel, &mut user) } != 0;
        if ok && ticks(made) <= now { ticks(made) } else { now }
    });
    let secs = now.saturating_sub(started) / 10_000_000;
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// The PC's memory sticks from the firmware's SMBIOS tables ("4x DDR4 3600 MT/s"), read once, and the
/// memory's latency once measured on a thread of its own (a pointer chase through 64 MB), None until then.
fn memory_kind() -> (&'static str, Option<f64>) {
    static KIND: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LATENCY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let kind = KIND.get_or_init(|| {
        std::thread::Builder::new()
            .name("vicity ram latency".to_owned())
            .spawn(|| LATENCY.store(chase_ns().to_bits(), std::sync::atomic::Ordering::Relaxed))
            .ok();
        smbios_sticks().unwrap_or_else(|| "RAM".to_owned())
    });
    let ns = f64::from_bits(LATENCY.load(std::sync::atomic::Ordering::Relaxed));
    (kind, (ns > 0.0).then_some(ns))
}

/// SMBIOS type 17 (memory device) records: count of populated sticks, their type and configured speed.
fn smbios_sticks() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    // SAFETY: a size query, then the table into a buffer of that size.
    let len = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if len < 8 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    if unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr().cast(), len) } != len {
        return None;
    }
    parse_sticks(&buf[8..])
}

/// [`smbios_sticks`] on the structure table (after the 8-byte RawSMBIOSData header).
fn parse_sticks(table: &[u8]) -> Option<String> {
    let word = |b: &[u8], at: usize| b.get(at..at + 2).map(|w| u16::from_le_bytes([w[0], w[1]]));
    let (mut count, mut kind, mut speed) = (0u32, 0u8, 0u32);
    let mut at = 0;
    while at + 4 <= table.len() {
        let (ty, size) = (table[at], usize::from(table[at + 1]));
        if ty == 127 || size < 4 || at + size > table.len() {
            break;
        }
        let s = &table[at..at + size];
        // Size 0 is an empty slot; 0xFFFF unknown.
        if ty == 17 && word(s, 0x0C).is_some_and(|z| z != 0 && z != 0xFFFF) {
            count += 1;
            kind = s.get(0x12).copied().unwrap_or(kind);
            let configured = word(s, 0x20).filter(|&v| v != 0 && v != 0xFFFF).map(u32::from);
            let rated = word(s, 0x15).filter(|&v| v != 0 && v != 0xFFFF).map(u32::from);
            speed = speed.max(configured.or(rated).unwrap_or(0));
        }
        // The strings after the formatted part end with two zero bytes.
        let mut end = at + size;
        while end + 1 < table.len() && !(table[end] == 0 && table[end + 1] == 0) {
            end += 1;
        }
        at = end + 2;
    }
    let name = match kind {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        _ => "RAM",
    };
    (count > 0).then(|| if speed > 0 { format!("{count}x {name} {speed} MT/s") } else { format!("{count}x {name}") })
}

/// Nanoseconds a load takes from main memory: one random cycle through 64 MB (past every cache), the
/// best of three passes of a million dependent loads.
fn chase_ns() -> f64 {
    const N: usize = 16 << 20;
    let mut next: Vec<u32> = (0..N as u32).collect();
    // Sattolo's shuffle: one cycle through every slot.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for i in (1..N).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        next.swap(i, (seed % i as u64) as usize);
    }
    let mut at = 0u32;
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = std::time::Instant::now();
        for _ in 0..1_000_000 {
            at = next[at as usize];
        }
        best = best.min(t.elapsed().as_secs_f64() * 1e9 / 1e6);
    }
    std::hint::black_box(at);
    best
}

/// The PC's physical memory: (used, total) bytes.
fn system_ram() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a sized structure filled by the system.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (0, 0);
    }
    (m.ullTotalPhys.saturating_sub(m.ullAvailPhys), m.ullTotalPhys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xess_modes_keep_real_totals_and_requested_values_separate() {
        for shown in 2u32..=4 {
            let label = xess_label(shown, true, shown, "3.0.2");
            assert_eq!(label, format!("XeSS {shown}x v3.0.2"));
            let count = u64::from(shown) * 40;
            assert_eq!(measured_generation(count, count - 40, 1.0), Some((count as f64, (count - 40) as f64)));
        }
        assert_eq!(xess_label(4, true, 2, "3.0.2"), "XeSS 2x (4x requested)");
        assert_eq!(xess_label(3, false, 0, ""), "XeSS 3x unavailable");
        assert_eq!(xess_label(2, true, 0, ""), "XeSS 2x waiting");
        assert_eq!(measured_generation(61, 21, 1.0), Some((61.0, 21.0)));
        assert_eq!(measured_generation(40, 0, 1.0), None);
        assert_eq!(measured_generation(0, 1, 1.0), None);
    }

    #[test]
    fn picture_dimensions_keep_distinct_planes_and_omit_unknowns() {
        let rows = |render, upscale, output| {
            let mut l = Layout::new(Mode::Compact);
            dimensions(&mut l, render, upscale, output);
            l.items.into_iter().filter_map(|item| match item {
                Item::Text { pieces, .. } => Some(pieces[0].text.clone()),
                _ => None,
            }).collect::<Vec<_>>()
        };
        assert_eq!(rows([0, 0], [0, 0], Some([1920, 1080])), ["Output", "1920x1080"]);
        assert_eq!(rows([2560, 1440], [2560, 1440], Some([3840, 2160])),
            ["Render", "2560x1440", "Output", "3840x2160"]);
        assert_eq!(rows([1920, 1088], [2560, 1440], Some([2560, 1440])), ["Render", "1920x1088", "Output", "2560x1440"]);
        assert_eq!(rows([1280, 720], [1920, 1080], Some([3840, 2160])),
            ["Render", "1280x720", "Upscaled", "1920x1080", "Output", "3840x2160"]);
    }

    #[test]
    fn states_cycle_and_start_from_the_environment() {
        assert_eq!(first_state(None), 0);
        assert_eq!(first_state(Some("0")), 0);
        assert_eq!(first_state(Some("1")), 1);
        assert_eq!(first_state(Some(" detail ")), 2);
        assert_eq!(first_state(Some("fps")), 3);
        let cycle: Vec<Mode> = (1..=5).map(Mode::of).collect();
        assert_eq!(cycle, [Mode::Compact, Mode::Detailed, Mode::FpsOnly, Mode::Hidden, Mode::Compact]);
    }

    #[test]
    fn lows_match_benchmark_percentiles_and_respect_the_time_window() {
        let mut times = vec![10.0f32; 990];
        times.extend([40.0f32; 10]);
        let (rate, ms) = low(&times, 0.01).expect("enough frames");
        assert_eq!(ms, 40.0);
        assert_eq!(rate, 25.0);
        assert_eq!(low(&times[..50], 0.01), None);
        assert_eq!(last_ms(&times, 100.0).len(), 3);
        assert_eq!(last_ms(&[], 100.0).len(), 0);
        times[999] = 250.0;
        assert_eq!(low(&times, 0.01), Some((25.0, 40.0)));
        assert_eq!(low(&times, 0.001), Some((4.0, 250.0)));
        assert_eq!(within_budget(&times), Some(99.0));
        assert_eq!(within_budget(&times[..99]), None);
        assert_eq!(within_budget(&[BUDGET_60; 100]), Some(100.0));
        assert_eq!(within_budget(&[16_667f32 / 1000.0; 100]), Some(100.0));
        assert_eq!(within_budget(&[16_668f32 / 1000.0; 100]), Some(0.0));
        assert_eq!(show_budget(100.0 * 599.0 / 600.0, 0), "<100");
        assert_eq!(show_budget(100.0 * 3599.0 / 3600.0, 1), "<100");
        assert_eq!(show_budget(100.0, 1), "100.0");
    }

    #[test]
    fn one_hitch_does_not_flatten_the_trace_or_invent_gpu_load() {
        let mut s = sample();
        s.times.fill(16.0);
        s.times[0] = 1000.0;
        let f = Figures { rate: Some(51.0), mean_ms: Some(19.6), presented: None };
        let card = compact_head(&s, &f, None).card();
        let mut trace = false;
        let mut budget = false;
        for item in &card.items {
            match item {
                Item::Trace { samples, .. } => {
                    trace = true;
                    assert_eq!(samples[0].0, 1.0);
                    assert!(samples[1].0 > 0.3);
                }
                Item::Text { pieces, .. } => {
                    assert!(!pieces.iter().any(|p| p.text == "GPU 3D"));
                    budget |= pieces.iter().any(|p| p.text == "≤16.7MS");
                }
                _ => {}
            }
        }
        assert!(trace && budget);
    }

    #[test]
    fn loads_are_measured_figures_or_a_dash() {
        assert_eq!(percent(None), ("-".to_owned(), ""));
        assert_eq!(percent(Some(76.4)), ("76".to_owned(), "%"));
    }

    #[test]
    fn tiles_share_the_cards_width_without_overlap() {
        let mut l = Layout::new(Mode::Compact);
        let tile = |share| Tile { label: "a".into(), value: "1".into(), unit: "%", sub: "b".into(), colour: [0; 3], share };
        l.tiles(&[tile(1.4), tile(1.0), tile(1.0)]);
        let plates: Vec<(f32, f32)> =
            l.items.iter().filter_map(|i| if let Item::Rect { x, w, .. } = i { Some((*x, *w)) } else { None }).collect();
        assert_eq!(plates.len(), 3);
        assert!((plates[0].0 - l.pad).abs() < 0.01);
        assert!(plates.windows(2).all(|p| p[1].0 >= p[0].0 + p[0].1 + 3.9));
        assert!((plates[2].0 + plates[2].1 - (l.width - l.pad)).abs() < 0.1);
        assert!(plates[0].1 > plates[1].1);
        // Every line of a tile is cut inside its plate.
        for item in &l.items {
            if let Item::Text { x, max, .. } = item {
                assert!(plates.iter().any(|&(px, pw)| *x > px && x + max < px + pw));
            }
        }
    }

    fn sample() -> Snapshot {
        let minute: Vec<f32> = (0..3000).map(|i| if i % 80 == 0 { 38.0 } else { 7.0 + (i % 7) as f32 * 0.4 }).collect();
        Snapshot { mode: Mode::Compact, times: minute[minute.len() - sampler::GRAPH..].to_vec(), minute, presented: Some((240.0, 120.0)) }
    }

    fn populated(s: &Snapshot, f: &Figures) -> Card {
        let loads = super::super::threads::Figures { process: 100.0, gpu: Some(100.0), ..Default::default() };
        let mut l = compact_head(s, f, Some(&loads));
        let t = l.t;
        l.row("VRAM", "12.8 / 13.7 GB", t.ink);
        l.meter(&[(12.8 / 13.7, t.accent_text)], None);
        l.row("RAM (game)", "26.3 GB", t.ink);
        dimensions(&mut l, [2560, 1440], [3840, 2160], Some([3840, 2160]));
        l.row("Upscaler", "FSR 4.1.2", t.good);
        l.row("FG", xess_label(2, true, 2, "3.0.2"), t.good);
        l.row("Generated", "+120 fps", t.ink);
        l.card()
    }

    #[test]
    fn compact_keeps_rates_units_and_window_at_fractional_scales() {
        let s = sample();
        let f = Figures { rate: Some(120.0), mean_ms: Some(8.3), presented: s.presented };
        let card = populated(&s, &f);
        assert!(card.width * card.height < 328.0 * 320.0 * 0.75);
        let mut saw = [false; 7];
        for item in &card.items {
            let Item::Text { pieces, max, .. } = item else { continue };
            let line = pieces.iter().map(|p| p.text.as_str()).collect::<String>();
            let lines = ["120 real  240 total", "38.0ms / 10s", "100%", "2560x1440", "3840x2160", "XeSS 2x v3.0.2", "+120 fps"];
            let Some(i) = lines.iter().position(|&v| v == line) else { continue };
            saw[i] = true;
            for scale in [1.0, 1.25, 1.375, 1.5, 1.625, 2.0] {
                let mut scaled = pieces.clone();
                for part in &mut scaled {
                    assert!(part.size >= 11.0);
                    part.size *= scale;
                }
                assert!(text_width(&scaled) <= *max * scale, "{line} at {scale}");
            }
        }
        assert_eq!(saw, [true; 7]);
    }

    #[test]
    fn corner_and_shader_cards_stay_separate_across_resizes() {
        use super::super::{CORNER_INSET, Place, available_width, card::shader_progress, fit_scale, top_x};
        let s = sample();
        let f = Figures { rate: Some(120.0), mean_ms: Some(8.3), presented: s.presented };
        let compact = populated(&s, &f);
        let detailed = Card { width: 360.0, height: 980.0, items: Vec::new() };
        let fps = Card { width: 174.0, height: 44.0, items: Vec::new() };
        for held in [false, true] {
            let shader = shader_progress(1234, 5678, held, "ETA 2 min".into());
            for (w, h) in [(960, 540), (1280, 720), (1365, 768), (1920, 1080), (2560, 1440), (3840, 2160)] {
                assert_eq!(available_width(Place::Top, w, false), w);
                assert_eq!(available_width(Place::Corner, w, false), w);
                for dpi in [96, 120, 144, 168, 192, 240, 288] {
                    let bounds = |card: &Card, place| {
                        let space = available_width(place, w, true);
                        let scale = fit_scale(card, space, h, dpi as f32 / 96.0);
                        let inset = (CORNER_INSET as f32 * scale).round() as u32;
                        let width = (card.width * scale).round() as u32;
                        assert!(width + 2 * inset <= space);
                        assert!((card.height * scale).round() as u32 + inset <= h);
                        (width, inset)
                    };
                    let (tw, ti) = bounds(&shader, Place::Top);
                    for corner in [&compact, &detailed, &fps] {
                        let (cw, ci) = bounds(corner, Place::Corner);
                        let x = top_x(w, tw, cw + 2 * ci);
                        assert!(ci + cw < x && x + tw + ti <= w, "{w}x{h} {dpi} dpi");
                        if cw + 2 * ci <= (w - tw) / 2 {
                            assert_eq!(x, (w - tw) / 2);
                        }
                    }
                }
            }
        }
    }

    fn adapter_sample() -> super::super::threads::Figures {
        super::super::threads::Figures {
            process: 31.0,
            board: Some(super::super::adlx::Board {
                load: Some(99.0), mhz: Some(3200), watts: Some(245.0), hotspot: Some(71.0),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn adapter_sample_identifies_its_scope_and_prefers_process_load() {
        let s = sample();
        let f = Figures { rate: Some(48.0), mean_ms: Some(20.8), presented: None };
        let mut loads = adapter_sample();
        for process in [None, Some(81.0)] {
            loads.gpu = process;
            let card = compact_head(&s, &f, Some(&loads)).card();
            let mut rows = Vec::new();
            for item in &card.items {
                let Item::Text { pieces, max, .. } = item else { continue };
                let line = pieces.iter().map(|p| p.text.as_str()).collect::<String>();
                if line == "whole card" {
                    for scale in [1.0, 1.25, 1.375, 1.5, 1.625, 2.0] {
                        let mut scaled = pieces.clone();
                        for part in &mut scaled { part.size *= scale; }
                        assert!(text_width(&scaled) <= *max * scale, "{line} at {scale}");
                    }
                }
                rows.push(line);
            }
            let shows = |s: &str| rows.iter().any(|r| r == s);
            assert_eq!(shows("whole card") && shows("99%"), process.is_none());
            assert_eq!(shows("game") && shows("81%"), process.is_some());
            assert!(rows.iter().all(|r| !r.ends_with(" total")));
        }
    }

    /// Set VICITY_CARD_PREVIEW to a directory. Only the compact generator fixture forces both rates.
    #[test]
    #[ignore]
    fn preview() {
        let Some(dir) = std::env::var_os("VICITY_CARD_PREVIEW") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = sample();
        let f = Figures { rate: Some(120.0), mean_ms: Some(8.3), presented: s.presented };
        second(12.0);
        for mode in [Mode::Compact, Mode::Detailed, Mode::FpsOnly] {
            s.mode = mode;
            let card = if mode == Mode::Compact {
                populated(&s, &f)
            } else {
                card_with_rates(&s, &Figures { rate: f.rate, mean_ms: f.mean_ms, presented: None })
            };
            for (w, h, dpi) in [(1280, 720, 96), (1280, 720, 144), (1280, 720, 192), (1920, 1080, 96), (2560, 1440, 96), (3840, 2160, 192)] {
                let scale = super::super::fit_scale(&card, w, h, dpi as f32 / 96.0);
                let p = card.raster(scale);
                let path = dir.join(format!("perf-{mode:?}-{w}x{h}-{dpi}dpi.bmp"));
                crate::overlay::card::write_bmp(&p, [235, 238, 242], &path);
            }
        }
        s.presented = None;
        s.mode = Mode::Compact;
        s.minute = (0..480).map(|i| if i % 27 == 0 { 28.0 } else { 15.0 + (i % 23) as f32 * 0.5 }).collect();
        s.times = s.minute[s.minute.len() - sampler::GRAPH..].to_vec();
        let f = Figures { rate: Some(48.0), mean_ms: Some(20.8), presented: None };
        let mut demo = compact_head(&s, &f, Some(&adapter_sample()));
        let ink = demo.t.ink;
        demo.row("VRAM", "9.4 / 14.2 GB", ink);
        demo.meter(&[(9.4 / 14.2, demo.t.accent_text)], None);
        demo.row("RAM (game)", "10.8 GB", ink);
        demo.row("Resolution", "1920x1080", ink);
        demo.row("Upscaler", "off", demo.t.dim);
        demo.row("FG", "off", demo.t.dim);
        let card = demo.card();
        let detailed = detailed_with(&s, &f, Some(adapter_sample()));
        for scale in [1.0, 1.375, 2.0] {
            let path = dir.join(format!("perf-Native-{scale}.bmp"));
            crate::overlay::card::write_bmp(&card.raster(scale), [190, 201, 214], &path);
            let path = dir.join(format!("perf-Adapter-{scale}.bmp"));
            crate::overlay::card::write_bmp(&detailed.raster(scale), [190, 201, 214], &path);
        }
    }
}
