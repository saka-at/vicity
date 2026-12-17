//! Prioritize actual prior use without rehashing every recipe or weakening
//! the normal worker queue. Inspired by Jaxe v2026.12.13.1 (GPL-3.0-or-later).
//! Only compute needs a new history. Graphics already has the resident list.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use super::{blobs, opening, resident};

const DIRECTORY: &str = "used-compute-v1";
static PLAN: OnceLock<Plan> = OnceLock::new();
// key_of produces 32 ASCII hex digits. Copy them inline on first use and
// leave text allocation, sorting, checksumming and I/O to the cache writer.
static FRESH: Mutex<Vec<[u8; 32]>> = Mutex::new(Vec::new());

struct Plan {
    compute: HashSet<String>,
    graphics: HashSet<String>,
    opening: Option<&'static HashSet<String>>,
    defer: bool,
    rewarm: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Order {
    Preferred,
    Ordinary,
    Defer,
}

impl Plan {
    fn order(&self, key: &str, compute: bool, may_defer: bool, replayed: bool) -> Order {
        let known = if compute {
            self.compute.contains(key) || self.opening.is_some_and(|keys| keys.contains(key))
        } else {
            // Racing title creations alone cannot validate stale hints.
            // listed can promote a queued job once fully resolved.
            replayed && self.graphics.contains(key)
        };
        if known {
            Order::Preferred
        } else if compute && self.defer && may_defer && replayed {
            Order::Defer
        } else {
            Order::Ordinary
        }
    }
}

/// Read on the replay thread. A racing creation can run ahead as usual;
/// the replay can still promote that job while it remains queued.
pub(super) fn begin(quads: &HashSet<String>) {
    if std::env::var_os("VICITY_PRELOAD_USED").is_some_and(|s| s == "0") {
        tracing::info!("pipelines: previous-use prioritization disabled");
        return;
    }
    let Some(dir) = blobs::dir() else { return };
    let compute = opening::read(&dir.join(DIRECTORY));
    let observed = compute.len();
    // Opening/slow hints alone do not prove that the user played a scene.
    let defer = observed != 0 && std::env::var_os("VICITY_COMPUTE_ALL").is_some_and(|s| s == "0");
    let opening = opening::observed();
    let mut graphics: HashSet<_> = resident::read(dir).into_iter().collect();
    for key in quads {
        graphics.insert(super::make::quad_key(key));
    }
    let rewarm = std::env::var_os("VICITY_PRELOAD_COLD").is_some_and(|s| s == "1");
    tracing::info!(
        observed,
        opening = opening.map_or(0, HashSet::len),
        graphics = graphics.len(),
        defer,
        rewarm,
        "pipelines: prior use hints for preload"
    );
    let _ = PLAN.set(Plan {
        compute,
        graphics,
        opening,
        defer,
        rewarm,
    });
}

pub(super) fn order(key: &str, compute: bool, may_defer: bool, replayed: bool) -> Order {
    PLAN.get()
        .map_or(Order::Ordinary, |plan| plan.order(key, compute, may_defer, replayed))
}

/// Only on first compute use. No allocations or locking for known keys.
pub(super) fn note(key: &str) {
    if PLAN.get().is_some_and(|plan| !plan.compute.contains(key))
        && let Ok(bytes) = key.as_bytes().try_into()
    {
        FRESH.lock().unwrap_or_else(|e| e.into_inner()).push(bytes);
    }
}

pub(super) fn waiting() -> bool {
    !FRESH.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// Same digest-checked, immutable batches as opening hints. A lost or
/// incomplete file can never provide a recipe or poison an existing one.
pub(super) fn save() {
    let Some(dir) = blobs::dir() else { return };
    let keys = std::mem::take(&mut *FRESH.lock().unwrap_or_else(|e| e.into_inner()));
    if keys.is_empty() {
        return;
    }
    let count = keys.len();
    let lines = keys
        .iter()
        .filter_map(|key| std::str::from_utf8(key).ok().map(str::to_owned))
        .collect();
    match opening::write(&dir.join(DIRECTORY), lines) {
        Ok(()) => tracing::info!(count, "pipelines: saved new compute first uses"),
        Err(error) => {
            FRESH.lock().unwrap_or_else(|e| e.into_inner()).extend(keys);
            tracing::warn!(%error, "pipelines: could not save compute first uses");
        }
    }
}

/// Opt in only. A positive sample can rewarm a previously drawn graphics
/// PSO without adding a resident slot or forcing all cold blobs to load.
pub(super) fn rewarm(key: &str) -> bool {
    PLAN.get()
        .is_some_and(|p| p.rewarm && blobs::driver_cold() && p.graphics.contains(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_changes_order_but_only_explicit_defer_can_reduce_coverage() {
        static OPENING: OnceLock<HashSet<String>> = OnceLock::new();
        let mut plan = Plan {
            compute: HashSet::from(["seen".to_owned()]),
            graphics: HashSet::from(["drawn".to_owned()]),
            opening: Some(OPENING.get_or_init(|| HashSet::from(["slow".to_owned()]))),
            defer: false,
            rewarm: false,
        };
        assert_eq!(plan.order("drawn", false, true, false), Order::Ordinary);
        assert_eq!(plan.order("drawn", false, true, true), Order::Preferred);
        assert_eq!(plan.order("new", true, true, true), Order::Ordinary);
        plan.defer = true;
        assert_eq!(plan.order("new", false, true, true), Order::Ordinary);
        assert_eq!(plan.order("seen", true, true, true), Order::Preferred);
        assert_eq!(plan.order("slow", true, true, true), Order::Preferred);
        assert_eq!(plan.order("new", true, false, true), Order::Ordinary);
        assert_eq!(plan.order("new", true, true, false), Order::Ordinary);
        assert_eq!(plan.order("new", true, true, true), Order::Defer);
    }
}
