//! One line for a long time between the title's presents ([`LONG_US`] or more), at most one in [`SPACING_US`]:
//! what the layer and the title were doing over that time, so that a hitch a player sees can be told from the log.
//! The 5 s lines average such a hitch away: the player log of 15 December 2026 had times of 250 to 1184 ms between
//! presents (first uses of pipelines, the title's pauses, the map) that could not be tied to loading, ray tracing or
//! the submission's waits. (Shorter pipeline stalls, from 100 ms, have the slow first-use line of
//! `crate::pipeline::make`.)
//!
//! Every figure is a counter the layer keeps anyway, read once a present (a few relaxed loads, [`Counts`]) and
//! said as its difference over the long time; the waits for pipelines are noted only for waits of a millisecond
//! or more, after their outcome is taken ([`pipeline_wait`]). What held the title over the time (its menu causes,
//! its pause reasons) is what the input poll saw at its looks meanwhile ([`input_look`]), where it reads them
//! anyway, with the pause reasons at the present that ends it.
//!
//! Nothing here waits: the present path (under the presenter's lock) and the draws' path take no lock (a key and
//! the title's last moments are read only if their locks are free, [`TryLockError`]), the present path reads no
//! pointer of the title's, and a present that says no line does nothing past its counters ([`Watch::presented`]).
//! Nothing changes what is drawn or waited for.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, TryLockError};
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

/// Title threads' waits for a pipeline not made yet, of a millisecond or more, since the start ([`pipeline_wait`]),
/// and their microseconds in all (each thread's own): [`Counts`] takes their growth between presents.
static WAIT_COUNT: AtomicU64 = AtomicU64::new(0);
static WAIT_US: AtomicU64 = AtomicU64::new(0);
/// The longest such wait since the last present, in microseconds (taken at each present).
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
/// The times between presents counted so far: a wait is of the one it ends in ([`LONGEST_KEY`]).
static GAP: AtomicU64 = AtomicU64::new(0);
/// The longest wait's time between presents ([`GAP`]), microseconds and key. Written only by a wait that is the
/// longest of its time so far, and only if the lock is free; read only for a line, and only if free: no thread
/// ever waits for it.
static LONGEST_KEY: Mutex<(u64, u64, String)> = Mutex::new((u64::MAX, 0, String::new()));

/// A title thread waited `us` (a millisecond or more) for the pipeline `key` (`crate::pipeline::make`, `ready`,
/// after the wait's outcome is taken). Never waits: three relaxed atomics, and the key only if its lock is free.
pub(crate) fn pipeline_wait(us: u64, key: &str) {
    WAIT_COUNT.fetch_add(1, Relaxed);
    WAIT_US.fetch_add(us, Relaxed);
    if LONGEST_US.fetch_max(us, Relaxed) >= us {
        return;
    }
    let mut longest = match LONGEST_KEY.try_lock() {
        Ok(longest) => longest,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    let gap = GAP.load(Relaxed);
    if longest.0 != gap || us > longest.1 {
        longest.0 = gap;
        longest.1 = us;
        longest.2.clear();
        longest.2.push_str(key);
    }
}

/// The key of the longest wait of the time between presents `gap`, of `longest_us`: `-` where none is known for
/// it (no wait, its key's lock was taken as it ended, it ended as the present came, or a wait of the next time
/// has put its own key since), `busy` where the lock is taken now (never waited for).
fn longest_key(gap: u64, longest_us: u64) -> String {
    let pick = |longest: &(u64, u64, String)| {
        if longest_us != 0 && longest.0 == gap && longest.1 == longest_us { longest.2.clone() } else { "-".to_owned() }
    };
    match LONGEST_KEY.try_lock() {
        Ok(longest) => pick(&longest),
        Err(TryLockError::Poisoned(e)) => pick(&e.into_inner()),
        Err(TryLockError::WouldBlock) => "busy".to_owned(),
    }
}

/// The title's upscaler dispatches that asked for a reset of its history (a cut of the scene or of the camera)
/// since the start (`crate::dlss`, `dispatch`).
static SCENE_CUTS: AtomicU64 = AtomicU64::new(0);

/// The title asked its upscaler to reset its history: a cut.
pub(crate) fn scene_cut() {
    SCENE_CUTS.fetch_add(1, Relaxed);
}

/// The menu causes `vicity_hle::mousehook` names, each a bit of [`SEEN`] by its place here ([`cause_index`]);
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

/// The place of `cause` in [`CAUSES`], [`CAUSES`]`.len()` for another.
fn cause_index(cause: &str) -> usize {
    CAUSES.iter().position(|&c| c == cause).unwrap_or(CAUSES.len())
}

/// What the input poll saw since the last present, in one word so that the parts of one look always land in the
/// same line: the menu causes seen (bits 0 to 11, a bit each by [`cause_index`]), the title's pause reasons seen
/// (bits 16 to 23, or'd), [`LOOKED`], and the cause at the latest look (bits 32 to 35, its place + 1; 0: none).
/// Set by [`input_look`] in one atomic step, and taken whole at each present.
static SEEN: AtomicU64 = AtomicU64::new(0);
const CAUSE_BITS: u64 = (1 << (CAUSES.len() + 1)) - 1;
const PAUSE_SHIFT: u32 = 16;
/// Set by every look: without it, no cause seen means none known (no look, as where the native mouse is off),
/// not none held.
const LOOKED: u64 = 1 << 31;
const LATEST_SHIFT: u32 = 32;
const LATEST_BITS: u64 = 0xF << LATEST_SHIFT;
const _: () = assert!(CAUSES.len() + 1 < 16 && CAUSE_BITS < 1 << PAUSE_SHIFT);

/// `word` ([`SEEN`]) after a look that found the title held by `cause` (or none) with the pause reasons
/// `sys_pause` (`None`: not known).
fn looked(word: u64, cause: Option<&str>, sys_pause: Option<u8>) -> u64 {
    let latest = cause.map_or(0, |c| cause_index(c) as u64 + 1);
    let seen = LOOKED | cause.map_or(0, |c| 1 << cause_index(c)) | u64::from(sys_pause.unwrap_or(0)) << PAUSE_SHIFT;
    (word | seen) & !LATEST_BITS | latest << LATEST_SHIFT
}

/// Adds a look to `seen` in one atomic step ([`SEEN`]).
fn look_into(seen: &AtomicU64, cause: Option<&str>, sys_pause: Option<u8>) {
    let _ = seen.fetch_update(Relaxed, Relaxed, |word| Some(looked(word, cause, sys_pause)));
}

/// A look of the input poll (`vicity_hle`, every few milliseconds while the native mouse is on, where it already
/// reads these): the title held on a menu or pause by `cause` (or none), its pause reasons `sys_pause`. The next
/// line says what the looks saw, whatever holds at the present that ends the time. Nothing on the present path
/// reads the title's memory for it.
pub fn input_look(cause: Option<&str>, sys_pause: Option<u8>) {
    look_into(&SEEN, cause, sys_pause);
}

/// What a [`SEEN`] word says.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    looked: bool,
    causes: u64,
    sys_pause: u8,
    latest: Option<&'static str>,
}

impl Seen {
    fn of(word: u64) -> Seen {
        let latest = ((word & LATEST_BITS) >> LATEST_SHIFT) as usize;
        Seen {
            looked: word & LOOKED != 0,
            causes: word & CAUSE_BITS,
            sys_pause: (word >> PAUSE_SHIFT) as u8,
            latest: latest.checked_sub(1).map(|i| CAUSES.get(i).copied().unwrap_or("other")),
        }
    }

    /// The cause at the latest look: `none` for none, `-` without a look.
    fn latest_text(&self) -> &'static str {
        if self.looked { self.latest.unwrap_or("none") } else { "-" }
    }

    /// The causes seen, joined by `+`: `none` for none seen at a look, `-` without a look.
    fn causes_text(&self) -> String {
        if self.causes == 0 {
            return if self.looked { "none" } else { "-" }.to_owned();
        }
        (0..=CAUSES.len())
            .filter(|&bit| self.causes & (1 << bit) != 0)
            .map(|bit| CAUSES.get(bit).copied().unwrap_or("other"))
            .collect::<Vec<_>>()
            .join("+")
    }
}

/// The counters a line is made of, as they stand at a present; all only grow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    draws: u64,
    /// Pipeline waits of a millisecond or more and their microseconds ([`WAIT_COUNT`], [`WAIT_US`]).
    waits: u64,
    wait_us: u64,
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
            waits: WAIT_COUNT.load(Relaxed),
            wait_us: WAIT_US.load(Relaxed),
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
            waits: self.waits.wrapping_sub(before.waits),
            wait_us: self.wait_us.wrapping_sub(before.wait_us),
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
        LONGEST_US.store(0, Relaxed);
        SEEN.store(0, Relaxed);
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

    /// The title presented at `at`, `interval_us` after its present before (`None` for the first). Under the
    /// presenter's lock: takes no lock and reads no title memory; beyond the counters and the three words taken for
    /// the next time ([`GAP`], [`LONGEST_US`], [`SEEN`]) it does nothing unless a line is due and INFO is on.
    pub(crate) fn presented(&mut self, interval_us: Option<u32>, at: Instant) {
        let said = self.step(interval_us, at, Counts::now());
        let gap = GAP.fetch_add(1, Relaxed);
        let longest_us = LONGEST_US.swap(0, Relaxed);
        let seen = Seen::of(SEEN.swap(0, Relaxed));
        let Some(said) = said else {
            return;
        };
        if !tracing::enabled!(tracing::Level::INFO) {
            return;
        }
        let ms = |us: u64| format!("{:.1}", us as f64 / 1e3);
        // The title's pause reasons: a byte at a fixed place in its image, as the pager reads it.
        let sys_pause = crate::pager::sys_pause();
        // Held at the present or at any look of the input poll over the time.
        let sys_pause_seen = match (sys_pause, seen.sys_pause) {
            (None, 0) => None,
            (now, seen) => Some(now.unwrap_or(0) | seen),
        };
        let hex = |byte: Option<u8>| byte.map_or_else(|| "-".to_owned(), |b| format!("{b:#04x}"));
        let over = said.over;
        tracing::info!(
            frame = crate::queue::presented(),
            interval_ms = %ms(u64::from(said.interval_us)),
            pipeline_waits = over.waits,
            pipeline_wait_ms = %ms(over.wait_us),
            longest_wait_ms = %ms(longest_us),
            longest_wait_key = %longest_key(gap, longest_us),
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
            menu_cause = seen.latest_text(),
            menu_causes_seen = %seen.causes_text(),
            held_at_load = crate::pipeline::held_at_phases() || over.load_hold_edges != 0,
            compile_hold = crate::pipeline::menu_limited(),
            scene_cuts = over.scene_cuts,
            last_title_event = %crate::host::newest_title_event_text(),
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
            waits: 1,
            wait_us: 2_000,
            rt: [1, 2, 3, 4, 5],
            blocked_sweep_us: 100,
            land_us: 7,
            tex_us: u64::MAX,
            scene_cuts: 2,
            load_hold_edges: 1,
        };
        let now = Counts {
            draws: 4_010,
            waits: 4,
            wait_us: 1_190_000,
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
                waits: 3,
                wait_us: 1_188_000,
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
    fn a_look_is_kept_whole_and_its_latest_cause_replaces_the_one_before() {
        let sys = Some("sys_pause");
        assert_eq!(Seen::of(0), Seen { looked: false, causes: 0, sys_pause: 0, latest: None });
        assert_eq!((Seen::of(0).latest_text(), Seen::of(0).causes_text().as_str()), ("-", "-"));
        let word = looked(0, None, Some(0));
        assert_eq!((Seen::of(word).latest_text(), Seen::of(word).causes_text().as_str()), ("none", "none"));
        let word = looked(word, sys, Some(0x02));
        let word = looked(word, Some("map"), Some(0));
        let seen = Seen::of(word);
        assert_eq!((seen.sys_pause, seen.latest_text(), seen.causes_text().as_str()), (0x02, "map", "map+sys_pause"));
        // The latest look, with nothing held, says none; what was seen before stays seen.
        let seen = Seen::of(looked(word, None, None));
        assert_eq!((seen.sys_pause, seen.latest_text(), seen.causes_text().as_str()), (0x02, "none", "map+sys_pause"));
        let seen = Seen::of(looked(0, Some("phone"), Some(0x81)));
        assert_eq!((seen.sys_pause, seen.latest_text(), seen.causes_text().as_str()), (0x81, "other", "other"));
        assert_eq!(cause_index("modal"), 10);
    }

    /// A present that takes the word between two looks never splits a look: a look that saw `sys_pause` also put
    /// its streaming bit in the same word, and one that saw no cause put neither.
    #[test]
    fn a_present_never_splits_a_look() {
        let seen = std::sync::Arc::new(AtomicU64::new(0));
        let poll = {
            let seen = seen.clone();
            std::thread::spawn(move || {
                for i in 0..200_000 {
                    if i % 2 == 0 {
                        look_into(&seen, Some("sys_pause"), Some(0x02));
                    } else {
                        look_into(&seen, None, Some(0));
                    }
                }
            })
        };
        let mut drained = 0;
        while !poll.is_finished() || seen.load(Relaxed) != 0 {
            let s = Seen::of(seen.swap(0, Relaxed));
            let cause = s.causes & 1 << cause_index("sys_pause") != 0;
            assert_eq!(cause, s.sys_pause & 0x02 != 0, "{s:?}");
            if s.latest == Some("sys_pause") {
                assert!(cause, "{s:?}");
            }
            drained += u64::from(s.looked);
        }
        poll.join().unwrap();
        assert!(drained > 0);
    }

    /// Neither the draws' note of a wait nor the present's reads wait for the locks they touch: with the key's lock
    /// and the title's moments' lock both held, they return at once (`busy` where they could not read).
    #[test]
    fn nothing_waits_for_a_lock_held_elsewhere() {
        let key = LONGEST_KEY.lock().unwrap_or_else(|e| e.into_inner());
        let moments = crate::host::hold_title_events_for_test();
        let (sent, got) = std::sync::mpsc::channel();
        let other = std::thread::spawn(move || {
            let waits = WAIT_COUNT.load(Relaxed);
            pipeline_wait(7_000, "held");
            let counted = WAIT_COUNT.load(Relaxed) > waits;
            let _ = sent.send((counted, longest_key(GAP.load(Relaxed), 7_000), crate::host::newest_title_event_text()));
        });
        let answer = got.recv_timeout(std::time::Duration::from_secs(5));
        drop((key, moments));
        other.join().unwrap();
        let (counted, key, moments) = answer.expect("a diagnostic waited for a lock");
        assert!(counted);
        assert_eq!((key.as_str(), moments.as_str()), ("busy", "busy"));
    }
}
