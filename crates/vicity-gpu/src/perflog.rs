//! The performance log: one CSV row a second, `logs\perf-<local time>.csv`
//! under the working folder (the launcher's install folder), for benches
//! and for finding what holds a frame up. Off unless `VICITY_PERF_LOG` is `1`
//! or `on` (the bench's and the gate's settings turn it on): without it
//! there is neither the lock at each present nor the second's thread and
//! memory readings, only the read of a flag.
//!
//! A row: the second's frames (rate, average and percentiles of the times
//! between presents), the host's share of a frame (preparing submissions,
//! waiting for the GPU, copies), draws, the CPU (the process's share of
//! every core, the three busiest threads and the submitting thread, each in
//! percent of one core: `crate::overlay::threads`), memory (the process's
//! private memory resident and committed, the PC's free memory, the card's
//! memory used and budgeted, the PC memory the card uses), pipelines being
//! made, shader cache hits and misses so far, `mark`: how many marks
//! were dropped so far (Ctrl+F3, [`mark`]), so that a bench run can say
//! where it began, the layer's barriers a frame that order its lists
//! behind others in one `ExecuteCommandLists` call and its compares of card
//! copies a frame in hardware compute queue submissions ([`count`]), how
//! many times in the second (whole counts) a compute list's work took a
//! path that keeps graphics-only barriers and commands out of it (the
//! `compute_` columns) and a graphics list's copy back met compute-only
//! layouts, the sides of title texture barriers whose sync NONE was made
//! ALL (`title_sync_all`), the sends of uploads to the copy queue put behind
//! the host queues' work and the waits that put on the copy queue for each
//! (`copy_ordered`, `copy_waits_on_graphics`, `copy_waits_on_compute`; 0
//! unless `VICITY_PIECES_COPY_ORDERED` turns that on), and
//! last every time between the second's presents, in
//! microseconds apart by spaces (`presents_us`): the frames themselves, of
//! which a bench takes its 1% and 0.1% lows (tools/vicity-gate, board.rs).
//! That costs a number a frame, written with the second's row.
//!
//! Rows are written whole and flushed, so a run that ends in a crash keeps
//! every second before it.

use std::io::Write;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Whether the log is on: with `VICITY_PERF_LOG=1`, in any build (the gate,
/// tools\gate, measures the builds people play). Off, a call here is one
/// read of a flag.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICITY_PERF_LOG")
            .and_then(|v| v.to_str().map(|v| v.trim().to_owned()))
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"))
    })
}

static MARKS: AtomicU32 = AtomicU32::new(0);

/// Drops a mark (Ctrl+F3): the rows from the next one on carry the new count.
pub fn mark() {
    let n = MARKS.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(mark = n, "perf log: mark");
}

/// The marks dropped so far (the performance panel shows the count).
pub(crate) fn marks() -> u32 {
    MARKS.load(Ordering::Relaxed)
}

/// A barrier of the layer's own at the head of its list behind lists
/// before it in one `ExecuteCommandLists` call: the copy back's
/// (`crate::copyback::behind`).
pub(crate) const BARRIER_COPY_BACK: usize = 0;
/// The same, of the copies between copies in the card's memory behind the
/// send-up of their bytes (`crate::host` `card_before`).
pub(crate) const BARRIER_CARD_COPIES: usize = 1;
/// A compare of card copies in a submission to the hardware compute queue
/// (`crate::host` `card_before`): before the compare's list took its
/// submission queue's type, each was a direct list sent to a compute
/// queue.
pub(crate) const COMPUTE_QUEUE_COMPARES: usize = 2;
/// The places above are written per frame; those below as whole counts of
/// the second: paths of a compute list's work (a submission to the
/// hardware compute queue) kept to what a compute list may record, and
/// one of a graphics list's.
///
/// A texture read back not copied behind a compute-queue submission, for
/// its layouts (`crate::copyback::behind`), owed to a graphics-queue one.
pub(crate) const COMPUTE_COPYBACKS_HELD: usize = 3;
/// A copy between a depth texture and its colour twin, or the depth
/// plane's pass, not recorded into a compute list (`crate::host`
/// `HostList::twin_copy`).
pub(crate) const COMPUTE_TWINS_REFUSED: usize = 4;
/// A legacy transition of a texture of the layer's own (an object at a
/// loaded handle) recorded into a compute list from or to a state with
/// the pixel shaders' read (`crate::host` `HostList::own_on_compute`):
/// not changed, only counted.
pub(crate) const COMPUTE_OWN_MOVES: usize = 5;
/// A copy of constants on the card for a dispatch of a compute list,
/// whose buffer's transitions leave out the pixel shaders' read
/// (`crate::host` `HostList::card_constants_at`).
pub(crate) const COMPUTE_CARD_CONSTANTS: usize = 6;
/// A compute list's prelude, whose copies' buffers go to the reads a
/// compute list may name rather than GENERIC_READ (`crate::host`
/// `HostList::prelude`).
pub(crate) const COMPUTE_PRELUDE_READS: usize = 7;
/// A title barrier recorded into a compute list that names a sync, access
/// or layout a compute list may not (`crate::barriers`
/// `graphics_bits_on_compute`): not changed, only counted.
pub(crate) const COMPUTE_TITLE_GRAPHICS_BITS: usize = 8;
/// A texture a graphics-queue submission's copy back takes from a compute
/// queue layout (24-29) and back, which a direct list may not name
/// (`crate::copyback::behind`): not changed, only counted.
pub(crate) const GRAPHICS_COPYBACKS_COMPUTE_LAYOUTS: usize = 9;
/// A side of a title texture barrier whose sync NONE was made ALL
/// (`crate::barriers` `title_sync`; off with
/// `VICITY_BARRIERS_TITLE_SYNC_NONE=1`).
pub(crate) const TITLE_SYNC_ALL: usize = 10;
/// A send of uploads to the copy queue put behind the work sent to both
/// host queues so far (`crate::host` `Host::copies_behind_queues`; opt-in
/// with `VICITY_PIECES_COPY_ORDERED=1`, else 0).
pub(crate) const COPY_ORDERED: usize = 11;
/// Of those, a wait put on the copy queue for the graphics queue's work,
/// and for the compute queue's (the rest had run already).
pub(crate) const COPY_WAITS_ON_GRAPHICS: usize = 12;
pub(crate) const COPY_WAITS_ON_COMPUTE: usize = 13;
/// How many places there are.
const PLACES: usize = 14;

/// The counts of each place since the last row.
static COUNTS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// One of `site` (a `BARRIER_`, `COMPUTE_` or `GRAPHICS_` place); counted
/// while the log is on (its column).
pub(crate) fn count(site: usize) {
    count_by(site, 1);
}

/// `n` of `site` ([`count`]).
pub(crate) fn count_by(site: usize, n: u64) {
    if on() && n != 0 {
        COUNTS[site].fetch_add(n, Ordering::Relaxed);
    }
}

/// The times between presents (µs) since the last row.
static PRESENTS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// A present `us` after the one before.
pub(crate) fn presented(us: u32) {
    if on() {
        PRESENTS.lock().unwrap_or_else(|e| e.into_inner()).push(us);
    }
}

/// What the host's second counted (`crate::host`'s frame line): per frame.
pub(crate) struct Second {
    pub(crate) fps: f64,
    pub(crate) ms: f64,
    pub(crate) preparing: f64,
    pub(crate) gpu_wait: f64,
    pub(crate) copy_ms: f64,
    pub(crate) copy_mb: f64,
    pub(crate) back_ms: f64,
    pub(crate) back_mb: f64,
    pub(crate) draws: f64,
    pub(crate) dropped: f64,
    pub(crate) indirect: f64,
}

/// The card's clock of the second (`crate::host`'s `card_clock_line`), per
/// frame in ms: the card's busy share by it (percent); how long the card had
/// nothing of ours queued; of that, while the submitting thread was working
/// (the card idle behind ViCity; the rest: idle until the title submits); the
/// submitting thread standing for the card; both queues with work; each
/// queue standing at a wait for the other.
#[derive(Clone, Copy, Default)]
pub(crate) struct Card {
    pub(crate) busy: f64,
    pub(crate) idle: f64,
    pub(crate) behind: f64,
    pub(crate) stood: f64,
    pub(crate) both: f64,
    pub(crate) graphics: f64,
    pub(crate) compute: f64,
}

static CARD: Mutex<Option<Card>> = Mutex::new(None);

/// The card's clock of the second just counted, for its row.
pub(crate) fn card(c: Card) {
    if on() {
        *CARD.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
    }
}

const HEADER: &str = "unix_ms,seconds,mark,fps,frame_ms,present_p50_ms,present_p95_ms,present_p99_ms,present_max_ms,\
preparing_ms,gpu_wait_ms,copy_ms,copy_mb,copyback_ms,copyback_mb,draws,dropped,indirect,\
process_cpu_pct,thread1,thread1_pct,thread2,thread2_pct,thread3,thread3_pct,submit_pct,\
ram_private_mb,ram_commit_mb,pc_free_mb,vram_used_mb,vram_budget_mb,shared_used_mb,\
pipelines_making,shader_cache_hits,shader_cache_misses,\
card_busy_pct,card_idle_ms,card_idle_behind_vicity_ms,card_idle_title_ms,submit_stood_ms,card_both_queues_ms,\
graphics_waits_compute_ms,compute_waits_graphics_ms,gpu_3d_pct,adapter_load_pct,copyback_barriers,card_copies_barriers,compute_queue_compares,\
compute_copybacks_held,compute_twins_refused,compute_own_moves,compute_card_constants,compute_prelude_reads,compute_title_graphics_bits,\
graphics_copybacks_compute_layouts,title_sync_all,copy_ordered,copy_waits_on_graphics,copy_waits_on_compute,presents_us";

struct Log {
    out: std::io::BufWriter<std::fs::File>,
    started: std::time::Instant,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

/// The `presents_us` cell: the times between presents (µs) in the order
/// they came, apart by spaces.
fn presents_us(times: &[u32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(times.len() * 6);
    for (i, us) in times.iter().enumerate() {
        let _ = write!(out, "{}{us}", if i == 0 { "" } else { " " });
    }
    out
}

/// Writes the second's row (from the presenting thread, once a second).
pub(crate) fn second(s: &Second) {
    if !on() {
        return;
    }
    let mut times = std::mem::take(&mut *PRESENTS.lock().unwrap_or_else(|e| e.into_inner()));
    let each = presents_us(&times);
    let frames = times.len().max(1) as f64;
    let counted = COUNTS.each_ref().map(|b| b.swap(0, Ordering::Relaxed));
    let per_frame = |site: usize| counted[site] as f64 / frames;
    let counts = format!(
        ",{:.2},{:.2},{:.2},{},{},{},{},{},{},{},{},{},{},{}",
        per_frame(BARRIER_COPY_BACK),
        per_frame(BARRIER_CARD_COPIES),
        per_frame(COMPUTE_QUEUE_COMPARES),
        counted[COMPUTE_COPYBACKS_HELD],
        counted[COMPUTE_TWINS_REFUSED],
        counted[COMPUTE_OWN_MOVES],
        counted[COMPUTE_CARD_CONSTANTS],
        counted[COMPUTE_PRELUDE_READS],
        counted[COMPUTE_TITLE_GRAPHICS_BITS],
        counted[GRAPHICS_COPYBACKS_COMPUTE_LAYOUTS],
        counted[TITLE_SYNC_ALL],
        counted[COPY_ORDERED],
        counted[COPY_WAITS_ON_GRAPHICS],
        counted[COPY_WAITS_ON_COMPUTE]
    );
    times.sort_unstable();
    let at = |q: f64| times.get(((times.len().max(1) - 1) as f64 * q).round() as usize).map_or(0.0, |&t| f64::from(t) / 1000.0);
    let threads = crate::overlay::threads::figures(|| true);
    let thread = |i: usize| {
        threads.as_ref().and_then(|f| f.top.get(i)).map_or((String::new(), 0.0), |b| (b.name.replace(',', ";"), b.percent))
    };
    let (t1, t2, t3) = (thread(0), thread(1), thread(2));
    let submit = threads.as_ref().and_then(|f| f.submitter.as_ref()).map_or(0.0, |b| b.percent);
    let process = threads.as_ref().map_or(0.0, |f| f.process);
    let (private, commit) = (crate::host::private_resident(), commit_bytes());
    let card = crate::host::host().and_then(|h| h.video_memory()).unwrap_or_default();
    let (hits, misses) = crate::shader_cache::counts();
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if log.is_none() {
        *log = open();
    }
    let Some(log) = log.as_mut() else { return };
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let c = CARD.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    // The launcher distinguishes game 3D load from whole-adapter load.
    let percent = |n: Option<f32>| n.filter(|v| v.is_finite()).map(|v| format!("{v:.1}")).unwrap_or_default();
    let gpu = percent(threads.as_ref().and_then(|f| f.gpu));
    let adapter = percent(threads.as_ref().and_then(|f| f.board?.load));
    let clock = format!(
        ",{:.1},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
        c.busy,
        c.idle,
        c.behind,
        (c.idle - c.behind).max(0.0),
        c.stood,
        c.both,
        c.graphics,
        c.compute
    );
    let row = format!(
        "{unix_ms},{:.1},{},{:.1},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.0},{:.1},{:.1},\
         {process:.1},{},{:.1},{},{:.1},{},{:.1},{submit:.1},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{},{hits},{misses}{clock},{gpu},{adapter}{counts},{each}\n",
        log.started.elapsed().as_secs_f64(),
        MARKS.load(Ordering::Relaxed),
        s.fps,
        s.ms,
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
        s.preparing,
        s.gpu_wait,
        s.copy_ms,
        s.copy_mb,
        s.back_ms,
        s.back_mb,
        s.draws,
        s.dropped,
        s.indirect,
        t1.0,
        t1.1,
        t2.0,
        t2.1,
        t3.0,
        t3.1,
        mb(private),
        mb(commit),
        mb(pc_free()),
        mb(card[1]),
        mb(card[0]),
        mb(card[3]),
        crate::pipeline::making(),
    );
    if log.out.write_all(row.as_bytes()).and_then(|()| log.out.flush()).is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("perf log: a row could not be written"));
    }
}

/// The log's file, its header written; `None` (said once) if it cannot be
/// made.
fn open() -> Option<Log> {
    let folder = std::path::Path::new("logs");
    let path = if folder.is_dir() { folder.join(file_name()) } else { std::path::PathBuf::from(file_name()) };
    let made = std::fs::File::create(&path).and_then(|file| {
        let mut out = std::io::BufWriter::new(file);
        writeln!(out, "{HEADER}")?;
        out.flush()?;
        Ok(out)
    });
    match made {
        Ok(out) => {
            tracing::info!(path = %path.display(), "perf log: a row a second (VICITY_PERF_LOG=1 turned it on; Ctrl+F3 drops a mark)");
            Some(Log { out, started: std::time::Instant::now() })
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "perf log: cannot be written");
            None
        }
    }
}

/// `perf-<yyyyMMdd-HHmmss>.csv`, in local time, as the launcher names its logs.
fn file_name() -> String {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: fills the structure.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    format!("perf-{:04}{:02}{:02}-{:02}{:02}{:02}.csv", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// The process's committed private bytes.
fn commit_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    if ok { c.PagefileUsage as u64 } else { 0 }
}

/// The PC's physical memory free.
fn pc_free() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    if ok { m.ullAvailPhys } else { 0 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn presents_are_written_in_their_order_apart_by_spaces() {
        assert_eq!(super::presents_us(&[16_667, 33_000, 5]), "16667 33000 5");
        assert_eq!(super::presents_us(&[]), "");
    }

    #[test]
    fn each_counted_place_has_its_column_before_the_presents() {
        use super::*;
        let columns: Vec<&str> = HEADER.split(',').collect();
        let (last, rest) = columns.split_last().unwrap();
        assert_eq!(*last, "presents_us");
        let places = &rest[rest.len() - PLACES..];
        for (site, column) in [
            (BARRIER_COPY_BACK, "copyback_barriers"),
            (BARRIER_CARD_COPIES, "card_copies_barriers"),
            (COMPUTE_QUEUE_COMPARES, "compute_queue_compares"),
            (COMPUTE_COPYBACKS_HELD, "compute_copybacks_held"),
            (COMPUTE_TWINS_REFUSED, "compute_twins_refused"),
            (COMPUTE_OWN_MOVES, "compute_own_moves"),
            (COMPUTE_CARD_CONSTANTS, "compute_card_constants"),
            (COMPUTE_PRELUDE_READS, "compute_prelude_reads"),
            (COMPUTE_TITLE_GRAPHICS_BITS, "compute_title_graphics_bits"),
            (GRAPHICS_COPYBACKS_COMPUTE_LAYOUTS, "graphics_copybacks_compute_layouts"),
            (TITLE_SYNC_ALL, "title_sync_all"),
            (COPY_ORDERED, "copy_ordered"),
            (COPY_WAITS_ON_GRAPHICS, "copy_waits_on_graphics"),
            (COPY_WAITS_ON_COMPUTE, "copy_waits_on_compute"),
        ] {
            assert_eq!(places[site], column);
        }
        // Every column once.
        let mut unique = columns.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), columns.len());
    }
}
