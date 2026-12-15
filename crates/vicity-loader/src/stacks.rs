//! Where every thread is: `VICITY_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_into};

/// Reads `VICITY_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("VICITY_STACKS") else {
        return;
    };
    let mut times: Vec<f64> = list
        .split(',')
        .filter_map(|t| t.trim().parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for t in times {
            let at = std::time::Duration::from_secs_f64(t.max(0.0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
pub(crate) struct BasicInfo {
    pub(crate) exit_status: i32,
    pub(crate) teb: *const usize,
    pub(crate) client_id: [usize; 2],
    pub(crate) affinity: usize,
    pub(crate) priority: i32,
    pub(crate) base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
pub(crate) struct Aligned(pub(crate) CONTEXT);

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    eprintln!("vicity: stacks of {} threads", ids.len());
    for id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, (priority, base)) = frames_of(thread);
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{i:<2} {}", locate(pc as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// One thread as [`dump_stacks_at_once`] took it: its handle (open until its text is written), its frames and its
/// current and base priority.
struct Taken {
    id: u32,
    thread: HANDLE,
    frames: Vec<u64>,
    priority: (i32, i32),
}

/// The ids of this process's threads other than the calling one.
pub(crate) fn other_threads() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    let mut ids = Vec::new();
    if snapshot == INVALID_HANDLE_VALUE {
        return ids;
    }
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// Every thread's frames, each thread suspended only while its context is read and unwound ([`frames_of`]);
/// nothing else is done meanwhile, so that the stacks are as near one moment as they can be. The handles stay
/// open for [`text_of`].
fn take_all(ids: &[u32]) -> Vec<Taken> {
    let mut taken = Vec::with_capacity(ids.len());
    for &id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, priority) = frames_of(thread);
        taken.push(Taken { id, thread, frames, priority });
    }
    taken
}

/// Whether `name` is a numbered helper of ours (`vicity-wide-3`, `vicity Opus decoder 1`): one of a pool.
pub(crate) fn pooled(name: &str) -> bool {
    name.starts_with("vicity") && name.ends_with(|c: char| c.is_ascii_digit())
}

/// Whether a thread named `name` with `frames` is written when only some are asked for
/// (`VICITY_HITCH_STACKS_THREADS=title`): a title thread (a frame, or its start, in a title image of `title`), or
/// one of ours named `vicity...`, but not a numbered helper of a pool ([`pooled`]) waiting outside our image and
/// the title's (`own`: our image's range).
fn wanted(name: &str, start: usize, frames: &[u64], title: &[(usize, usize)], own: (usize, usize)) -> bool {
    let within = |at: usize, (base, size): (usize, usize)| at.wrapping_sub(base) < size;
    let in_title = |at: usize| title.iter().any(|&range| within(at, range));
    if in_title(start) || frames.iter().any(|&pc| in_title(pc as usize)) {
        return true;
    }
    if !name.starts_with("vicity") {
        return false;
    }
    let busy = frames.first().is_some_and(|&pc| within(pc as usize, own) || in_title(pc as usize));
    !pooled(name) || busy
}

/// Our own image's base and size (its headers' `SizeOfImage`).
pub(crate) fn own_image() -> (usize, usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: the process's own image, mapped for its life: its DOS header gives the NT headers, whose optional
    // header holds `SizeOfImage` at +0x50 from their start.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        if base == 0 {
            return (0, 0);
        }
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        (base, ((nt + 0x50) as *const u32).read_unaligned() as usize)
    }
}

/// The text of `taken` as [`dump_stacks`] prints it (the same lines), only the threads [`wanted`] if `some`; how
/// many threads it holds. Closes the handles.
fn text_of(taken: Vec<Taken>, some: bool) -> (String, usize) {
    use std::fmt::Write as _;
    let (title, own) = if some { (crate::threads::title_ranges(), own_image()) } else { (Vec::new(), (0, 0)) };
    let mut places: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    let mut place = |at: usize| places.entry(at).or_insert_with(|| locate(at)).clone();
    let total = taken.len();
    let mut written = 0;
    let mut body = String::with_capacity(total * 1024);
    for t in taken {
        let (name, start) = (name_of(t.thread), start_of(t.thread));
        // SAFETY: we opened it.
        unsafe { CloseHandle(t.thread) };
        if some && !wanted(&name, start, &t.frames, &title, own) {
            continue;
        }
        written += 1;
        let (priority, base) = t.priority;
        let _ = writeln!(body, "  thread {} \"{name}\" start {} priority {priority} (base {base})", t.id, place(start));
        for (i, &pc) in t.frames.iter().enumerate() {
            let _ = writeln!(body, "    #{i:<2} {}", place(pc as usize));
        }
    }
    let head = if some {
        format!("vicity: stacks of {written} threads ({total} unwound; the title's and the vicity threads not idle)\n")
    } else {
        format!("vicity: stacks of {written} threads\n")
    };
    (head + &body, written)
}

/// [`dump_stacks`] at once, for the hitch stacks (`vicity_gpu::hitchstacks`): every thread is unwound first
/// ([`take_all`]: suspended only while its context is read and unwound, nothing printed meanwhile), then the
/// text is made ([`text_of`]: the same lines; with `some`, only the title's threads and the `vicity` threads not
/// idle, [`wanted`]) and written to stderr in one locked write. Returns how many threads were unwound and
/// written, and the time listing the threads, unwinding them, making the text and writing it took.
pub fn dump_stacks_at_once(some: bool) -> ([usize; 2], [std::time::Duration; 4]) {
    use std::io::Write as _;
    use std::time::Instant;
    let started = Instant::now();
    let ids = other_threads();
    let listed = Instant::now();
    let taken = take_all(&ids);
    let unwound_count = taken.len();
    let unwound = Instant::now();
    let (text, written_count) = text_of(taken, some);
    let made = Instant::now();
    {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(text.as_bytes());
        let _ = err.flush();
    }
    let written = Instant::now();
    (
        [unwound_count, written_count],
        [listed - started, unwound - listed, made - unwound, written - made],
    )
}

/// The thread's frames and its current and base scheduling priority (0-31).
pub(crate) fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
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
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: the TEB of a live thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing between suspend and resume allocates or takes a lock the
    // thread could hold besides the unwinder's own.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return (frames, (info.priority, info.base_priority));
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_into(context.0, low, high, &mut frames);
        }
        ResumeThread(thread);
    }
    (frames, (info.priority, info.base_priority))
}

pub(crate) fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

pub(crate) fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex, mpsc};

    /// Held by the tests that suspend threads, so that they do not suspend each other's.
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn some_threads_are_the_titles_ours_and_busy_helpers() {
        let title = [(0x1000_0000, 0x100_0000)];
        let own = (0x4000_0000, 0x100_0000);
        let (system, ours, titles) = (0x7ff0_0000_0000_u64, 0x4000_1000_u64, 0x1000_1234_u64);
        assert!(wanted("", 0, &[system, titles], &title, own));
        assert!(wanted("", 0x1000_0010, &[system], &title, own));
        assert!(wanted("vicity-relay", own.0, &[system, ours], &title, own));
        assert!(!wanted("vicity-wide-3", own.0, &[system, ours], &title, own));
        assert!(wanted("vicity-wide-3", own.0, &[ours, system], &title, own));
        assert!(!wanted("dstorage 2", own.0, &[ours], &title, own));
        assert!(!wanted("", 0, &[], &title, own));
    }

    /// Threads named `names`, each waiting until the returned release is called; their ids.
    pub(crate) fn waiting(names: &[String]) -> (Vec<u32>, impl FnOnce()) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let threads: Vec<_> = names
            .iter()
            .map(|name| {
                let (gate, tx) = (gate.clone(), tx.clone());
                std::thread::Builder::new()
                    .name(name.clone())
                    .spawn(move || {
                        // SAFETY: a plain query.
                        tx.send(unsafe { GetCurrentThreadId() }).unwrap();
                        let (open, wake) = &*gate;
                        let mut open = open.lock().unwrap();
                        while !*open {
                            open = wake.wait(open).unwrap();
                        }
                    })
                    .unwrap()
            })
            .collect();
        let ids = (0..names.len()).map(|_| rx.recv().unwrap()).collect();
        // Long enough for each to be waiting on the condition.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let release = move || {
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
            threads.into_iter().for_each(|t| t.join().unwrap());
        };
        (ids, release)
    }

    #[test]
    fn the_threads_are_unwound_first_and_written_as_dump_stacks_writes_them() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = (0..100).map(|i| format!("vicity-test-{i}")).collect();
        names.push("vicity-test-waiter".into());
        let (ids, release) = waiting(&names);
        let started = std::time::Instant::now();
        let taken = take_all(&ids);
        let took = started.elapsed();
        assert_eq!(taken.len(), ids.len());
        assert!(taken.iter().all(|t| t.frames.len() >= 2), "each waiting thread has a stack");
        let (text, written) = text_of(taken, false);
        assert_eq!(written, ids.len());
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(format!("vicity: stacks of {written} threads").as_str()));
        assert!(lines.all(|l| l.starts_with("  thread ") || l.starts_with("    #")));
        assert!(text.contains("\"vicity-test-7\" start "));
        assert!(text.contains("    #0  "));
        // Only the helper not of a pool: the numbered ones wait outside our image.
        let (some, written) = text_of(take_all(&ids), true);
        assert_eq!(written, 1, "{some}");
        assert!(some.contains("\"vicity-test-waiter\"") && !some.contains("\"vicity-test-7\""));
        assert!(some.starts_with(&format!("vicity: stacks of 1 threads ({} unwound;", ids.len())));
        release();
        eprintln!("unwound {} waiting threads in {:.2} ms", ids.len(), took.as_secs_f64() * 1e3);
    }
}
