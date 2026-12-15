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
//! on. [`release`] and [`last_count`] take only what is `Send`;
//! `crate::host`'s retired objects come by [`release_retired`], on the
//! rule its retirement already sends them by. An object whose drop does
//! work the layer counts on at that moment is not given
//! (`crate::host::retire_here`).
//!
//! **What a later drop changes.** No caller waits on a drop. The accounts
//! of memory by destruction (`crate::hostmem`'s tags, `crate::shadow`'s
//! copies alive) see it when it is done, as they saw a landing's; pools
//! that take space back at a drop (`crate::heaps`' pieces, `crate::rt`'s
//! ranges and slabs, `crate::sparse`'s pieces) get it back a little later,
//! behind any slow destruction given before it, and `crate::mips` counts
//! a dropped kept texture's bytes as on their way back until the thread
//! has dropped what it was given before them ([`progress`]). The memory
//! itself is freed when the destruction is done either way: what the
//! thread spares the callers is the wait.
//!
//! **A drop that panics** is caught on the thread, counted and said (the
//! first few, at WARN): the object is gone as far as its drop got, and the
//! thread goes on with the next. Were the thread to end all the same (a
//! fault of its own, not a drop's), what it held and what waits are left
//! for `crate::host`'s next burial to drop, in order, where it holds no
//! lock ([`after_end`]), and from then on every object is dropped where it
//! is let go. (A caught panic still goes through the process's panic hook,
//! which writes it to the crash log as it does every panic.)
//!
//! **Waking.** The thread takes all that waits at once and sleeps only on
//! an empty queue, saying so under the queue's lock; a give wakes it only
//! where it sleeps, and the first such give takes the word back, so the
//! gives while it is getting up, or while it drops, wake nothing (the
//! present thread gives at almost every view slot rewritten).
//!
//! **Off.** `VICITY_RELEASE_THREAD=0` drops where the object is given, as
//! before (for A/B runs, `crate::host`'s burial in the order retired as
//! before); so does a run whose thread could not be made or has ended, and
//! one that is ending on a host GPU failure (`crate::host::failing`).
//! Those drops are counted ([`in_place`]). The thread is made at the first
//! object given; it holds no lock of the layer's while it drops, and the
//! process does not wait for it at its end.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

/// An object given to be dropped, and when it was given
/// (`crate::host::now_us`).
struct Parcel {
    object: Box<dyn Any>,
    given_us: u64,
}
// SAFETY: what is given is `Send` ([`release`], [`last_count`]), or one of
// `crate::host`'s retired objects ([`release_retired`]), which its
// `Retired` sends to the thread that buries it by the same rule: D3D12
// objects (free-threaded) and the reference-counted wrappers holding them
// (module comment, "What may be given"), dropped once.
unsafe impl Send for Parcel {}

/// The thread's queue and how far it is. One for the run ([`QUEUE`]);
/// tests make their own.
struct Queue {
    waiting: Mutex<Waiting>,
    /// Rung by a give where the thread sleeps ([`Waiting::asleep`]).
    rung: Condvar,
    /// The thread has ended ([`Ends`]): set under the queue's lock. What a
    /// give put in the queue is taken by the thread, or after its end
    /// dropped by [`left_behind`].
    ended: AtomicBool,
    /// Objects given since the start, counted before each is put in the
    /// queue, and objects of them dropped, counted after each drop (by the
    /// thread, or after its end by [`left_behind`]), in the queue's order
    /// ([`progress`]).
    given: AtomicU64,
    dropped: AtomicU64,
}

/// What waits to be dropped, in the order given, and whether the thread
/// sleeps for it.
struct Waiting {
    parcels: VecDeque<Parcel>,
    /// The thread waits on [`Queue::rung`] with nothing to drop. Set by the
    /// thread as it goes to sleep, and taken back by the give that rings
    /// (or by the thread waking), so that later gives ring nothing: the
    /// thread looks at the queue before it sleeps again.
    asleep: bool,
}

impl Queue {
    const fn new() -> Queue {
        Queue {
            waiting: Mutex::new(Waiting { parcels: VecDeque::new(), asleep: false }),
            rung: Condvar::new(),
            ended: AtomicBool::new(false),
            given: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static QUEUE: Queue = Queue::new();

/// Whether the thread was made: decided at the first object given.
static MADE: OnceLock<bool> = OnceLock::new();

/// The drops the thread did since the report's last 5 s line ([`line`]):
/// how many, their microseconds, the longest, those over [`SLOW_US`], the
/// longest an object waited from its give to its drop, the most objects
/// given and not yet dropped at once, and the gives and the gives that
/// rang the thread awake.
static DROPS: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static SLOW: AtomicU64 = AtomicU64::new(0);
static LONGEST_WAIT_US: AtomicU64 = AtomicU64::new(0);
static MOST_WAITING: AtomicU64 = AtomicU64::new(0);
static GIVES: AtomicU64 = AtomicU64::new(0);
static WAKES: AtomicU64 = AtomicU64::new(0);

/// Since the start: objects dropped where they were let go (the thread
/// off, not made, ended, or the run ending), and drops that panicked.
static IN_PLACE: AtomicU64 = AtomicU64::new(0);
static PANICS: AtomicU64 = AtomicU64::new(0);

/// A drop longer than this (microseconds) is counted as slow, and has the
/// 5 s INFO line said.
const SLOW_US: u64 = 20_000;
/// A wait from a give to the drop longer than this (microseconds) has the
/// 5 s INFO line said: the pools that take space back at a drop
/// (module comment) waited that long for it.
const LATE_US: u64 = 50_000;
/// The panicking drops said at WARN; the rest are counted.
const PANICS_SAID: u64 = 4;

/// Whether `VICITY_RELEASE_THREAD` set to `set` leaves the thread on: all
/// but `0`, `off` and `false`.
fn switch(set: Option<&str>) -> bool {
    !matches!(set.map(str::trim), Some("0" | "off" | "OFF" | "false" | "FALSE"))
}

/// Whether objects let go now go to the thread: it is switched on and was
/// made (here at the first call), has not ended, and the run is not ending.
/// For `crate::host`'s burial too, which keeps the order retired where they
/// do not.
pub(crate) fn running() -> bool {
    let made = *MADE.get_or_init(|| {
        if !switch(std::env::var("VICITY_RELEASE_THREAD").ok().as_deref()) {
            tracing::info!(
                "release thread: off (VICITY_RELEASE_THREAD=0): host objects are dropped where they are let go"
            );
            return false;
        }
        match std::thread::Builder::new().name("vicity-release".into()).spawn(|| run(&QUEUE)) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "release thread: not made: host objects are dropped where they are let go");
                false
            }
        }
    });
    made && !QUEUE.ended.load(Acquire) && !crate::host::failing()
}

/// Drops `object` on the release thread, after what was given before it;
/// here where the thread does not run ([`in_place`]).
pub(crate) fn release<T: Send + 'static>(object: T) {
    release_to(&QUEUE, running(), object);
}

/// [`release`] to `q`'s thread where `thread`, else here. Unbounded: the
/// callers' bounds are what is checked.
fn release_to<T: 'static>(q: &Queue, thread: bool, object: T) {
    if thread {
        give(q, std::iter::once(Box::new(object) as Box<dyn Any>));
    } else {
        here(1);
        drop(object);
    }
}

/// [`release`] of each of `objects`, `crate::host`'s retired objects
/// (boxed already, `Send` or not), in their order, under one lock.
///
/// # Safety
///
/// Each object may be dropped on another thread: one of `crate::host`'s
/// retired objects, which its `Retired` sends to the thread that buries it
/// by the same rule (D3D12 objects and the counted wrappers holding them).
pub(crate) unsafe fn release_retired(objects: impl ExactSizeIterator<Item = Box<dyn Any>>) {
    if objects.len() == 0 {
        return;
    }
    if running() {
        give(&QUEUE, objects);
    } else {
        here(objects.len());
        objects.for_each(drop);
    }
}

/// Lets go of a count of `object`: where it is the last, the object's drop
/// is [`release`]'s; else it is a count less, here, and nothing more.
pub(crate) fn last_count<T: Send + Sync + 'static>(object: std::sync::Arc<T>) {
    // Another holder that lets go meanwhile leaves the last count here
    // (dropped here, as before); one that takes a count meanwhile from a
    // weak one leaves the thread a count less to drop.
    if std::sync::Arc::strong_count(&object) == 1 {
        release(object);
    } else {
        drop(object);
    }
}

/// Counts `n` objects about to be dropped where they were let go (the
/// thread off, not made, ended, or the run ending).
pub(crate) fn here(n: usize) {
    IN_PLACE.fetch_add(n as u64, Relaxed);
}

/// Where the thread has ended, drops what waited for it, in order
/// ([`left_behind`]): `crate::host`'s burial calls it at every landing,
/// where it holds no lock (a drop here may take one, and a hot thread's
/// call would be the wait the thread spared it). One atomic load else.
pub(crate) fn after_end() {
    after_end_in(&QUEUE);
}

fn after_end_in(q: &Queue) {
    if q.ended.load(Acquire) {
        left_behind(q);
    }
}

/// Puts `objects` in `q`, and wakes its thread where it sleeps. Where the
/// thread has ended meanwhile (a give that saw it running), they wait
/// with the rest for [`after_end`].
fn give(q: &Queue, objects: impl ExactSizeIterator<Item = Box<dyn Any>>) {
    let n = objects.len() as u64;
    let given_us = crate::host::now_us();
    // Counted before they are in the queue, and the drops after each drop,
    // so `given` read after a give counts that give's objects and all ahead
    // of them in the queue ([`progress`]).
    let given = q.given.fetch_add(n, AcqRel) + n;
    MOST_WAITING.fetch_max(given.saturating_sub(q.dropped.load(Acquire)), Relaxed);
    GIVES.fetch_add(1, Relaxed);
    if put(q, objects, given_us) {
        WAKES.fetch_add(1, Relaxed);
        q.rung.notify_one();
    }
}

/// `objects` into `q`'s queue, given at `given_us`: whether the thread is
/// to be rung (it sleeps; the word is taken back, so the gives after this
/// one ring nothing). The ring is after the lock is let go: the thread
/// said it sleeps under the lock, so it waits on the call already and is
/// woken by it.
fn put(q: &Queue, objects: impl Iterator<Item = Box<dyn Any>>, given_us: u64) -> bool {
    let mut w = q.waiting();
    w.parcels.extend(objects.map(|object| Parcel { object, given_us }));
    std::mem::take(&mut w.asleep)
}

/// The thread: takes what waits, all of it, and drops it in order with the
/// lock let go (a drop may give more: an object holding others retires
/// them).
fn run(q: &'static Queue) {
    // What it took and has not dropped yet is the guard's, so that where
    // the thread ends it is left to the others ([`Ends`]).
    let mut ends = Ends { q, taken: VecDeque::new() };
    loop {
        {
            let mut w = q.waiting();
            while w.parcels.is_empty() {
                w.asleep = true;
                w = q.rung.wait(w).unwrap_or_else(|e| e.into_inner());
            }
            w.asleep = false;
            std::mem::swap(&mut w.parcels, &mut ends.taken);
        }
        while let Some(parcel) = ends.taken.pop_front() {
            drop_one(q, parcel);
        }
    }
}

/// Drops `parcel` on the thread, timed and counted.
fn drop_one(q: &Queue, Parcel { object, given_us }: Parcel) {
    let began_us = crate::host::now_us();
    LONGEST_WAIT_US.fetch_max(began_us.saturating_sub(given_us), Relaxed);
    let caught = drop_caught(object);
    dropped(crate::host::now_us().saturating_sub(began_us));
    q.dropped.fetch_add(1, Release);
    // Said after the count: were the saying to fail, the thread ends
    // ([`Ends`]) with every object it dropped counted.
    if let Err(payload) = caught {
        panicked(payload);
    }
}

/// Drops `object`, a panic of its drop caught (module comment, "A drop
/// that panics"): its payload, to be said ([`panicked`]).
fn drop_caught(object: Box<dyn Any>) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(object)))
}

/// Counts a drop that panicked with `payload`, said at WARN for the first
/// [`PANICS_SAID`].
fn panicked(payload: Box<dyn Any + Send>) {
    let n = PANICS.fetch_add(1, Relaxed) + 1;
    if n <= PANICS_SAID {
        let what = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("(no message)");
        tracing::warn!(
            panic = what,
            count = n,
            "release thread: a host object's drop panicked: caught, the object is gone as far as its drop got, and \
             the thread goes on (the first {PANICS_SAID} said)"
        );
    }
    // A payload whose own drop panics is let go of unheard.
    if let Err(again) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(payload))) {
        std::mem::forget(again);
    }
}

/// What the thread holds, given back where it ends: never, but by a fault
/// of the thread's own (a drop's panic is caught, [`drop_caught`]). Its
/// drop, in the unwinding, drops nothing (a drop that panicked there would
/// end the process): what the thread took and had not dropped goes back to
/// the front of the queue, in order, the queue is marked ended under its
/// lock, and `crate::host`'s next burial drops what waits ([`after_end`]).
struct Ends {
    q: &'static Queue,
    taken: VecDeque<Parcel>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        let left = {
            let mut w = self.q.waiting();
            let mut left = std::mem::take(&mut self.taken);
            left.append(&mut w.parcels);
            w.parcels = left;
            w.asleep = false;
            self.q.ended.store(true, Release);
            w.parcels.len()
        };
        tracing::warn!(
            left,
            "release thread: ended: host objects are dropped where they are let go from now on, those left waiting \
             for it at the next landing of a submission"
        );
    }
}

/// What waited for `q`'s thread where it has ended, dropped here in the
/// order given (a panic caught, as the thread did), with the lock let go.
fn left_behind(q: &Queue) {
    let left = std::mem::take(&mut q.waiting().parcels);
    for Parcel { object, .. } in left {
        let caught = drop_caught(object);
        q.dropped.fetch_add(1, Release);
        if let Err(payload) = caught {
            panicked(payload);
        }
    }
}

/// Counts a drop of `us` microseconds done by the thread.
fn dropped(us: u64) {
    DROPS.fetch_add(1, Relaxed);
    MICROS.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
    if us > SLOW_US {
        SLOW.fetch_add(1, Relaxed);
    }
}

/// Objects given to the thread since the start, and of them dropped, read
/// in this order. The thread drops in the order given and counts each drop
/// after it, and a give counts its objects before they are in the queue:
/// so where the second figure of a later call has reached the first of
/// this one, every object given before this call is gone. For
/// `crate::mips`, whose dropped textures' memory comes back only then.
///
/// Where the thread has ended, all that was given is taken as gone (both
/// figures the first): what it left is dropped at the next landing
/// ([`after_end`]), and a drop it was in as it ended may never be counted,
/// so the second figure may never reach a mark.
pub(crate) fn progress() -> [u64; 2] {
    progress_of(&QUEUE)
}

fn progress_of(q: &Queue) -> [u64; 2] {
    let given = q.given.load(Acquire);
    if q.ended.load(Acquire) {
        return [given, given];
    }
    [given, q.dropped.load(Acquire)]
}

/// Objects dropped where they were let go since the start (the thread off,
/// not made, ended, or the run ending), objects given to the thread and
/// dropped, objects given and not yet dropped now, and drops that panicked:
/// for the memory line (`crate::shadow::memory_line`).
pub(crate) fn in_place() -> [u64; 4] {
    let given = QUEUE.given.load(Acquire);
    let dropped = QUEUE.dropped.load(Acquire);
    [IN_PLACE.load(Relaxed), dropped, given.saturating_sub(dropped), PANICS.load(Relaxed)]
}

/// Whether the 5 s INFO line is said: a drop on the thread took over
/// [`SLOW_US`], or an object waited over [`LATE_US`] for its drop. A
/// session without either says nothing.
fn line_said(longest_us: u64, longest_wait_us: u64) -> bool {
    longest_us > SLOW_US || longest_wait_us > LATE_US
}

/// The report's INFO line of the thread's drops over its last `window`
/// seconds, said only where [`line_said`]; the counts begin again at every
/// call.
pub(crate) fn line(window: f64) {
    let take = |c: &AtomicU64| c.swap(0, Relaxed);
    let [drops, micros, longest_us, slow, longest_wait_us, most_waiting, gives, wakes] =
        [&DROPS, &MICROS, &LONGEST_US, &SLOW, &LONGEST_WAIT_US, &MOST_WAITING, &GIVES, &WAKES].map(take);
    if !line_said(longest_us, longest_wait_us) {
        return;
    }
    let ms = |us: u64| format!("{:.1}", us as f64 / 1e3);
    tracing::info!(
        window_s = %format!("{window:.1}"),
        drops,
        total_ms = %ms(micros),
        longest_ms = %ms(longest_us),
        over_20ms = slow,
        longest_wait_ms = %ms(longest_wait_us),
        most_waiting,
        gives,
        wakes,
        dropped_in_place = IN_PLACE.load(Relaxed),
        drop_panics = PANICS.load(Relaxed),
        "release thread: host objects dropped off the threads that let them go since the last line, one over 20 ms \
         or waiting over 50 ms"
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

    /// Writes its number into a shared list where it is dropped: the order
    /// of drops.
    pub(crate) struct Noted(pub(crate) u32, pub(crate) Arc<Mutex<Vec<u32>>>);

    impl Drop for Noted {
        fn drop(&mut self) {
            self.1.lock().unwrap().push(self.0);
        }
    }

    /// A queue of a test's own, for the life of the test process.
    fn queue() -> &'static Queue {
        Box::leak(Box::new(Queue::new()))
    }

    /// Switched off (or not made), an object is dropped where it is given,
    /// before the call returns, and counted.
    #[test]
    fn off_an_object_is_dropped_here() {
        let (object, seen) = told();
        let before = IN_PLACE.load(Relaxed);
        release_to(queue(), false, object);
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
        // SAFETY: `Told` is `Send`.
        unsafe { release_retired([Box::new(a) as Box<dyn Any>, Box::new(b)].into_iter()) };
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

    /// A drop that panics is caught and counted; the thread lives on and
    /// drops what is given after it. On a queue of its own the drop that
    /// panicked is counted dropped too, so marks after it are reached.
    #[test]
    fn a_drop_that_panics_does_not_stop_the_drops_after_it() {
        struct Panics;
        impl Drop for Panics {
            fn drop(&mut self) {
                panic!("a test's object panics in its drop");
            }
        }
        let before = PANICS.load(Relaxed);
        release(Panics);
        let (object, seen) = told();
        release(object);
        assert_eq!(dropped_on(&seen).as_deref(), Some("vicity-release"));
        assert!(PANICS.load(Relaxed) > before);
        assert!(!QUEUE.ended.load(Acquire));
        assert!(running());

        let q = queue();
        std::thread::Builder::new().name("vicity-release-test".into()).spawn(move || run(q)).unwrap();
        let (object, seen) = told();
        give(q, [Box::new(Panics) as Box<dyn Any>, Box::new(Panics), Box::new(object)].into_iter());
        assert_eq!(dropped_on(&seen).as_deref(), Some("vicity-release-test"));
        let began = std::time::Instant::now();
        while progress_of(q)[1] < 3 && began.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(progress_of(q), [3, 3]);
        assert!(!q.ended.load(Acquire));
    }

    /// A give rings the thread only where it said it sleeps, and takes the
    /// word back: the gives after it ring nothing.
    #[test]
    fn a_give_rings_only_a_sleeping_thread_and_once() {
        let q = queue();
        let notes = Arc::new(Mutex::new(Vec::new()));
        let one = |n: u32| std::iter::once(Box::new(Noted(n, notes.clone())) as Box<dyn Any>);
        assert!(!put(q, one(1), 0));
        q.waiting().asleep = true;
        assert!(put(q, one(2), 0));
        assert!(!put(q, one(3), 0));
        assert!(!q.waiting().asleep);
        assert_eq!(q.waiting().parcels.len(), 3);
    }

    /// A thread of the test's own over a queue of its own: what four
    /// threads give at once is all dropped there, in each giver's order
    /// (no wake-up is lost to the word of [`Waiting::asleep`]), and counted.
    #[test]
    fn what_many_give_at_once_is_all_dropped_in_order() {
        let q = queue();
        std::thread::Builder::new().name("vicity-release-test".into()).spawn(move || run(q)).unwrap();
        let notes = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for giver in 0..4u32 {
                let notes = notes.clone();
                s.spawn(move || {
                    for i in 0..2_000u32 {
                        give(q, std::iter::once(Box::new(Noted(giver << 16 | i, notes.clone())) as Box<dyn Any>));
                        if i % 64 == 0 {
                            std::thread::yield_now();
                        }
                    }
                });
            }
        });
        let began = std::time::Instant::now();
        while progress_of(q)[1] < 8_000 && began.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(progress_of(q), [8_000, 8_000]);
        let notes = notes.lock().unwrap();
        assert_eq!(notes.len(), 8_000);
        for giver in 0..4u32 {
            let mine: Vec<u32> = notes.iter().filter(|&&n| n >> 16 == giver).map(|&n| n & 0xffff).collect();
            assert_eq!(mine, (0..2_000).collect::<Vec<_>>());
        }
    }

    /// Where the thread ends, what it took and what waits stay queued, in
    /// order, and the queue says it ended: all given is taken as gone by
    /// `crate::mips`' marks, a give that raced the end leaves its objects
    /// queued too, an object let go here is dropped at once, and the next
    /// burial's look drops what waited, in the order given, counted.
    #[test]
    fn where_the_thread_ends_the_next_burial_drops_what_waited() {
        let q = queue();
        let notes = Arc::new(Mutex::new(Vec::new()));
        let one = |n: u32| Box::new(Noted(n, notes.clone())) as Box<dyn Any>;
        give(q, [one(1), one(2), one(3), one(4)].into_iter());
        assert_eq!(progress_of(q), [4, 0]);
        after_end_in(q);
        assert!(notes.lock().unwrap().is_empty());
        // The thread took the first two and ended before it dropped them.
        let taken: VecDeque<Parcel> = q.waiting().parcels.drain(..2).collect();
        drop(Ends { q, taken });
        assert!(q.ended.load(Acquire));
        assert!(notes.lock().unwrap().is_empty());
        assert_eq!(q.waiting().parcels.len(), 4);
        assert_eq!(progress_of(q), [4, 4]);
        give(q, std::iter::once(one(5)));
        release_to(q, false, Noted(6, notes.clone()));
        assert_eq!(*notes.lock().unwrap(), [6]);
        after_end_in(q);
        assert_eq!(*notes.lock().unwrap(), [6, 1, 2, 3, 4, 5]);
        assert!(q.waiting().parcels.is_empty());
        assert_eq!(q.dropped.load(Acquire), 5);
        assert_eq!(progress_of(q), [5, 5]);
    }

    #[test]
    fn the_line_is_said_only_for_a_drop_over_20_ms_or_a_wait_over_50_ms() {
        assert!(!line_said(0, 0));
        assert!(!line_said(SLOW_US, LATE_US));
        assert!(line_said(SLOW_US + 1, 0));
        assert!(line_said(0, LATE_US + 1));
    }
}
