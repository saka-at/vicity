//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes; within a priority fairly by bytes, or the
//! oldest batch first, [`order_oldest`]), with at most the staging
//! buffer's worth of compressed source in flight. Each request reads its
//! source (a file or memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::ops::{Deref, DerefMut};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use vicity_formats::bcpack::{self, Tables};
use vicity_gpu::mips::Destination;

mod destinations;
mod stats;
mod store;

#[cfg(not(feature = "diagnostics"))]
pub(super) fn report_identity() {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENABLED.get_or_init(|| std::env::var_os("VICITY_DSTORAGE_CACHE_STATS").is_some_and(|v| v == "1")) {
        store::report_identity();
    }
}

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let (side_by_side, seeks) = match own_handles() {
        OwnHandles::Never => (false, None),
        OwnHandles::Always => (true, None),
        OwnHandles::Auto => {
            let seeks = seek_penalty(&file);
            (seeks == Some(false), seeks)
        }
    };
    tracing::debug!(
        path = name,
        iid = iid_text(iid),
        side_by_side,
        seek_penalty = ?seeks,
        "dstorage: file opened"
    );
    let id = store::FileId::of(&name, &file);
    let mut state = File::new(file, side_by_side, id);
    state.bvh4 = bvh_probe() && name.to_ascii_lowercase().contains("_bvh4");
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
    put(out, file)
}

/// `VICITY_RT_STREAM_PROBE=1` (`vicity_gpu`'s probe of streamed ray-tracing structures): the
/// reads from the title's BVH packs (files whose name has `_bvh4`) that completed, counted
/// since the start and said at most every 100 ms when they changed, so that their arrival can
/// be laid beside the probe's rehydrates by time.
fn bvh_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICITY_RT_STREAM_PROBE").is_ok_and(|v| v.trim() == "1"))
}

/// [`bvh_probe`]'s reads completed and their bytes (the destination's), since the start.
static BVH_LANDED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// A read of `bytes` from a BVH pack completed: counted, and said when the last line is 100 ms
/// old (a line is a total, so one that is not said is in the next).
fn bvh_landed(bytes: u64) {
    let requests = BVH_LANDED[0].fetch_add(1, Ordering::Relaxed) + 1;
    let bytes = BVH_LANDED[1].fetch_add(bytes, Ordering::Relaxed) + bytes;
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    static SAID: AtomicU64 = AtomicU64::new(0);
    let now = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 100;
    let last = SAID.load(Ordering::Relaxed);
    if now >= last + 100 && SAID.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tracing::info!(requests, bytes, "RT probe: bvh4 data landed");
    }
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICITY_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

/// RAM-aware default DirectStorage staging floor (ported from a fork of this layer, GPL-3.0-or-later):
/// `128 MiB` on hosts with `> 20 GiB` physical RAM, `64 MiB` on `<= 20 GiB` (e.g. 16 GiB PCs),
/// still respecting `VICITY_DSTORAGE_STAGING_MB` and never below what the title requests.
fn default_staging_floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| match installed_ram_kib() {
        Some(kib) if kib <= 20 * 1024 * 1024 => 64 << 20,
        _ => 128 << 20,
    })
}

/// The host's installed RAM in KiB (`None` if it can't be read).
fn installed_ram_kib() -> Option<u64> {
    unsafe extern "system" {
        fn GetPhysicallyInstalledSystemMemory(total_memory_in_kilobytes: *mut u64) -> i32;
    }
    let mut kib = 0u64;
    // SAFETY: writes one u64 to local stack variable.
    (unsafe { GetPhysicallyInstalledSystemMemory(&mut kib) } != 0).then_some(kib)
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| u64::from(size).max(default_staging_floor()));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// Handles the workers read through, reopened from `file` and given
    /// back after each read. A synchronous handle runs one read at a time,
    /// so workers sharing `file` would wait for each other's reads.
    readers: Mutex<Vec<std::fs::File>>,
    /// No more handles are opened ([`own_handles`]: off, or `file` is on a
    /// drive that seeks or one the host can't tell), or the host refused to
    /// reopen it. Reads that find `readers` empty go through `file`, one at
    /// a time as before.
    no_readers: AtomicBool,
    /// What the decoded-result store knows it by (`None`: its handle ID
    /// was unavailable; nothing of it is stored).
    id: Option<store::FileId>,
    /// One of the title's BVH packs, with [`bvh_probe`] on.
    bvh4: bool,
}

// Each worker reads through a handle of its own (ported from larp-amd,
// commit 447b9cb, GPL-3.0-or-later: their NVMe A/B, read 0.54 -> 0.12 ms a
// request, submit-to-completion p99 329 -> 89 ms).
impl File {
    /// `side_by_side`: whether workers may read `file` through handles of
    /// their own at once ([`own_handles`], [`seek_penalty`]).
    fn new(file: std::fs::File, side_by_side: bool, id: Option<store::FileId>) -> Self {
        File {
            file,
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(!side_by_side),
            id,
            bvh4: false,
        }
    }

    /// A handle of its own for one read: a returned one, else `file`
    /// reopened (`None` if not wanted or the host refuses; read through
    /// `file` then).
    fn reader(&self) -> Option<std::fs::File> {
        if let Some(reader) = self.readers.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        // A file object of its own (a duplicated handle would share one, and
        // its reads would still wait for each other), read-only, synchronous
        // like `file`; `open_file` shares reading only, as this asks.
        // SAFETY: `file` is an open handle; the new one is ours alone.
        let handle =
            unsafe { ReOpenFile(self.file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    error = %std::io::Error::last_os_error(),
                    "dstorage: reopening a file failed; its reads go through its one handle"
                );
            }
            return None;
        }
        // SAFETY: a handle we just opened and nobody else owns.
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }

    /// Gives a handle from [`File::reader`] back for the next read.
    fn give_back(&self, reader: std::fs::File) {
        self.readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(reader);
    }
}

/// `VICITY_DSTORAGE_OWN_HANDLES`: whether the workers read a file through
/// handles of their own, side by side. Unset (or `auto`): on drives the
/// host says do not seek. `0`: never, every read through the file's one
/// handle, one at a time (as before). `1`: on every drive.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OwnHandles {
    Never,
    Auto,
    Always,
}

fn own_handles() -> OwnHandles {
    static OWN: OnceLock<OwnHandles> = OnceLock::new();
    *OWN.get_or_init(|| {
        own_handles_from(std::env::var("VICITY_DSTORAGE_OWN_HANDLES").ok().as_deref())
    })
}

fn own_handles_from(text: Option<&str>) -> OwnHandles {
    match text.map(str::trim) {
        Some("0") => OwnHandles::Never,
        Some("1") => OwnHandles::Always,
        _ => OwnHandles::Auto,
    }
}

fn volume_path(file: &std::fs::File) -> Option<Vec<u16>> {
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_GUID};
    // `\\?\Volume{...}\the\path`: the volume is the part before the 4th `\`.
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: `path` holds `path.len()` characters.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        match n {
            0 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => break path.truncate(n),
        }
    }
    let end = path
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == u16::from(b'\\'))
        .nth(3)?
        .0;
    path.truncate(end);
    path.push(0);
    Some(path)
}

/// Whether the drive under `file` pays for seeks (a spinning disk), where
/// reads side by side could cost more seeks than they save. `None` if the
/// host can't tell. Asked once per volume.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty,
    };
    static VOLUMES: Mutex<BTreeMap<Vec<u16>, Option<bool>>> = Mutex::new(BTreeMap::new());
    let path = volume_path(file)?;
    let mut volumes = VOLUMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&seeks) = volumes.get(&path) {
        return seeks;
    }
    // SAFETY: a NUL-terminated path; no access is asked, only queries.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let seeks = (handle != INVALID_HANDLE_VALUE).then(|| {
        // SAFETY: a handle we just opened and nobody else owns; closed on drop.
        let volume = unsafe { std::fs::File::from_raw_handle(handle) };
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        /// `DEVICE_SEEK_PENALTY_DESCRIPTOR`, with its `BOOLEAN` read as the
        /// byte the driver writes (any byte but 0 is true), not as a `bool`.
        #[repr(C)]
        #[derive(Default)]
        struct Answer {
            version: u32,
            size: u32,
            incurs_seek_penalty: u8,
        }
        let mut answer = Answer::default();
        let mut size = 0u32;
        // SAFETY: both buffers are the sizes passed; the call is synchronous.
        let ok = unsafe {
            DeviceIoControl(
                volume.as_raw_handle(),
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                (&raw mut answer).cast(),
                size_of_val(&answer) as u32,
                &mut size,
                std::ptr::null_mut(),
            )
        };
        (ok != 0 && size as usize >= size_of_val(&answer))
            .then_some(answer.incurs_seek_penalty != 0)
    });
    let seeks = seeks.flatten();
    volumes.insert(path, seeks);
    seeks
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    /// Within a class, the lane with the oldest submitted batch first, not
    /// the one that has started the fewest bytes ([`order_oldest`]).
    oldest: bool,
    /// Workers waiting in [`work`] for a read to start ([`wake`]).
    idle: usize,
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]; with
    /// [`order_oldest`] a batch's costliest first, [`Lanes::submit`]),
    /// status entries not written, reads running, and failures not yet
    /// reported.
    reads: VecDeque<Waiting>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

/// A read not started: its number, the request, when it was submitted, and
/// its destination ([`Command::Read`]).
type Waiting = (u64, QueuedRequest, Stamp, Option<Destination>);

// SAFETY: requests point into title memory and our own objects; file sources
// and status arrays count their references atomically, and title buffers stay
// valid until the title has seen them complete.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// The most workers the default starts on a host with `ram_gib` GiB of
/// installed RAM (`None`: unknown): 4 at 16 GiB or less, 6 at 24 or less, 12
/// at 32 or less, 16 at 64 or less, 24 above, 8 if unknown. Each worker holds
/// its decode buffers (two scratch buffers of up to [`SCRATCH_RETAIN_CAP`]
/// kept between requests, more while a bigger request runs) on top of the
/// title, the GPU side's own and the pipeline compiles. Ported from larp-amd
/// (`memory_cap`, commit c9c684d, GPL-3.0-or-later).
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gib) if gib <= 16 => 4,
        Some(gib) if gib <= 24 => 6,
        Some(gib) if gib <= 32 => 12,
        Some(gib) if gib <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

/// `VICITY_DSTORAGE_WORKERS`: how many workers run the requests. Unset: one
/// per logical processor, at most [`memory_cap`] by the installed RAM. A
/// number (1 to 64): that many, whatever the RAM. `all`: one per logical
/// processor (the previous default).
fn workers_from(text: Option<&str>, ram_gib: Option<u64>, parallelism: usize) -> usize {
    let parallelism = parallelism.max(1);
    match text.map(str::trim) {
        Some("all") => parallelism,
        Some(text) if let Ok(n) = text.parse::<usize>() => n.clamp(1, 64),
        _ => parallelism.min(memory_cap(ram_gib)),
    }
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes::new(
                    staging_override().unwrap_or(STAGING),
                    order_oldest(),
                )),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let ram_gib = installed_ram_kib().map(|kib| kib >> 20);
        let workers = workers_from(
            std::env::var("VICITY_DSTORAGE_WORKERS").ok().as_deref(),
            ram_gib,
            parallelism,
        );
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| work(scheduler))
                    .is_ok()
            })
            .count();
        tracing::debug!(
            workers = started,
            ram_gib,
            processors = parallelism,
            order = if order_oldest() {
                "oldest batch first"
            } else {
                "fair by bytes"
            },
            wake = if wake_one() { "one per read" } else { "all" },
            "dstorage: workers"
        );
        #[cfg(feature = "diagnostics")]
        vicity_gpu::on_report(stats::report);
        #[cfg(not(feature = "diagnostics"))]
        super::gameinput::register_reports();
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

// The oldest batch first and one worker woken per read are ported from
// VIctory-xmem, commit 3b72421 (GPL-3.0-or-later): `order_oldest`, `wake`,
// `cost` and `Lanes::start`/`Lanes::submit` below.

/// `VICITY_DSTORAGE_ORDER`: in which order the workers start the reads of
/// queues of one priority. `fair` (the default): the queue that has started
/// the fewest bytes first. `oldest`: the oldest submitted batch first, and in
/// each batch its costliest reads first ([`cost`]). The round robin between
/// priorities is the same in both.
///
/// VIctory's reason for `oldest`: the title's queues are the slots of one
/// batch ring it retires in order (it asks the oldest batch whether it is
/// done and stops at the first that is not), so a batch done before an
/// older one is not seen until that one is, and sharing the workers fairly
/// between the batches in flight finishes every one of them late. The
/// cost: a small read submitted behind a big batch of another queue of its
/// priority waits until every read of that batch has started (never longer:
/// what is submitted later can't pass it), where `fair` starts it next.
/// Not measured in our build, so `fair` stays the default.
fn order_oldest() -> bool {
    static OLDEST: OnceLock<bool> = OnceLock::new();
    *OLDEST.get_or_init(|| std::env::var("VICITY_DSTORAGE_ORDER").is_ok_and(|v| v.trim() == "oldest"))
}

/// `VICITY_DSTORAGE_WAKE`: how many idle workers new reads wake. `one` (the
/// default): one per read, at most every idle worker. `all`: every worker,
/// as before; woken for a submit of a few reads, most found them taken and
/// went back to sleep, through the one lock the title's enqueues take.
fn wake_one() -> bool {
    static ONE: OnceLock<bool> = OnceLock::new();
    *ONE.get_or_init(|| !std::env::var("VICITY_DSTORAGE_WAKE").is_ok_and(|v| v.trim() == "all"))
}

/// Wakes workers for `reads` reads just put to them ([`wake_one`]); with
/// the scheduler's lock held (`lanes`). No read is left without a worker:
/// every worker that is not waiting looks for the next read before it does,
/// and one that starts a read with more waiting wakes another ([`work`]),
/// so a wake that went to a worker already woken (`idle` counts a woken
/// worker until it has the lock again) is made up for.
fn wake(scheduler: &Scheduler, lanes: &Lanes, reads: usize) {
    if !wake_one() {
        scheduler.work.notify_all();
        return;
    }
    for _ in 0..reads.min(lanes.idle) {
        scheduler.work.notify_one();
    }
}

/// What a read is thought to cost a worker, in nanoseconds, for the order of
/// a batch's reads ([`order_oldest`]): its read (about 2 ns a byte, between a
/// read from the host's file cache and one from the disk) and its decoding,
/// from one thread's rates on the title's own streams as VIctory measured
/// them (zlib 860 MB/s out; BCPack BC1 244, BC5 224, BC7 141, BC6 135 MB/s
/// out). The few multi-megabyte BC7 levels are what keep a batch running
/// longest: started first, the batch's other reads run beside them instead
/// of after. (A BCPack read the store holds costs less than this says; it
/// only starts earlier in its batch.)
fn cost(request: &Request) -> u64 {
    let options = request.options;
    let read = if options & MEMORY_SOURCE != 0 {
        0
    } else {
        2 * u64::from(request.source_size) + 50_000
    };
    // Picoseconds a byte out.
    let per_byte = match ((options & BCPACK) >> 1, options & ZLIB != 0) {
        (0, true) => 1_200,
        (0, false) => 0,
        (bc, zlib) => {
            let bc = match bc {
                1 | 4 => 4_100,
                3 | 5 => 4_500,
                _ => 7_400,
            };
            // The zlib stage inflates the packed stream, smaller than the blocks.
            bc + if zlib { 800 } else { 0 }
        }
    };
    read + u64::from(request.destination_size) * per_byte / 1000
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler) {
    let mut lanes = scheduler.lock();
    loop {
        let Some(mut job) = lanes.start() else {
            lanes.idle += 1;
            lanes = scheduler
                .work
                .wait(lanes)
                .unwrap_or_else(|e| e.into_inner());
            lanes.idle -= 1;
            continue;
        };
        // More reads waiting and a worker idle: one more goes ([`wake`]).
        if wake_one() && lanes.idle > 0 && lanes.lanes.values().any(|l| !l.reads.is_empty()) {
            scheduler.work.notify_one();
        }
        drop(lanes);
        stats::started(job.queued);
        let result = execute(&job.request, job.into.as_ref());
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take() {
            vicity_gpu::mips::landed(into, result.is_ok());
        }
        stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
        // `VICITY_RT_STREAM_PROBE`: a read from a BVH pack completed ([`bvh_landed`]).
        if bvh_probe()
            && result.is_ok()
            && let Some(file) = job.request.file_source()
            // SAFETY: the request holds a reference on its file until `release_file` below.
            && unsafe { &(*file).state }.bvh4
        {
            bvh_landed(u64::from(job.request.destination_size));
        }
        // Its file goes before the lock is taken and before `Lanes::finish` writes the status entries after it:
        // the title may let the file go as soon as it sees them, and the last reference's release closes it.
        job.request.release_file();
        lanes = scheduler.lock();
        lanes.finish(&job, result.map(drop));
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    fn new(staging: u64, oldest: bool) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            oldest,
            idle: 0,
        }
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes (with [`order_oldest`]: its
    /// lane with the oldest submitted batch), if the staging buffer has room
    /// for it (or nothing else holds any).
    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        // A lane's first read is of its oldest batch, whose reads all lie
        // between that batch's submit and the next ([`Lanes::submit`]), so
        // the first reads' numbers order the lanes' oldest batches.
        let oldest = self.oldest;
        let (_, _, id) = busy()
            .filter(|(_, l)| l.class == class)
            .filter_map(|(&id, l)| {
                let first = l.reads.front()?.0;
                Some(if oldest {
                    (first, 0, id)
                } else {
                    (l.clock, first, id)
                })
            })
            .min()?;
        let lane = self.lanes.get_mut(&id)?;
        let staging = staging_bytes(&lane.reads.front()?.1);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            stats::refused();
            return None;
        }
        let (seq, request, queued, into) = lane.reads.pop_front()?;
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued,
        })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills). Returns the reads it added.
    ///
    /// Each read keeps the number of its place in the queue (a status entry
    /// waits for every read numbered below it, and reports the first failure
    /// by number). With [`order_oldest`], the reads between two status
    /// entries (a batch) are started costliest first: the lane's reads stay
    /// grouped by batch, batches in order, so its first read is still of its
    /// oldest batch and numbered below that batch's status entry
    /// ([`Lane::flush`]).
    fn submit(&mut self, id: u64) -> usize {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return 0;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return 0;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        let oldest = self.oldest;
        let before = lane.reads.len();
        // Where the reads of the batch being added start in `reads`.
        let mut batch = before;
        let costliest_first = |reads: &mut VecDeque<Waiting>, from: usize| {
            if oldest && reads.len() - from > 1 {
                reads.make_contiguous()[from..].sort_by_key(|r| std::cmp::Reverse(cost(&r.1)));
            }
        };
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => lane.reads.push_back((seq, request, now, into)),
                Command::Status(mut status) => {
                    costliest_first(&mut lane.reads, batch);
                    batch = lane.reads.len();
                    status.submitted = now;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        costliest_first(&mut lane.reads, batch);
        let added = lane.reads.len() - before;
        lane.flush();
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
        added
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Raw reads go straight to their
/// destination, memory sources need none (as on the console).
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    // Reads never started: their files are let go once the lock is (below).
    let mut dropped = Vec::new();
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, _) = command {
            destinations.remove(r.address_destination());
            dropped.push(r);
        }
    }
    for (_, r, _, _) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped.push(r);
    }
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
    drop(lanes);
    drop(dropped);
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }

    /// Our file object, for a request read from a file that [`execute`] runs (none for a memory source, for
    /// options it refuses without looking at the source, or for none).
    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null()).then(|| self.source.cast_mut().cast())
    }
}

/// A read enqueued and not finished, holding a reference on its file: a title that releases its `IDStorageFile`
/// after enqueueing a read from it (allowed: the console's runtime holds the file for its requests) no longer frees
/// the file object while the read waits or runs, which read freed memory (`file_id`, `read_from`). Ported from Jaxe
/// v2026.12.11.1 (upstream credits a community fork).
struct QueuedRequest {
    request: Request,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self { request }
    }

    /// Lets its file go now (a worker, before the scheduler's lock and the status entries after it).
    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = std::ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_file();
    }
}

impl std::ops::Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`vicity_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`vicity_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`vicity_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`vicity_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(QueuedRequest, Option<Destination>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| vicity_gpu::mips::destination(at, len));
    queue(this, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return; // closed: dropped (a status releases its array)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            let added = lanes.submit(id);
            wake(scheduler, &lanes, added);
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = vicity_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    let added = lanes.submit(id);
    wake(scheduler, &lanes, added);
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Says why a request failed; its result.
fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = vicity_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        let bounce = options & MEMORY_SOURCE == 0;
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                if !bounce {
                    return read_into(request, out).map(|()| size);
                }
                let mut data = ScratchBuf::take(&SCRATCH_A, size);
                read_into(request, &mut data)?;
                out.copy_from_slice(&data);
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    let read = || read_source(request).map_err(|hr| fail(hr, "reading the source"));
    let file = file_id(request);
    let raw = if store::needs_range(request, file) { Some(read()?) } else { None };
    let wanted = store::wanted(request, file, raw.as_deref());
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let Some(stored) = &stored && !store::check() {
        if let Some(raw) = &raw {
            store::identity_hit(raw.len());
        }
        let bytes = stored.bytes();
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = unpacked_source(request, bc, match raw { Some(bytes) => bytes, None => read()? })?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let result = unpack(request, bc, tables, &source, out);
            if let (Some(wanted), Some(stored)) = (&wanted, &stored) {
                // In compare mode only a successful fresh decode is authoritative.
                wanted.checked(request, stored.bytes(), result.ok().map(|n| &out[..n]));
                return result;
            }
            let n = result?;
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request has run.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// Reusable worker-thread scratch buffers (ported from a fork of this layer, GPL-3.0-or-later)
/// so streamed requests avoid repeated multi-megabyte heap allocation/free churn.
const SCRATCH_RETAIN_CAP: usize = 8 << 20;

thread_local! {
    static SCRATCH_A: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    static SCRATCH_B: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

struct ScratchBuf {
    slot: &'static std::thread::LocalKey<Cell<Vec<u8>>>,
    buf: Vec<u8>,
}

impl ScratchBuf {
    fn take(slot: &'static std::thread::LocalKey<Cell<Vec<u8>>>, len: usize) -> Self {
        let mut buf = slot.with(Cell::take);
        buf.resize(len, 0);
        Self { slot, buf }
    }

    fn truncate(&mut self, len: usize) {
        self.buf.truncate(len);
    }
}

impl Deref for ScratchBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf
    }
}

impl DerefMut for ScratchBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buf
    }
}

impl Drop for ScratchBuf {
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        if buf.capacity() > SCRATCH_RETAIN_CAP {
            buf = Vec::new();
        }
        self.slot.with(|cell| cell.set(buf));
    }
}

enum SourceBuf {
    Borrowed(&'static [u8]),
    Scratch(ScratchBuf),
}

impl Deref for SourceBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            SourceBuf::Borrowed(s) => s,
            SourceBuf::Scratch(s) => s,
        }
    }
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated.
fn unpacked_source(request: &Request, bc: u8, source: SourceBuf) -> Result<SourceBuf, HRESULT> {
    if bc != 0 && request.options & ZLIB != 0 {
        let mut packed = ScratchBuf::take(&SCRATCH_B, request.intermediate_size as usize);
        let n = inflate(&source, &mut packed).map_err(|hr| fail(request, hr, "zlib"))?;
        packed.truncate(n);
        return Ok(SourceBuf::Scratch(packed));
    }
    Ok(source)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables))
            .map(|()| out.len())
            .map_err(|e| fail(request, INVALID_DATA, &e.to_string())),
        None => inflate(source, out).map_err(|hr| fail(request, hr, "zlib")),
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = vicity_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, out))
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    if use_libdeflate() {
        inflate_libdeflate(source, out)
    } else {
        inflate_zlib_rs(source, out)
    }
}

/// `VICITY_DSTORAGE_INFLATE`: what inflates zlib streams. Unset (or
/// `libdeflate`): libdeflate, in one call into the whole destination (every
/// request knows its destination's size, which is all it needs). `zlib`:
/// zlib-rs, streaming, as before. Both give the same bytes and the same
/// failures ([`inflate`]), so the store's entries stand either way. The
/// store already serves repeated BCPack requests without inflating; this
/// is for the others (the store's misses, zlib-only requests).
///
/// Ported from vodka (`LARP_INFLATE=zlib` reverts, commit 682324b) and
/// VIctory-xmem (`VICTORY_DSTORAGE_LIBDEFLATE`, commit 3b72421), both
/// GPL-3.0-or-later; libdeflate itself is MIT.
fn use_libdeflate() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = libdeflate_from(std::env::var("VICITY_DSTORAGE_INFLATE").ok().as_deref());
        tracing::debug!(
            inflate = if on { "libdeflate" } else { "zlib-rs" },
            "dstorage: zlib streams (VICITY_DSTORAGE_INFLATE)"
        );
        on
    })
}

fn libdeflate_from(text: Option<&str>) -> bool {
    !matches!(text.map(str::trim), Some("zlib" | "zlib-rs" | "0"))
}

/// [`inflate`] by libdeflate, one decompressor per worker.
fn inflate_libdeflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static WHOLE: std::cell::RefCell<libdeflater::Decompressor> =
            std::cell::RefCell::new(libdeflater::Decompressor::new());
    }
    WHOLE.with_borrow_mut(|whole| {
        // An empty destination: a 1-byte one, so that a stream with bytes
        // in it fails below as zlib-rs's does, and libdeflate is never
        // handed an empty slice's dangling pointer.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        match whole.zlib_decompress(source, dest) {
            Ok(written) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream (libdeflate)");
                Err(INVALID_DATA)
            }
        }
    })
}

/// [`inflate`] by zlib-rs, streaming into `out`.
fn inflate_zlib_rs(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables ViCity ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    tracing::info!("dstorage: BCPack lanes: {} (VICITY_BCPACK_AVX2=0 for scalar)", bcpack::lanes_in_use());
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<SourceBuf, HRESULT> {
    let _zone = vicity_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(SourceBuf::Borrowed(bytes));
    }
    let mut bytes = ScratchBuf::take(&SCRATCH_A, size);
    read_into(request, &mut bytes)?;
    Ok(SourceBuf::Scratch(bytes))
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = vicity_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request has run.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let reader = state.reader();
    let file = reader.as_ref().unwrap_or(&state.file);
    let mut done = 0;
    let read = loop {
        if done == out.len() {
            break Ok(());
        }
        match file.seek_read(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) => break Err(from_win32(&error)),
        }
    };
    if let Some(reader) = reader {
        state.give_back(reader);
    }
    read
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`vicity_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = vicity_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    vicity_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    vicity_gpu::kernel_wrote(request.destination as usize, len);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
static QUEUE_VTABLE: Methods<12> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    /// Held by the tests that put reads to the process's scheduler and its
    /// workers: one starts a read by hand and expects its own queue's.
    static SCHEDULER_TESTS: Mutex<()> = Mutex::new(());

    fn scheduler_test() -> MutexGuard<'static, ()> {
        SCHEDULER_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A file of 64 bytes 0..64 in the temporary folder, and a plain read
    /// of it through `file`.
    fn bytes_file(what: &str) -> (std::path::PathBuf, Vec<u8>) {
        let path =
            std::env::temp_dir().join(format!("vicity-dstorage-{what}-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        (path, bytes)
    }

    fn read_of(file: *mut c_void, offset: u64, size: u32) -> Request {
        Request {
            options: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: size,
            source: file.cast_const(),
            offset,
            source_size: size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    #[test]
    fn unidentified_pack_reads_the_source_and_propagates_short_reads() {
        let (path, _) = bytes_file("unidentified");
        std::fs::write(&path, [3u8; 128]).unwrap();
        let state = File::new(std::fs::File::open(&path).unwrap(), false, None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let mut req = read_of(file, 0, 128);
        req.options = 1 << 1;
        req.destination_size = 8;
        let mut out = [0u8; 8];
        req.destination = out.as_mut_ptr().cast();
        assert!(file_id(&req).is_none());
        let source = read_source(&req).unwrap();
        assert_eq!(&*source, &[3; 128]);
        assert!(store::wanted(&req, file_id(&req), Some(&source)).is_none());
        drop(source);
        req.offset = 1;
        assert!(matches!(execute(&req, None), Err(END_OF_FILE)));
        release::<File>(file.cast());
        std::fs::remove_file(path).unwrap();
    }

    fn kept_readers(file: *mut c_void) -> usize {
        // SAFETY: a file object the test created and still holds.
        let state = &unsafe { &*file.cast::<Instance<File>>() }.state;
        state.readers.lock().unwrap().len()
    }

    /// Workers reading one file at once each read through a handle of
    /// their own, which is kept for the next read.
    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let (path, bytes) = bytes_file("readers");
        let state = File::new(std::fs::File::open(&path).unwrap(), true, None);
        let (mut a, mut b) = (state.reader().unwrap(), state.reader().unwrap());
        let handles = [
            state.file.as_raw_handle(),
            a.as_raw_handle(),
            b.as_raw_handle(),
        ];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        // Each its own file object (a duplicated handle would share one, and
        // its reads would still wait for each other): positions are apart.
        use std::io::Seek;
        a.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(b.stream_position().unwrap(), 0);
        state.give_back(a);
        state.give_back(b);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let mut out = [0u8; 16];
        assert_eq!(read_from(&read_of(file, 40, 16), &mut out), Ok(()));
        assert_eq!(out[..], bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(
            read_from(&read_of(file, 40, 32), &mut past),
            Err(END_OF_FILE)
        );
        // Both handles back in the pool after a read and a failed one.
        assert_eq!(kept_readers(file), 2);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// With side-by-side reads off (the switch, or a drive that seeks or
    /// can't tell) no handle is opened: reads go through the file's own.
    #[test]
    fn reads_side_by_side_only_when_asked() {
        let (path, bytes) = bytes_file("side-by-side");
        for side_by_side in [true, false] {
            let state = File::new(std::fs::File::open(&path).unwrap(), side_by_side, None);
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let mut out = [0u8; 16];
            assert_eq!(read_from(&read_of(file, 8, 16), &mut out), Ok(()));
            assert_eq!(out[..], bytes[8..24]);
            assert_eq!(kept_readers(file), usize::from(side_by_side));
            release::<File>(file.cast());
        }
        assert_eq!(own_handles_from(None), OwnHandles::Auto);
        assert_eq!(own_handles_from(Some("auto")), OwnHandles::Auto);
        assert_eq!(own_handles_from(Some(" 0 ")), OwnHandles::Never);
        assert_eq!(own_handles_from(Some("1")), OwnHandles::Always);

        // The real query, through `open_file`: the file starts the way the
        // drive answers (this test runs with the switch unset).
        if own_handles() == OwnHandles::Auto {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let mut raw = std::ptr::null_mut();
            assert_eq!(
                open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw),
                S_OK
            );
            // SAFETY: just created and not shared.
            let state = &unsafe { &*raw.cast::<Instance<File>>() }.state;
            let seeks = seek_penalty(&state.file);
            assert_eq!(
                state.no_readers.load(Ordering::Relaxed),
                seeks != Some(false)
            );
            // Asked again: the volume's answer is kept.
            assert_eq!(seek_penalty(&state.file), seeks);
            release::<File>(raw.cast());
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// A read enqueued from a file the title then lets go still reads it: the queued read holds the file
    /// (`QueuedRequest`), and lets it go when it has run; a memory source holds nothing.
    #[test]
    fn a_queued_read_holds_its_file_until_it_has_run() {
        let (path, bytes) = bytes_file("held");
        let state = File::new(std::fs::File::open(&path).unwrap(), false, None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let refs = || {
            // SAFETY: a file object the test created; read while a reference is held.
            unsafe { &*file.cast::<Instance<File>>() }.refs.load(Ordering::Relaxed)
        };
        let mut queued = QueuedRequest::new(read_of(file, 8, 16));
        assert_eq!(refs(), 2);
        // The title releases its file with the read still queued: the file stays.
        release::<File>(file.cast());
        assert_eq!(refs(), 1);
        let mut out = [0u8; 16];
        assert_eq!(read_from(&queued, &mut out), Ok(()));
        assert_eq!(out[..], bytes[8..24]);
        // Run: the read's reference is the last, and it goes once (not again when it is dropped).
        queued.release_file();
        assert!(queued.source.is_null());
        drop(queued);

        // A memory source and a refused option take no reference.
        let other = Instance::create(
            Object::new("dstorage file", &FILE_VTABLE),
            File::new(std::fs::File::open(&path).unwrap(), false, None),
        );
        for options in [MEMORY_SOURCE, PAGE_DESTINATION] {
            let queued = QueuedRequest::new(Request { options, ..read_of(other, 0, 16) });
            // SAFETY: as above.
            assert_eq!(unsafe { &*other.cast::<Instance<File>>() }.refs.load(Ordering::Relaxed), 1);
            drop(queued);
        }
        release::<File>(other.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// A file the host refuses to reopen (here: held without sharing)
    /// stops trying and reads through its own handle, to the end and past.
    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let (path, bytes) = bytes_file("unshared");
        let unshared = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let state = File::new(unshared, true, None);
        assert!(state.reader().is_none());
        assert!(state.no_readers.load(Ordering::Relaxed));

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        for _ in 0..2 {
            let mut out = [0u8; 16];
            assert_eq!(read_from(&read_of(file, 48, 16), &mut out), Ok(()));
            assert_eq!(out[..], bytes[48..64]);
            assert_eq!(
                read_from(&read_of(file, 56, 16), &mut out),
                Err(END_OF_FILE)
            );
        }
        assert_eq!(kept_readers(file), 0);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// A read of `size` bytes into nowhere (the scheduler's tests never
    /// run it), enqueued on lane `id`.
    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let r = Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: size,
            source: std::ptr::null(),
            offset: 0,
            source_size: size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let lane = lanes.lanes.get_mut(&id).unwrap();
        lane.unsubmitted.push(Command::Read(QueuedRequest::new(r), None));
    }

    fn status_array(capacity: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        let made = create_status_array(
            std::ptr::null(),
            capacity,
            std::ptr::null(),
            std::ptr::null(),
            &mut raw,
        );
        assert_eq!(made, S_OK);
        raw.cast()
    }

    fn status_in(lanes: &mut Lanes, id: u64, array: Array, index: u32) {
        add_ref_instance(array);
        // SAFETY: an array the test created and holds.
        let entries = unsafe { &(*array).state.entries };
        entries[index as usize].store(E_PENDING, Ordering::Release);
        let status = Status {
            array,
            index,
            submitted: Stamp::now(),
        };
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Status(status));
    }

    /// Starts `n` reads, finishing each before the next; their lanes.
    fn run(l: &mut Lanes, n: usize) -> Vec<u64> {
        (0..n)
            .map(|_| {
                let job = l.start().unwrap();
                l.finish(&job, Ok(()));
                job.lane
            })
            .collect()
    }

    /// The title's batches, one per queue, start in the order they were
    /// submitted whatever the bytes each queue started before; fairly
    /// shared, they interleave.
    #[test]
    fn the_oldest_batch_starts_first() {
        for oldest in [false, true] {
            let mut l = Lanes::new(STAGING, oldest);
            let array = status_array(3);
            for id in 0..3 {
                l.lanes.insert(id, Lane::new(1, 4096));
            }
            // Queue 2 has started more bytes before: fairness puts it last.
            l.lanes.get_mut(&2).unwrap().clock = 1 << 30;
            for (index, id) in [2, 0, 1].into_iter().enumerate() {
                for _ in 0..4 {
                    read(&mut l, id, MEMORY_SOURCE, 4096);
                }
                status_in(&mut l, id, array, index as u32);
                assert_eq!(l.submit(id), 4);
            }
            let order = run(&mut l, 12);
            if oldest {
                assert_eq!(order, [2, 2, 2, 2, 0, 0, 0, 0, 1, 1, 1, 1]);
            } else {
                assert_eq!(order, [0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 2, 2]);
            }
            for index in 0..3 {
                assert_eq!(status_result(array, index), S_OK);
            }
            release(array);
        }
    }

    /// Within a batch the costliest reads start first; the status entry
    /// still waits for all of them and reports the first failure in the
    /// queue's order, not the order they ran in; the next batch's reads wait
    /// for the batch before.
    #[test]
    fn a_batchs_costliest_reads_start_first() {
        let mut l = Lanes::new(1 << 30, true);
        l.lanes.insert(0, Lane::new(1, 4096));
        let array = status_array(2);
        let bc7 = 7 << 1;
        // 0: zlib 64 KiB, 1: BC7 4 MiB, 2: raw 16 KiB, 3: BC1 256 KiB, then the status (4).
        read(&mut l, 0, ZLIB, 64 << 10);
        read(&mut l, 0, bc7, 4 << 20);
        read(&mut l, 0, 0, 16 << 10);
        read(&mut l, 0, 1 << 1, 256 << 10);
        status_in(&mut l, 0, array, 0);
        // The next batch: an 8 MiB zlib read (5), costlier than all of the
        // first batch but one, and its status (6).
        read(&mut l, 0, ZLIB, 8 << 20);
        status_in(&mut l, 0, array, 1);
        assert_eq!(l.submit(0), 5);
        let jobs: Vec<Job> = (0..5).map(|_| l.start().unwrap()).collect();
        let seqs: Vec<u64> = jobs.iter().map(|j| j.seq).collect();
        assert_eq!(seqs, [1, 3, 0, 2, 5]);
        let results = || (status_result(array, 0), status_result(array, 1));
        // The raw read (2) fails first, then the zlib one (0): the entry says
        // the zlib one's, first in the queue.
        l.finish(&jobs[3], Err(E_INVALIDARG));
        l.finish(&jobs[0], Ok(()));
        l.finish(&jobs[4], Ok(()));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[2], Err(INVALID_DATA));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Ok(()));
        assert_eq!(results(), (INVALID_DATA, S_OK));
        release(array);
    }

    /// With the oldest batch first the round robin between priorities
    /// stays; within one, the queue submitted first goes first. Shared
    /// fairly, the queues of a priority take turns.
    #[test]
    fn both_orders_keep_the_priorities_round_robin() {
        for oldest in [false, true] {
            let mut l = Lanes::new(STAGING, oldest);
            l.lanes.insert(0, Lane::new(0, 4096));
            l.lanes.insert(1, Lane::new(1, 4096));
            l.lanes.insert(2, Lane::new(1, 4096));
            for _ in 0..400 {
                for id in 0..3 {
                    read(&mut l, id, MEMORY_SOURCE, 4096);
                }
            }
            for id in 0..3 {
                assert_eq!(l.submit(id), 400);
            }
            let mut started = [0u32; 3];
            for lane in run(&mut l, 330) {
                started[lane as usize] += 1;
            }
            assert_eq!(started[0], 30, "{started:?}");
            if oldest {
                assert_eq!(started, [30, 300, 0]);
            } else {
                assert!(started[1].abs_diff(started[2]) <= 1, "{started:?}");
            }
        }
    }

    /// What `oldest` costs a small read: submitted behind a big batch of
    /// another queue of its priority it starts after every read of that
    /// batch (fairly shared, next), and never later: a batch submitted after
    /// it does not pass it.
    #[test]
    fn a_small_read_behind_a_big_batch_waits_for_that_batch_only() {
        for oldest in [false, true] {
            let mut l = Lanes::new(STAGING, oldest);
            for id in 0..3 {
                l.lanes.insert(id, Lane::new(0, 4096));
            }
            for _ in 0..100 {
                read(&mut l, 0, MEMORY_SOURCE, 1 << 20);
            }
            l.submit(0);
            // One read started: queue 0 has started bytes, queue 1 none.
            assert_eq!(run(&mut l, 1), [0]);
            read(&mut l, 1, MEMORY_SOURCE, 4096);
            l.submit(1);
            for _ in 0..100 {
                read(&mut l, 2, MEMORY_SOURCE, 1 << 20);
            }
            l.submit(2);
            let order = run(&mut l, 200);
            let small = order.iter().position(|&lane| lane == 1).unwrap();
            if oldest {
                assert_eq!(small, 99, "{order:?}");
                assert!(order[..small].iter().all(|&lane| lane == 0), "{order:?}");
            } else {
                assert_eq!(small, 0, "{order:?}");
            }
        }
    }

    /// Reads put to the workers by many queues from many threads at once
    /// (submitted by the title, and by full queues), with the workers woken
    /// as `VICITY_DSTORAGE_WAKE` says (one per read when unset): every status
    /// entry is written and every destination filled.
    #[test]
    fn submits_from_many_threads_all_complete() {
        let _alone = scheduler_test();
        const THREADS: usize = 8;
        const BATCHES: usize = 40;
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let (queue, array) = (queue_for_test(), status_array(1));
                    let source: Vec<u8> = (0..4096 + t).map(|i| (i * 7 + t) as u8).collect();
                    let len = source.len();
                    for b in 0..BATCHES {
                        // Up to 9 reads: more than the queue of 8 holds.
                        let n = 1 + (b * 7 + t) % 9;
                        let mut out = vec![0u8; len * n];
                        for i in 0..n {
                            let r = Request {
                                options: MEMORY_SOURCE,
                                destination: out[i * len..].as_mut_ptr().cast(),
                                _page_offset: 0,
                                destination_size: len as u32,
                                source: source.as_ptr().cast(),
                                offset: 0,
                                source_size: len as u32,
                                intermediate_size: 0,
                                tag: 0,
                                name: std::ptr::null(),
                            };
                            enqueue_request(queue, &r);
                        }
                        enqueue_status(queue, array, 0);
                        submit(queue);
                        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                        while status_result(array, 0) == E_PENDING {
                            assert!(
                                std::time::Instant::now() < until,
                                "thread {t} batch {b}: no completion"
                            );
                            std::thread::yield_now();
                        }
                        assert_eq!(status_result(array, 0), S_OK, "thread {t} batch {b}");
                        assert!(out.chunks(len).all(|c| c == source));
                    }
                    close(queue);
                    release(queue);
                    release(array);
                });
            }
        });
    }

    /// libdeflate and zlib-rs agree on every stream: the bytes, a stream
    /// shorter than its destination, one longer, an empty one, bytes after
    /// the stream, and broken ones.
    #[test]
    fn both_inflaters_give_the_same_results() {
        let zlib = |data: &[u8], level: i32| {
            let mut c =
                libdeflater::Compressor::new(libdeflater::CompressionLvl::new(level).unwrap());
            let mut out = vec![0u8; c.zlib_compress_bound(data.len())];
            let n = c.zlib_compress(data, &mut out).unwrap();
            out.truncate(n);
            out
        };
        // Compressible with some noise, and pure noise (stored blocks).
        let mut x = 0x1234_5678u32;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        let text: Vec<u8> = (0..300_000u32)
            .map(|i| b"dstorage "[(i % 9) as usize] ^ ((i / 4096) as u8 & 3))
            .collect();
        let random = noise(70_000);
        let mut cases: Vec<(Vec<u8>, usize)> = Vec::new();
        for data in [&text[..], &random[..], &text[..1], &[][..]] {
            for level in [0, 1, 6, 12] {
                let stream = zlib(data, level);
                for room in [
                    data.len(),
                    data.len() + 100,
                    data.len().saturating_sub(1),
                    0,
                ] {
                    cases.push((stream.clone(), room));
                }
                let mut trailing = stream.clone();
                trailing.extend_from_slice(b"after the stream");
                cases.push((trailing, data.len()));
                let mut adler = stream.clone();
                *adler.last_mut().unwrap() ^= 1;
                cases.push((adler, data.len()));
                cases.push((stream[..stream.len() - 1].to_vec(), data.len()));
                cases.push((stream[..stream.len() / 2].to_vec(), data.len()));
                let mut header = stream.clone();
                header[0] ^= 0x10;
                cases.push((header, data.len()));
            }
        }
        cases.push((Vec::new(), 16));
        cases.push((noise(64), 1024));
        let mut agreed_ok = 0;
        for (i, (stream, room)) in cases.iter().enumerate() {
            let (mut a, mut b) = (vec![0u8; *room], vec![0u8; *room]);
            let by_libdeflate = inflate_libdeflate(stream, &mut a);
            let by_zlib_rs = inflate_zlib_rs(stream, &mut b);
            assert_eq!(
                by_libdeflate,
                by_zlib_rs,
                "case {i}: {} bytes into {room}",
                stream.len()
            );
            if let Ok(n) = by_libdeflate {
                assert_eq!(a[..n], b[..n], "case {i}");
                agreed_ok += 1;
            }
        }
        // Both kinds were seen: streams that inflate and ones that fail.
        assert!(
            agreed_ok > 20 && agreed_ok < cases.len(),
            "{agreed_ok} of {}",
            cases.len()
        );
        assert!(libdeflate_from(None) && libdeflate_from(Some("libdeflate")));
        assert!(!libdeflate_from(Some(" zlib ")) && !libdeflate_from(Some("0")));
    }

    /// The default number of workers is capped by the installed RAM; a
    /// number set wins, and `all` is one per logical processor.
    #[test]
    fn workers_by_ram_unless_set() {
        let default = |gib, processors| workers_from(None, gib, processors);
        assert_eq!(default(Some(8), 16), 4);
        assert_eq!(default(Some(15), 16), 4);
        assert_eq!(default(Some(16), 16), 4);
        assert_eq!(default(Some(17), 16), 6);
        assert_eq!(default(Some(24), 16), 6);
        assert_eq!(default(Some(25), 16), 12);
        assert_eq!(default(Some(32), 16), 12);
        assert_eq!(default(Some(33), 32), 16);
        assert_eq!(default(Some(64), 32), 16);
        assert_eq!(default(Some(65), 32), 24);
        assert_eq!(default(Some(128), 32), 24);
        assert_eq!(default(None, 12), 8);
        // Never more than the processors, never none.
        assert_eq!(default(Some(32), 4), 4);
        assert_eq!(default(Some(16), 0), 1);
        // Set: wins over the RAM, within 1 to 64.
        assert_eq!(workers_from(Some("12"), Some(16), 16), 12);
        assert_eq!(workers_from(Some(" 3 "), Some(128), 32), 3);
        assert_eq!(workers_from(Some("0"), Some(16), 16), 1);
        assert_eq!(workers_from(Some("500"), Some(16), 16), 64);
        assert_eq!(workers_from(Some("all"), Some(16), 16), 16);
        assert_eq!(workers_from(Some("all"), Some(16), 0), 1);
        // Anything else: the default.
        assert_eq!(workers_from(Some("many"), Some(16), 16), 4);
        assert_eq!(workers_from(Some(""), None, 16), 8);
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let _alone = scheduler_test();
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }
}
