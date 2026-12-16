//! Writing code while every other thread of the process is stopped.
//!
//! A mod can patch the title's code from a thread of its own as soon as the
//! image is mapped. The mod menu VISE does: its `vise_core.dll` comes in
//! through an `xinput1_4.dll` proxy, which our exe imports, so it runs
//! before the title is mapped, polls for the image, and hooks it by making a
//! page writable, writing, and putting the page's old protection back. Our
//! writes to the same code race with that both ways: its restore can make a
//! page read-only while we still write there (we fault; seen once in 382
//! runs, 0.4 s after start), and our restore can make its page read-only
//! between its protect and its write (it faults).
//!
//! [`write_code`] closes both. Every other thread is suspended, and seen
//! parked in its suspension, before any protection changes; each region of
//! the code gets back the protection it had then, so a hook left half done
//! finds its page as it left it; only then do the threads resume. A mod's
//! protect, write and restore then never interleave with ours.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    GetProcessIdOfThread, GetThreadPriority, OpenThread, ResumeThread, SetThreadPriority, Sleep,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_TIME_CRITICAL,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::System::WindowsProgramming::{
    SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION, THREAD_PRIORITY_ERROR_RETURN,
};

use crate::crash::Aligned16;

/// How long to wait for every suspended thread to park before the writes
/// go ahead anyway (a thread held in the kernel; it is still suspended).
/// A suspended thread parks the next time it gets a CPU, which on CPUs busy
/// with threads not yet suspended can take a few of their time slices (31
/// ms each, three times that in the foreground process); 1 s is room for
/// ten such. It is waited out only when a thread never parks, once, at
/// start-up.
///
/// The longest hold, then: a thread that never parks holds the others for
/// the whole wait, plus up to [`PAST_DEADLINE_ROUNDS`] rounds more (each a
/// snapshot of the system's threads) while rounds still find threads new to
/// suspend. A table that runs out ([`Fail::Full`]) lets the threads go and
/// starts again with a fresh deadline, up to [`ATTEMPTS`] attempts, so
/// [`write_code`] can take that many times as long, the threads let go
/// between attempts. That bounds the waiting for threads to park, not the
/// reads of each newly suspended thread's context, which have no timeout:
/// a thread in the kernel where the read cannot reach it yet (special APCs
/// held off) holds the writer, and the threads already stopped, as long as
/// it stays there.
const PARK_WAIT_MS: u64 = 1000;
/// Rounds past [`PARK_WAIT_MS`] that may still find threads new to suspend.
const PAST_DEADLINE_ROUNDS: u32 = 8;
/// Attempts of [`write_code`], each after a table ran out ([`Fail::Full`]).
const ATTEMPTS: usize = 16;
/// Rounds that wait for threads to park (nothing new to suspend) with
/// `Sleep(0)`, before the rest wait with `Sleep(1)`. `Sleep(0)` gives the
/// CPU to a thread ready to run, if there is one (to any, Microsoft
/// documents, since Server 2003), and measured with the loader's tests
/// pinned to one CPU it lets the suspended threads park: a round that only
/// takes another snapshot never saw them park, and two `Sleep(0)`s ended
/// all but one of 32 such waits per run. `Sleep(1)` lets every ready thread
/// run, but costs a timer tick, about 2 ms there and up to 15.6 ms at the
/// system's default resolution. Two is a compromise between the up to seven
/// `Sleep(0)` rounds of before, each a snapshot of the whole system when
/// they do not help, and `Sleep(1)` from the first wait. Interleaved at one
/// CPU, the longest freeze of a run had a median of 4.7 and 4.8 ms (two
/// sets) with up to seven, 4.8 and 5.0 with two, 5.9 and 5.9 with `Sleep(1)`
/// first; the worst of a set varied more than that on a shared machine.
const YIELDS: u32 = 2;
/// `KTHREAD_STATE`: `Terminated`, `Waiting`.
const TERMINATED: u32 = 4;
const WAITING: u32 = 5;
/// `KWAIT_REASON`: `Suspended`, `WrSuspended`.
const SUSPENDED: u32 = 5;
const WR_SUSPENDED: u32 = 12;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
/// Room for the first snapshot of the system's threads, and the most the
/// snapshot may grow to.
const SNAPSHOT_START: usize = 1 << 20;
const SNAPSHOT_MAX: usize = 1 << 28;

/// One writer at a time: two would suspend each other.
static WRITERS: Mutex<()> = Mutex::new(());

/// Held by whatever else of ours suspends other threads (`stacks`), so it
/// and a writer never suspend each other.
pub(crate) fn alone() -> MutexGuard<'static, ()> {
    WRITERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// What [`write_code`] did besides the writes, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stopped {
    /// Other threads suspended for the writes.
    pub(crate) threads: usize,
    /// Of those, the ones not seen parked when waiting gave up (0 normally).
    pub(crate) unparked: usize,
    /// Threads not held when the writes ended, so they ran on: started
    /// meanwhile, or never suspended (also in `unparked`). 0 normally.
    pub(crate) late: usize,
    /// Regions (runs of pages of one protection) put back.
    pub(crate) regions: usize,
    /// Of those, the ones whose protection could not be put back.
    pub(crate) unrestored: usize,
    /// From the first suspend to the last resume, and a little more, of the
    /// attempt that wrote: a table that ran out ([`Fail::Full`]) let the
    /// threads go and started again, and that time is not in it.
    /// About [`PARK_WAIT_MS`] or more means that attempt's wait for the
    /// threads to park ran out (its clock moves in steps of about 15.6 ms);
    /// the sure sign is `unparked` above 0, which only a wait that ran out
    /// gives.
    pub(crate) held: Duration,
}

/// Runs `write` with every other thread of the process stopped and the
/// pages of `ranges` (address, length) writable; then puts each region of
/// them back to the protection it had once the threads were stopped,
/// flushes them from the instruction cache, and resumes the threads.
///
/// # Safety
/// `ranges` are committed memory of this process (an image's code), and
/// `write` writes only inside them. `write` must not allocate, log, take a
/// lock, wait for another thread or panic: every other thread is
/// suspended, maybe holding the heap's lock or the log's.
pub(crate) unsafe fn write_code<R>(
    ranges: &[(usize, usize)],
    write: impl FnOnce() -> R,
) -> Result<(R, Stopped)> {
    // SAFETY: forwarded from the caller.
    unsafe { write_code_with_room(ranges, write, 512, 256) }
}

/// [`write_code`] with room for `threads` threads and `regions` regions to
/// start with.
///
/// # Safety
/// See [`write_code`].
unsafe fn write_code_with_room<R>(
    ranges: &[(usize, usize)],
    write: impl FnOnce() -> R,
    threads: usize,
    regions: usize,
) -> Result<(R, Stopped)> {
    let _alone = alone();
    // Room reserved now: nothing grows while the threads are stopped. A
    // table that runs out lets them go, grows, and starts again.
    let mut threads = Vec::with_capacity(threads.max(1));
    let mut regions = Vec::with_capacity(regions.max(1));
    let mut snapshot = Snapshot::new();
    for _ in 0..ATTEMPTS {
        // Raised by `freeze` just before it suspends a thread; put back once
        // the threads are resumed: on return after `close`, by the drop
        // below once `open`'s window dropped, or, if `write` unwinds, after
        // the window, which drops first.
        let mut boost = Boost::new();
        let fail = match open(&mut threads, &mut regions, ranges, &mut snapshot, &mut boost) {
            Ok((window, unparked)) => {
                let out = write();
                let stopped = window.close(&mut snapshot, unparked);
                let held = boost.since.map_or(Duration::ZERO, |since| since.elapsed());
                return Ok((out, Stopped { held, ..stopped }));
            }
            Err(fail) => fail,
        };
        // Not raised while a table grows, nor on the way out.
        drop(boost);
        match fail {
            Fail::Full => {
                // Both empty now (the threads resumed): twice the room.
                regions.clear();
                let (t, r) = (threads.capacity(), regions.capacity());
                threads.reserve(2 * t);
                regions.reserve(2 * r);
            }
            Fail::Win32(call, code) => {
                bail!("{call} failed: {}", std::io::Error::from_raw_os_error(code as i32))
            }
            Fail::Nt(call, status) => bail!("{call} failed: {:#x}", status as u32),
        }
    }
    bail!("threads or regions kept outgrowing their table")
}

/// The calling thread at `THREAD_PRIORITY_TIME_CRITICAL` from [`Boost::raise`]
/// until dropped, then at its own priority again. Stopping the others,
/// writing and resuming them is a run of short system calls; at its own
/// priority the thread shares busy CPUs with the threads not yet stopped or
/// already resumed, waiting out a time slice of each in turn, and the others
/// are held all that time. Raised, it runs as soon as it is ready; the
/// threads it gets ahead of are to stop anyway. It is raised only once a
/// thread is to be suspended, not while the tables and the snapshot's pages
/// are got with nothing stopped. A priority that could not be read is left
/// as it is, as it could not be put back.
struct Boost {
    /// When [`Boost::raise`] was called (whether or not it could raise the
    /// thread): just before the first thread was suspended.
    since: Option<Instant>,
    /// The priority to put back, if it was raised.
    old: Option<i32>,
}

impl Boost {
    /// Not raised yet.
    fn new() -> Boost {
        Boost {
            since: None,
            old: None,
        }
    }

    /// Raises the thread, if this is the first call.
    fn raise(&mut self) {
        if self.since.is_some() {
            return;
        }
        self.since = Some(Instant::now());
        // SAFETY: a query of this thread through its pseudo-handle.
        let old = unsafe { GetThreadPriority(GetCurrentThread()) };
        if old == THREAD_PRIORITY_ERROR_RETURN as i32 || old >= THREAD_PRIORITY_TIME_CRITICAL {
            return;
        }
        // SAFETY: as above; the pseudo-handle has every access.
        let raised =
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) } != 0;
        self.old = raised.then_some(old);
    }
}

impl Drop for Boost {
    fn drop(&mut self) {
        if let Some(old) = self.old {
            // SAFETY: as in `raise`.
            unsafe { SetThreadPriority(GetCurrentThread(), old) };
        }
    }
}

/// A thread we suspended.
struct Thread {
    id: u32,
    handle: HANDLE,
}

/// A run of pages of one protection, as it was once the threads stopped.
#[derive(Clone, Copy)]
struct Region {
    base: usize,
    size: usize,
    protect: u32,
}

/// Why the window could not open; made without allocating.
enum Fail {
    /// A table is full: grow it and try again.
    Full,
    Win32(&'static str, u32),
    Nt(&'static str, i32),
}

/// Stops every other thread (raising `boost` first), records the regions of
/// `ranges`, and makes `ranges` writable. Allocates nothing; on failure,
/// what was done is undone (the window drops; `boost` is the caller's).
fn open<'a>(
    threads: &'a mut Vec<Thread>,
    regions: &'a mut Vec<Region>,
    ranges: &'a [(usize, usize)],
    snapshot: &mut Snapshot,
    boost: &mut Boost,
) -> Result<(Window<'a>, usize), Fail> {
    let mut window = Window {
        threads,
        regions,
        ranges,
        writable: false,
        unrestored: 0,
    };
    let unparked = freeze(window.threads, snapshot, boost)?;
    record(ranges, window.regions)?;
    for &(start, len) in ranges {
        let mut old = 0;
        // SAFETY: committed memory of this process (the caller's promise).
        if unsafe { VirtualProtect(start as _, len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            // SAFETY: a plain query of this thread's last error.
            return Err(Fail::Win32("VirtualProtect(code)", unsafe { GetLastError() }));
        }
        window.writable = true;
    }
    Ok((window, unparked))
}

/// Suspends every thread of the process but this one, also those that start
/// meanwhile, and waits (up to [`PARK_WAIT_MS`]) until each is parked in its
/// suspension: not running, and not inside a system call that could still
/// change memory once we look. Returns how many were not seen parked.
/// Allocates nothing: `threads` has room reserved ([`Fail::Full`] if not).
///
/// It returns 0 only from a snapshot in which every other thread is held
/// and parked. A parked thread runs nothing until resumed, not even the
/// rest of a system call it was in (one starting a thread, say), so after
/// that snapshot no thread of the process can start another, and a further
/// snapshot would find nothing new. A thread can then appear only by
/// another process's hand or the system's (a thread pool's worker), which
/// no suspending prevents; [`Stopped::late`] counts it if it is still there
/// after the writes. Past the deadline, threads not seen parked may run on.
///
/// Two assumptions hold this up. A thread its creator put in the process's
/// thread list before it parked is in that snapshot: that is how we read
/// the kernel's walk of the list for the snapshot, not something verified.
/// And "parked" holds only while nothing outside resumes our threads: a tool
/// that resumes a thread until its suspend count is zero (in a loop, say),
/// or a debugger, lets it run, and start others, after the snapshot.
///
/// `boost` is raised, and the wait starts, after the first snapshot, just
/// before the first thread is suspended.
fn freeze(
    threads: &mut Vec<Thread>,
    snapshot: &mut Snapshot,
    boost: &mut Boost,
) -> Result<usize, Fail> {
    // SAFETY: plain queries of the calling thread and process.
    let (me, pid) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
    let (mut rounds, mut past, mut waits, mut deadline) = (0u32, 0u32, 0u32, 0u64);
    loop {
        rounds += 1;
        snapshot.take()?;
        let list = snapshot
            .threads_of(pid)
            .ok_or(Fail::Nt("NtQuerySystemInformation (this process)", 0))?;
        if rounds == 1 {
            // Only now: the first snapshot (the first may get its pages) is
            // taken at the thread's own priority, nothing stopped yet.
            boost.raise();
            // SAFETY: a plain query.
            deadline = unsafe { GetTickCount64() } + PARK_WAIT_MS;
        }
        let (mut fresh, mut unparked) = (0, 0);
        for t in list {
            let id = t.ClientId.UniqueThread as usize as u32;
            if id == me {
                continue;
            }
            if threads.iter().any(|k| k.id == id) {
                if !parked(t) {
                    unparked += 1;
                }
                continue;
            }
            if t.ThreadState == TERMINATED {
                continue; // ended; its object not yet gone
            }
            if threads.len() == threads.capacity() {
                return Err(Fail::Full);
            }
            let access =
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
            // SAFETY: opens a thread by id. One we hold a handle to keeps its
            // id, so no id we hold is seen again for another thread.
            let handle = unsafe { OpenThread(access, 0, id) };
            if handle.is_null() {
                unparked += 1; // ended meanwhile, or refused: looked at again
                continue;
            }
            // The thread may have ended since the snapshot, and its id gone
            // to a thread of another process.
            // SAFETY: a valid handle with query access; ours to close.
            if unsafe { GetProcessIdOfThread(handle) } != pid {
                unsafe { CloseHandle(handle) };
                unparked += 1; // looked at again
                continue;
            }
            // SAFETY: a valid handle with suspend access.
            if unsafe { SuspendThread(handle) } == u32::MAX {
                // SAFETY: ours to close.
                unsafe { CloseHandle(handle) };
                unparked += 1;
                continue;
            }
            threads.push(Thread { id, handle });
            fresh += 1;
        }
        // `SuspendThread` only asks; reading the context waits until the
        // thread has stopped running its own code. Read only once every
        // thread of the round is asked: on busy CPUs each wait lasts until
        // its thread gets a turn, and threads not yet asked would spend
        // whole time slices of that wait running on.
        for t in &threads[threads.len() - fresh..] {
            // SAFETY: zeroed is a valid context; the handle has context access.
            let mut context = Aligned16(unsafe { std::mem::zeroed() });
            context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            // SAFETY: as above.
            unsafe { GetThreadContext(t.handle, &mut context.0) };
        }
        if fresh == 0 && unparked == 0 {
            return Ok(0);
        }
        // SAFETY: a plain query.
        if unsafe { GetTickCount64() } >= deadline {
            // A thread just suspended may have started another before it
            // stopped: rounds go on, a few at most, while they find any.
            if fresh == 0 || past == PAST_DEADLINE_ROUNDS {
                return Ok(unparked + fresh);
            }
            past += 1;
        }
        if fresh == 0 {
            // Nothing new to suspend, and threads not yet seen parked: each
            // needs a turn on a CPU to park. See [`YIELDS`].
            waits += 1;
            // SAFETY: a plain wait.
            unsafe { Sleep(u32::from(waits > YIELDS)) };
        }
    }
}

/// Whether a thread we suspended has stopped for good: waiting in its
/// suspension (it runs nothing more, its system calls are done), or ended.
fn parked(t: &SYSTEM_THREAD_INFORMATION) -> bool {
    t.ThreadState == TERMINATED
        || (t.ThreadState == WAITING && matches!(t.WaitReason, SUSPENDED | WR_SUSPENDED))
}

/// Records each run of pages of one protection in `ranges`.
fn record(ranges: &[(usize, usize)], regions: &mut Vec<Region>) -> Result<(), Fail> {
    regions.clear();
    for &(start, len) in ranges {
        let end = start.saturating_add(len);
        let mut at = start;
        while at < end {
            // SAFETY: zeroed is a valid MEMORY_BASIC_INFORMATION.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let size = size_of::<MEMORY_BASIC_INFORMATION>();
            // SAFETY: a query of our own address space into `info`.
            if unsafe { VirtualQuery(at as _, &mut info, size) } == 0 {
                // SAFETY: a plain query of this thread's last error.
                return Err(Fail::Win32("VirtualQuery(code)", unsafe { GetLastError() }));
            }
            let next = (info.BaseAddress as usize)
                .saturating_add(info.RegionSize)
                .min(end);
            if next <= at {
                return Err(Fail::Win32("VirtualQuery(code)", 0));
            }
            if regions.len() == regions.capacity() {
                return Err(Fail::Full);
            }
            regions.push(Region {
                base: at,
                size: next - at,
                protect: info.Protect,
            });
            at = next;
        }
    }
    Ok(())
}

/// Every other thread stopped, the code's regions recorded. Dropping it puts
/// the regions back (if they were made writable) and resumes the threads.
struct Window<'a> {
    threads: &'a mut Vec<Thread>,
    regions: &'a mut Vec<Region>,
    ranges: &'a [(usize, usize)],
    writable: bool,
    unrestored: usize,
}

impl Window<'_> {
    /// Puts each region back to its recorded protection, once.
    fn restore(&mut self) {
        if !std::mem::take(&mut self.writable) {
            return;
        }
        for r in self.regions.iter() {
            let mut was = 0;
            // SAFETY: a region recorded from these committed pages.
            if unsafe { VirtualProtect(r.base as _, r.size, r.protect, &mut was) } == 0 {
                self.unrestored += 1;
            }
        }
        for &(start, len) in self.ranges {
            // SAFETY: flushing our own process's code.
            unsafe { FlushInstructionCache(GetCurrentProcess(), start as _, len) };
        }
    }

    /// Puts the regions back, counts the threads that started meanwhile,
    /// and resumes every thread.
    fn close(mut self, snapshot: &mut Snapshot, unparked: usize) -> Stopped {
        self.restore();
        let late = late_threads(self.threads, snapshot);
        Stopped {
            threads: self.threads.len(),
            unparked,
            late,
            regions: self.regions.len(),
            unrestored: self.unrestored,
            held: Duration::ZERO,
        }
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        self.restore();
        for t in self.threads.drain(..) {
            // SAFETY: threads we suspended, handles we opened.
            unsafe {
                ResumeThread(t.handle);
                CloseHandle(t.handle);
            }
        }
    }
}

/// Live threads of the process that `threads` does not hold (but this one).
fn late_threads(threads: &[Thread], snapshot: &mut Snapshot) -> usize {
    // SAFETY: plain queries of the calling thread and process.
    let (me, pid) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
    if snapshot.take().is_err() {
        return 0;
    }
    snapshot.threads_of(pid).map_or(0, |list| {
        list.iter()
            .filter(|t| t.ThreadState != TERMINATED)
            .map(|t| t.ClientId.UniqueThread as usize as u32)
            .filter(|&id| id != me && !threads.iter().any(|k| k.id == id))
            .count()
    })
}

/// The system's processes and their threads (`SystemProcessInformation`),
/// in pages of our own: taking it allocates nothing from the heap, so it can
/// be taken while other threads are suspended.
struct Snapshot {
    at: *mut u8,
    len: usize,
    used: usize,
}

impl Snapshot {
    fn new() -> Snapshot {
        Snapshot {
            at: std::ptr::null_mut(),
            len: 0,
            used: 0,
        }
    }

    fn take(&mut self) -> Result<(), Fail> {
        loop {
            if self.at.is_null() {
                let len = self.len.max(SNAPSHOT_START);
                // SAFETY: a fresh allocation of our own.
                let at = unsafe {
                    VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
                };
                if at.is_null() {
                    // SAFETY: a plain query of this thread's last error.
                    return Err(Fail::Win32("VirtualAlloc(snapshot)", unsafe { GetLastError() }));
                }
                (self.at, self.len) = (at.cast(), len);
            }
            let mut needed = 0u32;
            // SAFETY: writes at most `len` bytes into our allocation.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    self.at.cast(),
                    self.len as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                // More room than asked for: threads start meanwhile.
                let len = (needed as usize).max(self.len).saturating_mul(2);
                if len > SNAPSHOT_MAX {
                    return Err(Fail::Nt("NtQuerySystemInformation", status));
                }
                self.release();
                self.len = len;
                continue;
            }
            if status < 0 {
                return Err(Fail::Nt("NtQuerySystemInformation", status));
            }
            self.used = match needed as usize {
                0 => self.len,
                n => n.min(self.len),
            };
            return Ok(());
        }
    }

    /// The threads of the process `pid` in the last snapshot.
    fn threads_of(&self, pid: u32) -> Option<&[SYSTEM_THREAD_INFORMATION]> {
        let head = size_of::<SYSTEM_PROCESS_INFORMATION>();
        let mut offset = 0usize;
        loop {
            if self.at.is_null() || offset.checked_add(head)? > self.used {
                return None;
            }
            // SAFETY: inside what the system wrote; entries are 8-aligned
            // in a page-aligned buffer.
            let process = unsafe { &*self.at.add(offset).cast::<SYSTEM_PROCESS_INFORMATION>() };
            if process.UniqueProcessId as usize == pid as usize {
                let count = process.NumberOfThreads as usize;
                let start = offset + head;
                let bytes = count.checked_mul(size_of::<SYSTEM_THREAD_INFORMATION>())?;
                if start.checked_add(bytes)? > self.used {
                    return None;
                }
                // SAFETY: the process's thread entries follow it, inside
                // what the system wrote (checked above).
                return Some(unsafe {
                    std::slice::from_raw_parts(self.at.add(start).cast(), count)
                });
            }
            if process.NextEntryOffset == 0 {
                return None;
            }
            offset = offset.checked_add(process.NextEntryOffset as usize)?;
        }
    }

    fn release(&mut self) {
        if !self.at.is_null() {
            // SAFETY: our own allocation, released whole.
            unsafe { VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
            self.at = std::ptr::null_mut();
        }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use windows_sys::Win32::System::Memory::{
        PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READONLY,
    };

    use super::*;

    const PAGE: usize = 4096;

    fn protection(at: usize) -> PAGE_PROTECTION_FLAGS {
        // SAFETY: zeroed is a valid MEMORY_BASIC_INFORMATION.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        let size = unsafe { VirtualQuery(at as _, &mut info, size_of_val(&info)) };
        assert_ne!(size, 0);
        info.Protect
    }

    /// The structures the snapshot walks have the system's sizes.
    #[test]
    fn the_snapshot_layout_is_the_systems() {
        assert_eq!(size_of::<SYSTEM_PROCESS_INFORMATION>(), 0x100);
        assert_eq!(size_of::<SYSTEM_THREAD_INFORMATION>(), 0x50);
        let mut snapshot = Snapshot::new();
        assert!(snapshot.take().is_ok());
        // SAFETY: plain queries.
        let (me, pid) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
        let list = snapshot.threads_of(pid).expect("this process");
        assert!(list.iter().any(|t| t.ClientId.UniqueThread as usize as u32 == me));
    }

    /// Each run of pages gets back its own protection, not the first
    /// page's, and every page is writable meanwhile.
    #[test]
    fn each_region_gets_its_own_protection_back() {
        const PAGES: usize = 8;
        // SAFETY: a fresh allocation of our own, released at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let plan = [
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_READONLY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READ,
            PAGE_READWRITE,
            PAGE_EXECUTE_READ,
        ];
        for (i, &p) in plan.iter().enumerate() {
            let mut old = 0;
            // SAFETY: a page of our allocation.
            assert_ne!(unsafe { VirtualProtect((base + i * PAGE) as _, PAGE, p, &mut old) }, 0);
        }
        // SAFETY: our committed pages; the closure only writes inside them.
        let (written, stopped) = unsafe {
            write_code(&[(base, PAGES * PAGE)], || {
                for i in 0..PAGES {
                    ((base + i * PAGE + 7) as *mut u8).write_volatile(0xA5);
                }
                PAGES
            })
        }
        .unwrap();
        assert_eq!(written, PAGES);
        assert_eq!(stopped.regions, 6);
        assert_eq!(stopped.unrestored, 0);
        for (i, &p) in plan.iter().enumerate() {
            assert_eq!(protection(base + i * PAGE), p, "page {i}");
            // SAFETY: readable pages of our allocation.
            assert_eq!(unsafe { ((base + i * PAGE + 7) as *const u8).read() }, 0xA5);
        }
        // SAFETY: our allocation, released whole.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// A hook a mod's thread left half done (its page made writable, not yet
    /// written) finds its page still writable when the thread runs again,
    /// and its restore then holds.
    #[test]
    fn a_hook_left_half_done_finds_its_page_writable() {
        // SAFETY: a fresh allocation of our own, released at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let mut old = 0;
        // SAFETY: our allocation.
        assert_ne!(unsafe { VirtualProtect(base as _, 2 * PAGE, PAGE_EXECUTE_READ, &mut old) }, 0);
        let (protected, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let hook = {
            let (protected, go) = (protected.clone(), go.clone());
            std::thread::spawn(move || {
                let at = (base + 100) as *mut u8;
                let mut old = 0;
                // SAFETY: a byte of our allocation, kept until joined.
                unsafe {
                    assert_ne!(VirtualProtect(at as _, 1, PAGE_EXECUTE_READWRITE, &mut old), 0);
                    protected.store(true, Ordering::SeqCst);
                    while !go.load(Ordering::SeqCst) {
                        std::hint::spin_loop();
                    }
                    at.write_volatile(0xC3);
                    VirtualProtect(at as _, 1, old, &mut old);
                }
            })
        };
        while !protected.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // SAFETY: our committed pages; the closure writes only inside them.
        let (_, stopped) = unsafe {
            write_code(&[(base, 2 * PAGE)], || {
                ((base + 200) as *mut u8).write_volatile(0x90);
                ((base + PAGE + 200) as *mut u8).write_volatile(0x90);
            })
        }
        .unwrap();
        let left = protection(base);
        if left != PAGE_EXECUTE_READWRITE {
            // Spare the hook's write the fault, then fail.
            // SAFETY: our allocation.
            unsafe { VirtualProtect(base as _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) };
        }
        go.store(true, Ordering::SeqCst);
        hook.join().unwrap();
        assert_eq!(left, PAGE_EXECUTE_READWRITE, "{stopped:?}");
        assert_eq!(stopped.regions, 2, "{stopped:?}");
        assert_eq!(protection(base), PAGE_EXECUTE_READ);
        assert_eq!(protection(base + PAGE), PAGE_EXECUTE_READ);
        // SAFETY: readable pages of our allocation.
        unsafe {
            assert_eq!(((base + 100) as *const u8).read(), 0xC3);
            assert_eq!(((base + 200) as *const u8).read(), 0x90);
            assert_eq!(((base + PAGE + 200) as *const u8).read(), 0x90);
            VirtualFree(base as _, 0, MEM_RELEASE);
        }
    }

    /// The writing thread is at time-critical priority while the others are
    /// stopped, and at its own again once `write_code` returns, also when it
    /// fails; one already that high is left as it is.
    #[test]
    fn the_writer_is_raised_only_meanwhile() {
        use std::cell::Cell;
        use windows_sys::Win32::System::Threading::{
            THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        // SAFETY: a query of this thread's priority.
        let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
        // SAFETY: a change of this thread's priority.
        let set = |p| assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), p) }, 0);
        let own = priority();
        // Reserved, not committed: making it writable fails, and the threads
        // are let go again.
        // SAFETY: a fresh reservation of our own, released at the end.
        let reserved =
            unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(reserved, 0);
        let ran = Cell::new(false);
        // Not below normal: the spinning threads of the other tests would
        // starve this one for seconds. Time-critical already: not raised,
        // and not lowered after.
        let priorities =
            [THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL];
        for p in priorities {
            set(p);
            // SAFETY: no range; the closure only queries this thread.
            let (during, _) = unsafe { write_code(&[], priority) }.unwrap();
            assert_eq!(during, THREAD_PRIORITY_TIME_CRITICAL);
            assert_eq!(priority(), p);
            // SAFETY: `reserved` breaks write_code's contract (committed
            // memory) only in a way the kernel rejects: the regions are
            // recorded by VirtualQuery, which reads a reservation, and the
            // VirtualProtect that would make it writable fails on
            // uncommitted pages, before the closure runs. So nothing is
            // written there, and no protection is put back there (it was
            // never made writable). The closure would only note it ran and
            // query this thread.
            let failed = unsafe {
                write_code(&[(reserved, PAGE)], || {
                    ran.set(true);
                    priority()
                })
            };
            assert!(failed.is_err());
            assert!(!ran.get());
            assert_eq!(priority(), p);
        }
        set(own);
        // SAFETY: our reservation, released whole.
        unsafe { VirtualFree(reserved as _, 0, MEM_RELEASE) };
    }

    /// A table that runs out lets the threads go, grows, and starts again.
    #[test]
    fn full_tables_grow_and_start_again() {
        let stop = Arc::new(AtomicBool::new(false));
        let sleepers: Vec<_> = (0..3)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                })
            })
            .collect();
        // SAFETY: a fresh allocation of our own, released at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), 3 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let plan = [PAGE_EXECUTE_READ, PAGE_READWRITE, PAGE_EXECUTE_READ];
        for (i, &p) in plan.iter().enumerate() {
            let mut old = 0;
            // SAFETY: a page of our allocation.
            assert_ne!(unsafe { VirtualProtect((base + i * PAGE) as _, PAGE, p, &mut old) }, 0);
        }
        // SAFETY: our committed pages; the closure only writes inside them.
        let (_, stopped) = unsafe {
            write_code_with_room(
                &[(base, 3 * PAGE)],
                || {
                    for i in 0..3 {
                        ((base + i * PAGE) as *mut u8).write_volatile(0x5A);
                    }
                },
                1,
                1,
            )
        }
        .unwrap();
        stop.store(true, Ordering::Relaxed);
        for sleeper in sleepers {
            sleeper.join().unwrap();
        }
        assert!(stopped.threads >= 3, "{stopped:?}");
        assert_eq!(stopped.regions, 3, "{stopped:?}");
        assert_eq!(stopped.unparked, 0, "{stopped:?}");
        for (i, &p) in plan.iter().enumerate() {
            assert_eq!(protection(base + i * PAGE), p, "page {i}");
            // SAFETY: readable pages of our allocation.
            assert_eq!(unsafe { ((base + i * PAGE) as *const u8).read() }, 0x5A);
        }
        // SAFETY: our allocation, released whole.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    /// No other thread runs while the closure does: not the ones running
    /// before, nor the ones they start meanwhile; all run again after.
    #[test]
    fn nothing_else_runs_during_the_writes() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let (ticks, stop) = (ticks.clone(), stop.clone());
            workers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    ticks.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        // A thread that keeps starting threads that tick, as a mod may start
        // one to install its hooks.
        let spawner = {
            let (ticks, stop) = (ticks.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let ticks = ticks.clone();
                    std::thread::spawn(move || {
                        for _ in 0..20_000 {
                            ticks.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                    .join()
                    .unwrap();
                }
            })
        };
        while ticks.load(Ordering::Relaxed) < 100_000 {
            std::thread::yield_now();
        }
        for _ in 0..5 {
            // SAFETY: no range; the closure only reads an atomic and waits
            // on the tick count, allocating nothing.
            let ((first, last), stopped) = unsafe {
                write_code(&[], || {
                    let first = ticks.load(Ordering::SeqCst);
                    let until = GetTickCount64() + 30;
                    while GetTickCount64() < until {
                        std::hint::spin_loop();
                    }
                    (first, ticks.load(Ordering::SeqCst))
                })
            }
            .unwrap();
            assert_eq!(first, last, "a thread ran during the writes: {stopped:?}");
            assert!(stopped.threads >= 5, "{stopped:?}");
            // Each was seen parked (so the wait reasons read are right).
            assert_eq!(stopped.unparked, 0, "{stopped:?}");
            let after = ticks.load(Ordering::SeqCst);
            while ticks.load(Ordering::SeqCst) == after {
                std::thread::yield_now();
            }
        }
        stop.store(true, Ordering::Relaxed);
        for worker in workers {
            worker.join().unwrap();
        }
        spawner.join().unwrap();
    }
}
