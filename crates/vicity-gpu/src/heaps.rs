//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap for up to a minute. Low system RAM shortens the wait for RAM-backed heaps
//! (idle spare release ported from a fork of this layer, GPL-3.0-or-later).
//! A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self == Kind::Card { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == HEAP
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// Said once: no more heaps of this kind can be made.
    refused: bool,
    /// The one empty spare heap and the timestamp (`now_ms`) when its final piece was returned.
    spare: Option<(usize, u64)>,
    /// Empty heaps [`trim_empty`] took out of the table and gave to the
    /// release thread, each with when (`now_ms`), not yet released: taken
    /// back by [`take`] before it makes a heap ([`Trimmed`]).
    pending: Vec<(Heap, u64)>,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; 4]> = Mutex::new([
    Pool { heaps: Vec::new(), refused: false, spare: None, pending: Vec::new() },
    Pool { heaps: Vec::new(), refused: false, spare: None, pending: Vec::new() },
    Pool { heaps: Vec::new(), refused: false, spare: None, pending: Vec::new() },
    Pool { heaps: Vec::new(), refused: false, spare: None, pending: Vec::new() },
]);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Heaps made since the start, by [`Kind`], and the kinds refused one (a
/// bit each, as `Pool::refused`): read with no lock, for the memory line
/// ([`made`]).
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static REFUSED: AtomicU32 = AtomicU32::new(0);

fn pools() -> std::sync::MutexGuard<'static, [Pool; 4]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let reclaimed: Vec<(usize, Heap, u64)>;
    {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            let heap = h.heap.clone();
            if pool.spare.is_some_and(|(slot, _)| slot == i) {
                pool.spare = None;
            }
            return Some((heap, i, at));
        }
        // An empty heap trimmed and not yet released is this kind's again
        // (module comment, "Trimmed heaps"): no heap is made for it.
        if let Some((mut h, since)) = pool.pending.pop() {
            pending_ended(since);
            TRIMS[1].fetch_add(1, Ordering::Relaxed);
            let heap = h.heap.clone();
            h.free.clear();
            if HEAP > len {
                h.free.insert(len, HEAP - len);
            }
            h.free_bytes = HEAP - len;
            let number = install(pool, h);
            return Some((heap, number, 0));
        }
        if pool.refused {
            return None;
        }
        // Every other trimmed heap still waiting goes now, here, before a
        // heap is made: as it went before the sweep returned.
        reclaimed = pools.iter_mut().enumerate().flat_map(|(k, p)| p.pending.drain(..).map(move |(h, since)| (k, h, since))).collect();
    }
    // A trimmed heap the release thread took out is released before this
    // goes on ([`DROPPING`]), and those still waiting are released here.
    drop(DROPPING.lock().unwrap_or_else(|e| e.into_inner()));
    for (k, h, since) in reclaimed {
        pending_ended(since);
        TRIMS[2].fetch_add(1, Ordering::Relaxed);
        release(k, h);
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: match kind {
            Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    #[cfg(test)]
    let made = if REFUSE_FOR_TEST.load(Ordering::Relaxed) {
        Err(windows::Win32::Foundation::E_OUTOFMEMORY.into())
    } else {
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }
    };
    #[cfg(not(test))]
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.ok().and(heap) else {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if !pool.refused {
            pool.refused = true;
            REFUSED.fetch_or(1 << kind as u32, Ordering::Relaxed);
            tracing::warn!(kind = kind as usize, "no heap for placed buffers: buffers of this kind are committed from now on");
        }
        return None;
    };
    MADE[kind as usize].fetch_add(1, Ordering::Relaxed);
    crate::made::at("heap of placed buffers", HEAP);
    crate::hostmem::heap_of_pieces(kind.place(), HEAP);
    crate::residency::set_heap(
        device,
        &heap,
        if kind == Kind::Card { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let mut free = BTreeMap::new();
    if HEAP > len {
        free.insert(len, HEAP - len);
    }
    let made = Heap { heap: heap.clone(), free, free_bytes: HEAP - len };
    let mut pools = pools();
    let number = install(&mut pools[kind as usize], made);
    Some((heap, number, 0))
}

/// Puts `made` in `pool`'s table, in the first free number: its number.
fn install(pool: &mut Pool, made: Heap) -> usize {
    match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            RECREATED.fetch_add(1, Ordering::Relaxed);
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    }
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: usize, heap: usize, mut at: u64, mut len: u64) {
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        if !h.empty() {
            return;
        }
        if pool.spare.is_some() {
            pool.heaps[heap].take()
        } else {
            pool.spare = Some((heap, crate::host::now_ms()));
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    if let Some(h) = released {
        release(kind, h);
    }
}

/// Releases every empty heap across all buffer pools instead of keeping one
/// spare per kind (`VICITY_OVERBUDGET_RECLAIM`, the card over its budget).
/// Ported from a fork of this layer, GPL-3.0-or-later.
pub(crate) fn trim_empty() -> (usize, u64) {
    let mut trimmed = Vec::new();
    {
        let now = crate::host::now_ms();
        let mut pools = pools();
        for (kind, pool) in pools.iter_mut().enumerate() {
            for (i, slot) in pool.heaps.iter_mut().enumerate() {
                if slot.as_ref().is_some_and(Heap::empty)
                    && let Some(h) = slot.take()
                {
                    if pool.spare.is_some_and(|(s, _)| s == i) {
                        pool.spare = None;
                    }
                    pool.pending.push((h, now));
                    trimmed.push(kind);
                }
            }
        }
    }
    let count = trimmed.len();
    TRIMS[0].fetch_add(count as u64, Ordering::Relaxed);
    // Given with the lock let go: a give may drop here (the thread off).
    for kind in trimmed {
        crate::release::release(Trimmed { kind });
    }
    (count, count as u64 * HEAP)
}

/// **Trimmed heaps.** A heap [`trim_empty`] takes out waits in its pool's
/// `pending` and the release thread (`crate::release`) is given one of
/// these for it: its drop releases a heap of `kind` still waiting there, if
/// one is (the sweep that trims runs before a submission, and a heap's
/// release waits behind the card's paging). Until then the heap is not
/// gone, so [`take`] does not make a heap while one waits: one of its kind
/// is taken back into the table, empty, and the others are released on the
/// taking thread first, as they were before the sweep returned. A heap the
/// thread took out is released under [`DROPPING`], which `take` waits for
/// before it makes a heap. So a take never finds less memory than where the
/// sweep released them itself. Every piece of a waiting heap is free and
/// its number is free for the next heap: nothing reaches it but these two.
struct Trimmed {
    kind: usize,
}

impl Drop for Trimmed {
    fn drop(&mut self) {
        // DROPPING, then POOLS (let go before the release).
        let _dropping = DROPPING.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = {
            let mut pools = pools();
            let pending = &mut pools[self.kind].pending;
            (!pending.is_empty()).then(|| pending.remove(0))
        };
        if let Some((heap, since)) = waiting {
            pending_ended(since);
            release(self.kind, heap);
        }
    }
}

/// Held by a [`Trimmed`]'s drop from the moment it takes its heap out of
/// `pending` until the heap is released: [`take`] locks it, holding no lock
/// of this file's, before it makes a heap (a caller may hold its own, as
/// `crate::sparse`'s registry: nothing done under this one takes those).
/// Under it only `POOLS` is taken, and let go before the release of one
/// empty heap, which takes no lock of the layer's.
static DROPPING: Mutex<()> = Mutex::new(());

/// Trimmed heaps: given to the release thread, taken back into the table by
/// a take, released on a taking thread before it made a heap; and the
/// longest a heap waited (ms) since [`trimmed`] was last read.
static TRIMS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static LONGEST_PENDING_MS: AtomicU64 = AtomicU64::new(0);

/// A trimmed heap given at `since` (`now_ms`) has stopped waiting.
fn pending_ended(since: u64) {
    LONGEST_PENDING_MS.fetch_max(crate::host::now_ms().saturating_sub(since), Ordering::Relaxed);
}

/// Trimmed heaps since the start: given to the release thread, taken back
/// for a take, released by a take before it made a heap; and the longest
/// one waited (ms) since the last call. No line of this file says them yet.
#[allow(dead_code)]
pub(crate) fn trimmed() -> [u64; 4] {
    [
        TRIMS[0].load(Ordering::Relaxed),
        TRIMS[1].load(Ordering::Relaxed),
        TRIMS[2].load(Ordering::Relaxed),
        LONGEST_PENDING_MS.swap(0, Ordering::Relaxed),
    ]
}

/// Makes the next heaps fail to be made (tests: a heap the card has no room
/// for).
#[cfg(test)]
static REFUSE_FOR_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Releases `heap`, then counts it gone: the accounts never say it is gone
/// while its release is still under way.
fn release(kind: usize, heap: Heap) {
    let place = if kind == Kind::Card as usize { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc };
    drop(heap);
    crate::hostmem::heap_of_pieces_gone(place, HEAP);
    COUNT[3].fetch_add(1, Ordering::Relaxed);
}

static IDLE_RELEASES: AtomicU64 = AtomicU64::new(0);
static RECREATED: AtomicU64 = AtomicU64::new(0);

/// New physical buffer heaps installed in slots vacated by a released heap of the same kind.
#[allow(dead_code)]
pub(crate) fn recreated() -> u64 {
    RECREATED.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub(crate) fn idle_releases() -> u64 {
    IDLE_RELEASES.load(Ordering::Relaxed)
}

/// Fast non-blocking check called from the submission sweep.
/// If `POOLS` is busy, returns `true` so the background worker checks on its own thread.
pub(crate) fn may_have_spare() -> bool {
    POOLS.try_lock().map_or(true, |pools| pools.iter().any(|pool| pool.spare.is_some()))
}

const NORMAL_SPARE_MS: u64 = 60_000;

pub(crate) fn ram_spare_ms(available: Option<u64>) -> u64 {
    let timeouts = if crate::memory_saver::enabled() {
        [20_000, 5_000, 2_000]
    } else {
        [NORMAL_SPARE_MS, 10_000, 2_000]
    };
    crate::host::ram_idle_ms(available, timeouts)
}

/// Releases empty spare heaps whose idle age exceeds their timeout.
/// RAM-backed heaps (`Upload`, `ReadBack`, `Shared`) scale against available Windows RAM;
/// `Card` keeps the 60 s timeout. Called from the background pipeline-blobs worker thread.
pub(crate) fn release_idle(now: u64, available: Option<u64>) {
    let ram_ms = ram_spare_ms(available);
    let released = {
        let mut pools = pools();
        std::array::from_fn::<_, 4, _>(|kind| {
            let pool = &mut pools[kind];
            let (index, since) = pool.spare?;
            let timeout = if kind == Kind::Card as usize { NORMAL_SPARE_MS } else { ram_ms };
            if now.saturating_sub(since) < timeout {
                return None;
            }
            pool.spare = None;
            pool.heaps[index].take()
        })
    };
    for (kind, heap) in released.into_iter().enumerate() {
        if let Some(heap) = heap {
            release(kind, heap);
            IDLE_RELEASES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > MOST {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// Of each kind: heaps held, their free bytes, the heaps wholly free, the
/// largest free piece. For a diagnostics line.
pub(crate) fn free_detail() -> [[u64; 4]; 4] {
    let pools = pools();
    std::array::from_fn(|kind| {
        let mut out = [0u64; 4];
        for h in pools[kind].heaps.iter().flatten() {
            out[0] += 1;
            out[1] += h.free_bytes;
            out[2] += u64::from(h.empty());
            out[3] = out[3].max(h.free.values().copied().max().unwrap_or(0));
        }
        out
    })
}

/// For the memory line (`crate::shadow::memory_line`), with no lock: heaps
/// made since the start by [`Kind`], heaps released since the start, and
/// the kinds refused a heap (bit `1 << kind`). A piece given back late (the
/// release thread behind, `crate::release`) leaves a take with no room, and
/// a heap is made on the taking thread, a driver call: the count says
/// whether it happened.
pub(crate) fn made() -> ([u64; 4], u64, u32) {
    (
        std::array::from_fn(|kind| MADE[kind].load(Ordering::Relaxed)),
        COUNT[3].load(Ordering::Relaxed),
        REFUSED.load(Ordering::Relaxed),
    )
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod trim_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    /// The tests here share the pools and hold the release thread: one at
    /// a time.
    static ONE: Mutex<()> = Mutex::new(());

    /// Held by the release thread's drop of a [`Hold`] until [`OPEN`].
    static OPEN: AtomicBool = AtomicBool::new(false);

    /// Given to the release thread: its drop holds it (as a slow
    /// destruction would) until the test opens it, 30 s at most.
    struct Hold;
    impl Drop for Hold {
        fn drop(&mut self) {
            let until = Instant::now() + Duration::from_secs(30);
            while !OPEN.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Opens the held thread and the made heaps again where it goes, a
    /// failed assertion too.
    struct Opens;
    impl Drop for Opens {
        fn drop(&mut self) {
            REFUSE_FOR_TEST.store(false, Ordering::Relaxed);
            OPEN.store(true, Ordering::Release);
        }
    }

    /// A device and the release thread held behind a [`Hold`]; `None`
    /// where no D3D12 device can be made or the thread does not run.
    fn held() -> Option<(ID3D12Device, Opens)> {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        if unsafe { D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device) }
            .is_err()
        {
            eprintln!("no D3D12 device: skipped");
            return None;
        }
        let device = device?;
        if !crate::release::running() {
            eprintln!("no release thread: skipped");
            return None;
        }
        OPEN.store(false, Ordering::Release);
        let opens = Opens;
        crate::release::release(Hold);
        Some((device, opens))
    }

    /// Waits until the release thread has dropped all that was given so far.
    fn drained() {
        let mark = crate::release::progress()[0];
        let until = Instant::now() + Duration::from_secs(20);
        while crate::release::progress()[1] < mark && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn waiting(kind: Kind) -> usize {
        pools()[kind as usize].pending.len()
    }

    fn table(kind: Kind) -> usize {
        pools()[kind as usize].heaps.iter().flatten().count()
    }

    /// Makes an empty heap of `kind` in the pool (a piece taken and given
    /// back), and trims every empty heap through the sweep's call.
    fn trim_one(device: &ID3D12Device, kind: Kind) -> usize {
        let tiles = tiles(device, kind, crate::hostmem::Pool::RayTracing, STEP).expect("a piece");
        drop(tiles);
        let (trimmed, bytes) = trim_empty();
        assert!(trimmed >= 1, "the emptied heap is trimmed");
        assert_eq!(bytes, trimmed as u64 * HEAP);
        trimmed
    }

    /// The sweep's trim with the release thread held behind a slow drop:
    /// the trimmed Card heap is not released yet (its release is the
    /// thread's), and a take that finds no room while no heap can be made
    /// (the card's memory short: the trimmed heap not yet gone) takes it
    /// back; a sparse chunk's tiles (`crate::sparse`'s call) then have room
    /// too, and the kind is never refused a heap.
    #[test]
    fn a_take_takes_back_a_trimmed_heap_the_release_thread_has_not_released() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some((device, opens)) = held() else { return };
        let released = COUNT[3].load(Ordering::Relaxed);
        let [_, back, ..] = trimmed();
        trim_one(&device, Kind::Card);
        assert_eq!(table(Kind::Card), 0, "no Card heap is left in the table");
        assert!(waiting(Kind::Card) >= 1, "the trimmed heap waits for the held thread");
        assert_eq!(COUNT[3].load(Ordering::Relaxed), released, "not released on the sweep's thread");
        REFUSE_FOR_TEST.store(true, Ordering::Relaxed);
        let replacement = tiles(&device, Kind::Card, crate::hostmem::Pool::RayTracing, STEP);
        assert!(replacement.is_some(), "the take is not refused");
        assert_eq!(trimmed()[1], back + 1, "the trimmed heap was taken back");
        let sparse = tiles(&device, Kind::Card, crate::hostmem::Pool::RayTracing, MOST);
        assert!(sparse.is_some(), "a sparse chunk's tiles are not refused");
        assert!(!pools()[Kind::Card as usize].refused, "Card heaps can still be made");
        assert_eq!(REFUSED.load(Ordering::Relaxed) & 1 << Kind::Card as u32, 0);
        REFUSE_FOR_TEST.store(false, Ordering::Relaxed);
        drop((replacement, sparse));
        drop(opens);
        drained();
    }

    /// With a Card heap trimmed and waiting behind the held thread, a take
    /// of another kind that must make a heap releases the waiting heap
    /// first, on its own thread, as the sweep did; the heap is made.
    #[test]
    fn a_take_that_makes_a_heap_first_releases_the_trimmed_heaps_still_waiting() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        // An empty Upload heap left by an earlier run of this test is
        // released first, the thread not held: the take below must make one.
        trim_empty();
        drained();
        let Some((device, opens)) = held() else { return };
        trim_one(&device, Kind::Card);
        assert_eq!((table(Kind::Upload), waiting(Kind::Upload)), (0, 0), "no Upload heap to take");
        let released = COUNT[3].load(Ordering::Relaxed);
        let [_, _, by_take, _] = trimmed();
        let waited = (0..4).map(|k| pools()[k].pending.len()).sum::<usize>();
        assert!(waited >= 1);
        let upload = tiles(&device, Kind::Upload, crate::hostmem::Pool::RayTracing, STEP);
        assert!(upload.is_some(), "the Upload heap is made");
        assert_eq!((0..4).map(|k| pools()[k].pending.len()).sum::<usize>(), 0, "none waits any more");
        assert_eq!(trimmed()[2], by_take + waited as u64, "released by the take");
        assert_eq!(COUNT[3].load(Ordering::Relaxed), released + waited as u64, "released before the take returned");
        drop(upload);
        drop(opens);
        drained();
    }

    /// The sweep's trim gives the heap's release to the release thread: not
    /// counted released while the thread is held, released (once) when it
    /// goes on, with nothing left waiting.
    #[test]
    fn a_trimmed_heap_is_released_by_the_release_thread() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some((device, opens)) = held() else { return };
        let released = COUNT[3].load(Ordering::Relaxed);
        let trimmed = trim_one(&device, Kind::Card) as u64;
        assert_eq!(COUNT[3].load(Ordering::Relaxed), released, "not released before the thread drops it");
        drop(opens);
        drained();
        assert_eq!(COUNT[3].load(Ordering::Relaxed), released + trimmed, "released on the thread, once each");
        assert_eq!(waiting(Kind::Card), 0, "nothing left waiting");
    }
}
