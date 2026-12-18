//! Lab-only phone timeline. All timestamps, including the ones read under
//! LINE and the guest fence lock, use raw QPC. The writer never calls into
//! the engine. Normal exit attempts a final drain. A busy writer, open wait,
//! unpublished reservation or forced exit may still lose the tail. See #114.
//!
//! r3 adds a wall-clock partition of every thread: the existing
//! `submitzones` place changes ([`zone`]), completed spans published once
//! at exit ([`begin`]), submission lock holds, and an `End` record that says
//! whether every reservation made before the stop is in the file.

use std::cell::UnsafeCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Write};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::*;

const CAPACITY: usize = 1 << 18;
const MAX_ROWS: u64 = 1 << 24;
const WHY: u8 = crate::host::WHY_FENCE as u8;
const UNKNOWN: i8 = -1;
/// Writer-made rows: the sum of sub-threshold spans of one kind on one thread.
const SUM: i8 = -2;
/// Writer-made rows: a zone segment or lock hold still open at the stop.
const OPEN: i8 = -3;
/// A zone event's place outside every `submitzones` place.
pub(crate) const OUTSIDE: u8 = u8::MAX;
/// Places 0..=25 (`submitzones::place_idx`) and [`OUTSIDE`].
const PLACES: usize = 27;
/// Submission lock sites for [`lock_taken`] / [`lock_free`].
pub(crate) const LOCK_SUBMIT: u8 = 0;
pub(crate) const LOCK_SETTLE: u8 = 1;
pub(crate) const LOCK_CUT: u8 = 2;
pub(crate) const LOCK_OWN: u8 = 3;
pub(crate) const LOCK_KEEP: u8 = 4;
pub(crate) const LOCK_HAND: u8 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    #[default]
    Entry,
    PresentWait,
    BeforePresent,
    BeforeReady,
    BeforeTimeout,
    EventRegister,
    EventArmed,
    EventReady,
    ValueWait,
    ValueWoke,
    ValueFailed,
    SubmissionWait,
    Settle,
    Settled,
    SubmittedLock,
    LineLock,
    RelayWait,
    LineAgain,
    RelayReturn,
    RegistryLock,
    WaitersLock,
    Checked,
    UnregisterLock,
    Wake,
    Failed,
    Submit,
    Flight,
    Issue,
    Defer,
    Observed,
    CardBegin,
    CardEnd,
    CardFailed,
    LandBegin,
    LandEnd,
    LandWrite,
    RelayThread,
    LanderThread,
    HelperThread,
    ValueThread,
    Anchor,
    RelaySignal,
    Publish,
    Present,
    Loss,
    Limit,
    // r3. Zone is a place change (why = place); the writer turns them into
    // segment rows (fence = start, qpc = end) and ZoneShort runs.
    Zone,
    ZoneShort,
    // Spans: fence = start, qpc = end, completed = thread cycles if on.
    DxgiPresent,
    Ecl,
    ListClose,
    ListOpen,
    TitleReset,
    PresenterLock,
    PsoMiss,
    PsoMake,
    TitleSleep,
    HeapPass,
    LockTaken,
    LockFree,
    LockHold,
    End,
}

impl Kind {
    fn span(self) -> bool {
        matches!(self, Kind::DxgiPresent | Kind::Ecl | Kind::ListClose | Kind::ListOpen | Kind::TitleReset
            | Kind::PresenterLock | Kind::PsoMiss | Kind::PsoMake | Kind::TitleSleep | Kind::HeapPass)
    }
}

// Target on Submit / Flight is the queue's host fence value. A null-event
// Entry has no queue argument. The writer joins it to Issue via Publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
struct Event {
    qpc: u64,
    fence: u64,
    target: u64,
    completed: u64,
    graphics: u64,
    compute: u64,
    lists: u32,
    present: u32,
    tid: u32,
    kind: Kind,
    queue: i8,
    why: u8,
}

const _: () = assert!(size_of::<Event>() == 64);

struct Slot {
    ready: AtomicBool,
    event: UnsafeCell<MaybeUninit<Event>>,
}

// SAFETY: only the successful head claimant writes this slot. A consumer
// takes it after ready (release/acquire), and only one consumer can claim
// the read. No reuse until tail advances (release/acquire).
unsafe impl Sync for Slot {}

struct Ring<const N: usize> {
    reading: AtomicBool,
    head: AtomicU64,
    tail: AtomicU64,
    dropped: AtomicU64,
    slots: [Slot; N],
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Self {
            reading: AtomicBool::new(false),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            slots: [const { Slot {
                ready: AtomicBool::new(false),
                event: UnsafeCell::new(MaybeUninit::uninit()),
            } }; N],
        }
    }

    fn push(&self, event: Event) {
        let mut pos = self.head.load(Relaxed);
        loop {
            let tail = self.tail.load(Acquire);
            // A stale local head can lag a concurrent drain. In that case
            // the CAS below must fail and refresh it.
            if pos.saturating_sub(tail) >= N as u64 {
                self.dropped.fetch_add(1, Relaxed);
                return;
            }
            match self.head.compare_exchange_weak(pos, pos + 1, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(now) => pos = now,
            }
        }
        let slot = &self.slots[pos as usize % N];
        // SAFETY: unique reservation, not yet published (see Slot).
        unsafe { (*slot.event.get()).write(event) };
        slot.ready.store(true, Release);
    }

    // Never pass a reserved slot whose writer has not published it yet.
    fn pop(&self) -> Option<(u64, Event)> {
        if self.reading.swap(true, Acquire) {
            return None;
        }
        let pos = self.tail.load(Relaxed);
        let slot = &self.slots[pos as usize % N];
        if !slot.ready.load(Acquire) {
            self.reading.store(false, Release);
            return None;
        }
        // SAFETY: the single reader holds this slot until the tail store.
        let event = unsafe { (*slot.event.get()).assume_init_read() };
        slot.ready.store(false, Relaxed);
        self.tail.store(pos + 1, Release);
        self.reading.store(false, Release);
        Some((pos, event))
    }
}

static RING: Ring<CAPACITY> = Ring::new();
static ON: AtomicBool = AtomicBool::new(false);
static ONE_QUEUE: AtomicBool = AtomicBool::new(false);
static PRESENT: AtomicU32 = AtomicU32::new(0);
/// Producers past the first enable check and not yet done ([`record`]).
/// The stop waits (bounded, on the exiting thread) for zero.
static ACTIVE: AtomicU32 = AtomicU32::new(0);
/// `VICITY_PHONE_TAIL_CPU=1`: thread cycle counts next to wall time.
static CPU: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    let mut ticks = 0;
    // SAFETY: a writable counter.
    unsafe { QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

#[link(name = "kernel32")]
unsafe extern "system" {
    // In windows-sys behind a feature this crate does not enable.
    fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
}

/// This thread's cycle count when enabled, else 0. One system call.
#[inline]
fn cpu() -> u64 {
    let mut cycles = 0;
    if CPU.load(Relaxed) {
        // SAFETY: the current-thread pseudo handle and a writable count.
        unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    }
    cycles
}

/// The time stamp counter, to convert thread cycles to seconds.
fn tsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a plain instruction.
    let ticks = unsafe { core::arch::x86_64::_rdtsc() };
    #[cfg(not(target_arch = "x86_64"))]
    let ticks = 0;
    ticks
}

// Admission: increment, then recheck with SeqCst against the stop's SeqCst
// store and load. Either the stop sees this producer or this producer sees
// the stop. Lock-free and allocation-free; a suspended producer only holds
// back the stop's bounded wait, which then marks the capture incomplete.
#[inline(always)]
fn record<const N: usize>(enabled: &AtomicBool, ring: &Ring<N>, make: impl FnOnce() -> Event) {
    if enabled.load(Relaxed) {
        ACTIVE.fetch_add(1, SeqCst);
        if enabled.load(SeqCst) {
            let qpc = now();
            let mut event = make();
            event.qpc = qpc;
            // SAFETY: plain query, does not initialize Rust thread state.
            event.tid = unsafe { GetCurrentThreadId() };
            if event.kind == Kind::Present {
                PRESENT.store(event.present, Relaxed);
            } else {
                event.present = PRESENT.load(Relaxed);
            }
            ring.push(event);
        }
        ACTIVE.fetch_sub(1, Release);
    }
}

/// A `submitzones` place change on this thread: `place()` is the place now
/// active, [`OUTSIDE`] for none. Off: one relaxed load and branch.
#[inline]
pub(crate) fn zone(place: impl FnOnce() -> u8) {
    emit(|| Event { kind: Kind::Zone, queue: UNKNOWN, why: place(), completed: cpu(), ..Event::default() });
}

/// A call timed from [`begin`] to [`Span::end`] (or its drop), published
/// once as a completed interval. Off: `begin` is one relaxed load and
/// branch, the end one compare.
#[must_use]
pub(crate) struct Span {
    kind: Kind,
    start: u64,
    cycles: u64,
}

#[inline]
pub(crate) fn begin(kind: Kind) -> Span {
    if ON.load(Relaxed) {
        Span { kind, start: now(), cycles: cpu() }
    } else {
        Span { kind, start: 0, cycles: 0 }
    }
}

impl Span {
    /// `target`, `aux` (graphics column) and `count` (lists column) as the site says.
    #[inline]
    pub(crate) fn end(mut self, target: u64, aux: u64, count: u32) {
        self.publish(target, aux, count);
    }

    #[inline]
    fn publish(&mut self, target: u64, graphics: u64, lists: u32) {
        let start = std::mem::take(&mut self.start);
        if start != 0 {
            let (kind, cycles) = (self.kind, self.cycles);
            emit(|| {
                let used = cpu();
                Event {
                    kind, queue: UNKNOWN, fence: start, target, graphics, lists,
                    completed: if used != 0 { used.saturating_sub(cycles) } else { 0 },
                    ..Event::default()
                }
            });
        }
    }
}

impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        self.publish(0, 0, 0);
    }
}

/// This thread now holds the submission lock, taken at `site` (not a
/// borrowed guard).
#[inline]
pub(crate) fn lock_taken(site: u8) {
    emit(|| Event { kind: Kind::LockTaken, queue: UNKNOWN, why: site, ..Event::default() });
}

/// This thread let the submission lock go at `site`, just after the unlock.
#[inline]
pub(crate) fn lock_free(site: u8) {
    emit(|| Event { kind: Kind::LockFree, queue: UNKNOWN, why: site, ..Event::default() });
}

#[inline(always)]
fn emit(make: impl FnOnce() -> Event) {
    record(&ON, &RING, make);
}

fn wait(kind: Kind) -> Event {
    Event { kind, queue: UNKNOWN, why: WHY, ..Event::default() }
}

#[inline]
pub(crate) fn entry(fence: usize, target: u64, completed: u64, address: impl FnOnce() -> u64) {
    emit(|| Event { fence: fence as u64, target, completed, graphics: address(), ..wait(Kind::Entry) });
}

#[inline]
pub(crate) fn present_wait() {
    emit(|| wait(Kind::PresentWait));
}

#[inline]
pub(crate) fn stage(why: usize, kind: Kind) {
    emit(|| Event { why: why as u8, ..wait(kind) });
}

#[inline]
pub(crate) fn mark(kind: Kind) {
    emit(|| Event { kind, queue: UNKNOWN, ..Event::default() });
}

#[inline]
pub(crate) fn before_end(ready: bool) {
    emit(|| Event {
        kind: if ready { Kind::BeforeReady } else { Kind::BeforeTimeout },
        queue: UNKNOWN, ..Event::default()
    });
}

#[inline]
pub(crate) fn register(fence: usize, target: u64, handle: usize) {
    emit(|| Event { fence: fence as u64, target, graphics: handle as u64, ..wait(Kind::EventRegister) });
}

#[inline]
pub(crate) fn registered(completed: u64, ready: bool) {
    emit(|| Event { completed, ..wait(if ready { Kind::EventReady } else { Kind::EventArmed }) });
}

#[inline]
pub(crate) fn value_wait(address: usize, seen: u64, ms: u32) {
    emit(|| Event { fence: address as u64, completed: seen, lists: ms, ..wait(Kind::ValueWait) });
}

#[inline]
pub(crate) fn value_end(woke: bool) {
    emit(|| wait(if woke { Kind::ValueWoke } else { Kind::ValueFailed }));
}

#[inline]
pub(crate) fn card_begin(queue: usize, target: u64) {
    emit(|| Event { kind: Kind::CardBegin, queue: queue as i8, target, ..Event::default() });
}

#[inline]
pub(crate) fn card_end(queue: usize, target: u64, armed: impl FnOnce() -> bool) {
    emit(|| Event {
        kind: if armed() { Kind::CardEnd } else { Kind::CardFailed },
        queue: queue as i8, target, ..Event::default()
    });
}

#[inline]
pub(crate) fn landed_write(at: usize, bytes: usize) {
    emit(|| Event { kind: Kind::LandWrite, queue: UNKNOWN, fence: at as u64, lists: bytes as u32, ..Event::default() });
}

#[inline]
pub(crate) fn checked(completed: u64) {
    emit(|| Event { completed, ..wait(Kind::Checked) });
}

#[inline]
pub(crate) fn wake(reached: bool) {
    emit(|| wait(if reached { Kind::Wake } else { Kind::Failed }));
}

#[inline]
pub(crate) fn submit(queue: usize, info: impl FnOnce() -> (u64, usize)) {
    emit(|| {
        let (target, lists) = info();
        Event { kind: Kind::Submit, queue: queue as i8, target, lists: lists as u32, ..Event::default() }
    });
}

#[inline]
pub(crate) fn flight(queue: usize, target: u64) {
    emit(|| Event { kind: Kind::Flight, queue: queue as i8, target, ..Event::default() });
}

#[inline]
pub(crate) fn issue(info: impl FnOnce() -> (u32, usize, u64)) {
    emit(|| {
        let (kind, fence, target) = info();
        // Mirror queues::for_kind without running a lazy initializer.
        let queue = i8::from(kind == 2 && !ONE_QUEUE.load(Relaxed));
        Event { kind: Kind::Issue, queue, fence: fence as u64, target, ..Event::default() }
    });
}

#[inline]
pub(crate) fn defer(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::Defer, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn observed([graphics, compute]: [u64; 2]) {
    emit(|| Event { kind: Kind::Observed, queue: UNKNOWN, graphics, compute, ..Event::default() });
}

#[inline]
pub(crate) fn relay_signal(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::RelaySignal, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn publish(fence: usize, target: u64) {
    emit(|| Event { kind: Kind::Publish, queue: UNKNOWN, fence: fence as u64, target, ..Event::default() });
}

#[inline]
pub(crate) fn present(frame: u64) {
    emit(|| Event { kind: Kind::Present, queue: UNKNOWN, present: frame as u32, ..Event::default() });
}

const HEADER: &str = "seq,qpc,hz,event,tid,present,why,queue,fence,target,completed,graphics,compute,lists,threshold_ms,dropped\n";

type Bracket = Vec<(u64, Event)>;

/// Consecutive sub-threshold zone segments of one thread: contiguous, so
/// `end - start` is the sum of `ticks`.
#[derive(Default)]
struct Run {
    start: u64,
    end: u64,
    count: u32,
    cycles: u64,
    ticks: [u64; PLACES],
}

impl Run {
    fn add(&mut self, place: u8, start: u64, end: u64, cycles: u64) {
        if self.count == 0 {
            self.start = start;
        }
        self.end = end;
        self.count += 1;
        self.cycles += cycles;
        self.ticks[usize::from(place).min(PLACES - 1)] += end.saturating_sub(start);
    }

    // target = ticks in places, graphics = ticks outside, why/compute = the
    // largest place and its ticks.
    fn event(&self, tid: u32) -> Event {
        let outside = self.ticks[PLACES - 1];
        let (top, most) = (0..PLACES - 1).map(|i| (i as u8, self.ticks[i])).max_by_key(|p| p.1)
            .filter(|p| p.1 > 0).unwrap_or((OUTSIDE, 0));
        Event {
            kind: Kind::ZoneShort, queue: UNKNOWN, tid, fence: self.start, qpc: self.end,
            target: self.end.saturating_sub(self.start).saturating_sub(outside), graphics: outside,
            why: top, compute: most, lists: self.count, completed: self.cycles, ..Event::default()
        }
    }
}

#[derive(Default)]
struct Zones {
    /// The active place, since when, the cycle count then.
    now: Option<(u8, u64, u64)>,
    run: Run,
}

/// Several calls folded into one row: spans under the threshold per thread
/// and kind (queue [`SUM`]), or one place's `Sleep` loop (`TitleSleep`).
#[derive(Clone, Copy, Default)]
struct Sum {
    start: u64,
    end: u64,
    ticks: u64,
    count: u32,
    cycles: u64,
    most: u64,
    place: u64,
}

impl Sum {
    fn add(&mut self, e: &Event) {
        if self.count == 0 {
            self.start = e.fence;
        }
        self.end = e.qpc;
        self.ticks += e.qpc.saturating_sub(e.fence);
        self.count += 1;
        self.cycles += e.completed;
        self.most = self.most.max(e.graphics);
    }
}

struct Writer<W> {
    out: W,
    hz: u64,
    ms: u64,
    rows: u64,
    dropped: u64,
    pending: BTreeMap<u32, Vec<Bracket>>,
    buffered: usize,
    flights: [u64; 2],
    issuing: BTreeMap<u32, Event>,
    deferred: VecDeque<Event>,
    /// Spans, zone segments and holds shorter than this are folded.
    min_ticks: u64,
    /// Events folded into a writer-made row (seq u64::MAX) or below `ms`.
    merged: u64,
    zones: BTreeMap<u32, Zones>,
    sums: BTreeMap<(u32, u8), (Kind, Sum)>,
    sleeps: BTreeMap<u32, Sum>,
    holds: BTreeMap<u32, (u64, Event)>,
}

impl<W: Write> Writer<W> {
    fn new(mut out: W, hz: u64, ms: u64, min_us: u64) -> io::Result<Self> {
        out.write_all(HEADER.as_bytes())?;
        let mut writer = Self {
            out, hz, ms, rows: 0, dropped: 0, pending: BTreeMap::new(), buffered: 0,
            flights: [0; 2], issuing: BTreeMap::new(), deferred: VecDeque::new(),
            min_ticks: min_us.saturating_mul(hz) / 1_000_000, merged: 0, zones: BTreeMap::new(),
            sums: BTreeMap::new(), sleeps: BTreeMap::new(), holds: BTreeMap::new(),
        };
        // One clock pair before enabling producers. Anchor is outside ring sequence space.
        // r3: graphics = TSC, compute = fold threshold in us, lists = cycles on.
        let qpc = now();
        let tsc = tsc();
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        writer.row(u64::MAX, Event {
            kind: Kind::Anchor, queue: UNKNOWN, qpc, target: unix.as_millis() as u64, graphics: tsc,
            compute: min_us, lists: u32::from(CPU.load(Relaxed)), ..Event::default()
        })?;
        writer.out.flush()?;
        Ok(writer)
    }

    fn sum(&mut self, kind: Kind, e: &Event) {
        self.sums.entry((e.tid, kind as u8)).or_insert((kind, Sum::default())).1.add(e);
    }

    fn flush_sums(&mut self) -> io::Result<()> {
        for ((tid, _), (kind, s)) in std::mem::take(&mut self.sums) {
            self.row(u64::MAX, Event {
                kind, queue: SUM, tid, fence: s.start, qpc: s.end, target: s.ticks, lists: s.count,
                completed: s.cycles, graphics: s.most, ..Event::default()
            })?;
        }
        Ok(())
    }

    // A place change closes the thread's previous segment.
    fn zone(&mut self, e: Event) -> io::Result<()> {
        self.merged += 1;
        let min = self.min_ticks;
        let z = self.zones.entry(e.tid).or_default();
        let Some((place, start, cycles)) = z.now.replace((e.why, e.qpc, e.completed)) else { return Ok(()) };
        let used = e.completed.saturating_sub(cycles);
        let long = e.qpc.saturating_sub(start) >= min;
        if !long {
            z.run.add(place, start, e.qpc, used);
        }
        let run = (z.run.count != 0 && (long || z.run.end - z.run.start >= min.saturating_mul(20)))
            .then(|| std::mem::take(&mut z.run).event(e.tid));
        if let Some(run) = run {
            self.row(u64::MAX, run)?;
        }
        if long {
            self.row(u64::MAX, Event {
                kind: Kind::Zone, queue: UNKNOWN, why: place, tid: e.tid, present: e.present,
                fence: start, qpc: e.qpc, completed: used, ..Event::default()
            })?;
        }
        Ok(())
    }

    fn sleep_row(&mut self, tid: u32, s: Sum) -> io::Result<()> {
        let e = Event {
            kind: Kind::TitleSleep, queue: UNKNOWN, tid, fence: s.start, qpc: s.end, target: s.place,
            graphics: s.ticks, compute: s.most, lists: s.count, completed: s.cycles, ..Event::default()
        };
        if s.end.saturating_sub(s.start) >= self.min_ticks {
            self.row(u64::MAX, e)
        } else {
            // Folded as one call: its ticks are the time inside Sleep.
            let entry = &mut self.sums.entry((tid, Kind::TitleSleep as u8)).or_insert((Kind::TitleSleep, Sum::default())).1;
            if entry.count == 0 {
                entry.start = s.start;
            }
            entry.end = s.end;
            entry.ticks += s.ticks;
            entry.count += s.count;
            entry.cycles += s.cycles;
            entry.most = entry.most.max(s.most);
            Ok(())
        }
    }

    // One place's Sleep loop (target = place) is one row: a Sleep(0) spin
    // would otherwise be thousands.
    fn sleep(&mut self, e: Event) -> io::Result<()> {
        self.merged += 1;
        let min = self.min_ticks.max(1);
        if let Some(s) = self.sleeps.get_mut(&e.tid)
            && s.place == e.target
            && e.fence.saturating_sub(s.end) < min
        {
            s.add(&e);
            return Ok(());
        }
        let mut next = Sum { place: e.target, ..Sum::default() };
        next.add(&e);
        match self.sleeps.insert(e.tid, next) {
            Some(last) => self.sleep_row(e.tid, last),
            None => Ok(()),
        }
    }

    fn hold(&mut self, seq: u64, e: Event) -> io::Result<()> {
        if e.kind == Kind::LockTaken {
            return match self.holds.insert(e.tid, (seq, e)) {
                // No release seen: the raw row stays as evidence.
                Some((seq, old)) => self.row(seq, old),
                None => Ok(()),
            };
        }
        let Some((_, taken)) = self.holds.remove(&e.tid) else { return self.row(seq, e) };
        self.merged += 2;
        let hold = Event {
            kind: Kind::LockHold, queue: UNKNOWN, tid: e.tid, present: e.present, fence: taken.qpc, qpc: e.qpc,
            why: taken.why, target: u64::from(e.why), ..Event::default()
        };
        if e.qpc.saturating_sub(taken.qpc) >= self.min_ticks {
            self.row(u64::MAX, hold)
        } else {
            self.sum(Kind::LockHold, &hold);
            Ok(())
        }
    }

    /// The last rows: open wait brackets as far as they got, open zone
    /// segments and holds up to `stop`, the folded rest, then End.
    fn end<const N: usize>(&mut self, ring: &Ring<N>, stop: u64, tsc: u64, quiet: bool) -> io::Result<()> {
        let mut open = 0;
        for (_, stack) in std::mem::take(&mut self.pending) {
            for group in stack {
                open += 1;
                for (id, e) in group {
                    self.row(id, e)?;
                }
            }
        }
        self.buffered = 0;
        for (tid, z) in std::mem::take(&mut self.zones) {
            if z.run.count != 0 {
                self.row(u64::MAX, z.run.event(tid))?;
            }
            if let Some((place, start, _)) = z.now {
                self.row(u64::MAX, Event { kind: Kind::Zone, queue: OPEN, why: place, tid, fence: start, qpc: stop, ..Event::default() })?;
            }
        }
        for (tid, s) in std::mem::take(&mut self.sleeps) {
            self.sleep_row(tid, s)?;
        }
        for (tid, (_, taken)) in std::mem::take(&mut self.holds) {
            self.merged += 1;
            self.row(u64::MAX, Event {
                kind: Kind::LockHold, queue: OPEN, tid, fence: taken.qpc, qpc: stop, why: taken.why, ..Event::default()
            })?;
        }
        self.flush_sums()?;
        let (head, tail) = (ring.head.load(Acquire), ring.tail.load(Acquire));
        // Clean = 0b1111: no producer left inside record, every reservation
        // drained, no loss, below the row cap.
        let flags = u32::from(quiet) | u32::from(head == tail) << 1 | u32::from(self.dropped == 0) << 2
            | u32::from(self.rows + 1 < MAX_ROWS) << 3;
        self.row(u64::MAX, Event {
            kind: Kind::End, queue: UNKNOWN, qpc: stop, fence: tsc, target: head, completed: tail,
            graphics: self.merged, compute: open, lists: flags, ..Event::default()
        })?;
        self.out.flush()
    }

    fn row(&mut self, seq: u64, mut e: Event) -> io::Result<()> {
        if self.rows == MAX_ROWS {
            return Ok(());
        }
        self.rows += 1;
        if self.rows == MAX_ROWS {
            e.kind = Kind::Limit;
        }
        writeln!(self.out, "{seq},{},{},{:?},{},{},{},{},{},{},{},{},{},{},{},{}",
            e.qpc, self.hz, e.kind, e.tid, e.present, e.why, e.queue, e.fence, e.target,
            e.completed, e.graphics, e.compute, e.lists, self.ms, self.dropped)
    }

    // Only the writer filters waits. The relay can publish on a different
    // thread between any two stages. Preserve original sequence numbers.
    fn event(&mut self, seq: u64, mut e: Event) -> io::Result<()> {
        // Once the FIFO history has a hole, even identical future targets
        // can refer to different signals. Preserve raw rows only.
        if self.dropped != 0 {
            return self.row(seq, e);
        }
        match e.kind {
            Kind::Zone => return self.zone(e),
            Kind::TitleSleep => return self.sleep(e),
            Kind::LockTaken | Kind::LockFree => return self.hold(seq, e),
            kind if kind.span() => {
                if e.qpc.saturating_sub(e.fence) >= self.min_ticks {
                    return self.row(seq, e);
                }
                self.merged += 1;
                self.sum(kind, &e);
                return Ok(());
            }
            _ => {}
        }
        // Flight, Defer and LineLock are recorded under LINE. The latest
        // flight on *each* FIFO is a prerequisite, even when the relay
        // has already taken that flight out of the line for landing.
        let matches = |s: &Event| s.fence == e.fence && s.target == e.target;
        match e.kind {
            Kind::Flight => self.flights[e.queue as usize] = e.target,
            Kind::Issue => {
                [e.graphics, e.compute] = self.flights;
                self.issuing.insert(e.tid, e);
            }
            Kind::Defer => {
                [e.graphics, e.compute] = self.flights;
                if let Some(issue) = self.issuing.remove(&e.tid).filter(matches) {
                    e.queue = issue.queue;
                }
                self.deferred.push_back(e);
            }
            Kind::RelaySignal => {
                if self.deferred.front().is_some_and(matches) {
                    self.issuing.insert(e.tid, self.deferred.pop_front().unwrap());
                } else {
                    self.deferred.clear();
                    self.issuing.remove(&e.tid);
                }
            }
            Kind::Publish => {
                if let Some(signal) = self.issuing.remove(&e.tid).filter(matches) {
                    (e.queue, e.graphics, e.compute) = (signal.queue, signal.graphics, signal.compute);
                }
                for stages in self.pending.values_mut().flatten() {
                    let entry = &mut stages[0].1;
                    if entry.kind == Kind::Entry && entry.fence == e.fence && entry.queue == UNKNOWN && e.target >= entry.target {
                        entry.queue = e.queue;
                    }
                }
            }
            Kind::LineLock => [e.graphics, e.compute] = self.flights,
            _ => {}
        }
        // A before_present poll can itself settle. For WHY_FENCE the
        // submission and LINE stages already belong to Entry/PresentWait.
        use Kind::*;
        let separate = e.why != WHY;
        let opens = matches!(e.kind, Entry | PresentWait | BeforePresent | EventRegister | ValueWait)
            || separate && matches!(e.kind, SubmissionWait | Settle);
        let closes = matches!(e.kind, Wake | Failed | BeforeReady | BeforeTimeout | EventReady | EventArmed | ValueWoke | ValueFailed)
            || separate && matches!(e.kind, SubmittedLock | Settled);
        if opens {
            self.pending.entry(e.tid).or_default().push(vec![(seq, e)]);
            self.buffered += 1;
            return Ok(());
        }
        if !closes && !matches!(e.kind, SubmittedLock | SubmissionWait | Settle | Settled | LineLock |
            RelayWait | LineAgain | RelayReturn | RegistryLock | WaitersLock | Checked | UnregisterLock)
        {
            return self.row(seq, e);
        }
        let Some(stack) = self.pending.get_mut(&e.tid) else { return self.row(seq, e) };
        let events = stack.last_mut().unwrap();
        events.push((seq, e));
        self.buffered += 1;
        if closes {
            let events = stack.pop().unwrap();
            if stack.is_empty() {
                self.pending.remove(&e.tid);
            }
            self.buffered -= events.len();
            let ticks = e.qpc.saturating_sub(events[0].1.qpc);
            if u128::from(ticks) * 1000 >= u128::from(self.ms) * u128::from(self.hz) {
                for (id, stage) in events {
                    self.row(id, stage)?;
                }
            } else {
                self.merged += events.len() as u64;
            }
        }
        Ok(())
    }

    fn check_loss<const N: usize>(&mut self, ring: &Ring<N>, seq: u64) -> io::Result<()> {
        let lost = ring.dropped.load(Relaxed);
        if lost != self.dropped {
            self.dropped = lost;
            self.pending.clear();
            self.issuing.clear();
            self.deferred.clear();
            self.buffered = 0;
            self.zones.clear();
            self.sums.clear();
            self.sleeps.clear();
            self.holds.clear();
            // Detection time, not the instant of overflow. seq..target
            // bounds the queued reservations at detection.
            self.row(seq, Event {
                kind: Kind::Loss, qpc: now(), queue: UNKNOWN, target: ring.head.load(Relaxed), ..Event::default()
            })?;
        }
        Ok(())
    }

    fn drain<const N: usize>(&mut self, ring: &Ring<N>) -> io::Result<()> {
        for _ in 0..N {
            let Some((seq, e)) = ring.pop() else { break };
            // Check after acquiring each slot, before a possible stale join.
            self.check_loss(ring, seq)?;
            self.event(seq, e)?;
            let held = self.buffered + self.issuing.len() + self.deferred.len();
            if held >= CAPACITY {
                ring.dropped.fetch_add(held as u64, Relaxed);
            }
            if self.rows == MAX_ROWS {
                break;
            }
        }
        self.check_loss(ring, ring.tail.load(Relaxed))?;
        self.flush_sums()?;
        self.out.flush()
    }
}

type Output = Writer<BufWriter<std::fs::File>>;
static OUTPUT: Mutex<Option<Output>> = Mutex::new(None);

// A low-priority callback on the existing Windows process pool. Never
// change any engine thread's priority, wake it, or wait for another drain.
unsafe extern "system" fn flush(_: PTP_CALLBACK_INSTANCE, _: *mut std::ffi::c_void, timer: PTP_TIMER) {
    let Ok(mut output) = OUTPUT.try_lock() else { return };
    let Some(writer) = output.as_mut() else { return };
    let result = writer.drain(&RING);
    if result.is_err() || writer.rows == MAX_ROWS {
        ON.store(false, Relaxed);
        // SAFETY: disarm this timer. Already queued callbacks find None.
        unsafe { SetThreadpoolTimer(timer, std::ptr::null(), 0, 0) };
        *output = None;
        if let Err(error) = result {
            tracing::warn!(%error, "phone tail CSV stopped early");
        }
    }
}

/// Only on ordinary return or orderly title shutdown before process exit.
/// Stops admission, then waits on this exiting thread only, at most about
/// 0.2 s each, for admitted producers to finish and for a busy callback to
/// let the writer go. Never waits on an engine thread's behalf, and an
/// unfinished producer only makes `End` say incomplete. Without `End` (no
/// writer, cap reached, forced exit) the capture is incomplete. No crash,
/// loader, thread-freeze or process-detach hooks.
pub fn finish_phone_tail() {
    if !ON.load(Relaxed) {
        return;
    }
    let (stop, tsc) = (now(), tsc());
    ON.store(false, SeqCst);
    let mut quiet = false;
    for _ in 0..100 {
        if ACTIVE.load(SeqCst) == 0 {
            quiet = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let mut output = None;
    for _ in 0..100 {
        if let Ok(taken) = OUTPUT.try_lock() {
            output = Some(taken);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let Some(mut output) = output else { return };
    if let Some(mut writer) = output.take() {
        if let Err(error) = writer.drain(&RING).and_then(|()| writer.end(&RING, stop, tsc, quiet)) {
            tracing::warn!(%error, "phone tail final drain failed");
        }
    }
}

fn path() -> PathBuf {
    // gate.ps1 passes <run>/input-live.txt even with pictures disabled.
    if let Some(file) = std::env::var_os("VICITY_INPUT_LIVE").filter(|v| !v.is_empty()) {
        return PathBuf::from(file).with_file_name("phone-tail.csv");
    }
    let logs = PathBuf::from("logs");
    if logs.is_dir() { logs.join("phone-tail.csv") } else { "phone-tail.csv".into() }
}

/// Once, at host creation, before submissions. No loader or freeze hooks.
pub(crate) fn start() {
    if !std::env::var_os("VICITY_PHONE_TAIL").is_some_and(|s| s == "1") {
        return;
    }
    let ms = std::env::var("VICITY_PHONE_TAIL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min_us = std::env::var("VICITY_PHONE_TAIL_FOLD_US").ok().and_then(|s| s.parse().ok()).unwrap_or(50);
    CPU.store(std::env::var_os("VICITY_PHONE_TAIL_CPU").is_some_and(|s| s == "1"), Relaxed);
    let mut hz = 0;
    // SAFETY: writable frequency and a zeroed callback environment with
    // the default pool and no cleanup group. The timer lives for the run.
    unsafe {
        QueryPerformanceFrequency(&mut hz);
        let mut env = TP_CALLBACK_ENVIRON_V3::default();
        env.Version = 3;
        env.Size = size_of_val(&env) as u32;
        env.CallbackPriority = TP_CALLBACK_PRIORITY_LOW;
        let timer = CreateThreadpoolTimer(Some(flush), std::ptr::null_mut(), &env);
        if timer == 0 || hz <= 0 {
            tracing::warn!("phone tail disabled, no pool timer or QPC");
            return;
        }
        let file = path();
        let writer = std::fs::File::create(&file).and_then(|f| Writer::new(BufWriter::with_capacity(1 << 20, f), hz as u64, ms, min_us));
        let Ok(writer) = writer else {
            CloseThreadpoolTimer(timer);
            tracing::warn!(path = %file.display(), "phone tail disabled, cannot open CSV");
            return;
        };
        *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
        ONE_QUEUE.store(std::env::var_os("VICITY_ONE_QUEUE").is_some_and(|v| v == "1"), Relaxed);
        ON.store(true, Relaxed);
        let due = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: (-1_000_000_i32) as u32, dwHighDateTime: u32::MAX };
        SetThreadpoolTimer(timer, &due, 100, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(target: u64) -> Event {
        Event { kind: Kind::Submit, qpc: target + 1, target, ..Event::default() }
    }

    #[test]
    fn wraps_without_overwriting_unread_slots() {
        let ring = Ring::<3>::new();
        for n in 0..15 {
            ring.push(sample(n));
            if n % 3 == 2 {
                ring.push(sample(99));
                for k in n - 2..=n {
                    assert_eq!(ring.pop(), Some((k, sample(k))));
                }
                assert_eq!(ring.pop(), None);
            }
        }
        assert_eq!(ring.dropped.load(Relaxed), 5);
    }

    #[test]
    fn disabled_sites_do_not_even_read_arguments() {
        let ring = Ring::<2>::new();
        let off = AtomicBool::new(false);
        record(&off, &ring, || panic!("disabled"));
        assert_eq!(ring.head.load(Relaxed), 0);
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn csv_round_trip_and_threshold_across_drains() {
        let ring = Ring::<5>::new();
        let mut writer = Writer::new(Vec::new(), 10_000_000, 20, 0).unwrap();
        for (i, elapsed) in [199_999, 200_000].into_iter().enumerate() {
            let start = 1_000_000 * (i as u64 + 1);
            ring.push(Event { qpc: start, target: u64::MAX, fence: 42, tid: 9, ..wait(Kind::Entry) });
            writer.drain(&ring).unwrap();
            ring.push(Event { qpc: start + elapsed, tid: 9, ..wait(Kind::Wake) });
            writer.drain(&ring).unwrap();
        }
        let csv = String::from_utf8(writer.out).unwrap();
        let mut lines = csv.lines();
        let fields = lines.next().unwrap().split(',');
        assert!(lines.next().unwrap().contains(",Anchor,"));
        let row: BTreeMap<_, _> = fields.zip(lines.next().unwrap().split(',')).collect();
        assert_eq!(row.len(), 16);
        assert_eq!(row["seq"], "2");
        assert_eq!(row["event"], "Entry");
        assert_eq!(row["qpc"].parse::<u64>(), Ok(2_000_000));
        assert_eq!(row["target"].parse::<u64>(), Ok(u64::MAX));
        assert_eq!((row["tid"], row["fence"], row["why"]), ("9", "42", "10"));
        assert!(lines.next().unwrap().contains(",Wake,"));
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn deferred_publication_uses_both_earlier_flights_and_the_issuing_queue() {
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        let signal = Event { fence: 15, target: 12, tid: 4, queue: UNKNOWN, ..Event::default() };
        let events = [
            Event { kind: Kind::Flight, queue: 0, target: 93, ..Event::default() },
            Event { kind: Kind::Flight, queue: 1, target: 64, ..Event::default() },
            Event { kind: Kind::Issue, queue: 1, ..signal },
            Event { kind: Kind::Defer, ..signal },
            Event { tid: 9, fence: 15, target: 11, ..wait(Kind::Entry) },
            Event { kind: Kind::Flight, queue: 0, target: 94, ..Event::default() },
            Event { kind: Kind::RelaySignal, tid: 7, ..signal },
            Event { kind: Kind::Publish, tid: 7, ..signal },
            Event { tid: 9, ..wait(Kind::Wake) },
        ];
        for (i, event) in events.into_iter().enumerate() {
            writer.event(i as u64, event).unwrap();
        }
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(csv.contains(",Publish,7,0,0,1,15,12,0,93,64,"));
        assert!(csv.contains(",Entry,9,0,10,1,15,11,"));
    }

    #[test]
    fn reports_loss_and_stops_at_the_row_budget() {
        let ring = Ring::<1>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 20, 0).unwrap();
        ring.push(sample(1));
        ring.push(sample(2));
        writer.drain(&ring).unwrap();
        writer.rows = MAX_ROWS - 1;
        writer.row(2, sample(3)).unwrap();
        writer.row(3, sample(4)).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        assert_eq!(csv.lines().count(), 5);
        assert!(csv.lines().nth(2).unwrap().contains(",Loss,"));
        assert!(csv.lines().last().unwrap().contains(",Limit,"));
    }

    #[test]
    fn anchor_includes_both_clocks_and_threshold() {
        let before = now();
        let writer = Writer::new(Vec::new(), 1000, 7, 0).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let row: Vec<_> = csv.lines().nth(1).unwrap().split(',').collect();
        assert_eq!(csv.lines().count(), 2);
        assert!((before..=now()).contains(&row[1].parse().unwrap()));
        assert_eq!((row[2], row[3], row[14]), ("1000", "Anchor", "7"));
        assert!(row[9].parse::<u64>().unwrap() > 1_600_000_000_000);
    }

    #[test]
    fn nested_poll_settles_and_relay_events_survive_filtering() {
        use Kind::*;
        let mut writer = Writer::new(Vec::new(), 1000, 1, 0).unwrap();
        let kinds = [BeforePresent, SubmissionWait, SubmittedLock, Settle, LineLock, RelayWait,
            CardBegin, CardEnd, Observed, LandBegin, LandWrite, LandEnd, LineAgain, Settled,
            BeforeReady, EventRegister, EventArmed, ValueWait, ValueFailed];
        for (i, kind) in kinds.into_iter().enumerate() {
            writer.event(i as u64, Event { kind, why: 4, qpc: i as u64, ..Event::default() }).unwrap();
        }
        assert_eq!(writer.buffered, 0);
        let csv = String::from_utf8(writer.out).unwrap();
        for kind in kinds {
            assert!(csv.contains(&format!(",{kind:?},")));
        }
    }

    #[test]
    fn overflow_poisons_pending_brackets_and_even_matching_signals() {
        use Kind::*;
        let ring = Ring::<3>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        let signal = Event { fence: 7, target: 12, queue: UNKNOWN, ..Event::default() };
        ring.push(Event { kind: Issue, queue: 1, ..signal });
        ring.push(Event { kind: Defer, ..signal });
        ring.push(Event { tid: 2, ..wait(Entry) });
        writer.drain(&ring).unwrap();
        ring.push(Event { kind: RelaySignal, ..signal });
        ring.push(Event { kind: Publish, ..signal });
        ring.push(Event { tid: 2, ..wait(Wake) });
        ring.push(sample(99));
        writer.drain(&ring).unwrap();
        assert!(writer.pending.is_empty() && writer.deferred.is_empty());
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(!csv.contains(",Entry,"));
        assert!(csv.contains(",Publish,0,0,0,-1,"));
        assert!(csv.find(",Loss,").unwrap() < csv.find(",Wake,").unwrap());
    }

    #[test]
    fn concurrent_producers_keep_every_event_below_capacity() {
        let ring = Ring::<4096>::new();
        std::thread::scope(|scope| {
            let ring = &ring;
            for i in 0..8 {
                scope.spawn(move || {
                    for j in 0..500 {
                        ring.push(sample(i * 500 + j));
                    }
                });
            }
        });
        let mut seen = Vec::new();
        while let Some((_, e)) = ring.pop() {
            assert_eq!(e, sample(e.target));
            seen.push(e.target);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..4000).collect::<Vec<_>>());
        assert_eq!(ring.dropped.load(Relaxed), 0);
    }

    fn rows(csv: &str) -> Vec<Vec<String>> {
        csv.lines().skip(1).map(|l| l.split(',').map(str::to_owned).collect()).collect()
    }

    fn zone_at(tid: u32, qpc: u64, place: u8, cycles: u64) -> Event {
        Event { kind: Kind::Zone, queue: UNKNOWN, tid, qpc, why: place, completed: cycles, ..Event::default() }
    }

    // Every event is either a row with its own seq or counted in End's
    // merged column, and both agree with the ring's tail.
    fn accounted(csv: &str) -> (u64, u64, u64, u32) {
        let rows = rows(csv);
        let end = rows.last().unwrap();
        assert_eq!(end[3], "End");
        let own: std::collections::BTreeSet<u64> = rows.iter()
            .map(|r| r[0].parse::<u64>().unwrap()).filter(|&s| s != u64::MAX).collect();
        let (tail, merged): (u64, u64) = (end[10].parse().unwrap(), end[11].parse().unwrap());
        assert_eq!(own.len() as u64 + merged, tail, "every event accounted");
        (end[9].parse().unwrap(), tail, merged, end[13].parse().unwrap())
    }

    #[test]
    fn zone_changes_become_long_segments_and_exact_short_runs() {
        // 1 MHz, fold under 100 us.
        let ring = Ring::<32>::new();
        let mut writer = Writer::new(Vec::new(), 1_000_000, 0, 100).unwrap();
        for e in [
            zone_at(7, 1000, 17, 0),           // Queue
            zone_at(7, 1010, 0, 40),           // Lock, 10 us of Queue
            zone_at(7, 1030, OUTSIDE, 70),     // 20 us Lock
            zone_at(7, 1530, 22, 90),          // 500 us outside: long
            zone_at(7, 1540, OUTSIDE, 95),     // 10 us Present
        ] {
            ring.push(e);
        }
        writer.drain(&ring).unwrap();
        writer.end(&ring, 2000, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let rows = rows(&csv);
        let short: Vec<_> = rows.iter().filter(|r| r[3] == "ZoneShort").collect();
        // The run before the long segment: 30 us, 30 in places, Lock largest.
        assert_eq!(short[0][1], "1030");
        assert_eq!((&*short[0][8], &*short[0][9], &*short[0][11]), ("1000", "30", "0"));
        assert_eq!((&*short[0][6], &*short[0][12], &*short[0][13], &*short[0][10]), ("0", "20", "2", "70"));
        let long = rows.iter().find(|r| r[3] == "Zone" && r[7] == "-1").unwrap();
        assert_eq!((&*long[1], &*long[6], &*long[8], &*long[10]), ("1530", "255", "1030", "20"));
        // The 10 us Present segment folds; the outside one is open at stop.
        assert_eq!((&*short[1][8], &*short[1][1], &*short[1][6]), ("1530", "1540", "22"));
        let open = rows.iter().find(|r| r[3] == "Zone" && r[7] == "-3").unwrap();
        assert_eq!((&*open[1], &*open[6], &*open[8]), ("2000", "255", "1540"));
        let (head, tail, merged, flags) = accounted(&csv);
        assert_eq!((head, tail, merged, flags), (5, 5, 5, 15));
    }

    #[test]
    fn spans_under_the_threshold_are_summed_and_the_rest_kept() {
        let ring = Ring::<32>::new();
        let mut writer = Writer::new(Vec::new(), 1_000_000, 0, 50).unwrap();
        let span = |kind, start, end| Event { kind, queue: UNKNOWN, tid: 3, fence: start, qpc: end, ..Event::default() };
        ring.push(span(Kind::Ecl, 100, 110));
        ring.push(span(Kind::Ecl, 200, 230));
        ring.push(Event { target: 5, lists: 8, ..span(Kind::Ecl, 300, 900) });
        ring.push(span(Kind::DxgiPresent, 950, 951));
        writer.drain(&ring).unwrap();
        writer.end(&ring, 1000, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let rows = rows(&csv);
        let kept = rows.iter().find(|r| r[3] == "Ecl" && r[7] == "-1").unwrap();
        assert_eq!((&*kept[0], &*kept[8], &*kept[1], &*kept[13]), ("2", "300", "900", "8"));
        let sum = rows.iter().find(|r| r[3] == "Ecl" && r[7] == "-2").unwrap();
        assert_eq!((&*sum[8], &*sum[1], &*sum[9], &*sum[13]), ("100", "230", "40", "2"));
        assert!(rows.iter().any(|r| r[3] == "DxgiPresent" && r[7] == "-2"));
        assert_eq!(accounted(&csv).2, 3);
    }

    #[test]
    fn lock_holds_pair_per_thread_and_open_ones_reach_the_stop() {
        let ring = Ring::<32>::new();
        let mut writer = Writer::new(Vec::new(), 1_000_000, 0, 50).unwrap();
        let lock = |kind, tid, qpc, why| Event { kind, queue: UNKNOWN, tid, qpc, why, ..Event::default() };
        ring.push(lock(Kind::LockTaken, 1, 100, LOCK_SUBMIT));
        ring.push(lock(Kind::LockFree, 1, 400, LOCK_KEEP));
        ring.push(lock(Kind::LockTaken, 2, 410, LOCK_SETTLE));
        ring.push(lock(Kind::LockFree, 2, 420, LOCK_SETTLE));
        ring.push(lock(Kind::LockTaken, 1, 430, LOCK_SUBMIT));
        ring.push(lock(Kind::LockFree, 9, 440, LOCK_OWN));
        writer.drain(&ring).unwrap();
        writer.end(&ring, 1000, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let rows = rows(&csv);
        let held: Vec<_> = rows.iter().filter(|r| r[3] == "LockHold").map(|r| (r[4].as_str(), r[7].as_str(), r[8].as_str(), r[1].as_str(), r[6].as_str(), r[9].as_str())).collect();
        assert!(held.contains(&("1", "-1", "100", "400", "0", "4")));
        assert!(held.contains(&("2", "-2", "410", "420", "0", "10")));
        assert!(held.contains(&("1", "-3", "430", "1000", "0", "0")));
        // A release with no acquisition stays a raw row.
        assert!(rows.iter().any(|r| r[3] == "LockFree" && r[0] == "5"));
        accounted(&csv);
    }

    #[test]
    fn a_sleep_loop_is_one_row_with_its_count() {
        let ring = Ring::<64>::new();
        let mut writer = Writer::new(Vec::new(), 1_000_000, 0, 50).unwrap();
        let sleep = |start, end, place| Event { kind: Kind::TitleSleep, queue: UNKNOWN, tid: 4, fence: start, qpc: end, target: place, graphics: 1, ..Event::default() };
        for i in 0..40 {
            ring.push(sleep(1000 + i * 10, 1005 + i * 10, 0x25a));
        }
        ring.push(sleep(5000, 6000, 0x99));
        writer.drain(&ring).unwrap();
        writer.end(&ring, 7000, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let rows = rows(&csv);
        let loops: Vec<_> = rows.iter().filter(|r| r[3] == "TitleSleep" && r[7] == "-1").collect();
        assert_eq!(loops.len(), 2);
        // fence..qpc 1000..1395, 40 calls, 200 us inside Sleep.
        assert_eq!((&*loops[0][8], &*loops[0][1], &*loops[0][13], &*loops[0][11], &*loops[0][9]), ("1000", "1395", "40", "200", "602"));
        assert_eq!(accounted(&csv).2, 41);
    }

    #[test]
    fn end_says_incomplete_for_a_busy_producer_or_an_unread_reservation() {
        let ring = Ring::<4>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        ring.push(sample(1));
        writer.drain(&ring).unwrap();
        // A reservation whose writer has not published yet.
        ring.head.fetch_add(1, Relaxed);
        writer.drain(&ring).unwrap();
        writer.end(&ring, 99, 7, false).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let end = rows(&csv).pop().unwrap();
        assert_eq!((&*end[3], &*end[1], &*end[8], &*end[9], &*end[10], &*end[13]), ("End", "99", "7", "2", "1", "12"));
    }

    #[test]
    fn open_waits_are_written_at_the_end_and_counted() {
        let ring = Ring::<8>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        ring.push(Event { tid: 5, qpc: 10, ..wait(Kind::PresentWait) });
        ring.push(Event { tid: 5, qpc: 11, ..wait(Kind::SubmissionWait) });
        writer.drain(&ring).unwrap();
        writer.end(&ring, 50, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        let rows = rows(&csv);
        assert!(rows.iter().any(|r| r[3] == "PresentWait" && r[0] == "0"));
        assert_eq!(rows.last().unwrap()[12], "1");
        assert_eq!(accounted(&csv).3, 15);
    }

    #[test]
    fn spans_and_zones_cost_nothing_when_off() {
        let head = RING.head.load(Relaxed);
        let span = begin(Kind::Ecl);
        assert_eq!(span.start, 0);
        span.end(1, 2, 3);
        drop(begin(Kind::PsoMake));
        zone(|| panic!("disabled"));
        lock_taken(LOCK_SUBMIT);
        assert_eq!(RING.head.load(Relaxed), head);
        assert_eq!(ACTIVE.load(Relaxed), 0);
    }

    // Review r3 reproductions: each asserts what r4 must do.
    #[test]
    fn review_repro_a_span_in_progress_at_the_stop_is_in_the_file() {
        let ring = Ring::<8>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        // A PSO make running on thread 6 since qpc 10 when the capture stops.
        let _running = Span { kind: Kind::PsoMake, start: 10, cycles: 0 };
        writer.drain(&ring).unwrap();
        writer.end(&ring, 99, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(csv.contains(",PsoMake,"), "open span missing: {csv}");
    }

    #[test]
    fn review_repro_the_row_cap_still_ends_with_end() {
        let ring = Ring::<8>::new();
        let mut writer = Writer::new(Vec::new(), 1000, 0, 0).unwrap();
        writer.rows = MAX_ROWS - 1;
        writer.row(1, sample(1)).unwrap();
        writer.end(&ring, 99, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(csv.lines().last().unwrap().contains(",End,"), "no End after the cap");
    }

    #[test]
    fn review_repro_short_lock_holds_are_never_summed() {
        let ring = Ring::<8>::new();
        let mut writer = Writer::new(Vec::new(), 1_000_000, 0, 50).unwrap();
        for (at, kind) in [(1000, Kind::LockTaken), (1030, Kind::LockFree), (11000, Kind::LockTaken), (11030, Kind::LockFree)] {
            ring.push(Event { kind, qpc: at, tid: 300, queue: UNKNOWN, ..Event::default() });
        }
        writer.drain(&ring).unwrap();
        writer.end(&ring, 20000, 0, true).unwrap();
        let csv = String::from_utf8(writer.out).unwrap();
        assert!(!csv.contains(",LockHold,300,0,0,-2,"), "holds folded into a sum: {csv}");
    }
}
