//! The small host copies of `crate::shadow` packed into heaps they share.
//! Ported from a fork of this layer (GPL-3.0-or-later).
//!
//! A copy of memory the GPU owns and a buffer object's copy (`Shadow`'s
//! `owned_copy` and `uploaded_copy`) are buffers of their bytes on 64 KiB,
//! most of them 64 KiB. Made committed, each takes an allocation of its own
//! on an AMD card of at least [`SLAB`] bytes: a Radeon Memory Visualizer
//! trace of a 6-minute drive (RX 6600 XT, 8 GB, driver 26.11.2) had 5,770
//! such copies alive in 256 KiB allocations each, 1.4 GB of the card's
//! memory for 361 MB of copies. Their pool counts them at 64 KiB
//! (`crate::hostmem`), so the rest was memory nothing named.
//!
//! Here a copy of up to [`MOST`] bytes is placed in a heap of [`SLAB`]
//! bytes of the card's memory, buffers only, from the heap's first byte up:
//! four copies of 64 KiB to a heap. A place is used once. The heap is new
//! and made zeroed, so a copy placed in it is zeroed as a committed one is,
//! with no clear. A heap a copy no longer fits into is let go here; each
//! copy placed in it holds it (private data), so it goes with the last of
//! them, and the pool counts it whole until then.
//!
//! Copies come and go by the thousand a minute, and a heap stays as long as
//! any of its copies: replaying the trace's copies, heaps of 256 KiB held
//! 421 MB at its end, of 1 MiB 530, of 16 MiB 1,264 (1,488 committed).
//!
//! Making a heap waits for the card: its memory is zeroed and made resident
//! on the card's paging queue, which is busy while the title makes many
//! textures and buffers at once (opening the phone: frames of 150 to 270
//! ms with the card idle and the recording threads in `CreateHeap`). So a
//! thread, started at the first place, keeps [`spares_kept`] heaps made
//! ahead ([`make_spares`]), and a heap due is one of them; only where none
//! is ready is one made on the recording thread. A spare is as new and as
//! zeroed as a heap made when due: no copy was placed in it before. The
//! pool counts a spare from when it is made, 4 MiB of the card's memory
//! unless said.
//!
//! Packing saves memory and nothing else, so it is for a card short of it
//! (`crate::cardmem::pack_copies`); elsewhere every copy is made committed
//! as before. A copy that cannot be placed is made committed too.
//!
//! Lock order: [`FILLING`] is taken with no lock of `crate::shadow`'s held,
//! and nothing is called under it: a heap is made with it let go, by the
//! thread making spares as by a recording thread.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

use crate::hostmem::Pool;

/// A heap's bytes: what an AMD driver gives a committed buffer of 64 KiB.
pub(crate) const SLAB: u64 = 256 << 10;
/// The largest copy packed. One of a whole heap's bytes saves nothing.
pub(crate) const MOST: u64 = SLAB - STEP;
/// The step a buffer is placed on in a heap
/// (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where the next copy goes in the heap being filled.
#[derive(Debug, Default)]
struct Cutter {
    used: u64,
}

impl Cutter {
    /// The offset of a copy of `size` bytes in the heap, from where the
    /// last copy ended; `None` where it does not fit (a new heap is due).
    fn cut(&mut self, size: u64) -> Option<u64> {
        // Bounded before rounding: a size near `u64::MAX` would overflow.
        if size > MOST {
            return None;
        }
        let size = size.max(1).next_multiple_of(STEP);
        let at = self.used;
        if at + size > SLAB {
            return None;
        }
        self.used = at + size;
        Some(at)
    }
}

/// Whether a copy of `size` bytes is one to pack. `MOST` is on a step, so a
/// size up to it stays up to it once rounded; nothing is rounded here, so a
/// size near `u64::MAX` cannot overflow.
fn packed(size: u64) -> bool {
    size <= MOST
}
const _: () = assert!(MOST % STEP == 0);

/// The heap being filled.
struct Filling<H> {
    heap: H,
    cutter: Cutter,
}

/// The heap being filled and the spares: heaps made, no copy placed in
/// them yet.
struct Packing<H = ID3D12Heap> {
    filling: Option<Filling<H>>,
    spares: Vec<H>,
}

static FILLING: Mutex<Packing> = Mutex::new(Packing { filling: None, spares: Vec::new() });

/// Rung where a spare was taken: [`make_spares`] makes another.
static TAKEN: Condvar = Condvar::new();

fn packing() -> MutexGuard<'static, Packing> {
    FILLING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Copies placed in heaps here, heaps made, and copies made committed for a
/// place refused.
static PLACED: AtomicU64 = AtomicU64::new(0);
static HEAPS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Heaps taken from the spares, heaps made on a recording thread for want
/// of one, and the longest of those makings since the last line, in
/// microseconds.
static FROM_SPARES: AtomicU64 = AtomicU64::new(0);
static MADE_DUE: AtomicU64 = AtomicU64::new(0);
static LONGEST_DUE_US: AtomicU64 = AtomicU64::new(0);

/// What [`place`] does next, with [`FILLING`] held ([`next`]).
#[derive(Debug, PartialEq)]
enum Step<H> {
    /// The copy goes in `heap` at `offset`; `spare` where the heap was taken
    /// from the spares. `full` is the heap filled until then, let go once
    /// the lock is: with its copies gone, that destroys it.
    At { heap: H, offset: u64, spare: bool, full: Option<H> },
    /// No room, and no heap made or spare to fill next: one is made with
    /// the lock let go.
    Make,
}

/// Where a copy of `size` bytes goes: in the heap being filled where it has
/// room, else in `made` (a heap made for it) or a spare, which is filled
/// next. A heap made while another was put in to be filled is kept as a
/// spare, not let go. `None` where no heap takes the size (`place` makes
/// none for it).
fn next<H: Clone>(packing: &mut Packing<H>, made: &mut Option<H>, size: u64) -> Option<Step<H>> {
    if let Some(f) = packing.filling.as_mut()
        && let Some(offset) = f.cutter.cut(size)
    {
        packing.spares.extend(made.take());
        return Some(Step::At { heap: f.heap.clone(), offset, spare: false, full: None });
    }
    let mut cutter = Cutter::default();
    let offset = cutter.cut(size)?;
    let (heap, spare) = match made.take() {
        Some(heap) => (heap, false),
        None => match packing.spares.pop() {
            Some(heap) => (heap, true),
            None => return Some(Step::Make),
        },
    };
    let full = packing.filling.replace(Filling { heap: heap.clone(), cutter }).map(|f| f.heap);
    Some(Step::At { heap, offset, spare, full })
}

/// A place for a copy of `size` bytes: a heap and the offset in it. A spare
/// heap where the one being filled has no room, else one made here.
fn place(size: u64) -> Option<(ID3D12Heap, u64)> {
    static MAKER: std::sync::Once = std::sync::Once::new();
    let kept = spares_kept();
    if kept > 0 {
        MAKER.call_once(|| start_maker(kept));
    }
    let mut made = None;
    loop {
        // The guard goes at the end of the statement: nothing below is called under it.
        let step = next(&mut packing(), &mut made, size)?;
        match step {
            Step::At { heap, offset, spare, full } => {
                drop(full);
                if spare {
                    FROM_SPARES.fetch_add(1, Relaxed);
                    TAKEN.notify_one();
                }
                return Some((heap, offset));
            }
            Step::Make => {
                let began = std::time::Instant::now();
                made = Some(new_heap(crate::host::host()?)?);
                MADE_DUE.fetch_add(1, Relaxed);
                LONGEST_DUE_US.fetch_max(began.elapsed().as_micros() as u64, Relaxed);
            }
        }
    }
}

/// A new heap for copies, made zeroed and counted in the copies' pool;
/// `None` where the host gives none (it says why).
#[track_caller]
fn new_heap(host: &crate::host::Host) -> Option<ID3D12Heap> {
    let heap = host.buffer_heap(Pool::Copies, SLAB)?;
    crate::host::name(&heap, || "small host copies, a heap of them".to_owned());
    if HEAPS.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            slab = SLAB,
            most = MOST,
            "host copies: copies of up to {} KiB packed into heaps of {} KiB of the card's memory they share \
             (an AMD card with a budget under the share line, or VICITY_PACK_COPIES=1)",
            MOST >> 10,
            SLAB >> 10
        );
    }
    Some(heap)
}

/// Spares kept made ahead where `VICITY_COPY_HEAP_SPARES` is not set (or not
/// a number): 4 MiB of the card's memory.
const SPARES: usize = 16;
/// The most spares kept, whatever `VICITY_COPY_HEAP_SPARES` asks for: 64 MiB
/// of the card's memory.
const SPARES_MOST: usize = 256;

/// The spare heaps kept made ahead: `VICITY_COPY_HEAP_SPARES`, else
/// [`SPARES`], held to [`SPARES_MOST`] (said once). 0 makes none ahead: each
/// heap is made when due.
fn spares_kept() -> usize {
    static KEPT: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
        let asked = spares_of(std::env::var("VICITY_COPY_HEAP_SPARES").ok().as_deref());
        if asked > SPARES_MOST {
            tracing::warn!(
                asked,
                kept = SPARES_MOST,
                "host copies: VICITY_COPY_HEAP_SPARES asks for more heaps made ahead than {SPARES_MOST} (64 MiB of \
                 the card's memory): {SPARES_MOST} are"
            );
        }
        asked.min(SPARES_MOST)
    });
    *KEPT
}

/// The spares `VICITY_COPY_HEAP_SPARES` set to `set` asks for, not yet held
/// to [`SPARES_MOST`]: a number (any past the largest `usize` as the largest),
/// else [`SPARES`].
fn spares_of(set: Option<&str>) -> usize {
    let Some(set) = set.map(str::trim) else { return SPARES };
    match set.parse::<usize>() {
        Ok(n) => n,
        // Too large: digits only, after a sign or none (`parse` says so at the
        // first digit that overflows, before it looks at what follows).
        Err(e)
            if *e.kind() == std::num::IntErrorKind::PosOverflow
                && set.strip_prefix('+').unwrap_or(set).bytes().all(|b| b.is_ascii_digit()) =>
        {
            usize::MAX
        }
        Err(_) => SPARES,
    }
}

/// Starts [`make_spares`] on a thread of its own.
fn start_maker(kept: usize) {
    let thread = std::thread::Builder::new().name("vicity-copyheap-spares".into());
    match thread.spawn(move || make_spares(kept)) {
        Ok(_) => tracing::info!(
            kept,
            "host copies: {kept} heaps for copies kept made ahead, off the recording threads \
             (VICITY_COPY_HEAP_SPARES)"
        ),
        Err(e) => tracing::warn!(error = %e, "host copies: no thread to make heaps ahead: each is made when due"),
    }
}

/// Times [`make_spares`] tries again, one after another, a heap it could not
/// make (the card's memory may be short for a moment), [`SPARE_PAUSE`] apart.
const SPARE_RETRIES: u32 = 3;
const SPARE_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether [`make_spares`] stops after `failed` heaps in a row not made: past
/// [`SPARE_RETRIES`] tries again, or at once where the device is removed
/// (`gone`), which no try gets back.
fn stop_making(failed: u32, gone: bool) -> bool {
    gone || failed > SPARE_RETRIES
}

/// Keeps `kept` spares made: makes one while there are fewer, with no lock
/// held, and sleeps while there are as many. A heap not made is tried again
/// ([`stop_making`]); where the tries end, so does this (said once): heaps are
/// made when due from then on.
fn make_spares(kept: usize) {
    let Some(host) = crate::host::host() else { return };
    let mut failed = 0;
    loop {
        {
            let mut packing = packing();
            while packing.spares.len() >= kept {
                packing = TAKEN.wait(packing).unwrap_or_else(|e| e.into_inner());
            }
        }
        let Some(heap) = new_heap(host) else {
            failed += 1;
            let gone = crate::host::device_gone();
            if stop_making(failed, gone) {
                tracing::warn!(
                    tries = failed,
                    device_removed = gone,
                    "host copies: a heap could not be made ahead: none are from now on, each is made when due"
                );
                return;
            }
            std::thread::sleep(SPARE_PAUSE);
            continue;
        };
        failed = 0;
        packing().spares.push(heap);
    }
}

/// The buffer of a copy of `size` bytes, placed by `make` in a heap shared
/// with other copies at the offset given, where copies are packed
/// (`crate::cardmem::pack_copies`) and it is small enough. `None` where it
/// is not packed: the caller makes it committed.
pub(crate) fn buffer(size: u64, make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>) -> Option<ID3D12Resource> {
    if !packed(size) || !crate::cardmem::pack_copies() {
        return None;
    }
    let placed = place(size).and_then(|(heap, offset)| make(&heap, offset).filter(|buffer| hold(buffer, &heap)));
    match placed {
        Some(_) => PLACED.fetch_add(1, Relaxed),
        None => REFUSED.fetch_add(1, Relaxed),
    };
    placed
}

/// Copies placed, heaps made, places refused, heaps taken from the spares
/// and heaps made on a recording thread, since the start; then the longest
/// of those makings since the last call, in microseconds (for the copies'
/// line, `crate::host`).
pub(crate) fn counts() -> [u64; 6] {
    [
        PLACED.load(Relaxed),
        HEAPS.load(Relaxed),
        REFUSED.load(Relaxed),
        FROM_SPARES.load(Relaxed),
        MADE_DUE.load(Relaxed),
        LONGEST_DUE_US.swap(0, Relaxed),
    ]
}

/// `buffer`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// buffer go and makes the copy committed.
fn hold(buffer: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // {3C7B1E52-9A40-4F0D-8B6E-2D5A91C0F7A3}
    const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x3c7b1e52_9a40_4f0d_8b6e_2d5a91c0f7a3);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the buffer.
    match unsafe { buffer.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "host copies: a copy placed in a shared heap could not be made to hold it: made committed (said once)")
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cutter, Filling, MOST, Packing, SLAB, SPARES, SPARES_MOST, Step, next, packed, spares_of, stop_making};

    const K64: u64 = 64 << 10;

    /// `VICITY_COPY_HEAP_SPARES`: a number as it is (held to the most by `spares_kept`), one too large for a
    /// `usize` as the largest, and 16 where it is not set or not a number.
    #[test]
    fn spares_asked_for_are_read_and_too_many_are_the_most() {
        assert_eq!(spares_of(None), SPARES);
        assert_eq!(spares_of(Some("0")), 0);
        assert_eq!(spares_of(Some(" 32\n")), 32);
        assert_eq!(spares_of(Some("100000")), 100_000);
        assert_eq!(spares_of(Some("99999999999999999999999")), usize::MAX);
        assert_eq!(spares_of(Some("+99999999999999999999999")), usize::MAX);
        for not in ["", "-1", "many", "8 heaps", "-99999999999999999999999", "99999999999999999999999x"] {
            assert_eq!(spares_of(Some(not)), SPARES, "{not:?}");
        }
        assert_eq!((SPARES, SPARES_MOST), (16, 256));
        assert_eq!(spares_of(Some("100000")).min(SPARES_MOST), 256);
    }

    /// A heap not made ahead is tried again three times, and not at all once the device is removed.
    #[test]
    fn a_heap_not_made_ahead_is_tried_three_times_more_unless_the_device_is_gone() {
        assert!(!stop_making(1, false));
        assert!(!stop_making(3, false));
        assert!(stop_making(4, false));
        assert!(stop_making(1, true));
    }

    fn at(heap: u32, offset: u64, spare: bool, full: Option<u32>) -> Option<Step<u32>> {
        Some(Step::At { heap, offset, spare, full })
    }

    fn empty() -> Packing<u32> {
        Packing { filling: None, spares: Vec::new() }
    }

    #[test]
    fn with_no_heap_to_fill_a_spare_is_taken_else_one_is_made() {
        let mut p = empty();
        assert_eq!(next(&mut p, &mut None, K64), Some(Step::Make));
        assert!(p.filling.is_none() && p.spares.is_empty());

        p.spares = vec![1, 2];
        assert_eq!(next(&mut p, &mut None, K64), at(2, 0, true, None));
        assert_eq!(p.spares, vec![1]);
        assert_eq!(next(&mut p, &mut None, K64), at(2, K64, false, None), "the spare taken is filled next");
    }

    #[test]
    fn the_heap_filled_is_used_up_before_a_spare_and_each_place_once() {
        let mut p = empty();
        p.spares = vec![7];
        p.filling = Some(Filling { heap: 3, cutter: Cutter::default() });
        for i in 0..4 {
            assert_eq!(next(&mut p, &mut None, K64), at(3, i * K64, false, None));
        }
        assert_eq!(p.spares, vec![7]);
        assert_eq!(next(&mut p, &mut None, K64), at(7, 0, true, Some(3)), "a new heap from its first byte");
        assert!(p.spares.is_empty());
        assert_eq!(next(&mut p, &mut None, 3 * K64), at(7, K64, false, None));
        assert_eq!(next(&mut p, &mut None, K64), Some(Step::Make));
    }

    #[test]
    fn a_heap_made_for_a_copy_is_filled_before_the_spares() {
        let mut p = empty();
        p.spares = vec![1];
        let mut made = Some(9);
        assert_eq!(next(&mut p, &mut made, K64), at(9, 0, false, None));
        assert_eq!(made, None);
        assert_eq!(p.spares, vec![1]);
    }

    #[test]
    fn a_heap_made_while_another_was_put_in_is_kept_as_a_spare() {
        // Another thread put heap 4 in while this one made heap 9.
        let mut p = empty();
        p.filling = Some(Filling { heap: 4, cutter: Cutter::default() });
        let mut made = Some(9);
        assert_eq!(next(&mut p, &mut made, K64), at(4, 0, false, None));
        assert_eq!(made, None);
        assert_eq!(p.spares, vec![9], "kept, not let go");

        // Where the heap put in has no room for it, the one made is filled.
        let mut p = empty();
        let mut cutter = Cutter::default();
        assert_eq!(cutter.cut(3 * K64), Some(0));
        p.filling = Some(Filling { heap: 4, cutter });
        let mut made = Some(9);
        assert_eq!(next(&mut p, &mut made, 2 * K64), at(9, 0, false, Some(4)));
        assert!(p.spares.is_empty());
        assert_eq!(next(&mut p, &mut None, K64), at(9, 2 * K64, false, None), "the heap made replaced the full one");
    }

    #[test]
    fn a_size_no_heap_takes_takes_no_spare() {
        let mut p = empty();
        p.spares = vec![1];
        assert_eq!(next(&mut p, &mut None, SLAB), None);
        assert_eq!(next(&mut p, &mut None, u64::MAX), None);
        assert_eq!(p.spares, vec![1]);
        assert!(p.filling.is_none());
    }

    #[test]
    fn four_copies_of_64_kib_fill_a_heap_and_a_fifth_needs_another() {
        let mut c = Cutter::default();
        assert_eq!(c.cut(K64), Some(0));
        assert_eq!(c.cut(K64), Some(K64));
        assert_eq!(c.cut(K64), Some(2 * K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn copies_are_placed_on_64_kib_and_never_past_the_heap() {
        let mut c = Cutter::default();
        // A copy's size is on 64 KiB; anything less takes a whole step.
        assert_eq!(c.cut(1), Some(0));
        assert_eq!(c.cut(K64 + 1), Some(K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(1), None);

        let mut c = Cutter::default();
        assert_eq!(c.cut(3 * K64), Some(0));
        assert_eq!(c.cut(2 * K64), None, "no room left: a new heap");
        assert_eq!(c.cut(K64), Some(3 * K64), "what fits still goes in");
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn only_copies_smaller_than_a_heap_are_packed() {
        assert!(packed(0));
        assert!(packed(K64));
        assert!(packed(MOST));
        assert!(!packed(MOST + 1));
        assert!(!packed(SLAB));
        assert!(!packed(16 << 20));
        assert_eq!(Cutter::default().cut(SLAB), None);
    }

    #[test]
    fn sizes_near_the_largest_u64_are_refused_without_overflow() {
        // Rounding these up to 64 KiB would overflow (the second is the
        // first that does; the third is the last step below it).
        for size in [u64::MAX, u64::MAX - K64 + 2, u64::MAX - K64 + 1] {
            assert!(!packed(size), "{size:#x}");
            assert_eq!(Cutter::default().cut(size), None, "{size:#x}");
            let mut c = Cutter::default();
            assert_eq!(c.cut(K64), Some(0));
            assert_eq!(c.cut(size), None, "{size:#x}");
            assert_eq!(c.cut(K64), Some(K64), "a refused size leaves the heap as it was");
        }
    }
}
