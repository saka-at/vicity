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
//! `VICITY_HITCH_SAMPLE_MS=<period>[,<cap>]` (with `VICITY_HITCH_STACKS`; off by default, `8` for example) samples
//! instead: once a gap passes `<ms>`, the title's threads and ours named `vicity...` or `dstorage...` are listed
//! once and unwound every `<period>` ms until the next present, `<cap>` samples a gap at most (64 if not given),
//! into buffers made at the gap's start (`vicity_loader`'s hitch samples, given in as [`Sampler`]); nothing is
//! written while the gap lasts. After the present (or 5 s into a gap still open) the gap's samples are written as
//! one block, `vicity: hitch samples: gap <n> ms since present <frame>, <s> samples every <period> ms, ...` to
//! `vicity: hitch samples end`, followed by one line, `hitch samples: ...`, of what listing, sampling and writing
//! took. `<max>` counts the gaps sampled.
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

/// Samples in one gap at most without a `<cap>` in `VICITY_HITCH_SAMPLE_MS`.
const DEFAULT_CAP: u32 = 64;
/// A gap still open this long has its samples written without waiting for the present.
const OPEN_CAP_US: u64 = 5_000_000;

/// The period of the samples in milliseconds and the samples a gap may have, as `asked`
/// (`VICITY_HITCH_SAMPLE_MS`) names them: `<period>[,<cap>]`. `None` (off) without a period of at least 1 ms, or
/// with a `<cap>` of 0.
fn sample_asked_of(asked: Option<&str>) -> Option<(u64, u32)> {
    let mut parts = asked?.split(',').map(str::trim);
    let period = parts.next()?.parse::<u64>().ok().filter(|&ms| ms >= 1)?.min(1_000);
    let cap = match parts.next() {
        Some(cap) => cap.parse::<u32>().ok().filter(|&cap| cap >= 1)?.min(1_024),
        None => DEFAULT_CAP,
    };
    Some((period, cap))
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

/// What the sampling watch does at a look ([`Gaps::look`]).
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    /// A gap begun after the present at `at_us` passed the threshold: list the threads, take the first sample.
    Begin { at_us: u64 },
    /// Take the gap's next sample.
    Take { at_us: u64 },
    /// Write the gap's samples: it was `gap_us` long (still `open` at that), begun after present `frame`.
    End { gap_us: u64, frame: u64, open: bool },
}

/// The sampling watch's state between its looks.
struct Gaps {
    threshold_us: u64,
    period_us: u64,
    /// Samples a gap may have, and gaps a run may have sampled and has.
    cap: u32,
    max: u32,
    sampled: u32,
    /// The gap being sampled: its [`LAST_PRESENT`] word, its samples so far, when the next is due.
    open: Option<(u64, u32, u64)>,
    /// The word of the last gap sampled: a gap is sampled once.
    last: u64,
}

impl Gaps {
    fn new(threshold_ms: u64, period_ms: u64, cap: u32, max: u32) -> Self {
        let (threshold_us, period_us) = (threshold_ms * 1_000, period_ms * 1_000);
        Gaps { threshold_us, period_us, cap, max, sampled: 0, open: None, last: 0 }
    }

    /// A look at `now_us` (from [`EPOCH`]) with the last present's word `word`.
    fn look(&mut self, word: u64, now_us: u64) -> Step {
        if let Some((gap, taken, next_us)) = self.open {
            let (frame, at_us) = of_word(gap);
            if word != gap {
                self.open = None;
                return Step::End { gap_us: of_word(word).1.saturating_sub(at_us), frame, open: false };
            }
            let gap_us = now_us.saturating_sub(at_us);
            if gap_us >= OPEN_CAP_US {
                self.open = None;
                return Step::End { gap_us, frame, open: true };
            }
            if taken >= self.cap || now_us < next_us {
                return Step::Wait;
            }
            // On time from the first, unless a sample came late.
            let next = (next_us + self.period_us).max(now_us + self.period_us / 2);
            self.open = Some((gap, taken + 1, next));
            return Step::Take { at_us };
        }
        if word == 0 || word == self.last || self.sampled >= self.max {
            return Step::Wait;
        }
        let at_us = of_word(word).1;
        if now_us.saturating_sub(at_us) < self.threshold_us {
            return Step::Wait;
        }
        self.last = word;
        self.sampled += 1;
        self.open = Some((word, 1, now_us + self.period_us));
        Step::Begin { at_us }
    }

    /// How long to sleep before the next look, in microseconds: to the next sample's time while a gap is sampled.
    fn sleep_us(&self, now_us: u64) -> u64 {
        match self.open {
            Some((_, taken, next_us)) if taken < self.cap => next_us.saturating_sub(now_us).clamp(200, LOOK_MS * 1_000),
            _ => LOOK_MS * 1_000,
        }
    }

    fn done(&self) -> bool {
        self.sampled >= self.max && self.open.is_none()
    }
}

/// What samples the threads over a gap (`vicity_loader`'s `hitch_samples_begin`, `hitch_samples_take` and
/// `hitch_samples_end`), given in since this crate cannot call the loader.
#[derive(Clone, Copy)]
pub struct Sampler {
    /// Lists the threads and keeps those that matter, with buffers for the given number of samples: returns how
    /// many it kept and listed, and the time it took.
    pub begin: fn(usize) -> ([usize; 2], Duration),
    /// Takes one sample, the given microseconds after the present the gap began after: returns the time it took.
    pub take: fn(u64) -> Duration,
    /// Writes the gap's samples in one block (the gap's microseconds, the present it began after, the period in
    /// milliseconds, whether still open): returns how many samples and distinct stacks it wrote, and the time
    /// making the text and writing it took.
    pub end: fn(u64, u64, u64, bool) -> ([usize; 2], [Duration; 2]),
}

/// The sampling watch (`VICITY_HITCH_SAMPLE_MS`, module comment): from the gap of `ms`, every `period` ms, `cap`
/// samples a gap and `max` gaps a run at most.
fn sample_gaps(sampler: Sampler, epoch: Instant, ms: u64, (period, cap): (u64, u32), max: u32) {
    let mut gaps = Gaps::new(ms, period, cap, max);
    let ms_of = |d: Duration| d.as_secs_f64() * 1e3;
    let now = || micros(epoch, Instant::now());
    // The gap's threads, listing time, and its samples' total and longest time.
    let (mut threads, mut listing, mut took, mut longest) = ([0; 2], Duration::ZERO, Duration::ZERO, Duration::ZERO);
    while !gaps.done() {
        std::thread::sleep(Duration::from_micros(gaps.sleep_us(now())));
        let take = |at_us: u64| (sampler.take)(now().saturating_sub(at_us));
        match gaps.look(LAST_PRESENT.load(Relaxed), now()) {
            Step::Wait => {}
            Step::Begin { at_us } => {
                (threads, listing) = (sampler.begin)(cap as usize);
                took = take(at_us);
                longest = took;
            }
            Step::Take { at_us } => {
                let one = take(at_us);
                took += one;
                longest = longest.max(one);
            }
            Step::End { gap_us, frame, open } => {
                let ([samples, stacks], [making, writing]) = (sampler.end)(gap_us, frame, period, open);
                tracing::info!(
                    "hitch samples: gap {:.1} ms{} since present {frame}: {samples} samples of {} threads ({} listed in \
                     {:.1} ms), {:.2} ms a sample (longest {:.2}), {stacks} stacks; then {:.1} ms making the text and \
                     {:.1} ms writing it",
                    gap_us as f64 / 1e3,
                    if open { "+ (still open)" } else { "" },
                    threads[0],
                    threads[1],
                    ms_of(listing),
                    ms_of(took) / samples.max(1) as f64,
                    ms_of(longest),
                    ms_of(making),
                    ms_of(writing)
                );
            }
        }
    }
    tracing::info!(max, "hitch samples: the run's gaps are all sampled");
}

/// Whether `asked` (`VICITY_HITCH_STACKS_THREADS`) asks for only the title's threads and ours not idle (`title`).
fn some_of(asked: Option<&str>) -> bool {
    asked.is_some_and(|a| a.trim().eq_ignore_ascii_case("title"))
}

/// What writes every thread's stack (`vicity_loader::dump_stacks_at_once`): given whether only some threads are
/// written (`VICITY_HITCH_STACKS_THREADS=title`), it returns how many threads it unwound and wrote, and the time it
/// took listing them, unwinding them, making the text and writing it.
pub type Dump = fn(bool) -> ([usize; 2], [Duration; 4]);

/// `dump` writes every thread's stack ([`Dump`]) and `sampler` samples them over a gap ([`Sampler`]): if
/// `VICITY_HITCH_STACKS` asks for it, starts the watch that dumps at long times without a present, or samples them
/// if `VICITY_HITCH_SAMPLE_MS` asks for that too (module comment). Called once, at start.
pub fn stacks_at_hitch(dump: Dump, sampler: Sampler) {
    let Some((ms, max)) = asked_of(std::env::var("VICITY_HITCH_STACKS").ok().as_deref()) else {
        return;
    };
    if let Some((period, cap)) = sample_asked_of(std::env::var("VICITY_HITCH_SAMPLE_MS").ok().as_deref()) {
        let epoch = *EPOCH.get_or_init(Instant::now);
        tracing::info!(
            ms,
            period,
            cap,
            max,
            "hitch samples: the title's threads and ours sampled every period ms from a gap of ms since the title's \
             last present until the next, cap samples a gap, max gaps (VICITY_HITCH_STACKS, VICITY_HITCH_SAMPLE_MS)"
        );
        let watched = std::thread::Builder::new()
            .name("vicity: hitch samples".into())
            .spawn(move || sample_gaps(sampler, epoch, ms, (period, cap), max));
        if let Err(e) = watched {
            tracing::warn!(error = %e, "hitch samples: the watch's thread could not start");
        }
        return;
    }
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
    fn the_sampling_switch_is_read_as_a_period_and_a_cap() {
        assert_eq!(sample_asked_of(None), None);
        assert_eq!(sample_asked_of(Some("0")), None);
        assert_eq!(sample_asked_of(Some("8")), Some((8, DEFAULT_CAP)));
        assert_eq!(sample_asked_of(Some(" 8 , 32 ")), Some((8, 32)));
        assert_eq!(sample_asked_of(Some("8,0")), None);
        assert_eq!(sample_asked_of(Some("5000,99999")), Some((1_000, 1_024)));
    }

    #[test]
    fn a_gap_is_sampled_every_period_from_the_threshold_until_the_present() {
        let mut gaps = Gaps::new(80, 8, 64, 24);
        let word = word_of(10, 1_000_000);
        let at = |ms: f64| 1_000_000 + (ms * 1_000.0) as u64;
        assert_eq!(gaps.look(word, at(79.0)), Step::Wait);
        assert_eq!(gaps.look(word, at(81.0)), Step::Begin { at_us: 1_000_000 });
        assert_eq!(gaps.sleep_us(at(81.0)), 5_000);
        assert_eq!(gaps.look(word, at(85.0)), Step::Wait);
        assert_eq!(gaps.sleep_us(at(85.0)), 4_000);
        assert_eq!(gaps.look(word, at(89.0)), Step::Take { at_us: 1_000_000 });
        assert_eq!(gaps.look(word, at(97.1)), Step::Take { at_us: 1_000_000 });
        // A late sample: the next is half a period on, not at once.
        assert_eq!(gaps.look(word, at(120.0)), Step::Take { at_us: 1_000_000 });
        assert_eq!(gaps.look(word, at(122.0)), Step::Wait);
        assert_eq!(gaps.look(word, at(124.0)), Step::Take { at_us: 1_000_000 });
        // The present after 131.5 ms ends the gap; the next gap is not sampled at once.
        let next = word_of(11, at(131.5));
        assert_eq!(gaps.look(next, at(132.0)), Step::End { gap_us: 131_500, frame: 10, open: false });
        assert_eq!(gaps.look(next, at(140.0)), Step::Wait);
        assert_eq!(gaps.sampled, 1);
    }

    #[test]
    fn a_gap_has_its_cap_of_samples_and_one_still_open_is_written_at_five_seconds() {
        let mut gaps = Gaps::new(80, 8, 2, 24);
        let word = word_of(3, 0);
        assert_eq!(gaps.look(word, 80_000), Step::Begin { at_us: 0 });
        assert_eq!(gaps.look(word, 88_000), Step::Take { at_us: 0 });
        assert_eq!(gaps.look(word, 96_000), Step::Wait);
        assert_eq!(gaps.sleep_us(96_000), 5_000);
        assert_eq!(gaps.look(word, OPEN_CAP_US), Step::End { gap_us: OPEN_CAP_US, frame: 3, open: true });
        // The same gap is not sampled again.
        assert_eq!(gaps.look(word, OPEN_CAP_US + 10_000), Step::Wait);
    }

    #[test]
    fn a_run_samples_its_most_gaps() {
        let mut gaps = Gaps::new(80, 8, 64, 1);
        assert_eq!(gaps.look(word_of(1, 0), 90_000), Step::Begin { at_us: 0 });
        assert!(!gaps.done());
        assert!(matches!(gaps.look(word_of(2, 100_000), 100_000), Step::End { .. }));
        assert!(gaps.done());
        assert_eq!(gaps.look(word_of(2, 100_000), 300_000), Step::Wait);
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
