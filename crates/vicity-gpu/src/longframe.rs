//! One line for a long time between the title's presents ([`LONG_US`] or more), at most one in [`SPACING_US`]:
//! what the layer and the title were doing over that time, so that a hitch a player sees can be told from the log.
//! The 5 s lines average such a hitch away: the player log of 15 December 2026 had times of 250 to 1184 ms between
//! presents (first uses of pipelines, the title's pauses, the map) that could not be tied to loading, ray tracing or
//! the submission's waits. (Shorter pipeline stalls, from 100 ms, have the slow first-use line of
//! `crate::pipeline::make`.)
//!
//! Every figure is a counter the layer keeps anyway, read once a present (a few relaxed loads, [`Counts`]) and
//! said as its difference over the long time; the waits for pipelines are noted only for waits of a millisecond
//! or more ([`pipeline_wait`]). What held the title over the time (its pause reasons, its menu causes) is what the
//! input poll saw at its looks meanwhile ([`input_look`], [`saw_sys_pause`]) with what holds at the present
//! that ends it. Nothing here runs for a draw, and nothing changes what is drawn or waited for.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The time between presents, in microseconds, from which a line is said.
const LONG_US: u32 = 250_000;
/// The least time between two lines, in microseconds; the long times between them are counted in the next line.
const SPACING_US: u64 = 2_000_000;

/// Whether a time between presents of `interval_us` is said, `since_said_us` after the last line said (`None`:
/// none said yet).
fn says(interval_us: u32, since_said_us: Option<u64>) -> bool {
    interval_us >= LONG_US && since_said_us.is_none_or(|us| us >= SPACING_US)
}

/// Title threads' waits for a pipeline not made yet, of a millisecond or more, since the last present
/// ([`pipeline_wait`]): how many, their microseconds in all (each thread's own), and the longest with its key.
struct Waits {
    count: u64,
    us: u64,
    longest_us: u64,
    longest_key: String,
}

impl Waits {
    const NONE: Waits = Waits { count: 0, us: 0, longest_us: 0, longest_key: String::new() };

    fn note(&mut self, us: u64, key: &str) {
        self.count += 1;
        self.us = self.us.saturating_add(us);
        if us > self.longest_us {
            self.longest_us = us;
            self.longest_key.clear();
            self.longest_key.push_str(key);
        }
    }

    /// The waits noted, cleared (the key's room kept); returned only if `keep`.
    fn take(&mut self, keep: bool) -> Option<(u64, u64, u64, String)> {
        let taken = keep.then(|| (self.count, self.us, self.longest_us, self.longest_key.clone()));
        (self.count, self.us, self.longest_us) = (0, 0, 0);
        self.longest_key.clear();
        taken
    }
}

static WAITS: Mutex<Waits> = Mutex::new(Waits::NONE);
/// Whether [`WAITS`] holds any wait (set and cleared under its lock): a present without one does not take the lock.
static WAITED: AtomicBool = AtomicBool::new(false);

/// A title thread waited `us` (a millisecond or more) for the pipeline `key` (`crate::pipeline::make`, `note_wait`).
pub(crate) fn pipeline_wait(us: u64, key: &str) {
    let mut w = WAITS.lock().unwrap_or_else(|e| e.into_inner());
    w.note(us, key);
    WAITED.store(true, Relaxed);
}

/// [`WAITS`] since the last call, cleared; returned only if `keep`.
fn take_waits(keep: bool) -> Option<(u64, u64, u64, String)> {
    if !WAITED.load(Relaxed) {
        return keep.then(|| (0, 0, 0, String::new()));
    }
    let mut w = WAITS.lock().unwrap_or_else(|e| e.into_inner());
    WAITED.store(false, Relaxed);
    w.take(keep)
}

/// The title's upscaler dispatches that asked for a reset of its history (a cut of the scene or of the camera)
/// since the start (`crate::dlss`, `dispatch`).
static SCENE_CUTS: AtomicU64 = AtomicU64::new(0);

/// The title asked its upscaler to reset its history: a cut.
pub(crate) fn scene_cut() {
    SCENE_CUTS.fetch_add(1, Relaxed);
}

/// The probe for what holds the title on a menu or pause (`vicity_hle::mousehook`), named as its menu cause
/// (`None`: nothing does); said `-` where none is registered (another build of the title).
static MENU_CAUSE: OnceLock<fn() -> Option<&'static str>> = OnceLock::new();

/// Registers the probe of the title's menu or pause cause, asked only for a line.
pub fn set_menu_cause_probe(probe: fn() -> Option<&'static str>) {
    let _ = MENU_CAUSE.set(probe);
}

/// The menu causes `vicity_hle::mousehook` names, each a bit of [`CAUSES_SEEN`] by its place here ([`cause_bit`]);
/// any other name is the bit after them, said `other`.
const CAUSES: [&str; 11] = [
    "f1_menu",
    "map",
    "frontend",
    "user_pause",
    "menu_pause",
    "sys_pause",
    "no_local_player",
    "hud_pause_menu",
    "hud_shop_menu",
    "extra_pause",
    "modal",
];

/// The bit of [`CAUSES_SEEN`] for `cause`.
fn cause_bit(cause: &str) -> u32 {
    1 << CAUSES.iter().position(|&c| c == cause).unwrap_or(CAUSES.len())
}

/// The bit of [`CAUSES_SEEN`] set by every look of the input poll: without it, no cause seen means none known
/// (no poll looked, as where the native mouse is off), not none held.
const LOOKED: u32 = 1 << 31;

/// The menu causes the input poll saw since the last present ([`input_look`]), a bit each ([`cause_bit`]), and
/// [`LOOKED`].
static CAUSES_SEEN: AtomicU32 = AtomicU32::new(0);
/// The title's pause reasons the input poll saw since the last present ([`saw_sys_pause`]), or'd together.
static SYS_PAUSE_SEEN: AtomicU8 = AtomicU8::new(0);

/// A look of the input poll (`vicity_hle`, every few milliseconds while the native mouse is on): the title held on
/// a menu or pause by `cause`, or by none. The next line says what it saw, whatever holds at the present that ends
/// the time.
pub fn input_look(cause: Option<&str>) {
    let bits = LOOKED | cause.map_or(0, cause_bit);
    if CAUSES_SEEN.load(Relaxed) & bits != bits {
        CAUSES_SEEN.fetch_or(bits, Relaxed);
    }
}

/// A look of the input poll read the title's pause reasons (`g_sys_pause_q`) as `byte`: as [`input_look`].
pub fn saw_sys_pause(byte: u8) {
    if byte != 0 {
        SYS_PAUSE_SEEN.fetch_or(byte, Relaxed);
    }
}

/// The names of the causes in a [`CAUSES_SEEN`] mask, joined by `+`; `none` for none seen at a look, `-` without
/// a look.
fn causes_text(mask: u32) -> String {
    if mask & !LOOKED == 0 {
        return if mask & LOOKED != 0 { "none" } else { "-" }.to_owned();
    }
    (0..=CAUSES.len())
        .filter(|&bit| mask & (1 << bit) != 0)
        .map(|bit| CAUSES.get(bit).copied().unwrap_or("other"))
        .collect::<Vec<_>>()
        .join("+")
}

/// The counters a line is made of, as they stand at a present; all only grow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    draws: u64,
    /// Host ray-tracing bottom-level builds, updates, top-level builds, rehydrates, and streamed triangles
    /// submitted (`crate::rt::since_start`).
    rt: [u64; 5],
    /// The submission's stages in microseconds (`crate::submitzones`): the plan, blocked, sweep and begin
    /// stages (the "blocked/sweep" of the 5 s profile line), the landing, and the texture sends.
    blocked_sweep_us: u64,
    land_us: u64,
    tex_us: u64,
    scene_cuts: u64,
    /// The title's holds at a load's end until its pipelines are made, begun and ended
    /// (`crate::pipeline::load_hold_edges`).
    load_hold_edges: u64,
}

impl Counts {
    fn now() -> Self {
        use crate::submitzones::{Place, place_idx, profile_total};
        let blocked_sweep_us = [Place::Plan, Place::Blocked, Place::Sweep, Place::Begin]
            .into_iter()
            .map(|p| profile_total(place_idx(p)))
            .fold(0u64, u64::wrapping_add);
        Counts {
            draws: crate::draw::drawn(),
            rt: crate::rt::since_start(),
            blocked_sweep_us,
            land_us: profile_total(place_idx(Place::Land)),
            tex_us: profile_total(place_idx(Place::TextureSend)),
            scene_cuts: SCENE_CUTS.load(Relaxed),
            load_hold_edges: crate::pipeline::load_hold_edges(),
        }
    }

    /// What grew from `before` to these.
    fn since(&self, before: &Counts) -> Counts {
        Counts {
            draws: self.draws.wrapping_sub(before.draws),
            rt: std::array::from_fn(|i| self.rt[i].wrapping_sub(before.rt[i])),
            blocked_sweep_us: self.blocked_sweep_us.wrapping_sub(before.blocked_sweep_us),
            land_us: self.land_us.wrapping_sub(before.land_us),
            tex_us: self.tex_us.wrapping_sub(before.tex_us),
            scene_cuts: self.scene_cuts.wrapping_sub(before.scene_cuts),
            load_hold_edges: self.load_hold_edges.wrapping_sub(before.load_hold_edges),
        }
    }
}

/// A line to say: the long time, what grew over it, and the long times not said since the line before.
#[derive(Debug, PartialEq, Eq)]
struct Said {
    interval_us: u32,
    over: Counts,
    unsaid: u64,
}

/// The presents' watch, kept by the frame meter (`crate::host`, `Meter`) and fed at each of the title's presents.
pub(crate) struct Watch {
    last: Counts,
    said: Option<Instant>,
    /// Long times between presents not said since the last line (within [`SPACING_US`] of it).
    unsaid: u64,
}

impl Watch {
    pub(crate) fn new() -> Self {
        let _ = take_waits(false);
        CAUSES_SEEN.store(0, Relaxed);
        SYS_PAUSE_SEEN.store(0, Relaxed);
        Watch { last: Counts::now(), said: None, unsaid: 0 }
    }

    /// A present at `at`, `interval_us` after the one before (`None` for the first), with the counters `now`:
    /// the line to say, if one is.
    fn step(&mut self, interval_us: Option<u32>, at: Instant, now: Counts) -> Option<Said> {
        let over = now.since(&self.last);
        self.last = now;
        let interval_us = interval_us.filter(|&us| us >= LONG_US)?;
        let since_said = self.said.map(|s| at.saturating_duration_since(s).as_micros().min(u128::from(u64::MAX)) as u64);
        if !says(interval_us, since_said) {
            self.unsaid += 1;
            return None;
        }
        self.said = Some(at);
        Some(Said { interval_us, over, unsaid: std::mem::take(&mut self.unsaid) })
    }

    /// The title presented at `at`, `interval_us` after its present before (`None` for the first).
    pub(crate) fn presented(&mut self, interval_us: Option<u32>, at: Instant) {
        let said = self.step(interval_us, at, Counts::now());
        let waits = take_waits(said.is_some());
        let causes_seen = CAUSES_SEEN.swap(0, Relaxed);
        let sys_pause_seen = SYS_PAUSE_SEEN.swap(0, Relaxed);
        let (Some(said), Some((waits, wait_us, longest_us, longest_key))) = (said, waits) else {
            return;
        };
        let ms = |us: u64| format!("{:.1}", us as f64 / 1e3);
        let sys_pause = crate::pager::sys_pause();
        // Held at the present or at any look of the input poll over the time.
        let sys_pause_seen = match (sys_pause, sys_pause_seen) {
            (None, 0) => None,
            (now, seen) => Some(now.unwrap_or(0) | seen),
        };
        let hex = |byte: Option<u8>| byte.map_or_else(|| "-".to_owned(), |b| format!("{b:#04x}"));
        let event = crate::host::newest_title_event();
        let over = said.over;
        tracing::info!(
            frame = crate::queue::presented(),
            interval_ms = %ms(u64::from(said.interval_us)),
            pipeline_waits = waits,
            pipeline_wait_ms = %ms(wait_us),
            longest_wait_ms = %ms(longest_us),
            longest_wait_key = if longest_key.is_empty() { "-" } else { longest_key.as_str() },
            pipelines_queued = crate::pipeline::making(),
            rt_builds = over.rt[0],
            rt_updates = over.rt[1],
            rt_tops = over.rt[2],
            rt_rehydrates = over.rt[3],
            rt_streamed_triangles = over.rt[4],
            blocked_sweep_ms = %ms(over.blocked_sweep_us),
            land_ms = %ms(over.land_us),
            tex_ms = %ms(over.tex_us),
            draws = over.draws,
            sys_pause = %hex(sys_pause),
            sys_pause_seen = %hex(sys_pause_seen),
            sys_pause_kinds_seen = %sys_pause_seen.map_or_else(|| "-".to_owned(), crate::pager::sys_pause_kinds),
            menu_cause = MENU_CAUSE.get().map_or("-", |probe| probe().unwrap_or("none")),
            menu_causes_seen = %causes_text(causes_seen),
            held_at_load = crate::pipeline::held_at_phases() || over.load_hold_edges != 0,
            compile_hold = crate::pipeline::menu_limited(),
            scene_cuts = over.scene_cuts,
            last_title_event = %event.map_or_else(
                || "-".to_owned(),
                |(what, age_us)| format!("{what} {:.1} s before", age_us as f64 / 1e6)
            ),
            unsaid_since_last = said.unsaid,
            "frames: a long time between the title's presents"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_long_time_is_said_at_most_once_in_two_seconds() {
        assert!(!says(LONG_US - 1, None));
        assert!(says(LONG_US, None));
        assert!(says(1_184_000, Some(SPACING_US)));
        assert!(!says(1_184_000, Some(SPACING_US - 1)));
        assert!(!says(16_000, Some(u64::MAX)));
        assert!(says(LONG_US, Some(u64::MAX)));
    }

    #[test]
    fn a_line_says_what_grew_since_the_present_before() {
        let before = Counts {
            draws: 10,
            rt: [1, 2, 3, 4, 5],
            blocked_sweep_us: 100,
            land_us: 7,
            tex_us: u64::MAX,
            scene_cuts: 2,
            load_hold_edges: 1,
        };
        let now = Counts {
            draws: 4_010,
            rt: [3, 2, 4, 9, 120_005],
            blocked_sweep_us: 250_100,
            land_us: 9,
            tex_us: 4,
            scene_cuts: 3,
            load_hold_edges: 3,
        };
        assert_eq!(
            now.since(&before),
            Counts {
                draws: 4_000,
                rt: [2, 0, 1, 5, 120_000],
                blocked_sweep_us: 250_000,
                land_us: 2,
                tex_us: 5,
                scene_cuts: 1,
                load_hold_edges: 2
            }
        );
        assert_eq!(now.since(&now), Counts::default());
    }

    #[test]
    fn the_watch_says_long_times_spaced_and_counts_the_others() {
        let mut watch = Watch { last: Counts::default(), said: None, unsaid: 0 };
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let counts = |draws: u64| Counts { draws, ..Counts::default() };
        // The first present, then short times: nothing said, nothing counted.
        assert_eq!(watch.step(None, at(0), counts(5)), None);
        assert_eq!(watch.step(Some(16_000), at(16), counts(105)), None);
        assert_eq!(watch.unsaid, 0);
        // A long time: said, with what grew over it alone.
        assert_eq!(
            watch.step(Some(400_000), at(416), counts(110)),
            Some(Said { interval_us: 400_000, over: counts(5), unsaid: 0 })
        );
        // Long times within 2 s of it: counted, not said.
        assert_eq!(watch.step(Some(300_000), at(716), counts(120)), None);
        assert_eq!(watch.step(Some(16_000), at(732), counts(130)), None);
        assert_eq!(watch.step(Some(1_184_000), at(1_916), counts(140)), None);
        assert_eq!(watch.unsaid, 2);
        // 2 s after the last line: said, with the two not said.
        assert_eq!(
            watch.step(Some(500_000), at(2_416), counts(150)),
            Some(Said { interval_us: 500_000, over: counts(10), unsaid: 2 })
        );
        assert_eq!(watch.unsaid, 0);
    }

    #[test]
    fn waits_are_taken_once_with_the_longest_key() {
        let mut w = Waits::NONE;
        assert_eq!(w.take(true), Some((0, 0, 0, String::new())));
        assert_eq!(w.take(false), None);
        w.note(3_000, "a");
        w.note(9_000, "b");
        w.note(5_000, "c");
        assert_eq!(w.take(true), Some((3, 17_000, 9_000, "b".to_owned())));
        assert_eq!(w.take(true), Some((0, 0, 0, String::new())));
        w.note(2_000, "d");
        assert_eq!(w.take(false), None);
        assert_eq!(w.take(true), Some((0, 0, 0, String::new())));
    }

    #[test]
    fn menu_causes_are_named_by_their_bits() {
        assert_eq!(causes_text(0), "-");
        assert_eq!(causes_text(LOOKED), "none");
        assert_eq!(cause_bit("sys_pause"), 1 << 5);
        assert_eq!(cause_bit("phone"), 1 << CAUSES.len());
        assert_eq!(causes_text(LOOKED | cause_bit("sys_pause")), "sys_pause");
        assert_eq!(causes_text(cause_bit("map") | cause_bit("modal")), "map+modal");
        assert_eq!(causes_text(LOOKED | cause_bit("phone") | cause_bit("f1_menu")), "f1_menu+other");
        assert_eq!(LOOKED & ((cause_bit("phone") << 1) - 1), 0);
    }
}
