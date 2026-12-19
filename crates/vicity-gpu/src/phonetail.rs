//! Lab-only phone timeline. All timestamps, including the ones read under
//! LINE and the guest fence lock, use raw QPC. The writer never calls into
//! the engine. See #114.
//!
//! Format 9 preserves all admitted events. Fold us is metadata only.
//! Every ring sequence number survives: raw points and zone transitions
//! (seq opens the zone), span pairs (compute opens, seq closes), and opens
//! at stop. Wait groups may be delayed but preserve every stage and seq.
//! End checksums the entire file with its own CRC field set to decimal 0.
//! Overflow, filtering, incomplete shutdown and anomalies invalidate it.

use std::cell::UnsafeCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Write};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::*};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::*;

mod hooks;
mod sites;
pub use hooks::{hook, phone_wait};
pub use sites::Site;
pub(crate) use hooks::{audit, count, counts, heap_ask, heap_taken, measured, structure, upload_bytes, Count, Measured};

const CAPACITY: usize = 1 << 20;
const MAX_ROWS: u64 = 1 << 26;
const WHY: u8 = crate::host::WHY_FENCE as u8;
/// Anchor `why`: the CSV format the reader must understand.
const FORMAT: u8 = 9;
const UNKNOWN: i8 = -1;
/// Writer-made rows: a zone segment, span or wait still open at the stop.
const OPEN: i8 = -3;
/// A span end whose begin was not on top of its thread's stack (anomaly).
const UNPAIRED: i8 = -4;
/// A zone event's place outside every `submitzones` place.
pub(crate) const OUTSIDE: u8 = u8::MAX;
/// ThreadEnd `why` for a thread without an open zone segment.
const NO_ZONE: u8 = 254;
/// Locks for [`lock_ask`] / [`lock_taken`] / [`lock_free`] (target column).
pub(crate) const LOCK_SUBMISSION: u64 = 0;
pub(crate) const LOCK_PRESENTER: u64 = 1;
/// Sites (why column).
pub(crate) const LOCK_SUBMIT: u8 = 0;
pub(crate) const LOCK_SETTLE: u8 = 1;
pub(crate) const LOCK_CUT: u8 = 2;
pub(crate) const LOCK_OWN: u8 = 3;
pub(crate) const LOCK_KEEP: u8 = 4;
pub(crate) const LOCK_HAND: u8 = 5;
pub(crate) const LOCK_PRESENT: u8 = 6;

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
    // r3. Zone is a place change (why = place); the writer turns them into
    // segment rows (fence = start, qpc = end).
    Zone,
    // Spans: fence = start, qpc = end.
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
    End,
    // r4. SpanBegin: why = the span's kind; consumed by its span row.
    SpanBegin,
    LockAsk,
    /// After the rows of a wait group still open at the stop.
    WaitOpen,
    Stats,
    Clock,
    ThreadEnd,
    Window,
    Hook,
    Commands,
    // One completed acquisition: fence=ask, completed=taken, qpc=pre-unlock.
    HeapLock,
}

/// Every span kind, to turn a SpanBegin's `why` back into its kind.
const SPANS: [Kind; 11] = [Kind::DxgiPresent, Kind::Ecl, Kind::ListClose, Kind::ListOpen, Kind::TitleReset,
    Kind::PresenterLock, Kind::PsoMiss, Kind::PsoMake, Kind::TitleSleep, Kind::HeapPass, Kind::Hook];

impl Kind {
    fn span(self) -> bool {
        SPANS.contains(&self)
    }

    /// Rows that belong to no thread's count (markers and writer rows).
    fn counted(self) -> bool {
        !matches!(self, Kind::Anchor | Kind::Loss | Kind::End | Kind::WaitOpen | Kind::Stats | Kind::Clock | Kind::Window | Kind::ThreadEnd)
    }
}

fn span_kind(why: u8) -> Kind {
    SPANS.into_iter().find(|k| *k as u8 == why).unwrap_or(Kind::Ecl)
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
    slots: OnceLock<Box<[Slot]>>,
    blocks: OnceLock<hooks::Blocks>,
    #[cfg(test)]
    gates: Gates,
}

/// Test-only pause points in [`record`] and [`Ring::push`]: the first
/// producer to reach the armed point waits there until released. Not
/// compiled outside tests.
#[cfg(test)]
struct Gates {
    at: AtomicU32,
    reached: AtomicBool,
    go: AtomicBool,
}

#[cfg(test)]
const BEFORE_RECHECK: u32 = 1;
#[cfg(test)]
const BEFORE_RESERVE: u32 = 2;
#[cfg(test)]
const BEFORE_READY: u32 = 3;
#[cfg(test)]
const BUSY: u32 = 4;
#[cfg(test)]
const ARMING: u32 = 5;

#[cfg(test)]
impl Gates {
    const fn new() -> Self {
        Self { at: AtomicU32::new(0), reached: AtomicBool::new(false), go: AtomicBool::new(false) }
    }

    fn pause(&self, point: u32) {
        if self.at.compare_exchange(point, 0, SeqCst, SeqCst).is_ok() {
            self.reached.store(true, SeqCst);
            while !self.go.load(SeqCst) {
                std::thread::yield_now();
            }
        }
    }
}

/// A producer gives up (the event counts as dropped, End fails) after this
/// many lost reservation races: no unbounded retry under contention.
const TRIES: u32 = 64;

impl<const N: usize> Ring<N> {
    const fn empty() -> Self {
        Self {
            reading: AtomicBool::new(false),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            slots: OnceLock::new(), blocks: OnceLock::new(),
            #[cfg(test)]
            gates: Gates::new(),
        }
    }

    // Eager on the startup thread only. No lazy initialization or waiting
    // in push/pop. Retain the storage even after a producer timeout.
    fn prepare(&self) {
        let slots = (0..N).map(|_| Slot {
            ready: AtomicBool::new(false),
            event: UnsafeCell::new(MaybeUninit::uninit()),
        }).collect::<Box<[_]>>();
        assert!(self.slots.set(slots).is_ok());
    }

    #[cfg(test)]
    fn new() -> Self {
        let ring = Self::empty();
        ring.prepare();
        ring
    }

    fn push(&self, event: Event) -> bool {
        let mut pos = self.head.load(Relaxed);
        let mut tries = 0;
        loop {
            let tail = self.tail.load(Acquire);
            // A stale local head can lag a concurrent drain. In that case
            // the CAS below must fail and refresh it.
            if pos.saturating_sub(tail) >= N as u64 || tries == TRIES {
                self.dropped.fetch_add(1, Relaxed);
                return false;
            }
            match self.head.compare_exchange_weak(pos, pos + 1, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(now) => pos = now,
            }
            tries += 1;
        }
        let slot = &self.slots.get().unwrap()[pos as usize % N];
        // SAFETY: unique reservation, not yet published (see Slot).
        unsafe { (*slot.event.get()).write(event) };
        #[cfg(test)]
        self.gates.pause(BEFORE_READY);
        slot.ready.store(true, Release);
        true
    }

    // Never pass a reserved slot whose writer has not published it yet.
    fn pop(&self) -> Option<(u64, Event)> {
        if self.reading.swap(true, Acquire) {
            return None;
        }
        let pos = self.tail.load(Relaxed);
        let slot = &self.slots.get().unwrap()[pos as usize % N];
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

// During boot retain ONLY current state, no history, no ring traffic.
// An entry represents an actual observed opening (or the latest place).
// Replay those still live at the cut as a labelled prefix. Never backdate
// a missing begin or claim a wait stage that was not observed.
const DEPTH: usize = 64;
const CONTEXTS: usize = 512;
struct Context {
    commands: hooks::Commands,
    hook_cost: AtomicU64,
    calls: AtomicU32,
    cost: AtomicU64,
    tid: AtomicU32,
    busy: AtomicBool,
    state: UnsafeCell<([Event; DEPTH], usize)>,
}

// SAFETY: access only via visit, which never waits, even on reentry.
unsafe impl Sync for Context {}

impl Context {
    fn visit(&self, f: impl FnOnce(&mut [Event; DEPTH], &mut usize) -> bool) -> bool {
        if self.busy.swap(true, Acquire) {
            return false;
        }
        // SAFETY: unique successful claimant until release, references
        // cannot escape. A panic leaves this slot permanently unavailable.
        let (items, len) = unsafe { &mut *self.state.get() };
        let ok = f(items, len);
        self.busy.store(false, Release);
        ok
    }

    fn update(&self, e: Event) -> bool {
        use Kind::*;
        self.visit(|items, len| {
            let (opens, removes): (bool, fn(Kind) -> bool) = match e.kind {
                Zone => (true, |k| k == Zone),
                SpanBegin | LockAsk | LockTaken | CardBegin | LandBegin |
                Entry | PresentWait | BeforePresent | EventRegister | ValueWait => (true, |_| false),
                SubmissionWait | Settle if e.why != WHY => (true, |_| false),
                LockFree => (false, |k| matches!(k, LockAsk | LockTaken)),
                CardEnd | CardFailed => (false, |k| k == CardBegin),
                LandEnd => (false, |k| k == LandBegin),
                Wake | Failed => (false, |k| matches!(k, Entry | PresentWait)),
                BeforeReady | BeforeTimeout => (false, |k| k == BeforePresent),
                EventReady | EventArmed => (false, |k| k == EventRegister),
                ValueWoke | ValueFailed => (false, |k| k == ValueWait),
                SubmittedLock if e.why != WHY => (false, |k| k == SubmissionWait),
                Settled if e.why != WHY => (false, |k| k == Settle),
                k if k.span() => (false, |k| k == SpanBegin),
                _ => return true,
            };
            for _ in 0..if e.kind == LockFree { 2 } else { 1 } {
                let found = items[..*len].iter().rposition(|b| removes(b.kind) && match b.kind {
                    SpanBegin => b.why == e.kind as u8 && b.qpc == e.fence,
                    LockAsk | LockTaken => b.target == e.target,
                    CardBegin => b.queue == e.queue && b.target == e.target,
                    _ => true,
                });
                if let Some(i) = found {
                    items.copy_within(i + 1..*len, i);
                    *len -= 1;
                }
            }
            if opens {
                if *len == DEPTH {
                    return false;
                }
                items[*len] = e;
                *len += 1;
            }
            true
        })
    }
}

/// One capture: the ring, admission and the writer. The engine has one
/// ([`REC`]); tests make their own to drive the real admission and stop.
struct Recorder<const N: usize, W: Write> {
    ring: Ring<N>,
    on: AtomicBool,
    lifecycle: Mutex<Lifecycle>,
    contexts: OnceLock<Box<[Context]>>,
    warming: AtomicU32,
    previous: AtomicBool,
    confirmed: AtomicU64,
    trigger: AtomicU64,
    covered: AtomicU64,
    presenter: AtomicU32,
    cost: AtomicU64,
    calls: AtomicU32,
    /// QPC read just before admission closed (stop or row cap): an end not
    /// recorded happened after it.
    closed: AtomicU64,
    present: AtomicU32,
    /// Producers past the first enable check and not yet done ([`record`]).
    /// The stop waits (bounded, on the exiting thread) for zero.
    active: AtomicU32,
    output: Mutex<Option<Box<Writer<W>>>>,
}

enum Lifecycle { Idle, Running, Stopped }

impl<const N: usize, W: Write> Recorder<N, W> {
    const fn empty() -> Self {
        Self {
            ring: Ring::empty(), on: AtomicBool::new(false), lifecycle: Mutex::new(Lifecycle::Idle),
            contexts: OnceLock::new(), warming: AtomicU32::new(0),
            previous: AtomicBool::new(false), confirmed: AtomicU64::new(0),
            trigger: AtomicU64::new(0), covered: AtomicU64::new(0), presenter: AtomicU32::new(0),
            cost: AtomicU64::new(0), calls: AtomicU32::new(0),
            closed: AtomicU64::new(0), present: AtomicU32::new(0), active: AtomicU32::new(0),
            output: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn new() -> Self {
        let rec = Self::empty();
        rec.ring.prepare();
        rec
    }

    fn prepare_contexts(&self) {
        assert!(self.ring.blocks.set(hooks::Blocks::new()).is_ok());
        let slots = (0..CONTEXTS).map(|_| Context {
            hook_cost: AtomicU64::new(0),
            commands: hooks::Commands::default(), cost: AtomicU64::new(0), calls: AtomicU32::new(0),
            tid: AtomicU32::new(0), busy: AtomicBool::new(false),
            state: UnsafeCell::new(([Event::default(); DEPTH], 0)),
        }).collect::<Box<[_]>>();
        assert!(self.contexts.set(slots).is_ok());
    }

    fn context(&self, tid: u32) -> Option<&Context> {
        let slots = self.contexts.get()?;
        let base = tid as usize >> 2;
        for i in 0..slots.len() {
            let slot = &slots[(base + i) % CONTEXTS];
            let mut id = slot.tid.load(Relaxed);
            if id == 0 {
                id = slot.tid.compare_exchange(0, tid, Relaxed, Relaxed).err().unwrap_or(tid);
            }
            if id == tid {
                return Some(slot);
            }
        }
        self.ring.dropped.fetch_add(1, Relaxed);
        None
    }

    fn remember(&self, event: Event) {
        if self.context(event.tid).is_some_and(|slot| !slot.update(event)) {
            self.ring.dropped.fetch_add(1, Relaxed);
        }
    }

    // Same independently rounded counts as the gate's INFO line. The
    // second consecutive qualifying line starts play. Use the first to
    // leave a meter bracket before play, including the ten second warmup.
    fn qualify(&self, draws: f64, dropped: f64) {
        let qualifies = draws.round_ties_even() - dropped.round_ties_even() >= 1000.0;
        let previous = self.previous.swap(qualifies, Relaxed);
        if !qualifies { return; }
        if previous && self.confirmed.load(Relaxed) == 0 {
            self.confirmed.store(now(), Release);
        }
        if self.trigger.compare_exchange(0, now(), SeqCst, SeqCst).is_ok() {
            // SAFETY: query only. Called by the meter thread.
            self.presenter.store(unsafe { GetCurrentThreadId() }, Relaxed);
            self.covered.store(now(), SeqCst);
        }
    }

    // Only the final timer arm and enable are serialized with stop.
    // No I/O, allocation, producer or callback takes this mutex.
    fn arm(&self, arm_timer: impl FnOnce()) -> bool {
        let mut state = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*state, Lifecycle::Idle) {
            return false;
        }
        arm_timer();
        #[cfg(test)]
        self.ring.gates.pause(ARMING);
        self.on.store(true, SeqCst);
        *state = Lifecycle::Running;
        true
    }

    /// Stops admission once, keeping the time just before it in `closed`.
    fn close(&self) {
        let before = now();
        if self.on.swap(false, SeqCst) {
            let _ = self.closed.compare_exchange(0, before, SeqCst, SeqCst);
        }
    }
}

static REC: Recorder<CAPACITY, std::fs::File> = Recorder::empty();
#[inline]
pub(crate) fn frame_line(draws: f64, dropped: f64) {
    if on() {
        REC.qualify(draws, dropped);
    }
}

// Set before the first producer. A writer fixture uses the default mask.
static DISABLED: OnceLock<[u64; 2]> = OnceLock::new();
static WAIT_TICKS: AtomicU64 = AtomicU64::new(1);

static TIMER: AtomicIsize = AtomicIsize::new(0);
static ONE_QUEUE: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    let mut ticks = 0;
    // SAFETY: a writable counter.
    unsafe { QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

// Admission: increment, then recheck with SeqCst against the stop's SeqCst
// swap and load. Either the stop sees this producer or this producer sees
// the stop. Lock-free and allocation-free; a suspended producer only holds
// back the stop's bounded wait, which then marks the capture incomplete.
// Returns the event's time stamp, 0 if it was not admitted.
#[inline(always)]
fn record<const N: usize, W: Write>(rec: &Recorder<N, W>, make: impl FnOnce() -> Event) -> u64 {
    if !rec.on.load(Relaxed) {
        return 0;
    }
    enabled_record(rec, make)
}

// Keep the payload and cost instrumentation off the disabled path.
#[inline(never)]
fn enabled_record<const N: usize, W: Write>(rec: &Recorder<N, W>, make: impl FnOnce() -> Event) -> u64 {
    let mut at = 0;
    // After observing the one-way cut, the cost start is also an exact
    // post-cut timestamp. Only the producer racing the cut has to restamp.
    let armed = rec.trigger.load(SeqCst) != 0;
    let began = now();
    rec.active.fetch_add(1, SeqCst);
    #[cfg(test)]
    rec.ring.gates.pause(BEFORE_RECHECK);
    if rec.on.load(SeqCst) {
        // No per-thread runtime or lazy initialization on a producer.
        // SAFETY: query only.
        let tid = unsafe { GetCurrentThreadId() };
        let mut warming = false;
        if !armed && rec.contexts.get().is_some() {
            rec.warming.fetch_add(1, SeqCst);
            warming = rec.trigger.load(SeqCst) == 0;
            if !warming {
                rec.warming.fetch_sub(1, SeqCst);
            }
        }
        let qpc = if warming || armed { began } else { now() };
        let mut event = make();
        event.qpc = qpc;
        event.tid = tid;
        if warming {
            rec.remember(event);
            rec.warming.fetch_sub(1, SeqCst);
            at = qpc; // span token, even before the cut
        } else {
            let presenter = rec.presenter.load(Relaxed) == tid;
            let context = rec.context(tid);
            if event.kind == Kind::Present {
                rec.present.store(event.present, Relaxed);
                // Split this call at the meter timestamp. Counts use
                // the opening meter and exclude the closing one.
                if presenter {
                    if let Some(slot) = context {
                        slot.commands.flush(&rec.ring, tid, qpc);
                    }
                    event.target = rec.cost.swap(0, Relaxed) + qpc.saturating_sub(began);
                    event.lists = rec.calls.swap(0, Relaxed);
                }
            } else {
                event.present = rec.present.load(Relaxed);
            }
            #[cfg(test)]
            rec.ring.gates.pause(BEFORE_RESERVE);
            if rec.ring.push(event) {
                at = qpc;
            }
            if presenter {
                rec.calls.fetch_add(1, Relaxed);
            }
            if let Some(slot) = context {
                slot.calls.fetch_add(1, Relaxed);
            }
            let done = now();
            if let Some(slot) = context {
                let hook = event.kind == Kind::Hook ||
                    (event.kind == Kind::SpanBegin && event.why == Kind::Hook as u8);
                let cost = if hook { &slot.hook_cost } else { &slot.cost };
                cost.fetch_add(done.saturating_sub(began), Relaxed);
            }
            if presenter {
                rec.cost.fetch_add(done.saturating_sub(qpc), Relaxed);
            }
        }
    }
    rec.active.fetch_sub(1, Release);
    at
}

/// Whether recording is on (one relaxed load), to skip work that only
/// feeds a record.
#[inline]
pub(crate) fn on() -> bool {
    REC.on.load(Relaxed)
}

/// A `submitzones` place change on this thread: `place()` is the place now
/// active, [`OUTSIDE`] for none. Off: one relaxed load and branch.
#[inline]
pub(crate) fn zone(place: impl FnOnce() -> u8) {
    emit(|| Event { kind: Kind::Zone, queue: UNKNOWN, why: place(), ..Event::default() });
}

/// A call timed from [`begin`] to [`Span::end`] (or its drop). The begin is
/// a record of its own (SpanBegin), so a span still running when the
/// capture stops is in the file as open. Off: `begin` is one relaxed load
/// and branch, the end one compare.
#[must_use]
pub(crate) struct Span {
    kind: Kind,
    /// The SpanBegin's time stamp; 0: not recorded.
    start: u64,
}

#[inline]
pub(crate) fn begin(kind: Kind) -> Span {
    let start = emit(|| Event { kind: Kind::SpanBegin, queue: UNKNOWN, why: kind as u8, ..Event::default() });
    Span { kind, start }
}

impl Span {
    /// `target`, `aux` (graphics column) and `count` (lists column) as the site says.
    #[inline]
    pub(crate) fn end(mut self, target: u64, aux: u64, count: u32) {
        self.publish(target, aux, count);
    }

    /// [`Span::end`] with the columns computed only if the span is recorded.
    #[inline]
    pub(crate) fn end_with(mut self, columns: impl FnOnce() -> (u64, u64, u32)) {
        let start = std::mem::take(&mut self.start);
        if start != 0 {
            let kind = self.kind;
            emit(|| {
                let (target, graphics, lists) = columns();
                Event { kind, queue: UNKNOWN, fence: start, target, graphics, lists, ..Event::default() }
            });
        }
    }

    #[inline]
    fn publish(&mut self, target: u64, graphics: u64, lists: u32) {
        let start = std::mem::take(&mut self.start);
        if start != 0 {
            let kind = self.kind;
            emit(|| Event { kind, queue: UNKNOWN, fence: start, target, graphics, lists, ..Event::default() });
        }
    }
}

impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        self.publish(0, 0, 0);
    }
}

/// A stable id of an ExecuteCommandLists site text (FNV-1a, 32 bits).
pub(crate) fn site_id(text: &str) -> u64 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in text.as_bytes() {
        hash = (hash ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    u64::from(hash)
}

/// This thread is about to take `lock` at `site` (just before the call).
#[inline]
pub(crate) fn lock_ask(lock: u64, site: u8) {
    emit(|| Event { kind: Kind::LockAsk, queue: UNKNOWN, why: site, target: lock, ..Event::default() });
}

/// This thread now holds `lock`, taken at `site` (just after the call; not
/// a borrowed guard).
#[inline]
pub(crate) fn lock_taken(lock: u64, site: u8) {
    emit(|| Event { kind: Kind::LockTaken, queue: UNKNOWN, why: site, target: lock, ..Event::default() });
}

/// This thread lets `lock` go at `site`: stamped just before the unlock,
/// so a recorded hold never claims time after the release.
#[inline]
pub(crate) fn lock_free(lock: u64, site: u8) {
    emit(|| Event { kind: Kind::LockFree, queue: UNKNOWN, why: site, target: lock, ..Event::default() });
}

/// [`lock_taken`] now and [`lock_free`] at its drop. Declare it after the
/// guard so it drops (and stamps) just before the guard does.
#[must_use]
pub(crate) struct Held {
    lock: u64,
    site: u8,
}

#[inline]
pub(crate) fn hold(lock: u64, site: u8) -> Held {
    lock_taken(lock, site);
    Held { lock, site }
}

impl Drop for Held {
    #[inline]
    fn drop(&mut self) {
        lock_free(self.lock, self.site);
    }
}

#[inline(always)]
fn emit(make: impl FnOnce() -> Event) -> u64 {
    record(&REC, make)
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
    emit(|| hooks::meter(frame));
}


const HEADER: &str = "seq,qpc,hz,event,tid,present,why,queue,fence,target,completed,graphics,compute,lists,threshold_ms,dropped,row,n,payload\n";

/// CRC-32 (IEEE, as zlib.crc32), table made at compile time.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

// Slicing by eight removes the byte-at-a-time dependency chain on
// multi-GB captures. Same IEEE polynomial and incremental CRC as before.
const SLICES: [[u32; 256]; 8] = {
    let mut tables = [CRC_TABLE; 8];
    let mut i = 1;
    while i < 8 {
        let mut j = 0;
        while j < 256 {
            let prev = tables[i - 1][j];
            tables[i][j] = CRC_TABLE[(prev & 255) as usize] ^ (prev >> 8);
            j += 1;
        }
        i += 1;
    }
    tables
};

fn crc_update(crc: u32, buf: &[u8]) -> u32 {
    let mut c = !crc;
    let mut words = buf.chunks_exact(8);
    for word in &mut words {
        let a = (u32::from_le_bytes(word[..4].try_into().unwrap()) ^ c).to_le_bytes();
        c = SLICES[7][a[0] as usize] ^ SLICES[6][a[1] as usize]
          ^ SLICES[5][a[2] as usize] ^ SLICES[4][a[3] as usize]
          ^ SLICES[3][word[4] as usize] ^ SLICES[2][word[5] as usize]
          ^ SLICES[1][word[6] as usize] ^ SLICES[0][word[7] as usize];
    }
    for &b in words.remainder() {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// The file, counting and checksumming every byte handed to it.
struct Counted<W> {
    inner: W,
    crc: u32,
    bytes: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.crc = crc_update(self.crc, &buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The file under the buffer: every write and flush that reaches it is
/// timed (QPC ticks), inside drains and at the final End alike.
struct Timed<W> {
    inner: W,
    longest: u64,
    total: u64,
}

impl<W> Timed<W> {
    fn note(&mut self, began: u64) {
        let took = now().saturating_sub(began);
        self.longest = self.longest.max(took);
        self.total += took;
    }
}

impl<W: Write> Write for Timed<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let began = now();
        let result = self.inner.write(buf);
        self.note(began);
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let began = now();
        let result = self.inner.flush();
        self.note(began);
        result
    }
}

type Bracket = Vec<(u64, Event)>;

#[derive(Clone, Copy, Default)]
struct Thread {
    rows: u64,
    events: u64,
    open_spans: u64,
    open_waits: u32,
    open_zone: Option<(u8, u64)>,
    cost: u64,
    hook_cost: u64,
    command_cost: u64,
    calls: u32,
}

// GetThreadTimes returns kernel + user CPU in 100 ns units. Take
// differences on the same thread for each drain (pool threads can vary).
fn thread_cpu() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: pseudo-handle for this thread and four writable FILETIMEs.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut start, &mut end, &mut kernel, &mut user) };
    let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    (ok != 0).then(|| ticks(kernel) + ticks(user))
}

struct Writer<W: Write> {
    out: Counted<BufWriter<Timed<W>>>,
    /// One row, formatted before it is written in one piece.
    line: Vec<u8>,
    hz: u64,
    ms: u64,
    /// Rows written so far: the next row's number.
    rows: u64,
    dropped: u64,
    pending: BTreeMap<u32, Vec<Bracket>>,
    buffered: usize,
    flights: [u64; 2],
    issuing: BTreeMap<u32, Event>,
    deferred: VecDeque<Event>,
    /// Wait events not written, below `ms` (End graphics).
    discarded: u64,
    /// Events consumed after the row cap (End compute).
    skipped: u64,
    capped: bool,
    /// Span ends whose begin was not on top of the thread's stack.
    anomalies: u32,
    zones: BTreeMap<u32, (u8, u64, u64)>,
    /// Per thread: the begins of spans still running (seq, kind, start).
    spans: BTreeMap<u32, Vec<(u64, u8, u64, u64, u64)>>,
    payload: Vec<u8>,
    threads: BTreeMap<u32, Thread>,
    /// Exact span rows (a begin and an end): not folded.
    exact_spans: u64,
    drains: u64,
    drain_max: u64,
    drain_total: u64,
    // Window: qpc is guaranteed coverage start, fence is just before
    // switching. target counts carried inputs preceding ring seq zero.
    // graphics/done: drain CPU total/max, compute: failed measurements.
    window: Event,
    initialized: bool,
    high_water: u64,
    /// Backlog samples taken (drain entry, every 4096 events, drain exit).
    samples: u64,
    /// End's check value, for the exit log.
    end_crc: u32,
    clock: Option<(u64, u64)>,
}

impl<W: Write> Writer<W> {
    fn new(out: W, hz: u64, ms: u64, min_us: u64) -> io::Result<Self> {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        Self::with_anchor(out, hz, ms, min_us, now(), unix.as_millis() as u64, None)
    }

    /// `clock`: a fixed (qpc, Unix ms) for the closing Clock row (tests);
    /// None reads both clocks then.
    fn with_anchor(out: W, hz: u64, ms: u64, min_us: u64, qpc: u64, unix_ms: u64, clock: Option<(u64, u64)>) -> io::Result<Self> {
        let file = BufWriter::with_capacity(1 << 20, Timed { inner: out, longest: 0, total: 0 });
        let mut writer = Self {
            out: Counted { inner: file, crc: 0, bytes: 0 }, line: Vec::with_capacity(256), hz, ms, rows: 0, dropped: 0,
            pending: BTreeMap::new(), buffered: 0, flights: [0; 2], issuing: BTreeMap::new(),
            deferred: VecDeque::new(), discarded: 0,
            skipped: 0, capped: false, anomalies: 0, zones: BTreeMap::new(), spans: BTreeMap::new(), payload: Vec::with_capacity(1024),
            threads: BTreeMap::new(), exact_spans: 0, drains: 0, drain_max: 0, drain_total: 0, high_water: 0, samples: 0,
            end_crc: 0, clock, initialized: false,
            window: Event { kind: Kind::Window, queue: UNKNOWN, qpc, fence: qpc, ..Event::default() },
        };
        writer.out.write_all(HEADER.as_bytes())?;
        // One clock pair before enabling producers. Anchor is outside ring
        // sequence space: why = format, compute = requested fold us (ignored).
        let [lo, hi] = DISABLED.get().copied().unwrap_or_else(|| sites::disabled(""));
        writer.put(u64::MAX, 0, Event {
            fence: lo, completed: hi, graphics: hz.div_ceil(1_000_000),
            kind: Kind::Anchor, queue: UNKNOWN, qpc, target: unix_ms, compute: min_us, why: FORMAT, ..Event::default()
        }, true)?;
        writer.out.flush()?;
        Ok(writer)
    }

    // A cut never waits on the presenting thread. Once the trigger has
    // been published and all pre-cut visitors left, their table is frozen.
    // Replay only live state in per-thread order. The logical sequence is
    // this prefix followed by every reservation, with no gaps or aliases.
    fn initialize<const N: usize>(&mut self, rec: &Recorder<N, W>) -> io::Result<bool> {
        if self.initialized || rec.contexts.get().is_none() {
            return Ok(true);
        }
        let covered = rec.covered.load(SeqCst);
        if covered == 0 || rec.warming.load(SeqCst) != 0 {
            return Ok(false);
        }
        self.window.qpc = covered;
        self.window.fence = rec.trigger.load(SeqCst);
        self.window.lists = rec.presenter.load(Relaxed);
        for slot in rec.contexts.get().unwrap().iter() {
            let mut result = Ok(());
            if !slot.visit(|items, len| {
                for &e in &items[..*len] {
                    if let Err(error) = self.event(self.window.target, e) {
                        result = Err(error);
                        break;
                    }
                    self.window.target += 1;
                }
                true
            }) {
                rec.ring.dropped.fetch_add(1, Relaxed);
            }
            result?;
        }
        self.initialized = true;
        Ok(true)
    }

    /// An ordinary row: `n` ring events consumed. Past the cap it is not
    /// written and its events count as skipped.
    fn row(&mut self, seq: u64, n: u64, e: Event) -> io::Result<()> {
        self.put(seq, n, e, false)
    }

    fn put(&mut self, seq: u64, n: u64, e: Event, summary: bool) -> io::Result<()> {
        if !summary && self.rows >= MAX_ROWS {
            self.capped = true;
            self.skipped += n;
            return Ok(());
        }
        if e.kind.counted() {
            let t = self.threads.entry(e.tid).or_default();
            t.rows += 1;
            t.events += n;
        }
        if e.kind.span() && e.queue == UNKNOWN {
            self.exact_spans += 1;
        }
        self.format(seq, n, &e);
        self.out.write_all(&self.line)?;
        self.rows += 1;
        if !summary && self.rows == MAX_ROWS {
            self.capped = true;
        }
        Ok(())
    }

    /// The row's line (row number = rows written so far) into `line`.
    fn format(&mut self, seq: u64, n: u64, e: &Event) {
        self.line.clear();
        // Writing into a Vec cannot fail.
        let _ = write!(self.line, "{seq},{},{},{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{n},",
            e.qpc, self.hz, e.kind, e.tid, e.present, e.why, e.queue, e.fence, e.target,
            e.completed, e.graphics, e.compute, e.lists, self.ms, self.dropped, self.rows);
        self.line.extend_from_slice(&self.payload);
        self.line.push(b'\n');
    }

    /// Longest single write or flush that reached the file, and all of them (QPC ticks).
    fn io(&self) -> (u64, u64) {
        let file = self.out.inner.get_ref();
        (file.longest, file.total)
    }

    fn sample<const N: usize>(&mut self, ring: &Ring<N>) {
        let backlog = ring.head.load(Relaxed).saturating_sub(ring.tail.load(Relaxed));
        self.high_water = self.high_water.max(backlog);
        self.samples += 1;
    }

    fn zone(&mut self, seq: u64, e: Event) -> io::Result<()> {
        if let Some((place, start, opened)) = self.zones.insert(e.tid, (e.why, e.qpc, seq)) {
            self.row(opened, 1, Event { why: place, fence: start, ..e })?;
        }
        Ok(())
    }

    // A span end pairs with the begin on top of its thread's stack.
    fn span_end(&mut self, seq: u64, e: Event) -> io::Result<()> {
        let stack = self.spans.entry(e.tid).or_default();
        let top = stack.last().is_some_and(|&(_, k, start, id, handle)| k == e.kind as u8 && start == e.fence
            && (e.kind != Kind::Hook || (id, handle) == (e.target, e.graphics)));
        let begun = if top {
            stack.pop().map(|b| b.0)
        } else {
            stack.iter().rposition(|&(_, k, start, id, handle)| k == e.kind as u8 && start == e.fence
            && (e.kind != Kind::Hook || (id, handle) == (e.target, e.graphics))).map(|i| stack.remove(i).0)
        };
        if stack.is_empty() {
            self.spans.remove(&e.tid);
        }
        if !top {
            self.anomalies += 1;
            return self.row(seq, 1 + u64::from(begun.is_some()), Event { queue: UNPAIRED, ..e });
        }
        self.row(seq, 2, Event { compute: begun.unwrap(), ..e })
    }

    /// Flush pending waits, zones and spans, then Stats, Clock, ThreadEnds and End.
    /// `stop` is read after admission closed and producers left; `closed`
    /// just before admission closed.
    fn end<const N: usize>(&mut self, ring: &Ring<N>, stop: u64, closed: u64, quiet: bool) -> io::Result<()> {
        for (tid, stack) in std::mem::take(&mut self.pending) {
            for group in stack {
                for (id, e) in group {
                    self.row(id, 1, e)?;
                }
                self.row(u64::MAX, 0, Event { kind: Kind::WaitOpen, queue: UNKNOWN, tid, qpc: stop, ..Event::default() })?;
                self.threads.entry(tid).or_default().open_waits += 1;
            }
        }
        self.buffered = 0;
        for (tid, (place, start, opened)) in std::mem::take(&mut self.zones) {
            self.row(opened, 1, Event { kind: Kind::Zone, queue: OPEN, why: place, tid, fence: start, qpc: stop, ..Event::default() })?;
            self.threads.entry(tid).or_default().open_zone = Some((place, start));
        }
        for (tid, stack) in std::mem::take(&mut self.spans) {
            for &(seq, kind, start, target, graphics) in stack.iter().rev() {
                self.row(seq, 1, Event { kind: span_kind(kind), queue: OPEN, target, graphics, tid, fence: start, qpc: stop, ..Event::default() })?;
                self.threads.entry(tid).or_default().open_spans += 1;
            }
        }
        self.put(u64::MAX, 0, self.window, true)?;
        let bytes = self.out.bytes;
        let (io_longest, io_total) = self.io();
        self.put(u64::MAX, 0, Event {
            kind: Kind::Stats, queue: UNKNOWN, qpc: stop, fence: io_longest, target: bytes, completed: self.drains,
            graphics: self.drain_max, compute: self.drain_total, lists: self.high_water.min(u64::from(u32::MAX)) as u32,
            present: self.anomalies, why: u8::from(self.capped), ..Event::default()
        }, true)?;
        let (qpc, unix_ms) = self.clock.unwrap_or_else(|| {
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            (now(), unix.as_millis() as u64)
        });
        self.put(u64::MAX, 0, Event {
            kind: Kind::Clock, queue: UNKNOWN, qpc, target: unix_ms,
            compute: self.samples, graphics: io_total, ..Event::default()
        }, true)?;
        for (tid, t) in self.threads.clone() {
            // Producer-free writer fixtures carry synthetic costs.
            #[cfg(test)]
            let t = if self.initialized { t } else { Thread { calls: t.events as u32, ..t } };
            let (why, fence) = t.open_zone.unwrap_or((NO_ZONE, 0));
            let _ = write!(self.payload, "{}:{}", t.hook_cost, t.command_cost);
            self.put(u64::MAX, 0, Event {
                kind: Kind::ThreadEnd, queue: UNKNOWN, tid, compute: t.cost, present: t.calls, target: t.events, completed: t.rows, graphics: t.open_spans,
                lists: t.open_waits, why, fence, qpc: stop, ..Event::default()
            }, true)?;
            self.payload.clear();
        }
        let (head, tail) = (self.window.target + ring.head.load(Acquire), self.window.target + ring.tail.load(Acquire));
        // Clean = 31: no producer left inside record, every reservation
        // drained, no loss, below the row cap, no span anomaly.
        let flags = u32::from(quiet) | u32::from(head == tail) << 1 | u32::from(self.dropped == 0) << 2
            | u32::from(!self.capped) << 3 | u32::from(self.anomalies == 0) << 4;
        // End's check value: CRC-32 of the whole file with this field
        // written as 0, so End's own fields are covered too.
        let mut end = Event {
            kind: Kind::End, queue: UNKNOWN, qpc: stop, fence: closed, target: head, completed: tail,
            graphics: self.discarded, compute: self.skipped, lists: flags, present: 0, ..Event::default()
        };
        self.format(u64::MAX, 0, &end);
        end.present = crc_update(self.out.crc, &self.line);
        self.end_crc = end.present;
        self.put(u64::MAX, 0, end, true)?;
        self.out.flush()
    }

    // Only the writer filters waits. The relay can publish on a different
    // thread between any two stages. Preserve original sequence numbers.
    fn event(&mut self, seq: u64, mut e: Event) -> io::Result<()> {
        // Once the FIFO history has a hole, even identical future targets
        // can refer to different signals. Preserve raw rows only.
        if self.dropped != 0 {
            return self.row(seq, 1, e);
        }
        match e.kind {
            Kind::Zone => return self.zone(seq, e),
            Kind::SpanBegin => {
                self.spans.entry(e.tid).or_default().push((seq, e.why, e.qpc, e.target, e.graphics));
                return Ok(());
            }
            kind if kind.span() => return self.span_end(seq, e),
            // Exact, never paired or folded here: the reader pairs them.
            Kind::LockAsk | Kind::LockTaken | Kind::LockFree => return self.row(seq, 1, e),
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
            return self.row(seq, 1, e);
        }
        let Some(stack) = self.pending.get_mut(&e.tid) else { return self.row(seq, 1, e) };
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
                    self.row(id, 1, stage)?;
                }
            } else {
                self.discarded += events.len() as u64;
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
            self.spans.clear();
            // Detection time, not the instant of overflow. seq..target
            // bounds the queued reservations at detection.
            self.row(seq, 0, Event {
                kind: Kind::Loss, qpc: now(), queue: UNKNOWN, target: ring.head.load(Relaxed), ..Event::default()
            })?;
        }
        Ok(())
    }

    fn drain<const N: usize>(&mut self, ring: &Ring<N>) -> io::Result<()> {
        let began = now();
        let cpu = thread_cpu();
        self.sample(ring);
        for i in 0..N {
            if i % 4096 == 4095 {
                self.sample(ring);
            }
            let Some((seq, e)) = ring.pop() else { break };
            // Check after acquiring each slot, before a possible stale join.
            let seq = self.window.target + seq;
            self.check_loss(ring, seq)?;
            let mut e = e;
            if matches!(e.kind, Kind::Commands | Kind::Present) {
                let words = if e.graphics == 0 {
                    [0; 128] // synthetic meter (no producers)
                } else {
                    // SAFETY: this is the unique pop of the token published by the producer.
                    unsafe { ring.blocks.get().unwrap().take(e.graphics) }
                };
                e.graphics = 0;
                if e.kind == Kind::Commands {
                    hooks::encode(&words[..e.lists as usize], &mut self.payload);
                } else {
                    for (i, n) in words[..hooks::COUNTS].iter().enumerate() {
                        if i != 0 { self.payload.push(b':'); }
                        let _ = write!(self.payload, "{n}");
                    }
                }
            }
            self.event(seq, e)?;
            self.payload.clear();
            let held = self.buffered + self.issuing.len() + self.deferred.len();
            if held >= CAPACITY {
                ring.dropped.fetch_add(held as u64, Relaxed);
            }
        }
        self.sample(ring);
        self.check_loss(ring, self.window.target + ring.tail.load(Relaxed))?;
        self.out.flush()?;
        let done = now();
        if let Some(delta) = cpu.zip(thread_cpu()).and_then(|(a, b)| b.checked_sub(a)) {
            self.window.graphics += delta;
            self.window.completed = self.window.completed.max(delta);
        } else {
            self.window.compute += 1;
        }
        self.drains += 1;
        self.drain_max = self.drain_max.max(done - began);
        self.drain_total += done - began;
        Ok(())
    }

    /// The exit log line, independent of the file: the reader's --log
    /// also checks counters, timings and high water against Stats and Clock.
    fn report(&self, quiet: bool, head: u64, tail: u64) {
        let ms = |t: u64| t as f64 * 1000.0 / self.hz.max(1) as f64;
        let (io_longest, io_total) = self.io();
        tracing::info!(
            "phone tail end: {} rows, {} bytes, crc {:08x}, {} ring events (0 folded into 0 rows, {} exact span \
             rows), {} wait events below the threshold, row cap {} ({} events skipped), {} span anomalies, {} drains: \
             longest {:.3} ms, all {:.1} ms, writer I/O: longest {:.3} ms, all {:.3} ms, ring high water {} of {} \
             ({} samples), producers quiet {}, head {} tail {}, dropped {}",
            self.rows, self.out.bytes, self.end_crc, tail, self.exact_spans,
            self.discarded, if self.capped { "REACHED" } else { "not reached" }, self.skipped, self.anomalies,
            self.drains, ms(self.drain_max), ms(self.drain_total), ms(io_longest), ms(io_total), self.high_water,
            CAPACITY, self.samples, quiet, head, tail, self.dropped,
        );
    }

    #[cfg(test)]
    fn into_inner(self) -> W {
        self.out.inner.into_inner().ok().expect("flush").inner
    }
}

fn expired(covered: u64, confirmed: u64, hz: u64, at: u64) -> bool {
    // Pre-roll may start on a lone line long before play. Budget the
    // normal safety timeout from the gate's pair, with a hard backstop
    // even if the pair never comes. Normal gate exit closes sooner.
    at.saturating_sub(covered) >= 150 * hz ||
        (confirmed != 0 && at.saturating_sub(confirmed) >= 120 * hz)
}

/// Drain if the writer is free. A cap, timeout or I/O error closes admission.
fn tick<const N: usize, W: Write>(rec: &Recorder<N, W>) -> bool {
    let Ok(mut output) = rec.output.try_lock() else { return false };
    let Some(writer) = output.as_mut() else { return false };
    let result = writer.initialize(rec).and_then(|ready| {
        if ready { writer.drain(&rec.ring) } else { Ok(()) }
    });
    // Normal close is the gate's orderly shutdown after phone2. Bound
    // admission even if that close never comes.
    let expired = writer.initialized &&
        expired(writer.window.qpc, rec.confirmed.load(Acquire), writer.hz, now());
    if result.is_ok() && !writer.capped && !expired {
        return false;
    }
    // At the cap the writer stays for End; after an I/O error nothing can be written.
    rec.close();
    if let Err(error) = result {
        *output = None;
        tracing::warn!(%error, "phone tail CSV stopped early");
    }
    true
}

// A low-priority callback on the existing Windows process pool. Never
// change any engine thread's priority, wake it, or wait for another drain.
unsafe extern "system" fn flush(_: PTP_CALLBACK_INSTANCE, _: *mut std::ffi::c_void, timer: PTP_TIMER) {
    if tick(&REC) {
        // SAFETY: disarm this timer. Already queued callbacks find None or a capped writer.
        unsafe { SetThreadpoolTimer(timer, std::ptr::null(), 0, 0) };
    }
}

/// Only on ordinary return or orderly title shutdown before process exit,
/// once. Closes admission, waits on this exiting thread only (at most
/// about 0.2 s) for admitted producers to leave, then takes the stop time,
/// so every admitted record is older than the stop. Disarms the timer and
/// waits at most about 2 s for a busy callback to let the writer go. Never
/// waits on an engine thread's behalf; an unfinished producer only makes
/// `End` say incomplete. Without `End` (I/O error, busy writer, forced
/// exit) the capture is incomplete. No crash, loader, thread-freeze or
/// process-detach hooks.
pub fn finish_phone_tail() {
    let _ = finish(&REC, 100, 1000, || {
        let timer = TIMER.swap(0, SeqCst);
        if timer != 0 {
            // SAFETY: the run's timer; disarming stops further callbacks.
            unsafe { SetThreadpoolTimer(timer, std::ptr::null(), 0, 0) };
        }
    });
}

/// The stop of [`finish_phone_tail`]: at most `quiet_tries` and
/// `busy_tries` waits of 2 ms. Returns the writer after End; None when not
/// started, the writer stayed busy (no End) or the final drain failed.
fn finish<const N: usize, W: Write>(rec: &Recorder<N, W>, quiet_tries: u32, busy_tries: u32, disarm: impl FnOnce()) -> Option<Writer<W>> {
    let prior = {
        let mut state = rec.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *state, Lifecycle::Stopped)
    };
    if !matches!(prior, Lifecycle::Running) {
        return None;
    }
    rec.close();
    let mut quiet = false;
    for _ in 0..quiet_tries {
        if rec.active.load(SeqCst) == 0 && rec.contexts.get().is_none_or(|slots|
            slots.iter().all(|slot| slot.commands.idle())) {
            quiet = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let stop = now();
    disarm();
    let mut output = None;
    for _ in 0..busy_tries {
        if let Ok(taken) = rec.output.try_lock() {
            output = Some(taken);
            break;
        }
        #[cfg(test)]
        rec.ring.gates.pause(BUSY);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let Some(mut output) = output else {
        tracing::warn!("phone tail: the writer stayed busy, no End written");
        return None;
    };
    let mut writer = output.take()?;
    let closed = rec.closed.load(SeqCst);
    match writer.initialize(rec).and_then(|ready| {
        if !ready {
            // No qualifying line or a stuck pre-arm producer. Fail closed.
            writer.anomalies += 1;
        }
        if let Some(slots) = rec.contexts.get() {
            writer.window.present = u32::from(rec.confirmed.load(Acquire) != 0);
            for slot in slots {
                let tid = slot.tid.load(Relaxed);
                let (edges, cost) = if quiet && tid != 0 {
                    slot.commands.flush(&rec.ring, tid, stop)
                } else {
                    (0, 0)
                };
                let calls = slot.calls.load(Relaxed).saturating_add(edges as u32);
                if calls > 0 {
                    let t = writer.threads.entry(tid).or_default();
                    t.hook_cost = slot.hook_cost.load(Relaxed);
                    t.command_cost = cost;
                    t.cost = slot.cost.load(Relaxed) + t.hook_cost + t.command_cost;
                    t.calls = calls;
                }
            }
        }
        writer.drain(&rec.ring)?;
        writer.end(&rec.ring, stop, closed, quiet)
    }) {
        Ok(()) => {
            let prefix = writer.window.target;
            writer.report(quiet, prefix + rec.ring.head.load(Acquire), prefix + rec.ring.tail.load(Acquire));
            Some(*writer)
        }
        Err(error) => {
            tracing::warn!(%error, "phone tail final drain failed");
            None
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

/// Also queried at HLE import resolution, before host creation.
pub fn phone_tail_requested() -> bool {
    // Stack-only switch lookup, including an explicit OFF.
    let mut value = [0u16; 2];
    // SAFETY: NUL-terminated name and writable two-unit buffer.
    let len = unsafe {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        let saved = GetLastError();
        let len = windows_sys::Win32::System::Environment::GetEnvironmentVariableW(
            windows_sys::w!("VICITY_PHONE_TAIL"), value.as_mut_ptr(), 2);
        SetLastError(saved);
        len
    };
    len == 1 && value[0] == u16::from(b'1')
}

/// Once, at host creation, before submissions.
pub(crate) fn start() {
    if !phone_tail_requested() {
        return;
    }
    let ms = std::env::var("VICITY_PHONE_TAIL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min_us = std::env::var("VICITY_PHONE_TAIL_FOLD_US").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    if std::env::var_os("VICITY_PHONE_TAIL_CPU").is_some_and(|s| s == "1") {
        tracing::warn!("phone tail r9: VICITY_PHONE_TAIL_CPU is gone (thread cycles were unvalidated); wall time only");
    }
    if ms != 0 {
        tracing::warn!("phone tail disabled: wait filtering unsupported");
        return;
    }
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
            if timer != 0 {
                CloseThreadpoolTimer(timer);
            }
            tracing::warn!("phone tail disabled, no pool timer or QPC");
            return;
        }
        DISABLED.get_or_init(|| sites::disabled(&std::env::var("VICITY_PHONE_TAIL_STATE").unwrap_or_default()));
        WAIT_TICKS.store((hz as u64).div_ceil(1_000_000), Relaxed);
        let file = path();
        let writer = std::fs::File::create(&file).and_then(|f| Writer::new(f, hz as u64, ms, min_us));
        let Ok(writer) = writer else {
            CloseThreadpoolTimer(timer);
            tracing::warn!(path = %file.display(), "phone tail disabled, cannot open CSV");
            return;
        };
        REC.ring.prepare();
        REC.prepare_contexts();
        *REC.output.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(writer));
        ONE_QUEUE.store(std::env::var_os("VICITY_ONE_QUEUE").is_some_and(|v| v == "1"), Relaxed);
        if !REC.arm(|| {
            TIMER.store(timer, SeqCst);
            let due = windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: (-200_000_i32) as u32, dwHighDateTime: u32::MAX };
            SetThreadpoolTimer(timer, &due, 20, 0);
        }) {
            CloseThreadpoolTimer(timer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(target: u64) -> Event {
        Event { kind: Kind::Submit, qpc: target + 1, target, tid: 1, ..Event::default() }
    }

    fn rows(csv: &str) -> Vec<Vec<String>> {
        csv.lines().skip(1).map(|l| l.split(',').map(str::to_owned).collect()).collect()
    }

    fn crc32(bytes: &[u8]) -> u32 {
        crc_update(0, bytes)
    }

    /// What the reader proves, here in short: contiguous row numbers, the
    /// CRC of the file with End's CRC field as 0, events consumed = drained
    /// tail, per-thread counts against ThreadEnd. Returns End's columns
    /// (head, tail, flags).
    fn check(csv: &str) -> (u64, u64, u32) {
        let rows = rows(csv);
        let mut per: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut events = 0;
        let mut ends = BTreeMap::new();
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(r.len(), 19, "{r:?}");
            assert_eq!(r[16].parse::<usize>().unwrap(), i, "row numbers");
            let n: u64 = r[17].parse().unwrap();
            events += n;
            match r[3].as_str() {
                "ThreadEnd" => {
                    ends.insert(r[4].clone(), (r[10].parse().unwrap(), r[9].parse().unwrap()));
                }
                "Anchor" | "Loss" | "End" | "WaitOpen" | "Stats" | "Clock" | "Window" => {}
                _ => {
                    let t = per.entry(r[4].clone()).or_default();
                    t.0 += 1;
                    t.1 += n;
                }
            }
        }
        assert_eq!(per, ends, "per-thread counts");
        let end = rows.last().unwrap();
        assert_eq!(end[3], "End");
        let start = csv.trim_end_matches('\n').rfind('\n').unwrap() + 1;
        let mut zeroed: Vec<&str> = csv[start..].trim_end().split(',').collect();
        zeroed[5] = "0";
        let file = format!("{}{}\n", &csv[..start], zeroed.join(","));
        assert_eq!(end[5].parse::<u32>().unwrap(), crc32(file.as_bytes()), "CRC");
        let tail: u64 = end[10].parse().unwrap();
        let (discarded, skipped): (u64, u64) = (end[11].parse().unwrap(), end[12].parse().unwrap());
        assert_eq!(events + discarded + skipped, tail, "every drained event is in a row");
        (end[9].parse().unwrap(), tail, end[13].parse().unwrap())
    }

    fn writer(min_us: u64) -> Writer<Vec<u8>> {
        Writer::with_anchor(Vec::new(), 1_000_000, 0, min_us, 0, 1_700_000_000_000, Some((1_000_000, 1_700_000_001_000))).unwrap()
    }

    fn csv(w: Writer<Vec<u8>>) -> String {
        String::from_utf8(w.into_inner()).unwrap()
    }

    fn begin_at(tid: u32, kind: Kind, qpc: u64) -> Event {
        Event { kind: Kind::SpanBegin, queue: UNKNOWN, why: kind as u8, tid, qpc, ..Event::default() }
    }

    fn end_at(tid: u32, kind: Kind, start: u64, qpc: u64) -> Event {
        Event { kind, queue: UNKNOWN, tid, fence: start, qpc, ..Event::default() }
    }

    fn zone_at(tid: u32, qpc: u64, place: u8) -> Event {
        Event { kind: Kind::Zone, queue: UNKNOWN, tid, qpc, why: place, ..Event::default() }
    }

    fn lock_at(kind: Kind, tid: u32, qpc: u64, site: u8) -> Event {
        Event { kind, queue: UNKNOWN, tid, qpc, why: site, target: LOCK_SUBMISSION, ..Event::default() }
    }

    fn feed<const N: usize>(ring: &Ring<N>, w: &mut Writer<Vec<u8>>, events: &[Event]) {
        for &e in events {
            assert!(ring.push(e));
            if ring.head.load(Relaxed) - ring.tail.load(Relaxed) == N as u64 {
                w.drain(ring).unwrap();
            }
        }
        w.drain(ring).unwrap();
    }

    #[test]
    fn crc_is_zlibs() {
        let bytes: Vec<_> = (0..=255u8).collect();
        for split in 0..=bytes.len() {
            assert_eq!(crc_update(crc32(&bytes[..split]), &bytes[split..]), 0x2905_8c73);
        }
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn wraps_without_overwriting_unread_slots() {
        let ring = Ring::<3>::new();
        for n in 0..15 {
            assert!(ring.push(sample(n)));
            if n % 3 == 2 {
                assert!(!ring.push(sample(99)));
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
        let rec = Recorder::<2, Vec<u8>>::new();
        assert_eq!(record(&rec, || panic!("disabled")), 0);
        assert_eq!(rec.ring.head.load(Relaxed), 0);
        assert_eq!(rec.ring.pop(), None);
        rec.on.store(true, SeqCst);
        assert_ne!(record(&rec, || sample(1)), 0);
        rec.on.store(false, SeqCst);
        assert_eq!(record(&rec, || panic!("closed")), 0);
        assert_eq!(rec.ring.head.load(Relaxed), 1);
        assert_eq!(rec.active.load(Relaxed), 0);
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
        assert_eq!(writer.discarded, 2);
        let csv = csv(writer);
        let mut lines = csv.lines();
        let fields = lines.next().unwrap().split(',');
        assert!(lines.next().unwrap().contains(",Anchor,"));
        let row: BTreeMap<_, _> = fields.zip(lines.next().unwrap().split(',')).collect();
        assert_eq!(row.len(), 19);
        assert_eq!(row["payload"], "");
        assert_eq!((row["seq"], row["row"], row["n"]), ("2", "1", "1"));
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
        let csv = csv(writer);
        assert!(csv.contains(",Publish,7,0,0,1,15,12,0,93,64,"));
        assert!(csv.contains(",Entry,9,0,10,1,15,11,"));
    }

    #[test]
    fn anchor_carries_the_clock_format_and_threshold() {
        let before = now();
        let writer = Writer::new(Vec::new(), 1000, 7, 0).unwrap();
        let csv = csv(writer);
        let row: Vec<_> = csv.lines().nth(1).unwrap().split(',').collect();
        assert_eq!(csv.lines().count(), 2);
        assert!((before..=now()).contains(&row[1].parse().unwrap()));
        assert_eq!((row[2], row[3], row[6], row[14], row[16], row[17]), ("1000", "Anchor", "9", "7", "0", "0"));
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
            writer.event(i as u64, Event { kind, why: 4, qpc: i as u64, tid: 1, ..Event::default() }).unwrap();
        }
        assert_eq!(writer.buffered, 0);
        let csv = csv(writer);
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
        let csv = csv(writer);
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
        // A producer can give up after TRIES lost races; then it is counted.
        assert_eq!(seen.len() as u64 + ring.dropped.load(Relaxed), 4000);
    }

    #[test]
    fn zones_preserve_every_transition() {
        let ring = Ring::<32>::new();
        let mut w = writer(100);
        feed(&ring, &mut w, &[
            zone_at(7, 1000, 1),          // Plan
            zone_at(7, 1010, 6),          // 10 us Plan, Steps
            zone_at(7, 1030, OUTSIDE),    // 20 us Steps
            zone_at(7, 1530, 17),         // 500 us outside: long; Queue
            zone_at(7, 1540, 14),         // 10 us Queue
            zone_at(7, 1550, OUTSIDE),    // 10 us Execute
        ]);
        w.end(&ring, 2000, 1990, true).unwrap();
        let csv = csv(w);
        let rows = rows(&csv);
        let zones: Vec<_> = rows.iter().filter(|r| r[3] == "Zone").map(|r| (r[6].as_str(), r[8].as_str())).collect();
        assert_eq!(zones, [("1", "1000"), ("6", "1010"), ("255", "1030"), ("17", "1530"), ("14", "1540"), ("255", "1550")]);
        let thread = rows.iter().find(|r| r[3] == "ThreadEnd").unwrap();
        assert_eq!((&*thread[6], &*thread[8]), ("255", "1550"));
        assert_eq!(check(&csv), (6, 6, 31));
    }

    #[test]
    fn spans_preserve_both_sequences_however_short() {
        let ring = Ring::<32>::new();
        let mut w = writer(50);
        let mut events = vec![];
        for (start, end, frame) in [(100, 110, 4), (200, 230, 4), (240, 250, 5)] {
            events.push(Event { present: frame, ..begin_at(3, Kind::ListClose, start) });
            events.push(Event { present: frame, ..end_at(3, Kind::ListClose, start, end) });
        }
        events.push(begin_at(3, Kind::PsoMiss, 300));
        events.push(begin_at(3, Kind::PsoMake, 310));
        events.push(Event { target: 1, ..end_at(3, Kind::PsoMake, 310, 800) });
        events.push(Event { lists: 1, ..end_at(3, Kind::PsoMiss, 300, 900) });
        feed(&ring, &mut w, &events);
        w.end(&ring, 1000, 990, true).unwrap();
        let csv = csv(w);
        let rows = rows(&csv);
        let make = rows.iter().find(|r| r[3] == "PsoMake").unwrap();
        assert_eq!((&*make[8], &*make[1], &*make[7], &*make[17]), ("310", "800", "-1", "2"));
        let pairs: Vec<_> = rows.iter().filter(|r| r[3] == "ListClose").map(|r| (r[12].as_str(), r[0].as_str())).collect();
        assert_eq!(pairs, [("0", "1"), ("2", "3"), ("4", "5")]);
        assert_eq!(check(&csv), (10, 10, 31));
    }

    #[test]
    fn review_repro_a_span_in_progress_at_the_stop_is_in_the_file() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[begin_at(6, Kind::PsoMiss, 5), begin_at(6, Kind::PsoMake, 10)]);
        w.end(&ring, 99, 90, true).unwrap();
        let csv = csv(w);
        let rows = rows(&csv);
        let open: Vec<_> = rows.iter().filter(|r| r[7] == "-3").map(|r| (r[3].as_str(), r[8].as_str(), r[1].as_str(), r[0].as_str())).collect();
        // Innermost first, each to the stop, with its begin's seq.
        assert_eq!(open, [("PsoMake", "10", "99", "1"), ("PsoMiss", "5", "99", "0")]);
        let thread = rows.iter().find(|r| r[3] == "ThreadEnd").unwrap();
        assert_eq!(thread[11], "2");
        assert_eq!(check(&csv), (2, 2, 31));
    }

    #[test]
    fn review_repro_the_row_cap_still_ends_with_end() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        w.rows = MAX_ROWS - 1;
        feed(&ring, &mut w, &[sample(1), sample(2), sample(3)]);
        w.end(&ring, 99, 90, true).unwrap();
        let csv = csv(w);
        let end = rows(&csv).pop().unwrap();
        assert_eq!(end[3], "End");
        // One row fit; two events skipped; flag 8 (below the cap) missing.
        assert_eq!((&*end[12], &*end[13]), ("2", "23"));
    }

    #[test]
    fn review_repro_short_lock_holds_are_never_summed() {
        let ring = Ring::<16>::new();
        let mut w = writer(50);
        let mut events = vec![];
        for at in [1000, 11000] {
            events.push(lock_at(Kind::LockAsk, 300, at, LOCK_SUBMIT));
            events.push(lock_at(Kind::LockTaken, 300, at + 1, LOCK_SUBMIT));
            events.push(lock_at(Kind::LockFree, 300, at + 30, LOCK_SUBMIT));
        }
        feed(&ring, &mut w, &events);
        w.end(&ring, 20000, 19000, true).unwrap();
        let csv = csv(w);
        let locks: Vec<_> = rows(&csv).into_iter().filter(|r| r[3].starts_with("Lock")).map(|r| (r[3].clone(), r[1].clone(), r[17].clone())).collect();
        assert_eq!(locks.len(), 6);
        assert!(locks.iter().all(|l| l.2 == "1"));
        assert_eq!((&*locks[2].0, &*locks[2].1), ("LockFree", "1030"));
        assert_eq!(check(&csv), (6, 6, 31));
    }

    #[test]
    fn a_span_ending_out_of_order_is_an_anomaly() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[
            begin_at(2, Kind::PsoMiss, 1), begin_at(2, Kind::PsoMake, 2),
            end_at(2, Kind::PsoMiss, 1, 5), end_at(2, Kind::Ecl, 9, 10),
        ]);
        w.end(&ring, 20, 19, true).unwrap();
        let csv = csv(w);
        let unpaired: Vec<_> = rows(&csv).into_iter().filter(|r| r[7] == "-4").map(|r| (r[3].clone(), r[17].clone())).collect();
        assert_eq!(unpaired, [("PsoMiss".into(), "2".into()), ("Ecl".into(), "1".into())]);
        let (_, _, flags) = check(&csv);
        assert_eq!(flags, 15);
    }

    #[test]
    fn sleep_calls_leave_gaps_unclaimed() {
        let ring = Ring::<256>::new();
        let mut w = writer(50);
        let mut events = vec![];
        // 40 calls, 5 us inside each, 5 us between.
        for i in 0..40 {
            let start = 1000 + i * 10;
            events.push(begin_at(4, Kind::TitleSleep, start));
            events.push(Event { target: 0x25a, ..end_at(4, Kind::TitleSleep, start, start + 5) });
        }
        // A zone change cuts the loop; one long call after it is that call.
        events.push(zone_at(4, 1400, 1));
        events.push(begin_at(4, Kind::TitleSleep, 1500));
        events.push(Event { target: 0x25a, ..end_at(4, Kind::TitleSleep, 1500, 2600) });
        feed(&ring, &mut w, &events);
        w.end(&ring, 3000, 2900, true).unwrap();
        let csv = csv(w);
        let rows = rows(&csv);
        let sleeps: Vec<_> = rows.iter().filter(|r| r[3] == "TitleSleep").collect();
        assert_eq!(sleeps.len(), 41);
        assert!(sleeps.iter().all(|r| r[7] == "-1" && r[17] == "2"));
        assert_eq!(check(&csv), (83, 83, 31));
    }

    #[test]
    fn open_waits_are_written_with_a_marker_and_counted() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[
            Event { tid: 5, qpc: 10, ..wait(Kind::PresentWait) },
            Event { tid: 5, qpc: 11, ..wait(Kind::SubmissionWait) },
        ]);
        w.end(&ring, 50, 40, true).unwrap();
        let csv = csv(w);
        let rows = rows(&csv);
        let kinds: Vec<_> = rows.iter().map(|r| r[3].as_str()).collect();
        assert_eq!(&kinds[1..4], ["PresentWait", "SubmissionWait", "WaitOpen"]);
        let thread = rows.iter().find(|r| r[3] == "ThreadEnd").unwrap();
        assert_eq!(thread[13], "1");
        assert_eq!(check(&csv), (2, 2, 31));
    }

    #[test]
    fn end_says_incomplete_for_a_busy_producer_or_an_unread_reservation() {
        let ring = Ring::<4>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[sample(1)]);
        // A reservation whose producer has not published yet (suspended).
        ring.head.fetch_add(1, Relaxed);
        w.drain(&ring).unwrap();
        w.end(&ring, 99, 7, false).unwrap();
        let csv = csv(w);
        let end = rows(&csv).pop().unwrap();
        assert_eq!((&*end[3], &*end[1], &*end[8], &*end[9], &*end[10], &*end[13]), ("End", "99", "7", "2", "1", "28"));
    }

    #[test]
    fn stats_and_clock_rows_carry_what_the_pilot_needs() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[sample(1), sample(2)]);
        w.end(&ring, 99, 90, true).unwrap();
        assert_eq!(w.drains, 1);
        let csv = csv(w);
        let rows = rows(&csv);
        let stats = rows.iter().find(|r| r[3] == "Stats").unwrap();
        assert_eq!((&*stats[10], &*stats[13], &*stats[6], &*stats[5]), ("1", "2", "0", "0"));
        assert_eq!(stats[9].parse::<usize>().unwrap(), csv.find("18446744073709551615,99,1000000,Stats").unwrap());
        let clock = rows.iter().find(|r| r[3] == "Clock").unwrap();
        assert_eq!((&*clock[1], &*clock[9]), ("1000000", "1700000001000"));
        check(&csv);
    }

    #[test]
    fn spans_locks_and_zones_cost_nothing_when_off() {
        let head = REC.ring.head.load(Relaxed);
        let span = begin(Kind::Ecl);
        assert_eq!(span.start, 0);
        span.end_with(|| panic!("columns computed while off"));
        drop(begin(Kind::PsoMake));
        zone(|| panic!("disabled"));
        assert!(heap_ask().is_none());
        assert!(heap_taken(None, 1, 0).is_none());
        drop(measured(Site::EventUpload, 1, 4096, 3));
        drop(hook(Site::ObjectAddRef));
        lock_ask(LOCK_SUBMISSION, LOCK_SUBMIT);
        drop(hold(LOCK_PRESENTER, LOCK_PRESENT));
        assert!(!on());
        assert_eq!(REC.ring.head.load(Relaxed), head);
        assert_eq!(REC.active.load(Relaxed), 0);
    }

    #[test]
    fn disabled_recorder_has_no_ring_storage() {
        assert!(REC.ring.slots.get().is_none());
        assert!(size_of_val(&REC) < 1024);
    }

    #[test]
    fn site_ids_are_stable() {
        assert_eq!(site_id(""), 0x811c_9dc5);
        assert_eq!(site_id("a"), 0xe40c_292c);
    }

    // r4 review (reports/review-g23-phone-tail-r4.md) High 1: a 30 us DXGI
    // Present must stay an exact row, never a SUM, or path identity
    // depends on its duration.
    #[test]
    fn review5_repro_a_short_dxgi_present_is_an_exact_row() {
        let ring = Ring::<8>::new();
        let mut w = writer(50);
        feed(&ring, &mut w, &[begin_at(3, Kind::DxgiPresent, 100), end_at(3, Kind::DxgiPresent, 100, 130)]);
        w.end(&ring, 200, 190, true).unwrap();
        let csv = csv(w);
        let dxgi: Vec<_> = rows(&csv).into_iter().filter(|r| r[3] == "DxgiPresent").map(|r| (r[7].clone(), r[8].clone(), r[1].clone(), r[17].clone())).collect();
        assert_eq!(dxgi, [("-1".to_owned(), "100".to_owned(), "130".to_owned(), "2".to_owned())]);
    }

    // High 2: End's own fields are inside the check value: the CRC over the
    // whole file with End's CRC field written as 0.
    #[test]
    fn review5_repro_end_is_inside_the_checksum() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[sample(1)]);
        w.end(&ring, 99, 90, true).unwrap();
        let csv = csv(w);
        let start = csv.trim_end_matches('\n').rfind('\n').unwrap() + 1;
        let mut end: Vec<String> = csv[start..].trim_end().split(',').map(str::to_owned).collect();
        let said: u32 = end[5].parse().unwrap();
        end[5] = "0".into();
        let zeroed = format!("{}{}\n", &csv[..start], end.join(","));
        assert_eq!(said, crc32(zeroed.as_bytes()));
    }

    // Low: an exact two-event span is not folded.
    #[test]
    fn review5_repro_exact_pairs_are_not_counted_as_folded() {
        let ring = Ring::<8>::new();
        let mut w = writer(0);
        feed(&ring, &mut w, &[begin_at(3, Kind::PsoMake, 100), end_at(3, Kind::PsoMake, 100, 900)]);
        assert_eq!(w.exact_spans, 1);
    }

    /// A capture in progress: writer, started, admission open.
    fn armed<const N: usize>() -> Recorder<N, Vec<u8>> {
        let rec = Recorder::new();
        *rec.output.lock().unwrap() = Some(Box::new(writer(0)));
        assert!(rec.arm(|| {}));
        rec
    }

    /// The real stop with a second producer paused at `point` until after
    /// End is written. Returns the file and what the late producer's record
    /// returned once released.
    fn stopped_while_paused_at(point: u32) -> (String, u64) {
        let rec = armed::<16>();
        assert_ne!(record(&rec, || sample(1)), 0);
        rec.ring.gates.at.store(point, SeqCst);
        std::thread::scope(|s| {
            let producer = s.spawn(|| record(&rec, || sample(2)));
            while !rec.ring.gates.reached.load(SeqCst) {
                std::thread::yield_now();
            }
            // The stop's quiet wait times out (5 x 2 ms).
            let file = csv(finish(&rec, 5, 5, || {}).expect("End written"));
            rec.ring.gates.go.store(true, SeqCst);
            let late = producer.join().unwrap();
            // Nothing can repair or rewrite End after a late resume.
            assert!(finish(&rec, 5, 5, || {}).is_none());
            assert!(!tick(&rec));
            assert!(rec.output.lock().unwrap().is_none());
            (file, late)
        })
    }

    #[test]
    fn stop_with_a_producer_paused_before_the_recheck_is_incomplete() {
        let (file, late) = stopped_while_paused_at(BEFORE_RECHECK);
        assert_eq!(check(&file), (1, 1, 30));
        assert_eq!(late, 0, "the recheck saw the stop");
    }

    #[test]
    fn stop_with_a_producer_paused_before_its_reservation_is_incomplete() {
        let (file, late) = stopped_while_paused_at(BEFORE_RESERVE);
        assert_eq!(check(&file), (1, 1, 30));
        assert_ne!(late, 0, "admitted before the stop, pushed after End: never in the file");
    }

    #[test]
    fn stop_with_a_producer_paused_before_ready_is_incomplete() {
        let (file, late) = stopped_while_paused_at(BEFORE_READY);
        assert_eq!(check(&file), (2, 1, 28));
        assert_ne!(late, 0);
    }

    #[test]
    fn a_producer_released_during_the_stop_wait_leaves_it_quiet() {
        for (point, events) in [(BEFORE_RECHECK, 1), (BEFORE_RESERVE, 2), (BEFORE_READY, 2)] {
            let rec = armed::<16>();
            assert_ne!(record(&rec, || sample(1)), 0);
            rec.ring.gates.at.store(point, SeqCst);
            let file = std::thread::scope(|s| {
                let producer = s.spawn(|| record(&rec, || sample(2)));
                while !rec.ring.gates.reached.load(SeqCst) {
                    std::thread::yield_now();
                }
                let stopper = s.spawn(|| finish(&rec, 1000, 5, || {}));
                while rec.on.load(SeqCst) {
                    std::thread::yield_now();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                rec.ring.gates.go.store(true, SeqCst);
                producer.join().unwrap();
                csv(stopper.join().unwrap().expect("End written"))
            });
            assert_eq!(check(&file), (events, events, 31), "point {point}");
        }
    }

    #[test]
    fn a_writer_busy_past_the_wait_gets_no_end_ever() {
        let rec = armed::<16>();
        assert_ne!(record(&rec, || sample(1)), 0);
        let held = rec.output.lock().unwrap();
        let stopped = std::thread::scope(|s| s.spawn(|| finish(&rec, 5, 5, || {}).is_some()).join().unwrap());
        assert!(!stopped);
        drop(held);
        // A later tick drains; nothing writes End any more.
        assert!(!tick(&rec));
        assert!(finish(&rec, 5, 5, || {}).is_none());
        let w = rec.output.lock().unwrap().take().unwrap();
        let file = csv(*w);
        assert!(file.contains(",Submit,") && !file.contains(",End,"));
    }

    #[test]
    fn a_writer_busy_inside_the_wait_still_gets_end() {
        let rec = armed::<16>();
        assert_ne!(record(&rec, || sample(1)), 0);
        let file = std::thread::scope(|s| {
            let held = rec.output.lock().unwrap();
            rec.ring.gates.at.store(BUSY, SeqCst);
            let stopper = s.spawn(|| finish(&rec, 5, 1000, || {}));
            while !rec.ring.gates.reached.load(SeqCst) {
                std::thread::yield_now();
            }
            drop(held);
            rec.ring.gates.go.store(true, SeqCst);
            csv(stopper.join().unwrap().expect("End written"))
        });
        assert_eq!(check(&file), (1, 1, 31));
    }

    #[test]
    fn stop_before_or_during_arm_is_terminal() {
        let rec = Recorder::<8, Vec<u8>>::new();
        assert!(finish(&rec, 5, 5, || {}).is_none());
        assert!(!rec.arm(|| panic!("armed after stop")));
        let rec = Recorder::<8, Vec<u8>>::new();
        *rec.output.lock().unwrap() = Some(Box::new(writer(0)));
        rec.ring.gates.at.store(ARMING, SeqCst);
        std::thread::scope(|s| {
            let start = s.spawn(|| rec.arm(|| {}));
            while !rec.ring.gates.reached.load(SeqCst) {
                std::thread::yield_now();
            }
            assert!(rec.lifecycle.try_lock().is_err());
            let stop = s.spawn(|| finish(&rec, 5, 5, || {}));
            rec.ring.gates.go.store(true, SeqCst);
            assert!(start.join().unwrap());
            assert_eq!(check(&csv(stop.join().unwrap().unwrap())).2, 31);
        });
        assert!(!rec.on.load(SeqCst));
        assert_ne!(rec.closed.load(SeqCst), 0);
    }

    #[test]
    fn only_live_state_crosses_the_world_line() {
        let rec = Recorder::<64, Vec<u8>>::new();
        let mut hz = 0;
        // SAFETY: writable frequency.
        unsafe { QueryPerformanceFrequency(&mut hz) };
        let writer = Writer::new(Vec::new(), hz as u64, 0, 0).unwrap();
        *rec.output.lock().unwrap() = Some(Box::new(writer));
        rec.prepare_contexts();
        assert!(rec.arm(|| {}));
        let quit = record(&rec, || begin_at(0, Kind::TitleSleep, 0));
        record(&rec, || end_at(0, Kind::TitleSleep, quit, 0));
        let start = record(&rec, || begin_at(0, Kind::PsoMake, 0));
        record(&rec, || lock_at(Kind::LockAsk, 0, 0, LOCK_SUBMIT));
        record(&rec, || lock_at(Kind::LockTaken, 0, 0, LOCK_SUBMIT));
        rec.qualify(1001.4, 1.6);
        assert_eq!(rec.covered.load(Relaxed), 0);
        assert!(!tick(&rec));
        assert_eq!(rec.ring.head.load(Relaxed), 0);
        rec.qualify(1001.5, 2.4);
        let at = rec.covered.load(Relaxed);
        assert!(at >= start);
        rec.qualify(2000.0, 0.0);
        assert_eq!(at, rec.covered.load(Relaxed));
        record(&rec, || lock_at(Kind::LockFree, 0, 0, LOCK_SUBMIT));
        record(&rec, || end_at(0, Kind::PsoMake, start, 0));
        for present in 1..=2 {
            record(&rec, || Event { kind: Kind::Present, present, completed: u64::from(present - 1), queue: UNKNOWN, ..Event::default() });
        }
        assert!(!tick(&rec));
        let w = finish(&rec, 5, 5, || {}).unwrap();
        assert_eq!((w.window.target, w.window.qpc, w.window.compute), (3, at, 0));
        assert_eq!(w.window.graphics.max(w.window.completed), w.window.graphics);
        let file = csv(w);
        assert_eq!(check(&file), (7, 7, 31));
        assert!(!file.contains(",TitleSleep,"));
        let data = rows(&file);
        let span = data.iter().find(|r| r[3] == "PsoMake").unwrap();
        assert_eq!(span[8], start.to_string());
        assert_eq!(data.iter().find(|r| r[3] == "Present").unwrap()[13], "2");
        let path = std::env::temp_dir().join(format!("window-{}-{}.csv", std::process::id(), now()));
        std::fs::write(&path, file).unwrap();
        let status = std::process::Command::new("python").args(["-I", "-B", "../../tools/phonetail9.py", "--stats"])
            .arg(&path).status().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(status.success());
    }

    #[test]
    fn early_arm_does_not_spend_the_confirmed_play_budget() {
        let start = 10_000;
        let confirmed = start + 11_000;
        assert!(!expired(start, confirmed, 1000, start + 120_000));
        assert!(expired(start, confirmed, 1000, confirmed + 120_000));
        assert!(!expired(start, 0, 1000, start + 149_999));
        assert!(expired(start, 0, 1000, start + 150_000));
    }

    #[test]
    fn pre_roll_is_not_confirmation_and_a_miss_resets_the_pair() {
        let rec = Recorder::<4, Vec<u8>>::new();
        rec.qualify(1000.0, 0.0);
        let before = rec.covered.load(Relaxed);
        assert!(before > 0);
        rec.qualify(1000.0, 0.6);
        rec.qualify(1000.0, 0.0);
        assert_eq!(rec.confirmed.load(Relaxed), 0);
        rec.qualify(1000.0, 0.0);
        assert!(rec.confirmed.load(Relaxed) >= before);
        assert_eq!(rec.covered.load(Relaxed), before);
    }

    #[test]
    fn command_blocks_and_partial_tails_round_trip_with_two_threads() {
        let rec = Recorder::<4096, Vec<u8>>::new();
        rec.prepare_contexts();
        let mut hz = 0;
        // SAFETY: writable frequency.
        unsafe { QueryPerformanceFrequency(&mut hz) };
        let writer = Writer::new(Vec::new(), hz as u64, 0, 0).unwrap();
        *rec.output.lock().unwrap() = Some(Box::new(writer));
        assert!(rec.arm(|| {}));
        rec.qualify(1100.0, 0.0);
        rec.qualify(1100.0, 0.0);
        let meter = |frame: u32| {
            let mut values = [0; hooks::COUNTS];
            values[Count::RtBytes as usize] = 9_000_000_001;
            let token = rec.ring.blocks.get().unwrap().put(&values).unwrap();
            record(&rec, || Event {
                kind: Kind::Present, present: frame, completed: u64::from(frame - 1),
                fence: 993993, graphics: token, queue: UNKNOWN, ..Event::default()
            });
        };
        meter(12);
        let command = Site::ListDraw as u8;
        let worker = || {
            for _ in 0..8193 {
                hooks::edge(&rec, command);
                hooks::edge(&rec, command | 128);
            }
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                worker();
                hooks::edge(&rec, command); // still open at close
            });
            worker();
        });
        let start = record(&rec, || Event { target: Site::ReadFile as u64, ..begin_at(0, Kind::Hook, 0) });
        record(&rec, || Event { target: Site::ReadFile as u64, ..end_at(0, Kind::Hook, start, 0) });
        let upload = Site::MipUpload as u64;
        let begin = record(&rec, || Event { target: upload, graphics: 103, ..begin_at(0, Kind::Hook, 0) });
        record(&rec, || Event { target: upload, graphics: 103, completed: 5000000000, lists: 4,
            ..end_at(0, Kind::Hook, begin, 0) });
        let ask = now();
        record(&rec, || Event { kind: Kind::HeapLock, queue: UNKNOWN, fence: ask, completed: ask,
            graphics: 1234, ..Event::default() });
        meter(13);
        assert!(!tick(&rec));
        let w = finish(&rec, 5, 5, || {}).unwrap();
        let file = csv(w);
        assert_eq!(check(&file).2, 31);
        assert!(file.contains("9000000001"));
        assert!(file.contains(",Hook,"));
        let data = rows(&file);
        let edges: usize = data.iter().filter(|r| r[3] == "Commands").map(|r| r[13].parse::<usize>().unwrap()).sum();
        assert_eq!(edges, 8193 * 4 + 1);
        assert_eq!(data.iter().filter(|r| r[3] == "ThreadEnd").count(), 2);
        let path = std::env::temp_dir().join(format!("commands-{}-{}.csv", std::process::id(), now()));
        std::fs::write(&path, file).unwrap();
        let output = std::process::Command::new("python").args(["-I", "-B", "../../tools/phonetail9.py"])
            .arg(&path).args(["--min-ms", "0", "--min-segment-ms", "100"]).output().unwrap();
        std::fs::remove_file(path).unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{out}\n{}", String::from_utf8_lossy(&output.stderr));
        assert!(out.contains("capture=13 engine=12") && out.contains("open command spans=1"), "{out}");
        assert!(out.contains("1=DescriptorIncrementSize") && out.contains("70=ObjectAddRef"), "{out}");
        assert!(out.contains("bytes=5000000000") && out.contains("drain n=1"), "{out}");
        assert!(out.contains("hook ListDraw") && out.contains("993993"), "{out}");
    }

    #[test]
    fn command_block_reuse_waits_for_the_consumer_or_fails_closed() {
        let blocks = hooks::Blocks::new();
        let mut first = None;
        for i in 0..16384 {
            let token = blocks.put(&[i]).unwrap();
            first.get_or_insert(token);
        }
        assert!(blocks.put(&[88]).is_none());
        // SAFETY: this test is the sole owner of the first token.
        assert_eq!(unsafe { blocks.take(first.unwrap()) }[0], 0);
    }


    #[test]
    fn no_world_line_cannot_finish_clean() {
        let rec = armed::<8>();
        rec.prepare_contexts();
        record(&rec, || sample(1));
        assert_eq!(check(&csv(finish(&rec, 5, 5, || {}).unwrap())), (0, 0, 15));
    }

    #[test]
    fn warm_state_exhaustion_counts_as_loss() {
        let rec = armed::<8>();
        rec.prepare_contexts();
        for _ in 0..=DEPTH {
            record(&rec, || begin_at(0, Kind::Ecl, 0));
        }
        assert_eq!(rec.ring.dropped.load(Relaxed), 1);
        rec.qualify(1000.0, 0.0);
        let w = finish(&rec, 5, 5, || {}).unwrap();
        assert_eq!(w.dropped, 1);
        assert_eq!(rows(&csv(w)).last().unwrap()[13], "27");
    }

    #[test]
    fn the_row_cap_closes_admission_and_end_says_so() {
        let rec = armed::<16>();
        rec.output.lock().unwrap().as_mut().unwrap().rows = MAX_ROWS - 1;
        for n in 1..=3 {
            assert_ne!(record(&rec, || sample(n)), 0);
        }
        assert!(tick(&rec), "the cap stops the timer");
        assert!(!rec.on.load(SeqCst));
        assert_eq!(record(&rec, || panic!("admission closed at the cap")), 0);
        let closed = rec.closed.load(SeqCst);
        let file = csv(finish(&rec, 5, 5, || {}).expect("End written"));
        let end = rows(&file).pop().unwrap();
        assert_eq!((&*end[3], &*end[12], &*end[13]), ("End", "2", "23"));
        assert_eq!(end[8].parse::<u64>().unwrap(), closed);
        assert!(closed <= end[1].parse::<u64>().unwrap());
    }

    #[test]
    fn the_backlog_is_sampled_inside_and_after_each_drain_and_io_is_timed() {
        let ring = Ring::<8192>::new();
        let mut w = writer(0);
        for n in 0..5000 {
            assert!(ring.push(sample(n)));
        }
        w.drain(&ring).unwrap();
        // Entry, one inside (event 4096), exit.
        assert_eq!((w.samples, w.high_water), (3, 5000));
        w.end(&ring, u64::MAX / 2, 1, true).unwrap();
        assert!(w.io().1 >= w.io().0);
    }

    // Measure the actual CSV formatting, including realistic QPC and sequence
    // widths, with no disk traffic by default. Optional full-size offline input.
    #[test]
    fn exact_volume() {
        let path = std::env::var_os("VICITY_PHONETAIL8_VOLUME");
        let frames = if path.is_some() { 5400 } else { 120 };
        let out: Box<dyn Write> = match path {
            Some(p) => Box::new(std::fs::File::create(p).unwrap()),
            None => Box::new(io::sink()),
        };
        let start = 1_234_567_890_000;
        let unix = 1_700_000_000_000;
        let stop = start + frames * 185185 + 100;
        let ring = Ring::<2048>::new();
        let mut w = Writer::with_anchor(out, 10_000_000, 0, 50, start, unix,
            Some((stop, unix + (stop - start) / 10000))).unwrap();
        let tid = 12344;
        w.window.lists = tid;
        let meter = |qpc, frame| Event { kind: Kind::Present, tid, qpc, present: frame, completed: u64::from(frame - 1), queue: UNKNOWN,
            lists: if frame == 1 { 0 } else { 45 * 29 + 4 }, ..Event::default() };
        assert!(ring.push(meter(start, 1)));
        for f in 0..frames {
            let at = start + f * 185185;
            let push = |mut e: Event| {
                e.present = f as u32 + 1;
                assert!(ring.push(e));
            };
            for i in 0..45 {
                let t = at + i * 3900;
                for place in 0..22 {
                    push(zone_at(tid, t + place * 160, place as u8));
                    if place == 0 {
                        push(lock_at(Kind::LockAsk, tid, t + 10, LOCK_SUBMIT));
                        push(lock_at(Kind::LockTaken, tid, t + 20, LOCK_SUBMIT));
                    }
                    if place == 14 {
                        push(begin_at(tid, Kind::Ecl, t + 2250));
                        push(Event { target: 2233445566, lists: 1, ..end_at(tid, Kind::Ecl, t + 2250, t + 2390) });
                    }
                }
                let target = 100000 + f * 45 + i;
                push(Event { kind: Kind::Submit, qpc: t + 3500, tid, target, lists: 1, ..Event::default() });
                push(Event { kind: Kind::Flight, qpc: t + 3550, tid, target, ..Event::default() });
                push(lock_at(Kind::LockFree, tid, t + 3600, LOCK_SUBMIT));
            }
            push(zone_at(tid, at + 176000, 22));
            push(begin_at(tid, Kind::DxgiPresent, at + 177000));
            push(end_at(tid, Kind::DxgiPresent, at + 177000, at + 184000));
            assert!(ring.push(meter(at + 185185, f as u32 + 2)));
            w.drain(&ring).unwrap();
        }
        w.end(&ring, stop, stop - 1, true).unwrap();
        assert_eq!(w.rows, frames * 1263 + 7);
        assert!(!w.capped);
        println!("volume: {frames} frames {} rows {} bytes, {:.2} rows {:.2} bytes/frame",
            w.rows, w.out.bytes, w.rows as f64 / frames as f64, w.out.bytes as f64 / frames as f64);
    }

    // Supply meter telemetry for synthetic event streams that bypass record().
    fn meter_counts(events: &mut [Event], presenter: u32) {
        let mut calls = 0;
        for e in events.iter_mut().filter(|e| e.tid == presenter) {
            if e.kind == Kind::Present {
                e.lists = calls;
                calls = 0;
            }
            calls += 1;
        }
    }

    // Fixed historical counterexamples followed by pseudo-random multi-thread
    // streams. Different drain boundaries for each fold setting.
    #[test]
    fn fold_invariant_through_reader() {
        use Kind::*;
        let dir = std::env::temp_dir().join(format!("phonetail9-{}-{}", std::process::id(), now()));
        std::fs::create_dir(&dir).unwrap();
        let mut seed = 0x6acd_5112_u32;
        let mut random = |bound| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            u64::from(seed) % bound
        };
        for case in 0..12 {
            let mut ev = Vec::new();
            let controls = if case == 1 { 3 } else { 5 };
            let mut t = 1000;
            let meter = |qpc, present| Event { kind: Present, tid: 100, qpc, present, completed: u64::from(present - 1), queue: UNKNOWN, ..Event::default() };
            ev.push(meter(t, 1));
            ev.push(zone_at(100, t, 14));
            for i in 0..=controls {
                let hitch = i == controls;
                let end = t + if hitch { 100000 } else { 20000 };
                let mut span = |tid, k, at, n| {
                    ev.push(begin_at(tid, k, at));
                    ev.push(end_at(tid, k, at, at + n));
                };
                let dxgi = if case == 1 && i < 2 { 30 } else { 100 };
                span(100, DxgiPresent, end - 200, dxgi);
                match case {
                    0 if hitch => {
                        for at in [t + 500, t + 12000] {
                            ev.push(lock_at(LockAsk, 300, at, LOCK_SUBMIT));
                            ev.push(lock_at(LockTaken, 300, at + 1, LOCK_SUBMIT));
                            ev.push(lock_at(LockFree, 300, at + 31, LOCK_SUBMIT));
                        }
                        ev.push(lock_at(LockAsk, 100, t + 1000, LOCK_SUBMIT));
                        ev.push(lock_at(LockTaken, 100, t + 11000, LOCK_SUBMIT));
                        ev.push(lock_at(LockFree, 100, t + 11100, LOCK_SUBMIT));
                    }
                    0 => (),
                    1 => if i != 2 { span(100, PsoMake, t + 10, if hitch { 48000 } else { 12000 }); },
                    2 | 3 => {
                        let mut at = t + 1;
                        for j in 0..45 {
                            let n = if !hitch { if case == 2 { 49 } else { 51 } } else if j == 0 { 36600 } else { 100 };
                            ev.push(Event { kind: Submit, tid: 100, qpc: at, ..Event::default() });
                            ev.push(begin_at(100, Ecl, at));
                            ev.push(end_at(100, Ecl, at, at + n));
                            at += n + 5;
                        }
                        // Split the remainder across places so Ecl is the largest delta.
                        for j in 1..=4 {
                            ev.push(zone_at(100, at + (end - at) * j / 5, j as u8));
                        }
                        ev.push(zone_at(100, end - 1, 14));
                    }
                    _ => {
                        for tid in [100, 200, 300] {
                            for j in 0..14 {
                                let at = t + 40 + j * 1100 + random(100);
                                ev.push(zone_at(tid, at, random(26) as u8));
                                ev.push(begin_at(tid, PsoMiss, at));
                                let kind = [TitleSleep, Ecl, PsoMake, ListClose, HeapPass][random(5) as usize];
                                ev.push(begin_at(tid, kind, at + 1));
                                ev.push(end_at(tid, kind, at + 1, at + 1 + random(700)));
                                ev.push(end_at(tid, PsoMiss, at, at + 800));
                            }
                        }
                        // A delayed wait group around a contended acquisition,
                        // plus a worker span crossing the meter.
                        let free = t + 15400 + random(380);
                        ev.push(lock_at(LockAsk, 300, t + 15300, LOCK_SETTLE));
                        ev.push(lock_at(LockTaken, 300, t + 15301, LOCK_SETTLE));
                        ev.push(Event { tid: 100, qpc: t + 15310, why: 4, ..wait(SubmissionWait) });
                        ev.push(lock_at(LockAsk, 100, t + 15320, LOCK_SETTLE));
                        ev.push(lock_at(LockFree, 300, free, LOCK_SETTLE));
                        ev.push(lock_at(LockTaken, 100, free + 1, LOCK_SETTLE));
                        ev.push(Event { tid: 100, qpc: free + 2, why: 4, ..wait(SubmittedLock) });
                        ev.push(lock_at(LockFree, 100, free + 6, LOCK_SETTLE));
                        ev.push(begin_at(200, ListOpen, end - 20));
                        ev.push(end_at(200, ListOpen, end - 20, end + 20));
                        if hitch {
                            ev.push(begin_at(100, PsoMake, t + 16000));
                            ev.push(end_at(100, PsoMake, t + 16000, t + 40000 + random(50000)));
                        }
                    }
                }
                if case == 1 {
                    ev.push(zone_at(100, end - if hitch { 25000 } else { 4000 }, 3));
                    ev.push(zone_at(100, end - 1, 14));
                }
                t = end;
                ev.push(meter(t, i + 2));
            }
            ev.push(zone_at(100, t + 30, OUTSIDE));
            ev.sort_by_key(|e| e.qpc);
            let mut frame = 0;
            for e in &mut ev {
                if e.kind == Present { frame = e.present; } else { e.present = frame; }
            }
            meter_counts(&mut ev, 100);
            for fold in [0, 50, 500] {
                let mut w = writer(fold);
                w.window.lists = 100;
                let ring = Ring::<256>::new();
                for chunk in ev.chunks(1 + random(250) as usize) {
                    feed(&ring, &mut w, chunk);
                }
                w.end(&ring, t + 100, t + 99, true).unwrap();
                std::fs::write(dir.join(format!("{case}-{fold}.csv")), w.into_inner()).unwrap();
            }
        }
        let status = std::process::Command::new("python").args(["-I", "-B", "../../tools/test_phonetail9.py", "--property"])
            .arg(&dir).status().unwrap();
        for case in 0..12 {
            for fold in [0, 50, 500] {
                std::fs::remove_file(dir.join(format!("{case}-{fold}.csv"))).unwrap();
            }
        }
        std::fs::remove_dir(dir).unwrap();
        assert!(status.success());
    }

    /// Save a small synthetic capture with VICITY_PHONETAIL8_FIXTURE=<path>.
    #[test]
    fn writer_fixture_for_the_reader() {
        const T: u32 = 100;
        const H: u32 = 200;
        let mut ev: Vec<Event> = vec![];
        let present = |at: u64, frame: u32| Event { kind: Kind::Present, queue: UNKNOWN, tid: T, qpc: at, present: frame, completed: u64::from(frame - 1), ..Event::default() };
        // Zones of T: outside, Present around each meter.
        let mut zones = vec![(900, OUTSIDE)];
        for at in [1000u64, 21000, 41000, 61000, 161000, 181000] {
            zones.push((at - 50, 22));
            zones.push((at + 50, OUTSIDE));
        }
        // Long frame 61000..161000: a 10 ms Lock wait with H holding 9.8 ms of it.
        zones.push((91000, 0));
        zones.push((101250, 1));
        zones.push((101260, 6));   // 10 us Plan
        zones.push((101280, 14));  // 20 us Steps
        zones.push((101300, OUTSIDE));  // 20 us Execute
        zones.sort();
        for &(at, place) in &zones {
            ev.push(zone_at(T, at, place));
        }
        for (at, frame) in [(1000u64, 1u32), (21000, 2), (41000, 3), (61000, 4), (161000, 5), (181000, 6)] {
            ev.push(present(at, frame));
        }
        ev.push(lock_at(Kind::LockAsk, H, 90000, LOCK_SETTLE));
        ev.push(lock_at(Kind::LockTaken, H, 90010, LOCK_SETTLE));
        ev.push(lock_at(Kind::LockFree, H, 101000, LOCK_SETTLE));
        ev.push(lock_at(Kind::LockAsk, T, 91200, LOCK_SUBMIT));
        ev.push(lock_at(Kind::LockTaken, T, 101200, LOCK_SUBMIT));
        ev.push(lock_at(Kind::LockFree, T, 101240, LOCK_SUBMIT));
        // A PSO miss with a make inside it.
        ev.push(begin_at(T, Kind::PsoMiss, 110000));
        ev.push(begin_at(T, Kind::PsoMake, 112000));
        ev.push(end_at(T, Kind::PsoMake, 112000, 128000));
        ev.push(Event { target: 3, lists: 1, ..end_at(T, Kind::PsoMiss, 110000, 130000) });
        // A Sleep loop: 100 calls, 5 us inside, 45 us between.
        for i in 0..100 {
            let start = 135000 + i * 50;
            ev.push(begin_at(T, Kind::TitleSleep, start));
            ev.push(Event { target: 0x25a, ..end_at(T, Kind::TitleSleep, start, start + 5) });
        }
        // Short list closes for frame 4.
        for start in [150000u64, 150100] {
            ev.push(Event { present: 4, ..begin_at(T, Kind::ListClose, start) });
            ev.push(Event { present: 4, ..end_at(T, Kind::ListClose, start, start + 10) });
        }
        // The DXGI Present.
        ev.push(begin_at(T, Kind::DxgiPresent, 159000));
        ev.push(end_at(T, Kind::DxgiPresent, 159000, 160900));
        // A make on a worker that is still running at the stop.
        ev.push(begin_at(300, Kind::PsoMake, 170000));
        ev.push(zone_at(300, 169000, OUTSIDE));
        // Present stamps the frame number on later events of the thread.
        ev.sort_by_key(|e| e.qpc);
        let mut frame = 0;
        for e in &mut ev {
            if e.kind == Kind::Present {
                frame = e.present;
            } else if e.present == 0 {
                e.present = frame;
            }
        }
        let ring = Ring::<64>::new();
        let mut w = writer(50);
        meter_counts(&mut ev, T);
        w.window.lists = T;
        feed(&ring, &mut w, &ev);
        w.end(&ring, 190000, 189000, true).unwrap();
        let csv = csv(w);
        assert_eq!(check(&csv).2, 31);
        if let Some(path) = std::env::var_os("VICITY_PHONETAIL8_FIXTURE") {
            std::fs::write(path, &csv).unwrap();
        }
    }
}
