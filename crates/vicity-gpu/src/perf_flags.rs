#![allow(dead_code)]

//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding. The switches at the end
//! ([`env_switch`]) are the other way round: off unless set to `1`, `on`
//! or `true` ([`switch_on`]). [`title_sync_none`] brings back an older
//! behaviour; [`pieces_copy_ordered`] turns on one that is opt-in for
//! what it costs.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Whether a flag's value leaves its optimization on: unset, or anything
/// but `0` / `off` (any case). The value is trimmed first: `set
/// VICITY_BARRIER_DEDUP=0 ` in a `.cmd` keeps the space, and the flag must
/// still turn the path off (Jaxe v2026.12.15.3's `flag_on`).
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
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

/// Texture events' upload arenas (`crate::texevents`): one thread makes the
/// next arena while the others short of room wait for it, and arenas made
/// and not needed are kept as spares (`VICITY_UPLOAD_ARENA_SHARED`, default
/// on; Jaxe v2026.12.15.3, 78f5631, from larp 1.3.2-rc.4 / VODKA 0.6.1).
/// Off: every thread short of room makes an arena of its own and all but
/// one are let go, as before.
#[inline]
pub(crate) fn upload_arena_shared() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "VICITY_UPLOAD_ARENA_SHARED", "shared texture upload arenas")
}

/// With shared arenas ([`upload_arena_shared`]): the next arena is made
/// ahead, on a thread of its own, once a quarter of the current one is cut
/// (`VICITY_UPLOAD_ARENA_AHEAD`, default on; Jaxe v2026.12.15.3).
#[inline]
pub(crate) fn upload_arena_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "VICITY_UPLOAD_ARENA_AHEAD", "background texture upload arena refill")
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

/// `VICITY_PIECES_COPY_ORDERED=1` (or `on`, `true`, any case): the copy
/// queue's uploads (all but the fed heap's) are put behind the work sent
/// to both host queues before them (`crate::host`
/// `Host::copies_behind_queues`; Jaxe 12.12.1 hotfix c99dfb3, PR #40,
/// D3D12 debug layer error 1047). Off by default, opt-in: on an RX 9070 XT
/// at 1440p it cost 2.7 ms a frame (about 38 fps to 34, the card's 3D
/// busy from about 90% to 82%), as every upload then waits on the card for
/// all graphics and async compute work sent before it, about 410 times a
/// second; 382 lab runs without it had no card stop. Turn it on where the
/// device is removed after loads. Off, the uploads go as they did before
/// the port: no signal, no wait, no count. The port's
/// `VICITY_PIECES_COPY_UNORDERED` (never released) is gone; off is the
/// default it gave.
#[inline]
pub(crate) fn pieces_copy_ordered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_switch(
        &ON,
        "VICITY_PIECES_COPY_ORDERED",
        "the copy queue's uploads wait behind the host queues' work (D3D12 debug layer error 1047; costs card time, \
         about 2.7 ms a frame measured on RDNA 4)",
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        use super::flag_on;
        use std::ffi::OsStr;
        assert!(flag_on(None));
        for on in ["1", "on", "", " ", "00", "0ff", "false", "no"] {
            assert!(flag_on(Some(OsStr::new(on))), "{on:?}");
        }
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        use super::flag_on;
        use std::ffi::OsStr;
        for off in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(!flag_on(Some(OsStr::new(off))), "{off:?} should turn the flag off");
        }
    }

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

    /// A switch read through [`super::env_switch`]: off while its variable
    /// is unset, then read once (a later change is not seen).
    #[test]
    fn a_switch_is_off_where_its_variable_is_unset_and_read_once() {
        use super::env_switch;
        use std::sync::OnceLock;
        const VAR: &str = "VICITY_SWITCHES_TEST_PERF_FLAG";
        let cell = OnceLock::new();
        assert!(std::env::var_os(VAR).is_none());
        assert!(!env_switch(&cell, VAR, "test"));
        // SAFETY: on Windows the standard library sets the variable under its
        // own lock with SetEnvironmentVariableW, which is safe to call while
        // other threads run; nothing holds a pointer into the environment.
        // The name is one no other test reads, set and removed here alone.
        unsafe { std::env::set_var(VAR, "On") };
        assert!(!env_switch(&cell, VAR, "test"), "read once");
        assert!(env_switch(&OnceLock::new(), VAR, "test"));
        // SAFETY: as above.
        unsafe { std::env::remove_var(VAR) };
    }

    /// The copy queue's ordering behind the host queues is opt-in: off
    /// unless `VICITY_PIECES_COPY_ORDERED` turns it on.
    #[test]
    fn the_copy_ordering_is_off_unless_its_switch_turns_it_on() {
        use super::{pieces_copy_ordered, switch_on};
        assert_eq!(pieces_copy_ordered(), switch_on(std::env::var_os("VICITY_PIECES_COPY_ORDERED").as_deref()));
        if std::env::var_os("VICITY_PIECES_COPY_ORDERED").is_none() {
            assert!(!pieces_copy_ordered(), "off by default");
        }
    }
}
