//! The streamed structures (a rehydrate's, [`super::rehydrated`]) as the title asks for them,
//! behind two switches read once (off unless `1`):
//!
//! - `VICITY_RT_STREAM_PROBE=1`, the probe. It counts what the title's rehydrate calls ask
//!   (descriptions, structures, triangles, the largest structure, structures over the streamed
//!   budget), what already stands at their destinations ([`Repeat`]), which jobs have an input
//!   that is not a piece of streamed memory, from how many title lists, host queues and threads
//!   the rehydrate calls and the build calls with a top level come, and how many of the title's
//!   Presents pass between a structure's rehydrate and the first top-level build that names it
//!   with a non-zero instance mask ([`scan`]). It writes one line for each interval between two
//!   of the title's Presents that has rehydrates or namings (`RT probe: stream interval`), its
//!   totals beside the release builds' 60-second summary and the diagnostics report
//!   (`RT probe: stream totals`), and the last [`RING`] rehydrate calls at the device's removal.
//!   It changes nothing the layer builds.
//! - `VICITY_RT_REHYDRATE_SKIP=1`. A rehydrate whose destination holds a structure that a
//!   rehydrate made from the same inputs ([`Print`]), all of them in pieces of streamed memory
//!   ([`Print::pieces_only`]), is not built again, as on the console, where
//!   the call fills in a dehydrated blob in place and has nothing to do for one that is not
//!   dehydrated any more. The structure, its copy of positions and every instance that names it
//!   stay as they are, and the standing structure is no longer rewritten in place while traces
//!   recorded before may read it. A structure a build or a copy made is never left standing for
//!   a rehydrate. What is not built is not counted in the streamed budget, which counts what is
//!   built; it is counted apart (`RT audit: repeat rehydrates not built`).
//!
//! Off, each costs one test of a value read once.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;

use super::{C, C_REHYDRATE_SAME, C_REHYDRATE_SAME_TRIANGLES, COPIES, Job, STREAM_BUDGET, map};

// ---- the switches ----

const PROBE: u8 = 1;
const SKIP: u8 = 2;

/// [`PROBE`] and [`SKIP`] as their variables set them, read once (and said once).
fn switches() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        let set = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        let (probe, skip) = (set("VICITY_RT_STREAM_PROBE"), set("VICITY_RT_REHYDRATE_SKIP"));
        tracing::info!(
            probe,
            skip,
            "host ray tracing: the probe of streamed structures (VICITY_RT_STREAM_PROBE) and repeat rehydrates left \
             standing (VICITY_RT_REHYDRATE_SKIP)"
        );
        let mut on = 0;
        if probe {
            on |= PROBE;
        }
        if skip {
            on |= SKIP;
        }
        on
    })
}

/// `VICITY_RT_STREAM_PROBE=1`.
pub(super) fn probe() -> bool {
    switches() & PROBE != 0
}

/// `VICITY_RT_REHYDRATE_SKIP=1`.
pub(super) fn skip() -> bool {
    switches() & SKIP != 0
}

/// Either switch: the rehydrates' jobs are printed ([`Print`]) and keep their title side
/// (`Job::sources`).
pub(super) fn prints() -> bool {
    switches() != 0
}

/// `VICITY_RENDER_AUDIT=1`, as the audit reads it.
fn render_audit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICITY_RENDER_AUDIT").is_ok_and(|v| v == "1"))
}

// ---- what a rehydrate builds from ----

/// What a rehydrate builds its structure from, as the layer sees it at the call: the title's
/// build flags without `PERFORM_UPDATE`; per geometry its title side ([`super::Source`]: the
/// vertex and index addresses as described, their counts and formats, the stride, the corner
/// swap), its flags, its transform's 48 bytes (or none) and the making of the piece each
/// address lies in (`crate::pieces::serial`, 0 for an address that is no piece's); then the
/// number (`Shadow::id`) of the host copy each input range resolved to.
///
/// A piece of streamed memory is a range of a large buffer whose one host copy all its pieces
/// share, so the copy's number does not tell a piece from a later one made at the same
/// address; the making does. A making's bytes are the ones it was made from: the title's CPU
/// writes no placed buffer's bytes after the load (`crate::pieces`). The one kind of piece
/// whose bytes change within a making is a vertex copy's, which is skinned geometry for a
/// build, not the static geometry of a prebuilt structure; diagnostics builds compare the
/// bytes at every repeat left standing ([`kept`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Print {
    flags: u32,
    geometries: Vec<GeometryPrint>,
    copies: Vec<u64>,
}

/// One geometry of a [`Print`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GeometryPrint {
    vertices_at: u64,
    indices_at: u64,
    vertices: u32,
    indices: u32,
    vertex_format: u32,
    index_format: u32,
    stride: u64,
    swap: bool,
    flags: i32,
    transform: Option<[u32; 12]>,
    /// The making of the piece the vertex address and the index address lie in.
    makings: [u64; 2],
}

impl Print {
    /// Whether every input lies in a piece of streamed memory (a making that is not 0). An
    /// input in title memory has no making, and its host copy keeps its number while the title
    /// writes other bytes there, so its print cannot tell that it changed: a rehydrate with such
    /// an input is built ([`kept`]).
    fn pieces_only(&self) -> bool {
        self.geometries
            .iter()
            .all(|g| (g.vertices == 0 || g.makings[0] != 0) && (g.index_format == 0 || g.makings[1] != 0))
    }
}

/// D3D12's `PERFORM_UPDATE` build flag (a rehydrate is a full build).
const PERFORM_UPDATE: u32 = 0x20;

/// `job`'s print ([`Print`]), with the host copies its inputs resolved to (`copies`, in the
/// order [`super::geometry`] found them). `None` where it cannot be told: a top level, more
/// than [`super::MOST_GEOMETRIES`] geometries, an input without its copy, an address in the
/// pieces' range with no live piece.
pub(super) fn print_of(job: &Job, copies: &[(Arc<crate::shadow::Shadow>, u64, u64)]) -> Option<Print> {
    let ids: Vec<u64> = copies.iter().map(|c| c.0.id()).collect();
    print_with(job, &ids, making)
}

/// The making of the piece `at` lies in: 0 for an address outside the pieces' range (title
/// memory, which has none), `None` for one in it with no live piece.
fn making(at: u64) -> Option<u64> {
    if at == 0 || !crate::pieces::holds(at, 1) { Some(0) } else { crate::pieces::serial(at) }
}

/// [`print_of`] with the copies' numbers and the makings given: plain data.
fn print_with(job: &Job, copies: &[u64], making: impl Fn(u64) -> Option<u64>) -> Option<Print> {
    let count = job.geometries.len();
    if job.top || job.count > super::MOST_GEOMETRIES || count != job.count as usize || job.sources.len() != count {
        return None;
    }
    // (a copy for each vertex range and each index range, as `geometry` takes them)
    let inputs: usize =
        job.sources.iter().map(|s| usize::from(s.vertices > 0) + usize::from(s.index_format != 0)).sum();
    if inputs != copies.len() {
        return None;
    }
    // (the transforms are in the order of their geometries)
    let mut transforms = job.transforms.iter().peekable();
    let mut geometries = Vec::with_capacity(count);
    for (g, (s, d)) in job.sources.iter().zip(&job.geometries).enumerate() {
        let transform = transforms.next_if(|t| t.0 == g).map(|t| t.2);
        let vertices_making = if s.vertices > 0 { making(s.vertices_at)? } else { 0 };
        let indices_making = if s.index_format != 0 { making(s.indices_at)? } else { 0 };
        geometries.push(GeometryPrint {
            vertices_at: s.vertices_at,
            indices_at: s.indices_at,
            vertices: s.vertices,
            indices: s.indices,
            vertex_format: s.vertex_format,
            index_format: s.index_format,
            stride: s.stride,
            swap: s.swap,
            flags: d.Flags.0,
            transform,
            makings: [vertices_making, indices_making],
        });
    }
    Some(Print { flags: job.flags & !PERFORM_UPDATE, geometries, copies: copies.to_vec() })
}

/// The triangles `job`'s build counts once it is recorded: [`super::triangles_of`] after the
/// decode of quantised positions has given their vertices an address.
pub(super) fn triangles(job: &Job) -> u64 {
    job.geometries
        .iter()
        .map(|d| {
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { d.Anonymous.Triangles };
            let n = if t.VertexCount == 0 {
                0
            } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
                t.VertexCount / 3
            } else {
                t.IndexCount / 3
            };
            u64::from(n)
        })
        .sum()
}

/// What a rehydrate finds at its destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Repeat {
    /// No structure stands there.
    New,
    /// One that a rehydrate made from the same inputs.
    Same,
    /// One that a rehydrate made from other inputs.
    Different,
    /// One no rehydrate made (a build's or a copy's), a top level, or one whose inputs or this
    /// rehydrate's have no print.
    Other,
}

/// The structure standing at a rehydrate's destination, as [`repeat`] sees it.
pub(super) struct Stands<'a> {
    /// Made by a rehydrate: it lies in a range of a slab (`Structure::lease`). A build's and a
    /// copy's lie in the title's structure memory and have none.
    pub(super) rehydrated: bool,
    pub(super) top: bool,
    pub(super) print: Option<&'a Print>,
}

/// What a rehydrate with the print `print` finds where `stands` stands.
pub(super) fn repeat(stands: Option<Stands<'_>>, print: Option<&Print>) -> Repeat {
    let Some(s) = stands else { return Repeat::New };
    if !s.rehydrated || s.top {
        return Repeat::Other;
    }
    match (s.print, print) {
        (Some(a), Some(b)) if a == b => Repeat::Same,
        (Some(_), Some(_)) => Repeat::Different,
        _ => Repeat::Other,
    }
}

/// Whether a rehydrate that finds `r` is left as it stands (not built): a repeat with the same
/// inputs, with the switch `on`.
pub(super) fn left_standing(r: Repeat, on: bool) -> bool {
    on && r == Repeat::Same
}

/// Repeat rehydrates left standing since the title's last Present, and their triangles, for the
/// audit's line (counted at the title's call).
static SKIPPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Diagnostics, with `VICITY_RT_REHYDRATE_SKIP`: repeats with the same inputs whose inputs'
/// bytes were the same as at their structure's build (left standing), were not (built), could
/// not be read (left standing), since the start.
#[cfg(feature = "diagnostics")]
static SKIP_BYTES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The probe's counts of one rehydrate call, made as its jobs are ([`kept`]).
pub(super) struct Call {
    descriptions: u64,
    /// Descriptions whose destination holds a structure (`C_REHYDRATE_OVER`).
    standing: u64,
    structures: u64,
    triangles: u64,
    same: u64,
    same_triangles: u64,
    different: u64,
    different_triangles: u64,
    other: u64,
    skipped: u64,
    skipped_triangles: u64,
    largest: u64,
    over_budget: u64,
    not_piece: u64,
    /// The structures to be built, with the probe on: (destination, triangles).
    built: Vec<(u64, u64)>,
}

impl Call {
    pub(super) fn new(descriptions: usize, standing: usize) -> Call {
        Call {
            descriptions: descriptions as u64,
            standing: standing as u64,
            structures: 0,
            triangles: 0,
            same: 0,
            same_triangles: 0,
            different: 0,
            different_triangles: 0,
            other: 0,
            skipped: 0,
            skipped_triangles: 0,
            largest: 0,
            over_budget: 0,
            not_piece: 0,
            built: Vec::new(),
        }
    }

    /// The probe's counts of `job`, which found `r` and has `triangles`.
    fn count(&mut self, job: &Job, r: Repeat, triangles: u64) {
        self.structures += 1;
        self.triangles += triangles;
        self.largest = self.largest.max(triangles);
        self.over_budget += u64::from(triangles > STREAM_BUDGET);
        match r {
            Repeat::Same => {
                self.same += 1;
                self.same_triangles += triangles;
            }
            Repeat::Different => {
                self.different += 1;
                self.different_triangles += triangles;
            }
            Repeat::Other => self.other += 1,
            Repeat::New => {}
        }
        let piece = |at: u64| crate::pieces::holds(at, 1);
        if job
            .sources
            .iter()
            .any(|s| (s.vertices > 0 && !piece(s.vertices_at)) || (s.index_format != 0 && !piece(s.indices_at)))
        {
            self.not_piece += 1;
        }
    }
}

/// Before a rehydrate's `job` is sized and recorded (a switch on): its print, what stands at
/// its destination, the probe's counts into `call`. False where it is left as it stands
/// ([`left_standing`], counted): the host copies it would read (those [`COPIES`] got from `mark`
/// on) are let go, as nothing reads them. Otherwise they go back for the call's list, and the
/// job keeps its print for the structure it makes.
pub(super) fn kept(job: &mut Job, mark: usize, call: &mut Call) -> bool {
    let own = COPIES.with(|c| {
        let mut c = c.borrow_mut();
        let at = mark.min(c.len());
        c.split_off(at)
    });
    let print = print_of(job, &own).map(Arc::new);
    let triangles = triangles(job);
    let stood = map().as_ref().and_then(|m| m.get(&job.dest)).map(|s| (s.lease.is_some(), s.top, s.print.clone()));
    let r = repeat(
        stood.as_ref().map(|s| Stands { rehydrated: s.0, top: s.1, print: s.2.as_deref() }),
        print.as_deref(),
    );
    if probe() {
        call.count(job, r, triangles);
    }
    // (only where every input is a piece's: [`Print::pieces_only`])
    #[allow(unused_mut)]
    let mut leave = left_standing(r, skip()) && print.as_ref().is_some_and(|p| p.pieces_only());
    // Diagnostics: the inputs' bytes now against those its structure was built from.
    #[cfg(feature = "diagnostics")]
    if skip() {
        let now = bytes_of(job);
        if leave {
            let before = map().as_ref().and_then(|m| m.get(&job.dest)).and_then(|s| s.bytes);
            let k = match (before, now) {
                (Some(a), Some(b)) if a == b => 0,
                (Some(_), Some(_)) => {
                    leave = false;
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            dest = format_args!("{:#x}", job.dest),
                            "host ray tracing: a repeat rehydrate with the same inputs found other bytes in them than its \
                             structure was built from; built (diagnostics, VICITY_RT_REHYDRATE_SKIP; the first said)"
                        );
                    });
                    1
                }
                _ => 2,
            };
            SKIP_BYTES[k].fetch_add(1, Ordering::Relaxed);
        }
        job.bytes = now;
    }
    if leave {
        C[C_REHYDRATE_SAME].fetch_add(1, Ordering::Relaxed);
        C[C_REHYDRATE_SAME_TRIANGLES].fetch_add(triangles, Ordering::Relaxed);
        SKIPPED[0].fetch_add(1, Ordering::Relaxed);
        SKIPPED[1].fetch_add(triangles, Ordering::Relaxed);
        call.skipped += 1;
        call.skipped_triangles += triangles;
        return false;
    }
    COPIES.with(|c| c.borrow_mut().extend(own));
    job.print = print;
    if probe() {
        call.built.push((job.dest, triangles));
    }
    true
}

/// Diagnostics: a hash of the bytes `job`'s inputs hold now, each vertex range (with the header
/// of quantised positions) and index range read where the layer reads it: a piece's system
/// copy, else title memory. `None` where one cannot be read.
#[cfg(feature = "diagnostics")]
fn bytes_of(job: &Job) -> Option<u64> {
    use std::hash::Hasher;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let mut chunk = vec![0u8; 1 << 16];
    for s in &job.sources {
        let mut ranges = [(0u64, 0u64); 2];
        if s.vertices > 0 {
            let len = u64::from(s.vertices - 1) * s.stride + super::vertex_bytes(s.vertex_format);
            ranges[0] = if s.vertex_format == 16 {
                (s.vertices_at.checked_sub(super::HEADER)?, len + super::HEADER)
            } else {
                (s.vertices_at, len)
            };
        }
        ranges[1] = match s.index_format {
            0 => (0, 0),
            57 => (s.indices_at, u64::from(s.indices) * 2),
            42 => (s.indices_at, u64::from(s.indices) * 4),
            _ => (s.indices_at, crate::bvh::packed_indices(s.indices_at)),
        };
        for (at, len) in ranges {
            if len == 0 {
                continue;
            }
            let from = if crate::pieces::holds(at, len) { crate::pieces::system(at)? } else { at };
            let mut done = 0u64;
            while done < len {
                let n = (len - done).min(chunk.len() as u64) as usize;
                if !crate::host::read_title((from + done) as *const u8, &mut chunk[..n]) {
                    return None;
                }
                hash.write(&chunk[..n]);
                done += n as u64;
            }
        }
    }
    Some(hash.finish())
}

// ---- the probe ----

/// The probe's counts, by index: in [`INTERVAL`] since the title's last Present (taken at it),
/// in [`TOTAL`] since the start. Rehydrate calls, their descriptions, the structures asked
/// (jobs made) and their triangles; of them those that found a structure a rehydrate made from
/// the same inputs, and its triangles, from other inputs, and its triangles, and any other
/// structure ([`Repeat`]); those left standing and their triangles; the largest structure; the
/// structures over the streamed budget alone; the jobs with an input that is not a piece.
const Q_CALLS: usize = 0;
const Q_DESCRIPTIONS: usize = 1;
const Q_STRUCTURES: usize = 2;
const Q_TRIANGLES: usize = 3;
const Q_SAME: usize = 4;
const Q_SAME_TRIANGLES: usize = 5;
const Q_DIFFERENT: usize = 6;
const Q_DIFFERENT_TRIANGLES: usize = 7;
const Q_OTHER: usize = 8;
const Q_SKIPPED: usize = 9;
const Q_SKIPPED_TRIANGLES: usize = 10;
const Q_LARGEST: usize = 11;
const Q_OVER_BUDGET: usize = 12;
const Q_NOT_PIECE: usize = 13;
/// Triangles of the structures first named with a non-zero mask, by the Presents since their
/// rehydrate ([`bucket`]: 0, 1, 2-3, 4-15, 16 and more), five counts from here; then the
/// triangles of those first named with mask 0 (once each, they stay waiting), of those not
/// named with a non-zero mask in [`UNNAMED_AFTER`] Presents, of those whose memory was taken
/// back first; the structures first named with a non-zero mask, and of them those named from a
/// title list other than their rehydrate's; the build calls with a top level.
const Q_SLACK: usize = 14;
const Q_MASKED_FIRST: usize = 19;
const Q_UNNAMED: usize = 20;
const Q_RELEASED: usize = 21;
const Q_NAMED: usize = 22;
const Q_CROSS_LIST: usize = 23;
const Q_TOP_CALLS: usize = 24;
const Q_ALL: usize = 25;
static INTERVAL: [AtomicU64; Q_ALL] = [const { AtomicU64::new(0) }; Q_ALL];
static TOTAL: [AtomicU64; Q_ALL] = [const { AtomicU64::new(0) }; Q_ALL];

fn add(i: usize, n: u64) {
    if n != 0 {
        INTERVAL[i].fetch_add(n, Ordering::Relaxed);
        TOTAL[i].fetch_add(n, Ordering::Relaxed);
    }
}

fn most(i: usize, n: u64) {
    INTERVAL[i].fetch_max(n, Ordering::Relaxed);
    TOTAL[i].fetch_max(n, Ordering::Relaxed);
}

/// The most in one interval, since the start: descriptions; the distinct title lists, host
/// queues and threads of rehydrate calls ([`S_REHYDRATE`]) and of build calls with a top level
/// ([`S_TOP`]), six from [`M_ON`]; structures waiting for a visible naming.
const M_DESCRIPTIONS: usize = 0;
const M_ON: usize = 1;
const M_PENDING: usize = 7;
static MOST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// [`Probe::seen`]: the title lists, host queues and threads of the interval's rehydrate calls
/// from here, of its build calls with a top level from [`S_TOP`].
const S_REHYDRATE: usize = 0;
const S_TOP: usize = 3;

/// A rehydrated structure that no top-level build has named with a non-zero mask yet.
struct Pending {
    /// The title's Presents at its rehydrate (`crate::queue::presented`).
    at: u64,
    triangles: u64,
    /// The title list its rehydrate was recorded on.
    list: usize,
    /// Named with mask 0 already (counted once).
    masked: bool,
}

/// The probe's state beside its counters. A leaf lock: no other lock is taken while it is held.
struct Probe {
    /// By destination.
    pending: BTreeMap<u64, Pending>,
    /// The interval's distinct title lists, host queues and threads ([`S_REHYDRATE`], [`S_TOP`]).
    seen: [Vec<u64>; 6],
}

static STATE: Mutex<Probe> = Mutex::new(Probe { pending: BTreeMap::new(), seen: [const { Vec::new() }; 6] });

/// [`Probe::pending`]'s length, read without the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

fn state() -> std::sync::MutexGuard<'static, Probe> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Presents after which a structure still not named with a non-zero mask stops waiting.
const UNNAMED_AFTER: u64 = 600;

/// Instances of one top level scanned at most.
const MOST_SCANNED: u32 = 1 << 20;

fn note(seen: &mut Vec<u64>, v: u64) {
    if !seen.contains(&v) {
        seen.push(v);
    }
}

/// The interval's lists, host queues and threads of a call from the title's `list` (from
/// [`S_REHYDRATE`] or [`S_TOP`]).
fn note_call(p: &mut Probe, from: usize, list: usize, queue: Option<u64>, thread: u64) {
    note(&mut p.seen[from], list as u64);
    if let Some(q) = queue {
        note(&mut p.seen[from + 1], q);
    }
    note(&mut p.seen[from + 2], thread);
}

/// The host list kind (`HostList::kind`: the host queue it is for) of the title's list `list`
/// while it records; with no lock of the probe's held.
fn queue_of(list: usize) -> Option<u64> {
    crate::list::with_recording(list as crate::object::This, |l, _| l.kind as u64)
}

/// The slack bucket of `presents` between a rehydrate and its structure's first visible naming:
/// 0, 1, 2-3, 4-15, 16 and more.
fn bucket(presents: u64) -> usize {
    match presents {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=15 => 3,
        _ => 4,
    }
}

/// The destinations of `pending` (sorted) that the 64-byte instance descriptions `descs` name:
/// those named by an instance with a non-zero mask (demanded), and those named only with mask
/// 0 (masked), each once, sorted. As the instance pass reads a description
/// ([`super::INSTANCES`]): the bottom level's address at +56 (0: none), the mask in the high
/// byte of the dword at +48.
pub(super) fn scan(descs: &[u8], pending: &[u64]) -> (Vec<u64>, Vec<u64>) {
    let (mut demanded, mut masked) = (Vec::new(), Vec::new());
    for d in descs.chunks_exact(64) {
        let mut a = [0u8; 8];
        a.copy_from_slice(&d[56..64]);
        let at = u64::from_le_bytes(a);
        if at == 0 || pending.binary_search(&at).is_err() {
            continue;
        }
        if d[51] != 0 { demanded.push(at) } else { masked.push(at) }
    }
    demanded.sort_unstable();
    demanded.dedup();
    masked.sort_unstable();
    masked.dedup();
    masked.retain(|a| demanded.binary_search(a).is_err());
    (demanded, masked)
}

/// The probe's counts of a rehydrate call on the title's `list`, its jobs made ([`kept`]): the
/// call's counters, its list, host queue and thread, its structures to be built waiting for a
/// visible naming, and the ring.
pub(super) fn rehydrate_call(list: usize, call: Call) {
    if !probe() {
        return;
    }
    let present = crate::queue::presented();
    add(Q_CALLS, 1);
    add(Q_DESCRIPTIONS, call.descriptions);
    add(Q_STRUCTURES, call.structures);
    add(Q_TRIANGLES, call.triangles);
    add(Q_SAME, call.same);
    add(Q_SAME_TRIANGLES, call.same_triangles);
    add(Q_DIFFERENT, call.different);
    add(Q_DIFFERENT_TRIANGLES, call.different_triangles);
    add(Q_OTHER, call.other);
    add(Q_SKIPPED, call.skipped);
    add(Q_SKIPPED_TRIANGLES, call.skipped_triangles);
    most(Q_LARGEST, call.largest);
    add(Q_OVER_BUDGET, call.over_budget);
    add(Q_NOT_PIECE, call.not_piece);
    ring(present, list, &call);
    let queue = queue_of(list);
    let thread = u64::from(crate::host::thread_id());
    let mut p = state();
    note_call(&mut p, S_REHYDRATE, list, queue, thread);
    for &(dest, triangles) in &call.built {
        p.pending.insert(dest, Pending { at: present, triangles, list, masked: false });
    }
    PENDING.store(p.pending.len() as u64, Ordering::Relaxed);
}

/// The probe's counts of a build call on the title's `list` with top levels among its `jobs`
/// (before they are recorded): the call, its list, host queue and thread, and each top level's
/// instance descriptions, as the title wrote them, against the structures waiting ([`scan`]).
pub(super) fn build_call(list: usize, jobs: &[Job]) {
    if !jobs.iter().any(|j| j.top) {
        return;
    }
    add(Q_TOP_CALLS, 1);
    let queue = queue_of(list);
    let thread = u64::from(crate::host::thread_id());
    let pending: Vec<u64> = {
        let mut p = state();
        note_call(&mut p, S_TOP, list, queue, thread);
        if p.pending.is_empty() {
            return;
        }
        p.pending.keys().copied().collect()
    };
    let present = crate::queue::presented();
    thread_local! {
        static DESCS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    DESCS.with_borrow_mut(|descs| {
        for job in jobs.iter().filter(|j| j.top && j.count > 0 && j.count <= MOST_SCANNED && j.instances_at != 0) {
            descs.resize(job.count as usize * 64, 0);
            if !crate::host::read_title(job.instances_at as *const u8, descs) {
                continue;
            }
            let (demanded, masked) = scan(descs, &pending);
            if demanded.is_empty() && masked.is_empty() {
                continue;
            }
            let mut p = state();
            for at in demanded {
                if let Some(e) = p.pending.remove(&at) {
                    add(Q_SLACK + bucket(present.saturating_sub(e.at)), e.triangles);
                    add(Q_NAMED, 1);
                    if e.list != list {
                        add(Q_CROSS_LIST, 1);
                    }
                }
            }
            for at in masked {
                if let Some(e) = p.pending.get_mut(&at)
                    && !e.masked
                {
                    e.masked = true;
                    add(Q_MASKED_FIRST, e.triangles);
                }
            }
            PENDING.store(p.pending.len() as u64, Ordering::Relaxed);
        }
    });
}

/// Streamed memory `[from, to)` is taken back (`super::released`): the structures waiting there
/// stop waiting, counted.
pub(super) fn released(from: u64, to: u64) {
    if PENDING.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut p = state();
    let gone: Vec<u64> = p.pending.range(from..to).map(|(&a, _)| a).collect();
    for a in gone {
        if let Some(e) = p.pending.remove(&a) {
            add(Q_RELEASED, e.triangles);
        }
    }
    PENDING.store(p.pending.len() as u64, Ordering::Relaxed);
}

/// At the title's Present (`super::audit_present`, `submitted` the streamed triangles the audit
/// counted in the interval): the audit's line of repeats left standing, the probe's line.
pub(super) fn present(submitted: u64) {
    let s = switches();
    if s == 0 {
        return;
    }
    let frame = crate::queue::presented();
    if s & SKIP != 0 {
        let structures = SKIPPED[0].swap(0, Ordering::Relaxed);
        let triangles = SKIPPED[1].swap(0, Ordering::Relaxed);
        if structures != 0 && render_audit() {
            tracing::info!(frame, structures, triangles, "RT audit: repeat rehydrates not built");
        }
    }
    if s & PROBE != 0 {
        probe_present(frame, submitted);
    }
}

fn probe_present(frame: u64, submitted: u64) {
    let (seen, pending) = {
        let mut p = state();
        let mut unnamed = 0;
        p.pending.retain(|_, e| {
            let waits = frame.saturating_sub(e.at) < UNNAMED_AFTER;
            if !waits {
                unnamed += e.triangles;
            }
            waits
        });
        add(Q_UNNAMED, unnamed);
        let seen: [u64; 6] = std::array::from_fn(|i| p.seen[i].len() as u64);
        for s in &mut p.seen {
            s.clear();
        }
        PENDING.store(p.pending.len() as u64, Ordering::Relaxed);
        (seen, p.pending.len() as u64)
    };
    let n: [u64; Q_ALL] = std::array::from_fn(|i| INTERVAL[i].swap(0, Ordering::Relaxed));
    MOST[M_DESCRIPTIONS].fetch_max(n[Q_DESCRIPTIONS], Ordering::Relaxed);
    for (i, s) in seen.iter().enumerate() {
        MOST[M_ON + i].fetch_max(*s, Ordering::Relaxed);
    }
    MOST[M_PENDING].fetch_max(pending, Ordering::Relaxed);
    if n[Q_CALLS] + n[Q_NAMED] + n[Q_MASKED_FIRST] + n[Q_UNNAMED] + n[Q_RELEASED] == 0 {
        return;
    }
    let on = |from: usize| format!("{}/{}/{}", seen[from], seen[from + 1], seen[from + 2]);
    tracing::info!(
        frame,
        submitted,
        calls = n[Q_CALLS],
        descriptions = n[Q_DESCRIPTIONS],
        structures = n[Q_STRUCTURES],
        triangles = n[Q_TRIANGLES],
        same = n[Q_SAME],
        same_triangles = n[Q_SAME_TRIANGLES],
        different = n[Q_DIFFERENT],
        different_triangles = n[Q_DIFFERENT_TRIANGLES],
        other = n[Q_OTHER],
        skipped = n[Q_SKIPPED],
        skipped_triangles = n[Q_SKIPPED_TRIANGLES],
        largest = n[Q_LARGEST],
        over_budget = n[Q_OVER_BUDGET],
        not_piece = n[Q_NOT_PIECE],
        slack = %slack(&n),
        masked_first = n[Q_MASKED_FIRST],
        unnamed = n[Q_UNNAMED],
        released = n[Q_RELEASED],
        named = n[Q_NAMED],
        cross_list = n[Q_CROSS_LIST],
        rehydrate_on = %on(S_REHYDRATE),
        top_calls = n[Q_TOP_CALLS],
        top_on = %on(S_TOP),
        pending,
        "RT probe: stream interval"
    );
}

/// The slack buckets of counts `n` as one field: the triangles first named with a non-zero mask
/// 0, 1, 2-3, 4-15, 16 and more Presents after their rehydrate.
fn slack(n: &[u64; Q_ALL]) -> String {
    let b: Vec<String> = n[Q_SLACK..Q_SLACK + 5].iter().map(u64::to_string).collect();
    b.join("/")
}

/// The probe's totals since the start (counters only: also at the device's removal).
fn totals(when: &str) {
    let t: [u64; Q_ALL] = std::array::from_fn(|i| TOTAL[i].load(Ordering::Relaxed));
    let m = |i: usize| MOST[i].load(Ordering::Relaxed);
    let on = |from: usize| format!("{}/{}/{}", m(M_ON + from), m(M_ON + from + 1), m(M_ON + from + 2));
    tracing::info!(
        calls = t[Q_CALLS],
        descriptions = t[Q_DESCRIPTIONS],
        structures = t[Q_STRUCTURES],
        triangles = t[Q_TRIANGLES],
        same = t[Q_SAME],
        same_triangles = t[Q_SAME_TRIANGLES],
        different = t[Q_DIFFERENT],
        different_triangles = t[Q_DIFFERENT_TRIANGLES],
        other = t[Q_OTHER],
        skipped = t[Q_SKIPPED],
        skipped_triangles = t[Q_SKIPPED_TRIANGLES],
        largest = t[Q_LARGEST],
        over_budget = t[Q_OVER_BUDGET],
        not_piece = t[Q_NOT_PIECE],
        slack = %slack(&t),
        masked_first = t[Q_MASKED_FIRST],
        unnamed = t[Q_UNNAMED],
        released = t[Q_RELEASED],
        named = t[Q_NAMED],
        cross_list = t[Q_CROSS_LIST],
        top_calls = t[Q_TOP_CALLS],
        most_descriptions = m(M_DESCRIPTIONS),
        most_rehydrate_on = %on(S_REHYDRATE),
        most_top_on = %on(S_TOP),
        most_pending = m(M_PENDING),
        "RT probe: stream totals, {when}"
    );
}

/// Rehydrate calls the ring keeps, for the device's removal ([`at_removal`]).
const RING: usize = 8;
/// Calls put in the ring since the start.
static RING_NEXT: AtomicU64 = AtomicU64::new(0);
/// Each call's: the microsecond (`crate::host::now_us`), the title's Presents, its list, its
/// descriptions, those that found a structure standing, the structures asked, the triangles
/// built, the repeats with the same inputs, those left standing.
static RING_CALLS: [[AtomicU64; 9]; RING] = [const { [const { AtomicU64::new(0) }; 9] }; RING];

fn ring(present: u64, list: usize, call: &Call) {
    let k = RING_NEXT.fetch_add(1, Ordering::Relaxed);
    let slot = &RING_CALLS[(k % RING as u64) as usize];
    let values = [
        crate::host::now_us(),
        present,
        list as u64,
        call.descriptions,
        call.standing,
        call.structures,
        call.triangles.saturating_sub(call.skipped_triangles),
        call.same,
        call.skipped,
    ];
    for (cell, v) in slot.iter().zip(values) {
        cell.store(v, Ordering::Relaxed);
    }
}

/// Beside the 60-second summary and at the device's removal (release builds; counters only):
/// the repeat rehydrates left standing since the start (`same`, `triangles`; `standing`: the
/// rehydrates that found any structure at their destination), and the probe's totals.
#[cfg(not(feature = "diagnostics"))]
pub(super) fn summary(when: &str, same: u64, triangles: u64, standing: u64) {
    if skip() {
        tracing::info!(structures = same, triangles, standing, "RT audit: repeat rehydrates not built, {when}");
    }
    if probe() {
        totals(when);
    }
}

/// At the device's removal (release builds; counters only): the last [`RING`] rehydrate calls,
/// the oldest first.
#[cfg(not(feature = "diagnostics"))]
pub(super) fn at_removal() {
    if !probe() {
        return;
    }
    let n = RING_NEXT.load(Ordering::Relaxed);
    if n == 0 {
        return;
    }
    let calls: Vec<String> = (n.saturating_sub(RING as u64)..n)
        .map(|k| {
            let v: [u64; 9] = std::array::from_fn(|i| RING_CALLS[(k % RING as u64) as usize][i].load(Ordering::Relaxed));
            format!(
                "at {}.{:06} s present {} list {:#x}: descriptions {}, over a standing structure {}, structures {}, \
                 triangles built {}, same inputs {}, left standing {}",
                v[0] / 1_000_000,
                v[0] % 1_000_000,
                v[1],
                v[2],
                v[3],
                v[4],
                v[5],
                v[6],
                v[7],
                v[8]
            )
        })
        .collect();
    tracing::info!("RT probe: the last {} rehydrate calls, at the device's removal: {}", calls.len(), calls.join("; "));
}

/// The diagnostics report's lines (counts `same` and `triangles` over its `frames`): the repeat
/// rehydrates left standing with their bytes' check, and the probe's totals.
#[cfg(feature = "diagnostics")]
pub(super) fn report(frames: f64, same: u64, triangles: u64) {
    if skip() {
        let [equal, differ, unread] = SKIP_BYTES.each_ref().map(|c| c.load(Ordering::Relaxed));
        tracing::debug!(
            "  host ray tracing, repeat rehydrates left standing (VICITY_RT_REHYDRATE_SKIP) per frame: {:.2} ({:.0} \
             triangles); their inputs' bytes against their structure's build, since the start: the same {equal}, \
             different {differ} (must be 0; built), not read {unread}",
            same as f64 / frames,
            triangles as f64 / frames,
        );
    }
    if probe() {
        totals("since the start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rt::Source;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn source(vertices_at: u64, indices_at: u64) -> Source {
        Source {
            vertices_at,
            indices_at,
            transform_at: 0,
            stride: 12,
            vertex_format: 6,
            index_format: 57,
            swap: false,
            vertices: 300,
            indices: 900,
        }
    }

    fn desc(s: &Source, flags: i32) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags),
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: if s.index_format == 0 { DXGI_FORMAT_UNKNOWN } else { DXGI_FORMAT_R16_UINT },
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: s.indices,
                    VertexCount: s.vertices,
                    IndexBuffer: if s.index_format == 0 { 0 } else { 0x2_0000 },
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: 0x1_0000,
                        StrideInBytes: s.stride,
                    },
                },
            },
        }
    }

    /// A rehydrate's job at `dest` of `sources` (opaque geometries), with `transforms`.
    fn job(flags: u32, sources: &[Source], transforms: &[(usize, u64, [u32; 12])]) -> Job {
        let mut job = Job::new(0x7000_0000, false, flags, sources.len() as u32);
        for s in sources {
            job.geometries.push(desc(s, 1));
            job.sources.push(*s);
        }
        job.transforms = transforms.to_vec();
        job
    }

    const T: [u32; 12] = [1, 0, 0, 5, 0, 1, 0, 6, 0, 0, 1, 7];

    /// Two geometries, the second with a transform, with their copies' numbers (two ranges each).
    fn usual(flags: u32) -> (Job, Vec<u64>) {
        let sources = [source(0x10_0000, 0x10_8000), source(0x20_0000, 0x20_8000)];
        (job(flags, &sources, &[(1, 0x9000, T)]), vec![3, 3, 4, 4])
    }

    fn title_memory(_: u64) -> Option<u64> {
        Some(0)
    }

    fn print(job: &Job, copies: &[u64]) -> Print {
        print_with(job, copies, title_memory).expect("a print")
    }

    fn standing(print: &Print) -> Stands<'_> {
        Stands { rehydrated: true, top: false, print: Some(print) }
    }

    #[test]
    fn repeat_rehydrate_with_the_same_inputs_is_not_built_again() {
        let (first, copies) = usual(0x4);
        let built = print(&first, &copies);
        // The same call again, also with PERFORM_UPDATE (a rehydrate is a full build).
        for flags in [0x4, 0x4 | PERFORM_UPDATE] {
            let (again, copies) = usual(flags);
            let asked = print(&again, &copies);
            assert_eq!(asked, built);
            let r = repeat(Some(standing(&built)), Some(&asked));
            assert_eq!(r, Repeat::Same);
            assert!(left_standing(r, true));
            // The switch off: built as before.
            assert!(!left_standing(r, false));
        }
        // Pieces of streamed memory: the same makings.
        let serials = |at: u64| Some(at >> 12);
        let a = print_with(&first, &copies, serials).expect("a print");
        let b = print_with(&usual(0x4).0, &copies, serials).expect("a print");
        assert_eq!(repeat(Some(standing(&a)), Some(&b)), Repeat::Same);
        assert!(b.pieces_only());
        // The triangles it does not build: what its build would have counted.
        assert_eq!(triangles(&first), 600);
    }

    #[test]
    fn a_changed_input_is_built() {
        let (job0, copies) = usual(0x4);
        let built = print(&job0, &copies);
        let changed = |f: &dyn Fn(&mut Job, &mut Vec<u64>)| {
            let (mut job, mut copies) = usual(0x4);
            f(&mut job, &mut copies);
            print(&job, &copies)
        };
        let variants: Vec<(&str, Print)> = vec![
            ("vertex count", changed(&|j, _| j.sources[0].vertices = 301)),
            ("index count", changed(&|j, _| j.sources[1].indices = 903)),
            ("vertex address", changed(&|j, _| j.sources[0].vertices_at += 0x100)),
            ("index address", changed(&|j, _| j.sources[1].indices_at += 0x100)),
            ("stride", changed(&|j, _| j.sources[0].stride = 16)),
            ("vertex format", changed(&|j, _| j.sources[0].vertex_format = 10)),
            ("index format", changed(&|j, _| j.sources[0].index_format = 53)),
            ("corner swap", changed(&|j, _| j.sources[0].swap = true)),
            ("transform bytes", changed(&|j, _| j.transforms[0].2[3] = 9)),
            ("transform on another geometry", changed(&|j, _| j.transforms[0].0 = 0)),
            ("no transform", changed(&|j, _| j.transforms.clear())),
            ("build flags", changed(&|j, _| j.flags = 0x4 | 0x2)),
            ("geometry flags", changed(&|j, _| j.geometries[1].Flags = D3D12_RAYTRACING_GEOMETRY_FLAGS(0))),
            ("copy id", changed(&|_, c| c[2] = 5)),
        ];
        for (what, asked) in &variants {
            assert_ne!(asked, &built, "{what}");
            let r = repeat(Some(standing(&built)), Some(asked));
            assert_eq!(r, Repeat::Different, "{what}");
            assert!(!left_standing(r, true), "{what}");
        }
        // A geometry fewer.
        let fewer = job(0x4, &[source(0x10_0000, 0x10_8000)], &[]);
        let asked = print(&fewer, &[3, 3]);
        assert!(!left_standing(repeat(Some(standing(&built)), Some(&asked)), true));
        // Another making of a piece at the same address.
        let a = print_with(&job0, &copies, |_| Some(7)).expect("a print");
        let b = print_with(&job0, &copies, |at| Some(if at == 0x20_0000 { 8 } else { 7 })).expect("a print");
        assert_eq!(repeat(Some(standing(&a)), Some(&b)), Repeat::Different);
        // The transform's address alone is not an input: the title writes it in each record.
        let moved = changed(&|j, _| j.transforms[0].1 = 0xA000);
        assert_eq!(repeat(Some(standing(&built)), Some(&moved)), Repeat::Same);
        // An input in title memory (no making) cannot tell a change: built.
        assert!(!built.pieces_only());
        let one = print_with(&job0, &copies, |at| Some(if at == 0x20_8000 { 0 } else { 1 })).expect("a print");
        assert!(!one.pieces_only());
        // A geometry without indices needs no making for them.
        let mut plain = source(0x10_0000, 0);
        plain.index_format = 0;
        assert!(print_with(&job(0x4, &[plain], &[]), &[3], |_| Some(1)).expect("a print").pieces_only());
    }

    #[test]
    fn a_structure_made_by_a_build_or_a_copy_is_never_skipped() {
        let (job0, copies) = usual(0x4);
        let asked = print(&job0, &copies);
        // A build's or a copy's lies in the title's structure memory (no slab range) and has no
        // print; even one with an equal print is not left standing.
        for print in [None, Some(&asked)] {
            let r = repeat(Some(Stands { rehydrated: false, top: false, print }), Some(&asked));
            assert_eq!(r, Repeat::Other);
            assert!(!left_standing(r, true));
        }
        // A top level there.
        let r = repeat(Some(Stands { rehydrated: true, top: true, print: Some(&asked) }), Some(&asked));
        assert!(!left_standing(r, true));
        // A rehydrate's built while the switches were off, or a rehydrate with no print.
        assert!(!left_standing(repeat(Some(Stands { rehydrated: true, top: false, print: None }), Some(&asked)), true));
        assert!(!left_standing(repeat(Some(standing(&asked)), None), true));
        // Nothing there.
        assert_eq!(repeat(None, Some(&asked)), Repeat::New);
        assert!(!left_standing(Repeat::New, true));
    }

    #[test]
    fn a_print_is_none_where_it_cannot_tell() {
        let (job0, copies) = usual(0x4);
        // An input without its copy, or a copy too many.
        assert!(print_with(&job0, &copies[..3], title_memory).is_none());
        assert!(print_with(&job0, &[3, 3, 4, 4, 4], title_memory).is_none());
        // A piece's address with no live piece.
        assert!(print_with(&job0, &copies, |at| (at != 0x10_8000).then_some(1)).is_none());
        // A top level.
        let mut top = job(0x4, &[], &[]);
        top.top = true;
        assert!(print_with(&top, &[], title_memory).is_none());
        // More geometries than the host builds.
        let mut many = usual(0x4).0;
        many.count = super::super::MOST_GEOMETRIES + 1;
        assert!(print_with(&many, &copies, title_memory).is_none());
        // A geometry without indices has one copy.
        let mut plain = source(0x10_0000, 0);
        plain.index_format = 0;
        assert!(print_with(&job(0x4, &[plain], &[]), &[3], title_memory).is_some());
        assert_eq!(triangles(&job(0x4, &[plain], &[])), 100);
    }

    /// A 64-byte instance description naming `at` with `mask`.
    fn instance(at: u64, mask: u8) -> [u8; 64] {
        let mut d = [0u8; 64];
        // (an instance ID in the low 24 bits beside the mask, as the title writes it)
        d[48..51].copy_from_slice(&[0x12, 0x34, 0x56]);
        d[51] = mask;
        d[56..64].copy_from_slice(&at.to_le_bytes());
        d
    }

    #[test]
    fn scan_reads_the_mask_and_address_as_the_instance_pass() {
        let pending = [0x100, 0x200, 0x300, 0x400];
        let descs: Vec<u8> = [
            instance(0x100, 0xFF),
            instance(0x200, 0),
            instance(0x300, 0),
            instance(0x300, 0x01),
            instance(0x100, 0x80),
            instance(0, 0xFF),
            instance(0x500, 0xFF),
            instance(0x200, 0),
        ]
        .concat();
        let (demanded, masked) = scan(&descs, &pending);
        // Named with a non-zero mask, once each; with mask 0 only, once; address 0 and
        // structures not waiting ignored.
        assert_eq!(demanded, [0x100, 0x300]);
        assert_eq!(masked, [0x200]);
        assert_eq!(scan(&descs, &[]), (vec![], vec![]));
        // A part of a description is not one.
        assert_eq!(scan(&instance(0x100, 1)[..63], &pending), (vec![], vec![]));
    }

    #[test]
    fn slack_buckets() {
        let b: Vec<usize> = [0, 1, 2, 3, 4, 15, 16, 600].into_iter().map(bucket).collect();
        assert_eq!(b, [0, 1, 2, 2, 3, 3, 4, 4]);
    }
}
