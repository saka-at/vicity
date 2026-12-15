//! One line for a long time between the title's presents ([`LONG_US`] or more, or `VICITY_LONG_FRAME_MS`,
//! [`long_us`]), at most one in [`SPACING_US`]:
//! what the layer and the title were doing over that time, so that a hitch a player sees can be told from the log.
//! The 5 s lines average such a hitch away: the player log of 15 December 2026 had times of 250 to 1184 ms between
//! presents (first uses of pipelines, the title's pauses, the map) that could not be tied to loading, ray tracing or
//! the submission's waits. (Shorter pipeline stalls, from 100 ms, have the slow first-use line of
//! `crate::pipeline::make`.)
//!
//! Every figure is a counter the layer keeps anyway, read once a present (a few relaxed loads, [`Counts`]) and
//! said as its difference over the long time; the waits for pipelines are noted only for waits of a millisecond
//! or more, after their outcome is taken ([`pipeline_wait`]), in one word taken whole at each present, and so are
//! the heap buffer views passes as each ends ([`heap_pass`]: the longest, and those over every slot). What held
//! the title over the time (its menu causes, its pause reasons) is what the input poll saw at its looks meanwhile
//! ([`input_look`]), where it reads them anyway, with the pause reasons at the present that ends it.
//!
//! Nothing here waits: the present path (under the presenter's lock) and the draws' path take no lock (a key, the
//! title's last moments and the line due's slot are touched only if their locks are free, [`TryLockError`]), the
//! present path reads no pointer of the title's, and a present that says no line does nothing past its counters
//! ([`Watch::presented`]). A line due is only taken under the presenter's lock and left in a slot that is never
//! waited for ([`DUE`]); it is said after the lock is let go, by the present that left it (or, were the slot busy
//! then, by a later one, [`say_due`]). Nothing changes what is drawn or waited for.

use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Instant;

/// The time between presents, in microseconds, from which a line is said without `VICITY_LONG_FRAME_MS`
/// ([`long_us`]).
const LONG_US: u32 = 250_000;
/// The least time between two lines, in microseconds; the long times between them are counted in the next line.
const SPACING_US: u64 = 2_000_000;

/// The time between presents from which a line is said, in microseconds: `VICITY_LONG_FRAME_MS`, read once.
fn long_us() -> u32 {
    static LONG: OnceLock<u32> = OnceLock::new();
    *LONG.get_or_init(|| long_us_of(std::env::var("VICITY_LONG_FRAME_MS").ok().as_deref()))
}

/// The time `asked` names in whole milliseconds, clamped to 30 to 10,000 ms, in microseconds; [`LONG_US`] where
/// it names none.
fn long_us_of(asked: Option<&str>) -> u32 {
    asked.and_then(|a| a.trim().parse::<i64>().ok()).map_or(LONG_US, |ms| ms.clamp(30, 10_000) as u32 * 1_000)
}

/// Whether a time between presents of `interval_us` is said with lines from `long_us`, `since_said_us` after the
/// last line said (`None`: none said yet).
fn says(interval_us: u32, long_us: u32, since_said_us: Option<u64>) -> bool {
    interval_us >= long_us && since_said_us.is_none_or(|us| us >= SPACING_US)
}

/// The layer's own D3D12 creation calls since the start ([`create`]): how many, their microseconds, and the bytes
/// of memory they asked for where the size is at hand (a heap's size, a committed buffer's width, a committed
/// texture's size where the memory account asks it, [`created_bytes`]; a placed or reserved resource asks for
/// none). Not the title's textures placed in D3D12 Memory Allocator's heaps ([`TEX_PLACE`]), nor tile mappings
/// ([`TILE_MAP`]).
static CREATE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The layer's `UpdateTileMappings` calls since the start (`crate::sparse`, `update`): how many, their
/// microseconds, and the bytes of the tiles they map to memory (64 KiB each; a tile taken away counts none).
static TILE_MAP: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The title's textures placed in D3D12 Memory Allocator's heaps since the start (`crate::texheap`, `texture`),
/// each call timed whole (it may make a heap, `crate::texheap::heaps_made`): how many, their microseconds, the
/// bytes of their pieces.
static TEX_PLACE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The title's ray-tracing calls since the start (`crate::bvh`), in microseconds: its builds, rehydrates and
/// copies, recorded as host work on its lists, and its size asks (prebuilds).
static RT_CALL_US: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn add(counter: &[AtomicU64; 3], started: Instant, bytes: u64) {
    counter[0].fetch_add(1, Relaxed);
    counter[1].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    counter[2].fetch_add(bytes, Relaxed);
}

/// `call`, timed into `counter` with `bytes`: three relaxed adds and two clock reads.
#[inline]
fn timed<T>(counter: &[AtomicU64; 3], bytes: u64, call: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let done = call();
    add(counter, started, bytes);
    done
}

/// One D3D12 creation call of the layer's, `make`, that asks for `bytes` of memory (0: none, or not at hand):
/// timed into [`CREATE`].
#[inline]
pub(crate) fn create<T>(bytes: u64, make: impl FnOnce() -> T) -> T {
    timed(&CREATE, bytes, make)
}

/// One `UpdateTileMappings` call of the layer's, `map`, that maps `bytes` of tiles to memory ([`TILE_MAP`]).
#[inline]
pub(crate) fn tile_map<T>(bytes: u64, map: impl FnOnce() -> T) -> T {
    timed(&TILE_MAP, bytes, map)
}

/// The bytes a creation asked for known only after it ([`CREATE`]): a committed texture's size, as the memory
/// account asks it (`crate::hostmem::committed`).
pub(crate) fn created_bytes(bytes: u64) {
    CREATE[2].fetch_add(bytes, Relaxed);
}

/// A title's texture of `bytes` placed in D3D12 Memory Allocator's heaps, by a call begun at `started`
/// ([`TEX_PLACE`]).
pub(crate) fn tex_placed(started: Instant, bytes: u64) {
    add(&TEX_PLACE, started, bytes);
}

/// A ray-tracing call of the title's, `call` (a size ask with `prebuild`), timed into [`RT_CALL_US`].
#[inline]
pub(crate) fn rt_call<T>(prebuild: bool, call: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let done = call();
    RT_CALL_US[usize::from(prebuild)].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    done
}

/// Title threads' waits for a pipeline not made yet, of a millisecond or more ([`pipeline_wait`]), since the last
/// present, in one word so that a line's figures are always of the same waits: the longest in microseconds (bits 0
/// to 23), their microseconds in all (each thread's own, bits 24 to 47), how many (bits 48 to 57), and which time
/// between presents they are of (bits 58 to 63, counted round by the presents). Each wait is added in one atomic
/// step; each present takes the word whole and begins the next time ([`take_waits`]). A figure stops at its
/// largest value (all ones: 16.7 s, 1023 waits), said with a `+`.
static WAITS: AtomicU64 = AtomicU64::new(0);
const US_CAP: u64 = (1 << 24) - 1;
const TOTAL_SHIFT: u32 = 24;
const COUNT_SHIFT: u32 = 48;
const COUNT_CAP: u64 = (1 << 10) - 1;
const TIME_SHIFT: u32 = 58;
const TIME_MASK: u64 = (1 << 6) - 1;
const _: () = assert!(COUNT_SHIFT + 10 == TIME_SHIFT && TIME_SHIFT + 6 == 64 && TOTAL_SHIFT + 24 == COUNT_SHIFT);

/// `word` ([`WAITS`]) with a wait of `us` more.
fn with_wait(word: u64, us: u64) -> u64 {
    let us = us.min(US_CAP);
    let longest = (word & US_CAP).max(us);
    let total = (((word >> TOTAL_SHIFT) & US_CAP) + us).min(US_CAP);
    let count = (((word >> COUNT_SHIFT) & COUNT_CAP) + 1).min(COUNT_CAP);
    (word & (TIME_MASK << TIME_SHIFT)) | (count << COUNT_SHIFT) | (total << TOTAL_SHIFT) | longest
}

/// What a [`WAITS`] word says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Waits {
    time: u64,
    count: u64,
    total_us: u64,
    longest_us: u64,
}

impl Waits {
    fn of(word: u64) -> Waits {
        Waits {
            time: word >> TIME_SHIFT,
            count: (word >> COUNT_SHIFT) & COUNT_CAP,
            total_us: (word >> TOTAL_SHIFT) & US_CAP,
            longest_us: word & US_CAP,
        }
    }
}

/// The times between presents counted so far, in full (a [`WAITS`] word has only their last 6 bits), set by each
/// present just after it takes the word ([`take_waits`]): a key is tagged with it as read before its wait is
/// counted, so that a tag is never of a time after the wait's own, and a key is never said with a time 64
/// presents later.
static TIMES: AtomicU64 = AtomicU64::new(0);

/// The longest wait's time between presents (in full, [`TIMES`]), microseconds and key. Written only by a wait
/// that is the longest of its time so far while that time lasts, and only if the lock is free; read only for a
/// line, and only if free: no thread ever waits for it.
static LONGEST_KEY: Mutex<(u64, u64, String)> = Mutex::new((u64::MAX, 0, String::new()));

/// A title thread waited `us` (a millisecond or more) for the pipeline `key` (`crate::pipeline::make`, `ready`,
/// after the wait's outcome is taken). Never waits: one atomic step (a compare-and-swap loop), and the key only if
/// its lock is free.
pub(crate) fn pipeline_wait(us: u64, key: &str) {
    if let Some(time) = count_wait(&WAITS, &TIMES, us) {
        keep_key(&WAITS, &LONGEST_KEY, time, us, key);
    }
}

/// Adds a wait of `us` to `waits` in one atomic step: the time between presents it is of, in full, if it is the
/// longest of that time so far and that time's full count was read before ([`TIMES`]; Acquire: a count read is
/// never of a time the word has not begun, [`take_waits`]). A wait counted as a present begins the next time keeps
/// no key.
fn count_wait(waits: &AtomicU64, times: &AtomicU64, us: u64) -> Option<u64> {
    let time = times.load(Acquire);
    let before = waits.fetch_update(Relaxed, Relaxed, |word| Some(with_wait(word, us))).unwrap_or_else(|word| word);
    ((before & US_CAP) < us.min(US_CAP) && before >> TIME_SHIFT == time & TIME_MASK).then_some(time)
}

/// Keeps `key` as that of the longest wait of the time `time` (in full), of `us`, if the key's lock is free and
/// that time still lasts: a time a present has taken meanwhile is said without its key. (A thread late by a
/// multiple of 64 presents keeps its key with its own time's tag, which no later line matches.)
fn keep_key(waits: &AtomicU64, longest: &Mutex<(u64, u64, String)>, time: u64, us: u64, key: &str) {
    let mut longest = match longest.try_lock() {
        Ok(longest) => longest,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    if waits.load(Relaxed) >> TIME_SHIFT != time & TIME_MASK {
        return;
    }
    let us = us.min(US_CAP);
    if longest.0 != time || us > longest.1 {
        longest.0 = time;
        longest.1 = us;
        longest.2.clear();
        longest.2.push_str(key);
    }
}

/// Takes the waits of the time between presents now ending from `waits` whole, and begins the time `next` (in
/// full), set in `times` after it (Release: a wait that reads it counts itself in that time or a later one,
/// [`count_wait`]).
fn take_waits(waits: &AtomicU64, times: &AtomicU64, next: u64) -> Waits {
    let word = waits.swap((next & TIME_MASK) << TIME_SHIFT, Relaxed);
    times.store(next, Release);
    Waits::of(word)
}

/// The key of the longest of `waits`, of the time `time` (in full): `-` where none is known for it (no wait, its
/// key's lock was taken as it ended, or its time was taken as it ended), `busy` where the lock is taken now (never
/// waited for).
fn longest_key(longest: &Mutex<(u64, u64, String)>, waits: &Waits, time: u64) -> String {
    let pick = |longest: &(u64, u64, String)| {
        if waits.count != 0 && longest.0 == time && longest.1 == waits.longest_us {
            longest.2.clone()
        } else {
            "-".to_owned()
        }
    };
    match longest.try_lock() {
        Ok(longest) => pick(&longest),
        Err(TryLockError::Poisoned(e)) => pick(&e.into_inner()),
        Err(TryLockError::WouldBlock) => "busy".to_owned(),
    }
}

/// The heap buffer views passes (`crate::draw`'s `heap_buffers`, once a frame on a recording thread, which a
/// title's render thread may wait for) that ended since the last present, in one word taken whole at each present:
/// the longest in microseconds (bits 0 to 31, stopping at its largest, said with a `+`) and how many of them looked
/// at every slot (bits 32 to 63). Each pass adds itself in one atomic step ([`heap_pass`]).
static HEAP_PASSES: AtomicU64 = AtomicU64::new(0);
const HEAP_US_CAP: u64 = u32::MAX as u64;
const HEAP_FULL_SHIFT: u32 = 32;

/// `word` ([`HEAP_PASSES`]) with a pass of `us` more, which looked at every slot if `full`.
fn with_heap_pass(word: u64, us: u64, full: bool) -> u64 {
    let longest = (word & HEAP_US_CAP).max(us.min(HEAP_US_CAP));
    let full = ((word >> HEAP_FULL_SHIFT) + u64::from(full)).min(HEAP_US_CAP);
    full << HEAP_FULL_SHIFT | longest
}

/// What a [`HEAP_PASSES`] word says: the longest pass's microseconds, and the passes over every slot.
fn heap_passes_of(word: u64) -> (u64, u64) {
    (word & HEAP_US_CAP, word >> HEAP_FULL_SHIFT)
}

/// A heap buffer views pass took `us` microseconds, over every slot if `full`. Never waits: one atomic step.
pub(crate) fn heap_pass(us: u64, full: bool) {
    let _ = HEAP_PASSES.fetch_update(Relaxed, Relaxed, |word| Some(with_heap_pass(word, us, full)));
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
    /// The layer's own D3D12 creation calls: how many, microseconds, bytes asked for ([`CREATE`]).
    create: [u64; 3],
    /// The layer's `UpdateTileMappings` calls: how many, microseconds, bytes mapped ([`TILE_MAP`]).
    tile_map: [u64; 3],
    /// The title's textures placed in D3D12 Memory Allocator's heaps: how many, microseconds, bytes
    /// ([`TEX_PLACE`]); and the heaps the allocator made: how many, microseconds, bytes
    /// (`crate::texheap::heaps_made`).
    tex_place: [u64; 3],
    tex_heaps: [u64; 3],
    /// Microseconds in the title's ray-tracing builds, rehydrates and copies, and in its size asks
    /// ([`RT_CALL_US`]).
    rt_call_us: [u64; 2],
    /// Microseconds the submissions spent preparing, and waiting for the card (the frame line's `preparing` and
    /// `gpu_wait`, `crate::host::submission_us`).
    submission_us: [u64; 2],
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
            create: CREATE.each_ref().map(|c| c.load(Relaxed)),
            tile_map: TILE_MAP.each_ref().map(|c| c.load(Relaxed)),
            tex_place: TEX_PLACE.each_ref().map(|c| c.load(Relaxed)),
            tex_heaps: crate::texheap::heaps_made(),
            rt_call_us: RT_CALL_US.each_ref().map(|c| c.load(Relaxed)),
            submission_us: crate::host::submission_us(),
        }
    }

    /// What grew from `before` to these.
    fn since(&self, before: &Counts) -> Counts {
        fn grew<const N: usize>(now: &[u64; N], before: &[u64; N]) -> [u64; N] {
            std::array::from_fn(|i| now[i].wrapping_sub(before[i]))
        }
        Counts {
            draws: self.draws.wrapping_sub(before.draws),
            rt: grew(&self.rt, &before.rt),
            blocked_sweep_us: self.blocked_sweep_us.wrapping_sub(before.blocked_sweep_us),
            land_us: self.land_us.wrapping_sub(before.land_us),
            tex_us: self.tex_us.wrapping_sub(before.tex_us),
            scene_cuts: self.scene_cuts.wrapping_sub(before.scene_cuts),
            load_hold_edges: self.load_hold_edges.wrapping_sub(before.load_hold_edges),
            create: grew(&self.create, &before.create),
            tile_map: grew(&self.tile_map, &before.tile_map),
            tex_place: grew(&self.tex_place, &before.tex_place),
            tex_heaps: grew(&self.tex_heaps, &before.tex_heaps),
            rt_call_us: grew(&self.rt_call_us, &before.rt_call_us),
            submission_us: grew(&self.submission_us, &before.submission_us),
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
    /// The time between presents now counted in [`WAITS`], in full ([`TIMES`]).
    time: u64,
    /// The time between presents from which a line is said ([`long_us`]).
    long_us: u32,
}

impl Watch {
    pub(crate) fn new() -> Self {
        let time = TIMES.load(Relaxed).wrapping_add(1);
        let _ = take_waits(&WAITS, &TIMES, time);
        SEEN.store(0, Relaxed);
        HEAP_PASSES.store(0, Relaxed);
        let long_us = long_us();
        if long_us != LONG_US {
            tracing::info!(ms = long_us / 1_000, "frames: a long time between the title's presents is said from VICITY_LONG_FRAME_MS");
        }
        Watch { last: Counts::now(), said: None, unsaid: 0, time, long_us }
    }

    /// A present at `at`, `interval_us` after the one before (`None` for the first), with the counters `now`:
    /// the line to say, if one is.
    fn step(&mut self, interval_us: Option<u32>, at: Instant, now: Counts) -> Option<Said> {
        let over = now.since(&self.last);
        self.last = now;
        let interval_us = interval_us.filter(|&us| us >= self.long_us)?;
        let since_said = self.said.map(|s| at.saturating_duration_since(s).as_micros().min(u128::from(u64::MAX)) as u64);
        if !says(interval_us, self.long_us, since_said) {
            self.unsaid += 1;
            return None;
        }
        self.said = Some(at);
        Some(Said { interval_us, over, unsaid: std::mem::take(&mut self.unsaid) })
    }

    /// The title presented at `at`, `interval_us` after its present before (`None` for the first). Under the
    /// presenter's lock: waits for no lock (it only tries [`DUE`]'s), reads no title pointer (only the pager's
    /// fixed pause byte, for a line due) and says nothing. Beyond the counters and the words taken for the next
    /// time ([`WAITS`], [`TIMES`], [`SEEN`]) it does nothing unless a line is due and INFO is on; a line due is a
    /// few relaxed loads left in [`DUE`] (if free), said by [`say_due`] once the lock is let go.
    pub(crate) fn presented(&mut self, interval_us: Option<u32>, at: Instant) {
        let said = self.step(interval_us, at, Counts::now());
        let ended = self.time;
        self.time = self.time.wrapping_add(1);
        let waits = take_waits(&WAITS, &TIMES, self.time);
        let seen = Seen::of(SEEN.swap(0, Relaxed));
        let heap_passes = heap_passes_of(HEAP_PASSES.swap(0, Relaxed));
        let Some(said) = said else {
            return;
        };
        if !tracing::enabled!(tracing::Level::INFO) {
            return;
        }
        leave_due(&DUE, Due {
            frame: crate::queue::presented(),
            said,
            time: ended,
            waits,
            seen,
            heap_passes,
            // The title's pause reasons: a byte at a fixed place in its image, as the pager reads it.
            sys_pause: crate::pager::sys_pause(),
            queued: crate::pipeline::making(),
            held_at_load: crate::pipeline::held_at_phases(),
            compile_hold: crate::pipeline::menu_limited(),
        });
    }
}

/// A line due, as the present that ends the long time took it under the presenter's lock ([`Watch::presented`]).
struct Due {
    frame: u64,
    said: Said,
    /// The time between presents it ends, in full ([`TIMES`]), and its waits.
    time: u64,
    waits: Waits,
    seen: Seen,
    /// The longest heap pass's microseconds and the passes over every slot ([`HEAP_PASSES`]).
    heap_passes: (u64, u64),
    sys_pause: Option<u8>,
    queued: u64,
    held_at_load: bool,
    compile_hold: bool,
}

/// The line the last present left due, to be said once the presenter's lock is let go. A plain static, not a
/// thread-local: the engine's static TLS block is slot 0 of every thread's TLS array, which the mod menu VISE reads
/// as the title's block (`vicity_loader`, `tls`); a thread-local of this size took the engine's template over the
/// word VISE checks there (at 0x1454), whose 0xffffffff stopped its script ticks. Only ever tried, never waited
/// for ([`leave_due`], [`take_due`]): a line that finds it taken is dropped. Presents are one at a time under the
/// presenter's lock, so it is all but never taken.
static DUE: Mutex<Option<Due>> = Mutex::new(None);

/// Leaves `due` in `slot`, over a line left before and not said; dropped (a diagnostic line only) if the slot is
/// taken: never waits.
fn leave_due(slot: &Mutex<Option<Due>>, due: Due) {
    match slot.try_lock() {
        Ok(mut slot) => *slot = Some(due),
        Err(TryLockError::Poisoned(e)) => *e.into_inner() = Some(due),
        Err(TryLockError::WouldBlock) => {}
    }
}

/// Takes the line left in `slot`, if there is one and the slot is free: never waits (a line not taken stays for
/// the next present's).
fn take_due(slot: &Mutex<Option<Due>>) -> Option<Due> {
    match slot.try_lock() {
        Ok(mut slot) => slot.take(),
        Err(TryLockError::Poisoned(e)) => e.into_inner().take(),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Says the line the last present left due, if it did: called by the present (`crate::host`, `Host::present`)
/// after it has let the presenter's lock go, so that writing the line (to stderr, which another writer may hold)
/// never holds a present back under that lock.
pub(crate) fn say_due() {
    let Some(due) = take_due(&DUE) else {
        return;
    };
    let ms = |us: u64| format!("{:.1}", us as f64 / 1e3);
    let mb = |bytes: u64| format!("{:.1}", bytes as f64 / 1e6);
    // A wait figure at its largest is said with a `+`.
    let wait_ms = |us: u64| if us == US_CAP { format!("{}+", ms(us)) } else { ms(us) };
    let heap_ms = |us: u64| if us == HEAP_US_CAP { format!("{}+", ms(us)) } else { ms(us) };
    let waits = due.waits;
    let count = if waits.count == COUNT_CAP { format!("{}+", waits.count) } else { waits.count.to_string() };
    let seen = due.seen;
    // Held at the present or at any look of the input poll over the time.
    let sys_pause_seen = match (due.sys_pause, seen.sys_pause) {
        (None, 0) => None,
        (now, seen) => Some(now.unwrap_or(0) | seen),
    };
    let hex = |byte: Option<u8>| byte.map_or_else(|| "-".to_owned(), |b| format!("{b:#04x}"));
    let over = due.said.over;
    tracing::info!(
        frame = due.frame,
        interval_ms = %ms(u64::from(due.said.interval_us)),
        pipeline_waits = %count,
        pipeline_wait_ms = %wait_ms(waits.total_us),
        longest_wait_ms = %wait_ms(waits.longest_us),
        longest_wait_key = %longest_key(&LONGEST_KEY, &waits, due.time),
        pipelines_queued = due.queued,
        rt_builds = over.rt[0],
        rt_updates = over.rt[1],
        rt_tops = over.rt[2],
        rt_rehydrates = over.rt[3],
        rt_streamed_triangles = over.rt[4],
        blocked_sweep_ms = %ms(over.blocked_sweep_us),
        land_ms = %ms(over.land_us),
        tex_ms = %ms(over.tex_us),
        heap_pass_ms = %heap_ms(due.heap_passes.0),
        heap_passes_full = due.heap_passes.1,
        create_calls = over.create[0],
        create_ms = %ms(over.create[1]),
        create_mb = %mb(over.create[2]),
        tile_map_calls = over.tile_map[0],
        tile_map_ms = %ms(over.tile_map[1]),
        tile_map_mb = %mb(over.tile_map[2]),
        tex_place_calls = over.tex_place[0],
        tex_place_ms = %ms(over.tex_place[1]),
        tex_place_mb = %mb(over.tex_place[2]),
        tex_heaps_made = over.tex_heaps[0],
        tex_heap_ms = %ms(over.tex_heaps[1]),
        tex_heap_mb = %mb(over.tex_heaps[2]),
        rt_record_ms = %ms(over.rt_call_us[0]),
        rt_prebuild_ms = %ms(over.rt_call_us[1]),
        preparing_ms = %ms(over.submission_us[0]),
        gpu_wait_ms = %ms(over.submission_us[1]),
        draws = over.draws,
        sys_pause = %hex(due.sys_pause),
        sys_pause_seen = %hex(sys_pause_seen),
        sys_pause_kinds_seen = %sys_pause_seen.map_or_else(|| "-".to_owned(), crate::pager::sys_pause_kinds),
        menu_cause = seen.latest_text(),
        menu_causes_seen = %seen.causes_text(),
        held_at_load = due.held_at_load || over.load_hold_edges != 0,
        compile_hold = due.compile_hold,
        scene_cuts = over.scene_cuts,
        last_title_event = %crate::host::newest_title_event_text(),
        unsaid_since_last = due.said.unsaid,
        "frames: a long time between the title's presents"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_long_time_is_said_at_most_once_in_two_seconds() {
        assert!(!says(LONG_US - 1, LONG_US, None));
        assert!(says(LONG_US, LONG_US, None));
        assert!(says(1_184_000, LONG_US, Some(SPACING_US)));
        assert!(!says(1_184_000, LONG_US, Some(SPACING_US - 1)));
        assert!(!says(16_000, LONG_US, Some(u64::MAX)));
        assert!(says(LONG_US, LONG_US, Some(u64::MAX)));
        // From VICITY_LONG_FRAME_MS=50.
        assert!(says(50_000, 50_000, None));
        assert!(!says(49_999, 50_000, None));
    }

    #[test]
    fn the_long_time_is_read_in_milliseconds_and_clamped() {
        assert_eq!(long_us_of(None), LONG_US);
        assert_eq!(long_us_of(Some("")), LONG_US);
        assert_eq!(long_us_of(Some("fast")), LONG_US);
        assert_eq!(long_us_of(Some("75.5")), LONG_US);
        assert_eq!(long_us_of(Some("75")), 75_000);
        assert_eq!(long_us_of(Some(" 100 \n")), 100_000);
        assert_eq!(long_us_of(Some("30")), 30_000);
        assert_eq!(long_us_of(Some("29")), 30_000);
        assert_eq!(long_us_of(Some("0")), 30_000);
        assert_eq!(long_us_of(Some("-5")), 30_000);
        assert_eq!(long_us_of(Some("10000")), 10_000_000);
        assert_eq!(long_us_of(Some("10001")), 10_000_000);
        assert_eq!(long_us_of(Some("99999999999999999999")), LONG_US);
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
            create: [5, 1_000, 64 << 20],
            tile_map: [2, 30, 1 << 16],
            tex_place: [100, 2_000, 1 << 20],
            tex_heaps: [1, 3_000, 32 << 20],
            rt_call_us: [10, 20],
            submission_us: [1_300, u64::MAX],
        };
        let now = Counts {
            draws: 4_010,
            rt: [3, 2, 4, 9, 120_005],
            blocked_sweep_us: 250_100,
            land_us: 9,
            tex_us: 4,
            scene_cuts: 3,
            load_hold_edges: 3,
            create: [7, 81_000, 192 << 20],
            tile_map: [9, 230, 5 << 16],
            tex_place: [600, 9_000, 3 << 20],
            tex_heaps: [3, 9_000, 96 << 20],
            rt_call_us: [4_010, 520],
            submission_us: [7_300, 99],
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
                load_hold_edges: 2,
                create: [2, 80_000, 128 << 20],
                tile_map: [7, 200, 4 << 16],
                tex_place: [500, 7_000, 2 << 20],
                tex_heaps: [2, 6_000, 64 << 20],
                rt_call_us: [4_000, 500],
                submission_us: [6_000, 100],
            }
        );
        assert_eq!(now.since(&now), Counts::default());
    }

    /// A creation call is counted once, with its time and the bytes it asked for, and gives back what it made.
    #[test]
    fn a_creation_is_counted_with_its_time_and_bytes() {
        let before = CREATE.each_ref().map(|c| c.load(Relaxed));
        let made = create(4 << 20, || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            7
        });
        created_bytes(1 << 20);
        let after = CREATE.each_ref().map(|c| c.load(Relaxed));
        assert_eq!(made, 7);
        // (Other tests may make things meanwhile: at least this one's.)
        assert!(after[0] > before[0]);
        assert!(after[1] - before[1] >= 2_000);
        assert!(after[2] - before[2] >= 5 << 20);
    }

    #[test]
    fn the_watch_says_long_times_spaced_and_counts_the_others() {
        let mut watch = Watch { last: Counts::default(), said: None, unsaid: 0, time: 0, long_us: LONG_US };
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

    /// With `VICITY_LONG_FRAME_MS=75`, a hitch of 80 ms is said, one of 74 ms is not.
    #[test]
    fn the_watch_says_from_the_long_time_asked() {
        let mut watch = Watch { last: Counts::default(), said: None, unsaid: 0, time: 0, long_us: long_us_of(Some("75")) };
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert_eq!(watch.step(None, at(0), Counts::default()), None);
        assert_eq!(watch.step(Some(74_000), at(74), Counts::default()), None);
        assert_eq!(watch.unsaid, 0);
        assert_eq!(
            watch.step(Some(80_000), at(154), Counts::default()),
            Some(Said { interval_us: 80_000, over: Counts::default(), unsaid: 0 })
        );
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
            let before = Waits::of(WAITS.load(Relaxed)).count;
            pipeline_wait(7_000, "held");
            let after = Waits::of(WAITS.load(Relaxed));
            let counted = after.count > before || after.count == COUNT_CAP;
            let times = TIMES.load(Relaxed);
            let _ = sent.send((counted, longest_key(&LONGEST_KEY, &after, times), crate::host::newest_title_event_text()));
        });
        let answer = got.recv_timeout(std::time::Duration::from_secs(5));
        drop((key, moments));
        other.join().unwrap();
        let (counted, key, moments) = answer.expect("a diagnostic waited for a lock");
        assert!(counted);
        assert_eq!((key.as_str(), moments.as_str()), ("busy", "busy"));
    }

    #[test]
    fn a_waits_figure_stops_at_its_largest() {
        assert_eq!(
            Waits::of(with_wait(with_wait(0, 3_000), 7_000)),
            Waits { time: 0, count: 2, total_us: 10_000, longest_us: 7_000 }
        );
        let mut word = 5 << TIME_SHIFT;
        for _ in 0..2_000 {
            word = with_wait(word, 10_000);
        }
        assert_eq!(Waits::of(word), Waits { time: 5, count: COUNT_CAP, total_us: US_CAP, longest_us: 10_000 });
        assert_eq!(Waits::of(with_wait(0, u64::MAX)), Waits { time: 0, count: 1, total_us: US_CAP, longest_us: US_CAP });
    }

    /// A present that takes the waits between two of them never parts a line's figures: each taking has the count,
    /// the sum and the longest of the same waits, and no wait is lost.
    #[test]
    fn a_present_takes_the_waits_figures_together() {
        let (waits, times) = (std::sync::Arc::new(AtomicU64::new(0)), std::sync::Arc::new(AtomicU64::new(0)));
        let draws = {
            let (waits, times) = (waits.clone(), times.clone());
            std::thread::spawn(move || {
                // 1,000 waits of 2 ms: below every figure's largest value, whatever a taking finds.
                for _ in 0..1_000 {
                    count_wait(&waits, &times, 2_000);
                    for _ in 0..200 {
                        std::hint::spin_loop();
                    }
                }
            })
        };
        let (mut time, mut taken) = (0, 0);
        let mut take = || {
            time += 1;
            let w = take_waits(&waits, &times, time);
            assert_eq!(
                (w.total_us, w.longest_us),
                (w.count * 2_000, if w.count == 0 { 0 } else { 2_000 }),
                "{w:?}"
            );
            taken += w.count;
        };
        while !draws.is_finished() {
            take();
        }
        draws.join().unwrap();
        take();
        assert_eq!(taken, 1_000);
    }

    /// A wait's key is said only with its own time's figures: a writer late past the present keeps no key (else a
    /// wait of the same microseconds in the next time, whose own key was not kept, would be said with it), and a
    /// key is never said with a time 64 presents later, whose waits' word has the same last bits.
    #[test]
    fn a_key_is_said_only_with_its_own_time() {
        let (waits, times) = (AtomicU64::new(0), AtomicU64::new(0));
        let longest = Mutex::new((u64::MAX, 0, String::new()));
        // A waits 100 ms in time 0; a present takes the time before A's thread comes to keep its key.
        let a = count_wait(&waits, &times, 100_000).unwrap();
        let first = take_waits(&waits, &times, 1);
        assert_eq!((first.count, first.total_us, first.longest_us), (1, 100_000, 100_000));
        keep_key(&waits, &longest, a, 100_000, "a");
        assert_eq!(longest_key(&longest, &first, 0), "-");
        // B waits as long in time 1 and cannot keep its key (its lock taken): said with none, not with A's.
        let b = count_wait(&waits, &times, 100_000).unwrap();
        {
            let _taken = longest.lock().unwrap();
            keep_key(&waits, &longest, b, 100_000, "b");
        }
        assert_eq!(longest_key(&longest, &take_waits(&waits, &times, 2), 1), "-");
        // C waits as long in time 2 and keeps its key; a shorter wait after it is not the longest.
        let c = count_wait(&waits, &times, 100_000).unwrap();
        keep_key(&waits, &longest, c, 100_000, "c");
        assert_eq!(count_wait(&waits, &times, 50_000), None);
        let third = take_waits(&waits, &times, 3);
        assert_eq!((third.count, third.total_us, third.longest_us), (2, 150_000, 100_000));
        assert_eq!(longest_key(&longest, &third, 2), "c");
        // Time 66, 64 presents on (the same last bits as C's): D waits as long and cannot keep its key; C's is not
        // said with it.
        for next in 4..=66 {
            take_waits(&waits, &times, next);
        }
        let d = count_wait(&waits, &times, 100_000).unwrap();
        {
            let _taken = longest.lock().unwrap();
            keep_key(&waits, &longest, d, 100_000, "d");
        }
        assert_eq!(longest_key(&longest, &take_waits(&waits, &times, 67), 66), "-");
        // Time 130: a shorter wait than C's keeps its own key over C's.
        for next in 68..=130 {
            take_waits(&waits, &times, next);
        }
        let e = count_wait(&waits, &times, 50_000).unwrap();
        keep_key(&waits, &longest, e, 50_000, "e");
        assert_eq!(longest_key(&longest, &take_waits(&waits, &times, 131), 130), "e");
        // F waits in time 131, and its thread comes to keep its key only 64 presents on, in time 195 (the same
        // last bits): its key keeps time 131's tag, so it is not said with G, as long in time 195, whose own key
        // was not kept.
        let f = count_wait(&waits, &times, 100_000).unwrap();
        for next in 132..=195 {
            take_waits(&waits, &times, next);
        }
        let g = count_wait(&waits, &times, 100_000).unwrap();
        keep_key(&waits, &longest, f, 100_000, "f");
        {
            let _taken = longest.lock().unwrap();
            keep_key(&waits, &longest, g, 100_000, "g");
        }
        assert_eq!(longest_key(&longest, &take_waits(&waits, &times, 196), 195), "-");
        // A wait counted as a present begins the next time, with the full count read before of the time before,
        // keeps no key (it is still counted).
        take_waits(&waits, &times, 197);
        times.store(196, Relaxed);
        assert_eq!(count_wait(&waits, &times, 200_000), None);
        assert_eq!(Waits::of(waits.load(Relaxed)).longest_us, 200_000);
    }

    fn a_due(frame: u64) -> Due {
        Due {
            frame,
            said: Said { interval_us: 400_000, over: Counts::default(), unsaid: 0 },
            time: 0,
            waits: Waits::default(),
            seen: Seen::of(0),
            heap_passes: (0, 0),
            sys_pause: None,
            queued: 0,
            held_at_load: false,
            compile_hold: false,
        }
    }

    /// The heap passes' word keeps the longest pass and counts those over every slot; each figure stops at its
    /// largest.
    #[test]
    fn a_heap_pass_word_keeps_the_longest_and_counts_the_full_ones() {
        assert_eq!(heap_passes_of(0), (0, 0));
        let word = with_heap_pass(with_heap_pass(with_heap_pass(0, 3_000, false), 140_000, true), 9_000, true);
        assert_eq!(heap_passes_of(word), (140_000, 2));
        assert_eq!(heap_passes_of(with_heap_pass(0, u64::MAX, false)), (HEAP_US_CAP, 0));
        let full = with_heap_pass(HEAP_US_CAP << HEAP_FULL_SHIFT, 1, true);
        assert_eq!(heap_passes_of(full), (1, HEAP_US_CAP));
    }

    /// A line due is taken once, and the next taking finds none (no subscriber here: nothing is written, the
    /// slot is only emptied).
    #[test]
    fn a_line_due_is_taken_once() {
        let slot = Mutex::new(None);
        leave_due(&slot, a_due(1));
        assert_eq!(take_due(&slot).map(|due| due.frame), Some(1));
        assert!(take_due(&slot).is_none());
        // The present's own slot: one line left, said once by the first `say_due`; the second finds none.
        leave_due(&DUE, a_due(2));
        say_due();
        say_due();
        assert!(take_due(&DUE).is_none());
    }

    /// With the slot taken elsewhere, neither leaving a line nor taking one waits: the line left is dropped, and
    /// the one there stays.
    #[test]
    fn a_line_due_never_waits_for_its_slot() {
        let slot = Mutex::new(None);
        leave_due(&slot, a_due(1));
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let held = slot.lock().unwrap();
            s.spawn(|| {
                leave_due(&slot, a_due(2));
                let _ = sent.send(take_due(&slot).is_none());
            });
            let answer = got.recv_timeout(std::time::Duration::from_secs(5));
            drop(held);
            assert_eq!(answer, Ok(true), "a line due waited for its slot");
        });
        assert_eq!(take_due(&slot).map(|due| due.frame), Some(1));
    }
}
