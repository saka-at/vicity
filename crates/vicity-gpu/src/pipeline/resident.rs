//! A cached blob still needs a driver call on first use. Keep the graphics
//! pipelines we expect to draw with alive from the menu, within a RAM-dependent
//! limit. These are hints, never descriptions: they can match only an actual
//! creation (including a quad variant). Normal shader translation, blob
//! validation, crash workarounds and the queue's duplicate checks still apply.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::blobs;

const FILE: &str = "resident-graphics-v1.txt";
const MAX: usize = 8192;
// This list is the intersection of two runs and has no ordering by first
// use. Local observations take precedence. Unmatched and compute keys
// never cause any graphics work to be queued.
const SEED: &str = include_str!("../../../vicity-game/src/early_pipelines/b99f876b74d4a77f.txt");

struct Plan {
    cap: usize,
    /// Only actual local graphics requests and known fade pairs reserve a slot.
    keys: HashSet<String>,
    /// A bundled key may be a compute pipeline or have no recipe. Let an
    /// eligible graphics job claim one of the free slots as it starts.
    seed: HashSet<&'static str>,
    spare: AtomicUsize,
    seeded: AtomicUsize,
    predicted: AtomicUsize,
    /// Optional reserve for unlisted title creations after the menu.
    /// These slots come from spare and never displace a learned key.
    late_free: AtomicUsize,
    late_kept: AtomicUsize,
    previous: Vec<String>,
    loaded: AtomicUsize,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    keys: Vec<String>,
    /// Indices into keys. Only the cache writer sorts or copies the strings.
    costly: Vec<(bool, Duration, usize)>,
    ready: usize,
    waited_ms: usize,
    pending: usize,
    misses: [usize; 3],
    dirty: bool,
}

/// Observations at first request. A recipe that was only created by the
/// title may appear in the replay later, so this is a point-in-time count.
#[derive(Clone, Copy, Debug)]
pub(super) enum Miss {
    /// Previously prepared then released (or already present on disk).
    Warmed,
    /// A replay recipe was available but the host pipeline was not ready.
    Listed,
    /// No complete replay recipe had been seen for this key yet.
    Unlisted,
}

impl Seen {
    fn note(&mut self, key: &str, wait: Option<Duration>, pending: bool, cause: Miss) {
        if self.keys.len() >= MAX {
            return;
        }
        let index = self.keys.len();
        self.keys.push(key.to_owned());
        match wait {
            None => self.ready += 1,
            Some(wait) => {
                self.misses[cause as usize] += 1;
                let slow = wait >= Duration::from_millis(1);
                self.waited_ms += usize::from(slow);
                self.pending += usize::from(pending);
                if slow || pending {
                    self.costly.push((pending, wait, index));
                }
            }
        }
        self.dirty = true;
    }
}

static PLAN: OnceLock<Plan> = OnceLock::new();

/// Kept graphics pipelines for a PC of 30 GiB or more (a 31-32 GB one, or a
/// larger one short of the 16 GiB free that keeps them all) with 12 GiB free
/// at the start.
///
/// The learned list of such a PC outgrows 4096 in long play (a player's
/// 23-minute session: 4224 learned, the kept set full, and bursts of
/// 5-72 ms first uses of known pipelines left out, mostly at menu
/// openings). A kept pipeline costs about 0.1 MB of process memory (same
/// scenario and settings, last menu second before the world, builds with
/// no kept set against 973-2315 kept: +48 to +314 MB, 2026-12-12 gate
/// runs); at the 0.2 MB planned for, 6144 is 1.2 GB, 0.4 GB over 4096,
/// against the 12 GiB asked to be free at the start.
const ROOMY_30_GIB: usize = 6144;

fn limit(total_gib: Option<u64>, available: Option<u64>, setting: Option<&str>) -> usize {
    // Leave room for the title and the workers compiling alongside it.
    let cap = match (total_gib, available.map(|n| n >> 30)) {
        (Some(47..), Some(16..)) => MAX,
        (Some(30..), Some(12..)) => ROOMY_30_GIB,
        (Some(30..), Some(10..)) => 4096,
        (Some(23..), Some(8..)) => 2048,
        _ => 0,
    };
    setting
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(cap)
        .min(cap)
}

fn valid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn merge<'a>(keys: impl Iterator<Item = &'a str>, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    keys.filter(|k| seen.insert(*k))
        .take(limit)
        .map(str::to_owned)
        .collect()
}

pub(super) fn read(dir: &Path) -> Vec<String> {
    let Ok(file) = fs::File::open(dir.join(FILE)) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file
        .take((MAX * 33 + 66) as u64)
        .read_to_string(&mut text)
        .is_err()
    {
        return Vec::new();
    }
    let Some((digest, body)) = text.split_once('\n') else {
        return Vec::new();
    };
    if body.len() > MAX * 33
        || digest != blake3::hash(body.as_bytes()).to_hex().as_str()
        || !body.lines().all(valid)
    {
        return Vec::new();
    }
    body.lines().map(str::to_owned).collect()
}

fn write(dir: &Path, keys: &[String]) -> io::Result<()> {
    let body = keys.join("\n");
    let digest = blake3::hash(body.as_bytes()).to_hex();
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    fs::create_dir_all(dir)?;
    fs::write(&tmp, format!("{digest}\n{body}"))?;
    fs::rename(tmp, dir.join(FILE))
}

/// The older mask list also records *actual draws*. Recover those exact
/// variants and their ordinary counterparts even on the first launch after
/// upgrading. Prefer pairs that complete a recent observation, then other
/// known pairs. A full history takes no extra work. Bundled keys get a
/// separate pass in `admit`, after filtering for usable graphics jobs.
fn candidates(previous: &[String], quads: &HashSet<String>, cap: usize) -> HashSet<String> {
    let mut keys: HashSet<_> = previous.iter().take(cap).cloned().collect();
    if keys.len() == cap {
        return keys;
    }
    let mut bases: Vec<_> = quads.iter().filter(|k| valid(k)).collect();
    bases.sort_unstable();
    let mut older = Vec::new();
    for base in bases {
        let variant = super::make::quad_key(base);
        match (keys.contains(base), keys.contains(&variant)) {
            (true, false) => { keys.insert(variant); }
            (false, true) => { keys.insert(base.clone()); }
            (false, false) => older.push((variant, base)),
            _ => {}
        }
        if keys.len() == cap {
            return keys;
        }
    }
    let pairs = older.iter().flat_map(|(quad, base)| [quad.as_str(), base.as_str()]);
    for key in pairs {
        keys.insert(key.to_owned());
        if keys.len() == cap {
            break;
        }
    }
    keys
}

/// Run once before starting workers for the game. The offline precompiler
/// has no draws and should keep making only the blobs.
pub(crate) fn begin(total_gib: Option<u64>, quads: &HashSet<String>) {
    let Some(dir) = blobs::dir() else { return };
    let available = crate::host::available_physical_ram();
    let setting = std::env::var("VICITY_PRELOAD_GRAPHICS").ok();
    let cap = limit(total_gib, available, setting.as_deref());
    if cap == 0 {
        tracing::info!(
            "pipelines: no extra graphics pipelines held (RAM limit or VICITY_PRELOAD_GRAPHICS=0)"
        );
        return;
    }
    let previous = read(dir);
    let mut plan = Plan::new(previous, quads, cap);
    // Disabled by default. A/B by retaining up to 16 newly created
    // graphics pipelines on the same recorded route, at the same cap.
    if let Some(n) = std::env::var("VICITY_PRELOAD_LATE")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        plan.reserve_late(n);
    }
    tracing::info!(
        cap,
        late_reserved = plan.late_free.load(Relaxed),
        learned = plan.previous.len(),
        known_masked_draws = quads.len(),
        candidates = plan.keys.len(),
        spare = plan.spare.load(Relaxed),
        "pipelines: keeping matching graphics pipelines ready for first use (VICITY_PRELOAD_GRAPHICS)"
    );
    let _ = PLAN.set(plan);
}

/// A reason to retain the host object for an existing graphics job. This
/// never creates an extra queue entry. A warm blob still needs a driver call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Admission {
    Local,
    Bundled,
    Fade,
    Late,
}

impl Plan {
    fn new(previous: Vec<String>, quads: &HashSet<String>, cap: usize) -> Self {
        let keys = candidates(&previous, quads, cap);
        Self {
            cap,
            spare: AtomicUsize::new(cap - keys.len()),
            keys,
            seed: SEED.lines().filter(|s| valid(s)).collect(),
            seeded: AtomicUsize::new(0),
            predicted: AtomicUsize::new(0),
            late_free: AtomicUsize::new(0),
            late_kept: AtomicUsize::new(0),
            previous,
            loaded: AtomicUsize::new(0),
            seen: Mutex::default(),
        }
    }

    /// Before publishing the plan. No history on a cold launch, so no
    /// reliable way to distinguish streaming from the first bulk load.
    fn reserve_late(&mut self, n: usize) {
        if self.previous.is_empty() {
            return;
        }
        let spare = self.spare.get_mut();
        let reserve = n.min(64).min(*spare);
        *spare -= reserve;
        *self.late_free.get_mut() += reserve;
    }

    fn admit_late(&self) -> Option<Admission> {
        self.late_free
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
            .ok()
            .map(|_| Admission::Late)
    }

    /// Called once per unasked job by its owning worker. Compute, excluded
    /// and quarantined jobs have already been filtered by the caller.
    fn admit(&self, key: &str, base: Option<&str>) -> Option<Admission> {
        if self.keys.contains(key) {
            return Some(Admission::Local);
        }
        if self.spare.load(Relaxed) == 0 {
            return None;
        }
        // A predicted fade is an existing masked job for a target set the
        // title actually fades, whose ordinary material was used locally.
        let kind = if self.seed.contains(key) {
            Admission::Bundled
        } else if base.is_some_and(|k| self.keys.contains(k)) {
            Admission::Fade
        } else {
            return None;
        };
        self.spare
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
            .ok()
            .map(|_| kind)
    }

    fn finish(&self, kind: Admission, loaded: bool) {
        if !loaded {
            // Unusable variants and failed builds free a slot for another
            // compatible job. The failed key keeps its usual cached answer.
            let pool = if kind == Admission::Late { &self.late_free } else { &self.spare };
            pool.fetch_add(1, Relaxed);
            return;
        }
        self.loaded.fetch_add(1, Relaxed);
        let added = match kind {
            Admission::Local => return,
            Admission::Bundled => &self.seeded,
            Admission::Fade => &self.predicted,
            Admission::Late => &self.late_kept,
        };
        added.fetch_add(1, Relaxed);
    }
}

/// A skipped host job has a final negative answer, so it cannot need
/// the slot reserved for its local history on this run.
pub(super) fn skipped(key: &str) {
    if let Some(plan) = PLAN.get()
        && plan.keys.contains(key)
    {
        plan.finish(Admission::Local, false);
    }
}

pub(super) fn admit(key: &str, base: Option<&str>) -> Option<Admission> {
    PLAN.get()?.admit(key, base)
}

pub(super) fn admit_late() -> Option<Admission> {
    PLAN.get()?.admit_late()
}

pub(super) fn finish(kind: Admission, loaded: bool) {
    if let Some(plan) = PLAN.get() {
        plan.finish(kind, loaded);
    }
}

/// Only the winner of the first-request CAS records this key. Include
/// late pipelines which ran out of budget as well as successful draws.
pub(super) fn note(key: &str, wait: Option<Duration>, pending: bool, cause: Miss) {
    let Some(plan) = PLAN.get() else { return };
    let mut seen = plan.seen.lock().unwrap_or_else(|e| e.into_inner());
    seen.note(key, wait, pending, cause);
}

/// Keep the v1 format and its complete recent history. Move late draws and
/// long waits to the front for the next start. Bound the promotion so a
/// cold first run does not displace most of the opening scene. Ties keep
/// the original order of first use. All sorting happens on the writer.
fn ranked(
    keys: &[String],
    mut costly: Vec<(bool, Duration, usize)>,
    previous: &[String],
    budget: usize,
) -> Vec<String> {
    costly.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let promote = costly.into_iter().take(budget).map(|(_, _, i)| keys[i].as_str());
    merge(promote.chain(keys.iter().chain(previous).map(String::as_str)), MAX)
}

/// Sampled by the detailed HUD, never block the render workers for it.
pub(super) fn coverage() -> Option<(usize, usize)> {
    let seen = PLAN.get()?.seen.try_lock().ok()?;
    (!seen.keys.is_empty()).then_some((seen.ready, seen.keys.len()))
}

pub(crate) fn waiting() -> bool {
    PLAN.get()
        .is_some_and(|p| p.seen.lock().unwrap_or_else(|e| e.into_inner()).dirty)
}

/// On the existing cache writer and at shutdown. Never touch the disk
/// while a title thread might be blocked on the observations lock.
pub(crate) fn save() {
    static WRITER: Mutex<()> = Mutex::new(());
    let (Some(plan), Some(dir)) = (PLAN.get(), blobs::dir()) else {
        return;
    };
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let (keys, costly, ready, waits, pending, misses) = {
        let mut seen = plan.seen.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::take(&mut seen.dirty) {
            return;
        }
        (seen.keys.clone(), seen.costly.clone(), seen.ready, seen.waited_ms, seen.pending, seen.misses)
    };
    let next = ranked(&keys, costly, &plan.previous, plan.cap.div_ceil(8));
    tracing::info!(
        loaded = plan.loaded.load(Relaxed),
        asked = keys.len(),
        ready,
        waits_over_1ms = waits,
        pending,
        learned = next.len(),
        bundled = plan.seeded.load(Relaxed),
        predicted_fades = plan.predicted.load(Relaxed),
        free_slots = plan.spare.load(Relaxed),
        late_warmed = misses[Miss::Warmed as usize],
        late_listed = misses[Miss::Listed as usize],
        late_unlisted = misses[Miss::Unlisted as usize],
        fresh_kept = plan.late_kept.load(Relaxed),
        fresh_free = plan.late_free.load(Relaxed),
        "pipelines: graphics first uses since startup"
    );
    if let Err(error) = write(dir, &next) {
        plan.seen.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
        tracing::warn!(%error, "pipelines: could not save graphics first uses");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_reserve_is_optional_and_bounded_by_unused_capacity() {
        let local = "b".repeat(32);
        let mut cold = Plan::new(Vec::new(), &HashSet::new(), 128);
        cold.reserve_late(16);
        assert_eq!(cold.admit_late(), None);
        let mut plan = Plan::new(vec![local.clone()], &HashSet::new(), 2);
        assert_eq!(plan.admit_late(), None);
        plan.reserve_late(16);
        assert_eq!(plan.admit(&local, None), Some(Admission::Local));
        assert_eq!(plan.admit("unknown", Some(&local)), None);
        assert_eq!(plan.admit_late(), Some(Admission::Late));
        assert_eq!(plan.admit_late(), None);
        plan.finish(Admission::Late, false);
        assert_eq!(plan.spare.load(Relaxed), 0);
        assert_eq!(plan.admit_late(), Some(Admission::Late));
        plan.finish(Admission::Late, true);
        plan.finish(Admission::Local, true);
        assert_eq!(plan.late_kept.load(Relaxed), 1);
        assert_eq!(plan.loaded.load(Relaxed), plan.cap);
        let mut big = Plan::new(vec![local], &HashSet::new(), 128);
        big.reserve_late(usize::MAX);
        assert_eq!(big.late_free.load(Relaxed), 64);
        assert_eq!(big.spare.load(Relaxed), 63);
    }

    #[test]
    fn usable_graphics_claim_only_spare_slots() {
        let local = "b".repeat(32);
        let plan = Plan::new(vec![local.clone()], &HashSet::new(), 2);
        let mut seeds = SEED.lines().filter(|s| valid(s));
        // A missing recipe or compute-only seed never calls admit.
        let _unusable = seeds.next().unwrap();
        let usable = seeds.next().unwrap();
        let masked = super::super::make::quad_key(&local);
        assert_eq!(plan.admit("unknown", None), None);
        assert_eq!(plan.admit(&masked, Some("other")), None);
        assert_eq!(plan.admit(usable, None), Some(Admission::Bundled));
        assert_eq!(plan.admit(&masked, Some(&local)), None);
        // A failed driver creation lets another job use its slot.
        plan.finish(Admission::Bundled, false);
        assert_eq!(plan.admit(&masked, Some(&local)), Some(Admission::Fade));
        plan.finish(Admission::Fade, true);
        assert_eq!(plan.admit(&local, None), Some(Admission::Local));
        plan.finish(Admission::Local, true);
        assert_eq!(plan.loaded.load(Relaxed), 2);
        assert_eq!(plan.predicted.load(Relaxed), 1);
        assert_eq!(plan.seeded.load(Relaxed), 0);
        assert_eq!(plan.spare.load(Relaxed), 0);
    }

    #[test]
    fn concurrent_replay_never_spends_a_reserved_slot() {
        let plan = Plan::new(vec!["a".repeat(32)], &HashSet::new(), 18);
        let hints: Vec<_> = plan.seed.iter().copied().take(128).collect();
        std::thread::scope(|scope| {
            for group in hints.chunks(16) {
                let plan = &plan;
                scope.spawn(move || {
                    for key in group {
                        if let Some(kind) = plan.admit(key, None) {
                            plan.finish(kind, true);
                        }
                    }
                });
            }
        });
        assert_eq!(plan.spare.load(Relaxed), 0);
        assert_eq!(plan.loaded.load(Relaxed), 17);
        assert_eq!(plan.seeded.load(Relaxed), 17);
        assert_eq!(plan.admit(&"a".repeat(32), None), Some(Admission::Local));
    }

    #[test]
    fn missed_draws_then_longest_waits_have_bounded_priority() {
        let mut seen = Seen::default();
        seen.note("opening", None, false, Miss::Unlisted);
        seen.note("brief", Some(Duration::from_micros(990)), false, Miss::Warmed);
        seen.note("wait", Some(Duration::from_millis(1)), false, Miss::Listed);
        seen.note("long", Some(Duration::from_millis(9)), false, Miss::Warmed);
        seen.note("lost", Some(Duration::ZERO), true, Miss::Unlisted);
        assert_eq!(seen.ready, 1);
        assert_eq!(seen.waited_ms, 2);
        assert_eq!(seen.pending, 1);
        assert_eq!(seen.misses, [2, 1, 1]);
        let previous = ["long".to_owned(), "older".to_owned()];
        assert_eq!(
            ranked(&seen.keys, seen.costly, &previous, 2),
            ["lost", "long", "opening", "brief", "wait", "older"]
        );
    }

    #[test]
    fn graphics_residency_is_capped_by_available_and_total_ram() {
        assert_eq!(limit(None, Some(12 << 30), None), 0);
        assert_eq!(limit(Some(31), None, Some("1024")), 0);
        assert_eq!(limit(Some(31), Some(6 << 30), None), 0);
        // A 31-32 GB PC keeps a whole learned list (4,200-6,000) with 12 GiB free at the start, and so does a
        // larger one with 12-15 GiB free.
        assert_eq!(limit(Some(31), Some(12 << 30), None), ROOMY_30_GIB);
        assert_eq!(limit(Some(30), Some(17 << 30), Some("999999")), ROOMY_30_GIB);
        assert_eq!(limit(Some(31), Some(12 << 30), Some("4096")), 4096);
        // Less free than that: the former tier.
        assert_eq!(limit(Some(31), Some((12 << 30) - 1), None), 4096);
        assert_eq!(limit(Some(31), Some(10 << 30), None), 4096);
        assert_eq!(limit(Some(31), Some(9 << 30), None), 2048);
        assert_eq!(limit(Some(29), Some(20 << 30), None), 2048);
        assert_eq!(limit(Some(47), Some(15 << 30), None), ROOMY_30_GIB);
        assert_eq!(limit(Some(63), Some(20 << 30), None), MAX);
        assert_eq!(limit(Some(63), Some(20 << 30), Some("0")), 0);
        const { assert!(ROOMY_30_GIB <= MAX) };
    }

    #[test]
    fn first_uses_precede_previous_runs_and_seed_is_well_formed() {
        let keys = merge(["a", "b", "b", "c", "a", "d"].into_iter(), 3);
        assert_eq!(keys, ["a", "b", "c"]);
        let seed = SEED.lines().filter(|s| valid(s)).collect::<HashSet<_>>();
        assert_eq!(seed.len(), 1970);
    }

    #[test]
    fn learned_graphics_then_known_pairs_within_cap() {
        let base = "b".repeat(32);
        let masked = super::super::make::quad_key(&base);
        let older = "a".repeat(32);
        let quads = HashSet::from([older.clone(), base.clone(), "bad".into()]);
        let previous = vec![base.clone()];
        assert!(candidates(&previous, &quads, 0).is_empty());
        assert_eq!(candidates(&previous, &quads, 1), HashSet::from([base.clone()]));
        let expected = HashSet::from([base.clone(), masked.clone()]);
        assert_eq!(candidates(&previous, &quads, 2), expected);
        assert_eq!(candidates(&[masked], &quads, 2), expected);
        assert!(candidates(&previous, &quads, 3).contains(&super::super::make::quad_key(&older)));
        assert!(candidates(&previous, &quads, 4).contains(&older));
        assert!(!candidates(&[], &quads, MAX).contains("bad"));
    }

    #[test]
    fn ignores_partial_and_corrupted_lists() {
        let dir = std::env::temp_dir().join(format!("vicity-graphics-{}", std::process::id()));
        let file = dir.join(FILE);
        write(&dir, &["a".repeat(32)]).unwrap();
        let keys = vec!["a".repeat(32), "b".repeat(32)];
        write(&dir, &keys).unwrap();
        assert_eq!(read(&dir), keys);
        let mut bytes = fs::read(&file).unwrap();
        bytes.pop();
        fs::write(&file, &bytes).unwrap();
        assert!(read(&dir).is_empty());
        write(&dir, &["x".repeat(32)]).unwrap();
        assert!(read(&dir).is_empty());
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
