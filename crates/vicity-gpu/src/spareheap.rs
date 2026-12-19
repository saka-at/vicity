//! A heap of placed buffers (`crate::heaps`) made ahead of need, off the
//! recording threads: `VICITY_SPARE_HEAP=1` (off unless set).
//!
//! A take of `crate::heaps` that finds no room in its kind's heaps makes a
//! heap of 128 MiB on the thread that takes, often a recording thread: a
//! driver call of 2.8 to 4.8 ms on an RX 9070 XT, about 30 ms in three
//! frames over 50 ms of one phone-route capture (`reports\g23-phone-tail-r8-
//! analysis.md`, lead 1; one launch, a lead, not a proof). Here a thread of
//! its own keeps at most one such heap per kind made ahead, and the take
//! that would make one takes it instead ([`hand_over`]); the thread then
//! makes the next.
//!
//! **The same heap.** A spare is made by `crate::heaps::make_ahead`, with
//! the very description (`heaps::desc`: size, heap properties, alignment,
//! flags) and set-up (`heaps::set_up`: the memory account, the residency
//! priority, the name) of a heap made when due; it is new and made zeroed as
//! that one is, nothing was placed in it, and it is installed in the pools
//! by the same code (`heaps::take`). Nothing downstream can tell the two
//! apart: no picture can change.
//!
//! **When one is made.** A spare is asked for where a take leaves under half
//! a heap free in its kind's heaps ([`room_low`]), where a heap was made when
//! due ([`due`]) and where a spare was handed over (the refill). It is let go
//! once its kind had no take for [`IDLE_MS`] ([`cut`] counts them), or had a
//! heap and a half free ([`AMPLE`]) at every look for [`IDLE_MS`] in a row.
//!
//! **Never a refusal main would not have.** A spare holds memory a take may
//! need. Where a heap made when due cannot be made, [`due`] first takes the
//! spares back ([`Spares::reclaim`]): it waits for a spare being made or let
//! go, takes its own kind's spare if there is one (then no creation at all),
//! else lets every spare go, stops spares for the rest of the run, and tries
//! the creation once more. Only that second failure leaves the kind refused,
//! as the first one does without spares; and not even that where a spare was
//! still being made or let go when the wait ran out ([`Due::NotNow`]: its
//! memory may still come back, so this take has none and the kind's next one
//! tries again). A spare is taken back only for the host's device while it
//! is not removed; else it is let go with the others.
//!
//! **Memory.** At most one spare per kind: 128 MiB of the card's memory and
//! 3 × 128 MiB of the PC's at the very most, counted in `crate::hostmem` as
//! free bytes of heaps of pieces from when it is made. It fails closed
//! ([`card`], [`ram`]): no spare is made for the card, and one held is let
//! go, while the card's last look (`crate::cardmem::stamp`, read lock-free)
//! is missing, has no figures, or asked the system more than [`STALE_MS`] ago
//! by its own time; none is made while its room under the layer's target is
//! under a heap plus [`MARGIN`], or while what grew since it asked (heaps of
//! placed buffers made on the card, the streamed textures' heaps) leaves less
//! (then it waits for the next look); one held is let go under
//! [`LET_GO_ROOM`] left. For the PC's memory: none made unless the free physical
//! memory is read and at least [`RAM_FLOOR`] plus a heap; one held is let go
//! when it is unread or under [`RAM_FLOOR`]. Memory too short to make one
//! makes the kind deaf to low-room asks for [`QUIET_MS`]. A spare is let go on
//! device removal (the thread stops) and with the process: the engine has no
//! shutdown of its own, and the pools' heaps go with the process too.
//!
//! **Events.** Each heap made when due (and each failed try of one), each
//! hand-over, each spare taken back, made or let go is noted in a ring of
//! atomics ([`note`]: no lock, no allocation, no log on the noting thread),
//! and said one INFO line each by the host's sweep once a second
//! ([`say_events`]), with the frame, the kind, the time it took and the
//! wall-clock time it happened, where `VICITY_SPARE_HEAP` is set at all (`0`
//! too, for the lab's off arm) or the build has diagnostics. A writer never
//! overwrites a later event or one being written (it drops its own,
//! counted); events lost are said as a count; those left at process exit
//! are said then ([`last_events`]).
//!
//! **Locks.** [`Spares::ahead`] is a leaf: nothing is taken or called under
//! it but its condition variables' waits (which let it go) and the clock.
//! `crate::heaps::take` calls [`hand_over`] and [`due`] with `POOLS` let go
//! and [`room_low`] / [`cut`] after letting it go, so `POOLS` and the spares'
//! lock are never held together, in either order. A take may run under its
//! caller's locks (`crate::sparse`'s registry, ray tracing's): [`hand_over`]
//! only tries the lock (busy: the heap is made when due); asks are atomics
//! and a wake. Only a creation that failed waits here ([`Spares::reclaim`]),
//! for at most [`RECLAIM_BOUND`], on the spares' thread making or releasing a
//! heap with no lock held (or another failed take releasing what it took
//! back). The thread takes no lock of `crate::heaps`' but `POOLS` with
//! `try_lock` (busy: it looks again next poll), holding the spares' lock then
//! neither; it reads the streamed textures' heaps' bytes (the allocator's own
//! lock, a leaf) holding no lock.
//!
//! **Suspended threads.** The loader's code writes suspend every thread
//! (`vicity-loader` `freeze.rs`); the writing thread never calls into this
//! module. A thread suspended in a creation here finishes it once resumed, as
//! a recording thread suspended in its own `CreateHeap` does; one suspended
//! holding the lock (held for a few instructions) makes a take that tries it
//! make its heap itself.

use std::sync::atomic::Ordering::{self, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, fence};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, Once, TryLockError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Heap};
use windows::core::Interface;

use crate::cardmem::Stamp;
use crate::heaps::{HEAP, Kind};

/// The kinds of `crate::heaps`, by their number.
const KINDS: [Kind; 4] = [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared];
const KIND_NAMES: [&str; 4] = ["card", "upload", "read-back", "shared"];

/// How long a kind with a spare may go with no take, or with [`AMPLE`] room at
/// every look, before its spare is let go.
const IDLE_MS: u64 = 60_000;
/// Free bytes in a kind's heaps past which it is in no need of a spare.
const AMPLE: u64 = HEAP + HEAP / 2;
/// How long memory too short for a spare makes a kind deaf to low-room asks.
const QUIET_MS: u64 = 5_000;
/// The card's room under the target a spare is made with past its own heap:
/// what the rest of the engine may take before the next look.
const MARGIN: u64 = 512 << 20;
/// The card's room under the target under which a spare held is let go.
const LET_GO_ROOM: u64 = 256 << 20;
/// A look at the card older than this (by the thread's clock: since its
/// count was first seen) is no look.
const STALE_MS: u64 = 2_000;
/// The PC's free physical memory under which no spare of the PC's memory is
/// kept (the moderate line of `crate::host::ram_idle_ms`).
const RAM_FLOOR: u64 = 4 << 30;
/// How often the thread looks at memory, room and takes, and at most how long
/// it sleeps (a wake lost to a race costs no more).
const POLL: Duration = Duration::from_millis(250);
/// How often it looks while a spare is wanted but waits for a look at the
/// card that counts the heaps made since the last one ([`Tight::not_yet`]):
/// about a frame, as `crate::cardmem` looks once a frame (50 ms where none
/// begins).
const DEFER_POLL: Duration = Duration::from_millis(50);
/// Heaps not made in a row before the thread stops making them, and the
/// pause between tries (as `crate::copyheaps`).
const RETRIES: u32 = 3;
const PAUSE: Duration = Duration::from_millis(500);
/// The longest a failed creation waits for a spare being made or let go.
const RECLAIM_BOUND: Duration = Duration::from_secs(2);

/// Whether spares are made: `VICITY_SPARE_HEAP` set to `1`, `on`, `true` or
/// `yes` (off unless set, so a lab compares the same build both ways).
pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| switch_of(std::env::var("VICITY_SPARE_HEAP").ok().as_deref()));
    *ON
}

fn switch_of(set: Option<&str>) -> bool {
    set.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Whether events are noted and said: `VICITY_SPARE_HEAP` set to anything
/// (the lab's off arm sets `0`), or a build with diagnostics.
fn events_on() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| cfg!(feature = "diagnostics") || std::env::var_os("VICITY_SPARE_HEAP").is_some());
    *ON
}

/// Why a spare is let go unused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Its kind had no take, or [`AMPLE`] room, for [`IDLE_MS`].
    Idle,
    /// Memory short or unread ([`Tight::let_go`]).
    Memory,
    /// Made where one was already held, or after the spares stopped.
    Extra,
    /// The device is removed, heaps could not be made, or a creation failed
    /// and the spares were taken back.
    Stopped,
}

/// One kind's spare and what is asked of it.
#[derive(Debug)]
struct Slot<H> {
    held: Option<H>,
    /// One is asked for.
    wanted: bool,
    /// One is being made, with the lock let go.
    making: bool,
    /// Low-room asks do nothing before this time (memory was too short).
    quiet_until: u64,
    /// The kind's takes as last seen ([`cut`]), and when that count last moved
    /// (or a spare was made).
    cuts_seen: u64,
    cuts_at: u64,
    /// Since when every look found [`AMPLE`] room, while a spare is held.
    ample_since: Option<u64>,
}

impl<H> Slot<H> {
    const fn new() -> Self {
        Slot { held: None, wanted: false, making: false, quiet_until: 0, cuts_seen: 0, cuts_at: 0, ample_since: None }
    }
}

/// Memory as it stands for a kind, at the thread's last look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tight {
    /// Make no spare: a spare wanted is dropped and the kind is quiet for
    /// [`QUIET_MS`].
    no_make: bool,
    /// Make none yet, but keep it wanted and look again after
    /// [`DEFER_POLL`]: the last look had room, but heaps made since it
    /// (which it may not count) leave too little.
    not_yet: bool,
    /// Let a spare held go.
    let_go: bool,
}

/// No reading, or one that cannot be trusted: nothing made, nothing kept.
const CLOSED: Tight = Tight { no_make: true, not_yet: true, let_go: true };

/// The spares and what is asked of them: the hand-over's state, with no
/// device in it (tested with plain numbers for heaps).
#[derive(Debug)]
struct Ahead<H> {
    slots: [Slot<H>; 4],
    /// Nothing more is made or handed over (the device is removed, heaps
    /// could not be made, or a creation failed and the spares were taken back).
    stopped: bool,
    /// A failed creation waits for the spares being made or let go: nothing
    /// new is made meanwhile.
    draining: bool,
    /// Spares out of their slots and not yet released by whoever took them out
    /// to let go: memory still held.
    letting_go: u32,
}

/// What the thread does next ([`Ahead::next`], [`Spares::step`]).
#[derive(Debug, PartialEq)]
enum Job<H> {
    /// Nothing: it slept until woken or the poll was up.
    Wait,
    /// Make a spare of this kind, with the lock let go.
    Make(usize),
    /// Let these spares go, with the lock let go, then [`Spares::released`].
    LetGo(Vec<(usize, H, Why)>),
    /// The device is removed: let these go ([`Spares::released`]) and end.
    Stop(Vec<(usize, H)>),
    /// The spares stopped: end.
    Exit,
}

impl<H> Ahead<H> {
    const fn new() -> Self {
        Ahead { slots: [Slot::new(), Slot::new(), Slot::new(), Slot::new()], stopped: false, draining: false, letting_go: 0 }
    }

    /// A spare of `kind` asked for at `now`: on low room (`demand` false) or
    /// by a heap made when due (`demand` true, which ends a quiet). `true`
    /// where it is newly wanted.
    fn ask(&mut self, kind: usize, demand: bool, now: u64) -> bool {
        if self.stopped || self.draining {
            return false;
        }
        let s = &mut self.slots[kind];
        if demand {
            s.quiet_until = 0;
        }
        if s.held.is_some() || s.making || s.wanted || now < s.quiet_until {
            return false;
        }
        s.wanted = true;
        true
    }

    /// The take that would make a heap of `kind` takes the spare, if one is
    /// held; the next is wanted at once (the refill).
    fn hand(&mut self, kind: usize) -> Option<H> {
        if self.stopped {
            return None;
        }
        let draining = self.draining;
        let s = &mut self.slots[kind];
        let heap = s.held.take()?;
        s.ample_since = None;
        s.wanted = !draining;
        s.quiet_until = 0;
        Some(heap)
    }

    /// The next job at `now`, with memory as `tight` says, each kind's room as
    /// `ample` says (`Some(true)`: [`AMPLE`] free, `Some(false)`: short,
    /// `None`: not known this time) and its takes so far `cuts`: first the
    /// spares to let go (memory, which makes the kind quiet; or idle), then a
    /// spare wanted (dropped, and the kind quiet, where memory is short; kept
    /// wanted where it is [`Tight::not_yet`]), else wait.
    fn next(&mut self, now: u64, tight: [Tight; 4], ample: [Option<bool>; 4], cuts: [u64; 4]) -> Job<H> {
        if self.stopped {
            return Job::Exit;
        }
        if self.draining {
            return Job::Wait;
        }
        let mut gone = Vec::new();
        for (kind, s) in self.slots.iter_mut().enumerate() {
            if cuts[kind] != s.cuts_seen {
                s.cuts_seen = cuts[kind];
                s.cuts_at = s.cuts_at.max(now);
            }
            if s.held.is_none() {
                continue;
            }
            match ample[kind] {
                Some(true) => {
                    s.ample_since.get_or_insert(now);
                }
                Some(false) => s.ample_since = None,
                None => {}
            }
            let why = if tight[kind].let_go {
                s.quiet_until = now.saturating_add(QUIET_MS);
                Why::Memory
            } else if now.saturating_sub(s.cuts_at) >= IDLE_MS
                || s.ample_since.is_some_and(|since| now.saturating_sub(since) >= IDLE_MS)
            {
                Why::Idle
            } else {
                continue;
            };
            if let Some(heap) = s.held.take() {
                s.ample_since = None;
                gone.push((kind, heap, why));
            }
        }
        if !gone.is_empty() {
            self.letting_go += gone.len() as u32;
            return Job::LetGo(gone);
        }
        for (kind, s) in self.slots.iter_mut().enumerate() {
            if !s.wanted || s.making || s.held.is_some() {
                continue;
            }
            if tight[kind].no_make {
                s.wanted = false;
                s.quiet_until = now.saturating_add(QUIET_MS);
                continue;
            }
            if tight[kind].not_yet {
                // Still wanted: looked at again at the next look of the card ([`Spares::step`]).
                continue;
            }
            s.wanted = false;
            s.making = true;
            return Job::Make(kind);
        }
        Job::Wait
    }

    /// A spare of `kind` made at `now`: held (its kind's idle minute starting
    /// afresh), unless the spares stopped or one is held already (then given
    /// back to be let go, counted in [`Ahead::letting_go`]).
    fn made(&mut self, kind: usize, heap: H, now: u64) -> Option<H> {
        let stopped = self.stopped;
        let s = &mut self.slots[kind];
        s.making = false;
        if stopped || s.held.is_some() {
            self.letting_go += 1;
            return Some(heap);
        }
        s.held = Some(heap);
        s.cuts_at = s.cuts_at.max(now);
        s.ample_since = None;
        None
    }

    /// A spare of `kind` not made.
    fn failed(&mut self, kind: usize) {
        self.slots[kind].making = false;
    }

    /// Nothing more is made or handed over: the spares held, to let go
    /// (counted in [`Ahead::letting_go`]).
    fn stop(&mut self) -> Vec<(usize, H)> {
        self.stopped = true;
        self.draining = false;
        let mut gone = Vec::new();
        for (kind, s) in self.slots.iter_mut().enumerate() {
            s.wanted = false;
            if let Some(heap) = s.held.take() {
                gone.push((kind, heap));
            }
        }
        self.letting_go += gone.len() as u32;
        gone
    }

    /// Whether a spare is being made or let go somewhere with the lock let go.
    fn in_flight(&self) -> bool {
        self.letting_go > 0 || self.slots.iter().any(|s| s.making)
    }

    /// Whether a spare is wanted and waits ([`Tight::not_yet`], or a drain).
    fn waiting(&self) -> bool {
        self.slots.iter().any(|s| s.wanted && !s.making && s.held.is_none())
    }

    /// The kinds that hold a spare (bit `1 << kind`).
    fn held_mask(&self) -> u32 {
        self.slots.iter().enumerate().filter(|(_, s)| s.held.is_some()).fold(0, |m, (k, _)| m | 1 << k)
    }

    /// The kinds a low-room ask does nothing for at `now`: stopped or
    /// draining, or held, being made, wanted or quiet (bit `1 << kind`).
    fn deaf_mask(&self, now: u64) -> u32 {
        if self.stopped || self.draining {
            return 0b1111;
        }
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.held.is_some() || s.making || s.wanted || now < s.quiet_until)
            .fold(0, |m, (k, _)| m | 1 << k)
    }
}

/// What a failed creation took back ([`Spares::reclaim`]). Every heap in it
/// is counted in [`Ahead::letting_go`] until [`Spares::released`].
struct Reclaim<H> {
    /// The spare of the take's own kind: installed instead of a creation
    /// (or let go where the device is no longer usable).
    mine: Option<H>,
    /// The other spares: to let go before the creation is tried again.
    others: Vec<(usize, H)>,
    /// A spare was still being made or let go elsewhere when the wait ran
    /// out: its memory may come back later, so a failure now is no proof
    /// that there is none ([`Due::NotNow`]).
    unsettled: bool,
}

/// What a take that found no room and no spare gets ([`due_with`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Due<H> {
    /// A heap: made here (`true`: it needs `crate::heaps::set_up`) or this
    /// kind's spare taken back (`false`: set up when made).
    Heap(H, bool),
    /// None, and none can be had: the kind is refused for good, as main
    /// refuses it after one failed creation.
    Refused,
    /// None for this take, but a spare was still being made or let go
    /// elsewhere ([`RECLAIM_BOUND`] ran out): its memory may come back, so
    /// the kind is not refused and its next take tries again.
    NotNow,
}

/// The spares, their lock and the asks to their thread: one in the process
/// ([`SPARES`]); others in tests.
struct Spares<H> {
    ahead: Mutex<Ahead<H>>,
    /// Rung where something is asked of the thread.
    wake: Condvar,
    /// Rung where a spare being made or let go is done ([`Spares::reclaim`]).
    settled: Condvar,
    /// Low-room and when-due asks not yet seen by the thread (bit `1 << kind`).
    ask_low: AtomicU32,
    ask_demand: AtomicU32,
    /// [`Ahead::held_mask`] and [`Ahead::deaf_mask`] as of the last change,
    /// read with no lock.
    held: AtomicU32,
    deaf: AtomicU32,
}

impl<H> Spares<H> {
    const fn new() -> Self {
        Spares {
            ahead: Mutex::new(Ahead::new()),
            wake: Condvar::new(),
            settled: Condvar::new(),
            ask_low: AtomicU32::new(0),
            ask_demand: AtomicU32::new(0),
            held: AtomicU32::new(0),
            deaf: AtomicU32::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Ahead<H>> {
        self.ahead.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, ahead: &Ahead<H>, now: u64) {
        self.held.store(ahead.held_mask(), Relaxed);
        self.deaf.store(ahead.deaf_mask(now), Relaxed);
    }

    /// Whether a take of `kind` should say when its kind's room is low.
    fn wants_room_news(&self, kind: usize) -> bool {
        (self.deaf.load(Relaxed) | self.ask_low.load(Relaxed)) & (1 << kind) == 0
    }

    /// A low-room ask of `kind`; `true` where the thread is to be woken.
    fn ask_low(&self, kind: usize) -> bool {
        self.ask_low.fetch_or(1 << kind, Relaxed) & (1 << kind) == 0
    }

    /// A when-due ask of `kind`.
    fn ask_demand(&self, kind: usize) {
        self.ask_demand.fetch_or(1 << kind, Relaxed);
    }

    /// The spare of `kind`, if one is held; `Err` where the lock is busy.
    fn hand_over(&self, kind: usize, now: u64) -> Result<Option<H>, ()> {
        if self.held.load(Relaxed) & (1 << kind) == 0 {
            return Ok(None);
        }
        let mut ahead = match self.ahead.try_lock() {
            Ok(ahead) => ahead,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(()),
        };
        let spare = ahead.hand(kind);
        self.publish(&ahead, now);
        drop(ahead);
        if spare.is_some() {
            self.wake.notify_one();
        }
        Ok(spare)
    }

    /// A creation of `kind` failed: the spares are taken back. Waits (at most
    /// `bound`) while a spare is being made or let go elsewhere, so that every
    /// byte a spare held is back or in hand; then takes `kind`'s spare, hands
    /// out the others to let go (all counted until [`Spares::released`]) and
    /// stops the spares for good. Called again (another take failing at
    /// once), it waits for the first one's releases too. Says whether
    /// something was still in flight when the wait ran out.
    fn reclaim(&self, kind: usize, bound: Duration, now: u64) -> Reclaim<H> {
        let mut ahead = self.lock();
        ahead.draining = !ahead.stopped;
        self.publish(&ahead, now);
        let until = Instant::now() + bound;
        while ahead.in_flight() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            ahead = self.settled.wait_timeout(ahead, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let unsettled = ahead.in_flight();
        let mine = ahead.slots[kind].held.take();
        let others = ahead.stop();
        if mine.is_some() {
            ahead.letting_go += 1;
        }
        self.publish(&ahead, now);
        drop(ahead);
        self.wake.notify_all();
        Reclaim { mine, others, unsettled }
    }

    /// `n` spares handed out to let go ([`Job::LetGo`], [`Job::Stop`],
    /// [`Spares::made`], [`Spares::failed`], [`Spares::reclaim`]) are
    /// released.
    fn released(&self, n: usize) {
        if n == 0 {
            return;
        }
        let mut ahead = self.lock();
        ahead.letting_go = ahead.letting_go.saturating_sub(n as u32);
        drop(ahead);
        self.settled.notify_all();
    }

    /// The thread's step: applies the asks, then the next job; where there is
    /// none, sleeps (at most `poll`, at most [`DEFER_POLL`] while a spare is
    /// wanted and waits) and says [`Job::Wait`].
    #[allow(clippy::too_many_arguments)]
    fn step(&self, now: u64, gone: bool, tight: [Tight; 4], ample: [Option<bool>; 4], cuts: [u64; 4], poll: Duration) -> Job<H> {
        let mut ahead = self.lock();
        let (low, demand) = (self.ask_low.swap(0, Relaxed), self.ask_demand.swap(0, Relaxed));
        for kind in 0..4 {
            if demand & (1 << kind) != 0 {
                ahead.ask(kind, true, now);
            } else if low & (1 << kind) != 0 {
                ahead.ask(kind, false, now);
            }
        }
        if gone && !ahead.stopped {
            let held = ahead.stop();
            self.publish(&ahead, now);
            return Job::Stop(held);
        }
        let job = ahead.next(now, tight, ample, cuts);
        self.publish(&ahead, now);
        if matches!(job, Job::Wait) {
            let poll = if ahead.waiting() { poll.min(DEFER_POLL) } else { poll };
            drop(self.wake.wait_timeout(ahead, poll));
        }
        job
    }

    /// A spare of `kind` made: held, or given back to be let go.
    fn made(&self, kind: usize, heap: H, now: u64) -> Option<H> {
        let mut ahead = self.lock();
        let back = ahead.made(kind, heap, now);
        self.publish(&ahead, now);
        drop(ahead);
        self.settled.notify_all();
        back
    }

    /// A spare of `kind` not made; with `stop`, nothing more is made: the
    /// spares held, to let go.
    fn failed(&self, kind: usize, stop: bool, now: u64) -> Vec<(usize, H)> {
        let mut ahead = self.lock();
        ahead.failed(kind);
        let held = if stop { ahead.stop() } else { Vec::new() };
        self.publish(&ahead, now);
        drop(ahead);
        self.settled.notify_all();
        held
    }
}

/// A heap of `kind` for a take that found no room and no spare: `create`d,
/// and where that fails with spares on, the spares taken back first
/// ([`Spares::reclaim`], waiting at most `bound`; the others let go by
/// `let_go`) and then either this kind's spare ([`Due::Heap`] `false`: no
/// set-up needed) or a second creation (`true`).
///
/// [`Due::Refused`] only once no spare holds memory any more (where main
/// would have had none either), or where the device is not `usable` (then
/// this kind's spare is let go too, not handed out: a heap of a removed
/// device is never installed); [`Due::NotNow`] where the second creation
/// failed while a spare was still being made or let go elsewhere.
#[allow(clippy::too_many_arguments)]
fn due_with<H>(
    spares: &Spares<H>,
    kind: usize,
    on: bool,
    now: u64,
    bound: Duration,
    mut create: impl FnMut() -> Option<H>,
    usable: impl Fn() -> bool,
    mut let_go: impl FnMut(usize, H),
) -> Due<H> {
    if let Some(heap) = create() {
        return Due::Heap(heap, true);
    }
    if !on {
        return Due::Refused;
    }
    let Reclaim { mine, others, unsettled } = spares.reclaim(kind, bound, now);
    let n = others.len() + usize::from(mine.is_some());
    for (k, heap) in others {
        let_go(k, heap);
    }
    // Checked after the wait: the device may have gone meanwhile.
    let ok = usable();
    let mine = match mine {
        Some(heap) if !ok => {
            let_go(kind, heap);
            None
        }
        mine => mine,
    };
    spares.released(n);
    if !ok {
        return Due::Refused;
    }
    if let Some(heap) = mine {
        return Due::Heap(heap, false);
    }
    match create() {
        Some(heap) => Due::Heap(heap, true),
        None if unsettled => Due::NotNow,
        None => Due::Refused,
    }
}

/// What the thread reads and does, apart from its spares: the process's
/// ([`Real`]) or a test's.
trait Env<H> {
    fn now(&self) -> u64;
    fn gone(&self) -> bool;
    /// `crate::cardmem::stamp`: the last look at the card, with when it
    /// asked and what had grown by then.
    fn card(&self) -> Option<Stamp>;
    /// What has grown since: [`card_heaps`] and the streamed textures'
    /// heaps' bytes, now (read after [`Env::card`]).
    fn card_grown(&self) -> (u64, u64);
    fn ram_free(&self) -> Option<u64>;
    fn free_bytes(&self, kind: usize) -> Option<u64>;
    fn cuts(&self) -> [u64; 4];
    fn create(&self, kind: usize) -> Option<H>;
    fn let_go(&self, kind: usize, heap: H, why: Why);
    fn pause(&self);
    fn ended(&self, device_removed: bool, by_failures: bool);
    fn quit(&self) -> bool {
        false
    }
}

/// The card as its last look (`look`, `crate::cardmem::stamp`) says at
/// `now`, with [`card_heaps`] and the streamed textures' heaps' bytes as
/// they are now (`heaps_now`, `textures_now`, read after the look), failing
/// closed: no look, no figures, or a look that asked the system more than
/// [`STALE_MS`] ago (by its own time, taken before it asked, so never
/// younger than it is), is [`CLOSED`].
///
/// What grew since the look asked, which it may not count, is taken off its
/// room: a heap of placed buffers for each one made on the card since
/// (spares and heaps made when due, counted once made: a heap made before
/// the look asked and counted after it is taken off twice, never not at
/// all), and the streamed textures' heaps' growth. A spare is made with a
/// heap plus [`MARGIN`] left after that: the margin stands for what nothing
/// here counts (copies, the title's own resources) in at most [`STALE_MS`].
/// Where the look itself had that room but what grew since leaves less,
/// none is made yet ([`Tight::not_yet`]: the next look counts it); where the
/// look had less, none ([`Tight::no_make`]). A spare held is let go under
/// [`LET_GO_ROOM`] left.
fn card(look: Option<Stamp>, (heaps_now, textures_now): (u64, u64), now: u64) -> Tight {
    let Some(look) = look else { return CLOSED };
    let Some(room) = look.room else { return CLOSED };
    if now.saturating_sub(look.asked_ms) > STALE_MS {
        return CLOSED;
    }
    let grown = heaps_now
        .saturating_sub(look.heaps)
        .saturating_mul(HEAP)
        .saturating_add(textures_now.saturating_sub(look.textures));
    let left = room.saturating_sub(grown);
    Tight { no_make: room < HEAP + MARGIN, not_yet: left < HEAP + MARGIN, let_go: left < LET_GO_ROOM }
}

/// The PC's memory as `free` (free physical memory, `None`: not read) says,
/// failing closed.
fn ram(free: Option<u64>) -> Tight {
    let Some(free) = free else { return CLOSED };
    let no_make = free < RAM_FLOOR + HEAP;
    Tight { no_make, not_yet: no_make, let_go: free < RAM_FLOOR }
}

/// Whether the thread stops making spares after `failed` in a row not made:
/// past [`RETRIES`], or at once where the device is removed.
fn stop_making(failed: u32, gone: bool) -> bool {
    gone || failed > RETRIES
}

/// The thread: reads memory, room and takes, steps the spares, makes and
/// lets go heaps with no lock held, until the spares stop.
fn run<H, E: Env<H>>(spares: &Spares<H>, env: &E, poll: Duration) {
    let mut failed = 0;
    loop {
        if env.quit() {
            return;
        }
        let now = env.now();
        let gone = env.gone();
        let look = env.card();
        let card_tight = card(look, env.card_grown(), now);
        let pc_tight = ram(env.ram_free());
        let tight = std::array::from_fn(|kind| if kind == Kind::Card as usize { card_tight } else { pc_tight });
        let held = spares.held.load(Relaxed);
        let ample: [Option<bool>; 4] = std::array::from_fn(|kind| {
            if held & (1 << kind) == 0 {
                return None;
            }
            env.free_bytes(kind).map(|free| free >= AMPLE)
        });
        match spares.step(now, gone, tight, ample, env.cuts(), poll) {
            Job::Wait => {}
            Job::Exit => {
                env.ended(false, false);
                return;
            }
            Job::Stop(held) => {
                let n = held.len();
                for (kind, heap) in held {
                    env.let_go(kind, heap, Why::Stopped);
                }
                spares.released(n);
                env.ended(true, false);
                return;
            }
            Job::LetGo(gone) => {
                let n = gone.len();
                for (kind, heap, why) in gone {
                    env.let_go(kind, heap, why);
                }
                spares.released(n);
            }
            Job::Make(kind) => match env.create(kind) {
                Some(heap) => {
                    failed = 0;
                    if let Some(heap) = spares.made(kind, heap, env.now()) {
                        env.let_go(kind, heap, Why::Extra);
                        spares.released(1);
                    }
                }
                None => {
                    failed += 1;
                    let gone = env.gone();
                    let stop = stop_making(failed, gone);
                    let held = spares.failed(kind, stop, env.now());
                    let n = held.len();
                    for (kind, heap) in held {
                        env.let_go(kind, heap, Why::Stopped);
                    }
                    spares.released(n);
                    if stop {
                        env.ended(gone, true);
                        return;
                    }
                    env.pause();
                }
            },
        }
    }
}

// The process's spares.

/// A spare heap, held across threads.
struct Spare(ID3D12Heap);
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Spare {}

static SPARES: Spares<Spare> = Spares::new();
/// The thread could not be started, or the spares stopped.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Takes that cut a piece, by kind, while spares are on ([`cut`]).
static CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Heaps of placed buffers made on the card while spares are on (made when
/// due, or spares made ahead), each counted once its creation returned
/// ([`card_heaps`]).
static CARD_HEAPS: AtomicU64 = AtomicU64::new(0);

/// [`CARD_HEAPS`]: read by `crate::cardmem` before a look asks the system,
/// so that a heap not in the count then is taken off that look's room as
/// grown since ([`card`]).
pub(crate) fn card_heaps() -> u64 {
    CARD_HEAPS.load(Ordering::Acquire)
}

/// A heap of placed buffers of `kind` was made: counted where on the card.
fn card_heap_made(kind: usize) {
    if kind == Kind::Card as usize {
        CARD_HEAPS.fetch_add(1, Ordering::Release);
    }
}

/// Counters, since the start: spares made and the time spent making them
/// (µs, on the thread), spares handed over or taken back, spares let go
/// unused (by [`Why`]), heaps made when due on the taking thread with the
/// time spent (every try) and the longest since the last line (µs),
/// hand-overs missed for the lock being busy, creations that failed and took
/// the spares back, and of those the ones that got a heap.
static MADE: AtomicU64 = AtomicU64::new(0);
static MADE_US: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static LET_GO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static DUE: AtomicU64 = AtomicU64::new(0);
static DUE_US: AtomicU64 = AtomicU64::new(0);
static DUE_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static RECLAIMS: AtomicU64 = AtomicU64::new(0);
static RECLAIMED_OK: AtomicU64 = AtomicU64::new(0);
/// Of those, the ones that got none with a spare still in flight, the kind
/// not refused ([`Due::NotNow`]).
static NOT_NOW: AtomicU64 = AtomicU64::new(0);

/// Whether a take of `kind` should say when its kind's room is low: spares
/// on, and none held, made, wanted or quiet for it (lock-free reads; a quiet
/// that ended is seen at the thread's next poll).
pub(crate) fn wants_room_news(kind: Kind) -> bool {
    on() && SPARES.wants_room_news(kind as usize)
}

/// A take of `kind` cut a piece (with spares on): the kind is not idle.
pub(crate) fn cut(kind: Kind) {
    if on() {
        CUTS[kind as usize].fetch_add(1, Relaxed);
    }
}

/// A take of `kind` left under half a heap free in its kind's heaps.
pub(crate) fn room_low(kind: Kind) {
    if on() && SPARES.ask_low(kind as usize) {
        wake();
    }
}

/// The spare of `kind` for a take on `device` that would make a heap, if
/// one is held: made on the host's device, as every take's heap is. `None`
/// with spares off, none held, another device, the device removed, or the
/// lock busy for the moment: the take makes its heap ([`due`]).
pub(crate) fn hand_over(device: &ID3D12Device, kind: Kind) -> Option<ID3D12Heap> {
    if !on() || SPARES.held.load(Relaxed) & (1 << kind as u32) == 0 {
        return None;
    }
    if !usable(device) {
        return None;
    }
    let began = Instant::now();
    match SPARES.hand_over(kind as usize, crate::host::now_ms()) {
        Ok(Some(Spare(heap))) => {
            USED.fetch_add(1, Relaxed);
            note(What::HandOver, kind as usize, began.elapsed().as_micros() as u64);
            Some(heap)
        }
        Ok(None) => None,
        Err(()) => {
            BUSY.fetch_add(1, Relaxed);
            None
        }
    }
}

/// Whether a heap for a take on `device` may come from here: the host's
/// device (every take's is), not removed.
fn usable(device: &ID3D12Device) -> bool {
    crate::host::host().is_some_and(|host| host.device.as_raw() == device.as_raw()) && !crate::host::device_gone()
}

/// A heap of `kind` made when due on `device` by `create` (the driver
/// call), timed and noted; where it fails with spares on, the spares are
/// taken back first and the creation tried once more ([`due_with`]; this
/// kind's spare only while the device is [`usable`], else it is let go
/// with the others). [`Due::Refused`]: the kind is refused, as without
/// spares; [`Due::NotNow`]: this take gets none, the kind is not refused.
pub(crate) fn due(device: &ID3D12Device, kind: Kind, mut create: impl FnMut() -> Option<ID3D12Heap>) -> Due<ID3D12Heap> {
    let k = kind as usize;
    let on = on();
    let mut tries = 0u32;
    let timed = || {
        tries += 1;
        let began = Instant::now();
        let made = create();
        let us = began.elapsed().as_micros() as u64;
        DUE_US.fetch_add(us, Relaxed);
        DUE_LONGEST_US.fetch_max(us, Relaxed);
        note(if made.is_some() { What::Due } else { What::DueFailed }, k, us);
        if on && made.is_some() {
            card_heap_made(k);
        }
        made.map(Spare)
    };
    let got = due_with(
        &SPARES,
        k,
        on,
        crate::host::now_ms(),
        RECLAIM_BOUND,
        timed,
        || usable(device),
        |k, Spare(heap)| let_go(k, heap, Why::Stopped),
    );
    // Anything but a heap made at the first try went through the spares' take-back.
    let reclaimed = on && !(matches!(got, Due::Heap(_, true)) && tries == 1);
    match &got {
        Due::Heap(_, true) => {
            DUE.fetch_add(1, Relaxed);
        }
        Due::Heap(_, false) => {
            USED.fetch_add(1, Relaxed);
            note(What::TakenBack, k, 0);
        }
        Due::NotNow => {
            NOT_NOW.fetch_add(1, Relaxed);
            note(What::NotNow, k, 0);
        }
        Due::Refused => {}
    }
    if reclaimed {
        RECLAIMS.fetch_add(1, Relaxed);
        STOPPED.store(true, Relaxed);
        if matches!(got, Due::Heap(..)) {
            RECLAIMED_OK.fetch_add(1, Relaxed);
        }
    } else if on && matches!(got, Due::Heap(..)) {
        SPARES.ask_demand(k);
        wake();
    }
    match got {
        Due::Heap(Spare(heap), made) => Due::Heap(heap, made),
        Due::Refused => Due::Refused,
        Due::NotNow => Due::NotNow,
    }
}

/// Wakes the thread, started at the first ask.
fn wake() {
    static START: Once = Once::new();
    START.call_once(|| {
        let thread = std::thread::Builder::new().name("vicity-spare-heap".into());
        if let Err(e) = thread.spawn(work) {
            STOPPED.store(true, Relaxed);
            SPARES.deaf.store(0b1111, Relaxed);
            tracing::warn!(error = %e, "spare heaps: no thread to make them: each heap is made when due");
        }
    });
    SPARES.wake.notify_one();
}

/// The process's side of the thread.
struct Real {
    device: &'static ID3D12Device,
}

impl Env<Spare> for Real {
    fn now(&self) -> u64 {
        crate::host::now_ms()
    }
    fn gone(&self) -> bool {
        crate::host::device_gone()
    }
    fn card(&self) -> Option<Stamp> {
        crate::cardmem::stamp()
    }
    fn card_grown(&self) -> (u64, u64) {
        // The streamed textures' heaps' bytes are the allocator's own count (its lock, a leaf; this thread holds none).
        (card_heaps(), crate::texheap::bytes().map_or(0, |[heaps, _]| heaps))
    }
    fn ram_free(&self) -> Option<u64> {
        crate::host::available_physical_ram()
    }
    fn free_bytes(&self, kind: usize) -> Option<u64> {
        crate::heaps::free_bytes(KINDS[kind])
    }
    fn cuts(&self) -> [u64; 4] {
        std::array::from_fn(|kind| CUTS[kind].load(Relaxed))
    }
    fn create(&self, kind: usize) -> Option<Spare> {
        let began = Instant::now();
        let made = crate::heaps::make_ahead(self.device, KINDS[kind]);
        let us = began.elapsed().as_micros() as u64;
        if made.is_some() {
            card_heap_made(kind);
            MADE.fetch_add(1, Relaxed);
            MADE_US.fetch_add(us, Relaxed);
            note(What::Made, kind, us);
        }
        made.map(Spare)
    }
    fn let_go(&self, kind: usize, Spare(heap): Spare, why: Why) {
        let_go(kind, heap, why);
    }
    fn pause(&self) {
        std::thread::sleep(PAUSE);
    }
    fn ended(&self, device_removed: bool, by_failures: bool) {
        STOPPED.store(true, Relaxed);
        if device_removed || by_failures {
            tracing::warn!(
                device_removed,
                "spare heaps: none are made ahead from now on (the device is removed, or heaps could not be made): \
                 each heap is made when due"
            );
        } else {
            tracing::info!(
                "spare heaps: none are made ahead from now on (a heap made when due could not be made and the spares \
                 were taken back): each heap is made when due"
            );
        }
    }
}

/// The thread.
fn work() {
    let Some(host) = crate::host::host() else {
        STOPPED.store(true, Relaxed);
        SPARES.deaf.store(0b1111, Relaxed);
        return;
    };
    tracing::info!(
        "spare heaps: at most one heap of placed buffers per kind made ahead, off the recording threads \
         (VICITY_SPARE_HEAP)"
    );
    run(&SPARES, &Real { device: &host.device }, POLL);
}

/// A spare let go unused: released, then out of the memory account it was
/// counted in when made (`crate::heaps::set_up`), as `crate::heaps` releases.
fn let_go(kind: usize, heap: ID3D12Heap, why: Why) {
    drop(heap);
    crate::hostmem::heap_of_pieces_gone(KINDS[kind].place(), HEAP);
    LET_GO[why as usize].fetch_add(1, Relaxed);
    note(What::LetGo(why), kind, 0);
}

// Events: a ring of atomics written with no lock, said by the sweep.

/// What an event is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    /// A heap made when due on the taking thread.
    Due,
    /// A creation when due that failed.
    DueFailed,
    /// A spare handed over to a take.
    HandOver,
    /// A spare taken back by a take whose creation failed.
    TakenBack,
    /// A spare made on the thread.
    Made,
    /// A spare let go unused.
    LetGo(Why),
    /// A take whose creations failed with a spare still being made or let go
    /// elsewhere: none for it, the kind not refused ([`Due::NotNow`]).
    NotNow,
}

impl What {
    fn code(self) -> u64 {
        match self {
            What::Due => 0,
            What::DueFailed => 1,
            What::HandOver => 2,
            What::TakenBack => 3,
            What::Made => 4,
            What::LetGo(why) => 5 + why as u64,
            What::NotNow => 9,
        }
    }

    fn name(code: u64) -> &'static str {
        match code {
            0 => "made when due on the taking thread",
            1 => "creation when due failed",
            2 => "spare handed over",
            3 => "spare taken back after a failed creation",
            4 => "spare made ahead",
            5 => "spare let go (idle)",
            6 => "spare let go (memory)",
            7 => "spare let go (extra)",
            8 => "spare let go (stopped)",
            9 => "no heap for this take, a spare still in flight (the kind not refused)",
            _ => "?",
        }
    }
}

const RING: usize = 512;

/// One event's slot in a [`Ring`]: its state ([`written`]), then the event:
/// wall-clock ms (Unix), the layer's clock (`crate::host::now_ms`), the
/// frame, and its code, kind and microseconds packed (8, 8 and 48 bits).
struct Event {
    seq: AtomicU64,
    fields: [AtomicU64; 4],
}

/// A slot's state once event `n` (its number in the order the events were
/// noted) is written in it; bit 0 set while it is being written. 0: never
/// written.
const fn written(n: u64) -> u64 {
    (n + 1) << 1
}

/// Drains in a row that stop at the same event not yet written before it is
/// counted lost and passed: a writer held up that long (a thread suspended
/// between its number and its write, or one that dropped its event) is not
/// waited for.
const STUCK_DRAINS: u64 = 2;

/// Events in a ring of `N` slots, with no lock. A writer takes the next
/// number ([`Ring::reserve`]) and writes that number's slot ([`Ring::fill`])
/// only where the slot holds no later event and no write in progress: else
/// its event is dropped, counted. So a writer held up between its number and
/// its write never overwrites a later event, and two writes never mix. The
/// sweep says them in order ([`Ring::drain`]), one drain at a time.
struct Ring<const N: usize> {
    events: [Event; N],
    /// Numbers taken so far.
    noted: AtomicU64,
    /// The next number to say (the drain's own).
    said: AtomicU64,
    /// Events their writers dropped, since the last drain.
    dropped: AtomicU64,
    /// The number a drain last stopped at (plus one), not written, and how
    /// many drains in a row did (the drain's own).
    stuck_at: AtomicU64,
    stuck_drains: AtomicU64,
    /// A drain runs.
    draining: AtomicBool,
}

/// One event as said: its number and its fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Record {
    n: u64,
    fields: [u64; 4],
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Ring {
            events: [const { Event { seq: AtomicU64::new(0), fields: [const { AtomicU64::new(0) }; 4] } }; N],
            noted: AtomicU64::new(0),
            said: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            stuck_at: AtomicU64::new(0),
            stuck_drains: AtomicU64::new(0),
            draining: AtomicBool::new(false),
        }
    }

    /// Notes an event: atomics only.
    fn note(&self, fields: [u64; 4]) -> bool {
        self.fill(self.reserve(), fields)
    }

    /// The next event's number.
    fn reserve(&self) -> u64 {
        self.noted.fetch_add(1, Relaxed)
    }

    /// Writes event `n` in its slot, unless the slot holds a later event or
    /// is being written (then dropped and counted: `false`).
    fn fill(&self, n: u64, fields: [u64; 4]) -> bool {
        let e = &self.events[(n % N as u64) as usize];
        let mut state = e.seq.load(Relaxed);
        loop {
            if state & 1 == 1 || state >> 1 >= n + 1 {
                self.dropped.fetch_add(1, Relaxed);
                return false;
            }
            match e.seq.compare_exchange_weak(state, written(n) | 1, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(now) => state = now,
            }
        }
        // The slot is this writer's until it says `written(n)`; a drain that read a field stored here sees the
        // slot's state changed when it looks again (the fences pair up).
        fence(Release);
        for (slot, value) in e.fields.iter().zip(fields) {
            slot.store(value, Relaxed);
        }
        e.seq.store(written(n), Release);
        true
    }

    /// Says the events noted since the last drain, in order, by `say`. An
    /// event overwritten or dropped is counted lost; the drain stops at one
    /// not yet written (said by the next drain), unless [`STUCK_DRAINS`]
    /// drains in a row stopped there or this is the `last` drain (the process
    /// ends): then that one is lost and the drain goes on. `None`: another
    /// drain runs. Else the events lost, and those their writers dropped since
    /// the last drain (counted among the lost once the drain passes them).
    fn drain(&self, last: bool, mut say: impl FnMut(Record)) -> Option<(u64, u64)> {
        if self.draining.swap(true, Acquire) {
            return None;
        }
        let noted = self.noted.load(Relaxed);
        let mut next = self.said.load(Relaxed);
        let mut lost = 0;
        if noted.saturating_sub(next) > N as u64 {
            lost += noted - next - N as u64;
            next = noted - N as u64;
        }
        while next < noted {
            let e = &self.events[(next % N as u64) as usize];
            let state = e.seq.load(Acquire);
            if state == written(next) {
                let fields = std::array::from_fn(|i| e.fields[i].load(Relaxed));
                fence(Acquire);
                if e.seq.load(Relaxed) == state {
                    say(Record { n: next, fields });
                } else {
                    // Overwritten while read.
                    lost += 1;
                }
                next += 1;
                continue;
            }
            if state >> 1 > next + 1 {
                // A later event's slot now (written or being written): this one was overwritten or dropped.
                lost += 1;
                next += 1;
                continue;
            }
            // Not written yet: its writer is between its number and its write, or dropped it.
            if last || self.stuck(next) {
                lost += 1;
                next += 1;
                continue;
            }
            break;
        }
        self.said.store(next, Relaxed);
        let dropped = self.dropped.swap(0, Relaxed);
        self.draining.store(false, Release);
        Some((lost, dropped))
    }

    /// Whether this drain stopping at `n`, not written, is the
    /// [`STUCK_DRAINS`]th in a row to stop there.
    fn stuck(&self, n: u64) -> bool {
        let drains = if self.stuck_at.load(Relaxed) == n + 1 { self.stuck_drains.load(Relaxed) + 1 } else { 1 };
        self.stuck_at.store(n + 1, Relaxed);
        self.stuck_drains.store(drains, Relaxed);
        drains >= STUCK_DRAINS
    }
}

static EVENTS: Ring<RING> = Ring::new();

/// Notes an event: atomics and two clock reads only (no lock, no allocation,
/// no log), on any thread.
fn note(what: What, kind: usize, us: u64) {
    if !events_on() {
        return;
    }
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    EVENTS.note([
        unix_ms,
        crate::host::now_ms(),
        crate::frame::current(),
        what.code() << 56 | (kind as u64 & 0xFF) << 48 | us.min((1 << 48) - 1),
    ]);
}

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

/// Says the events noted since the last call, one INFO line each (the host's
/// sweep, once a second, on a submitting thread: never one suspended or
/// suspending), and those lost before they were said. Its first call also
/// has the events left at process exit said ([`last_events`]).
pub(crate) fn say_events() {
    if !events_on() {
        return;
    }
    static AT_EXIT: Once = Once::new();
    // Registered at the first sweep, after the title's images attached (`vicity-loader` registers its own exit
    // function, which ends the other threads, at the first of them): exit functions run last registered first, so
    // this one runs before that, with every thread still running.
    // SAFETY: registers a function with the CRT's exit table, as `vicity-loader` `threads.rs` does.
    AT_EXIT.call_once(|| unsafe {
        atexit(last_events);
    });
    say(false);
}

/// The process exits (the CRT's `exit`): the events not said yet, every one
/// still unwritten counted lost. Not on a crash or a process ended by force.
extern "C" fn last_events() {
    say(true);
}

fn say(last: bool) {
    let said = EVENTS.drain(last, |Record { fields: [unix_ms, now_ms, frame, packed], .. }| {
        let kind = ((packed >> 48) & 0xFF) as usize;
        tracing::info!(
            "spare heaps event: {} kind {} frame {frame} at {now_ms} ms (unix {unix_ms} ms) took {} us",
            What::name(packed >> 56),
            KIND_NAMES.get(kind).copied().unwrap_or("?"),
            packed & ((1 << 48) - 1),
        );
    });
    if let Some((lost, dropped)) = said
        && (lost > 0 || dropped > 0)
    {
        tracing::info!(
            "spare heaps: {lost} events lost before they were said; {dropped} dropped by their writers since the last \
             look (a slot still being written or holding a later event)"
        );
    }
}

/// The line of the memory report (`crate::shadow::memory_line`): spares on
/// or off, made, handed over, let go, held; heaps made when due on the
/// taking thread and their time. The longest is reset by the read.
pub(crate) fn line() -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let held = SPARES.held.load(Relaxed).count_ones();
    let state = match (on(), STOPPED.load(Relaxed)) {
        (false, _) => "off",
        (true, false) => "on",
        (true, true) => "on, stopped",
    };
    format!(
        "heaps of placed buffers made ahead (VICITY_SPARE_HEAP {state}): made {} ({:.1} ms on their thread), handed \
         over or taken back {}, let go unused {} idle {} for memory {} extra {} stopped, held now {held}, hand-overs \
         missed for a busy lock {}, failed creations that took the spares back {} ({} got a heap, {} none with a \
         spare still in flight, the kind not refused); heaps made when due on the taking thread {} ({:.1} ms, the \
         longest {:.1} ms since the last line); events noted {}",
        MADE.load(Relaxed),
        ms(MADE_US.load(Relaxed)),
        USED.load(Relaxed),
        LET_GO[Why::Idle as usize].load(Relaxed),
        LET_GO[Why::Memory as usize].load(Relaxed),
        LET_GO[Why::Extra as usize].load(Relaxed),
        LET_GO[Why::Stopped as usize].load(Relaxed),
        BUSY.load(Relaxed),
        RECLAIMS.load(Relaxed),
        RECLAIMED_OK.load(Relaxed),
        NOT_NOW.load(Relaxed),
        DUE.load(Relaxed),
        ms(DUE_US.load(Relaxed)),
        ms(DUE_LONGEST_US.swap(0, Relaxed)),
        EVENTS.noted.load(Relaxed),
    )
}

#[cfg(test)]
mod tests;
