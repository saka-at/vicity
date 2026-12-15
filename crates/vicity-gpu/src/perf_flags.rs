#![allow(dead_code)]

//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding. The switches at the end
//! ([`env_switch`]) are the other way round: off unless set to `1`, each
//! bringing back an older behaviour.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var_os(var)
            .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"));
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "VICITY_FAST_HEAP_TABLES", "fast heap table cache")
}

/// Deduplicate and coalesce redundant `D3D12_GLOBAL_BARRIER` entries within a
/// single title `Barrier()` call (`VICITY_BARRIER_DEDUP=0` turns it off).
#[inline]
pub(crate) fn barrier_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "VICITY_BARRIER_DEDUP", "global barrier deduplication")
}

/// Whether a switch's value turns it on: `1`, `on` or `true` (trimmed,
/// any case). Unset or anything else: off.
pub(crate) fn switch_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true"))
}

/// A switch that is off unless `var` turns it on ([`switch_on`]): read once,
/// said once where it is on. After the first call, one atomic load.
#[inline]
pub(crate) fn env_switch(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = switch_on(std::env::var_os(var).as_deref());
        if on {
            tracing::info!("{var}: {label}");
        }
        on
    })
}

/// `VICITY_BARRIERS_TITLE_SYNC_NONE=1`: a title texture barrier's SyncBefore
/// and SyncAfter NONE are passed as the title gives them, not made ALL
/// (`crate::barriers` `title_sync`; Jaxe 12.12.1 hotfix c99dfb3, PR #40).
#[inline]
pub(crate) fn title_sync_none() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_switch(
        &ON,
        "VICITY_BARRIERS_TITLE_SYNC_NONE",
        "the title's texture barriers keep their SyncBefore / SyncAfter NONE (D3D12 debug layer error 1417 may return)",
    )
}

/// `VICITY_PIECES_COPY_UNORDERED=1`: the copy queue's uploads are not put
/// behind the work sent to the host queues before them (`crate::host`
/// `Host::copies_behind_queues`; Jaxe 12.12.1 hotfix c99dfb3, PR #40).
#[inline]
pub(crate) fn pieces_copy_unordered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_switch(
        &ON,
        "VICITY_PIECES_COPY_UNORDERED",
        "the copy queue's uploads are not put behind the host queues' work (D3D12 debug layer error 1047 may return)",
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_switch_is_on_only_for_1_on_or_true() {
        use super::switch_on;
        use std::ffi::OsStr;
        for on in ["1", "on", "ON", "true", "True", " 1 ", "on\n"] {
            assert!(switch_on(Some(OsStr::new(on))), "{on:?}");
        }
        for off in ["", "0", "off", "false", "2", "yes", "11"] {
            assert!(!switch_on(Some(OsStr::new(off))), "{off:?}");
        }
        assert!(!switch_on(None));
    }
}
