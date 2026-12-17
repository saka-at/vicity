//! A cached blob still needs a driver call on first use. Keep the graphics
//! pipelines we expect to draw with alive from the menu, within a RAM-dependent
//! limit. These are hints, never descriptions: they can match only an actual
//! creation (including a quad variant). Normal shader translation, blob
//! validation, crash workarounds and the queue's duplicate checks still apply.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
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
    has_previous: bool,
    loaded: AtomicUsize,
}

// Only the first-request CAS winner for a shared key gets a ticket. Keep
// a separate tail for costly requests so even an entirely slow opening
// cannot spend it. No reader waits on a slot that is still being filled.
const TAIL: usize = MAX / 8;

#[derive(Clone, Copy)]
struct Sample {
    key: [u8; 32],
    wait: Duration,
    pending: bool,
}

struct Learning {
    previous: Vec<String>,
    budget: usize,
    slots: Box<[OnceLock<Sample>]>,
    total: AtomicUsize,
    late: AtomicUsize,
    omitted: AtomicUsize,
    ready: AtomicUsize,
    waited_ms: AtomicUsize,
    pending: AtomicUsize,
    misses: [AtomicUsize; 3],
    dirty: AtomicBool,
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

impl Learning {
    fn new(previous: Vec<String>, cap: usize) -> Self {
        Self {
            previous,
            // No live slots at zero. Still rotate at most one eighth
            // of the on-disk list for the next preferred queue.
            budget: if cap == 0 { TAIL } else { cap.div_ceil(8) },
            slots: (0..MAX + TAIL).map(|_| OnceLock::new()).collect(),
            total: AtomicUsize::new(0),
            late: AtomicUsize::new(0),
            omitted: AtomicUsize::new(0),
            ready: AtomicUsize::new(0),
            waited_ms: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            misses: Default::default(),
            dirty: AtomicBool::new(false),
        }
    }

    fn note(&self, key: &str, wait: Option<Duration>, pending: bool, cause: Miss) {
        let ticket = self.total.fetch_add(1, Relaxed);
        if wait.is_some() {
            self.misses[cause as usize].fetch_add(1, Relaxed);
        } else {
            self.ready.fetch_add(1, Relaxed);
        }
        let wait = wait.unwrap_or_default();
        let slow = wait >= Duration::from_millis(1);
        if slow {
            self.waited_ms.fetch_add(1, Relaxed);
        }
        if pending {
            self.pending.fetch_add(1, Relaxed);
        }
        let slot = if ticket < MAX {
            Some(&self.slots[ticket])
        } else if slow || pending {
            self.slots[MAX..].get(self.late.fetch_add(1, Relaxed))
        } else {
            None
        };
        if let Some(slot) = slot && let Ok(key) = key.as_bytes().try_into() {
            // Exactly one producer per slot. The writer only uses get().
            let _ = slot.set(Sample { key, wait, pending });
        } else {
            self.omitted.fetch_add(1, Relaxed);
        }
        self.dirty.store(true, Release);
    }
}

static LEARNING: OnceLock<Learning> = OnceLock::new();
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
    let previous = read(dir);
    let plan = live_plan(&previous, quads, cap);
    let learned = previous.len();
    let _ = LEARNING.set(Learning::new(previous, cap));
    let Some(mut plan) = plan else {
        tracing::info!(
            "pipelines: no extra graphics pipelines held (RAM limit or VICITY_PRELOAD_GRAPHICS=0)"
        );
        return;
    };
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
        learned,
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

fn live_plan(previous: &[String], quads: &HashSet<String>, cap: usize) -> Option<Plan> {
    (cap != 0).then(|| Plan::new(previous, quads, cap))
}

impl Plan {
    fn new(previous: &[String], quads: &HashSet<String>, cap: usize) -> Self {
        let keys = candidates(previous, quads, cap);
        Self {
            spare: AtomicUsize::new(cap - keys.len()),
            keys,
            seed: SEED.lines().filter(|s| valid(s)).collect(),
            seeded: AtomicUsize::new(0),
            predicted: AtomicUsize::new(0),
            late_free: AtomicUsize::new(0),
            late_kept: AtomicUsize::new(0),
            has_previous: !previous.is_empty(),
            loaded: AtomicUsize::new(0),
        }
    }

    /// Before publishing the plan. No history on a cold launch, so no
    /// reliable way to distinguish streaming from the first bulk load.
    fn reserve_late(&mut self, n: usize) {
        if !self.has_previous {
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
    if let Some(learning) = LEARNING.get() {
        learning.note(key, wait, pending, cause);
    }
}

/// A pending request can still end in a final negative answer.
pub(super) fn changed() {
    if let Some(learning) = LEARNING.get() {
        learning.dirty.store(true, Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reject {
    Recipe,
    Container,
    Variant,
    Quarantine,
    Excluded,
}

#[derive(Default)]
struct Ranked {
    keys: Vec<String>,
    sampled: usize,
    late_overflow: usize,
    duplicates: usize,
    rejected: [usize; 5],
    promoted: usize,
    over_budget: usize,
}

impl Learning {
    fn take_snapshot(&self, waiting: impl FnOnce() -> bool) -> bool {
        if !self.dirty.swap(false, Acquire) {
            return false;
        }
        if waiting() {
            self.dirty.store(true, Release);
            return false;
        }
        true
    }

    fn publish(&self, write: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        write().inspect_err(|_| self.dirty.store(true, Release))
    }

    /// Validate both the opening and the tail before either can displace
    /// history. Only promoted tail keys may consume space in the v1 file.
    fn ranked(&self, mut check: impl FnMut(&str) -> Result<(), Reject>) -> Ranked {
        let mut result = Ranked::default();
        let mut unique = HashSet::new();
        let mut invalid = HashSet::new();
        let mut opening = Vec::new();
        let mut costly = Vec::new();
        let total = self.total.load(Relaxed);
        let late = if total >= MAX { self.late.load(Relaxed) } else { 0 };
        result.late_overflow = late.saturating_sub(TAIL);
        let slots = self.slots.iter().take(total.min(MAX) + late.min(TAIL));
        for (i, slot) in slots.enumerate() {
            let Some(sample) = slot.get() else { continue };
            result.sampled += 1;
            let Ok(key) = std::str::from_utf8(&sample.key) else {
                result.rejected[Reject::Recipe as usize] += 1;
                continue;
            };
            if !unique.insert(key) {
                result.duplicates += 1;
                continue;
            }
            if let Err(why) = check(key) {
                result.rejected[why as usize] += 1;
                // A failed build or a run's exclusions say nothing about
                // the stored recipe. Keep its old position without promotion.
                if why != Reject::Excluded {
                    invalid.insert(key);
                }
                continue;
            }
            if i < MAX {
                opening.push(key);
            }
            if sample.pending || sample.wait >= Duration::from_millis(1) {
                costly.push((sample.pending, sample.wait, key));
            }
        }
        // Stable ties keep the order of first use.
        costly.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        result.promoted = self.budget.min(costly.len());
        result.over_budget = costly.len() - result.promoted;
        let promote = costly.into_iter().take(self.budget).map(|(_, _, key)| key);
        // Drop only invalid or quarantined records from previous runs.
        let older = self.previous.iter().map(String::as_str).filter(|key| !invalid.contains(key));
        result.keys = merge(promote.chain(opening).chain(older), MAX);
        result
    }
}

/// Sampled by the detailed HUD.
pub(super) fn coverage() -> Option<(usize, usize)> {
    let learning = LEARNING.get()?;
    let ready = learning.ready.load(Relaxed);
    let total = learning.total.load(Relaxed);
    (total != 0).then_some((ready, total))
}

pub(crate) fn waiting() -> bool {
    LEARNING.get().is_some_and(|l| l.dirty.load(Acquire))
}

/// blobs::save_created calls us first. Defer a dirty snapshot to the
/// successful created::save callback if any records still await append.
/// Clear dirty *before* checking so concurrent notes always get a retry.
pub(crate) fn save() {
    static WRITER: Mutex<()> = Mutex::new(());
    let (Some(learning), Some(dir)) = (LEARNING.get(), blobs::dir()) else {
        return;
    };
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if !learning.take_snapshot(super::created::waiting) {
        return;
    }
    // Take counters before validation and I/O. Concurrent producers
    // set dirty themselves, so the next summary includes their results.
    let ready = learning.ready.load(Relaxed);
    let waits_over_1ms = learning.waited_ms.load(Relaxed);
    let pending = learning.pending.load(Relaxed);
    let misses = learning.misses.each_ref().map(|n| n.load(Relaxed));
    let omitted = learning.omitted.load(Relaxed);
    let next = learning.ranked(super::make::eligible);
    let total = next.sampled + omitted;
    let plan = PLAN.get();
    let count = |field: fn(&Plan) -> &AtomicUsize| plan.map_or(0, |p| field(p).load(Relaxed));
    let saved = learning.publish(|| write(dir, &next.keys));
    let [recipe, container, variant, quarantine, excluded] = next.rejected;
    tracing::info!(
        loaded = count(|p| &p.loaded),
        asked = total,
        ready,
        waits_over_1ms,
        pending,
        sampled = next.sampled,
        omitted,
        late_overflow = next.late_overflow,
        saturated = total >= MAX,
        promoted = if saved.is_ok() { next.promoted } else { 0 },
        over_budget = next.over_budget,
        rejected_duplicate = next.duplicates,
        rejected_recipe = recipe,
        rejected_container = container,
        rejected_variant = variant,
        rejected_quarantine = quarantine,
        rejected_excluded = excluded,
        saved = saved.is_ok(),
        learned = if saved.is_ok() { next.keys.len() } else { 0 },
        bundled = count(|p| &p.seeded),
        predicted_fades = count(|p| &p.predicted),
        free_slots = count(|p| &p.spare),
        late_warmed = misses[Miss::Warmed as usize],
        late_listed = misses[Miss::Listed as usize],
        late_unlisted = misses[Miss::Unlisted as usize],
        fresh_kept = count(|p| &p.late_kept),
        fresh_free = count(|p| &p.late_free),
        "pipelines: graphics first uses since startup"
    );
    if let Err(error) = saved {
        tracing::warn!(%error, "pipelines: could not save graphics first uses");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_reserve_is_optional_and_bounded_by_unused_capacity() {
        let local = "b".repeat(32);
        let mut cold = Plan::new(&[], &HashSet::new(), 128);
        cold.reserve_late(16);
        assert_eq!(cold.admit_late(), None);
        let mut plan = Plan::new(&[local.clone()], &HashSet::new(), 2);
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
        assert_eq!(plan.loaded.load(Relaxed), 2);
        let mut big = Plan::new(&[local], &HashSet::new(), 128);
        big.reserve_late(usize::MAX);
        assert_eq!(big.late_free.load(Relaxed), 64);
        assert_eq!(big.spare.load(Relaxed), 63);
    }

    #[test]
    fn usable_graphics_claim_only_spare_slots() {
        let local = "b".repeat(32);
        let plan = Plan::new(&[local.clone()], &HashSet::new(), 2);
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
        let plan = Plan::new(&["a".repeat(32)], &HashSet::new(), 18);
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
        let k = |i| format!("{i:032x}");
        let seen = Learning::new(vec![k(3), k(5)], 16);
        seen.note(&k(0), None, false, Miss::Unlisted);
        seen.note(&k(1), Some(Duration::from_micros(990)), false, Miss::Warmed);
        seen.note(&k(2), Some(Duration::from_millis(1)), false, Miss::Listed);
        seen.note(&k(3), Some(Duration::from_millis(9)), false, Miss::Warmed);
        seen.note(&k(4), Some(Duration::ZERO), true, Miss::Unlisted);
        assert_eq!(seen.ready.load(Relaxed), 1);
        assert_eq!(seen.waited_ms.load(Relaxed), 2);
        assert_eq!(seen.pending.load(Relaxed), 1);
        assert_eq!(seen.misses.each_ref().map(|n| n.load(Relaxed)), [2, 1, 1]);
        assert_eq!(seen.ranked(|_| Ok(())).keys, [4, 3, 0, 1, 2, 5].map(k));
    }

    #[test]
    fn full_opening_still_learns_slow_and_pending_with_bounded_storage() {
        let keys: Vec<_> = (0..MAX).map(|i| format!("{i:032x}")).collect();
        let plan = live_plan(&keys, &HashSet::new(), MAX).unwrap();
        let seen = Learning::new(Vec::new(), MAX);
        for key in &keys {
            assert_eq!(plan.admit(key, None), Some(Admission::Local));
            plan.finish(Admission::Local, true);
            seen.note(key, None, false, Miss::Listed);
        }
        assert_eq!(plan.loaded.load(Relaxed), MAX);
        let slow = "a".repeat(32);
        let pending = "b".repeat(32);
        assert_eq!(plan.admit(&slow, None), None);
        seen.note(&slow, Some(Duration::from_millis(8)), false, Miss::Listed);
        seen.note(&pending, Some(Duration::ZERO), true, Miss::Unlisted);
        seen.note(&"c".repeat(32), None, false, Miss::Warmed);
        let ranked = seen.ranked(|_| Ok(()));
        assert_eq!(ranked.keys.len(), MAX);
        assert_eq!(&ranked.keys[..2], &[pending, slow]);
        assert_eq!(&ranked.keys[2..], &keys[..MAX - 2]);
        assert_eq!(ranked.sampled, MAX + 2);
        assert_eq!(ranked.late_overflow, 0);
        assert_eq!(seen.omitted.load(Relaxed), 1);
        for i in MAX..MAX + 2 * TAIL {
            seen.note(&format!("{i:032x}"), Some(Duration::ZERO), true, Miss::Listed);
        }
        assert_eq!(seen.slots.len(), MAX + TAIL);
        assert!(std::mem::size_of_val(&*seen.slots) <= (MAX + TAIL) * 64);
        let ranked = seen.ranked(|_| Ok(()));
        assert_eq!(ranked.sampled, MAX + TAIL);
        assert_eq!(ranked.late_overflow, 2 + TAIL);
        assert_eq!(seen.omitted.load(Relaxed), 3 + TAIL);
        assert_eq!(seen.pending.load(Relaxed), 1 + 2 * TAIL);
        assert_eq!(seen.total.load(Relaxed), MAX + 3 + 2 * TAIL);
    }

    #[test]
    fn failed_build_keeps_history_in_order_but_quarantine_removes_it() {
        let [before, failed, quarantined, after] = ["a", "b", "c", "d"].map(|s| s.repeat(32));
        let seen = Learning::new(vec![before.clone(), failed.clone(), quarantined.clone(), after.clone()], 16);
        seen.note(&failed, Some(Duration::from_millis(8)), true, Miss::Listed);
        seen.note(&quarantined, Some(Duration::ZERO), true, Miss::Listed);
        let ranked = seen.ranked(|key| {
            if key == failed { Err(Reject::Excluded) } else { Err(Reject::Quarantine) }
        });
        assert_eq!(ranked.promoted, 0);
        assert_eq!(ranked.keys, [before, failed, after]);
    }

    #[test]
    fn duplicates_invalid_and_quarantined_never_spend_a_promotion() {
        let previous: Vec<_> = (0..MAX).map(|i| format!("{i:032x}")).collect();
        let mut old = previous.clone();
        old.pop();
        old.insert(0, "d".repeat(32));
        let seen = Learning::new(old, 16);
        for key in ['a', 'b', 'c', 'd', 'e', 'e', 'f'] {
            seen.note(&key.to_string().repeat(32), Some(Duration::ZERO), true, Miss::Listed);
        }
        let ranked = seen.ranked(|key| match key.as_bytes()[0] {
            b'a' => Err(Reject::Recipe),
            b'b' => Err(Reject::Container),
            b'c' => Err(Reject::Variant),
            b'd' => Err(Reject::Quarantine),
            _ => Ok(()),
        });
        assert_eq!(ranked.duplicates, 1);
        assert_eq!(ranked.rejected, [1, 1, 1, 1, 0]);
        assert_eq!(ranked.promoted, 2);
        assert_eq!(&ranked.keys[..2], &["e".repeat(32), "f".repeat(32)]);
        assert_eq!(&ranked.keys[2..], &previous[..MAX - 2]);
    }

    #[test]
    fn zero_retention_has_no_plan_even_with_seeds_quads_and_history() {
        let base = SEED.lines().find(|k| valid(k)).unwrap().to_owned();
        let keys = vec![base.clone(), super::super::make::quad_key(&base)];
        assert!(live_plan(&keys, &HashSet::from([base]), 0).is_none());
        let seen = Learning::new(Vec::new(), 0);
        for key in &keys {
            seen.note(key, None, false, Miss::Listed);
        }
        assert_eq!(seen.ranked(|_| Ok(())).keys, keys);
        seen.note(&"f".repeat(32), Some(Duration::ZERO), true, Miss::Unlisted);
        let ranked = seen.ranked(|_| Ok(()));
        assert_eq!(ranked.promoted, 1);
        assert_eq!(seen.total.load(Relaxed), 3);
        assert_eq!(seen.ready.load(Relaxed), 2);
        assert_eq!(seen.pending.load(Relaxed), 1);
    }

    #[test]
    fn telemetry_off_and_on_learn_the_same_first_uses() {
        // The switch is read once. Isolate its state from other tests.
        if let Ok(mode) = std::env::var("VICITY_TEST_GRAPHICS_LEARNING") {
            assert_eq!(crate::cardzones::times(), mode == "1");
            assert!(LEARNING.set(Learning::new(Vec::new(), 0)).is_ok());
            let key = "a".repeat(32);
            note(&key, Some(Duration::from_millis(2)), true, Miss::Unlisted);
            assert_eq!(coverage(), Some((0, 1)));
            assert_eq!(LEARNING.get().unwrap().ranked(|_| Ok(())).keys, [key.clone()]);
            assert!(PLAN.get().is_none());
            assert_eq!(admit(&key, None), None);
            assert_eq!(admit_late(), None);
            return;
        }
        for mode in ["0", "1"] {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("resident::tests::telemetry_off_and_on_learn_the_same_first_uses")
                .env("VICITY_TEST_GRAPHICS_LEARNING", mode)
                .env("VICITY_CARD_TIMES", mode)
                .output().unwrap();
            assert!(child.status.success(), "{child:?}");
            assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        }
    }

    #[test]
    fn concurrent_notes_survive_deferral_and_failed_publication() {
        let seen = Learning::new(Vec::new(), 16);
        seen.note(&"a".repeat(32), None, false, Miss::Listed);
        assert!(!seen.take_snapshot(|| true));
        assert!(seen.take_snapshot(|| false));
        let result = seen.publish(|| {
            std::thread::scope(|scope| {
                for i in 0..8 {
                    let seen = &seen;
                    scope.spawn(move || seen.note(&format!("{i:032x}"), None, false, Miss::Listed));
                }
            });
            Err(io::Error::other("injected failure"))
        });
        assert!(result.is_err());
        assert!(seen.take_snapshot(|| false));
        assert_eq!(seen.ranked(|_| Ok(())).keys.len(), 9);
        assert!(seen.publish(|| Err(io::Error::other("retry"))).is_err());
        assert!(seen.take_snapshot(|| false));
        seen.publish(|| {
            seen.note(&"b".repeat(32), None, false, Miss::Listed);
            Ok(())
        }).unwrap();
        assert!(seen.take_snapshot(|| false));
        assert_eq!(seen.ranked(|_| Ok(())).keys.len(), 10);
        assert!(!seen.take_snapshot(|| false));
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
