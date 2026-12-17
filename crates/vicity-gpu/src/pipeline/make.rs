//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A bounded set of graphics pipelines seen in earlier runs stays ready
//! for the first draw ([`resident`]). Others made before any draw asked for
//! them are released as soon as made ([`Pending::make`]): what remains is the
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use crate::dropwhy::Why;
use super::host::{GraphicsState, HostPipeline};
use super::{resident, used};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// A complete prior recipe has been replayed for this key, including
    /// its shaders. Sampled only when the first draw has to wait.
    replayed: AtomicBool,
    /// A compute pipeline the lazy preload leaves out ([`queue`]): the workers pass it over when its
    /// blob is on disk (its first dispatch then loads it), else compile it (and keep it, as every
    /// compute pipeline made is kept).
    lazy: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// A budgeted wait already dropped a draw or dispatch with this
    /// pipeline: never budget-drop it again (`ready` waits in full), so a
    /// one-time draw unknown to [`Pending::lasting`] can only be lost once
    /// per pipeline, not forever (#335).
    dropped_once: AtomicBool,
    /// A dropped draw or dispatch with it, left out, was said ([`drop_why`]).
    left_out_said: AtomicBool,
    /// When a budgeted wait first dropped a draw with it ([`may_drop`]'s window starts there).
    dropped_since: OnceLock<Instant>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// When the title first created it ([`created`]; [`clock_us`], 0: not yet), for the slow
    /// first-use line.
    title_created_us: AtomicU64,
    /// How its last making went ([`Made`]; 0: none recorded), for the slow first-use line.
    made_how: AtomicU64,
}

/// How a making went (`Pending::made_how`), packed in a u64: its time in shader translation, in the host's
/// creation calls and in all, in tenths of a millisecond (20 bits each), whether a worker or a title thread
/// that waited for it ([`make_here`]) made it, whether the host compiled it (a creation without a blob), and
/// that it is recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Made {
    translate_us: u64,
    driver_us: u64,
    total_us: u64,
    by_worker: bool,
    by_title: bool,
    compiled: bool,
}

impl Made {
    const TENTHS: u64 = (1 << 20) - 1;
    // Bits 0-59 are the three times.
    const WORKER: u64 = 1 << 60;
    const COMPILED: u64 = 1 << 61;
    const RECORDED: u64 = 1 << 62;
    const TITLE: u64 = 1 << 63;

    fn pack(self) -> u64 {
        let tenths = |us: u64| (us / 100).min(Self::TENTHS);
        tenths(self.translate_us)
            | tenths(self.driver_us) << 20
            | tenths(self.total_us) << 40
            | if self.by_worker { Self::WORKER } else { 0 }
            | if self.by_title { Self::TITLE } else { 0 }
            | if self.compiled { Self::COMPILED } else { 0 }
            | Self::RECORDED
    }

    fn unpack(packed: u64) -> Option<Made> {
        let us = |at: u32| (packed >> at & Self::TENTHS) * 100;
        (packed & Self::RECORDED != 0).then(|| Made {
            translate_us: us(0),
            driver_us: us(20),
            total_us: us(40),
            by_worker: packed & Self::WORKER != 0,
            by_title: packed & Self::TITLE != 0,
            compiled: packed & Self::COMPILED != 0,
        })
    }

    /// Who made it, for the slow first-use line: a worker, a title thread that waited for it, or another
    /// thread (the queuing thread's own making when no worker could be started, [`start`]).
    fn maker(&self) -> &'static str {
        match (self.by_worker, self.by_title) {
            (true, _) => "worker",
            (false, true) => "title_thread",
            (false, false) => "other_thread",
        }
    }
}

thread_local! {
    /// This thread is one of the workers ([`spawn_worker`]).
    static IS_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This thread is a title thread making a pipeline it waited for ([`make_here`], [`TitleMaking`]).
    static TITLE_MAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`TITLE_MAKING`] on this thread until it goes.
struct TitleMaking;

impl TitleMaking {
    fn begin() -> TitleMaking {
        TITLE_MAKING.set(true);
        TitleMaking
    }
}

impl Drop for TitleMaking {
    fn drop(&mut self) {
        TITLE_MAKING.set(false);
    }
}

/// What this thread's clocks of translation and of the host's creation calls said as a making began
/// ([`Pending::make`]).
struct MakeClock {
    began: Instant,
    translation_ns: u64,
    driver: (u64, u64),
}

impl MakeClock {
    fn start() -> MakeClock {
        MakeClock {
            began: Instant::now(),
            translation_ns: super::translation_ns_here(),
            driver: super::blobs::in_driver_here(),
        }
    }

    /// The making since [`MakeClock::start`], packed ([`Made`]).
    fn finish(&self) -> u64 {
        let (driver_ns, compiles) = super::blobs::in_driver_here();
        Made {
            translate_us: super::translation_ns_here().saturating_sub(self.translation_ns) / 1000,
            driver_us: driver_ns.saturating_sub(self.driver.0) / 1000,
            total_us: u64::try_from(self.began.elapsed().as_micros()).unwrap_or(u64::MAX),
            by_worker: IS_WORKER.get(),
            by_title: TITLE_MAKING.get(),
            compiled: compiles > self.driver.1,
        }
        .pack()
    }
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            replayed: AtomicBool::new(false),
            lazy: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            left_out_said: AtomicBool::new(false),
            dropped_since: OnceLock::new(),
            base: None,
            title_created_us: AtomicU64::new(0),
            made_how: AtomicU64::new(0),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            replayed: AtomicBool::new(false),
            lazy: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            left_out_said: AtomicBool::new(false),
            dropped_since: OnceLock::new(),
            base: Some(base.clone()),
            title_created_us: AtomicU64::new(0),
            made_how: AtomicU64::new(0),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline or selected for residency,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
            return;
        }
        let clock = MakeClock::start();
        if let Some(why) = left_out(&self.shaders)
            .or_else(|| super::quarantine::skipped(&self.key).then_some(QUARANTINED))
        {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            if self.made.set(None).is_ok() {
                resident::skipped(&self.key);
                if self.asked.load(Ordering::Relaxed) != u64::MAX {
                    resident::changed();
                }
            }
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // A compute pipeline only when the lazy preload left it out ([`Pending::lazy`]).
        // Never just check for a blob when a predicted draw needs the
        // object itself. Keep the two decisions together even if the
        // first draw arrives while the driver is still creating it.
        let unasked = self.asked.load(Ordering::Relaxed) == u64::MAX;
        let admission = if unasked && !self.computes() {
            resident::admit(&self.key, self.base.as_deref().map(Pending::key)).or_else(|| {
                // A new recipe can arrive shortly before the first draw.
                // Keep its actual title-created object rather than release
                // the worker's result and ask the driver for it again.
                if self.base.is_none()
                    && LISTED_QUEUED.load(Ordering::Acquire)
                    // (Also not while a warm start's early end of the hold has the list still being made.)
                    && !menu_limited()
                    && !self.replayed.load(Ordering::Relaxed)
                {
                    resident::admit_late()
                } else {
                    None
                }
            })
        } else {
            None
        };
        let resident = admission.is_some();
        let warming = unasked && !resident && if self.computes() {
            self.lazy.load(Ordering::Relaxed)
        } else {
            !used::rewarm(&self.key)
        };
        let _ = super::blobs::take_fault();
        let (mut made, passed) = super::blobs::unless_on_disk(warming, host);
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            made = host();
        }
        // The driver's compiler faulted on it (and no other way of making it did instead): skipped by later runs.
        if let Some(fault) = super::blobs::take_fault()
            && made.is_none()
        {
            super::quarantine::record(&self.key, &format!("faulted: {fault}"));
        }
        let compute = made.is_some() && self.computes();
        let keep = made.is_none() || compute || resident || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let usable = made.is_some();
            // Before it is published: a draw that finds it made finds this too.
            self.made_how.store(clock.finish(), Ordering::Relaxed);
            let published = self.made.set(made).is_ok();
            if published && !usable && self.asked.load(Ordering::Relaxed) != u64::MAX {
                resident::changed();
            }
            if let Some(kind) = admission {
                resident::finish(kind, usable && published);
            }
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Its shaders as the driver compiles them, for [`Queue::pop`]: a
    /// quad mask variant's pixel program is a translation of its own.
    fn shader_keys(&self) -> impl Iterator<Item = u64> + '_ {
        let quad = self.base.is_some();
        self.shaders
            .iter()
            .map(move |s| shader_key(&s.hash, quad && s.stage == "pixel"))
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Title threads' waits in [`ready`] for a pipeline not made yet, of a millisecond or more, since the last
/// [`take_waits`]: how many, their microseconds in all (each thread's own, so threads that wait at once add up),
/// the longest's, and how many of them were for compute pipelines. A release log had no line for such a wait
/// (the episode lines are debug), so a long time between presents could not be told from a pipeline's first use
/// (#12: a hitch at aiming). Under a lock, taken only for a wait of a millisecond or more and once in five seconds
/// by the line: the four are of the same waits.
static WAITS: Mutex<[u64; 4]> = Mutex::new([0; 4]);

/// Counts a wait in [`ready`] when dropped: when it was asked, and whether the pipeline is a compute one; leaves
/// its microseconds in the cell for the long-frame line, which [`ready`] notes only after it has taken the wait's
/// outcome (`crate::longframe::pipeline_wait`).
struct WaitCounted<'a>(Instant, bool, &'a std::cell::Cell<u64>);

impl Drop for WaitCounted<'_> {
    fn drop(&mut self) {
        let us = self.0.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        note_wait(us, self.1);
        self.2.set(us);
    }
}

/// Counts a wait of `us` in [`WAITS`] if it is a millisecond or more.
fn note_wait(us: u64, compute: bool) {
    if us >= 1000 {
        let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
        waits[0] += 1;
        waits[1] = waits[1].saturating_add(us);
        waits[2] = waits[2].max(us);
        waits[3] += u64::from(compute);
    }
}

/// Microseconds from this clock's first use to `at`: the title's creation of a pipeline and its first ask on one
/// scale (the slow first-use line's `created_to_ask_ms`), read from instants already taken.
fn clock_us(at: Instant) -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    at.saturating_duration_since(*EPOCH.get_or_init(Instant::now)).as_micros() as u64
}

/// From the title's creation ([`clock_us`] of it, 0: not known) to the ask at `asked`, in microseconds.
fn created_to_ask_us(created_us: u64, asked: Instant) -> Option<u64> {
    (created_us != 0).then(|| clock_us(asked).saturating_sub(created_us))
}

/// [`WAITS`] since the last call, cleared: waits, µs in all, the longest in µs, waits for compute pipelines.
pub(crate) fn take_waits() -> [u64; 4] {
    std::mem::take(&mut *WAITS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    let first = p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    if first && let Some(base) = &p.base {
        // The next start makes the variant with its pipeline ([`listed`]).
        super::created::note_quad(&base.key);
    }
    let mut wait_time = None;
    // When the first ask began its wait, and how long the wait was (any ask's, [`WaitCounted`]).
    let mut asked_at = None;
    let waited_us = std::cell::Cell::new(0);
    let mut cause = resident::Miss::Unlisted;
    // Which wait it had, for the slow first-use line.
    let mut wait_kind = "";
    if p.made.get().is_none() {
        if first {
            if p.warmed.load(Ordering::Relaxed) {
                cause = resident::Miss::Warmed;
            } else if p.replayed.load(Ordering::Relaxed) {
                cause = resident::Miss::Listed;
            }
        }
        let _counted = WaitCounted(Instant::now(), p.computes(), &waited_us);
        start(p, REQUESTED);
        // Quad variants inherit their base graphics state. Smooth mode
        // must never spend a wait budget on geometry, shadows or mesh work.
        let source = p.base.as_deref().unwrap_or(p);
        let protected = source.graphics.as_deref().is_some_and(GraphicsState::requires_geometry_wait)
            || source.shaders.iter().any(|s| s.stage == "mesh");
        if !protected && !p.lasting()
            && may_drop(p)
            && let Some(budget) = pipeline_wait_budget()
        {
            wait_kind = "smooth_budget";
            wait_budgeted(p, frame, budget);
            if p.made.get().is_none() {
                // This pipeline has now lost a draw to the budget; past the
                // drop window, if one is set ([`may_drop`]), the next ask
                // waits in full (below).
                p.dropped_once.store(true, Ordering::Relaxed);
                let _ = p.dropped_since.get_or_init(Instant::now);
            }
        } else if waits_for_all() || protected {
            wait_kind = if protected { "protected" } else { "unbounded" };
            // Work the title does once (bakes, skin, ray-tracing structures) always waits, smooth compiles or not:
            // dropped, it stays wrong for the run (black skin, broken ray tracing).
            wait_for(p, frame);
        } else {
            wait_kind = "frame_budget";
            wait(p, frame);
            if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                wait_lasting(p, frame);
            }
        }
        if first {
            wait_time = Some(_counted.0.elapsed());
            asked_at = Some(_counted.0);
        }
    }
    let made = p.made.get();
    // Only now, with the outcome taken: the note cannot change which draws run.
    if waited_us.get() >= 1000 {
        crate::longframe::pipeline_wait(waited_us.get(), &p.key);
    }
    if first && p.computes() && !matches!(made, Some(None)) {
        used::note(&p.key);
    }
    // Distinguish variants encountered only during preload from a real
    // request. Record even if the caller recovers through a fallback.
    if first && matches!(made, Some(None)) {
        tracing::warn!(pipeline = %p.key, frame, "pipeline: unavailable at first request");
    }
    if first && !p.computes() && !matches!(made, Some(None)) {
        if (made.is_none() || wait_time.is_some_and(|t| t >= Duration::from_millis(1)))
            && crate::cardzones::times()
        {
            tracing::info!(
                frame,
                key = %p.key,
                base = p.base.as_ref().map(|b| b.key()),
                shaders = ?p.shaders.iter().map(|s| s.hash.as_str()).collect::<Vec<_>>(),
                ?cause,
                listed = LISTED_QUEUED.load(Ordering::Relaxed),
                pending = made.is_none(),
                wait_us = wait_time.unwrap_or_default().as_micros() as u64,
                "pipelines: late graphics first use (VICITY_CARD_TIMES)"
            );
        } else if let Some(wait) = wait_time.filter(|w| *w >= Duration::from_millis(100)) {
            // Rare, long stalls need their actual key, even outside a
            // timestamp capture. The cache's rank alone is not attribution.
            // With its shaders, the rule that made it wait in full, and its
            // making (who, and its translation and driver parts): a
            // translation, the driver and a wait behind other work told apart.
            let source = p.base.as_deref().unwrap_or(p);
            let made = Made::unpack(p.made_how.load(Ordering::Relaxed));
            let wait_us = u64::try_from(wait.as_micros()).unwrap_or(u64::MAX);
            let created = source.title_created_us.load(Ordering::Relaxed);
            tracing::info!(
                frame,
                key = %p.key,
                ?cause,
                replayed = p.replayed.load(Ordering::Relaxed),
                wait_us,
                shaders = ?p.shaders,
                protection = %protection_of(source),
                wait_kind,
                maker = made.map_or("-", |m| m.maker()),
                created_to_ask_ms = %ms_text(asked_at.and_then(|at| created_to_ask_us(created, at))),
                make_ms = %ms_text(made.map(|m| m.total_us)),
                translate_ms = %ms_text(made.map(|m| m.translate_us)),
                driver_ms = %ms_text(made.map(|m| m.driver_us)),
                driver_compiled = made.map_or("-", |m| if m.compiled { "true" } else { "false" }),
                "pipelines: slow graphics first use"
            );
        }
        resident::note(&p.key, wait_time, made.is_none(), cause);
    }
    made?.as_ref()
}

/// The rules that make a draw with `source` wait in full however smooth compiles are set
/// ([`GraphicsState::geometry_wait_rules`], and `mesh` for a mesh stage), joined by `+`; `none` when
/// none holds. For the slow first-use line.
fn protection_of(source: &Pending) -> String {
    let mut rules = source.graphics.as_deref().map(GraphicsState::geometry_wait_rules).unwrap_or_default();
    if source.shaders.iter().any(|s| s.stage == "mesh") {
        if !rules.is_empty() {
            rules.push('+');
        }
        rules.push_str("mesh");
    }
    if rules.is_empty() { "none".to_owned() } else { rules }
}

/// Microseconds as milliseconds with a tenth, `-` when not known.
fn ms_text(us: Option<u64>) -> String {
    us.map_or_else(|| "-".to_owned(), |us| format!("{:.1}", us as f64 / 1e3))
}

/// Whether a draw with `p` may still be dropped by a budgeted wait: before its first drop, and after it until the
/// pipeline is made, as in 06.1 to 06.3, unless `VICITY_PIPELINE_DROP_MS` caps that window (0: only once, as in 06.4
/// and 06.5, #335). A graphics or mesh pipeline whose load the driver turns into a compile (its own shader cache
/// missing the entry: up to a second each on AMD) is made by the workers meanwhile, side by side, and its draws pop
/// in instead of the frame stopping for each in turn.
fn may_drop(p: &Pending) -> bool {
    static WINDOW: OnceLock<Option<Duration>> = OnceLock::new();
    let window = *WINDOW.get_or_init(|| {
        let ms = std::env::var("VICITY_PIPELINE_DROP_MS").ok().and_then(|v| v.trim().parse::<u64>().ok());
        if smooth() {
            match ms {
                Some(ms) => tracing::info!(window_ms = ms, "pipelines: smooth compiles drop a draw while its pipeline is made, this long at most (VICITY_PIPELINE_DROP_MS)"),
                None => tracing::info!("pipelines: smooth compiles drop a draw until its pipeline is made (VICITY_PIPELINE_DROP_MS=<ms> caps it)"),
            }
        }
        ms.map(Duration::from_millis)
    });
    !p.dropped_once.load(Ordering::Relaxed)
        || p.dropped_since.get().is_some_and(|t| window.is_none_or(|w| t.elapsed() < w))
}

/// `VICITY_PIPELINE_SMOOTH=1`: draws the title repeats every frame wait at most the frame budget (8 ms unless
/// `VICITY_PIPELINE_WAIT_MS` says), then are dropped for that frame (pop-in). Once-only work still waits until made.
fn smooth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICITY_PIPELINE_SMOOTH").is_some_and(|v| v == "1");
        if on {
            tracing::info!("pipelines: smooth compiles (VICITY_PIPELINE_SMOOTH=1): no long waits, pop-in instead");
        }
        on
    })
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Opt-in per-frame wait budget (`VICITY_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        // Smooth compiles (`VICITY_PIPELINE_SMOOTH=1`) with no budget asked: 8 ms a frame.
        let budget = parse_wait_budget(std::env::var("VICITY_PIPELINE_WAIT_MS").ok().as_deref())
            .or_else(|| smooth().then(|| Duration::from_millis(8)));
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (VICITY_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`vicity_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`VICITY_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICITY_D3D12_DEBUG").is_some()
            && std::env::var_os("VICITY_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = vicity_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    if claim(p) {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    // Remember slow compute loads (>= 50 ms) so future runs preload them ahead of dispatch.
    if p.computes() && waited >= Duration::from_millis(50) && p.made.get().is_some_and(Option::is_some) {
        super::opening::note_slow(&p.key);
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("vicity-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`vicity_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if !matches!(state, QUEUED | PREFERRED | REQUESTED) {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Arc<Pending>) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    // Past the hang limit it is only put in quarantine (`super::hang`): the title's thread is not ours to replace.
    let making = super::hang::begin(p, None);
    let title_making = TitleMaking::begin();
    p.make();
    drop(title_making);
    making.end();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished();
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `vicity-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = vicity_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
pub(super) fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Cache writer only. Borrow the existing job briefly, releasing SHARED
/// before consulting the disk index or quarantine. No job is scheduled.
pub(super) fn eligible(key: &str) -> Result<(), resident::Reject> {
    let p = SHARED.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref().and_then(|jobs| jobs.get(key)).cloned().ok_or(resident::Reject::Recipe)?;
    check_hint(&p, super::quarantine::skipped(key), super::created::persisted)
}

fn check_hint(
    p: &Pending,
    quarantined: bool,
    persisted: impl FnOnce(&str, &[Arc<Shader>], bool) -> Result<(), resident::Reject>,
) -> Result<(), resident::Reject> {
    use resident::Reject;
    if quarantined {
        return Err(Reject::Quarantine);
    }
    if p.computes() || p.shaders.is_empty() || matches!(p.made.get(), Some(None))
        || super::skipped_shader(&p.shaders).is_some() || left_out(&p.shaders).is_some()
    {
        return Err(Reject::Excluded);
    }
    // listed marks the exact job only after resolving every container,
    // and a quad only after matching the base graphics target set.
    if p.replayed.load(Ordering::Relaxed) {
        return Ok(());
    }
    let base = p.base.as_deref().unwrap_or(p);
    if p.base.is_some() && base.graphics.is_none() {
        return Err(Reject::Variant);
    }
    persisted(base.key(), &base.shaders, p.base.is_some())
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`VICITY_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) -> used::Order {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return used::Order::Ordinary;
    }
    if p.shaders.is_empty() || super::skipped_shader(&p.shaders).is_some() {
        return used::Order::Ordinary;
    }
    // The title can submit new recipes that never had an opportunity to
    // be observed. Always make those, and keep offline precompile complete.
    let compute = p.computes();
    let can_wait = compute && HEARTBEAT.load(Ordering::Relaxed) != 0 && waits_for_all();
    let may_defer = can_wait && p.replayed.load(Ordering::Relaxed);
    let order = used::order(p.key(), compute, may_defer);
    if order == used::Order::Defer {
        // Only speculative work is deferred. ready() still submits the
        // real dispatch at REQUESTED priority and waits for completion.
        return order;
    }
    // Once an opening scene has been recorded, compute PSOs not used in the opening (or measured
    // slow) are lazy ([`Pending::lazy`]): with their blob on disk not made at all, so they never
    // occupy RAM until dispatched. Without one (an update that changed the translation names it
    // anew) the workers compile it now: left to its first dispatch, the title's thread waited for
    // it in play, 5-20 s freezes (RX 6900 XT, RX 9070 XT on Jaxe 2026.12.10.2). A new driver is not
    // covered: the blobs' names do not change with it, so the stale blob is passed over here and
    // refused at the first dispatch (`VICITY_LAZY_COMPUTE=0`, the launchers' pick with 24 GB+,
    // makes them all while loading). Ported from Jaxe v2026.12.11.1.
    if can_wait
        && let Some(opening) = super::opening::previous()
        && !opening.contains(&p.key)
    {
        p.lazy.store(true, Ordering::Relaxed);
    }
    start(p, if order == used::Order::Preferred { PREFERRED } else { QUEUED });
    order
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    if preload() {
        LISTED.call_once(|| {
            let quads = super::created::quads();
            resident::begin(usable_ram_gib(), &quads);
            listed(quads);
        });
    }
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    // (A listed one was queued before the title creates it: the title's own first creation is what is timed.)
    if p.title_created_us.load(Ordering::Relaxed) == 0 {
        let _ = p.title_created_us.compare_exchange(0, clock_us(Instant::now()).max(1), Ordering::Relaxed, Ordering::Relaxed);
    }
    queue(&p);
    p
}

/// `VICITY_PRELOAD=0`: skip the replay of earlier creations and the
/// opening-scene hints. The title still submits its own creations.
fn preload() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICITY_PRELOAD").is_none_or(|v| v != "0");
        if !on {
            tracing::info!("pipelines: no previous creations queued (VICITY_PRELOAD=0)");
        }
        on
    })
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// With each listed pipeline the quad mask variant ([`Pending::quad_of`])
/// if it draws to a target set a variant was drawn with. The title sets a
/// quad sample mask for the fading draws of its G-buffer draw lists, LOD
/// cross-fades and entity alpha, and one title pipeline serves its masked
/// and unmasked draws:
/// which pipelines fade is said only at the draw, but a creation
/// says what it draws to. In one run 382 of the 451 pipelines with a
/// variant drew to the two six-target sets, which 6,924 of the listed
/// creations do.
fn listed(with_variant: HashSet<String>) {
    let _ = PRELOAD_BEGAN.set(Instant::now());
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("vicity-pipelines-listed".into()).spawn(move || {
        let began = Instant::now();
        used::begin(&with_variant);
        let hints_read = began.elapsed();
        let list = super::created::list();
        let bytes = super::created::container_bytes();
        let files_read = began.elapsed();
        let mut stored = super::created::ListedShaders::new(&bytes);
        let containers_hashed = began.elapsed();
        // Discover the fading targets as we go. The key already computed
        // by Pending::new includes a complete description of the graphics
        // state. Rebuilding it once per record before queueing held up
        // every worker waiting for the list.
        let mut target_sets = HashSet::new();
        let mut candidates = Vec::new();
        let [mut queued, mut variants, mut without_shader] = [0u64; 3];
        let (mut preferred, mut deferred) = (0u64, 0u64);
        for listed in &list {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| stored.resolve(stage, hash))
                .collect();
            let Some(shaders) = shaders else {
                // A missing container doesn't invalidate this recipe's
                // target hint for other pipelines.
                if !with_variant.is_empty() && with_variant.contains(&listed.key())
                    && let Some(g) = listed.graphics()
                {
                    target_sets.insert(g.target_set());
                }
                without_shader += 1;
                continue;
            };
            let p = shared(Pending::new(shaders, listed.graphics()));
            p.replayed.store(true, Ordering::Relaxed);
            match queue(&p) {
                used::Order::Preferred => preferred += 1,
                used::Order::Defer => {
                    deferred += 1;
                    continue;
                }
                used::Order::Ordinary => {}
            }
            queued += 1;
            if !with_variant.is_empty() && let Some(g) = p.graphics.as_ref() {
                if with_variant.contains(p.key()) {
                    target_sets.insert(g.target_set());
                }
                candidates.push(p);
            }
        }
        for p in candidates {
            if p.graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set())) {
                let variant = shared(Pending::quad_of(&p));
                variant.replayed.store(true, Ordering::Relaxed);
                preferred += u64::from(queue(&variant) == used::Order::Preferred);
                variants += 1;
            }
        }
        tracing::info!(
            listed = list.len(),
            preferred,
            deferred,
            queued,
            quad_mask_variants = variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            hints_read_ms = hints_read.as_millis() as u64,
            files_read_ms = files_read.saturating_sub(hints_read).as_millis() as u64,
            containers_hashed_ms = containers_hashed.saturating_sub(files_read).as_millis() as u64,
            records_queued_ms = began.elapsed().saturating_sub(containers_hashed).as_millis() as u64,
            since_preload_began_ms = since_preload_began_ms(),
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        // What was handed to the queue, not what the list had: a list whose records were all left without a
        // shader or deferred holds as a run without one.
        LISTED_RECORDS.store(listed_for_rule(queued, variants), Ordering::Relaxed);
        LISTED_QUEUED.store(true, Ordering::Release);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Release);
    }
    progress();
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
///
/// With a list, the hold ends sooner: once the queue is empty and the title's
/// creations have not moved for [`QUIET`], [`HOLD_EMPTY`] being the most
/// ([`release_now`]; `VICITY_HOLD_EMPTY_MS=3000` keeps the fixed wait). With
/// `VICITY_WARM_NO_HOLD=1` a warm start ends it with pipelines still queued
/// ([`known_warm`]).
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// Whether the title's menu runs at no more than 60 frames a second
/// (`crate::frame`): while it is held ([`holding_input`]), and after a warm
/// start's early end of the hold ([`HoldRule::warm_no_hold`]) until the queue
/// is first empty, so the menu does not take the processors from the workers
/// meanwhile. Without `VICITY_WARM_NO_HOLD=1` it is [`holding_input`].
pub fn menu_limited() -> bool {
    HOLD.load(Ordering::Relaxed) || EARLY.load(Ordering::Relaxed)
}

/// The hold was ended early on a warm start ([`HoldRule::warm_no_hold`]) and
/// the queue has not been empty since.
static EARLY: AtomicBool = AtomicBool::new(false);

/// When [`listed`] began (the title's first creation of a pipeline).
static PRELOAD_BEGAN: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since [`PRELOAD_BEGAN`], 0 before it.
fn since_preload_began_ms() -> u64 {
    PRELOAD_BEGAN.get().map_or(0, |at| at.elapsed().as_millis() as u64)
}

/// The listed pipelines [`listed`] handed to the queue (records and quad mask
/// variants, not those deferred or without a stored shader): 0 on a first run.
static LISTED_RECORDS: AtomicU64 = AtomicU64::new(0);

/// [`LISTED_RECORDS`] from the listing's counts: records queued and quad mask
/// variants queued.
fn listed_for_rule(queued: u64, variants: u64) -> u64 {
    queued.saturating_add(variants)
}

/// The queue as the progress thread sees it at a look: whether the list is
/// queued, then how many are waiting, read in that order. The listing thread
/// raises [`WAITING`] (in [`start`], under the queue's lock) for each record
/// before its Release store of [`LISTED_QUEUED`], so a look that reads the
/// list queued with Acquire sees every one of them in [`WAITING`]. Read the
/// other way round, a look could take an empty queue from before the last
/// records and a list queued from after them, and end the hold with records
/// still queued.
fn queue_look() -> (bool, u64) {
    let listed_queued = LISTED_QUEUED.load(Ordering::Acquire);
    (listed_queued, WAITING.load(Ordering::Relaxed))
}

/// Whether the title's wait in [`wait_until_all_made`] is in place (the hook
/// of its routine that builds its render phases was placed): only then can
/// the hold end before the queue is empty ([`HoldRule::warm_no_hold`]).
static PHASES_GATE: AtomicBool = AtomicBool::new(false);

/// The hook of the title's routine that builds its render phases is placed:
/// it calls [`wait_until_all_made`] before its world starts.
pub fn phases_gate_placed() {
    PHASES_GATE.store(true, Ordering::Relaxed);
}

/// The title's creations have not moved for this long with the queue empty
/// and the list queued: nothing more comes before a button is pressed
/// ([`release_now`]).
const QUIET: Duration = Duration::from_millis(500);

/// At most this many pipelines compiled by the driver (not loaded from their
/// blob) for a start to count as warm ([`known_warm`]).
const WARM_COMPILES: u64 = 8;

/// How the menu's hold ends ([`progress`]), from `VICITY_HOLD_EMPTY_MS` and
/// `VICITY_WARM_NO_HOLD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HoldRule {
    /// `VICITY_HOLD_EMPTY_MS`: the queue empty for this long with the list
    /// queued, looked at every 250 ms, as before 2026-12-14 (3000). `None`:
    /// [`QUIET`], at most [`HOLD_EMPTY`].
    fixed: Option<Duration>,
    /// `VICITY_WARM_NO_HOLD=1`: the hold ends as soon as the start is known
    /// warm ([`known_warm`]), with pipelines still queued; the title's render
    /// phases wait for them ([`wait_until_all_made`]).
    warm_no_hold: bool,
}

impl HoldRule {
    fn from_env() -> HoldRule {
        let fixed = std::env::var("VICITY_HOLD_EMPTY_MS").ok().and_then(|v| match v.trim().parse::<u64>() {
            Ok(ms) => Some(Duration::from_millis(ms)),
            Err(_) => {
                tracing::warn!(value = %v, "pipelines: VICITY_HOLD_EMPTY_MS is not a number of milliseconds, ignored");
                None
            }
        });
        let warm_no_hold = std::env::var_os("VICITY_WARM_NO_HOLD").is_some_and(|v| v == "1");
        HoldRule { fixed, warm_no_hold }
    }

    /// How long the progress thread sleeps between looks: 50 ms while it
    /// holds the title under the quiet rule, else 250 ms.
    fn poll(&self, holding: bool) -> Duration {
        if holding && self.fixed.is_none() { Duration::from_millis(50) } else { Duration::from_millis(250) }
    }
}

/// What the progress thread sees at a look while it holds the title.
#[derive(Clone, Copy, Debug)]
struct HoldSeen {
    waiting: u64,
    listed_queued: bool,
    /// Records the list had ([`LISTED_RECORDS`]).
    listed: u64,
    /// How long the queue has been empty (`None`: it is not).
    empty_for: Option<Duration>,
    /// How long the title's creations ([`CREATED`]) have not moved.
    quiet_for: Duration,
}

/// Why the hold ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    /// `VICITY_HOLD_EMPTY_MS`: the queue empty that long.
    Fixed,
    /// The queue empty and the title's creations quiet for [`QUIET`].
    Quiet,
    /// The queue empty for [`HOLD_EMPTY`] (a run without a list, or creations
    /// that kept coming).
    Cap,
    /// A warm start, with pipelines still queued ([`known_warm`]).
    Warm,
}

impl Release {
    fn word(self) -> &'static str {
        match self {
            Release::Fixed => "fixed",
            Release::Quiet => "quiet",
            Release::Cap => "cap",
            Release::Warm => "warm",
        }
    }
}

/// Whether the hold ends at this look, by the queue's rule (not the warm
/// one, [`known_warm`]). Nothing before the list is queued and the queue is
/// empty. With a fixed time, when the queue has been empty that long. Else
/// when the list had records and the title's creations have been quiet for
/// [`QUIET`], and in any case after [`HOLD_EMPTY`] of an empty queue.
fn release_now(rule: &HoldRule, seen: &HoldSeen) -> Option<Release> {
    if !seen.listed_queued || seen.waiting > 0 {
        return None;
    }
    let empty_for = seen.empty_for?;
    if let Some(fixed) = rule.fixed {
        return (empty_for >= fixed).then_some(Release::Fixed);
    }
    if seen.listed > 0 && seen.quiet_for >= QUIET {
        return Some(Release::Quiet);
    }
    (empty_for >= HOLD_EMPTY).then_some(Release::Cap)
}

/// What says whether a start is warm ([`known_warm`]).
#[derive(Clone, Copy, Debug)]
struct WarmSigns {
    /// The title's wait for every queued pipeline is in place ([`PHASES_GATE`]).
    gate: bool,
    listed_queued: bool,
    /// Records the list had ([`LISTED_RECORDS`]).
    listed: u64,
    /// `super::blobs::driver_state`: `None` while not sampled.
    driver_cold: Option<bool>,
    /// Shaders translated since the start (not found in the cache).
    translated: u64,
    /// Pipelines the driver compiled since the start (`super::blobs::MADE`).
    compiled: u64,
}

/// Whether the start is known warm, so the menu's hold can end with
/// pipelines still queued (`VICITY_WARM_NO_HOLD=1`): the title's wait in its
/// render phases is in place, the list had records and is queued, the
/// driver's sample says its cache is warm, no shader was translated and the
/// driver compiled at most [`WARM_COMPILES`]. A start without a list, or one
/// whose driver cache is cold or not sampled yet, keeps the hold.
fn known_warm(s: &WarmSigns) -> bool {
    s.gate
        && s.listed_queued
        && s.listed > 0
        && s.driver_cold == Some(false)
        && s.translated == 0
        && s.compiled <= WARM_COMPILES
}

/// The info line of the preload's counts (`at` the queue's first empty or the
/// end): the blobs' counts by result and their times by kind, what the
/// workers did, the title's creations, and the shader containers and
/// translations kept in memory.
pub(super) fn say_counts(at: &str) {
    let b = super::blobs::brief();
    let (hits, misses) = crate::shader_cache::counts();
    let kept = super::kept();
    tracing::info!(
        at,
        loaded_from_blob = b.loaded,
        compiled_by_driver = b.made,
        refused_by_code = %b.refused,
        passed_over_blob_on_disk = b.passed_over,
        absent = b.absent,
        damaged = b.damaged,
        blob_reads = %b.reads,
        load_by_kind = %b.load_by_kind,
        compile_by_kind = %b.make_by_kind,
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
        released_unasked = RELEASED.load(Ordering::Relaxed),
        kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
        created_graphics = CREATED[0].load(Ordering::Relaxed),
        created_compute = CREATED[1].load(Ordering::Relaxed),
        translations_from_cache = hits,
        translated = misses,
        driver_cold = ?super::blobs::driver_state(),
        containers_kept = kept[0],
        containers_mb = kept[1] / 1_000_000,
        translations_kept = kept[2],
        translations_mb = kept[3] / 1_000_000,
        since_preload_began_ms = since_preload_began_ms(),
        "pipelines: preload counts"
    );
}

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Whether the title stands in [`wait_until_all_made`] now: on a loading screen, held until every queued pipeline
/// is made (for the long-frame line, `crate::longframe`).
pub(crate) fn held_at_phases() -> bool {
    AT_PHASES.load(Ordering::Relaxed)
}

/// [`AT_PHASES`] set and cleared since the start, where pipelines were queued as it was set (a hold, not a return
/// at once): a hold that began or ended between two presents shows in their difference even when it is over at the
/// second (the long-frame line).
static AT_PHASES_EDGES: AtomicU64 = AtomicU64::new(0);

/// [`AT_PHASES_EDGES`].
pub(crate) fn load_hold_edges() -> u64 {
    AT_PHASES_EDGES.load(Ordering::Relaxed)
}

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    if !preload() {
        return;
    }
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    AT_PHASES_EDGES.fetch_add(u64::from(waiting > 0), Ordering::Relaxed);
    // After 60 s without a pipeline finished (the driver stuck on a last few), the title goes on: they are made
    // when drawn.
    let mut moved = (FINISHED.load(Ordering::Relaxed), Instant::now());
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
        let f = FINISHED.load(Ordering::Relaxed);
        if f != moved.0 {
            moved = (f, Instant::now());
        } else if moved.1.elapsed() > Duration::from_secs(60) {
            tracing::warn!(left = WAITING.load(Ordering::Relaxed), "pipelines: none finished for 60 s; the title goes on without the last few");
            break;
        }
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    AT_PHASES_EDGES.fetch_add(u64::from(waiting > 0), Ordering::Relaxed);
    // A warm start's early end of the hold (VICITY_WARM_NO_HOLD=1): the menu's limit ends with the title's wait,
    // also when that wait gave up on a last few.
    EARLY.store(false, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// The launcher's precompile (`vicity-engine precompile`): every pipeline earlier runs met made now, without the title, on
/// every worker; a progress line every 2 s. Returns the count made. The made ones' blobs go to disk as at a run.
pub(crate) fn precompile() -> u64 {
    let began = Instant::now();
    listed(super::created::quads());
    while !LISTED_QUEUED.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Workers start while the list is still being read. Counting only
    // remaining jobs under-reported progress or said "nothing to compile"
    // if the workers had already finished.
    let total = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).accepted;
    if total == 0 {
        // No list yet: the lists are written as the game makes pipelines in play.
        return 0;
    }
    let mut last = Instant::now();
    // The last few can be compiles the driver takes minutes over (or never ends): after 60 s without one finished,
    // the rest is left to the game, and the count of those said. Not before the hang limit has given up on a hung
    // one (`super::hang`), which puts it in quarantine and counts it finished.
    let stall = super::hang::limit()
        .map_or(Duration::ZERO, |l| l + Duration::from_secs(10))
        .max(Duration::from_secs(60));
    let mut moved = (WAITING.load(Ordering::Relaxed), Instant::now());
    loop {
        let left = WAITING.load(Ordering::Relaxed);
        if left < moved.0 {
            moved = (left, Instant::now());
        } else if left > 0 && moved.1.elapsed() > stall {
            println!("compiling shaders: {left} left to the game (the driver is slow on them)");
            break;
        }
        if last.elapsed() >= Duration::from_secs(2) || left == 0 {
            let done = total.saturating_sub(left);
            println!("compiling shaders: {done} / {total} ({:.0}%), {} s", 100.0 * done as f64 / total as f64, began.elapsed().as_secs());
            last = Instant::now();
        }
        if left == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    total
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made ([`progress_card`]: a bar,
/// "made of", the share made and the time left, for the batch since the
/// queue was last empty; while the title is held, and later for a batch of
/// [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    /// The card and the time left are taken anew at most this often, also
    /// while the thread looks every 50 ms ([`HoldRule::poll`]).
    const LOOK: Duration = Duration::from_millis(250);
    let spawned = std::thread::Builder::new().name("vicity-pipelines-progress".into()).spawn(|| {
        let rule = HoldRule::from_env();
        tracing::info!(
            hold_empty_ms = ?rule.fixed.map(|d| d.as_millis() as u64),
            quiet_ms = QUIET.as_millis() as u64,
            cap_ms = HOLD_EMPTY.as_millis() as u64,
            warm_no_hold = rule.warm_no_hold,
            "pipelines: the menu's hold ends by this rule (VICITY_HOLD_EMPTY_MS: the queue empty that long; else \
             the title's creations quiet that long with the list queued, at most the cap; VICITY_WARM_NO_HOLD=1: \
             at once on a warm start)"
        );
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = FINISHED.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<crate::overlay::card::Card> = None;
        let mut pace = Pace::default();
        let mut stuck = (FINISHED.load(Ordering::Relaxed), Instant::now());
        let mut recorded = false;
        // The title's creations at the last look, and since when they stand.
        let created_now = || CREATED[0].load(Ordering::Relaxed) + CREATED[1].load(Ordering::Relaxed);
        let mut created = (created_now(), Instant::now());
        let mut counts_said = false;
        // The hold was ended early on a warm start and the queue has not been empty since.
        let mut warm_released = false;
        let mut last_look: Option<Instant> = None;
        loop {
            std::thread::sleep(rule.poll(HOLD.load(Ordering::Relaxed)));
            let c = created_now();
            if c != created.0 {
                created = (c, Instant::now());
            }
            // Snapshot dispatched compute PSOs 600 frames (~10 s at 60 fps) after entering the world.
            if !recorded
                && crate::capture::first_world_frame()
                    .is_some_and(|first| crate::queue::presented().saturating_sub(first) >= 600)
            {
                recorded = true;
                let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
                let keys = shared
                    .as_ref()
                    .into_iter()
                    .flat_map(|map| map.values())
                    .filter(|p| p.computes() && p.asked.load(Ordering::Relaxed) != u64::MAX)
                    .map(|p| p.key.clone())
                    .collect();
                drop(shared);
                super::opening::record(keys);
            }
            let (listed_queued, waiting) = queue_look();
            let made = FINISHED.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let mut hold = HOLD.load(Ordering::Relaxed);
            // Stuck on a last few the driver takes minutes over: the hold ends after 60 s without one finished.
            let finished_now = FINISHED.load(Ordering::Relaxed);
            if finished_now != stuck.0 {
                stuck = (finished_now, Instant::now());
            } else if hold && waiting > 0 && listed_queued && stuck.1.elapsed() > Duration::from_secs(60) {
                HOLD.store(false, Ordering::Relaxed);
                tracing::warn!(left = waiting, "pipelines: none finished for 60 s; the title gets its input, the last few are made later");
            } else if waiting > 0 && stuck.1.elapsed() > Duration::from_secs(60) {
                // After a warm start's early end of the hold: a last few the driver never finishes do not keep the
                // menu's limit for the session.
                EARLY.store(false, Ordering::Relaxed);
            }
            // VICITY_WARM_NO_HOLD=1: a warm start ends the hold with pipelines still queued.
            if hold
                && rule.warm_no_hold
                && waiting > 0
                && HOLD.load(Ordering::Relaxed)
                && known_warm(&WarmSigns {
                    gate: PHASES_GATE.load(Ordering::Relaxed),
                    listed_queued,
                    listed: LISTED_RECORDS.load(Ordering::Relaxed),
                    driver_cold: super::blobs::driver_state(),
                    translated: crate::shader_cache::counts().1,
                    compiled: super::blobs::MADE.load(Ordering::Relaxed),
                })
            {
                EARLY.store(true, Ordering::Relaxed);
                HOLD.store(false, Ordering::Relaxed);
                hold = false;
                warm_released = true;
                tracing::info!(
                    made,
                    left = waiting,
                    rule = Release::Warm.word(),
                    compiled_by_driver = super::blobs::MADE.load(Ordering::Relaxed),
                    since_preload_began_ms = since_preload_began_ms(),
                    "pipelines: the start is warm, the title gets its input while the rest are made; its render \
                     phases wait for them (VICITY_WARM_NO_HOLD=1)"
                );
            }
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if listed_queued && !counts_said {
                    counts_said = true;
                    say_counts("the queue first emptied");
                }
                // The queue was empty once since the warm start's early end of the hold.
                EARLY.store(false, Ordering::Relaxed);
                let seen = HoldSeen {
                    waiting,
                    listed_queued,
                    listed: LISTED_RECORDS.load(Ordering::Relaxed),
                    empty_for: Some(since.elapsed()),
                    quiet_for: created.1.elapsed(),
                };
                // After a warm start's early end of the hold, the first empty queue says the hold-end line
                // (rule "warm") and reports the root signatures, as the queue's rule does.
                let why = if warm_released {
                    warm_released = false;
                    Some(Release::Warm)
                } else if hold {
                    release_now(&rule, &seen)
                } else {
                    None
                };
                if let Some(why) = why {
                    HOLD.store(false, Ordering::Relaxed);
                    if let Some(host) = crate::host::host() { host.pipeline_roots.report(); }
                    let empty_ms = seen.empty_for.unwrap_or_default().as_millis() as u64;
                    let since_began = since_preload_began_ms();
                    tracing::info!(
                        made,
                        rule = why.word(),
                        queue_emptied_ms_after_preload_began = since_began.saturating_sub(empty_ms),
                        queue_empty_ms = empty_ms,
                        creations_quiet_ms = seen.quiet_for.as_millis() as u64,
                        since_preload_began_ms = since_began,
                        "pipelines: every queued one is made, the title gets its input"
                    );
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = FINISHED.load(Ordering::Relaxed);
                    pace = Pace::default();
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            // Under the fixed rule every look is one, as before; at 50 ms the card is taken every 250 ms.
            if rule.fixed.is_none() && last_look.is_some_and(|at| at.elapsed() < LOOK) {
                continue;
            }
            last_look = Some(Instant::now());
            let left = pace.left(Instant::now(), made, waiting);
            if hold || of >= SHOWN_FROM {
                let card = progress_card(made, of, hold, left);
                if shown.as_ref() != Some(&card) {
                    crate::overlay::show_card_at_top(card.clone());
                    shown = Some(card);
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        HOLD.store(false, Ordering::Relaxed);
    }
}

/// How fast a batch is being made, for the time left: the counts of the last
/// [`Pace::OVER`] (taken at each look of the progress thread), and the time
/// left as last said, which moves only part of the way to a new estimate at
/// each look so that it does not jump about.
#[derive(Default)]
struct Pace {
    samples: std::collections::VecDeque<(Instant, u64)>,
    said: Option<f64>,
    /// When the count last went up (or the first look).
    moved: Option<Instant>,
}

impl Pace {
    /// The time over which the rate is taken.
    const OVER: Duration = Duration::from_secs(15);
    /// No estimate before the batch has run this long.
    const LEAST: Duration = Duration::from_secs(3);
    /// With nothing made for this long, no estimate: the rate before says nothing of a pipeline that takes long (the
    /// time left stood still at its last value), and it is taken anew once they come again.
    const STALL: Duration = Duration::from_secs(5);

    /// The seconds left for `waiting` more at the rate since [`Pace::OVER`]
    /// ago, with `made` made of the batch now; `None` while not known.
    fn left(&mut self, now: Instant, made: u64, waiting: u64) -> Option<f64> {
        if self.samples.back().is_none_or(|&(_, m)| made > m) {
            self.moved = Some(now);
        }
        if waiting > 0 && self.moved.is_some_and(|at| now.duration_since(at) >= Self::STALL) {
            self.said = None;
            self.samples.clear();
            self.samples.push_back((now, made));
            return None;
        }
        self.samples.push_back((now, made));
        while self.samples.len() > 2 && self.samples.front().is_some_and(|&(t, _)| now.duration_since(t) > Self::OVER) {
            self.samples.pop_front();
        }
        let &(t0, m0) = self.samples.front()?;
        let span = now.duration_since(t0);
        if waiting == 0 {
            self.said = Some(0.0);
            return self.said;
        }
        if span < Self::LEAST || made <= m0 {
            return self.said;
        }
        let estimate = waiting as f64 * span.as_secs_f64() / (made - m0) as f64;
        let said = self.said.map_or(estimate, |s| s + (estimate - s) * 0.25);
        self.said = Some(said);
        self.said
    }
}

/// The time left in words: "almost done" under ten seconds, then seconds in
/// fives, then whole minutes from a minute and a half on.
fn time_left_text(seconds: Option<f64>) -> String {
    match seconds {
        None => vicity_core::i18n::text("overlay.left_unknown").to_owned(),
        Some(s) if s < 10.0 => vicity_core::i18n::text("overlay.left_soon").to_owned(),
        Some(s) if s < 90.0 => vicity_core::i18n::format("overlay.left_seconds", &[&((s / 5.0).round() as u64 * 5)]),
        Some(s) => vicity_core::i18n::format("overlay.left_minutes", &[&(s / 60.0).round().max(2.0)]),
    }
}

/// The progress card: the ViCity mark, "Compiling shaders" and the share
/// made, a bar, "made of all" and the time left, and what it means for the
/// player (wait while the title is held; in play, that it runs in the
/// background).
fn progress_card(made: u64, of: u64, held: bool, left: Option<f64>) -> crate::overlay::card::Card {
    crate::overlay::card::shader_progress(made, of, held, time_left_text(left))
}

#[cfg(test)]
mod hold_rule_tests {
    use super::*;

    const QUIET_RULE: HoldRule = HoldRule { fixed: None, warm_no_hold: false };
    const TODAY: HoldRule = HoldRule { fixed: Some(Duration::from_millis(3000)), warm_no_hold: false };

    fn seen(waiting: u64, listed_queued: bool, listed: u64, empty_ms: Option<u64>, quiet_ms: u64) -> HoldSeen {
        HoldSeen {
            waiting,
            listed_queued,
            listed,
            empty_for: empty_ms.map(Duration::from_millis),
            quiet_for: Duration::from_millis(quiet_ms),
        }
    }

    #[test]
    fn nothing_ends_the_hold_before_the_list_is_queued_and_the_queue_empty() {
        for rule in [QUIET_RULE, TODAY] {
            assert_eq!(release_now(&rule, &seen(1, true, 99_019, None, 10_000)), None);
            assert_eq!(release_now(&rule, &seen(0, false, 0, Some(10_000), 10_000)), None);
            assert_eq!(release_now(&rule, &seen(0, true, 99_019, None, 10_000)), None);
        }
    }

    #[test]
    fn the_fixed_rule_waits_its_time_whatever_the_creations() {
        assert_eq!(release_now(&TODAY, &seen(0, true, 99_019, Some(2_999), 60_000)), None);
        assert_eq!(release_now(&TODAY, &seen(0, true, 99_019, Some(3_000), 0)), Some(Release::Fixed));
        assert_eq!(release_now(&TODAY, &seen(0, true, 0, Some(3_000), 0)), Some(Release::Fixed));
    }

    #[test]
    fn with_a_list_quiet_creations_end_the_hold_at_once() {
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 99_019, Some(0), 499)), None);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 99_019, Some(0), 500)), Some(Release::Quiet));
        // Creations that keep coming: the cap.
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 99_019, Some(2_999), 100)), None);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 99_019, Some(3_000), 100)), Some(Release::Cap));
    }

    #[test]
    fn without_a_list_the_hold_is_the_fixed_three_seconds() {
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 0, Some(2_999), 60_000)), None);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, 0, Some(3_000), 60_000)), Some(Release::Cap));
    }

    #[test]
    fn a_list_with_nothing_queued_holds_as_a_run_without_one() {
        // 99,019 records, every one deferred or without a stored shader, no variant.
        let listed = listed_for_rule(0, 0);
        assert_eq!(listed, 0);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, listed, Some(0), 60_000)), None);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, listed, Some(3_000), 60_000)), Some(Release::Cap));
        assert_eq!(listed_for_rule(99_019, 13_768), 112_787);
        assert_eq!(release_now(&QUIET_RULE, &seen(0, true, listed_for_rule(1, 0), Some(0), 500)), Some(Release::Quiet));
    }

    #[test]
    fn the_fixed_rule_looks_every_250_ms_and_the_quiet_one_every_50_while_holding() {
        assert_eq!(TODAY.poll(true), Duration::from_millis(250));
        assert_eq!(TODAY.poll(false), Duration::from_millis(250));
        assert_eq!(QUIET_RULE.poll(true), Duration::from_millis(50));
        assert_eq!(QUIET_RULE.poll(false), Duration::from_millis(250));
    }

    fn warm() -> WarmSigns {
        WarmSigns { gate: true, listed_queued: true, listed: 99_019, driver_cold: Some(false), translated: 0, compiled: 0 }
    }

    #[test]
    fn a_warm_start_is_known_only_with_every_sign() {
        assert!(known_warm(&warm()));
        assert!(known_warm(&WarmSigns { compiled: WARM_COMPILES, ..warm() }));
        assert!(!known_warm(&WarmSigns { compiled: WARM_COMPILES + 1, ..warm() }));
        assert!(!known_warm(&WarmSigns { gate: false, ..warm() }));
        assert!(!known_warm(&WarmSigns { listed_queued: false, ..warm() }));
        assert!(!known_warm(&WarmSigns { translated: 1, ..warm() }));
    }

    #[test]
    fn a_cold_start_or_a_cold_driver_keeps_the_hold() {
        // A first run: no list.
        assert!(!known_warm(&WarmSigns { listed: 0, ..warm() }));
        // The driver's cache cold, or not sampled yet.
        assert!(!known_warm(&WarmSigns { driver_cold: Some(true), ..warm() }));
        assert!(!known_warm(&WarmSigns { driver_cold: None, ..warm() }));
    }
}

#[cfg(test)]
mod progress_card_tests {
    use super::*;

    #[test]
    fn time_left_reads_in_steps() {
        assert_eq!(time_left_text(None), "estimating time left");
        assert_eq!(time_left_text(Some(4.0)), "almost done");
        assert_eq!(time_left_text(Some(42.0)), "about 40 s left");
        assert_eq!(time_left_text(Some(100.0)), "about 2 min left");
        assert_eq!(time_left_text(Some(610.0)), "about 10 min left");
    }

    #[test]
    fn the_pace_waits_then_follows_the_rate() {
        let start = Instant::now();
        let mut pace = Pace::default();
        assert_eq!(pace.left(start, 0, 100), None);
        assert_eq!(pace.left(start + Duration::from_secs(1), 10, 90), None);
        // 40 made in 4 s: 10 a second, 60 waiting.
        let left = pace.left(start + Duration::from_secs(4), 40, 60).expect("known after 3 s");
        assert!((left - 6.0).abs() < 0.01);
        assert_eq!(pace.left(start + Duration::from_secs(5), 100, 0), Some(0.0));
    }

    #[test]
    fn a_stall_says_no_time_left_until_the_rate_is_taken_anew() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut pace = Pace::default();
        pace.left(at(0), 0, 100);
        assert!(pace.left(at(4), 40, 60).is_some());
        // Nothing made from 4 s on: still the estimate at 8 s, none from 9 s.
        assert!(pace.left(at(8), 40, 60).is_some());
        assert_eq!(pace.left(at(9), 40, 60), None);
        assert_eq!(pace.left(at(20), 40, 60), None);
        // Made again: a new rate after 3 s of it, the stall's none of it.
        assert_eq!(pace.left(at(21), 50, 50), None);
        let left = pace.left(at(24), 80, 20).expect("taken anew");
        // 40 made in the 4 s since the stall was seen, 20 waiting: 2 s.
        assert!((left - 2.0).abs() < 0.01, "{left}");
    }

    /// The card at the scales of 1080p, 1440p and 4K, into `VICITY_CARD_PREVIEW` (a folder): to look at.
    #[test]
    #[ignore]
    fn preview() {
        let Some(dir) = std::env::var_os("VICITY_CARD_PREVIEW") else { return };
        let dir = std::path::PathBuf::from(dir);
        for (name, card) in [
            ("held", progress_card(1234, 5678, true, Some(222.0))),
            ("play", progress_card(37, 120, false, None)),
        ] {
            for s in [1.0f32, 1.375, 2.0] {
                let p = card.raster(s);
                crate::overlay::card::write_bmp(&p, [200, 205, 215], &dir.join(format!("compile-{name}-{s}.bmp")));
            }
        }
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let waited = started.elapsed().min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

fn wait(p: &Arc<Pending>, frame: u64) {
    let _zone = vicity_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = vicity_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// Queued on a prior-use hint. A request still takes precedence.
const PREFERRED: u8 = 2;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 3;
const MAKING: u8 = 4;

/// How far into the queued [`Queue::pop`] looks for a pipeline none of
/// whose new shaders another worker is compiling: a material's variants
/// run to more than 64 in the world's load (in a fork's model of the queue
/// over 22,882 pipelines, 441 such starts were left at 64, 4 at 256).
const SKIP_SCAN: usize = 256;

/// `VICITY_PIPELINE_SKIP_AHEAD` (on unless `0` or `off`): [`Queue::pop`]
/// skips ahead of pipelines whose new shaders another worker is compiling.
fn skip_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("VICITY_PIPELINE_SKIP_AHEAD").ok().as_deref().map(str::trim),
            Some("0" | "off" | "false")
        );
        tracing::info!(on, "pipelines: the queue skips ahead of shaders another worker is compiling (VICITY_PIPELINE_SKIP_AHEAD)");
        on
    })
}

/// A shader as [`Queue::pop`] tells them apart: its hash, the quad mask
/// variant of a pixel program apart.
fn shader_key(hash: &str, quad: bool) -> u64 {
    let key = u64::from_str_radix(hash, 16).unwrap_or_else(|_| {
        u64::from_le_bytes(
            blake3::hash(hash.as_bytes()).as_bytes()[..8]
                .try_into()
                .unwrap_or_default(),
        )
    });
    if quad {
        key ^ 0x9e37_79b9_7f4a_7c15
    } else {
        key
    }
}

/// Where in the queued (`entries`: each one's shaders, `None` if it was
/// taken meanwhile) the next is taken from: the first of the first
/// [`SKIP_SCAN`] still queued none of whose shaders is in `compiling`, else
/// the front.
fn skip_to<K: IntoIterator<Item = u64>>(
    entries: impl Iterator<Item = Option<K>>,
    compiling: &[(usize, u64)],
) -> usize {
    if compiling.is_empty() {
        return 0;
    }
    entries
        .take(SKIP_SCAN)
        .position(|keys| {
            keys.is_some_and(|keys| {
                !keys
                    .into_iter()
                    .any(|k| compiling.iter().any(|&(_, c)| c == k))
            })
        })
        .unwrap_or(0)
}

struct Queue {
    queued: VecDeque<Arc<Pending>>,
    preferred: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    /// Jobs accepted so far, excluding duplicate requests and promotions.
    accepted: u64,
    /// Every shader a popped pipeline had ([`Pending::shader_keys`]): the
    /// first pipeline with one has the driver compile it.
    started: BTreeSet<u64>,
    /// Of those, the ones the first pipeline is still being made with, and
    /// by which worker: until that worker pops again ([`Queue::done`]).
    compiling: Vec<(usize, u64)>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            queued: VecDeque::new(),
            preferred: VecDeque::new(),
            requested: VecDeque::new(),
            accepted: 0,
            started: BTreeSet::new(),
            compiling: Vec::new(),
        }
    }

    /// Worker `worker` made what it popped last, or was given up on ([`given_up`]).
    fn done(&mut self, worker: usize) {
        self.compiling.retain(|&(w, _)| w != worker);
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if priority == PREFERRED {
            self.preferred.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        let new = prev == NOT_QUEUED;
        self.accepted += u64::from(new);
        Some(new)
    }

    /// The next pipeline for worker `worker` to make.
    fn pop(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        let p = requested
            .or_else(|| Self::pop_queued(&mut self.preferred, PREFERRED, &self.compiling))
            .or_else(|| Self::pop_queued(&mut self.queued, QUEUED, &self.compiling))?;
        if skip_ahead() {
            for key in p.shader_keys() {
                if self.started.insert(key) {
                    self.compiling.push((worker, key));
                }
            }
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    /// The next queued pipeline: the front one, or with
    /// `VICITY_PIPELINE_SKIP_AHEAD` the first none of whose shaders another
    /// worker is compiling for the first time ([`skip_to`]). The host driver
    /// compiles a new shader with the pipeline it first comes with and reuses
    /// it after, and the title creates a material's variants one after
    /// another: taken in order, workers start pipelines whose shader another
    /// is still compiling, and the driver compiles it again. A fork of this
    /// layer measured the world load on NVIDIA (12 workers, 22,882
    /// pipelines): 5,943 such starts and 8,354 s of process time in order,
    /// 7 and 7,164 s (-14 %) so. Only the order changes, never what is made.
    /// (Ported from a fork of this layer, GPL-3.0-or-later.)
    fn pop_queued(
        jobs: &mut VecDeque<Arc<Pending>>,
        priority: u8,
        compiling: &[(usize, u64)],
    ) -> Option<Arc<Pending>> {
        // A job may have been promoted or claimed since this entry was queued.
        while jobs.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != priority) {
            jobs.pop_front();
        }
        jobs.front()?;
        let at = if skip_ahead() {
            let entries = jobs.iter().map(|p| {
                (p.queue_state.load(Ordering::Relaxed) == priority).then(|| p.shader_keys())
            });
            skip_to(entries, compiling)
        } else {
            0
        };
        jobs.remove(at)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).accepted += 1;
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        AVAILABLE.notify_one();
    }
}

fn next(worker: usize) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(worker) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// The default is also capped by the RAM ([`memory_cap`]), and so is a named
/// level of the setting (`VICITY_PRELOAD_THREADS`, `VICITY_PRELOAD_CPU`: `low`,
/// `medium`, `high`, `max`, which the launcher sets on some profiles and
/// picks); a number given there wins over the cap.
fn worker_count() -> usize {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = usable_ram_gib();
    let env_val = std::env::var("VICITY_PRELOAD_THREADS")
        .or_else(|_| std::env::var("VICITY_PRELOAD_CPU"))
        .ok();
    let workers = workers_from(env_val.as_deref(), logical, ram_gib);
    tracing::info!(workers, logical, ram_gib, "host pipeline workers: started");
    workers
}

/// How many workers make pipelines with `logical` processors, `ram_gib`
/// GiB of RAM (`None`: unknown) and the setting `asked` ([`worker_count`]).
fn workers_from(asked: Option<&str>, logical: usize, ram_gib: Option<u64>) -> usize {
    let by_processors = if logical <= 12 {
        (logical / 2).clamp(2, 6)
    } else {
        (logical * 3 / 4).clamp(2, 24)
    };
    let cap = memory_cap(ram_gib);
    let default_workers = by_processors.min(cap);
    match asked.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => (logical / 4).max(1).min(cap),
        Some("medium" | "med") => (logical / 2).max(2).min(cap),
        Some("high") => (logical * 3 / 4).clamp(2, 24).min(cap),
        Some("max" | "full") => logical.clamp(2, 32).min(cap),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)).unwrap_or(default_workers),
        None => default_workers,
    }
}

/// The most workers the default lets compile at once on a host with
/// `ram_gib` GiB of RAM ([`usable_ram_gib`]; `None`: unknown): 4 at 16 GiB
/// or less, 6 at 24 or less, 12 at 32 or less, 16 at 64 or less, 24 above,
/// 8 if unknown. A driver compile takes some 400-600 MB on its thread, beside
/// the title and our own, and many at once on a 16 GiB PC page. Ported
/// from larp (`pipeline/make.rs` `memory_cap`, GPL-3.0-or-later),
/// re-implemented here.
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

/// The RAM Windows can use, in whole GiB (`None` if it can't be read): a
/// little under what is installed (31 for 32), and without what an APU
/// gives its graphics, as larp's steps were set for.
fn usable_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is the structure's size; the call fills it in.
    let read = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    (read && m.ullTotalPhys != 0).then_some(m.ullTotalPhys >> 30)
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        NEXT_WORKER.store(workers, Ordering::Relaxed);
        for i in 0..workers {
            running |= spawn_worker(i);
        }
        running
    })
}

/// Index of the next worker started in place of one given up on ([`given_up`]).
static NEXT_WORKER: AtomicUsize = AtomicUsize::new(0);

/// Starts worker `i`; whether it started.
fn spawn_worker(i: usize) -> bool {
    let spawned = std::thread::Builder::new()
        .name(format!("vicity-pipelines-{i}"))
        .spawn(move || {
            IS_WORKER.set(true);
            // Below the title's own threads (loading, recording).
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            }
            loop {
                let asked = Instant::now();
                let p = next(i);
                let began = Instant::now();
                BUSY.fetch_add(1, Ordering::Relaxed);
                let making = super::hang::begin(&p, Some(i));
                p.make();
                if !making.end() {
                    // Given up on while it was in the driver: counted out and replaced then ([`given_up`]).
                    return;
                }
                BUSY.fetch_sub(1, Ordering::Relaxed);
                let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                finished();
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "host pipeline workers: one not started");
        false
    } else {
        WORKERS.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Workers given up on in a making ([`given_up`]), and how many of them a run replaces: each is left in the driver
/// with what the driver holds for its compile (hundreds of MB).
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);
const MAX_REPLACED: u64 = 4;

/// Workers given up on in a making since the start ([`given_up`]).
pub(crate) fn given_up_workers() -> u64 {
    GIVEN_UP.load(Ordering::Relaxed)
}

/// The making `o.what` ran past the hang limit (`super::hang`), on worker `o.worker` or a title thread (`None`), for
/// `o.took`, in the phase `o.phase`: put in quarantine if `o.blamed`, with the phase that was slow, and given up on
/// for the run. Draws and dispatches waiting for it go on without it. A worker is counted out and, up to
/// [`MAX_REPLACED`] a run, replaced; its thread is left where it is (our translator or the driver), and leaves if
/// it returns. A title thread's making is waited for still, by that thread.
pub(crate) fn given_up(o: &super::hang::Overdue<Arc<Pending>>) {
    let (p, worker) = (&o.what, o.worker);
    // (Made as the limit was reached: not hung.)
    let blamed = o.blamed && !matches!(p.made.get(), Some(Some(_)));
    if blamed {
        super::quarantine::record(&p.key, &o.why(&format!("{:?}", p.shaders)));
    }
    tracing::error!(
        pipeline = %p.key,
        shaders = ?p.shaders,
        s = o.took.as_secs(),
        translating_s = o.translating.as_secs(),
        phase = match o.phase {
            super::hang::Phase::Translator => "our translator",
            super::hang::Phase::Driver => "the driver",
        },
        on = if worker.is_some() { "a worker" } else { "a title thread" },
        quarantined = blamed,
        "pipelines: a making ran past the hang limit and is given up on for this run, its thread left where it is \
         (VICITY_COMPILE_HANG_S; in the driver, not quarantined when the driver made nothing else meanwhile while \
         other makings waited in it)"
    );
    if p.made.set(None).is_ok() {
        resident::changed();
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
    let Some(worker) = worker else { return };
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).done(worker);
    BUSY.fetch_sub(1, Ordering::Relaxed);
    WORKERS.fetch_sub(1, Ordering::Relaxed);
    finished();
    if GIVEN_UP.fetch_add(1, Ordering::Relaxed) < MAX_REPLACED {
        spawn_worker(NEXT_WORKER.fetch_add(1, Ordering::Relaxed));
    } else {
        tracing::warn!(
            max = MAX_REPLACED,
            workers = WORKERS.load(Ordering::Relaxed),
            "pipelines: no worker takes this one's place, the run replaces this many"
        );
    }
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `VICITY_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// Why a pipeline on the quarantine list is left out (`super::quarantine`).
const QUARANTINED: &str = "the driver's compiler faulted or hung on it, or our translator was too slow on it, in an \
                           earlier run with this translator and driver (compile-quarantine.txt; \
                           VICITY_COMPILE_QUARANTINE=off tries it)";

/// Shader hashes whose pipelines are skipped via `VICITY_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        std::env::var("VICITY_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("VICITY_AMD_GLASS_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

/// Mesh program at whose `DispatchMesh` AMD's RX 9000 driver loses the device (page fault, 0x887A0006): GPU crash
/// records with breadcrumbs from RX 9000 cards stopped at it or at [`AMD_MESH_ASKED`] (the gun shop, a party's zoom).
/// Left out by default on an RX 9000 card ([`amd_leave_out`]). (Ported from a GPL-3.0 fork of this layer.)
const AMD_MESH_RX9000: &str = "06a8af4c912176a2";

/// The other mesh program such records stopped at (also the hospital scene's crash, -2005270523 = 0x887A0005):
/// left out on any AMD card by default here, as players' fix for that scene named it.
const AMD_MESH_ASKED: &str = "4cc64e0e379e2541";

/// The draw a player's card hung at in a story mission's dive (two players' crash logs stopped at it); with it
/// left out the dive played to its end.
const AMD_DIVE: &str = "d36148c34da53e8c";

/// Whether an AMD card's PCI device id is an RX 9000 card (RDNA 4: Navi 48 0x7550, Navi 44 0x7590).
fn amd_rx9000(device_id: u32) -> bool {
    device_id & 0xff00 == 0x7500
}

/// Whether this run translates pixel programs in both forms that ended the device removals at [`AMD_MESH_RX9000`]
/// and [`AMD_MESH_ASKED`] in larp's testers' runs (its issue #151: their pixel partners d36148c34da53e8c and
/// 35dff73759428365 read their heap indices per lane there): heap indices read as one value for the wave
/// (`vicity_shader::emit::heap_first_lane`) and killed pixels leaving at the kill (`no_live_quads`). Both are on by
/// default on an AMD card outside Wine since 2026-12-10, two days after these programs were first left out here.
fn amd_pixel_forms() -> bool {
    vicity_shader::emit::heap_first_lane() && vicity_shader::emit::no_live_quads()
}

/// The programs `VICITY_AMD_LEAVE_OUT` leaves out on an AMD card: unset or `default`, [`AMD_MESH_ASKED`] on every AMD
/// card and [`AMD_MESH_RX9000`] and [`AMD_DIVE`] too; `off` (or `0`, `none`), none; else a list of `default`, `auto`
/// and 16-digit hashes. A list without `default` replaces it. `auto` is the default's three only where `pixel_forms`
/// is false ([`amd_pixel_forms`]): a candidate for a live test, not the default.
fn amd_leave_out_list(value: Option<&str>, _rx9000: bool, pixel_forms: bool) -> Vec<String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty()).unwrap_or("default");
    if matches!(value.to_ascii_lowercase().as_str(), "off" | "0" | "none") {
        return Vec::new();
    }
    let mut list: Vec<String> = Vec::new();
    for token in value.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        let adds: Vec<String> = match token.as_str() {
            // Players' crash logs: of the device removals that name the command the card stopped at, 7 of 10 stopped
            // at one of these two, on RX 7600 XT, RX 9070 and RX 9070 XT cards alike: both left out on every AMD card.
            "default" => vec![AMD_MESH_RX9000.to_owned(), AMD_MESH_ASKED.to_owned(), AMD_DIVE.to_owned()],
            // These were left out here on 2026-12-08, when pixel programs on RDNA 3 and 4 cards were made in neither
            // form; with both forms on the three are drawn.
            "auto" if pixel_forms => Vec::new(),
            "auto" => vec![AMD_MESH_RX9000.to_owned(), AMD_MESH_ASKED.to_owned(), AMD_DIVE.to_owned()],
            h if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => vec![token.clone()],
            _ => continue,
        };
        for add in adds {
            if !list.contains(&add) {
                list.push(add);
            }
        }
    }
    list
}

/// [`amd_leave_out_list`] for this host: none on a card that is not AMD's.
fn amd_leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| match crate::host::host().and_then(|h| h.adapter_ids()) {
        Some((0x1002, device)) => {
            let value = std::env::var("VICITY_AMD_LEAVE_OUT").ok();
            let list = amd_leave_out_list(value.as_deref(), amd_rx9000(device), amd_pixel_forms());
            if !list.is_empty() {
                tracing::info!(programs = ?list, "pipelines: AMD driver crash workarounds: these mesh programs are left out (VICITY_AMD_LEAVE_OUT=off draws them)");
            } else if value.as_deref().is_some_and(|v| v.to_ascii_lowercase().contains("auto")) {
                tracing::info!("pipelines: VICITY_AMD_LEAVE_OUT=auto: heap indices are read as one value and killed pixels leave at the kill, so the AMD crash workarounds' mesh programs are drawn");
            }
            list
        }
        _ => Vec::new(),
    })
}

/// Which rule leaves a pipeline out ([`left_out`]), as the drop line counts it.
fn left_out_by(shaders: &[Arc<Shader>]) -> Option<Why> {
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some(Why::Named);
    }
    if shaders.iter().any(|s| amd_leave_out().iter().any(|h| s.hash.eq_ignore_ascii_case(h))) {
        return Some(Why::AmdCrash);
    }
    if amd_glass_left_out(shaders) {
        return Some(Why::AmdGlass);
    }
    None
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    Some(match left_out_by(shaders)? {
        Why::Named => "named in VICITY_LEAVE_OUT",
        Why::AmdCrash => "AMD driver crash workaround (VICITY_AMD_LEAVE_OUT=off draws it)",
        _ => "AMD amdxc64 breakable-glass prepass crash workaround (VICITY_AMD_GLASS_PREPASS=1 keeps it)",
    })
}

/// Why a draw or dispatch with `p` found no host pipeline it could use (`crate::dropwhy`, #11). The first draw of
/// each left-out pipeline that is dropped is said once, with its key and shaders: which of the left-out pipelines
/// the game draws, and when.
pub(crate) fn drop_why(p: &Pending) -> Why {
    match p.made.get() {
        None => Why::BeingMade,
        Some(Some(_)) => Why::Other,
        Some(None) => match left_out_by(&p.shaders) {
            Some(why) => {
                if !p.left_out_said.load(Ordering::Relaxed) && !p.left_out_said.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        pipeline = %p.key,
                        shaders = ?p.shaders,
                        reason = left_out(&p.shaders).unwrap_or_default(),
                        "pipeline: a draw or dispatch with a left-out pipeline dropped (said once per pipeline)"
                    );
                }
                why
            }
            None => Why::NotMade,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VICITY_AMD_LEAVE_OUT`: the default leaves the three programs out whatever the forms; `auto` only where the
    /// pixel forms are not both on; `off` none; a list of hashes replaces the default unless `default` is in it.
    #[test]
    fn amd_leave_out_values() {
        let three = vec![AMD_MESH_RX9000.to_owned(), AMD_MESH_ASKED.to_owned(), AMD_DIVE.to_owned()];
        for forms in [false, true] {
            for rx9000 in [false, true] {
                assert_eq!(amd_leave_out_list(None, rx9000, forms), three);
                assert_eq!(amd_leave_out_list(Some(""), rx9000, forms), three);
                assert_eq!(amd_leave_out_list(Some(" Default "), rx9000, forms), three);
                for off in ["off", "0", "none", "OFF"] {
                    assert!(amd_leave_out_list(Some(off), rx9000, forms).is_empty(), "{off}");
                }
            }
        }
        assert_eq!(amd_leave_out_list(Some("auto"), true, false), three);
        assert!(amd_leave_out_list(Some("AUTO"), true, true).is_empty());
        assert_eq!(amd_leave_out_list(Some("auto,default"), true, true), three);
        assert_eq!(amd_leave_out_list(Some("auto,0123456789abcdef"), true, true), vec!["0123456789abcdef".to_owned()]);
        assert_eq!(amd_leave_out_list(Some("auto, 4cc64e0e379e2541"), true, false), three);
        assert_eq!(amd_leave_out_list(Some("4CC64E0E379E2541"), true, false), vec![AMD_MESH_ASKED.to_owned()]);
        // Nothing understood: an empty list (as before this switch had `auto`).
        assert!(amd_leave_out_list(Some("yes"), true, false).is_empty());
    }

    /// The default worker count is capped by the installed RAM (4 at 16 GiB
    /// or less), and so is a named level; a number wins over the cap.
    #[test]
    fn default_workers_capped_by_ram_unless_set() {
        let default = |logical, gib| workers_from(None, logical, gib);
        // At or under 16 GiB: 4, whatever the processors allow.
        assert_eq!(default(32, Some(8)), 4);
        assert_eq!(default(32, Some(16)), 4);
        assert_eq!(default(16, Some(16)), 4);
        // Fewer than the cap: the processor rule.
        assert_eq!(default(4, Some(16)), 2);
        assert_eq!(default(8, Some(16)), 4);
        assert_eq!(default(12, Some(64)), 6);
        // The steps above 16 GiB.
        assert_eq!(default(32, Some(17)), 6);
        assert_eq!(default(32, Some(24)), 6);
        assert_eq!(default(32, Some(25)), 12);
        assert_eq!(default(32, Some(32)), 12);
        assert_eq!(default(32, Some(33)), 16);
        assert_eq!(default(32, Some(64)), 16);
        assert_eq!(default(32, Some(65)), 24);
        assert_eq!(default(64, Some(128)), 24);
        // Unknown RAM: at most 8.
        assert_eq!(default(32, None), 8);
        assert_eq!(default(8, None), 4);
        // A named level (the launcher's `low`, `medium`, `max`) stays within the RAM's cap.
        assert_eq!(workers_from(Some("medium"), 32, Some(16)), 4);
        assert_eq!(workers_from(Some("max"), 32, Some(16)), 4);
        assert_eq!(workers_from(Some("low"), 32, Some(16)), 4);
        assert_eq!(workers_from(Some("high"), 32, Some(16)), 4);
        assert_eq!(workers_from(Some("Medium"), 8, Some(16)), 4);
        assert_eq!(workers_from(Some("low"), 8, Some(16)), 2);
        assert_eq!(workers_from(Some("medium"), 32, Some(64)), 16);
        assert_eq!(workers_from(Some("max"), 32, Some(128)), 24);
        assert_eq!(workers_from(Some("max"), 16, Some(128)), 16);
        assert_eq!(workers_from(Some("low"), 32, None), 8);
        assert_eq!(workers_from(Some("max"), 32, None), 8);
        // A number given wins over the RAM.
        assert_eq!(workers_from(Some(" 12 "), 32, Some(16)), 12);
        assert_eq!(workers_from(Some("99"), 32, Some(16)), 32);
        // Anything else is the default, capped.
        assert_eq!(workers_from(Some("lots"), 32, Some(16)), 4);
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn the_queue_skips_ahead_of_shaders_another_worker_compiles() {
        let compiling = [(0usize, 1u64), (1, 2)];
        // Nothing being compiled: the front.
        assert_eq!(skip_to([Some(vec![1u64])].into_iter(), &[]), 0);
        // The first still queued none of whose shaders is being compiled.
        let entries = [
            Some(vec![1, 5]),
            None,
            Some(vec![2]),
            Some(vec![3, 4]),
            Some(vec![6]),
        ];
        assert_eq!(skip_to(entries.into_iter(), &compiling), 3);
        // One taken meanwhile is never the one.
        assert_eq!(skip_to([Some(vec![1u64]), None].into_iter(), &compiling), 0);
        // Not past the scan: the front then.
        let edge = std::iter::repeat_n(Some(vec![1u64]), SKIP_SCAN - 1).chain([Some(vec![9])]);
        assert_eq!(skip_to(edge, &compiling), SKIP_SCAN - 1);
        let past = std::iter::repeat_n(Some(vec![1u64]), SKIP_SCAN).chain([Some(vec![9])]);
        assert_eq!(skip_to(past, &compiling), 0);
    }

    #[test]
    fn a_quad_variants_pixel_program_is_a_shader_of_its_own() {
        assert_eq!(shader_key("00000000000000ff", false), 0xff);
        assert_ne!(shader_key("00000000000000ff", true), 0xff);
        assert_eq!(shader_key("0000000000000AbC", false), 0xabc);
        assert_ne!(shader_key("not hex", false), shader_key("not hex!", false));
    }

    fn shader(stage: &'static str, hash: &str) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        })
    }

    #[test]
    fn hints_need_exact_replay_or_persistence_and_never_own_jobs() {
        use resident::Reject;
        let shaders = vec![shader("vertex", "0123456789abcdef")];
        let base = Arc::new(Pending::new(shaders.clone(), Some(Box::default())));
        let quad = Pending::quad_of(&base);
        let missing = |_: &str, _: &[Arc<Shader>], _: bool| Err(Reject::Recipe);
        assert_eq!(check_hint(&base, false, missing), Err(Reject::Recipe));
        base.replayed.store(true, Ordering::Relaxed);
        assert!(check_hint(&base, false, missing).is_ok());
        assert_eq!(check_hint(&quad, false, |key, _, masked| {
            assert!(masked && key == base.key());
            Err(Reject::Variant)
        }), Err(Reject::Variant));
        assert!(check_hint(&quad, false, |_, _, _| Ok(())).is_ok());
        quad.replayed.store(true, Ordering::Relaxed);
        assert!(check_hint(&quad, false, missing).is_ok());
        assert_eq!(check_hint(&quad, true, missing), Err(Reject::Quarantine));
        assert!(quad.made.set(None).is_ok());
        assert_eq!(check_hint(&quad, false, missing), Err(Reject::Excluded));
        let no_state = Pending::quad_of(&Arc::new(Pending::new(shaders, None)));
        assert_eq!(check_hint(&no_state, false, |_, _, _| Ok(())), Err(Reject::Variant));
        drop(quad);
        assert_eq!(Arc::strong_count(&base), 1);
        assert!(base.made.get().is_none());
        assert_eq!(base.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
    }

    #[test]
    fn hints_never_overtake_a_request_or_count_as_extra_jobs() {
        let mut queue = Queue::new();
        let job = |hash| Arc::new(Pending::new(vec![shader("compute", hash)], None));
        let ordinary = job("000000000000000a");
        let known = job("000000000000000b");
        let asked = job("000000000000000c");
        assert_eq!(queue.push(&ordinary, QUEUED), Some(true));
        assert_eq!(queue.push(&known, QUEUED), Some(true));
        assert_eq!(queue.push(&known, PREFERRED), Some(false));
        assert_eq!(queue.push(&asked, PREFERRED), Some(true));
        assert_eq!(queue.push(&asked, REQUESTED), Some(false));
        for expected in [asked, known, ordinary] {
            assert!(Arc::ptr_eq(&queue.pop(0).unwrap(), &expected));
        }
        assert!(queue.pop(0).is_none());
        assert_eq!(queue.accepted, 3);
    }

    #[test]
    fn precompile_counts_completed_jobs_and_not_promotions() {
        let mut queue = Queue::new();
        let p = Arc::new(Pending::new(vec![shader("pixel", "000000000000000a")], None));
        assert_eq!(queue.push(&p, QUEUED), Some(true));
        assert_eq!(queue.push(&p, QUEUED), None);
        assert_eq!(queue.push(&p, REQUESTED), Some(false));
        assert!(queue.pop(0).is_some());
        assert!(queue.pop(0).is_none());
        assert_eq!(queue.accepted, 1);
    }

    #[test]
    fn workers_take_pipelines_whose_shaders_no_other_worker_compiles() {
        assert!(skip_ahead());
        let [a, b, c, d, e] = [
            "000000000000000a",
            "000000000000000b",
            "000000000000000c",
            "000000000000000d",
            "000000000000000e",
        ];
        let pipeline = |vs: &str, ps: &str| {
            Arc::new(Pending::new(
                vec![shader("vertex", vs), shader("pixel", ps)],
                None,
            ))
        };
        let p1 = pipeline(a, b);
        let p2 = pipeline(a, c);
        let p3 = Arc::new(Pending::new(vec![shader("compute", d)], None));
        let p4 = pipeline(e, b);
        let mut queue = Queue::new();
        for p in [&p1, &p2, &p3, &p4] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        let popped = |p: Option<Arc<Pending>>| p.map(|p| p.key().to_owned());
        // Worker 0 compiles a and b; worker 1 passes over p2 (a) for p3.
        assert_eq!(popped(queue.pop(0)), Some(p1.key().to_owned()));
        assert_eq!(popped(queue.pop(1)), Some(p3.key().to_owned()));
        // p2 (a) and p4 (b) both wait on worker 0: the front, in order.
        assert_eq!(popped(queue.pop(2)), Some(p2.key().to_owned()));
        // Worker 0 made p1: b is no longer being compiled.
        assert_eq!(popped(queue.pop(0)), Some(p4.key().to_owned()));
        assert!(queue.pop(1).is_none());
        // A pipeline taken by a title thread meanwhile is passed over.
        let p5 = pipeline(c, d);
        let p6 = pipeline(e, e);
        queue.push(&p5, QUEUED);
        queue.push(&p6, QUEUED);
        p5.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(popped(queue.pop(3)), Some(p6.key().to_owned()));
        assert_eq!(p6.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn waits_of_a_millisecond_or_more_are_counted_and_taken_once() {
        let _ = take_waits();
        note_wait(999, true);
        note_wait(3_000, false);
        note_wait(7_000, true);
        assert_eq!(take_waits(), [2, 10_000, 7_000, 1]);
        assert_eq!(take_waits(), [0; 4]);
        let waited = std::cell::Cell::new(0);
        drop(WaitCounted(Instant::now() - Duration::from_millis(5), true, &waited));
        let [waits, us, longest_us, compute] = take_waits();
        assert_eq!((waits, compute), (1, 1));
        assert!(us == longest_us && (5_000..1_000_000).contains(&us), "{us}");
        assert_eq!(waited.get(), us);
    }

    /// The time from the creation to the ask is to the ask itself: a delay after the wait (a thread descheduled
    /// before the line) adds nothing to it.
    #[test]
    fn created_to_ask_is_to_the_ask_not_to_the_line() {
        // The clock started a while before the creation: else a creation at its start, read as 0 and kept as 1,
        // would take a microsecond off.
        let _ = clock_us(Instant::now());
        std::thread::sleep(Duration::from_millis(1));
        let created = clock_us(Instant::now()).max(1);
        std::thread::sleep(Duration::from_millis(5));
        let asked = Instant::now();
        let before = created_to_ask_us(created, asked).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(created_to_ask_us(created, asked), Some(before));
        assert!(before >= 5_000, "{before}");
        assert_eq!(created_to_ask_us(0, asked), None);
    }

    #[test]
    fn a_making_is_packed_for_the_slow_first_use_line() {
        assert_eq!(Made::unpack(0), None);
        let made =
            Made { translate_us: 2_150, driver_us: 1_170_400, total_us: 1_180_300, by_worker: true, by_title: false, compiled: true };
        let back = Made::unpack(made.pack()).unwrap();
        assert_eq!((back.translate_us, back.driver_us, back.total_us), (2_100, 1_170_400, 1_180_300));
        assert!(back.by_worker && !back.by_title && back.compiled);
        assert_eq!(back.maker(), "worker");
        // A title thread's making keeps its times; no flag is in another's bits.
        let here = Made { by_worker: false, by_title: true, compiled: false, ..made };
        let back = Made::unpack(here.pack()).unwrap();
        assert_eq!((back.translate_us, back.driver_us, back.total_us), (2_100, 1_170_400, 1_180_300));
        assert_eq!((back.maker(), back.compiled), ("title_thread", false));
        for flag in [Made::WORKER, Made::COMPILED, Made::RECORDED, Made::TITLE] {
            assert_eq!(flag & (Made::TENTHS | Made::TENTHS << 20 | Made::TENTHS << 40), 0);
        }
        // Past 104.8 s a part saturates, and spills into no other part or flag.
        let long = Made { translate_us: u64::MAX, driver_us: 0, total_us: 0, by_worker: false, by_title: false, compiled: false };
        let back = Made::unpack(long.pack()).unwrap();
        assert_eq!(back.translate_us, Made::TENTHS * 100);
        assert_eq!((back.driver_us, back.total_us, back.by_worker, back.by_title, back.compiled), (0, 0, false, false, false));
        let long = Made { translate_us: 0, total_us: u64::MAX, ..long };
        let back = Made::unpack(long.pack()).unwrap();
        assert_eq!((back.total_us, back.maker(), back.compiled), (Made::TENTHS * 100, "other_thread", false));
        assert_eq!(ms_text(None), "-");
        assert_eq!(ms_text(Some(1_184_234)), "1184.2");
        // This thread is neither a worker nor a title thread making what it waited for.
        let clock = MakeClock::start();
        let here = Made::unpack(clock.finish()).unwrap();
        assert!(here.maker() == "other_thread" && !here.compiled && here.translate_us == 0 && here.driver_us == 0);
    }

    #[test]
    fn protection_names_the_rules_of_the_state_and_a_mesh_stage() {
        let state = || Some(Box::new(GraphicsState::default()));
        let mesh = Pending::new(vec![shader("mesh", "0000000000000001"), shader("pixel", "0000000000000002")], state());
        assert_eq!(protection_of(&mesh), "depth_write+depth_test+no_colour_targets+mesh");
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 1;
        let drawn = Pending::new(vec![shader("vertex", "0000000000000003")], Some(Box::new(g)));
        assert_eq!(protection_of(&drawn), "depth_write+depth_test");
        let compute = Pending::new(vec![shader("compute", "0000000000000004")], None);
        assert_eq!(protection_of(&compute), "none");
        // A quad mask variant has the state of its base.
        let base = Arc::new(Pending::new(vec![shader("mesh", "0000000000000005")], state()));
        let variant = Pending::quad_of(&base);
        assert_eq!(protection_of(variant.base.as_deref().unwrap_or(&variant)), "depth_write+depth_test+no_colour_targets+mesh");
    }
}
