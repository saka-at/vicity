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
//! due ([`made_on_demand`]) and where a spare was handed over (the refill).
//! A spare is kept while its kind's heaps stay short of room, and let go once
//! they have had a heap and a half free ([`AMPLE`]) for [`IDLE_MS`] (read by
//! the thread with `POOLS` only tried, `crate::heaps::free_bytes`): a kind
//! that runs short only at rare moments (the phone) still finds its spare
//! there, and one with room to spare holds none. A low-room ask comes only
//! from a take that left the room short, so a spare let go is made again only
//! when the room runs short again.
//!
//! **Memory.** At most one spare per kind: 128 MiB of the card's memory and
//! 3 × 128 MiB of the PC's at the very most, counted in `crate::hostmem` as
//! free bytes of heaps of pieces from when it is made. None is made for the
//! card while its room under the layer's target (`crate::cardmem::room`, a
//! lock-free read of the last look) is under a heap, or for the PC while it
//! has under [`RAM_FLOOR`] plus a heap of physical memory free; a spare held
//! is let go when the card's room is gone or the PC's free memory is under
//! [`RAM_FLOOR`] (checked every [`HELD_POLL`] while one is held); memory too
//! short to make one makes the kind deaf to low-room asks for [`QUIET_MS`]
//! (a heap made when due ends that), so takes do not wake the thread at every
//! cut. A spare is let go on device removal (the thread stops, and no spare
//! is handed over once the device reports removal) and with the process: the
//! engine has no shutdown of its own, and the pools' heaps go with the
//! process too.
//!
//! **Locks.** [`AHEAD`] is a leaf: nothing is taken or called under it but
//! [`WAKE`]'s wait (which lets it go). `crate::heaps::take` calls
//! [`hand_over`] and [`made_on_demand`] with `POOLS` let go and [`room_low`]
//! after letting it go, so `POOLS` and `AHEAD` are never held together, in
//! either order. A take may run under its caller's locks (`crate::sparse`'s
//! registry, ray tracing's): [`hand_over`] only tries `AHEAD`
//! (`try_lock`; busy: the heap is made when due, as without spares), and an
//! ask is atomics and a wake, so no take ever waits on this module. The
//! thread makes and lets go heaps with no lock held, and takes no lock of
//! `crate::heaps`' but `POOLS` with `try_lock` (busy: it looks again next
//! poll), holding `AHEAD` then neither.
//!
//! **Suspended threads.** The loader's code writes suspend every thread
//! (`vicity-loader` `freeze.rs`); the writing thread never calls into this
//! module. A thread suspended in a creation here finishes it once resumed, as
//! a recording thread suspended in its own `CreateHeap` does; one suspended
//! holding `AHEAD` (held for a few instructions) makes a take that tries it
//! make its heap itself.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, Once, TryLockError};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Heap};
use windows::core::Interface;

use crate::heaps::{HEAP, Kind};

/// The kinds of `crate::heaps`, by their number.
const KINDS: [Kind; 4] = [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared];

/// How long a spare's kind must have had [`AMPLE`] room before it is let go.
const IDLE_MS: u64 = 60_000;
/// Free bytes in a kind's heaps past which it is in no need of a spare.
const AMPLE: u64 = HEAP + HEAP / 2;
/// How long memory too short for a spare makes a kind deaf to low-room asks.
const QUIET_MS: u64 = 5_000;
/// The PC's free physical memory under which no spare of the PC's memory is
/// kept (the moderate line of `crate::host::ram_idle_ms`).
const RAM_FLOOR: u64 = 4 << 30;
/// How often the thread looks at memory and room while it holds a spare, and
/// at most how long it sleeps otherwise (a wake lost to a race costs no more).
const HELD_POLL: Duration = Duration::from_millis(250);
const IDLE_POLL: Duration = Duration::from_millis(1000);
/// Heaps not made in a row before the thread stops making them, and the
/// pause between tries (as `crate::copyheaps`).
const RETRIES: u32 = 3;
const PAUSE: Duration = Duration::from_millis(500);

/// Whether spares are made: `VICITY_SPARE_HEAP` set to `1`, `on`, `true` or
/// `yes` (off unless set, so a lab compares the same build both ways).
pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| switch_of(std::env::var("VICITY_SPARE_HEAP").ok().as_deref()));
    *ON
}

fn switch_of(set: Option<&str>) -> bool {
    set.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Why a spare is let go unused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Its kind had [`AMPLE`] room for [`IDLE_MS`].
    Idle,
    /// Memory short ([`Tight::let_go`]).
    Memory,
    /// Made where one was already held, or after the thread stopped.
    Extra,
    /// The device is removed, or the thread stopped making heaps.
    Stopped,
}

/// One kind's spare and what is asked of it.
#[derive(Debug)]
struct Slot<H> {
    /// The spare, and since when its kind has had [`AMPLE`] room (when it was
    /// made, or last seen short; `crate::host::now_ms`).
    held: Option<(H, u64)>,
    /// One is asked for.
    wanted: bool,
    /// One is being made, with the lock let go.
    making: bool,
    /// Low-room asks do nothing before this time (memory was too short).
    quiet_until: u64,
}

/// Memory as it stands for a kind, at the thread's last look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tight {
    /// Make no spare.
    no_make: bool,
    /// Let a spare held go.
    let_go: bool,
}

/// The spares and what is asked of them: the hand-over's state, with no
/// device in it (tested with plain numbers for heaps).
#[derive(Debug)]
struct Ahead<H> {
    slots: [Slot<H>; 4],
    /// The device is removed, or heaps could not be made: nothing more.
    stopped: bool,
}

/// What the thread does next ([`Ahead::next`]).
#[derive(Debug, PartialEq)]
enum Job<H> {
    /// Nothing: sleep until woken or the poll is up.
    Wait,
    /// Make a spare of this kind, with the lock let go.
    Make(usize),
    /// Let these spares go, with the lock let go.
    LetGo(Vec<(usize, H, Why)>),
}

impl<H> Ahead<H> {
    const fn new() -> Self {
        Ahead {
            slots: [
                Slot { held: None, wanted: false, making: false, quiet_until: 0 },
                Slot { held: None, wanted: false, making: false, quiet_until: 0 },
                Slot { held: None, wanted: false, making: false, quiet_until: 0 },
                Slot { held: None, wanted: false, making: false, quiet_until: 0 },
            ],
            stopped: false,
        }
    }

    /// A spare of `kind` asked for at `now`: on low room (`demand` false) or
    /// by a heap made when due (`demand` true, which ends a quiet). `true`
    /// where it is newly wanted.
    fn ask(&mut self, kind: usize, demand: bool, now: u64) -> bool {
        if self.stopped {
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
        let s = &mut self.slots[kind];
        let (heap, _) = s.held.take()?;
        s.wanted = true;
        s.quiet_until = 0;
        Some(heap)
    }

    /// The next job at `now` with memory as `tight` says and each kind's
    /// room as `ample` says (`Some(true)`: [`AMPLE`] free, `Some(false)`:
    /// short, `None`: not known this time): first the spares to let go
    /// (memory short, which makes the kind quiet; or room ample for
    /// [`IDLE_MS`]), then a spare wanted (dropped, and the kind quiet, where
    /// memory is short), else wait.
    fn next(&mut self, now: u64, tight: [Tight; 4], ample: [Option<bool>; 4]) -> Job<H> {
        let mut gone = Vec::new();
        for (kind, s) in self.slots.iter_mut().enumerate() {
            let Some((_, since)) = s.held.as_mut() else { continue };
            let why = if tight[kind].let_go {
                s.quiet_until = now.saturating_add(QUIET_MS);
                Why::Memory
            } else {
                match ample[kind] {
                    Some(false) => {
                        *since = now;
                        continue;
                    }
                    Some(true) if now.saturating_sub(*since) >= IDLE_MS => Why::Idle,
                    _ => continue,
                }
            };
            if let Some((heap, _)) = s.held.take() {
                gone.push((kind, heap, why));
            }
        }
        if !gone.is_empty() {
            return Job::LetGo(gone);
        }
        for (kind, s) in self.slots.iter_mut().enumerate() {
            if !s.wanted || s.making || s.held.is_some() {
                continue;
            }
            s.wanted = false;
            if tight[kind].no_make {
                s.quiet_until = now.saturating_add(QUIET_MS);
                continue;
            }
            s.making = true;
            return Job::Make(kind);
        }
        Job::Wait
    }

    /// A spare of `kind` made: held, unless the thread stopped or one is held
    /// already (then given back to be let go).
    fn made(&mut self, kind: usize, heap: H, now: u64) -> Option<H> {
        let s = &mut self.slots[kind];
        s.making = false;
        if self.stopped || s.held.is_some() {
            return Some(heap);
        }
        s.held = Some((heap, now));
        None
    }

    /// A spare of `kind` not made.
    fn failed(&mut self, kind: usize) {
        self.slots[kind].making = false;
    }

    /// Nothing more is made or handed over: the spares held, to let go.
    fn stop(&mut self) -> Vec<(usize, H)> {
        self.stopped = true;
        let mut gone = Vec::new();
        for (kind, s) in self.slots.iter_mut().enumerate() {
            s.wanted = false;
            if let Some((heap, _)) = s.held.take() {
                gone.push((kind, heap));
            }
        }
        gone
    }

    /// The kinds that hold a spare (bit `1 << kind`).
    fn held_mask(&self) -> u32 {
        self.slots.iter().enumerate().filter(|(_, s)| s.held.is_some()).fold(0, |m, (k, _)| m | 1 << k)
    }

    /// The kinds a low-room ask does nothing for at `now`: stopped, or held,
    /// being made, wanted or quiet (bit `1 << kind`).
    fn deaf_mask(&self, now: u64) -> u32 {
        if self.stopped {
            return 0b1111;
        }
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.held.is_some() || s.making || s.wanted || now < s.quiet_until)
            .fold(0, |m, (k, _)| m | 1 << k)
    }
}

/// Whether the thread stops making spares after `failed` in a row not made:
/// past [`RETRIES`], or at once where the device is removed.
fn stop_making(failed: u32, gone: bool) -> bool {
    gone || failed > RETRIES
}

/// Memory as it stands for each kind: the card's room under the target
/// (`None`: no figures) and the PC's free physical memory (`None`: not read).
fn tight_of(card_room: Option<u64>, ram_free: Option<u64>) -> [Tight; 4] {
    let card = Tight {
        no_make: card_room.is_some_and(|room| room < HEAP),
        let_go: card_room == Some(0),
    };
    let pc = Tight {
        no_make: ram_free.is_some_and(|free| free < RAM_FLOOR + HEAP),
        let_go: ram_free.is_some_and(|free| free < RAM_FLOOR),
    };
    std::array::from_fn(|kind| if kind == Kind::Card as usize { card } else { pc })
}

/// A spare heap, held across threads.
struct Spare(ID3D12Heap);
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Spare {}

static AHEAD: Mutex<Ahead<Spare>> = Mutex::new(Ahead::new());
/// Rung where something is asked of the thread.
static WAKE: Condvar = Condvar::new();
/// Low-room and when-due asks not yet seen by the thread (bit `1 << kind`).
static ASK_LOW: AtomicU32 = AtomicU32::new(0);
static ASK_DEMAND: AtomicU32 = AtomicU32::new(0);
/// [`Ahead::held_mask`] and [`Ahead::deaf_mask`] as of the last change, for
/// takes that read them with no lock.
static HELD: AtomicU32 = AtomicU32::new(0);
static DEAF: AtomicU32 = AtomicU32::new(0);
/// The thread could not be started, or stopped.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Counters, since the start: spares made and the time spent making them
/// (µs, on the thread), spares handed over, spares let go unused (idle,
/// memory, extra or stopped), heaps made when due on the taking thread with
/// the time spent and the longest since the last line (µs), and hand-overs
/// missed for the lock being busy.
static MADE: AtomicU64 = AtomicU64::new(0);
static MADE_US: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static LET_GO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static DUE: AtomicU64 = AtomicU64::new(0);
static DUE_US: AtomicU64 = AtomicU64::new(0);
static DUE_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);

fn lock() -> MutexGuard<'static, Ahead<Spare>> {
    AHEAD.lock().unwrap_or_else(|e| e.into_inner())
}

fn publish(ahead: &Ahead<Spare>) {
    HELD.store(ahead.held_mask(), Relaxed);
    DEAF.store(ahead.deaf_mask(crate::host::now_ms()), Relaxed);
}

/// Whether a take of `kind` should say when its kind's room is low: spares
/// on, and none held, made, wanted or quiet for it (lock-free reads; a quiet
/// that ended is seen at the thread's next poll).
pub(crate) fn wants_room_news(kind: Kind) -> bool {
    on() && (DEAF.load(Relaxed) | ASK_LOW.load(Relaxed)) & (1 << kind as u32) == 0
}

/// A take of `kind` left under half a heap free in its kind's heaps.
pub(crate) fn room_low(kind: Kind) {
    if on() && ASK_LOW.fetch_or(1 << kind as u32, Relaxed) & (1 << kind as u32) == 0 {
        wake();
    }
}

/// A take of `kind` made a heap when due, which took `took`: counted (with
/// spares on or off, so both runs of a lab say it), and with spares on, one
/// is asked for.
pub(crate) fn made_on_demand(kind: Kind, took: Duration) {
    let us = took.as_micros() as u64;
    DUE.fetch_add(1, Relaxed);
    DUE_US.fetch_add(us, Relaxed);
    DUE_LONGEST_US.fetch_max(us, Relaxed);
    if on() {
        ASK_DEMAND.fetch_or(1 << kind as u32, Relaxed);
        wake();
    }
}

/// The spare of `kind` for a take on `device` that would make a heap, if
/// one is held: made on the host's device, as every take's heap is. `None`
/// with spares off, none held, another device, the device removed, or the
/// lock busy for the moment: the take makes its heap, as without spares.
pub(crate) fn hand_over(device: &ID3D12Device, kind: Kind) -> Option<ID3D12Heap> {
    let bit = 1 << kind as u32;
    if !on() || HELD.load(Relaxed) & bit == 0 {
        return None;
    }
    let host = crate::host::host()?;
    if host.device.as_raw() != device.as_raw() || crate::host::device_gone() {
        return None;
    }
    let mut ahead = match AHEAD.try_lock() {
        Ok(ahead) => ahead,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            BUSY.fetch_add(1, Relaxed);
            return None;
        }
    };
    let spare = ahead.hand(kind as usize);
    publish(&ahead);
    drop(ahead);
    let Spare(heap) = spare?;
    USED.fetch_add(1, Relaxed);
    WAKE.notify_one();
    Some(heap)
}

/// Wakes the thread, started at the first ask.
fn wake() {
    static START: Once = Once::new();
    START.call_once(|| {
        let thread = std::thread::Builder::new().name("vicity-spare-heap".into());
        if let Err(e) = thread.spawn(work) {
            STOPPED.store(true, Relaxed);
            DEAF.store(0b1111, Relaxed);
            tracing::warn!(error = %e, "spare heaps: no thread to make them: each heap is made when due");
        }
    });
    WAKE.notify_one();
}

/// The thread: applies the asks, makes and lets go spares with no lock held,
/// sleeps while there is nothing to do.
fn work() {
    let Some(host) = crate::host::host() else {
        STOPPED.store(true, Relaxed);
        DEAF.store(0b1111, Relaxed);
        return;
    };
    tracing::info!(
        "spare heaps: at most one heap of placed buffers per kind made ahead, off the recording threads \
         (VICITY_SPARE_HEAP)"
    );
    let mut failed = 0;
    loop {
        let gone = crate::host::device_gone();
        let tight = tight_of(crate::cardmem::room().1, crate::host::available_physical_ram());
        // Room only for the kinds with a spare, and with `POOLS` only tried.
        let held = HELD.load(Relaxed);
        let ample: [Option<bool>; 4] = std::array::from_fn(|kind| {
            if held & (1 << kind) == 0 {
                return None;
            }
            crate::heaps::free_bytes(KINDS[kind]).map(|free| free >= AMPLE)
        });
        let now = crate::host::now_ms();
        let job = {
            let mut ahead = lock();
            let (low, demand) = (ASK_LOW.swap(0, Relaxed), ASK_DEMAND.swap(0, Relaxed));
            for kind in 0..KINDS.len() {
                if demand & (1 << kind) != 0 {
                    ahead.ask(kind, true, now);
                } else if low & (1 << kind) != 0 {
                    ahead.ask(kind, false, now);
                }
            }
            if gone {
                let held = ahead.stop();
                publish(&ahead);
                drop(ahead);
                stop(held, true);
                return;
            }
            let job = ahead.next(now, tight, ample);
            publish(&ahead);
            if matches!(job, Job::Wait) {
                let poll = if ahead.held_mask() != 0 { HELD_POLL } else { IDLE_POLL };
                drop(WAKE.wait_timeout(ahead, poll));
                continue;
            }
            job
        };
        match job {
            Job::Wait => {}
            Job::LetGo(gone) => {
                for (kind, Spare(heap), why) in gone {
                    let_go(kind, heap, why);
                }
            }
            Job::Make(kind) => {
                let began = std::time::Instant::now();
                let made = crate::heaps::make_ahead(&host.device, KINDS[kind]);
                let took = began.elapsed().as_micros() as u64;
                match made {
                    Some(heap) => {
                        failed = 0;
                        MADE.fetch_add(1, Relaxed);
                        MADE_US.fetch_add(took, Relaxed);
                        let back = {
                            let mut ahead = lock();
                            let back = ahead.made(kind, Spare(heap), crate::host::now_ms());
                            publish(&ahead);
                            back
                        };
                        if let Some(Spare(heap)) = back {
                            let_go(kind, heap, Why::Extra);
                        }
                    }
                    None => {
                        failed += 1;
                        let gone = crate::host::device_gone();
                        let mut ahead = lock();
                        ahead.failed(kind);
                        if stop_making(failed, gone) {
                            let held = ahead.stop();
                            publish(&ahead);
                            drop(ahead);
                            stop(held, gone);
                            return;
                        }
                        publish(&ahead);
                        drop(ahead);
                        std::thread::sleep(PAUSE);
                    }
                }
            }
        }
    }
}

/// The thread stops: lets the spares held go and says why, once.
fn stop(held: Vec<(usize, Spare)>, device_removed: bool) {
    STOPPED.store(true, Relaxed);
    for (kind, Spare(heap)) in held {
        let_go(kind, heap, Why::Stopped);
    }
    tracing::warn!(
        device_removed,
        "spare heaps: none are made ahead from now on (the device is removed, or heaps could not be made): \
         each heap is made when due"
    );
}

/// A spare let go unused: out of the memory account it was counted in when
/// made (`crate::heaps::set_up`), then released.
fn let_go(kind: usize, heap: ID3D12Heap, why: Why) {
    crate::hostmem::heap_of_pieces_gone(KINDS[kind].place(), HEAP);
    drop(heap);
    LET_GO[why as usize].fetch_add(1, Relaxed);
}

/// The line of the memory report (`crate::shadow::memory_line`): spares on
/// or off, made, handed over, let go, held; heaps made when due on the
/// taking thread and their time. The longest is reset by the read.
pub(crate) fn line() -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let held = HELD.load(Relaxed).count_ones();
    let state = match (on(), STOPPED.load(Relaxed)) {
        (false, _) => "off",
        (true, false) => "on",
        (true, true) => "on, stopped",
    };
    format!(
        "heaps of placed buffers made ahead (VICITY_SPARE_HEAP {state}): made {} ({:.1} ms on their thread), handed \
         over {}, let go unused {} idle {} for memory {} extra {} stopped, held now {held}, hand-overs missed for a \
         busy lock {}; heaps made when due on the taking thread {} ({:.1} ms, the longest {:.1} ms since the last line)",
        MADE.load(Relaxed),
        ms(MADE_US.load(Relaxed)),
        USED.load(Relaxed),
        LET_GO[Why::Idle as usize].load(Relaxed),
        LET_GO[Why::Memory as usize].load(Relaxed),
        LET_GO[Why::Extra as usize].load(Relaxed),
        LET_GO[Why::Stopped as usize].load(Relaxed),
        BUSY.load(Relaxed),
        DUE.load(Relaxed),
        ms(DUE_US.load(Relaxed)),
        ms(DUE_LONGEST_US.swap(0, Relaxed)),
    )
}

#[cfg(test)]
mod tests {
    use super::{Ahead, HEAP, IDLE_MS, Job, QUIET_MS, RAM_FLOOR, Tight, Why, stop_making, switch_of, tight_of};

    const EASY: [Tight; 4] = [Tight { no_make: false, let_go: false }; 4];
    const UNKNOWN: [Option<bool>; 4] = [None; 4];

    fn ample(kind: usize, is: bool) -> [Option<bool>; 4] {
        let mut a = UNKNOWN;
        a[kind] = Some(is);
        a
    }

    fn made(a: &mut Ahead<u32>, kind: usize, heap: u32, now: u64) {
        assert_eq!(a.next(now, EASY, UNKNOWN), Job::Make(kind));
        assert_eq!(a.made(kind, heap, now), None);
    }

    #[test]
    fn the_switch_is_off_unless_set_on() {
        assert!(!switch_of(None));
        for off in ["", "0", "off", "false", "no", "2", "maybe"] {
            assert!(!switch_of(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "ON", " true\n", "yes"] {
            assert!(switch_of(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn with_no_spare_the_take_gets_none_and_nothing_is_wanted() {
        let mut a = Ahead::<u32>::new();
        assert_eq!(a.hand(0), None);
        assert_eq!(a.next(0, EASY, UNKNOWN), Job::Wait);
        assert_eq!(a.held_mask(), 0);
        assert_eq!(a.deaf_mask(0), 0);
    }

    #[test]
    fn low_room_asks_for_one_spare_which_is_handed_over_once_and_refilled() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        assert!(!a.ask(0, false, 0), "asked once");
        assert_eq!(a.deaf_mask(0), 0b0001);
        made(&mut a, 0, 7, 10);
        assert_eq!(a.held_mask(), 0b0001);
        assert!(!a.ask(0, true, 11), "one held: no second");
        assert_eq!(a.next(20, EASY, UNKNOWN), Job::Wait, "at most one per kind");
        assert_eq!(a.hand(0), Some(7));
        assert_eq!(a.hand(0), None, "handed over once");
        assert_eq!(a.next(30, EASY, UNKNOWN), Job::Make(0), "the refill");
    }

    #[test]
    fn kinds_are_apart() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(1, false, 0));
        made(&mut a, 1, 5, 0);
        assert_eq!(a.hand(0), None);
        assert_eq!(a.hand(2), None);
        assert_eq!(a.hand(1), Some(5));
    }

    #[test]
    fn a_take_while_one_is_made_gets_none_and_the_heap_is_held_after() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        assert_eq!(a.next(0, EASY, UNKNOWN), Job::Make(0));
        assert_eq!(a.hand(0), None, "being made: the take makes its own");
        assert!(!a.ask(0, true, 1), "being made: not asked again");
        assert_eq!(a.next(1, EASY, UNKNOWN), Job::Wait);
        assert_eq!(a.made(0, 3, 2), None);
        assert_eq!(a.hand(0), Some(3));
    }

    #[test]
    fn a_heap_made_where_one_is_held_is_given_back_to_be_let_go() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        made(&mut a, 0, 1, 0);
        a.slots[0].making = true;
        assert_eq!(a.made(0, 2, 1), Some(2));
        assert!(!a.slots[0].making);
        assert_eq!(a.hand(0), Some(1));
    }

    #[test]
    fn a_spare_is_kept_while_room_is_short_and_let_go_after_a_minute_of_ample_room() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        made(&mut a, 0, 9, 1_000);
        // Not known, or short: kept however long; short restarts the minute.
        assert_eq!(a.next(1_000 + 10 * IDLE_MS, EASY, UNKNOWN), Job::Wait);
        let short_at = 2_000 + 10 * IDLE_MS;
        assert_eq!(a.next(short_at, EASY, ample(0, false)), Job::Wait);
        assert_eq!(a.next(short_at + IDLE_MS - 1, EASY, ample(0, true)), Job::Wait);
        assert_eq!(a.next(short_at + IDLE_MS, EASY, ample(1, true)), Job::Wait, "another kind's room");
        assert_eq!(a.next(short_at + IDLE_MS, EASY, ample(0, true)), Job::LetGo(vec![(0, 9, Why::Idle)]));
        assert_eq!(a.held_mask(), 0);
        // Not quiet: the next low room asks again.
        assert_eq!(a.deaf_mask(short_at + IDLE_MS), 0);
        assert!(a.ask(0, false, short_at + IDLE_MS + 1));
    }

    #[test]
    fn short_memory_lets_spares_go_makes_none_and_quiets_low_room_asks_for_a_while() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        assert!(a.ask(1, false, 0));
        made(&mut a, 0, 1, 0);
        made(&mut a, 1, 2, 0);
        let mut tight = EASY;
        tight[1].let_go = true;
        assert_eq!(a.next(5, tight, UNKNOWN), Job::LetGo(vec![(1, 2, Why::Memory)]));
        assert_eq!(a.hand(0), Some(1), "the other kind keeps its own");
        assert!(!a.ask(1, false, 6), "quiet");
        assert_eq!(a.deaf_mask(6) & 0b0010, 0b0010);
        assert_eq!(a.deaf_mask(5 + QUIET_MS) & 0b0010, 0, "the quiet ends");
        // Wanted (the refill of kind 0), but no room: dropped, and quiet.
        tight[0].no_make = true;
        assert_eq!(a.next(10, tight, UNKNOWN), Job::Wait);
        assert!(!a.slots[0].wanted);
        assert!(!a.ask(0, false, 11));
        assert!(a.ask(0, false, 10 + QUIET_MS), "asked again once the quiet is over");
        a.slots[0].wanted = false;
        a.slots[0].quiet_until = 100;
        assert!(a.ask(0, true, 12), "a heap made when due ends the quiet");
        assert_eq!(a.next(13, EASY, UNKNOWN), Job::Make(0));
    }

    #[test]
    fn a_hand_over_ends_the_quiet() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        made(&mut a, 0, 1, 0);
        a.slots[0].quiet_until = 50;
        assert_eq!(a.hand(0), Some(1));
        assert_eq!(a.slots[0].quiet_until, 0);
    }

    #[test]
    fn a_stop_lets_every_spare_go_and_nothing_more_is_made_or_handed() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(0, false, 0));
        assert!(a.ask(3, false, 0));
        made(&mut a, 0, 1, 0);
        assert_eq!(a.next(0, EASY, UNKNOWN), Job::Make(3));
        let mut gone = a.stop();
        gone.sort();
        assert_eq!(gone, vec![(0, 1)]);
        assert_eq!(a.made(3, 4, 1), Some(4), "made after the stop: let go");
        assert_eq!(a.hand(0), None);
        assert!(!a.ask(0, true, 2));
        assert_eq!(a.next(2, EASY, UNKNOWN), Job::Wait);
        assert_eq!(a.deaf_mask(2), 0b1111);
    }

    #[test]
    fn a_failed_make_can_be_asked_again() {
        let mut a = Ahead::<u32>::new();
        assert!(a.ask(2, false, 0));
        assert_eq!(a.next(0, EASY, UNKNOWN), Job::Make(2));
        a.failed(2);
        assert!(a.ask(2, false, 1));
        assert_eq!(a.next(1, EASY, UNKNOWN), Job::Make(2));
    }

    #[test]
    fn heaps_not_made_stop_the_thread_after_three_more_tries_or_at_once_on_removal() {
        assert!(!stop_making(1, false));
        assert!(!stop_making(3, false));
        assert!(stop_making(4, false));
        assert!(stop_making(1, true));
    }

    #[test]
    fn memory_lines() {
        let card = |room| tight_of(room, None)[0];
        assert_eq!(card(None), Tight::default(), "no figures: as without spares, nothing held back");
        assert_eq!(card(Some(HEAP)), Tight::default());
        assert_eq!(card(Some(HEAP - 1)), Tight { no_make: true, let_go: false });
        assert_eq!(card(Some(0)), Tight { no_make: true, let_go: true });
        let pc = |free| tight_of(Some(0), free)[1];
        assert_eq!(pc(None), Tight::default());
        assert_eq!(pc(Some(RAM_FLOOR + HEAP)), Tight::default());
        assert_eq!(pc(Some(RAM_FLOOR + HEAP - 1)), Tight { no_make: true, let_go: false });
        assert_eq!(pc(Some(RAM_FLOOR - 1)), Tight { no_make: true, let_go: true });
        let all = tight_of(Some(0), Some(RAM_FLOOR * 4));
        assert!(all[0].let_go && !all[1].let_go && !all[2].let_go && !all[3].let_go);
    }
}
