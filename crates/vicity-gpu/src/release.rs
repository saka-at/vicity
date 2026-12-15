//! The last drop of host objects, on a thread of its own.
//!
//! A D3D12 object's last release destroys its memory, a kernel call
//! (`NtGdiDdDDIDestroyAllocation2`) that waits behind the card's paging.
//! Where the title makes much memory at once (the phone opened: 1.2 to 1.6
//! GB in about a second, runs of 15 December 2026) one such call took
//! 255 ms on the title's present thread (a held view slot made null let go
//! of its old texture, `descriptor::host::HostHeap::keep` through
//! `crate::host::retire`), 60 ms on a recording thread the title's render
//! thread waits for (the heap buffer views pass let go of the last count of
//! a host copy, with its lock held, `crate::draw`), and most of the gaps'
//! samples on the storage thread (an upload arena let go,
//! `crate::texevents`). Those drops are given here instead ([`release`]),
//! and done by the thread `vicity-release` in the order given.
//!
//! **What may be given.** Only what may be dropped at once where it is
//! given: `crate::host::retire` gives an object once every submission that
//! may read it has finished (its rule is unchanged; this thread only takes
//! over the drop it would have done at once, or the landing's), and the
//! others give what was dropped at once before. A drop here is later than
//! it was, never earlier. D3D12 objects and the counted wrappers holding
//! them are free-threaded, and `crate::host`'s landing dropped them on its
//! own thread already: nothing given has a thread of its own to be dropped
//! on. An object whose drop does work the layer counts on at that moment
//! is not given (`crate::host::retire_here`).
//!
//! **What a later drop changes.** No caller waits on a drop. The accounts
//! of memory by destruction (`crate::hostmem`'s tags, `crate::shadow`'s
//! copies alive) see it when it is done, as they saw a landing's; pools
//! that take space back at a drop (`crate::heaps`' pieces, `crate::rt`'s
//! ranges and slabs, `crate::sparse`'s pieces) get it back a little later,
//! behind any slow destruction given before it. The memory itself is freed
//! when the destruction is done either way: what the thread spares the
//! callers is the wait.
//!
//! **Off.** `VICITY_RELEASE_THREAD=0` drops where the object is given, as
//! before (for A/B runs); so does a run whose thread could not be made, and
//! one that is ending on a host GPU failure (`crate::host::failing`).
//! Those drops are counted ([`in_place`]). The thread is made at the first
//! object given; it holds no lock of the layer's while it drops, and the
//! process does not wait for it at its end.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};

/// An object given to be dropped.
struct Parcel(#[allow(dead_code)] Box<dyn std::any::Any>);
// SAFETY: what is given is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, as `crate::host`'s retired
// objects are (module comment, "What may be given"), dropped once.
unsafe impl Send for Parcel {}

/// What waits to be dropped, in the order given, and the call that wakes
/// the thread (rung where the queue was empty: the thread waits only on an
/// empty one, and takes all of it at once).
static WAITING: Mutex<Vec<Parcel>> = Mutex::new(Vec::new());
static GIVEN: Condvar = Condvar::new();

/// Objects given and not yet dropped: those in [`WAITING`] and those the
/// thread took and has not dropped yet.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Whether the thread runs: decided at the first object given.
static RUNNING: OnceLock<bool> = OnceLock::new();

/// The drops the thread did since the report's last 5 s line ([`line`]):
/// how many, their microseconds, the longest, those over [`SLOW_US`], and
/// the most objects given and not yet dropped at once ([`PENDING`]).
static DROPS: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static SLOW: AtomicU64 = AtomicU64::new(0);
static MOST_WAITING: AtomicU64 = AtomicU64::new(0);

/// Since the start: objects the thread dropped, and objects dropped where
/// they were given (the thread off, not made, or the run ending).
static DONE: AtomicU64 = AtomicU64::new(0);
static IN_PLACE: AtomicU64 = AtomicU64::new(0);

/// A drop longer than this (microseconds) is counted as slow, and has the
/// 5 s INFO line said.
const SLOW_US: u64 = 20_000;

/// Whether `VICITY_RELEASE_THREAD` set to `set` leaves the thread on: all
/// but `0`, `off` and `false`.
fn switch(set: Option<&str>) -> bool {
    !matches!(set.map(str::trim), Some("0" | "off" | "OFF" | "false" | "FALSE"))
}

/// Whether objects given go to the thread: it is switched on and runs
/// (made here at the first call), and the run is not ending.
fn running() -> bool {
    let running = *RUNNING.get_or_init(|| {
        if !switch(std::env::var("VICITY_RELEASE_THREAD").ok().as_deref()) {
            tracing::info!(
                "release thread: off (VICITY_RELEASE_THREAD=0): host objects are dropped where they are let go"
            );
            return false;
        }
        match std::thread::Builder::new().name("vicity-release".into()).spawn(run) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "release thread: not made: host objects are dropped where they are let go");
                false
            }
        }
    });
    running && !crate::host::failing()
}

/// Drops `object` on the release thread, after what was given before it;
/// here where the thread does not run ([`in_place`]).
pub(crate) fn release<T: 'static>(object: T) {
    release_to(running(), object);
}

/// [`release`], to the thread where `thread`, else here.
fn release_to<T: 'static>(thread: bool, object: T) {
    if thread {
        give(1, std::iter::once(Parcel(Box::new(object))));
    } else {
        IN_PLACE.fetch_add(1, Relaxed);
        drop(object);
    }
}

/// [`release`] of each of `objects` (boxed already, as `crate::host`'s
/// retired objects are), in their order, under one lock.
pub(crate) fn release_boxed(objects: Vec<Box<dyn std::any::Any>>) {
    if objects.is_empty() {
        return;
    }
    if running() {
        give(objects.len(), objects.into_iter().map(Parcel));
    } else {
        IN_PLACE.fetch_add(objects.len() as u64, Relaxed);
        drop(objects);
    }
}

/// Lets go of a count of `object`: where it is the last, the object's drop
/// is [`release`]'s; else it is a count less, here, and nothing more.
pub(crate) fn last_count<T: 'static>(object: std::sync::Arc<T>) {
    // Another holder that lets go meanwhile leaves the last count here
    // (dropped here, as before); one that takes a count meanwhile from a
    // weak one leaves the thread a count less to drop.
    if std::sync::Arc::strong_count(&object) == 1 {
        release(object);
    } else {
        drop(object);
    }
}

/// Puts `parcels` (`n` of them) in the queue, and wakes the thread where
/// the queue was empty.
fn give(n: usize, parcels: impl Iterator<Item = Parcel>) {
    // Counted first: the thread counts each down as it drops it.
    let pending = PENDING.fetch_add(n as u64, Relaxed) + n as u64;
    MOST_WAITING.fetch_max(pending, Relaxed);
    let was_empty = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = waiting.is_empty();
        waiting.extend(parcels);
        was_empty
    };
    if was_empty {
        GIVEN.notify_one();
    }
}

/// The thread: takes what waits, all of it, and drops it in order with the
/// lock let go (a drop may give more: an object holding others retires
/// them).
fn run() {
    let mut taken: Vec<Parcel> = Vec::new();
    loop {
        {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            while waiting.is_empty() {
                waiting = GIVEN.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::swap(&mut *waiting, &mut taken);
        }
        for parcel in taken.drain(..) {
            let began = std::time::Instant::now();
            drop(parcel);
            dropped(began.elapsed().as_micros() as u64);
            PENDING.fetch_sub(1, Relaxed);
        }
    }
}

/// Counts a drop of `us` microseconds done by the thread.
fn dropped(us: u64) {
    DONE.fetch_add(1, Relaxed);
    DROPS.fetch_add(1, Relaxed);
    MICROS.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
    if us > SLOW_US {
        SLOW.fetch_add(1, Relaxed);
    }
}

/// Objects dropped where they were given since the start (the thread off,
/// not made, or the run ending), objects the thread dropped, and objects
/// given and not yet dropped now: for the memory line
/// (`crate::shadow::memory_line`).
pub(crate) fn in_place() -> [u64; 3] {
    [IN_PLACE.load(Relaxed), DONE.load(Relaxed), PENDING.load(Relaxed)]
}

/// Whether the 5 s INFO line is said: a drop on the thread took over
/// [`SLOW_US`]. A session without one says nothing.
fn line_said(longest_us: u64) -> bool {
    longest_us > SLOW_US
}

/// The report's INFO line of the thread's drops over its last `window`
/// seconds, said only where [`line_said`]; the counts begin again at every
/// call.
pub(crate) fn line(window: f64) {
    let take = |c: &AtomicU64| c.swap(0, Relaxed);
    let [drops, micros, longest_us, slow, most_waiting] = [&DROPS, &MICROS, &LONGEST_US, &SLOW, &MOST_WAITING].map(take);
    if !line_said(longest_us) {
        return;
    }
    let ms = |us: u64| format!("{:.1}", us as f64 / 1e3);
    tracing::info!(
        window_s = %format!("{window:.1}"),
        drops,
        total_ms = %ms(micros),
        longest_ms = %ms(longest_us),
        over_20ms = slow,
        most_waiting,
        dropped_in_place = IN_PLACE.load(Relaxed),
        "release thread: host objects dropped off the threads that let them go, one over 20 ms, since the last line"
    );
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};

    /// Says on which thread it was dropped (its name).
    pub(crate) struct Told(Arc<(Mutex<Option<String>>, Condvar)>);

    impl Drop for Told {
        fn drop(&mut self) {
            let name = std::thread::current().name().unwrap_or("").to_owned();
            *self.0.0.lock().unwrap() = Some(name);
            self.0.1.notify_all();
        }
    }

    /// A [`Told`], and where it says.
    pub(crate) fn told() -> (Told, Arc<(Mutex<Option<String>>, Condvar)>) {
        let seen = Arc::new((Mutex::new(None), Condvar::new()));
        (Told(seen.clone()), seen)
    }

    /// The thread's name where the object was dropped, waited for up to 10 s.
    pub(crate) fn dropped_on(seen: &(Mutex<Option<String>>, Condvar)) -> Option<String> {
        let (lock, rung) = seen;
        let guard = lock.lock().unwrap();
        let (guard, _) = rung.wait_timeout_while(guard, std::time::Duration::from_secs(10), |s| s.is_none()).unwrap();
        guard.clone()
    }

    /// Switched off (or not made), an object is dropped where it is given,
    /// before the call returns, and counted.
    #[test]
    fn off_an_object_is_dropped_here() {
        let (object, seen) = told();
        let before = IN_PLACE.load(Relaxed);
        release_to(false, object);
        assert_eq!(seen.0.lock().unwrap().clone(), Some(std::thread::current().name().unwrap_or("").to_owned()));
        assert!(IN_PLACE.load(Relaxed) > before);
    }

    #[test]
    fn the_switch_is_on_but_for_zero_off_or_false() {
        assert!(switch(None));
        assert!(switch(Some("1")));
        assert!(switch(Some("")));
        assert!(!switch(Some("0")));
        assert!(!switch(Some(" 0 ")));
        assert!(!switch(Some("off")));
        assert!(!switch(Some("false")));
    }

    /// (Tests run without `VICITY_RELEASE_THREAD`: the thread is on.)
    #[test]
    fn an_object_given_is_dropped_on_the_release_thread() {
        let (object, seen) = told();
        release(object);
        assert_eq!(dropped_on(&seen).as_deref(), Some("vicity-release"));
        let (a, seen_a) = told();
        let (b, seen_b) = told();
        release_boxed(vec![Box::new(a), Box::new(b)]);
        assert_eq!(dropped_on(&seen_a).as_deref(), Some("vicity-release"));
        assert_eq!(dropped_on(&seen_b).as_deref(), Some("vicity-release"));
    }

    /// Only the last count goes to the thread; another is let go here.
    #[test]
    fn a_count_not_the_last_is_let_go_here() {
        let (object, seen) = told();
        let held = Arc::new(object);
        last_count(held.clone());
        assert_eq!(Arc::strong_count(&held), 1);
        assert!(seen.0.lock().unwrap().is_none());
        last_count(held);
        assert_eq!(dropped_on(&seen).as_deref(), Some("vicity-release"));
    }

    /// An object whose drop gives another: both are dropped, on the thread
    /// (no lock is held while it drops).
    #[test]
    fn a_drop_on_the_thread_may_give_more() {
        struct Gives(Option<Told>);
        impl Drop for Gives {
            fn drop(&mut self) {
                if let Some(inner) = self.0.take() {
                    release(inner);
                }
            }
        }
        let (inner, seen) = told();
        release(Gives(Some(inner)));
        assert_eq!(dropped_on(&seen).as_deref(), Some("vicity-release"));
    }

    #[test]
    fn the_line_is_said_only_for_a_drop_over_20_ms() {
        assert!(!line_said(0));
        assert!(!line_said(SLOW_US));
        assert!(line_said(SLOW_US + 1));
    }
}
