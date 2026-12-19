use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use super::{
    AMPLE, Ahead, CLOSED, DEFER_POLL, Due, Env, HEAP, IDLE_MS, Job, LET_GO_ROOM, MARGIN, QUIET_MS, RAM_FLOOR,
    RECLAIM_BOUND, Record, Ring, STALE_MS, Spares, Stamp, Tight, Why, card, due_with, ram, run, stop_making, switch_of,
    written,
};

const EASY: [Tight; 4] = [Tight { no_make: false, not_yet: false, let_go: false }; 4];
const UNKNOWN: [Option<bool>; 4] = [None; 4];
const NO_CUTS: [u64; 4] = [0; 4];

fn ample(kind: usize, is: bool) -> [Option<bool>; 4] {
    let mut a = UNKNOWN;
    a[kind] = Some(is);
    a
}

fn made(a: &mut Ahead<u32>, kind: usize, heap: u32, now: u64) {
    assert_eq!(a.next(now, EASY, UNKNOWN, NO_CUTS), Job::Make(kind));
    assert_eq!(a.made(kind, heap, now), None);
}

// The state machine, one step at a time.

#[test]
fn the_switch_is_off_unless_set_on() {
    assert!(!switch_of(None));
    for off in ["", "0", "off", "false", "no", "2", "maybe"] {
        assert!(!switch_of(Some(off)), "{off:?}");
    }
    for on in ["1", "on", "ON", " true\n", "yes"] {
        assert!(switch_of(Some(on)), "{on:?}");
    }
}

#[test]
fn with_no_spare_the_take_gets_none_and_nothing_is_wanted() {
    let mut a = Ahead::<u32>::new();
    assert_eq!(a.hand(0), None);
    assert_eq!(a.next(0, EASY, UNKNOWN, NO_CUTS), Job::Wait);
    assert_eq!(a.held_mask(), 0);
    assert_eq!(a.deaf_mask(0), 0);
}

#[test]
fn low_room_asks_for_one_spare_which_is_handed_over_once_and_refilled() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    assert!(!a.ask(0, false, 0), "asked once");
    assert_eq!(a.deaf_mask(0), 0b0001);
    made(&mut a, 0, 7, 10);
    assert_eq!(a.held_mask(), 0b0001);
    assert!(!a.ask(0, true, 11), "one held: no second");
    assert_eq!(a.next(20, EASY, UNKNOWN, NO_CUTS), Job::Wait, "at most one per kind");
    assert_eq!(a.hand(0), Some(7));
    assert_eq!(a.hand(0), None, "handed over once");
    assert_eq!(a.next(30, EASY, UNKNOWN, NO_CUTS), Job::Make(0), "the refill");
}

#[test]
fn kinds_are_apart() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(1, false, 0));
    made(&mut a, 1, 5, 0);
    assert_eq!(a.hand(0), None);
    assert_eq!(a.hand(2), None);
    assert_eq!(a.hand(1), Some(5));
}

#[test]
fn a_take_while_one_is_made_gets_none_and_the_heap_is_held_after() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    assert_eq!(a.next(0, EASY, UNKNOWN, NO_CUTS), Job::Make(0));
    assert!(a.in_flight());
    assert_eq!(a.hand(0), None, "being made: the take makes its own");
    assert!(!a.ask(0, true, 1), "being made: not asked again");
    assert_eq!(a.next(1, EASY, UNKNOWN, NO_CUTS), Job::Wait);
    assert_eq!(a.made(0, 3, 2), None);
    assert!(!a.in_flight());
    assert_eq!(a.hand(0), Some(3));
}

#[test]
fn a_heap_made_where_one_is_held_is_given_back_to_be_let_go_and_counted_until_released() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    made(&mut a, 0, 1, 0);
    a.slots[0].making = true;
    assert_eq!(a.made(0, 2, 1), Some(2));
    assert!(!a.slots[0].making);
    assert_eq!(a.letting_go, 1);
    assert!(a.in_flight());
    assert_eq!(a.hand(0), Some(1));
}

#[test]
fn short_memory_lets_spares_go_makes_none_and_quiets_low_room_asks_for_a_while() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    assert!(a.ask(1, false, 0));
    made(&mut a, 0, 1, 0);
    made(&mut a, 1, 2, 0);
    let mut tight = EASY;
    tight[1].let_go = true;
    assert_eq!(a.next(5, tight, UNKNOWN, NO_CUTS), Job::LetGo(vec![(1, 2, Why::Memory)]));
    assert_eq!(a.letting_go, 1);
    assert_eq!(a.hand(0), Some(1), "the other kind keeps its own");
    assert!(!a.ask(1, false, 6), "quiet");
    assert_eq!(a.deaf_mask(6) & 0b0010, 0b0010);
    assert_eq!(a.deaf_mask(5 + QUIET_MS) & 0b0010, 0, "the quiet ends");
    // Wanted (the refill of kind 0), but no room: dropped, and quiet.
    tight[0].no_make = true;
    assert_eq!(a.next(10, tight, UNKNOWN, NO_CUTS), Job::Wait);
    assert!(!a.slots[0].wanted);
    assert!(!a.ask(0, false, 11));
    assert!(a.ask(0, false, 10 + QUIET_MS), "asked again once the quiet is over");
    a.slots[0].wanted = false;
    a.slots[0].quiet_until = 100;
    assert!(a.ask(0, true, 12), "a heap made when due ends the quiet");
    assert_eq!(a.next(13, EASY, UNKNOWN, NO_CUTS), Job::Make(0));
}

#[test]
fn a_hand_over_ends_the_quiet() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    made(&mut a, 0, 1, 0);
    a.slots[0].quiet_until = 50;
    assert_eq!(a.hand(0), Some(1));
    assert_eq!(a.slots[0].quiet_until, 0);
}

#[test]
fn a_stop_lets_every_spare_go_and_nothing_more_is_made_or_handed() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    assert!(a.ask(3, false, 0));
    made(&mut a, 0, 1, 0);
    assert_eq!(a.next(0, EASY, UNKNOWN, NO_CUTS), Job::Make(3));
    let mut gone = a.stop();
    gone.sort();
    assert_eq!(gone, vec![(0, 1)]);
    assert_eq!(a.made(3, 4, 1), Some(4), "made after the stop: let go");
    assert_eq!(a.letting_go, 2);
    assert_eq!(a.hand(0), None);
    assert!(!a.ask(0, true, 2));
    assert_eq!(a.next(2, EASY, UNKNOWN, NO_CUTS), Job::Exit);
    assert_eq!(a.deaf_mask(2), 0b1111);
}

#[test]
fn a_failed_make_can_be_asked_again() {
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(2, false, 0));
    assert_eq!(a.next(0, EASY, UNKNOWN, NO_CUTS), Job::Make(2));
    a.failed(2);
    assert!(a.ask(2, false, 1));
    assert_eq!(a.next(1, EASY, UNKNOWN, NO_CUTS), Job::Make(2));
}

#[test]
fn heaps_not_made_stop_the_thread_after_three_more_tries_or_at_once_on_removal() {
    assert!(!stop_making(1, false));
    assert!(!stop_making(3, false));
    assert!(stop_making(4, false));
    assert!(stop_making(1, true));
}

// Idle (review: low).

#[test]
fn a_spare_of_a_kind_with_no_take_for_a_minute_is_let_go_whatever_its_room() {
    // A one-heap kind gone idle: 128 MiB free (never AMPLE), then none after the pools trim.
    let mut a = Ahead::<u32>::new();
    let mut cuts = [5, 0, 0, 0];
    assert!(a.ask(0, false, 0));
    assert_eq!(a.next(1_000, EASY, UNKNOWN, cuts), Job::Make(0));
    assert_eq!(a.made(0, 9, 1_000), None);
    for t in (1_000..1_000 + IDLE_MS).step_by(250) {
        assert_eq!(a.next(t, EASY, ample(0, false), cuts), Job::Wait, "{t}");
    }
    assert_eq!(a.next(1_000 + IDLE_MS, EASY, ample(0, false), cuts), Job::LetGo(vec![(0, 9, Why::Idle)]));
    // A kind that takes keeps it.
    let mut a = Ahead::<u32>::new();
    assert!(a.ask(0, false, 0));
    assert_eq!(a.next(0, EASY, UNKNOWN, cuts), Job::Make(0));
    assert_eq!(a.made(0, 9, 0), None);
    for t in (0..5 * IDLE_MS).step_by(1_000) {
        cuts[0] += 1;
        assert_eq!(a.next(t, EASY, ample(0, false), cuts), Job::Wait, "{t}");
    }
    assert_eq!(a.held_mask(), 1);
}

#[test]
fn a_spare_made_for_a_kind_long_idle_gets_a_fresh_minute() {
    let mut a = Ahead::<u32>::new();
    assert_eq!(a.next(0, EASY, UNKNOWN, [1, 0, 0, 0]), Job::Wait);
    assert!(a.ask(0, true, 10 * IDLE_MS));
    assert_eq!(a.next(10 * IDLE_MS, EASY, UNKNOWN, [1, 0, 0, 0]), Job::Make(0));
    assert_eq!(a.made(0, 4, 10 * IDLE_MS), None);
    assert_eq!(a.next(10 * IDLE_MS + 1, EASY, UNKNOWN, [1, 0, 0, 0]), Job::Wait, "not let go at once");
    assert_eq!(a.next(11 * IDLE_MS, EASY, UNKNOWN, [1, 0, 0, 0]), Job::LetGo(vec![(0, 4, Why::Idle)]));
}

#[test]
fn ample_room_must_be_seen_at_every_look_for_a_minute() {
    let mut a = Ahead::<u32>::new();
    let mut cuts = [0; 4];
    assert!(a.ask(0, false, 0));
    assert_eq!(a.next(0, EASY, UNKNOWN, cuts), Job::Make(0));
    assert_eq!(a.made(0, 9, 0), None);
    // A minute of looks with POOLS busy (unknown), then one ample look: not let go at once.
    for t in (0..IDLE_MS).step_by(250) {
        cuts[0] += 1;
        assert_eq!(a.next(t, EASY, UNKNOWN, cuts), Job::Wait);
    }
    cuts[0] += 1;
    assert_eq!(a.next(IDLE_MS + 10, EASY, ample(0, true), cuts), Job::Wait, "one ample look");
    // A short look restarts the minute.
    cuts[0] += 1;
    assert_eq!(a.next(IDLE_MS + 30_000, EASY, ample(0, false), cuts), Job::Wait);
    cuts[0] += 1;
    assert_eq!(a.next(IDLE_MS + 30_001, EASY, ample(0, true), cuts), Job::Wait);
    cuts[0] += 1;
    assert_eq!(a.next(2 * IDLE_MS + 30_000, EASY, ample(0, true), cuts), Job::Wait);
    cuts[0] += 1;
    assert_eq!(a.next(2 * IDLE_MS + 30_001, EASY, ample(0, true), cuts), Job::LetGo(vec![(0, 9, Why::Idle)]));
    assert!(AMPLE > HEAP);
}

// Fail closed (review: high 2).

fn look(asked_ms: u64, room: Option<u64>) -> Option<Stamp> {
    Some(Stamp { asked_ms, room, heaps: 0, textures: 0 })
}

const NONE_GROWN: (u64, u64) = (0, 0);
const NOT_YET: Tight = Tight { no_make: false, not_yet: true, let_go: false };

#[test]
fn a_card_reading_missing_or_stale_makes_nothing_and_keeps_nothing() {
    assert_eq!(card(None, NONE_GROWN, 0), CLOSED, "no look yet");
    assert_eq!(card(look(10, None), NONE_GROWN, 10), CLOSED, "the system reports no figures (a failed query)");
    let roomy = Some(HEAP + MARGIN);
    assert_eq!(card(look(100, roomy), NONE_GROWN, 100), Tight::default(), "fresh and roomy");
    assert_eq!(card(look(100, roomy), NONE_GROWN, 100 + STALE_MS), Tight::default(), "still fresh at the bound");
    assert_eq!(card(look(100, roomy), NONE_GROWN, 101 + STALE_MS), CLOSED, "asked past the bound: stale");
    assert_eq!(card(look(200, roomy), NONE_GROWN, 150), Tight::default(), "asked after the thread read its clock");
}

#[test]
fn a_card_spare_needs_a_heap_plus_margin_and_one_held_goes_when_the_room_or_the_budget_shrinks() {
    let at = |room: u64| card(look(0, Some(room)), NONE_GROWN, 0);
    assert_eq!(at(HEAP + MARGIN - 1), Tight { no_make: true, not_yet: true, let_go: false });
    assert_eq!(at(LET_GO_ROOM), Tight { no_make: true, not_yet: true, let_go: false });
    // A budget cut: the next look's room falls under the line.
    assert_eq!(at(LET_GO_ROOM - 1), CLOSED);
    assert_eq!(at(0), CLOSED);
    // The first review's case: 8,192 MiB budget, 7,680 target, 7,552 used: 128 MiB room.
    assert_eq!(at(128 << 20), CLOSED);
}

/// Re-review of r2, probe 2: the thread starts 10 s after a good look (8,192 MiB budget, 7,680 target, 7,040 used:
/// 640 MiB of room, just a heap plus the margin). r2 dated the look from when the thread first saw its count and
/// made a spare on it; now the look's own time says it is stale.
#[test]
fn stale_at_startup() {
    let at_look = Some(640 << 20);
    assert_eq!(HEAP + MARGIN, 640 << 20);
    assert_eq!(card(look(0, at_look), NONE_GROWN, 10_000), CLOSED);
    // Through the thread's loop: asked for a spare at once, it makes none on that look, and does on a fresh one.
    for (asked_ms, made) in [(0, 0), (10_000, 1)] {
        let alloc = Alloc::new(8);
        let spares = Spares::<Token>::new();
        spares.ask_demand(0);
        let env = Scripted::new(&alloc, 10_000, Some(Stamp { asked_ms, room: at_look, heaps: 0, textures: 0 }));
        env.quit_after.store(20, SeqCst);
        run(&spares, &env, Duration::from_millis(1));
        assert_eq!(env.made.load(SeqCst), made, "look asked at {asked_ms} ms, the thread at 10,000 ms");
    }
}

/// Re-review of r2, finding 2's second case: a look that asked the system before a spare was made and was published
/// after it. r2 took a look published after the spare as counting it; now what grew since the look asked (the heaps
/// counted before it asked, the streamed textures' heaps' bytes then) is taken off its room.
#[test]
fn a_look_that_asked_before_heaps_were_made_or_textures_grew_takes_them_off_its_room() {
    let base = 1 << 30;
    let l = Some(Stamp { asked_ms: 100, room: Some(HEAP + MARGIN), heaps: 4, textures: base });
    assert_eq!(card(l, (4, base), 110), Tight::default(), "nothing grew since it asked");
    assert_eq!(card(l, (5, base), 110), NOT_YET, "a heap made since: not yet, until a look counts it");
    assert_eq!(
        card(l, (4, base + (400 << 20)), 110),
        Tight { no_make: false, not_yet: true, let_go: true },
        "the textures' heaps grew 400 MiB since: 240 MiB left, a spare held goes"
    );
    // The review's figures: use 7,040 MiB at the look, 8,128 MiB since (1,088 MiB grown).
    assert_eq!(
        card(l, (4, base + (1_088 << 20)), 110),
        Tight { no_make: false, not_yet: true, let_go: true }
    );
    // Textures given back since are not counted as room.
    assert_eq!(card(l, (4, base - (512 << 20)), 110), Tight::default());
}

#[test]
fn the_pcs_memory_unread_or_short_makes_nothing_and_keeps_nothing() {
    assert_eq!(ram(None), CLOSED, "unread (a failed query)");
    assert_eq!(ram(Some(RAM_FLOOR + HEAP)), Tight::default());
    assert_eq!(ram(Some(RAM_FLOOR + HEAP - 1)), Tight { no_make: true, not_yet: true, let_go: false });
    assert_eq!(ram(Some(RAM_FLOOR - 1)), CLOSED);
}

// Real threads (review: high 1 and the stress test). A fake allocator stands for the driver.

/// A heap of the fake allocator.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Token(u64);

/// Room for `room` heaps; makes [`Token`]s, each only once.
struct Alloc {
    room: AtomicI64,
    next: AtomicU64,
}

impl Alloc {
    fn new(room: i64) -> Self {
        Alloc { room: AtomicI64::new(room), next: AtomicU64::new(1) }
    }
    fn create(&self) -> Option<Token> {
        if self.room.fetch_sub(1, SeqCst) > 0 {
            Some(Token(self.next.fetch_add(1, SeqCst)))
        } else {
            self.room.fetch_add(1, SeqCst);
            None
        }
    }
    fn release(&self, _: Token) {
        self.room.fetch_add(1, SeqCst);
    }
}

/// 2c179cd's take, for the same scenarios: the spare if one is published and
/// the lock is free, else one creation, else refused.
fn old_take(spares: &Spares<Token>, kind: usize, alloc: &Alloc) -> Option<Token> {
    if let Ok(Some(t)) = spares.hand_over(kind, 0) {
        return Some(t);
    }
    alloc.create()
}

/// The spares' thread as far as `Job::Make` of `kind`, the heap made from `alloc` and not yet given to the spares.
fn begin_make(spares: &Spares<Token>, kind: usize, alloc: &Alloc) -> Token {
    assert!(spares.ask_low(kind));
    let job = spares.step(0, false, EASY, UNKNOWN, NO_CUTS, Duration::ZERO);
    assert_eq!(job, Job::Make(kind));
    alloc.create().expect("the spare takes the last room")
}

#[test]
fn a_spare_being_made_with_the_last_room_is_taken_by_the_take_whose_creation_failed() {
    // Room for one heap. The spares' thread makes it; before it is published, a take of the same kind
    // finds no spare and no room. 2c179cd refuses the kind for good here.
    for old in [true, false] {
        let alloc = Alloc::new(1);
        let spares = Spares::<Token>::new();
        let made_it = Barrier::new(2);
        let failed_once = Barrier::new(2);
        let got = std::thread::scope(|s| {
            s.spawn(|| {
                let heap = begin_make(&spares, 0, &alloc);
                made_it.wait();
                failed_once.wait();
                std::thread::sleep(Duration::from_millis(20));
                assert_eq!(spares.made(0, heap, 1), None);
            });
            made_it.wait();
            if old {
                let got = old_take(&spares, 0, &alloc);
                failed_once.wait();
                return got.map_or(Due::Refused, |t| Due::Heap(t, true));
            }
            assert_eq!(spares.hand_over(0, 0), Ok(None), "not published yet");
            let mut first = true;
            let create = || {
                let made = alloc.create();
                if first {
                    first = false;
                    assert!(made.is_none());
                    failed_once.wait();
                }
                made
            };
            due_with(&spares, 0, true, 0, RECLAIM_BOUND, create, || true, |_, t| alloc.release(t))
        });
        if old {
            assert_eq!(got, Due::Refused, "2c179cd: refused although a spare holds the room");
        } else {
            let Due::Heap(heap, made_here) = got else { panic!("the spare's heap: {got:?}") };
            assert_eq!(heap, Token(1));
            assert!(!made_here, "no second creation: the spare itself");
            assert!(spares.lock().stopped, "spares stop after a failed creation");
        }
    }
}

#[test]
fn a_take_that_finds_the_lock_busy_and_no_room_waits_and_takes_the_spare() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let heap = begin_make(&spares, 0, &alloc);
    assert_eq!(spares.made(0, heap, 0), None);
    let locked = Barrier::new(2);
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            let guard = spares.lock();
            locked.wait();
            std::thread::sleep(Duration::from_millis(30));
            drop(guard);
        });
        locked.wait();
        assert_eq!(spares.hand_over(0, 0), Err(()), "busy");
        due_with(&spares, 0, true, 0, RECLAIM_BOUND, || alloc.create(), || true, |_, t| alloc.release(t))
    });
    assert_eq!(got, Due::Heap(Token(1), false));
}

#[test]
fn another_kinds_spare_holding_the_last_room_is_let_go_and_the_creation_tried_again() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let heap = begin_make(&spares, 1, &alloc);
    assert_eq!(spares.made(1, heap, 0), None);
    assert_eq!(old_take(&spares, 0, &alloc), None, "2c179cd: refused");
    let got = due_with(&spares, 0, true, 0, RECLAIM_BOUND, || alloc.create(), || true, |_, t| alloc.release(t));
    assert_eq!(got, Due::Heap(Token(2), true), "made after the spare was let go");
    assert_eq!(spares.lock().letting_go, 0);
}

#[test]
fn a_spare_being_let_go_by_the_thread_is_waited_for_before_the_second_creation() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let heap = begin_make(&spares, 2, &alloc);
    assert_eq!(spares.made(2, heap, 0), None);
    // The thread takes it out to let it go (memory short) but has not released it yet.
    let mut tight = EASY;
    tight[2].let_go = true;
    let Job::LetGo(mut gone) = spares.step(1, false, tight, UNKNOWN, NO_CUTS, Duration::ZERO) else { panic!() };
    let (_, heap, _) = gone.pop().unwrap();
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            alloc.release(heap);
            spares.released(1);
        });
        due_with(&spares, 0, true, 0, RECLAIM_BOUND, || alloc.create(), || true, |_, t| alloc.release(t))
    });
    assert_eq!(got, Due::Heap(Token(2), true));
}

#[test]
fn with_spares_off_a_failed_creation_is_refused_at_once_as_on_main() {
    let alloc = Alloc::new(0);
    let spares = Spares::<Token>::new();
    let mut tries = 0;
    let got = due_with(
        &spares,
        0,
        false,
        0,
        RECLAIM_BOUND,
        || {
            tries += 1;
            alloc.create()
        },
        || true,
        |_, t| alloc.release(t),
    );
    assert_eq!(got, Due::Refused);
    assert_eq!(tries, 1);
    assert!(!spares.lock().stopped);
}

#[test]
fn with_spares_on_and_no_memory_anywhere_the_kind_is_still_refused() {
    let alloc = Alloc::new(0);
    let spares = Spares::<Token>::new();
    assert_eq!(
        due_with(&spares, 0, true, 0, RECLAIM_BOUND, || alloc.create(), || true, |_, t| alloc.release(t)),
        Due::Refused,
        "nothing was in flight: refused for good, as on main"
    );
}

/// A test's side of the spares' thread: the fake allocator, a clock, a flag for device removal.
struct TestEnv<'a> {
    alloc: &'a Alloc,
    start: Instant,
    gone: &'a AtomicBool,
    quit: &'a AtomicBool,
    made: &'a AtomicUsize,
    let_go: &'a AtomicUsize,
    ended: &'a AtomicBool,
    /// Memory short every other 3 ms: spares let go for memory, and none made meanwhile.
    flap: bool,
}

impl TestEnv<'_> {
    fn short(&self) -> bool {
        self.flap && (self.now() / 3) % 2 == 1
    }
}

impl Env<Token> for TestEnv<'_> {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn gone(&self) -> bool {
        self.gone.load(SeqCst)
    }
    fn card(&self) -> Option<Stamp> {
        // A fresh look every millisecond, roomy unless short.
        Some(Stamp { asked_ms: self.now(), room: Some(if self.short() { 0 } else { 64 << 30 }), heaps: 0, textures: 0 })
    }
    fn card_grown(&self) -> (u64, u64) {
        (0, 0)
    }
    fn ram_free(&self) -> Option<u64> {
        Some(if self.short() { 0 } else { 64 << 30 })
    }
    fn free_bytes(&self, _: usize) -> Option<u64> {
        Some(0)
    }
    fn cuts(&self) -> [u64; 4] {
        [self.now(); 4]
    }
    fn create(&self, _: usize) -> Option<Token> {
        let t = self.alloc.create();
        if t.is_some() {
            self.made.fetch_add(1, SeqCst);
        }
        t
    }
    fn let_go(&self, _: usize, heap: Token, _: Why) {
        self.alloc.release(heap);
        self.let_go.fetch_add(1, SeqCst);
    }
    fn pause(&self) {}
    fn ended(&self, _: bool, _: bool) {
        self.ended.store(true, SeqCst);
    }
    fn quit(&self) -> bool {
        self.quit.load(SeqCst)
    }
}

/// Takers that each hold at most one heap at a time, with room for that many plus `extra` (so main never
/// fails), against the real thread loop making and letting go spares (memory flapping where `flap`), then
/// device removal. No take may be refused, no heap may reach two owners, and every heap ends released.
/// Says the spares made, handed over and let go.
fn stress(remove_device_after: Option<usize>, seed: u64, extra: i64, flap: bool) -> [usize; 3] {
    const TAKERS: usize = 4;
    const ROUNDS: usize = 1_500;
    let alloc = Alloc::new(TAKERS as i64 + extra);
    let spares = Spares::<Token>::new();
    let (gone, quit, ended) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
    let (made, let_go) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let seen = Mutex::new(HashSet::new());
    let (handed, refused, rounds) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let env = TestEnv {
        alloc: &alloc,
        start: Instant::now(),
        gone: &gone,
        quit: &quit,
        made: &made,
        let_go: &let_go,
        ended: &ended,
        flap,
    };
    std::thread::scope(|s| {
        s.spawn(|| run(&spares, &env, Duration::from_millis(1)));
        let mut takers = Vec::new();
        for t in 0..TAKERS {
            let (spares, alloc, seen, handed, refused, rounds, gone) =
                (&spares, &alloc, &seen, &handed, &refused, &rounds, &gone);
            takers.push(s.spawn(move || {
                let mut x = seed ^ (t as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                for _ in 0..ROUNDS {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let kind = (x % 4) as usize;
                    if x % 3 == 0 && spares.ask_low(kind) {
                        spares.wake.notify_one();
                    }
                    let heap = match spares.hand_over(kind, 0) {
                        Ok(Some(h)) => {
                            handed.fetch_add(1, SeqCst);
                            Some(h)
                        }
                        _ => match due_with(spares, kind, true, 0, RECLAIM_BOUND, || alloc.create(), || true, |_, h| {
                            alloc.release(h)
                        }) {
                            Due::Heap(h, _) => Some(h),
                            Due::Refused | Due::NotNow => None,
                        },
                    };
                    match heap {
                        Some(h) => {
                            assert!(seen.lock().unwrap().insert(h.0), "heap {} reached two owners", h.0);
                            if x % 5 == 0 {
                                std::thread::yield_now();
                            }
                            if x % 7 == 0 {
                                // Time for the thread to refill and let go.
                                std::thread::sleep(Duration::from_micros(200));
                            }
                            alloc.release(h);
                        }
                        None => {
                            refused.fetch_add(1, SeqCst);
                        }
                    }
                    let n = rounds.fetch_add(1, SeqCst) + 1;
                    if remove_device_after.is_some_and(|at| n == at) {
                        gone.store(true, SeqCst);
                    }
                }
            }));
        }
        for t in takers {
            t.join().unwrap();
        }
        quit.store(true, SeqCst);
        spares.wake.notify_all();
    });
    assert_eq!(refused.load(SeqCst), 0, "a take refused that main would not have refused");
    // What the spares still hold goes back; then every heap is released.
    let held = spares.lock().stop();
    let n = held.len();
    for (_, h) in held {
        alloc.release(h);
    }
    spares.released(n);
    let a = spares.lock();
    assert_eq!(a.letting_go, 0);
    assert!(!a.in_flight());
    drop(a);
    assert_eq!(alloc.room.load(SeqCst), TAKERS as i64 + extra, "every heap released once");
    if remove_device_after.is_some() {
        assert!(ended.load(SeqCst), "the thread ended on removal");
    }
    let counts = [made.load(SeqCst), handed.load(SeqCst), let_go.load(SeqCst)];
    eprintln!(
        "stress (extra {extra}, flap {flap}, removal {remove_device_after:?}, seed {seed}): spares made {}, handed over \
         {}, let go {}, rounds {}",
        counts[0],
        counts[1],
        counts[2],
        rounds.load(SeqCst)
    );
    counts
}

/// Runs `f` on its own thread and fails if it takes longer than `limit` (a deadlock).
fn within(limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (send, recv) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        f();
        let _ = send.send(());
    });
    match recv.recv_timeout(limit) {
        Ok(()) => thread.join().unwrap(),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            if let Err(e) = thread.join() {
                std::panic::resume_unwind(e);
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("no end within {limit:?}: deadlock"),
    }
}

#[test]
fn stress_hand_over_against_making_and_letting_go_never_refuses_or_doubles_a_heap() {
    let seeds = Arc::new([1u64, 0xDEAD_BEEF, 42]);
    within(Duration::from_secs(60), move || {
        for &seed in seeds.iter() {
            stress(None, seed, 0, false);
        }
    });
}

#[test]
fn stress_with_room_and_flapping_memory_makes_hands_over_and_lets_go_spares_all_at_once() {
    within(Duration::from_secs(60), || {
        let mut sum = [0; 3];
        for seed in [3, 5, 9] {
            let c = stress(None, seed, 6, true);
            for i in 0..3 {
                sum[i] += c[i];
            }
        }
        assert!(sum[0] > 0, "the thread made spares");
        stress(Some(2_000), 13, 6, true);
    });
}

#[test]
fn stress_with_device_removal_midway_ends_the_thread_and_releases_everything() {
    within(Duration::from_secs(60), || {
        stress(Some(1_000), 7, 0, false);
        stress(Some(10), 11, 0, false);
    });
}

// Re-review of r2.

/// A thread's side scripted by the test: a set clock, look and growth, the fake allocator; quits after
/// `quit_after` loops.
struct Scripted<'a> {
    alloc: &'a Alloc,
    now: AtomicU64,
    look: Mutex<Option<Stamp>>,
    grown: Mutex<(u64, u64)>,
    gone: AtomicBool,
    made: AtomicUsize,
    let_go: Mutex<Vec<(usize, Why)>>,
    quit_after: AtomicUsize,
}

impl<'a> Scripted<'a> {
    fn new(alloc: &'a Alloc, now: u64, look: Option<Stamp>) -> Self {
        Scripted {
            alloc,
            now: AtomicU64::new(now),
            look: Mutex::new(look),
            grown: Mutex::new((0, 0)),
            gone: AtomicBool::new(false),
            made: AtomicUsize::new(0),
            let_go: Mutex::new(Vec::new()),
            quit_after: AtomicUsize::new(usize::MAX),
        }
    }
}

impl Env<Token> for Scripted<'_> {
    fn now(&self) -> u64 {
        self.now.load(SeqCst)
    }
    fn gone(&self) -> bool {
        self.gone.load(SeqCst)
    }
    fn card(&self) -> Option<Stamp> {
        *self.look.lock().unwrap()
    }
    fn card_grown(&self) -> (u64, u64) {
        *self.grown.lock().unwrap()
    }
    fn ram_free(&self) -> Option<u64> {
        Some(64 << 30)
    }
    fn free_bytes(&self, _: usize) -> Option<u64> {
        None
    }
    fn cuts(&self) -> [u64; 4] {
        [0; 4]
    }
    fn create(&self, _: usize) -> Option<Token> {
        let t = self.alloc.create();
        if t.is_some() {
            self.made.fetch_add(1, SeqCst);
        }
        t
    }
    fn let_go(&self, kind: usize, heap: Token, why: Why) {
        self.alloc.release(heap);
        self.let_go.lock().unwrap().push((kind, why));
    }
    fn pause(&self) {}
    fn ended(&self, _: bool, _: bool) {}
    fn quit(&self) -> bool {
        self.quit_after.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_err()
    }
}

/// `crate::heaps::take` over `due_with`, with its refusal latch: refused for good on [`Due::Refused`] only, as
/// `heaps.rs` does (`Due::NotNow` leaves this take with none and the latch open).
fn take_latched(spares: &Spares<Token>, kind: usize, bound: Duration, alloc: &Alloc, refused: &mut bool) -> Option<Token> {
    if *refused {
        return None;
    }
    if let Ok(Some(t)) = spares.hand_over(kind, 0) {
        return Some(t);
    }
    match due_with(spares, kind, true, 0, bound, || alloc.create(), || true, |_, t| alloc.release(t)) {
        Due::Heap(t, _) => Some(t),
        Due::NotNow => None,
        Due::Refused => {
            *refused = true;
            None
        }
    }
}

/// Re-review of r2, probe 1 (high 1): the thread makes a spare with the last room and is held up past the wait's
/// bound before publishing it. r2: both tries failed, the kind was refused for good, and the late spare was let go
/// (main would have had the heap). Now: this take gets none with the kind not refused; the late spare is let go
/// and the kind's next take gets a heap.
#[test]
fn timeout_before_publish() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let bound = Duration::from_millis(40);
    let mut refused = false;
    let made_it = Barrier::new(2);
    std::thread::scope(|s| {
        s.spawn(|| {
            let heap = begin_make(&spares, 0, &alloc);
            made_it.wait();
            std::thread::sleep(bound * 5);
            // Late: the spares stopped meanwhile, so it comes back to be let go (as `run` does, `Why::Extra`).
            let back = spares.made(0, heap, 1).expect("given back: the spares stopped");
            alloc.release(back);
            spares.released(1);
        });
        made_it.wait();
        let began = Instant::now();
        assert_eq!(
            due_with(&spares, 0, true, 0, bound, || alloc.create(), || true, |_, t| alloc.release(t)),
            Due::NotNow,
            "r2 said None here, which refused the kind for good"
        );
        assert!(began.elapsed() < bound * 4, "the take waits about the bound, not for the spare");
        assert!(spares.lock().stopped);
    });
    assert_eq!(take_latched(&spares, 0, bound, &alloc, &mut refused), Some(Token(2)), "the next take gets a heap");
    assert!(!refused);
    assert_eq!(spares.lock().letting_go, 0);
}

/// High 1, the same for a spare being let go by the thread when the wait runs out: not refused, and the next take
/// gets a heap once it is released.
#[test]
fn a_release_held_up_past_the_bound_leaves_the_kind_open() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let heap = begin_make(&spares, 2, &alloc);
    assert_eq!(spares.made(2, heap, 0), None);
    let mut tight = EASY;
    tight[2].let_go = true;
    let Job::LetGo(mut gone) = spares.step(1, false, tight, UNKNOWN, NO_CUTS, Duration::ZERO) else { panic!() };
    let (_, heap, _) = gone.pop().unwrap();
    let bound = Duration::from_millis(30);
    let mut refused = false;
    assert_eq!(take_latched(&spares, 0, bound, &alloc, &mut refused), None);
    assert!(!refused, "a release in flight: not refused");
    alloc.release(heap);
    spares.released(1);
    assert_eq!(take_latched(&spares, 0, bound, &alloc, &mut refused), Some(Token(2)));
    // With nothing in flight and no room anywhere, the kind is refused as on main.
    let mut refused = false;
    assert_eq!(take_latched(&spares, 1, bound, &alloc, &mut refused), None);
    assert!(refused, "nothing in flight: refused for good");
}

/// Re-review of r2, finding 3: the device is removed before the thread looks again, a take's creation fails, and
/// the take-back must neither hand out this kind's spare (a heap of a removed device) nor try again; every spare
/// is let go.
#[test]
fn a_take_back_after_device_removal_hands_out_nothing_and_lets_every_spare_go() {
    let alloc = Alloc::new(2);
    let spares = Spares::<Token>::new();
    for kind in [0, 1] {
        let heap = begin_make(&spares, kind, &alloc);
        assert_eq!(spares.made(kind, heap, 0), None);
    }
    // `hand_over` sees the removal first and hands nothing (`crate::spareheap::hand_over`); the creation fails.
    let removed = AtomicBool::new(true);
    let mut tries = 0;
    let got = due_with(
        &spares,
        0,
        true,
        0,
        RECLAIM_BOUND,
        || {
            tries += 1;
            if removed.load(SeqCst) { None } else { alloc.create() }
        },
        || !removed.load(SeqCst),
        |_, t| alloc.release(t),
    );
    assert_eq!(got, Due::Refused, "r2 handed this kind's spare to the take here");
    assert_eq!(tries, 1, "no second creation on a removed device");
    assert_eq!(alloc.room.load(SeqCst), 2, "both spares let go");
    let a = spares.lock();
    assert!(a.stopped);
    assert_eq!((a.letting_go, a.held_mask()), (0, 0));
}

/// Finding 3: the device is removed while the take waits for a spare being made; the spare published after the
/// removal is let go, not installed.
#[test]
fn a_removal_during_the_wait_lets_the_late_spare_go() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let removed = AtomicBool::new(false);
    let made_it = Barrier::new(2);
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            let heap = begin_make(&spares, 0, &alloc);
            made_it.wait();
            std::thread::sleep(Duration::from_millis(20));
            removed.store(true, SeqCst);
            assert_eq!(spares.made(0, heap, 1), None, "published: the spares were draining, not stopped");
        });
        made_it.wait();
        due_with(&spares, 0, true, 0, RECLAIM_BOUND, || alloc.create(), || !removed.load(SeqCst), |_, t| alloc.release(t))
    });
    assert_eq!(got, Due::Refused);
    assert_eq!(alloc.room.load(SeqCst), 1, "the late spare let go");
    assert_eq!(spares.lock().letting_go, 0);
}

/// Re-review of r2, finding 5: a spare handed over before the next look asks for the refill; the look the thread
/// has then asked before that spare was made. r2 dropped the refill and quieted the kind for five seconds; now it
/// stays wanted, the thread looks again within a frame, and makes it from the next look that has the room.
#[test]
fn a_refill_asked_before_the_next_look_waits_for_it_and_is_not_dropped() {
    let mut a = Ahead::<u32>::new();
    let first = Some(Stamp { asked_ms: 0, room: Some(HEAP + MARGIN), heaps: 0, textures: 0 });
    assert!(a.ask(0, false, 0));
    assert_eq!(a.next(10, [card(first, (0, 0), 10), EASY[1], EASY[2], EASY[3]], UNKNOWN, NO_CUTS), Job::Make(0));
    assert_eq!(a.made(0, 1, 12), None);
    // Handed over at once: the refill is wanted; the look is still the first one, the spare made since.
    assert_eq!(a.hand(0), Some(1));
    let tight = [card(first, (1, 0), 14), EASY[1], EASY[2], EASY[3]];
    assert_eq!(tight[0], NOT_YET);
    assert_eq!(a.next(14, tight, UNKNOWN, NO_CUTS), Job::Wait);
    assert!(a.slots[0].wanted, "still wanted");
    assert_eq!(a.slots[0].quiet_until, 0, "not quiet");
    assert!(a.waiting());
    // The next frame's look counts the spare and has room: the refill is made.
    let next = Some(Stamp { asked_ms: 20, room: Some(1 << 30), heaps: 1, textures: 0 });
    assert_eq!(a.next(25, [card(next, (1, 0), 25), EASY[1], EASY[2], EASY[3]], UNKNOWN, NO_CUTS), Job::Make(0));
    // A next look with too little room drops it, and the kind is quiet.
    assert_eq!(a.made(0, 2, 26), None);
    assert_eq!(a.hand(0), Some(2));
    let short = Some(Stamp { asked_ms: 30, room: Some(HEAP), heaps: 2, textures: 0 });
    assert_eq!(a.next(31, [card(short, (2, 0), 31), EASY[1], EASY[2], EASY[3]], UNKNOWN, NO_CUTS), Job::Wait);
    assert!(!a.slots[0].wanted);
    assert_eq!(a.slots[0].quiet_until, 31 + QUIET_MS);
}

/// Finding 5: while a refill waits for a look, the thread sleeps no longer than [`DEFER_POLL`], whatever its poll.
#[test]
fn a_waiting_refill_is_looked_at_again_within_the_short_poll() {
    let spares = Spares::<Token>::new();
    assert!(spares.ask_low(0));
    let mut tight = EASY;
    tight[0] = NOT_YET;
    let began = Instant::now();
    assert_eq!(spares.step(0, false, tight, UNKNOWN, NO_CUTS, Duration::from_secs(30)), Job::Wait);
    assert!(began.elapsed() < Duration::from_secs(5), "slept {:?} (short poll {DEFER_POLL:?})", began.elapsed());
    assert!(spares.lock().slots[0].wanted);
    assert_eq!(spares.step(1, false, EASY, UNKNOWN, NO_CUTS, Duration::ZERO), Job::Make(0));
}

/// Ends the thread loop of a test when dropped, also when the test fails (else the scope would wait for it).
struct EndLoop<'a> {
    stop: &'a AtomicBool,
    quit_after: &'a AtomicUsize,
    spares: &'a Spares<Token>,
}

impl Drop for EndLoop<'_> {
    fn drop(&mut self) {
        self.quit_after.store(0, SeqCst);
        self.stop.store(true, SeqCst);
        self.spares.wake.notify_all();
    }
}

/// Finding 5 through the thread's loop: a spare made from a look, handed over before the next look; the thread
/// makes the refill once a look counts the first spare, not five seconds later.
#[test]
fn the_thread_refills_after_the_next_look() {
    within(Duration::from_secs(60), || {
        let alloc = Alloc::new(8);
        let spares = Spares::<Token>::new();
        let first_look = Stamp { asked_ms: 1_000, room: Some(HEAP + MARGIN), heaps: 0, textures: 0 };
        let env = Scripted::new(&alloc, 1_000, Some(first_look));
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(SeqCst) {
                    run(&spares, &env, Duration::from_millis(1));
                }
            });
            let _end = EndLoop { stop: &stop, quit_after: &env.quit_after, spares: &spares };
            spares.ask_demand(0);
            spares.wake.notify_one();
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let began = Instant::now();
                while !done() {
                    assert!(began.elapsed() < Duration::from_secs(10), "{what}");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            wait("the first spare", &|| spares.held.load(SeqCst) & 1 == 1);
            *env.grown.lock().unwrap() = (1, 0);
            let first = spares.hand_over(0, 0).unwrap().unwrap();
            spares.wake.notify_one();
            std::thread::sleep(Duration::from_millis(30));
            assert_eq!(env.made.load(SeqCst), 1, "no refill from the look that asked before the first spare");
            assert!(spares.lock().slots[0].wanted, "the refill is still wanted");
            // The next look: the first spare counted, room for another.
            *env.look.lock().unwrap() = Some(Stamp { asked_ms: 1_000, room: Some(1 << 30), heaps: 1, textures: 0 });
            wait("the refill", &|| env.made.load(SeqCst) == 2);
            alloc.release(first);
        });
        let held = spares.lock().stop();
        for (_, h) in held {
            alloc.release(h);
        }
        assert_eq!(alloc.room.load(SeqCst), 8);
    });
}

// The ring of events (finding 4).

fn fields(n: u64) -> [u64; 4] {
    [n, n.wrapping_mul(3), n.wrapping_mul(5) ^ 0xA5A5, !n]
}

fn drained<const N: usize>(ring: &Ring<N>, last: bool) -> (Vec<u64>, u64, u64) {
    let mut said = Vec::new();
    let (lost, dropped) = ring
        .drain(last, |Record { n, fields: f }| {
            assert_eq!(f, fields(n), "event {n} said with another's fields");
            said.push(n);
        })
        .expect("no other drain");
    (said, lost, dropped)
}

/// Re-review of r2, probe 3: writer 0 takes its number and is held up; writers 1 to 512 finish; writer 0 resumes.
/// r2: event 0 overwrote event 512, and the drain stopped at 512 for good (said 512 of 514 noted). Now the late
/// writer drops its event (its slot holds a later one) and nothing is stranded.
#[test]
fn older_writer_returns_after_wrap() {
    let ring = Box::new(Ring::<512>::new());
    let held_up = ring.reserve();
    for n in 1..=512 {
        assert!(ring.fill(ring.reserve(), fields(n)));
    }
    assert!(!ring.fill(held_up, fields(held_up)), "dropped: its slot holds event 512");
    let (said, lost, dropped) = drained(&*ring, false);
    assert_eq!(said, (1..=512).collect::<Vec<_>>());
    assert_eq!((lost, dropped), (1, 1));
    for n in 513..=514 {
        assert!(ring.fill(ring.reserve(), fields(n)));
    }
    let (said, lost, _) = drained(&*ring, false);
    assert_eq!(said, vec![513, 514]);
    assert_eq!(lost, 0);
    assert_eq!(ring.said.load(SeqCst), ring.noted.load(SeqCst), "said up to the last noted");
}

/// Finding 4: a writer held up between its number and its write holds the drain back for one drain, not for good;
/// written late, into a slot no later event took, it is not said twice and the slot is used again normally.
#[test]
fn a_writer_held_up_before_its_write_holds_the_drain_back_once() {
    let ring = Box::new(Ring::<8>::new());
    assert!(ring.note(fields(0)));
    let held_up = ring.reserve();
    assert!(ring.note(fields(2)));
    assert!(ring.note(fields(3)));
    assert_eq!(drained(&*ring, false), (vec![0], 0, 0), "stops at the event not yet written");
    assert_eq!(drained(&*ring, false), (vec![2, 3], 1, 0), "the second drain stopping there passes it, lost");
    assert!(ring.fill(held_up, fields(1)), "written late: no later event in its slot");
    assert_eq!(drained(&*ring, false), (vec![], 0, 0), "not said after it was counted lost");
    for n in 4..12 {
        assert!(ring.fill(ring.reserve(), fields(n)));
    }
    assert_eq!(drained(&*ring, false), ((4..12).collect(), 0, 0));
}

/// Finding 4: a writer finding its slot still being written by an older one drops its event (no two writes mix),
/// counted; the last drain (process exit) passes events not written and says the rest.
#[test]
fn a_busy_slot_drops_the_later_event_and_the_last_drain_says_everything_written() {
    let ring = Box::new(Ring::<4>::new());
    let held_up = ring.reserve();
    // Its writer is in the middle of writing it (the slot says so), and is held up there.
    ring.events[0].seq.store(written(held_up) | 1, SeqCst);
    for n in 1..4 {
        assert!(ring.note(fields(n)));
    }
    assert!(!ring.note(fields(4)), "slot 0 still being written: dropped");
    assert!(ring.note(fields(5)), "slot 1: event 1 overwritten");
    // Events 0 and 1 are past the ring; 2 and 3 are said; the drain stops at 4 (its slot still being written).
    assert_eq!(drained(&*ring, false), (vec![2, 3], 2, 1));
    // The last drain (process exit) does not wait: 4 lost, 5 said.
    assert_eq!(drained(&*ring, true), (vec![5], 1, 0));
    assert_eq!(ring.said.load(SeqCst), ring.noted.load(SeqCst));
    // One drain at a time.
    ring.draining.store(true, SeqCst);
    assert_eq!(ring.drain(true, |_| {}), None);
}

/// Finding 4 on real threads: writers note concurrently through many wraps while a drain runs, then the last
/// drain. Every event is said once with its own fields or counted lost, in order, and none is left behind.
#[test]
fn the_ring_loses_no_event_uncounted_under_concurrent_writers_and_drains() {
    within(Duration::from_secs(60), || {
        let ring = Arc::new(Ring::<64>::new());
        let writers_done = Arc::new(AtomicBool::new(false));
        let drainer = {
            let (ring, writers_done) = (ring.clone(), writers_done.clone());
            std::thread::spawn(move || {
                let (mut said, mut lost, mut last) = (0u64, 0u64, None::<u64>);
                loop {
                    let done = writers_done.load(SeqCst);
                    let (s, l, _) = drained(&*ring, done);
                    for &n in &s {
                        assert!(last.is_none_or(|p| n > p), "said out of order: {n} after {last:?}");
                        last = Some(n);
                    }
                    said += s.len() as u64;
                    lost += l;
                    if done {
                        return (said, lost);
                    }
                    std::thread::yield_now();
                }
            })
        };
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let ring = ring.clone();
                std::thread::spawn(move || {
                    for i in 0..20_000u64 {
                        let n = ring.reserve();
                        if (i + w) % 997 == 0 {
                            std::thread::sleep(Duration::from_micros(300));
                        }
                        ring.fill(n, fields(n));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        writers_done.store(true, SeqCst);
        let (said, lost) = drainer.join().unwrap();
        let noted = ring.noted.load(SeqCst);
        assert_eq!(noted, 80_000);
        assert_eq!(said + lost, noted, "said {said} + lost {lost} != noted {noted}");
        assert_eq!(ring.said.load(SeqCst), noted, "nothing left behind");
        assert!(said > 0);
        eprintln!("ring: noted {noted}, said {said}, lost {lost}");
    });
}
