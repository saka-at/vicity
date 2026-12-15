//! Hitch samples (diagnostic; `VICITY_HITCH_SAMPLE_MS` with `VICITY_HITCH_STACKS`, `vicity_gpu::hitchstacks`): once
//! a gap between presents passes the hitch threshold, the stacks of the threads that matter are taken every few
//! milliseconds until the next present, kept raw in buffers made at the gap's start, and written as one block
//! after that present. A profile of where the threads are over the gap, not one moment of it.
//!
//! [`hitch_samples_begin`] lists this process's threads once a gap (`NtGetNextThread`: only ours, where the system's
//! snapshot of every thread took 30 to 50 ms), keeps those that matter ([`kept`]) and makes the buffers.
//! [`hitch_samples_take`] unwinds each kept thread into them, the thread suspended only while its context is read
//! and unwound; it allocates nothing and writes nothing. [`hitch_samples_end`] writes the gap's samples in one locked
//! write to stderr and closes the handles:
//!
//! ```text
//! vicity: hitch samples: gap 143.2 ms since present 4321, 17 samples every 8 ms, 52 threads of 135; offsets ms 80.1 88.3 ...
//!   thread 100 "name" start vicity-engine.exe+0x8c3a80 priority 15 (base 0)
//!   stack 1
//!     #0  ntdll.dll+0x166474
//!   sample 1 at 80.1 ms took 1.20 ms: 100:1 101:2
//! vicity: hitch samples end
//! ```
//!
//! A gap still open after 5 s says `gap <n>+ ms (still open)`. Stacks are numbered once a gap; each sample names
//! the stack of each kept thread (`<thread>:<stack>`), less a numbered helper of a pool waiting outside our image
//! and the title's (`crate::stacks`, `pooled`), and a thread it could not unwind. Offsets are from the present the
//! gap began after.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetThreadId, OpenThread, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_into};
use crate::stacks::{Aligned, BasicInfo, frames_of, name_of, other_threads, own_image, pooled, start_of};

/// What a kept thread's handle may do.
const ACCESS: u32 = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;

/// `NtGetNextThread` (ntddk): the process's thread after `thread` (null: its first), opened for `access`.
type NextThread = unsafe extern "system" fn(HANDLE, HANDLE, u32, u32, u32, *mut HANDLE) -> i32;

fn next_thread() -> Option<NextThread> {
    static NEXT: OnceLock<Option<NextThread>> = OnceLock::new();
    *NEXT.get_or_init(|| {
        let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
        // SAFETY: ntdll is in every process; NtGetNextThread has had this signature since Windows Vista.
        unsafe {
            let module = GetModuleHandleW(ntdll.as_ptr());
            if module.is_null() {
                return None;
            }
            GetProcAddress(module, c"NtGetNextThread".as_ptr().cast())
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, NextThread>(f))
        }
    })
}

/// This process's threads but the calling one, each with a handle open for [`ACCESS`]: by `NtGetNextThread`, else
/// by the system's snapshot ([`other_threads`]).
fn our_threads() -> Vec<(u32, HANDLE)> {
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    let mut threads = Vec::new();
    let Some(next) = next_thread() else {
        for id in other_threads() {
            // SAFETY: opens a thread of our own process.
            let thread = unsafe { OpenThread(ACCESS, 0, id) };
            if !thread.is_null() {
                threads.push((id, thread));
            }
        }
        return threads;
    };
    let (mut at, mut mine): (HANDLE, Vec<HANDLE>) = (std::ptr::null_mut(), Vec::new());
    loop {
        let mut found: HANDLE = std::ptr::null_mut();
        // SAFETY: our process's pseudo-handle; `at` is null or a handle of one of its threads, still open.
        let status = unsafe { next(GetCurrentProcess(), at, ACCESS, 0, 0, &mut found) };
        if status < 0 || found.is_null() {
            break;
        }
        // SAFETY: a thread handle just opened.
        let id = unsafe { GetThreadId(found) };
        if id == me {
            mine.push(found);
        } else {
            threads.push((id, found));
        }
        at = found;
    }
    for thread in mine {
        // SAFETY: opened above, kept only as the walk's place.
        unsafe { CloseHandle(thread) };
    }
    threads
}

/// A thread kept for the gap's samples.
struct Kept {
    id: u32,
    thread: HANDLE,
    /// Its TEB, read (through the system) for its stack's bounds at each sample.
    teb: usize,
    name: String,
    start: usize,
    priority: (i32, i32),
}

/// The gap's threads and samples. Sample `s` of thread `t` has `counts[s * n + t]` frames from
/// `frames[(s * n + t) * MAX_FRAMES]` (`n` threads kept); the buffers are kept from gap to gap.
struct Gap {
    kept: Vec<Kept>,
    listed: usize,
    cap: usize,
    frames: Vec<u64>,
    counts: Vec<u8>,
    offsets_us: Vec<u64>,
    took_us: Vec<u32>,
    scratch: Vec<u64>,
}

// SAFETY: the handles are the process's, usable from any thread; only the hitch watch's thread uses the gap.
unsafe impl Send for Gap {}

static GAP: Mutex<Gap> = Mutex::new(Gap {
    kept: Vec::new(),
    listed: 0,
    cap: 0,
    frames: Vec::new(),
    counts: Vec::new(),
    offsets_us: Vec::new(),
    took_us: Vec::new(),
    scratch: Vec::new(),
});

fn gap() -> MutexGuard<'static, Gap> {
    GAP.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gap {
    /// Closes the kept threads' handles and forgets the samples (the buffers stay).
    fn close(&mut self) {
        for kept in self.kept.drain(..) {
            // SAFETY: opened by `our_threads`, closed once.
            unsafe { CloseHandle(kept.thread) };
        }
        self.offsets_us.clear();
        self.took_us.clear();
    }
}

/// Whether a thread is kept for the samples: one of the title's (its start the title's thread start of ours,
/// `crate::threads`, or in a title image, or a title frame in `frames`, its stack now, asked for only if the rest
/// does not say), or one of ours named `vicity...` or `dstorage...` (pooled helpers included: whether one is idle
/// is told at each sample, [`text_of`]).
fn kept(
    name: &str,
    start: usize,
    title_start: usize,
    in_title: impl Fn(usize) -> bool,
    frames: impl FnOnce() -> Vec<u64>,
) -> bool {
    name.starts_with("vicity")
        || name.starts_with("dstorage")
        || name == "title-main"
        || (title_start != 0 && start == title_start)
        || in_title(start)
        || frames().iter().any(|&pc| in_title(pc as usize))
}

/// Its TEB and its current and base priority.
fn basic_of(thread: HANDLE) -> (usize, (i32, i32)) {
    // SAFETY: zeroed is a valid `BasicInfo`, which the call writes whole.
    let mut info: BasicInfo = unsafe { std::mem::zeroed() };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return (0, (0, 0));
    }
    (info.teb as usize, (info.priority, info.base_priority))
}

/// The gap's start, with `listed` (this process's threads but the caller, with handles): keeps those that matter
/// ([`kept`], the others' handles closed) and makes the buffers for `cap` samples.
fn begin_from(listed: Vec<(u32, HANDLE)>, cap: usize) -> [usize; 2] {
    let mut gap = gap();
    gap.close();
    let title = crate::threads::title_ranges();
    let title_start = crate::threads::title_start();
    let in_title = |at: usize| title.iter().any(|&(base, size)| at.wrapping_sub(base) < size);
    let count = listed.len();
    for (id, thread) in listed {
        let (name, start) = (name_of(thread), start_of(thread));
        if !kept(&name, start, title_start, &in_title, || frames_of(thread).0) {
            // SAFETY: opened by `our_threads`, not kept.
            unsafe { CloseHandle(thread) };
            continue;
        }
        let (teb, priority) = basic_of(thread);
        gap.kept.push(Kept { id, thread, teb, name, start, priority });
    }
    let n = gap.kept.len();
    let cap = cap.max(1);
    if gap.frames.len() < cap * n * MAX_FRAMES {
        gap.frames.resize(cap * n * MAX_FRAMES, 0);
    }
    if gap.counts.len() < cap * n {
        gap.counts.resize(cap * n, 0);
    }
    gap.offsets_us.reserve(cap);
    gap.took_us.reserve(cap);
    gap.scratch.reserve(MAX_FRAMES);
    gap.cap = cap;
    gap.listed = count;
    [n, count]
}

/// The start of a gap's samples: lists this process's threads, keeps the title's and ours named `vicity...` or
/// `dstorage...` ([`kept`]) and makes the buffers for `cap` samples. Returns how many threads it kept and listed,
/// and the time it took.
pub fn hitch_samples_begin(cap: usize) -> ([usize; 2], Duration) {
    let started = Instant::now();
    let counts = begin_from(our_threads(), cap);
    (counts, started.elapsed())
}

/// `thread`'s frames into `frames` (empty, of `MAX_FRAMES` capacity: nothing is allocated), the thread suspended
/// only while its stack's bounds (through the system, from its TEB at `teb`: an ended thread has none) and its
/// context are read and it is unwound.
fn unwind_one(thread: HANDLE, teb: usize, frames: &mut Vec<u64>) {
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    let mut bounds = [0usize; 2];
    // SAFETY: suspends, reads and resumes a thread that is not this one; between suspend and resume nothing
    // allocates or takes a lock the thread could hold besides the unwinder's own. The TEB's NT_TIB holds the stack
    // base at +8 and its limit at +0x10.
    unsafe {
        if teb == 0 || SuspendThread(thread) == u32::MAX {
            return;
        }
        let read = ReadProcessMemory(
            GetCurrentProcess(),
            (teb + 8) as *const c_void,
            bounds.as_mut_ptr().cast(),
            size_of_val(&bounds),
            std::ptr::null_mut(),
        ) != 0;
        if read && GetThreadContext(thread, &mut context.0) != 0 {
            unwind_into(context.0, bounds[1], bounds[0], frames);
        }
        ResumeThread(thread);
    }
}

/// One sample of the gap, `offset_us` after the present it began after: every kept thread unwound into the
/// buffers ([`unwind_one`]). Allocates nothing and writes nothing. Returns the time it took (zero, and nothing
/// taken, past the gap's `cap` samples).
pub fn hitch_samples_take(offset_us: u64) -> Duration {
    let started = Instant::now();
    let mut gap = gap();
    let gap = &mut *gap;
    let (s, n) = (gap.offsets_us.len(), gap.kept.len());
    if s >= gap.cap {
        return Duration::ZERO;
    }
    for t in 0..n {
        gap.scratch.clear();
        unwind_one(gap.kept[t].thread, gap.kept[t].teb, &mut gap.scratch);
        let (at, count) = ((s * n + t) * MAX_FRAMES, gap.scratch.len());
        gap.frames[at..at + count].copy_from_slice(&gap.scratch);
        gap.counts[s * n + t] = count as u8;
    }
    gap.offsets_us.push(offset_us);
    let took = started.elapsed();
    gap.took_us.push(took.as_micros().min(u128::from(u32::MAX)) as u32);
    took
}

/// The block of `gap`'s samples (module comment), `gap_us` long (still open after it if `open`), begun after
/// present `frame`, sampled every `period_ms`; and how many samples and distinct stacks it holds.
fn text_of(gap: &Gap, gap_us: u64, frame: u64, period_ms: u64, open: bool) -> (String, [usize; 2]) {
    let title = crate::threads::title_ranges();
    let own = own_image();
    let within = |at: u64, (base, size): (usize, usize)| (at as usize).wrapping_sub(base) < size;
    let in_title = |at: u64| title.iter().any(|&range| within(at, range));
    let mut places: HashMap<usize, String> = HashMap::new();
    let mut place = |at: usize| places.entry(at).or_insert_with(|| locate(at)).clone();
    let (n, samples) = (gap.kept.len(), gap.offsets_us.len());
    let ms = |us: u64| us as f64 / 1e3;
    let mut stacks: HashMap<&[u64], usize> = HashMap::new();
    let mut order: Vec<&[u64]> = Vec::new();
    let mut lines = String::with_capacity(samples * (16 + n * 10));
    for s in 0..samples {
        let took_ms = f64::from(gap.took_us[s]) / 1e3;
        let _ = write!(lines, "  sample {} at {:.1} ms took {took_ms:.2} ms:", s + 1, ms(gap.offsets_us[s]));
        for (t, kept) in gap.kept.iter().enumerate() {
            let count = usize::from(gap.counts[s * n + t]);
            if count == 0 {
                continue;
            }
            let frames = &gap.frames[(s * n + t) * MAX_FRAMES..][..count];
            if pooled(&kept.name) && !within(frames[0], own) && !in_title(frames[0]) {
                continue;
            }
            let id = *stacks.entry(frames).or_insert_with(|| {
                order.push(frames);
                order.len()
            });
            let _ = write!(lines, " {}:{id}", kept.id);
        }
        lines.push('\n');
    }
    let mut text = String::with_capacity(lines.len() + order.len() * 512 + n * 96);
    let offsets: Vec<String> = gap.offsets_us.iter().map(|&us| format!("{:.1}", ms(us))).collect();
    let _ = writeln!(
        text,
        "vicity: hitch samples: gap {:.1} ms{} since present {frame}, {samples} samples every {period_ms} ms, \
         {n} threads of {}; offsets ms {}",
        ms(gap_us),
        if open { "+ (still open)" } else { "" },
        gap.listed,
        offsets.join(" ")
    );
    for kept in &gap.kept {
        let (priority, base) = kept.priority;
        let (id, name, start) = (kept.id, &kept.name, place(kept.start));
        let _ = writeln!(text, "  thread {id} \"{name}\" start {start} priority {priority} (base {base})");
    }
    for (i, frames) in order.iter().enumerate() {
        let _ = writeln!(text, "  stack {}", i + 1);
        for (j, &pc) in frames.iter().enumerate() {
            let _ = writeln!(text, "    #{j:<2} {}", place(pc as usize));
        }
    }
    text.push_str(&lines);
    text.push_str("vicity: hitch samples end\n");
    let distinct = order.len();
    (text, [samples, distinct])
}

/// The end of a gap's samples, after the present that ended it (or with the gap still `open`): writes them as one
/// block (module comment; `gap_us` long, begun after present `frame`, sampled every `period_ms`) in one locked
/// write to stderr and closes the threads' handles. Returns how many samples and distinct stacks it wrote, and the
/// time making the text and writing it took.
pub fn hitch_samples_end(gap_us: u64, frame: u64, period_ms: u64, open: bool) -> ([usize; 2], [Duration; 2]) {
    use std::io::Write as _;
    let started = Instant::now();
    let (text, counts) = {
        let mut gap = gap();
        let made = text_of(&gap, gap_us, frame, period_ms, open);
        gap.close();
        made
    };
    let made = Instant::now();
    {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(text.as_bytes());
        let _ = err.flush();
    }
    (counts, [made - started, made.elapsed()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stacks::tests::{SERIAL, waiting};

    #[test]
    fn the_titles_threads_and_ours_are_kept() {
        let title = |at: usize| (0x1000..0x2000).contains(&at);
        let none = Vec::new;
        assert!(kept("vicity-relay", 0, 0, title, none));
        assert!(kept("vicity-wide-3", 0, 0, title, none));
        assert!(kept("dstorage 2", 0, 0, title, none));
        assert!(kept("", 0x500, 0x500, title, none));
        assert!(kept("", 0x1800, 0x500, title, none));
        assert!(kept("", 0x9000, 0x500, title, || vec![0x7000, 0x1234]));
        assert!(!kept("", 0x9000, 0x500, title, || vec![0x7000, 0x8000]));
        assert!(!kept("", 0x9000, 0, title, none));
    }

    #[test]
    fn a_gap_is_sampled_into_its_buffers_and_written_in_one_block() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = (0..100).map(|i| format!("vicity-sampled-{i}")).collect();
        names.push("vicity-sampled-waiter".into());
        names.push("unrelated".into());
        let (ids, release) = waiting(&names);
        // Only the test's threads: suspending the harness's (running other tests) would not be this test's doing.
        let listed: Vec<(u32, HANDLE)> = our_threads()
            .into_iter()
            .filter(|&(id, thread)| {
                let ours = ids.contains(&id);
                if !ours {
                    // SAFETY: opened by `our_threads`, not used.
                    unsafe { CloseHandle(thread) };
                }
                ours
            })
            .collect();
        assert_eq!(listed.len(), ids.len(), "NtGetNextThread lists every thread");
        assert_eq!(begin_from(listed, 8), [101, 102]);
        let mut took = Vec::new();
        for i in 0..5 {
            took.push(hitch_samples_take(80_000 + i * 8_000));
        }
        let (text, counts) = {
            let mut gap = gap();
            assert!((0..5 * 101).all(|i| gap.counts[i] >= 2), "each waiting thread has a stack in each sample");
            let made = text_of(&gap, 123_400, 7, 8, false);
            gap.close();
            made
        };
        release();
        assert_eq!(counts[0], 5);
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some(
                "vicity: hitch samples: gap 123.4 ms since present 7, 5 samples every 8 ms, 101 threads of 102; \
                 offsets ms 80.0 88.0 96.0 104.0 112.0"
            )
        );
        assert!(text.contains("\"vicity-sampled-waiter\" start "));
        assert!(text.contains("  stack 1\n    #0  "));
        assert!(text.ends_with("vicity: hitch samples end\n"));
        // The numbered helpers wait outside our image: each sample names the waiter only.
        let samples: Vec<&str> = text.lines().filter(|l| l.starts_with("  sample ")).collect();
        assert_eq!(samples.len(), 5);
        let one_each = |l: &&str| l.split(": ").nth(1).is_some_and(|pairs| pairs.split(' ').count() == 1);
        assert!(samples.iter().all(one_each), "{text}");
        assert!(samples[0].starts_with("  sample 1 at 80.0 ms took "));
        let mean = took.iter().sum::<Duration>().as_secs_f64() * 1e3 / took.len() as f64;
        eprintln!("hitch samples: {mean:.2} ms a sample of 101 waiting threads (each: {took:?})");
    }
}
