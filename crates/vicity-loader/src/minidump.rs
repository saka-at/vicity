//! Minidumps of this process with every thread's stack, kept on this PC.
//!
//! The idea and the switch's shape from ReVIctory (GPL-3.0-or-later),
//! `crates/victory-loader/src/minidump.rs`: a `crash` dump from the
//! unhandled-exception report, a `hang` dump when no frame has begun for a
//! while (the stall observer's first report, `VICITY_STALL_S`, 20 s by
//! default: before the title's own watchdog ends the process at 30 s). Done
//! differently here: the dump holds no heap and no data sections (see
//! [`dump_type`]), only the newest [`KEEP`] of each kind are kept, and it is written from
//! outside the process.
//!
//! `MiniDumpWriteDump` suspends every other thread of the process it dumps
//! and then allocates and takes the loader's locks; in the process itself a
//! thread suspended while it holds one of those deadlocks the dump, with
//! every thread suspended for good. So a thread of ours started early
//! ([`write_dumps_to`]) waits for a request and runs `vicity-engine.exe write-dump`
//! (a copy of the program, [`write`]) on this process, and waits for it. A
//! request is a few atomic stores and `SetEvent`: the exception filter
//! allocates nothing and takes no lock for it, and waits at most
//! [`CRASH_WAIT_MS`] for the dump (and at most [`BUSY_WAIT_MS`] before
//! that for a hang dump being written). Its exception pointers stay valid while
//! it waits; the child reads them from this process.
//!
//! The dumps go to `logs\dumps` (a folder of their own, which none of the
//! launchers' log bundles reads; the relay refuses any file that is not
//! text) and stay on the PC: they hold title memory (each thread's stack).
//! `VICITY_DUMPS=0` writes none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpFilterModulePaths,
    MiniDumpIgnoreInaccessibleMemory, MiniDumpNormal, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MiniDumpWriteDump,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    ResetEvent, SetEvent, Sleep, WaitForSingleObject,
};

/// Dumps kept in the folder: the newest crash dumps and, apart from them,
/// the newest hang dumps (a run of stalls does not push out a crash's).
pub const KEEP: usize = 3;
/// Hang dumps written per run at most.
const MAX_HANG_DUMPS: u32 = 3;
/// How long a crashing thread waits for its dump.
const CRASH_WAIT_MS: u32 = 30_000;
/// How long it waits before that for a hang dump being written to end.
const BUSY_WAIT_MS: u32 = 10_000;
/// How long the child may take before it is ended.
const CHILD_WAIT_MS: u32 = 60_000;
/// `CREATE_NO_WINDOW`.
const NO_WINDOW: u32 = 0x0800_0000;

/// What a dump is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Reason {
    Crash = 1,
    Hang = 2,
}

impl Reason {
    fn word(self) -> &'static str {
        match self {
            Reason::Crash => "crash",
            Reason::Hang => "hang",
        }
    }
}

/// The folder, the command that writes a dump (the program and its first
/// arguments; [`write`]'s four follow), the two events and our thread.
struct Setup {
    dir: PathBuf,
    /// The folder as the log names it: its last two parts (no user name).
    label: String,
    command: Vec<OsString>,
    /// Auto-reset: a request is waiting.
    wake: usize,
    /// Manual-reset: the request's dump is done (or failed).
    done: usize,
    /// Our thread's id; 0 until it runs (no request is made before).
    thread: AtomicU32,
}

static SETUP: OnceLock<Setup> = OnceLock::new();
/// A request is taken until its dump is done.
static BUSY: AtomicBool = AtomicBool::new(false);
/// The request: its reason, the exception pointers (0 for none), the thread.
static REASON: AtomicU32 = AtomicU32::new(0);
static EXCEPTION: AtomicUsize = AtomicUsize::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// Whether the crash dump was asked for (one a run), and hang dumps asked.
static CRASHED: AtomicBool = AtomicBool::new(false);
static HANGS: AtomicU32 = AtomicU32::new(0);
/// Dumps written, for tests and the log.
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Whether `value` (of `VICITY_DUMPS`) turns the dumps off.
fn off(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim(), "0" | "off"))
}

/// What a dump holds: the thread list (each thread's registers and its
/// stack's memory, from its stack pointer to its base), the exception and
/// the thread it happened on, the module list (names without folders,
/// bases, sizes, versions, debug ids), the modules unloaded earlier, each
/// thread's times, start address and affinity, and the system's (Windows
/// version, processor). No heap, no data sections, no handles, no memory
/// a stack points to: `MiniDumpWithFullMemory`,
/// `MiniDumpWithIndirectlyReferencedMemory`, `MiniDumpWithDataSegs`,
/// `MiniDumpWithHandleData` and `MiniDumpWithProcessThreadData` (the
/// environment and command line) are left out.
pub fn dump_type() -> MINIDUMP_TYPE {
    MiniDumpNormal
        | MiniDumpWithThreadInfo
        | MiniDumpWithUnloadedModules
        | MiniDumpFilterModulePaths
        | MiniDumpIgnoreInaccessibleMemory
}

/// `vicity-<unix time>-<process id>-<reason>.dmp`.
fn file_name(reason: &str, unix: u64, pid: u32) -> String {
    format!("vicity-{unix}-{pid}-{reason}.dmp")
}

/// Whether `name` is one of our dumps (the only files [`prune`] removes).
fn is_ours(name: &str) -> bool {
    // "jaxe-": dumps written before the rename to ViCity.
    (name.starts_with("vicity-") || name.starts_with("jaxe-")) && name.ends_with(".dmp")
}

/// The kind of one of our dumps, for [`prune`]: the reason in its name.
fn kind(name: &str) -> &str {
    name.trim_end_matches(".dmp")
        .rsplit('-')
        .next()
        .unwrap_or("")
}

/// The last two parts of `dir`, as the log names it.
fn label(dir: &Path) -> String {
    let parts: Vec<String> = dir
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    parts[parts.len().saturating_sub(2)..].join("\\")
}

/// Removes our dumps in `dir` but the newest `keep` of each kind.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dumps: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| is_ours(&e.file_name().to_string_lossy()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    dumps.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut seen: Vec<(String, usize)> = Vec::new();
    for (_, path) in dumps {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let k = kind(&name).to_owned();
        let n = match seen.iter_mut().find(|s| s.0 == k) {
            Some(s) => {
                s.1 += 1;
                s.1
            }
            None => {
                seen.push((k, 1));
                1
            }
        };
        if n > keep {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Starts the thread that writes dumps into `dir` (made when the first is
/// written) with `vicity-engine.exe write-dump` (`exe` the program), unless
/// `VICITY_DUMPS=0`. Call once, before title code runs: from then on a crash
/// ([`crash_dump`]) and a stall ([`hang_dump`]) are dumped.
pub fn write_dumps_to(dir: PathBuf, exe: PathBuf) {
    if off(std::env::var("VICITY_DUMPS").ok().as_deref()) {
        tracing::info!("minidumps: off (VICITY_DUMPS=0)");
        return;
    }
    start(dir, vec![exe.into_os_string(), "write-dump".into()]);
}

/// [`write_dumps_to`] with the command that writes a dump.
fn start(dir: PathBuf, command: Vec<OsString>) {
    // SAFETY: two unnamed events of ours, kept for the run.
    let (wake, done) = unsafe {
        (
            CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
            CreateEventW(std::ptr::null(), 1, 1, std::ptr::null()),
        )
    };
    if wake.is_null() || done.is_null() {
        tracing::warn!("minidumps: none this run (no event)");
        return;
    }
    let setup = Setup {
        label: label(&dir),
        dir,
        command,
        wake: wake as usize,
        done: done as usize,
        thread: AtomicU32::new(0),
    };
    if SETUP.set(setup).is_err() {
        // SAFETY: ours, unused.
        unsafe {
            CloseHandle(wake);
            CloseHandle(done);
        }
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("vicity-minidump".into())
        .spawn(|| {
            let Some(setup) = SETUP.get() else { return };
            // SAFETY: a plain query.
            setup
                .thread
                .store(unsafe { GetCurrentThreadId() }, Ordering::Release);
            prune(&setup.dir, KEEP);
            loop {
                // SAFETY: our event, kept for the run.
                if unsafe { WaitForSingleObject(setup.wake as HANDLE, u32::MAX) } != WAIT_OBJECT_0 {
                    return;
                }
                serve(setup);
            }
        });
    match spawned {
        Ok(_) => tracing::info!(
            "minidumps: a crash and a stall write one to {} (thread stacks and modules, no heap; kept on this PC, the newest {KEEP} of each; VICITY_DUMPS=0 turns them off)",
            SETUP.get().map_or("", |s| s.label.as_str())
        ),
        Err(e) => tracing::warn!("minidumps: none this run (thread not started: {e})"),
    }
}

/// Writes the dump a request asks for, and says so.
fn serve(setup: &Setup) {
    let reason = match REASON.load(Ordering::Acquire) {
        1 => Reason::Crash,
        _ => Reason::Hang,
    };
    let exception = EXCEPTION.load(Ordering::Acquire);
    let thread = THREAD.load(Ordering::Acquire);
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let name = file_name(reason.word(), unix, std::process::id());
    let result = std::fs::create_dir_all(&setup.dir)
        .map_err(|e| format!("folder not made: {e}"))
        .and_then(|()| run_writer(&setup.command, thread, exception, &setup.dir.join(&name)));
    // Counted before the requester may go on: a requester woken by the
    // event (Windows boosts it) can run before this thread's next line.
    if result.is_ok() {
        WRITTEN.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: our event: the requester may go on.
    unsafe { SetEvent(setup.done as HANDLE) };
    let text = match &result {
        Ok(()) => {
            format!(
                "vicity: {} minidump {name} written to {} (every thread's stack and the module list; it stays on this PC)",
                reason.word(),
                setup.label
            )
        }
        Err(e) => format!("vicity: {} minidump not written: {e}", reason.word()),
    };
    tracing::warn!("{text}");
    // Beside the crash's report; a hang's goes to the run's log alone (a
    // newer crash log is what the launchers take for a crash).
    if reason == Reason::Crash {
        crate::crash::append_to_log(&text);
    }
    prune(&setup.dir, KEEP);
    BUSY.store(false, Ordering::Release);
}

/// Runs `command` with this process's id, `thread`, `exception` and `out`,
/// and waits for it.
fn run_writer(
    command: &[OsString],
    thread: u32,
    exception: usize,
    out: &Path,
) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    let (program, first) = command.split_first().ok_or("no program")?;
    let mut child = std::process::Command::new(program)
        .args(first)
        .arg(std::process::id().to_string())
        .arg(thread.to_string())
        .arg(format!("{exception:#x}"))
        .arg(out)
        // A tracy build's wait for a profiler is not the writer's.
        .env_remove("VICITY_TRACY_WAIT")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()
        .map_err(|e| format!("the writer did not start: {e}"))?;
    // SAFETY: the child's handle, open while `child` lives.
    if unsafe { WaitForSingleObject(child.as_raw_handle() as HANDLE, CHILD_WAIT_MS) }
        != WAIT_OBJECT_0
    {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(out);
        return Err(format!(
            "the writer took longer than {} s",
            CHILD_WAIT_MS / 1000
        ));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() || !out.is_file() {
        return Err(format!("the writer failed ({status})"));
    }
    Ok(())
}

/// Takes the request slot, waiting at most `wait_ms` for a dump being
/// written to end; false when it stays taken or dumps are off.
fn take(wait_ms: u32) -> bool {
    let start = Instant::now();
    loop {
        if BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
        if start.elapsed() >= Duration::from_millis(u64::from(wait_ms)) {
            return false;
        }
        // SAFETY: a plain wait.
        unsafe { Sleep(50) };
    }
}

/// Hands a request to our thread.
fn ask(setup: &Setup, reason: Reason, exception: usize, thread: u32) {
    REASON.store(reason as u32, Ordering::Release);
    EXCEPTION.store(exception, Ordering::Release);
    THREAD.store(thread, Ordering::Release);
    // SAFETY: our events, kept for the run.
    unsafe {
        ResetEvent(setup.done as HANDLE);
        SetEvent(setup.wake as HANDLE);
    }
}

/// For the unhandled-exception report: a `crash` dump with the exception,
/// once a run, and waits for it (at most [`CRASH_WAIT_MS`]). Allocates
/// nothing and takes no lock.
///
/// # Safety
/// `info` is null or the pointers of the exception being dispatched on this
/// thread.
pub unsafe fn crash_dump(info: *const EXCEPTION_POINTERS) {
    let Some(setup) = SETUP.get() else { return };
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    // Our thread not running (none to wait for), or our thread itself.
    let writer = setup.thread.load(Ordering::Acquire);
    if writer == 0 || me == writer || CRASHED.swap(true, Ordering::AcqRel) {
        return;
    }
    if !take(BUSY_WAIT_MS) {
        return;
    }
    ask(setup, Reason::Crash, info as usize, me);
    // SAFETY: our event; `info` stays valid while this thread waits.
    unsafe { WaitForSingleObject(setup.done as HANDLE, CRASH_WAIT_MS) };
}

/// For the stall observer: a `hang` dump of every thread as it is, at most
/// [`MAX_HANG_DUMPS`] a run; does not wait for it. Nothing when a dump is
/// being written.
pub fn hang_dump() {
    let Some(setup) = SETUP.get() else { return };
    if setup.thread.load(Ordering::Acquire) == 0
        || HANGS.load(Ordering::Relaxed) >= MAX_HANG_DUMPS
        || !take(0)
    {
        return;
    }
    HANGS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: a plain query.
    ask(setup, Reason::Hang, 0, unsafe { GetCurrentThreadId() });
}

/// `vicity-engine.exe write-dump`: writes a dump of process `pid` to `out`, with the
/// exception whose pointers lie at `exception` in that process (0: none)
/// on thread `thread`. Run in a process of its own: the dumped one is
/// suspended while it is written.
pub fn write(pid: u32, thread: u32, exception: usize, out: &Path) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: a handle opened and closed here.
    let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if process.is_null() {
        return Err(format!(
            "process {pid} not opened: {}",
            std::io::Error::last_os_error()
        ));
    }
    let result = (|| {
        let file =
            std::fs::File::create(out).map_err(|e| format!("{} not made: {e}", out.display()))?;
        let info = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread,
            ExceptionPointers: exception as *mut EXCEPTION_POINTERS,
            // The pointers are the dumped process's.
            ClientPointers: 1,
        };
        let info_ptr = if exception == 0 {
            std::ptr::null()
        } else {
            &raw const info
        };
        // SAFETY: an open process and file; `info` lives across the call.
        let ok = unsafe {
            MiniDumpWriteDump(
                process,
                pid,
                file.as_raw_handle() as HANDLE,
                dump_type(),
                info_ptr,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        let error = std::io::Error::last_os_error();
        drop(file);
        if ok == 0 {
            let _ = std::fs::remove_file(out);
            return Err(format!("MiniDumpWriteDump failed: {error}"));
        }
        Ok(())
    })();
    // SAFETY: opened above.
    unsafe { CloseHandle(process) };
    result
}

/// [`write`] from `vicity-engine.exe write-dump`'s arguments (the exception in hex).
pub fn write_from_args(pid: u32, thread: u32, exception: &str, out: &Path) -> Result<(), String> {
    let hex = exception.trim().trim_start_matches("0x");
    let exception =
        usize::from_str_radix(hex, 16).map_err(|e| format!("exception {exception:?}: {e}"))?;
    write(pid, thread, exception, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ends a child of the tests.
    fn end(child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::TerminateProcess;
        // SAFETY: the child's handle, open while `child` lives.
        unsafe { TerminateProcess(child.as_raw_handle() as HANDLE, 1) };
    }

    /// A fresh folder of the tests'.
    fn folder(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vicity-minidump-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A dump's streams: (type, size, offset).
    fn streams(bytes: &[u8]) -> Vec<(u32, u32, u32)> {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(&bytes[..4], b"MDMP");
        let (n, at) = (u32_at(8) as usize, u32_at(12) as usize);
        (0..n)
            .map(|i| {
                (
                    u32_at(at + 12 * i),
                    u32_at(at + 12 * i + 4),
                    u32_at(at + 12 * i + 8),
                )
            })
            .collect()
    }

    /// The stack ranges of a dump's threads, and the ranges of its memory
    /// list.
    fn memory(bytes: &[u8]) -> (Vec<(u64, u64)>, Vec<(u64, u64)>) {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let s = streams(bytes);
        let threads = s.iter().find(|s| s.0 == 3).expect("a thread list");
        let n = u32_at(threads.2 as usize) as usize;
        let stacks = (0..n)
            .map(|i| {
                let t = threads.2 as usize + 4 + 48 * i;
                let start = u64_at(t + 24);
                (start, start + u64::from(u32_at(t + 32)))
            })
            .collect();
        let ranges = s.iter().find(|s| s.0 == 5).map_or_else(Vec::new, |m| {
            let n = u32_at(m.2 as usize) as usize;
            (0..n)
                .map(|i| {
                    let d = m.2 as usize + 4 + 16 * i;
                    let start = u64_at(d);
                    (start, start + u64::from(u32_at(d + 8)))
                })
                .collect()
        });
        (stacks, ranges)
    }

    #[test]
    fn the_switch_names_and_kind() {
        assert!(!off(None));
        assert!(!off(Some("1")));
        assert!(off(Some("0")));
        assert!(off(Some(" off ")));
        assert_eq!(file_name("crash", 17, 42), "vicity-17-42-crash.dmp");
        assert!(is_ours(&file_name("hang", 1, 2)) && is_ours("jaxe-1-2-hang.dmp"));
        assert_eq!(kind(&file_name("hang", 1, 2)), "hang");
        assert_eq!(kind(&file_name("crash", 1, 2)), "crash");
        assert_eq!(
            label(Path::new(r"C:\Users\someone\vicity\logs\dumps")),
            r"logs\dumps"
        );
        assert_eq!(
            label(Path::new(r"D:\vicity\data\4D5D7E4B\dumps")),
            r"4D5D7E4B\dumps"
        );
        assert!(!is_ours("run-1.log.err") && !is_ours("vicity-1.log") && !is_ours("other.dmp"));
        use windows_sys::Win32::System::Diagnostics::Debug::{
            MiniDumpWithDataSegs, MiniDumpWithFullMemory, MiniDumpWithHandleData,
            MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithPrivateReadWriteMemory,
            MiniDumpWithProcessThreadData,
        };
        for heap in [
            MiniDumpWithFullMemory,
            MiniDumpWithIndirectlyReferencedMemory,
            MiniDumpWithDataSegs,
            MiniDumpWithPrivateReadWriteMemory,
            MiniDumpWithHandleData,
            MiniDumpWithProcessThreadData,
        ] {
            assert_eq!(dump_type() & heap, 0, "{heap:#x}");
        }
        assert_ne!(dump_type() & MiniDumpFilterModulePaths, 0);
    }

    #[test]
    fn only_our_newest_dumps_are_kept() {
        let dir = folder("prune");
        // Every crash dump older than every hang dump.
        let names = (0..7u64)
            .map(|i| (file_name("hang", 100 + i, 1), 1_000_000 + i))
            .chain((0..5u64).map(|i| (file_name("crash", 50 + i, 1), 500_000 + i)));
        for (name, secs) in names {
            let p = dir.join(name);
            std::fs::write(&p, b"MDMP").unwrap();
            let t = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        prune(&dir, KEEP);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        // The newest of each kind.
        let mut want: Vec<String> = (4..7u64)
            .map(|i| file_name("hang", 100 + i, 1))
            .chain((2..5u64).map(|i| file_name("crash", 50 + i, 1)))
            .collect();
        want.push("notes.txt".into());
        want.sort();
        assert_eq!(left, want);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// In a child copy of this test binary: waits to be dumped and ended.
    #[test]
    fn sleeper_child() {
        if std::env::var_os("VICITY_MINIDUMP_SLEEPER").is_none() {
            return;
        }
        let _others = (0..3)
            .map(|_| std::thread::spawn(|| std::thread::sleep(Duration::from_secs(60))))
            .collect::<Vec<_>>();
        std::thread::sleep(Duration::from_secs(60));
    }

    /// In a child copy of this test binary: `vicity-engine.exe write-dump`, with the
    /// four arguments last on its command line.
    #[test]
    fn writer_child() {
        // Use a child-only argument. Changing the process environment also
        // armed this test on a sibling harness thread without dump arguments.
        let args: Vec<String> = std::env::args().collect();
        let Some(marker) = args.iter().position(|v| v == "vicity-dump-child") else {
            return;
        };
        let [pid, thread, exception, out] = &args[marker + 1..] else {
            panic!("expected four dump arguments")
        };
        write_from_args(
            pid.parse().unwrap(),
            thread.parse().unwrap(),
            exception,
            Path::new(out),
        )
        .unwrap();
    }

    fn child(test: &str, var: &str) -> std::process::Command {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", test, "--nocapture", "--test-threads", "1"])
            .env(var, "1");
        c
    }

    /// A dump of another process: every thread with its stack, the module
    /// list, and no memory but the stacks'.
    #[test]
    fn a_dump_holds_the_threads_and_their_stacks_only() {
        let dir = folder("outside");
        let mut sleeper = child("minidump::tests::sleeper_child", "VICITY_MINIDUMP_SLEEPER")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let out = dir.join(file_name("test", 1, sleeper.id()));
        let written = write(sleeper.id(), 0, 0, &out);
        end(&sleeper);
        let _ = sleeper.wait();
        written.unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let types: Vec<u32> = streams(&bytes).iter().map(|s| s.0).collect();
        // Threads, modules, system info.
        for t in [3, 4, 7] {
            assert!(types.contains(&t), "{types:?}");
        }
        // No full memory (Memory64ListStream), no handles, no exception.
        for t in [9, 12, 6] {
            assert!(!types.contains(&t), "{types:?}");
        }
        let (stacks, ranges) = memory(&bytes);
        assert!(stacks.len() >= 4, "{stacks:?}");
        // Besides the stacks only small pieces dbghelp adds of itself: up to
        // 256 bytes of code around instruction pointers, a few bytes of each
        // module's image, the unloaded-module list and the system's shared
        // page (its clock and version, at 0x7FFE0000).
        let extra: Vec<&(u64, u64)> = ranges
            .iter()
            .filter(|r| !stacks.iter().any(|s| s.0 <= r.0 && r.1 <= s.1))
            .collect();
        for r in &extra {
            assert!(
                r.1 - r.0 <= 512 || (r.0 == 0x7FFE_0000 && r.1 - r.0 <= 0x1000),
                "memory {r:x?}"
            );
        }
        let bytes_out: u64 = extra.iter().map(|r| r.1 - r.0).sum();
        assert!(
            bytes_out < 64 << 10,
            "{bytes_out} bytes besides the stacks: {extra:x?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole way: a crash request with the exception pointers on this
    /// thread, written by a child; then a hang request.
    #[test]
    fn a_crash_and_a_hang_are_dumped_by_a_child() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            CONTEXT, EXCEPTION_RECORD, RtlCaptureContext,
        };
        let dir = folder("requests");
        let exe = std::env::current_exe().unwrap();
        start(
            dir.clone(),
            [
                "--exact",
                "minidump::tests::writer_child",
                "--nocapture",
                "--test-threads",
                "1",
                "vicity-dump-child",
            ]
            .into_iter()
            .map(OsString::from)
            .fold(vec![exe.into_os_string()], |mut v, a| {
                v.push(a);
                v
            }),
        );
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        // SAFETY: zeroed plain data, filled by the system.
        let mut context: Aligned = unsafe { std::mem::zeroed() };
        unsafe { RtlCaptureContext(&mut context.0) };
        // SAFETY: zeroed plain data.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = 0xC000_0005_u32 as i32;
        record.ExceptionAddress = context.0.Rip as *mut _;
        let pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context.0,
        };
        // Wait for our thread to be up (it notes its id first).
        while SETUP.get().unwrap().thread.load(Ordering::Acquire) == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: pointers of this thread, valid across the wait.
        unsafe { crash_dump(&pointers) };
        // Once a run.
        unsafe { crash_dump(&pointers) };
        assert_eq!(WRITTEN.load(Ordering::Relaxed), 1);
        // The crash's request is let go once its dump is pruned.
        while BUSY.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(10));
        }
        hang_dump();
        let deadline = Instant::now() + Duration::from_secs(60);
        while WRITTEN.load(Ordering::Relaxed) < 2 || BUSY.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "no hang dump");
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names.len(), 2, "{names:?}");
        let crash = names
            .iter()
            .find(|n| n.ends_with("-crash.dmp"))
            .expect("a crash dump");
        assert!(names.iter().any(|n| n.ends_with("-hang.dmp")), "{names:?}");
        let bytes = std::fs::read(dir.join(crash)).unwrap();
        let s = streams(&bytes);
        let exception = s.iter().find(|s| s.0 == 6).expect("the exception stream");
        let at = exception.2 as usize;
        // MINIDUMP_EXCEPTION_STREAM: the thread, then the record's code.
        assert_eq!(
            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()),
            unsafe { GetCurrentThreadId() }
        );
        assert_eq!(
            u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()),
            0xC000_0005
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
