//! What the card was doing when it stopped: a black box that a hang or a
//! device removal reads, and the small histories read with it.
//!
//! **The black box** (`VICITY_BLACKBOX=1`, off by default, [`on`]). Each
//! host list gets a slot of two dwords in memory that outlives the device
//! ([`Memory`]): `begun` and `done`. The list's work is cut into stretches
//! where `crate::cardzones` marks a change of work (the list's start, the
//! layer's own passes) and wherever a draw or dispatch binds another
//! pipeline ([`bind`]); at each change the list writes, with
//! `WriteBufferImmediate`, the number of the stretch that ended to `done`
//! (`MARKER_OUT`: once all work before it has finished) and the number of
//! the one that starts to `begun` (`MARKER_IN`: once all work before it has
//! started), and at its close the last stretch's number to `done`. The
//! names of the stretches stay on the CPU with the list until it is reset.
//! A list that never ends then still says which of its stretches the card
//! had begun and not finished ([`list_text`]). The values carry the
//! recording's number in their top 12 bits, so a slot still holding an
//! earlier recording's values reads as not begun. Off, each mark point costs
//! one predictable branch on a static.
//!
//! The memory is a range of the process's own (`VirtualAlloc`) opened as a
//! heap (`ID3D12Device3::OpenExistingHeapFromAddress`) with one buffer
//! placed in it, so it stays readable after the device is gone; where that
//! fails, a read-back buffer kept mapped.
//!
//! **Always on, at no cost per frame worth measuring:** the last 64 waits
//! put on each queue ([`waited`]), the fence values a long wait for the card
//! read each second ([`sampled`]), what ray-tracing work each list recorded
//! ([`rt_built`]) with the last 8 flights landed ([`landed`]), and the
//! fixed rings they are kept in ([`Ring`]).

use crate::host::HostList;
use std::borrow::Cow;
use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_DESC,
    D3D12_COMMAND_LIST_SUPPORT_FLAG_COMPUTE, D3D12_COMMAND_LIST_SUPPORT_FLAG_COPY, D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT,
    D3D12_FEATURE_D3D12_OPTIONS3, D3D12_FEATURE_DATA_D3D12_OPTIONS3, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_WRITEBUFFERIMMEDIATE_MODE,
    D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT,
    D3D12_WRITEBUFFERIMMEDIATE_PARAMETER, ID3D12Device, ID3D12Device3, ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// Whether the black box is on (`VICITY_BLACKBOX` set and not 0), read once:
/// 0 not read yet, 1 off, 2 on.
static ON: AtomicU8 = AtomicU8::new(0);

/// Whether the black box is on (`VICITY_BLACKBOX`).
#[inline(always)]
pub(crate) fn on() -> bool {
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => read_switch(),
    }
}

#[cold]
#[inline(never)]
fn read_switch() -> bool {
    let on = std::env::var("VICITY_BLACKBOX").is_ok_and(|value| !value.is_empty() && value.trim() != "0");
    ON.store(if on { 2 } else { 1 }, Relaxed);
    on
}

// ---- fixed rings ----

/// The last `N` things pushed, in memory of its own: a push allocates
/// nothing.
pub(crate) struct Ring<T: Copy, const N: usize> {
    items: [T; N],
    pushed: u64,
}

impl<T: Copy, const N: usize> Ring<T, N> {
    /// An empty ring; `empty` fills its places until they are pushed.
    pub(crate) const fn new(empty: T) -> Self {
        Ring { items: [empty; N], pushed: 0 }
    }

    pub(crate) fn push(&mut self, item: T) {
        self.items[(self.pushed % N as u64) as usize] = item;
        self.pushed += 1;
    }

    /// How many were pushed since the start (more than it keeps, once full).
    pub(crate) fn pushed(&self) -> u64 {
        self.pushed
    }

    /// What it keeps, oldest first.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        let kept = self.pushed.min(N as u64) as usize;
        let start = if self.pushed > N as u64 { (self.pushed % N as u64) as usize } else { 0 };
        (0..kept).map(move |i| &self.items[(start + i) % N])
    }
}

// ---- the waits put on the queues ----

/// The fence a queue was told to wait for ([`waited`]): the other host
/// queue's.
pub(crate) const FENCE_OTHER: u8 = 0;
/// The copy queue's.
pub(crate) const FENCE_COPY: u8 = 1;
/// The relay's fetch of card copies' pieces (on the graphics queue).
pub(crate) const FENCE_FETCH: u8 = 2;
/// The tile mappings' (on the graphics queue).
pub(crate) const FENCE_TILES: u8 = 3;
/// The graphics queue's and the compute queue's own for the copy queue's
/// uploads (`crate::host` `Host::copies_behind_queues`), which the copy
/// queue waits for with `VICITY_PIECES_COPY_ORDERED` on (opt-in; off, they
/// stay at 0 and no wait for them is kept).
pub(crate) const FENCE_ORDER_GRAPHICS: u8 = 4;
pub(crate) const FENCE_ORDER_COMPUTE: u8 = 5;

/// The queues whose waits are kept: the two host queues by
/// `crate::queues::GRAPHICS` and `COMPUTE`, then the copy queue.
pub(crate) const COPY_QUEUE: usize = 2;
const QUEUE_NAMES: [&str; 3] = ["graphics", "compute", "copy"];

/// A wait put on a queue: when (microseconds of `crate::host::now_us`), the
/// value last signalled on the queue's own fence before it (the wait stands
/// behind the work up to that value), the fence and value waited for, and
/// why (a `WHY_` of `crate::queues` for the other host queue's fence).
#[derive(Clone, Copy)]
struct Wait {
    at_us: u64,
    own: u64,
    value: u64,
    fence: u8,
    why: u8,
}

const NO_WAIT: Wait = Wait { at_us: 0, own: 0, value: 0, fence: 0, why: 0 };

/// The last 64 waits of each queue. Pushed only where a wait is put on a
/// queue (a few per submission at most, each a call into the runtime that
/// costs far more than this lock, which only those callers take).
static WAITS: Mutex<[Ring<Wait, 64>; 3]> = Mutex::new([const { Ring::new(NO_WAIT) }; 3]);

/// Queue `queue` (`COPY_QUEUE` for the copy queue) was told to wait for
/// `fence` (a `FENCE_`) to reach `value`; `own` is the value last signalled
/// on its own fence, `why` a `WHY_` of `crate::queues`.
pub(crate) fn waited(queue: usize, own: u64, fence: u8, value: u64, why: usize) {
    let wait = Wait { at_us: crate::host::now_us(), own, value, fence, why: why as u8 };
    if let Some(ring) = WAITS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(queue) {
        ring.push(wait);
    }
}

/// The name of a reason a host queue waited for the other.
fn why_name(why: u8) -> &'static str {
    match why as usize {
        crate::queues::WHY_TITLE => "a title wait",
        crate::queues::WHY_SHARED => "shared work",
        crate::queues::WHY_SEND => "the layer's sends",
        crate::queues::WHY_UNTOLD => "work it cannot tell apart",
        crate::queues::WHY_SETUP => "a setup list",
        crate::queues::WHY_FETCH => "the relay's fetch",
        _ => "another reason",
    }
}

/// The text of one wait of queue `queue`: how long before `now_us`, what it
/// waited for and why, and whether that fence has reached it by `done`
/// (per [`Sample`] place, if known).
fn wait_text(queue: usize, w: &Wait, now_us: u64, done: Option<&Sample>) -> String {
    let (fence, place) = match w.fence {
        FENCE_OTHER => (format!("{} fence", QUEUE_NAMES[1 - queue.min(1)]), 1 - queue.min(1)),
        FENCE_COPY => ("copy fence".to_owned(), 2),
        FENCE_FETCH => ("the relay's fetch fence".to_owned(), 4),
        FENCE_ORDER_GRAPHICS => ("the graphics queue's fence for the uploads".to_owned(), 5),
        FENCE_ORDER_COMPUTE => ("the compute queue's fence for the uploads".to_owned(), 6),
        _ => ("tile mappings' fence".to_owned(), 3),
    };
    let why = if w.fence == FENCE_OTHER { format!(" ({})", why_name(w.why)) } else { String::new() };
    let reached = match done.map(|d| d[place]) {
        // Not read (a lock held), or a removed device's value: not judged.
        None | Some(u64::MAX) => String::new(),
        Some(d) if d >= w.value => format!(", reached ({d})"),
        Some(d) => format!(", NOT reached ({d})"),
    };
    format!(
        "{:.1} ms before: behind own fence {} for {fence} {}{why}{reached}",
        now_us.saturating_sub(w.at_us) as f64 / 1e3,
        w.own,
        w.value
    )
}

/// Per queue, a line of its kept waits, oldest first; `done`, the fences'
/// completed values now where they can be read (per [`Sample`] place).
pub(crate) fn waits_text(done: Option<&Sample>) -> Vec<String> {
    let Ok(rings) = WAITS.try_lock() else {
        return vec!["the waits put on the queues: held by another thread, not said".to_owned()];
    };
    let now = crate::host::now_us();
    rings
        .iter()
        .enumerate()
        .map(|(queue, ring)| {
            let waits: Vec<String> = ring.iter().map(|w| wait_text(queue, w, now, done)).collect();
            format!(
                "the {} queue's last {} waits of {} since the start, oldest first: {}",
                QUEUE_NAMES[queue],
                waits.len(),
                ring.pushed(),
                if waits.is_empty() { "none".to_owned() } else { waits.join("; ") }
            )
        })
        .collect()
}

// ---- the fence values a long wait read ----

/// The places of a sample: the graphics, compute, copy, tile mappings' and
/// relay fetch fences, then the graphics and compute queues' fences for the
/// copy queue's uploads ([`FENCE_ORDER_GRAPHICS`], [`FENCE_ORDER_COMPUTE`]).
pub(crate) const PLACES: usize = 7;
pub(crate) type Sample = [u64; PLACES];

/// The last sample a long wait for the card took ([`sampled`]).
#[derive(Clone, Copy)]
struct Sampled {
    /// When (microseconds of `crate::host::now_us`; 0: none yet).
    at_us: u64,
    /// Each fence's completed value, then the value last signalled on it.
    values: [u64; 2 * PLACES],
    /// The relay fetch value the compute queue was last told to wait for.
    fetch_told: u64,
}

/// [`Sampled`], under one lock so that two threads' long waits do not mix
/// their values. Taken once a second by each long wait, and by the readers
/// at a hang or removal; no one holds it over anything else.
static SAMPLED: Mutex<Sampled> = Mutex::new(Sampled { at_us: 0, values: [0; 2 * PLACES], fetch_told: 0 });

fn last_sample() -> Sampled {
    *SAMPLED.lock().unwrap_or_else(|e| e.into_inner())
}

/// A wait for the card that has gone on for a second or more read the
/// fences: `done` completed, `sent` signalled, and `fetch_told` the relay
/// fetch value last waited for. Kept unless a host fence's value reads as a
/// removed device's (every bit set): those after a removal say nothing of
/// where the queues stood. (The relay's fetch values read so too when they
/// could not be read, [`last_fetch`].)
pub(crate) fn sampled(done: Sample, sent: Sample, fetch_told: u64) {
    if done[..4].contains(&u64::MAX) {
        return;
    }
    let mut values = [0; 2 * PLACES];
    values[..PLACES].copy_from_slice(&done);
    values[PLACES..].copy_from_slice(&sent);
    *SAMPLED.lock().unwrap_or_else(|e| e.into_inner()) = Sampled { at_us: crate::host::now_us().max(1), values, fetch_told };
}

/// The relay fetch fence's completed and signalled values and the value
/// last waited for, as the last sample read them; for a reading that could
/// not take the relay's fetch mark. `None` if there is no sample.
pub(crate) fn last_fetch() -> Option<(u64, u64, u64)> {
    let s = last_sample();
    (s.at_us != 0).then_some((s.values[4], s.values[PLACES + 4], s.fetch_told))
}

/// The last sample [`sampled`] kept, as a line; `None` if there is none.
pub(crate) fn sampled_text() -> Option<String> {
    let s = last_sample();
    (s.at_us != 0).then(|| sample_text(crate::host::now_us().saturating_sub(s.at_us), &s.values))
}

/// [`sampled_text`]'s line: the sample's age, then each fence's completed
/// value of the value signalled ("not read" where it could not be read).
fn sample_text(age_us: u64, v: &[u64; 2 * PLACES]) -> String {
    let at = |i: usize| if v[i] == u64::MAX { "not read".to_owned() } else { v[i].to_string() };
    let p = PLACES;
    format!(
        "the fence values a wait for the card last read, {:.1} s ago (completed of signalled): graphics {} of {}, \
         compute {} of {}, copy {} of {}, tile mappings {} of {}, the relay's fetch {} of {}, the graphics \
         queue's for the uploads {} of {}, the compute queue's for the uploads {} of {}",
        age_us as f64 / 1e6,
        at(0),
        at(p),
        at(1),
        at(p + 1),
        at(2),
        at(p + 2),
        at(3),
        at(p + 3),
        at(4),
        at(p + 4),
        at(5),
        at(p + 5),
        at(6),
        at(p + 6)
    )
}

/// The last sample's completed values, if any.
pub(crate) fn sampled_done() -> Option<Sample> {
    let s = last_sample();
    (s.at_us != 0).then(|| std::array::from_fn(|i| s.values[i]))
}

// ---- ray-tracing work per list ----

/// What a list recorded of the title's structure builds (`crate::rt`): full
/// builds of bottom levels, updates, rehydrates, top levels, and builds into
/// the range of the structure there already (in place).
pub(crate) const RT_BUILDS: usize = 0;
pub(crate) const RT_UPDATES: usize = 1;
pub(crate) const RT_REHYDRATES: usize = 2;
pub(crate) const RT_TOPS: usize = 3;
pub(crate) const RT_IN_PLACE: usize = 4;
const RT_KINDS: usize = 5;

/// A build of kind `kind` (an `RT_`) was recorded into `list`.
#[inline]
pub(crate) fn rt_built(list: &HostList, kind: usize) {
    list.blackbox.rt[kind].fetch_add(1, Relaxed);
}

/// What `lists` recorded of the structure builds, summed.
pub(crate) fn rt_of<'a>(lists: impl Iterator<Item = &'a HostList>) -> [u32; RT_KINDS] {
    let mut sum = [0u32; RT_KINDS];
    for list in lists {
        for (s, c) in sum.iter_mut().zip(&list.blackbox.rt) {
            *s = s.saturating_add(c.load(Relaxed));
        }
    }
    sum
}

/// A flight's structure builds as words.
pub(crate) fn rt_text(c: &[u32; RT_KINDS]) -> String {
    if c.iter().all(|&n| n == 0) {
        return "no structure builds".to_owned();
    }
    format!(
        "builds {}, updates {}, rehydrates {}, top levels {}, in place {}",
        c[RT_BUILDS], c[RT_UPDATES], c[RT_REHYDRATES], c[RT_TOPS], c[RT_IN_PLACE]
    )
}

/// A flight that landed: its submission, host queue and fence value, and
/// its lists' structure builds.
#[derive(Clone, Copy)]
struct Landed {
    number: u64,
    queue: u8,
    fence: u64,
    rt: [u32; RT_KINDS],
}

/// The last 8 flights landed (on the thread that lands them: one lock a
/// landing, which no other thread takes but a report).
static LANDED: Mutex<Ring<Landed, 8>> = Mutex::new(Ring::new(Landed { number: 0, queue: 0, fence: 0, rt: [0; RT_KINDS] }));

/// Flight `number` of host queue `queue`, at fence value `fence`, landed
/// with `rt` ([`rt_of`] its lists).
pub(crate) fn landed(number: u64, queue: usize, fence: u64, rt: [u32; RT_KINDS]) {
    LANDED.lock().unwrap_or_else(|e| e.into_inner()).push(Landed { number, queue: queue as u8, fence, rt });
}

/// The last flights landed, oldest first, as a line.
pub(crate) fn landed_text() -> String {
    let Ok(ring) = LANDED.try_lock() else {
        return "the last flights landed: held by another thread, not said".to_owned();
    };
    let flights: Vec<String> = ring
        .iter()
        .map(|l| {
            format!(
                "submission {} ({}, fence {}): {}",
                l.number,
                QUEUE_NAMES[usize::from(l.queue).min(1)],
                l.fence,
                rt_text(&l.rt)
            )
        })
        .collect();
    format!(
        "the last {} flights landed, oldest first: {}",
        flights.len(),
        if flights.is_empty() { "none".to_owned() } else { flights.join("; ") }
    )
}

// ---- the black box ----

/// The bytes of the black box's memory: two dwords per list.
const BYTES: usize = 1 << 20;
const SLOTS: u32 = (BYTES / 8) as u32;

/// Stretches a list keeps; marks past them are counted ([`FULL`]) and their
/// work is in the last stretch.
const LIMIT: usize = 8191;

/// The low bits of a written value: the stretch's number; the top 12: the
/// recording's ([`OnList::rec`]).
const STRETCH_BITS: u32 = 20;
const STRETCH_MASK: u32 = (1 << STRETCH_BITS) - 1;

/// Marks lists could not take since the start (full).
static FULL: AtomicU64 = AtomicU64::new(0);

/// Slots given out so far.
static NEXT_SLOT: AtomicU32 = AtomicU32::new(0);

/// The black box's memory: the buffer the lists write, its GPU address, its
/// bytes on the CPU, and how it was made.
struct Memory {
    _buffer: ID3D12Resource,
    _heap: Option<ID3D12Heap>,
    gpu: u64,
    cpu: *const u32,
    how: &'static str,
    /// The kinds of list that can write it (`WriteBufferImmediateSupportFlags`,
    /// `D3D12_COMMAND_LIST_SUPPORT_FLAG_`s).
    writes: i32,
}

impl Memory {
    /// Whether a list of allocator kind `kind` (`crate::allocators`) can
    /// write the black box; the first list of a kind that cannot is said.
    fn writes_on(&self, kind: usize) -> bool {
        let flag = support_flag(kind);
        if self.writes & flag != 0 {
            return true;
        }
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.load(Relaxed) & flag as u32 == 0 && SAID.fetch_or(flag as u32, Relaxed) & flag as u32 == 0 {
            tracing::warn!(
                "black box (VICITY_BLACKBOX): {} lists cannot write markers on this device (WriteBufferImmediate support {:#x}); theirs are not kept",
                kind_name(kind),
                self.writes
            );
        }
        false
    }
}

/// The support flag of a list of allocator kind `kind`.
fn support_flag(kind: usize) -> i32 {
    match kind {
        crate::allocators::COMPUTE => D3D12_COMMAND_LIST_SUPPORT_FLAG_COMPUTE.0,
        crate::allocators::COPY => D3D12_COMMAND_LIST_SUPPORT_FLAG_COPY.0,
        _ => D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0,
    }
}

fn kind_name(kind: usize) -> &'static str {
    match kind {
        crate::allocators::COMPUTE => "compute",
        crate::allocators::COPY => "copy",
        _ => "direct",
    }
}

// SAFETY: D3D12 objects (free-threaded) and a pointer into memory that
// lives as long as the process and is only read on the CPU.
unsafe impl Send for Memory {}
// SAFETY: as above.
unsafe impl Sync for Memory {}

static MEMORY: OnceLock<Option<Memory>> = OnceLock::new();

/// The memory, made at the first use with the black box on.
fn memory() -> Option<&'static Memory> {
    MEMORY
        .get_or_init(|| {
            let device = &crate::host::host()?.device;
            // Which kinds of list may write markers: a compute list on a
            // driver without compute support would record invalid commands.
            let mut o3 = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
            // SAFETY: a plain query into a structure of its size.
            let writes = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, (&raw mut o3).cast(), size_of_val(&o3) as u32) }
                .map_or(0, |()| o3.WriteBufferImmediateSupportFlags.0);
            if writes & (D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0 | D3D12_COMMAND_LIST_SUPPORT_FLAG_COMPUTE.0) == 0 {
                tracing::warn!("black box (VICITY_BLACKBOX): the device writes no markers from direct or compute lists (support {writes:#x}), off");
                return None;
            }
            let made = opened(device).or_else(|| read_back(device)).map(|m| Memory { writes, ..m });
            match &made {
                Some(m) => tracing::info!("black box (VICITY_BLACKBOX): on, in {} (lists that write it: {writes:#x})", m.how),
                None => tracing::warn!("black box (VICITY_BLACKBOX): no memory for it, off"),
            }
            made
        })
        .as_ref()
}

/// The buffer description of the memory.
fn desc(flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BYTES as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

/// The memory as a range of the process's own opened as a heap, with a
/// buffer placed over all of it: readable whatever becomes of the device.
fn opened(device: &ID3D12Device) -> Option<Memory> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
    let device3 = device.cast::<ID3D12Device3>().ok()?;
    // SAFETY: a new range of our own, zeroed by the system, on the
    // allocation granularity (64 KiB), which a heap opened from an address
    // asks for.
    let at = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    if at.is_null() {
        return None;
    }
    // SAFETY: the range above, whole; a buffer over the heap's bytes from 0,
    // in the state `WriteBufferImmediate` writes in.
    let made = unsafe {
        device3.OpenExistingHeapFromAddress::<ID3D12Heap>(at).and_then(|heap| {
            let mut buffer: Option<ID3D12Resource> = None;
            device.CreatePlacedResource(
                &heap,
                0,
                &desc(D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER),
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )?;
            let buffer = buffer.ok_or_else(windows::core::Error::empty)?;
            Ok((heap, buffer))
        })
    };
    match made {
        Ok((heap, buffer)) => Some(Memory {
            // SAFETY: a live buffer.
            gpu: unsafe { buffer.GetGPUVirtualAddress() },
            _buffer: buffer,
            _heap: Some(heap),
            cpu: at.cast(),
            how: "a heap opened from the process's own memory",
            writes: 0,
        }),
        Err(e) => {
            tracing::warn!(error = %e, "black box (VICITY_BLACKBOX): the process's memory could not be opened as a heap; a read-back buffer instead");
            // SAFETY: the range above, used by nothing.
            unsafe { VirtualFree(at, 0, MEM_RELEASE) };
            None
        }
    }
}

/// The memory as a read-back buffer kept mapped (whether its mapping stays
/// readable after a removal is the driver's).
fn read_back(device: &ID3D12Device) -> Option<Memory> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let mut buffer: Option<ID3D12Resource> = None;
    let mut at = std::ptr::null_mut();
    // SAFETY: plain object creation; a read-back buffer may stay mapped.
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc(D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)
            .ok()?;
        buffer.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
    }
    let buffer = buffer?;
    crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
    Some(Memory {
        // SAFETY: a live buffer.
        gpu: unsafe { buffer.GetGPUVirtualAddress() },
        _buffer: buffer,
        _heap: None,
        cpu: at.cast_const().cast(),
        how: "a mapped read-back buffer",
        writes: 0,
    })
}

/// A value a list writes: the recording's number and a stretch's.
fn pack(rec: u32, stretch: u32) -> u32 {
    rec << STRETCH_BITS | (stretch & STRETCH_MASK)
}

/// A value read back, if it is of recording `rec`: its stretch.
fn unpack(value: u32, rec: u32) -> Option<u32> {
    (value >> STRETCH_BITS == rec).then_some(value & STRETCH_MASK)
}

/// What a host list keeps for the black box, and its structure builds.
#[derive(Default)]
pub(crate) struct OnList {
    /// Its slot in the memory, plus one (0: none yet).
    slot: AtomicU32,
    /// What the last mark was for (0: none since the reset).
    key: AtomicU64,
    /// The number of its current recording (1 to 4095; 0: none yet).
    rec: AtomicU32,
    /// The names of the current recording's stretches, stretch `k` at
    /// `k - 1`.
    names: Mutex<Vec<Cow<'static, str>>>,
    /// Its structure builds since the reset ([`rt_built`]).
    rt: [AtomicU32; RT_KINDS],
}

impl OnList {
    /// For a list taken into use again.
    pub(crate) fn reset(&self) {
        for c in &self.rt {
            c.store(0, Relaxed);
        }
        if !on() {
            return;
        }
        self.key.store(0, Relaxed);
        self.names.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Its slot, given at the first use.
    fn slot(&self) -> Option<u32> {
        let slot = self.slot.load(Relaxed);
        if slot != 0 {
            return Some(slot - 1);
        }
        let taken = take_slot(&NEXT_SLOT)?;
        self.slot.store(taken + 1, Relaxed);
        Some(taken)
    }
}

/// The next of the memory's slots from `next`, which never passes
/// [`SLOTS`]: once they are all given out, none (a list with no slot is
/// said as having no stretch marked).
fn take_slot(next: &AtomicU32) -> Option<u32> {
    next.fetch_update(Relaxed, Relaxed, |n| (n < SLOTS).then(|| n + 1)).ok()
}

thread_local! {
    /// The pipeline the draw or dispatch this thread binds runs ([`bind`]),
    /// for a read of a view left null ([`null_read`]).
    static PROGRAM: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Before work of kind `what` (not 0) is recorded into `list`: a new
/// stretch named by `name` if the last one was for another kind.
#[inline(always)]
pub(crate) fn mark(list: &HostList, what: u64, name: impl FnOnce() -> Cow<'static, str>) {
    if !on() {
        return;
    }
    let key = what | 1;
    if list.blackbox.key.load(Relaxed) != key {
        begin(list, key, name());
    }
}

/// [`mark`] for a draw's or dispatch's pipeline `p`, at its bind.
#[inline(always)]
pub(crate) fn bind(list: &HostList, p: &crate::pipeline::host::HostPipeline) {
    if !on() {
        return;
    }
    bound(list, p);
}

#[inline(never)]
fn bound(list: &HostList, p: &crate::pipeline::host::HostPipeline) {
    let name = crate::cardzones::pipeline(p);
    if let Cow::Borrowed(text) = &name {
        PROGRAM.set(Some(*text));
    }
    let key = p.pso.as_raw() as u64 | 1;
    if list.blackbox.key.load(Relaxed) != key {
        begin(list, key, name);
    }
}

/// A new stretch of `list` under `name`, for `key`.
#[inline(never)]
fn begin(list: &HostList, key: u64, name: Cow<'static, str>) {
    let b = &list.blackbox;
    b.key.store(key, Relaxed);
    let Some(memory) = memory() else { return };
    if !memory.writes_on(list.kind) {
        return;
    }
    let Some(slot) = b.slot() else { return };
    let mut names = b.names.lock().unwrap_or_else(|e| e.into_inner());
    if names.len() >= LIMIT {
        FULL.fetch_add(1, Relaxed);
        return;
    }
    let first = names.is_empty();
    if first {
        b.rec.store(b.rec.load(Relaxed) % 4095 + 1, Relaxed);
    }
    let rec = b.rec.load(Relaxed);
    names.push(name);
    let k = names.len() as u32;
    let at = memory.gpu + u64::from(slot) * 8;
    // `begun` is the slot's first dword, `done` its second. At the first
    // stretch both are written as markers in: `done` to 0 first, so that a
    // list the card begins reads its own recording's values only.
    let params = [
        D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at + 4, Value: pack(rec, k - 1) },
        D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: pack(rec, k) },
    ];
    let modes: [D3D12_WRITEBUFFERIMMEDIATE_MODE; 2] = [
        if first { D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN } else { D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT },
        D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN,
    ];
    // SAFETY: an open list (`ID3D12GraphicsCommandList7` inherits List2);
    // both dwords lie in the black box's buffer, which stays in the copy
    // destination state and lives as long as the process.
    unsafe { list.list7.WriteBufferImmediate(2, params.as_ptr(), Some(modes.as_ptr())) };
}

/// At the close of `list`, behind everything recorded into it: its last
/// stretch is done.
#[inline(always)]
pub(crate) fn close(list: &HostList) {
    if on() {
        closed(list);
    }
}

#[inline(never)]
fn closed(list: &HostList) {
    let b = &list.blackbox;
    let names = b.names.lock().unwrap_or_else(|e| e.into_inner());
    if names.is_empty() {
        return;
    }
    let (Some(memory), Some(slot)) = (MEMORY.get().and_then(Option::as_ref), b.slot.load(Relaxed).checked_sub(1)) else {
        return;
    };
    let params = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
        Dest: memory.gpu + u64::from(slot) * 8 + 4,
        Value: pack(b.rec.load(Relaxed), names.len() as u32),
    }];
    let modes = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT];
    // SAFETY: as in `begin`.
    unsafe { list.list7.WriteBufferImmediate(1, params.as_ptr(), Some(modes.as_ptr())) };
}

/// Where `list` stands by the black box: how many of its stretches the card
/// finished and those it had begun and not finished, by name. `None` with
/// the black box off.
pub(crate) fn list_text(list: &HostList) -> Option<String> {
    if !on() {
        return None;
    }
    let Some(memory) = MEMORY.get().and_then(Option::as_ref) else {
        return Some("the black box has no memory".to_owned());
    };
    if memory.writes & support_flag(list.kind) == 0 {
        return Some(format!("a {} list, which cannot write markers on this device", kind_name(list.kind)));
    }
    let b = &list.blackbox;
    let Some(slot) = b.slot.load(Relaxed).checked_sub(1) else {
        return Some("no stretch marked".to_owned());
    };
    let Ok(names) = b.names.try_lock() else {
        return Some("its stretches are held by another thread".to_owned());
    };
    let rec = b.rec.load(Relaxed);
    // SAFETY: the slot's two dwords in the black box's memory, which lives
    // as long as the process; written by the card, so read as volatile.
    let (begun, done) = unsafe {
        let at = memory.cpu.add(slot as usize * 2);
        (at.read_volatile(), at.add(1).read_volatile())
    };
    Some(progress_text(unpack(done, rec), unpack(begun, rec), &names))
}

/// [`list_text`] from the stretch the card last finished (`done`) and last
/// began (`begun`) of this recording (`None`: the slot holds another
/// recording's), and the stretches' names.
fn progress_text(done: Option<u32>, begun: Option<u32>, names: &[Cow<'static, str>]) -> String {
    let n = names.len();
    if n == 0 {
        return "no stretch marked in this recording".to_owned();
    }
    let Some(begun) = begun.filter(|&b| b > 0) else {
        return format!("not begun (0 of {n} stretches)");
    };
    let begun = (begun as usize).min(n);
    let done = (done.unwrap_or(0) as usize).min(n);
    if done == n {
        return format!("stretch {n} of {n} done: the list finished");
    }
    let flying: Vec<String> = names[done..begun.max(done)].iter().take(16).map(|s| s.to_string()).collect();
    if flying.is_empty() {
        return format!("stretch {done} of {n} done, in flight: none; the next, not begun: {}", names[done]);
    }
    let more = (begun - done).saturating_sub(flying.len());
    format!(
        "stretch {done} of {n} done, in flight: {}{}",
        flying.join(" | "),
        if more > 0 { format!(" | and {more} more") } else { String::new() }
    )
}

/// The marks full lists did not take since the start, if any.
pub(crate) fn full_text() -> Option<String> {
    let full = FULL.load(Relaxed);
    (full > 0).then(|| format!("black box: {full} marks not taken since the start (a list's {LIMIT} stretches full)"))
}

/// The programs [`null_read`] named, by the address of their name: a table
/// of open addressing, at most half full ([`NAMED_MOST`]), so a look-up
/// takes no lock.
const NAMED_PLACES: usize = 512;
const NAMED_MOST: u32 = 256;
static NAMED: [AtomicUsize; NAMED_PLACES] = [const { AtomicUsize::new(0) }; NAMED_PLACES];
static NAMED_COUNT: AtomicU32 = AtomicU32::new(0);

/// Whether `key` (not 0) is new to `table`, which this call then holds it
/// in; `count` counts those held, and past `most` none is taken (so the
/// table stays at most half full and every look-up ends at an empty place).
fn first_named(table: &[AtomicUsize], count: &AtomicU32, most: u32, key: usize) -> bool {
    let n = table.len();
    let mut at = (key >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15_u64 as usize) % n;
    for _ in 0..n {
        match table[at].load(Relaxed) {
            k if k == key => return false,
            0 => {
                if count.load(Relaxed) >= most {
                    return false;
                }
                match table[at].compare_exchange(0, key, Relaxed, Relaxed) {
                    Ok(_) => {
                        count.fetch_add(1, Relaxed);
                        return true;
                    }
                    Err(k) if k == key => return false,
                    // Another program took the place: look on.
                    Err(_) => {}
                }
            }
            _ => {}
        }
        at = (at + 1) % n;
    }
    false
}

/// A draw on this thread read host view slot `slot`, which a buffer view
/// left null shows (`crate::descriptor::host`): said once per program, the
/// first 256. A program named already costs a look-up with no lock.
pub(crate) fn null_read(slot: u32) {
    let program = PROGRAM.get().unwrap_or("a program not known");
    if first_named(&NAMED, &NAMED_COUNT, NAMED_MOST, program.as_ptr() as usize) {
        tracing::warn!("program {program} reads a view left null in slot {slot}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blackbox_ring_keeps_the_last_oldest_first() {
        let mut ring: Ring<u32, 4> = Ring::new(0);
        assert_eq!(ring.iter().count(), 0);
        for i in 1..=3 {
            ring.push(i);
        }
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), [1, 2, 3]);
        for i in 4..=10 {
            ring.push(i);
        }
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), [7, 8, 9, 10]);
        assert_eq!(ring.pushed(), 10);
    }

    #[test]
    fn blackbox_values_carry_their_recording() {
        assert_eq!(unpack(pack(7, 12), 7), Some(12));
        assert_eq!(unpack(pack(7, 12), 8), None);
        assert_eq!(unpack(0, 1), None);
        assert_eq!(unpack(pack(4095, STRETCH_MASK), 4095), Some(STRETCH_MASK));
    }

    #[test]
    fn blackbox_progress_names_the_stretches_in_flight() {
        let names: Vec<Cow<'static, str>> = vec!["list start".into(), "compute caf96a3229145fa6".into(), "compute 3592426e3e9142d8".into()];
        assert_eq!(progress_text(None, None, &names), "not begun (0 of 3 stretches)");
        assert_eq!(progress_text(Some(0), Some(0), &names), "not begun (0 of 3 stretches)");
        assert_eq!(progress_text(Some(1), Some(2), &names), "stretch 1 of 3 done, in flight: compute caf96a3229145fa6");
        assert_eq!(
            progress_text(Some(0), Some(3), &names),
            "stretch 0 of 3 done, in flight: list start | compute caf96a3229145fa6 | compute 3592426e3e9142d8"
        );
        assert_eq!(progress_text(Some(2), Some(2), &names), "stretch 2 of 3 done, in flight: none; the next, not begun: compute 3592426e3e9142d8");
        assert_eq!(progress_text(Some(3), Some(3), &names), "stretch 3 of 3 done: the list finished");
        // A `done` of another recording with `begun` of this one: nothing of it finished.
        assert_eq!(progress_text(None, Some(1), &names), "stretch 0 of 3 done, in flight: list start");
        assert_eq!(progress_text(Some(0), Some(1), &[]), "no stretch marked in this recording");
    }

    #[test]
    fn blackbox_wait_lines_say_whether_reached() {
        let w = Wait { at_us: 1_000, own: 40, value: 77, fence: FENCE_OTHER, why: crate::queues::WHY_SHARED as u8 };
        let text = wait_text(crate::queues::GRAPHICS, &w, 3_500, Some(&[41, 70, 0, 0, 0, 0, 0]));
        assert_eq!(text, "2.5 ms before: behind own fence 40 for compute fence 77 (shared work), NOT reached (70)");
        let w = Wait { fence: FENCE_COPY, value: 5, ..w };
        assert_eq!(wait_text(crate::queues::COMPUTE, &w, 1_000, Some(&[0, 0, 9, 0, 0, 0, 0])), "0.0 ms before: behind own fence 40 for copy fence 5, reached (9)");
        assert_eq!(wait_text(crate::queues::COMPUTE, &w, 1_000, None), "0.0 ms before: behind own fence 40 for copy fence 5");
        // A value not read is not judged (never "NOT reached (0)").
        let w = Wait { fence: FENCE_FETCH, value: 5, ..w };
        assert_eq!(wait_text(crate::queues::GRAPHICS, &w, 1_000, Some(&[0, 0, 0, 0, u64::MAX, 0, 0])), "0.0 ms before: behind own fence 40 for the relay's fetch fence 5");
        // The copy queue's waits for the host queues ahead of its uploads.
        let w = Wait { fence: FENCE_ORDER_GRAPHICS, value: 12, ..w };
        assert_eq!(
            wait_text(COPY_QUEUE, &w, 1_000, Some(&[0, 0, 0, 0, 0, 11, 30])),
            "0.0 ms before: behind own fence 40 for the graphics queue's fence for the uploads 12, NOT reached (11)"
        );
        let w = Wait { fence: FENCE_ORDER_COMPUTE, ..w };
        assert_eq!(
            wait_text(COPY_QUEUE, &w, 1_000, Some(&[0, 0, 0, 0, 0, 11, 30])),
            "0.0 ms before: behind own fence 40 for the compute queue's fence for the uploads 12, reached (30)"
        );
        let w = Wait { fence: FENCE_TILES, ..w };
        assert_eq!(wait_text(COPY_QUEUE, &w, 1_000, Some(&[0, 0, 0, 12, 0, 0, 0])), "0.0 ms before: behind own fence 40 for tile mappings' fence 12, reached (12)");
    }

    #[test]
    fn blackbox_slots_never_wrap() {
        let next = AtomicU32::new(SLOTS - 2);
        assert_eq!(take_slot(&next), Some(SLOTS - 2));
        assert_eq!(take_slot(&next), Some(SLOTS - 1));
        for _ in 0..3 {
            assert_eq!(take_slot(&next), None);
        }
        assert_eq!(next.load(Relaxed), SLOTS);
        let next = AtomicU32::new(u32::MAX);
        assert_eq!(take_slot(&next), None);
        assert_eq!(next.load(Relaxed), u32::MAX);
    }

    #[test]
    fn blackbox_programs_named_once() {
        let table: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];
        let count = AtomicU32::new(0);
        assert!(first_named(&table, &count, 4, 0x1000));
        assert!(!first_named(&table, &count, 4, 0x1000));
        assert!(first_named(&table, &count, 4, 0x2000));
        assert!(first_named(&table, &count, 4, 0x3000));
        assert!(first_named(&table, &count, 4, 0x4000));
        // Past the most: not taken, but those held are still known.
        assert!(!first_named(&table, &count, 4, 0x5000));
        assert!(!first_named(&table, &count, 4, 0x2000));
        assert_eq!(count.load(Relaxed), 4);
    }

    #[test]
    fn blackbox_sample_and_flight_lines() {
        let text = sample_text(1_500_000, &[10, 4, 3, 2, 1, 7, 6, 12, 5, 3, 2, 1, 8, 6]);
        assert!(text.contains("1.5 s ago"), "{text}");
        assert!(text.contains("graphics 10 of 12, compute 4 of 5, copy 3 of 3, tile mappings 2 of 2, the relay's fetch 1 of 1"), "{text}");
        assert!(text.ends_with("the graphics queue's for the uploads 7 of 8, the compute queue's for the uploads 6 of 6"), "{text}");
        let text = sample_text(0, &[10, 4, 3, 2, u64::MAX, 0, 0, 12, 5, 3, 2, u64::MAX, 0, 0]);
        assert!(text.contains("the relay's fetch not read of not read,"), "{text}");
        assert_eq!(rt_text(&[0; RT_KINDS]), "no structure builds");
        assert_eq!(rt_text(&[3, 1, 0, 2, 1]), "builds 3, updates 1, rehydrates 0, top levels 2, in place 1");
    }
}
