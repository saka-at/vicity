//! Where every thread is during a long time without a present (diagnostic): `VICITY_HITCH_STACKS=<ms>[,<max>]`
//! (off by default; `80,24` for example) starts a thread ([`stacks_at_hitch`]) that looks every [`LOOK_MS`] at the
//! time since the title's last present (as the frame meter counts presents, `crate::host`'s `Meter::frame`, where
//! the long-frame line measures them too, `crate::longframe`). When that time passes `<ms>` it writes every
//! thread's stack once (`vicity_loader::dump_stacks_at_once`, given in as a `fn` since this crate cannot call the
//! loader), and again if the same gap is still open at twice and four times `<ms>` ([`DUMPS_PER_GAP`]); at most
//! `<max>` dumps a run (24 if not given). `VICITY_HITCH_STACKS_THREADS=title` writes only the title's threads and
//! the `vicity` threads not idle (a numbered helper of a pool waiting is left out; every thread is still unwound).
//! Each dump follows one line, `hitch stacks: gap <n> ms since present <frame>`, where `<frame>` is the present the
//! gap began after (the long-frame line of the same gap names the present that ended it, normally the next), and
//! is followed by `hitch stacks: the dump took <n> ms to list and unwind <threads> threads ...`, with the time
//! making the text and writing it after.
//!
//! The present path stores one word (a relaxed store, [`presented`]), and only when the watch runs. A dump first
//! unwinds every thread, each suspended only while its context is read and unwound, then makes the text and
//! writes it in one locked write to stderr, with every thread running again.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How often the watch looks at the time since the last present, in milliseconds.
const LOOK_MS: u64 = 5;
/// Dumps in one gap at most: at the time asked, twice it and four times it.
const DUMPS_PER_GAP: u32 = 3;
/// Dumps in a run without a `<max>` in `VICITY_HITCH_STACKS`.
const DEFAULT_MAX: u32 = 24;
/// Bits of [`LAST_PRESENT`] for the time, in microseconds from [`EPOCH`] (12.7 days); the frame takes the rest.
const TIME_BITS: u32 = 40;
const TIME_MASK: u64 = (1 << TIME_BITS) - 1;

/// When the watch started: the time [`LAST_PRESENT`] counts from. Unset while the watch is off, and then
/// [`presented`] stores nothing.
static EPOCH: OnceLock<Instant> = OnceLock::new();
/// The title's last present: its frame (`crate::queue::presented`, bits 40 to 63, counted round) and when it was
/// (bits 0 to 39, [`TIME_BITS`]), in one word so that the watch never reads one present's frame with another's
/// time. 0 until the first present.
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

/// `frame` and `us` in a [`LAST_PRESENT`] word.
fn word_of(frame: u64, us: u64) -> u64 {
    (frame << TIME_BITS) | (us & TIME_MASK)
}

/// The frame (its low 24 bits) and the microseconds a [`LAST_PRESENT`] word holds.
fn of_word(word: u64) -> (u64, u64) {
    (word >> TIME_BITS, word & TIME_MASK)
}

/// Microseconds from `epoch` to `at` (0 for a time before it).
fn micros(epoch: Instant, at: Instant) -> u64 {
    at.saturating_duration_since(epoch).as_micros().min(u128::from(u64::MAX)) as u64
}

/// The title presented at `at` (the frame meter's present, `crate::host`): one relaxed store while the watch runs,
/// nothing else.
#[inline]
pub(crate) fn presented(at: Instant) {
    let Some(&epoch) = EPOCH.get() else {
        return;
    };
    LAST_PRESENT.store(word_of(crate::queue::presented(), micros(epoch, at)), Relaxed);
}

/// The gap in milliseconds from which to dump, and the dumps a run may have, as `asked` (`VICITY_HITCH_STACKS`)
/// names them: `<ms>[,<max>]`. `None` (off) without a time of at least 1 ms, or with a `<max>` of 0.
fn asked_of(asked: Option<&str>) -> Option<(u64, u32)> {
    let mut parts = asked?.split(',').map(str::trim);
    let ms = parts.next()?.parse::<u64>().ok().filter(|&ms| ms >= 1)?.min(60_000);
    let max = match parts.next() {
        Some(max) => max.parse::<u32>().ok().filter(|&max| max >= 1)?,
        None => DEFAULT_MAX,
    };
    Some((ms, max))
}

/// The watch's state between its looks.
struct Watch {
    /// The gap from which to dump, in microseconds.
    threshold_us: u64,
    /// The dumps the run may have, and has had.
    max: u32,
    dumped: u32,
    /// The [`LAST_PRESENT`] word of the gap watched (the present it began after), and its dumps so far.
    gap: u64,
    in_gap: u32,
}

impl Watch {
    fn new(threshold_ms: u64, max: u32) -> Self {
        Watch { threshold_us: threshold_ms * 1_000, max, dumped: 0, gap: 0, in_gap: 0 }
    }

    /// A look at `now_us` (from [`EPOCH`]) with the last present's word `word`: the gap to dump now, as its
    /// milliseconds and the frame it began after, if a dump is due. The first dump of a gap is due at the time
    /// asked, the second at twice it, the third at four times it.
    fn look(&mut self, word: u64, now_us: u64) -> Option<(u64, u64)> {
        if word == 0 || self.dumped >= self.max {
            return None;
        }
        if word != self.gap {
            self.gap = word;
            self.in_gap = 0;
        }
        let (frame, at_us) = of_word(word);
        let gap_us = now_us.saturating_sub(at_us);
        if self.in_gap >= DUMPS_PER_GAP || gap_us < self.threshold_us << self.in_gap {
            return None;
        }
        self.in_gap += 1;
        self.dumped += 1;
        Some((gap_us / 1_000, frame))
    }

    fn done(&self) -> bool {
        self.dumped >= self.max
    }
}

/// Whether `asked` (`VICITY_HITCH_STACKS_THREADS`) asks for only the title's threads and ours not idle (`title`).
fn some_of(asked: Option<&str>) -> bool {
    asked.is_some_and(|a| a.trim().eq_ignore_ascii_case("title"))
}

/// What writes every thread's stack (`vicity_loader::dump_stacks_at_once`): given whether only some threads are
/// written (`VICITY_HITCH_STACKS_THREADS=title`), it returns how many threads it unwound and wrote, and the time it
/// took listing them, unwinding them, making the text and writing it.
pub type Dump = fn(bool) -> ([usize; 2], [Duration; 4]);

/// `dump` writes every thread's stack ([`Dump`]): if `VICITY_HITCH_STACKS` asks for it, starts the watch that calls
/// it at long times without a present (module comment). Called once, at start.
pub fn stacks_at_hitch(dump: Dump) {
    let Some((ms, max)) = asked_of(std::env::var("VICITY_HITCH_STACKS").ok().as_deref()) else {
        return;
    };
    let some = some_of(std::env::var("VICITY_HITCH_STACKS_THREADS").ok().as_deref());
    let epoch = *EPOCH.get_or_init(Instant::now);
    tracing::info!(
        ms,
        max,
        threads = if some { "the title's and ours not idle" } else { "all" },
        "hitch stacks: every thread's stack at a gap of this long since the title's last present, again at twice \
         and four times it (VICITY_HITCH_STACKS, VICITY_HITCH_STACKS_THREADS)"
    );
    let watched = std::thread::Builder::new().name("vicity: hitch stacks".into()).spawn(move || {
        let mut watch = Watch::new(ms, max);
        let ms_of = |d: Duration| d.as_secs_f64() * 1e3;
        while !watch.done() {
            std::thread::sleep(Duration::from_millis(LOOK_MS));
            let Some((gap_ms, frame)) = watch.look(LAST_PRESENT.load(Relaxed), micros(epoch, Instant::now())) else {
                continue;
            };
            tracing::info!("hitch stacks: gap {gap_ms} ms since present {frame}");
            let ([unwound, written], [listing, unwinding, making, writing]) = dump(some);
            tracing::info!(
                "hitch stacks: the dump took {:.1} ms to list and unwind {unwound} threads (listing {:.1} ms), then \
                 {:.1} ms making the text of {written} threads and {:.1} ms writing it",
                ms_of(listing + unwinding),
                ms_of(listing),
                ms_of(making),
                ms_of(writing)
            );
        }
        tracing::info!(max, "hitch stacks: the run's dumps are all taken");
    });
    if let Err(e) = watched {
        tracing::warn!(error = %e, "hitch stacks: the watch's thread could not start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_read_as_a_time_and_a_most() {
        assert_eq!(asked_of(None), None);
        assert_eq!(asked_of(Some("")), None);
        assert_eq!(asked_of(Some("0")), None);
        assert_eq!(asked_of(Some("x,3")), None);
        assert_eq!(asked_of(Some("80")), Some((80, DEFAULT_MAX)));
        assert_eq!(asked_of(Some(" 80 , 5 ")), Some((80, 5)));
        assert_eq!(asked_of(Some("80,0")), None);
        assert_eq!(asked_of(Some("80,x")), None);
        assert_eq!(asked_of(Some("999999")), Some((60_000, DEFAULT_MAX)));
    }

    #[test]
    fn only_title_asks_for_some_threads() {
        assert!(!some_of(None));
        assert!(!some_of(Some("all")));
        assert!(some_of(Some("title")));
        assert!(some_of(Some(" Title ")));
    }

    #[test]
    fn a_word_keeps_its_frame_and_time() {
        let word = word_of(1234, 98_765_432);
        assert_eq!(of_word(word), (1234, 98_765_432));
        assert_eq!(of_word(word_of(7, TIME_MASK + 5)), (7, 4));
    }

    #[test]
    fn a_gap_is_dumped_at_once_twice_and_four_times_the_time() {
        let mut watch = Watch::new(80, 24);
        let word = word_of(10, 1_000_000);
        let at = |ms: u64| 1_000_000 + ms * 1_000;
        assert_eq!(watch.look(word, at(79)), None);
        assert_eq!(watch.look(word, at(81)), Some((81, 10)));
        assert_eq!(watch.look(word, at(85)), None);
        assert_eq!(watch.look(word, at(159)), None);
        assert_eq!(watch.look(word, at(160)), Some((160, 10)));
        assert_eq!(watch.look(word, at(300)), None);
        assert_eq!(watch.look(word, at(330)), Some((330, 10)));
        assert_eq!(watch.look(word, at(5_000)), None);
        assert_eq!(watch.dumped, 3);
    }

    #[test]
    fn a_dump_that_outlasts_the_next_time_is_followed_by_the_next_at_once() {
        let mut watch = Watch::new(80, 24);
        let word = word_of(3, 0);
        assert_eq!(watch.look(word, 90_000), Some((90, 3)));
        // The dump took 100 ms: the gap is past twice the time already.
        assert_eq!(watch.look(word, 190_000), Some((190, 3)));
    }

    #[test]
    fn a_new_present_begins_a_new_gap() {
        let mut watch = Watch::new(80, 24);
        assert_eq!(watch.look(word_of(1, 0), 100_000), Some((100, 1)));
        assert_eq!(watch.look(word_of(2, 100_000), 110_000), None);
        assert_eq!(watch.look(word_of(2, 100_000), 185_000), Some((85, 2)));
    }

    #[test]
    fn nothing_is_dumped_before_the_first_present_or_past_the_most() {
        let mut watch = Watch::new(80, 2);
        assert_eq!(watch.look(0, 10_000_000), None);
        assert!(watch.look(word_of(1, 0), 100_000).is_some());
        assert!(watch.look(word_of(2, 200_000), 300_000).is_some());
        assert!(watch.done());
        assert_eq!(watch.look(word_of(3, 400_000), 500_000), None);
    }
}
