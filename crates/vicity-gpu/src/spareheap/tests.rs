use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use super::{
    AMPLE, Ahead, CLOSED, Env, HEAP, IDLE_MS, Job, LET_GO_ROOM, MARGIN, QUIET_MS, RAM_FLOOR, Reading, STALE_MS, Spares,
    Tight, Why, due_with, ram, run, stop_making, switch_of,
};

const EASY: [Tight; 4] = [Tight { no_make: false, let_go: false }; 4];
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

#[test]
fn a_card_reading_missing_from_no_look_or_stale_makes_nothing_and_keeps_nothing() {
    let mut r = Reading::default();
    assert_eq!(r.card((0, None), 0), CLOSED, "no look yet");
    assert_eq!(r.card((0, Some(8 << 30)), 0), CLOSED, "count 0: no look");
    assert_eq!(r.card((3, None), 10), CLOSED, "the system reports no figures (a failed query)");
    let roomy = Some(HEAP + MARGIN);
    assert_eq!(r.card((4, roomy), 100), Tight::default(), "fresh and roomy");
    assert_eq!(r.card((4, roomy), 100 + STALE_MS), Tight::default(), "still fresh at the bound");
    assert_eq!(r.card((4, roomy), 101 + STALE_MS), CLOSED, "the same look past the bound: stale");
    assert_eq!(r.card((5, roomy), 102 + STALE_MS), Tight::default(), "a new look");
}

#[test]
fn a_card_spare_needs_a_heap_plus_margin_and_one_held_goes_when_the_room_or_the_budget_shrinks() {
    let mut r = Reading::default();
    assert_eq!(r.card((1, Some(HEAP + MARGIN - 1)), 0), Tight { no_make: true, let_go: false });
    assert_eq!(r.card((2, Some(LET_GO_ROOM)), 0), Tight { no_make: true, let_go: false });
    // A budget cut: the next look's room falls under the line.
    assert_eq!(r.card((3, Some(LET_GO_ROOM - 1)), 0), Tight { no_make: true, let_go: true });
    assert_eq!(r.card((4, Some(0)), 0), Tight { no_make: true, let_go: true });
    // The review's case: 8,192 MiB budget, 7,680 target, 7,552 used: 128 MiB room.
    assert_eq!(r.card((5, Some(128 << 20)), 0), Tight { no_make: true, let_go: true });
}

#[test]
fn a_refill_never_goes_by_the_look_taken_before_the_last_spare() {
    let mut r = Reading::default();
    let roomy = Some(4 * (HEAP + MARGIN));
    assert_eq!(r.card((7, roomy), 0), Tight::default());
    r.made(7);
    assert_eq!(r.card((7, roomy), 10), Tight { no_make: true, let_go: false }, "same look");
    assert_eq!(r.card((8, roomy), 20), Tight::default(), "a later look counts the spare");
}

#[test]
fn the_pcs_memory_unread_or_short_makes_nothing_and_keeps_nothing() {
    assert_eq!(ram(None), CLOSED, "unread (a failed query)");
    assert_eq!(ram(Some(RAM_FLOOR + HEAP)), Tight::default());
    assert_eq!(ram(Some(RAM_FLOOR + HEAP - 1)), Tight { no_make: true, let_go: false });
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
                return got.map(|t| (t, true));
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
            due_with(&spares, 0, true, 0, create, |_, t| alloc.release(t))
        });
        if old {
            assert_eq!(got, None, "2c179cd: refused although a spare holds the room");
        } else {
            let (heap, made_here) = got.expect("the spare's heap");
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
        due_with(&spares, 0, true, 0, || alloc.create(), |_, t| alloc.release(t))
    });
    assert_eq!(got, Some((Token(1), false)));
}

#[test]
fn another_kinds_spare_holding_the_last_room_is_let_go_and_the_creation_tried_again() {
    let alloc = Alloc::new(1);
    let spares = Spares::<Token>::new();
    let heap = begin_make(&spares, 1, &alloc);
    assert_eq!(spares.made(1, heap, 0), None);
    assert_eq!(old_take(&spares, 0, &alloc), None, "2c179cd: refused");
    let got = due_with(&spares, 0, true, 0, || alloc.create(), |_, t| alloc.release(t));
    assert_eq!(got, Some((Token(2), true)), "made after the spare was let go");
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
        due_with(&spares, 0, true, 0, || alloc.create(), |_, t| alloc.release(t))
    });
    assert_eq!(got, Some((Token(2), true)));
}

#[test]
fn with_spares_off_a_failed_creation_is_refused_at_once_as_on_main() {
    let alloc = Alloc::new(0);
    let spares = Spares::<Token>::new();
    let mut tries = 0;
    let got = due_with(&spares, 0, false, 0, || {
        tries += 1;
        alloc.create()
    }, |_, t| alloc.release(t));
    assert_eq!(got, None);
    assert_eq!(tries, 1);
    assert!(!spares.lock().stopped);
}

#[test]
fn with_spares_on_and_no_memory_anywhere_the_kind_is_still_refused() {
    let alloc = Alloc::new(0);
    let spares = Spares::<Token>::new();
    assert_eq!(due_with(&spares, 0, true, 0, || alloc.create(), |_, t| alloc.release(t)), None);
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
    fn card_room(&self) -> (u64, Option<u64>) {
        // A fresh look every millisecond, roomy unless short.
        (self.now() + 1, Some(if self.short() { 0 } else { 64 << 30 }))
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
                        _ => due_with(spares, kind, true, 0, || alloc.create(), |_, h| alloc.release(h)).map(|(h, _)| h),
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
