//! The session watch: a line a minute in the log with the figures that tell
//! a frame rate that fell for good in a long session from one that only
//! follows the scene (ported from a fork of this layer, GPL-3.0-or-later).
//!
//! A run that is fine for a while and then stays slow until the title is
//! started again shows in the frame line as "ms on the GPU" (the wait for
//! the card) stepping up and staying there. Which of the layer's pools grew
//! as it did is in the account of pools (`crate::hostmem`), a debug line a
//! normal log does not have. This module writes, at the default level:
//!
//! - **the minute's line**: the world's frame rate and wait for the card
//!   over the minute beside the run's best minute, then the card's memory,
//!   every pool of the layer's on the card, and the process's and the
//!   system's commit, each in MB with its change since the last line, and
//!   how often the copy queue's uploads were put behind the host queues'
//!   work over the minute (`crate::host` `copy_order_minute`; only with
//!   `VICITY_PIECES_COPY_ORDERED=1`, opt-in for its cost of 2.7 ms a frame
//!   measured on RDNA 4, as it puts uploads behind async compute too; off,
//!   the default, the line has no such words);
//! - **a warning** when a minute's wait for the card is [`STEP_TIMES`] the
//!   best minute's or more (and at least [`STEP_LEAST_MS`]), once as it
//!   begins, with what changed since the last minute that was still near
//!   the best.
//!
//! A second counts as the world when its frames have [`WORLD_DRAWS`] draws
//! or more (a load or a menu has far fewer), so a menu's easy minutes do
//! not become the best one.
//!
//! The watch lives in the presenting thread's meter (`crate::host`'s
//! `Meter`) and is fed once a second from the frame line's figures: a
//! second with no line is a few float additions, no lock and no
//! allocation. The figures are read only for a line, once a minute.
//! `VICITY_SESSION_WATCH=0` (or `off`, `false`, `no`) writes none.

use std::sync::OnceLock;

/// Draws a frame from which a second counts as the world.
const WORLD_DRAWS: f64 = 1000.0;
/// Seconds between two of the minute's lines.
const EVERY: f64 = 60.0;
/// World seconds a minute needs to be compared with the best.
const MINUTE_LEAST: u32 = 20;
/// A minute whose wait for the card is this many times the best minute's,
/// and at least [`STEP_LEAST_MS`], is warned of.
const STEP_TIMES: f64 = 4.0;
const STEP_LEAST_MS: f64 = 20.0;
/// A minute within this many times the best minute's wait (or under
/// [`STEP_LEAST_MS`]) is "near the best": the warning may come again after
/// one.
const NEAR_TIMES: f64 = 2.0;
/// Changes under this many MB are left out of the warning's list.
const SAID_FROM_MB: i64 = 8;

/// One figure of the line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Figure {
    pub(crate) name: &'static str,
    /// Bytes (said in MB, which may be below 0 for a difference).
    pub(crate) bytes: i64,
}

impl Figure {
    pub(crate) fn new(name: &'static str, bytes: u64) -> Self {
        Self {
            name,
            bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
        }
    }

    /// Whole MB, toward 0 (as `crate::hostmem`'s line says them).
    fn mb(&self) -> i64 {
        self.bytes / (1 << 20)
    }
}

/// One second of the frame line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    /// Seconds the sample covers.
    pub(crate) secs: f64,
    pub(crate) fps: f64,
    /// Of a frame, ms waiting for the card.
    pub(crate) gpu_ms: f64,
    pub(crate) draws: f64,
}

/// A line to write.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Line {
    Info(String),
    Warn(String),
}

/// The world's seconds of a minute, summed.
#[derive(Debug, Clone, Copy, Default)]
struct Mean {
    fps: f64,
    gpu_ms: f64,
    n: u32,
}

impl Mean {
    fn add(&mut self, s: &Sample) {
        self.fps += s.fps;
        self.gpu_ms += s.gpu_ms;
        self.n += 1;
    }

    fn fps(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.fps / f64::from(self.n)
        }
    }

    fn gpu_ms(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.gpu_ms / f64::from(self.n)
        }
    }
}

/// The session's state (module comment).
#[derive(Default)]
pub(crate) struct Watch {
    /// Seconds since the start, and at the last minute's line.
    now: f64,
    written: f64,
    minutes: u32,
    /// The world's seconds of the minute being gathered.
    minute: Mean,
    /// The best minute so far (the lowest wait for the card).
    best: Option<Mean>,
    /// The figures at the last line, and at the last minute that was near
    /// the best, with its number.
    last: Option<Vec<Figure>>,
    near: Option<(u32, Vec<Figure>)>,
    /// Whether the warning was given and no minute near the best came
    /// since (it is said as a step begins, not every minute of it).
    stepped: bool,
}

/// Every figure in MB with its change since `from` where there is one: a
/// figure at 0 that did not change is left out.
fn all(from: Option<&[Figure]>, to: &[Figure]) -> String {
    let mut out = String::new();
    for t in to {
        let d = from
            .and_then(|f| f.iter().find(|f| f.name == t.name))
            .map(|f| t.mb() - f.mb());
        let said = match d {
            Some(d) if d != 0 => format!("{} {} ({:+})", t.name, t.mb(), d),
            _ if t.mb() == 0 => continue,
            _ => format!("{} {}", t.name, t.mb()),
        };
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&said);
    }
    out
}

/// The changes from `from` to `to` of [`SAID_FROM_MB`] or more, largest
/// first: `name +change (now value)`. Figures are matched by name.
fn changes(from: &[Figure], to: &[Figure]) -> String {
    let mut list: Vec<(i64, String)> = to
        .iter()
        .filter_map(|t| {
            let d = t.mb() - from.iter().find(|f| f.name == t.name)?.mb();
            (d.abs() >= SAID_FROM_MB).then(|| (d, format!("{} {:+} (now {})", t.name, d, t.mb())))
        })
        .collect();
    list.sort_by_key(|(d, _)| std::cmp::Reverse(d.abs()));
    if list.is_empty() {
        return format!("nothing by {SAID_FROM_MB} MB or more");
    }
    list.into_iter()
        .map(|(_, s)| s)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a minute's wait for the card is a step up from the best
/// minute's: [`STEP_TIMES`] it or more, and at least [`STEP_LEAST_MS`].
fn stepped_up(gpu_ms: f64, best_ms: f64) -> bool {
    gpu_ms >= STEP_LEAST_MS && gpu_ms >= best_ms * STEP_TIMES
}

/// Whether a minute's wait is still near the best minute's.
fn near_best(gpu_ms: f64, best_ms: f64) -> bool {
    gpu_ms < STEP_LEAST_MS || gpu_ms <= best_ms * NEAR_TIMES
}

impl Watch {
    /// Takes a second's sample; `figures` reads the figures and is called
    /// only when a minute's line is due.
    pub(crate) fn feed(
        &mut self,
        s: Sample,
        figures: &mut dyn FnMut() -> Vec<Figure>,
    ) -> Vec<Line> {
        self.now += s.secs;
        if s.draws >= WORLD_DRAWS {
            self.minute.add(&s);
        }
        if self.now - self.written < EVERY {
            return Vec::new();
        }
        self.minute_lines(figures())
    }

    fn minute_lines(&mut self, now: Vec<Figure>) -> Vec<Line> {
        let mut lines = Vec::new();
        // On the minute, so lines do not drift by the second that passed
        // it; after a stall of over a minute, from now.
        self.written = if self.now - self.written >= 2.0 * EVERY {
            self.now
        } else {
            self.written + EVERY
        };
        self.minutes += 1;
        let m = std::mem::take(&mut self.minute);
        let world = if m.n == 0 {
            "no second of it in the world".to_owned()
        } else {
            format!(
                "in the world {:.1} fps, {:.1} ms a frame waiting for the GPU",
                m.fps(),
                m.gpu_ms()
            )
        };
        let best = self.best.map_or_else(String::new, |b| {
            format!(
                " (best minute so far {:.1} fps, {:.1} ms)",
                b.fps(),
                b.gpu_ms()
            )
        });
        lines.push(Line::Info(format!(
            "session watch: minute {}: {world}{best}; MB, with the change since the last line: {}",
            self.minutes,
            all(self.last.as_deref(), &now),
        )));
        if m.n >= MINUTE_LEAST {
            let best = *self.best.get_or_insert(m);
            let stepped = stepped_up(m.gpu_ms(), best.gpu_ms());
            let near = near_best(m.gpu_ms(), best.gpu_ms());
            if stepped && !self.stepped {
                let since = self.near.as_ref().map_or_else(
                    || "no earlier minute of this run was near the best".to_owned(),
                    |(minute, then)| {
                        format!(
                            "changed since minute {minute}, the last near the best, MB: {}",
                            changes(then, &now)
                        )
                    },
                );
                lines.push(Line::Warn(format!(
                    "session watch: frames wait for the GPU {:.1} ms in the world this minute, {:.0} times the best \
                     minute's ({:.1} ms): {:.1} fps against {:.1}. If it stays, also in a menu, the system has likely \
                     moved memory of the layer's off the card (the card's memory in use at its budget); starting the \
                     game again undoes it. {since}",
                    m.gpu_ms(),
                    m.gpu_ms() / best.gpu_ms().max(0.1),
                    best.gpu_ms(),
                    m.fps(),
                    best.fps(),
                )));
            }
            if stepped || near {
                self.stepped = stepped;
            }
            if near {
                self.near = Some((self.minutes, now.clone()));
            }
            if m.gpu_ms() < best.gpu_ms() {
                self.best = Some(m);
            }
        }
        self.last = Some(now);
        lines
    }
}

/// Whether the switch's value leaves the watch on: unset, or anything but
/// `0`, `off`, `false`, `no`.
fn on_by(value: Option<&str>) -> bool {
    value.map(str::trim).is_none_or(|v| {
        !(v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no"))
    })
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on_by(std::env::var("VICITY_SESSION_WATCH").ok().as_deref());
        tracing::info!(on, "session watch: a line a minute with fps, the GPU wait and memory by pool (VICITY_SESSION_WATCH)");
        on
    })
}

/// The figures as they stand: the system's count of the card's memory,
/// the layer's pools on the card (every pool, in the account's order, so
/// the lines compare), its heaps' free space, its memory in the PC's, and
/// the process's and the system's commit.
fn figures() -> Vec<Figure> {
    use crate::hostmem::{POOLS, Place};
    let a = crate::hostmem::now();
    let card = a.total(Place::Card);
    let mut out = Vec::with_capacity(POOLS.len() + 12);
    if let Some([own, shared]) = crate::host::host().and_then(|h| h.video_memory_groups()) {
        out.push(Figure::new("card in use", own[1]));
        out.push(Figure::new("card budget", own[0]));
        out.push(Figure::new(
            "PC memory shared with the card in use",
            shared[1],
        ));
        out.push(Figure {
            name: "on the card in no pool of the layer's",
            bytes: i64::try_from(own[1]).unwrap_or(i64::MAX)
                - i64::try_from(card).unwrap_or(i64::MAX),
        });
    }
    out.push(Figure::new("the layer's on the card", card));
    for pool in POOLS {
        out.push(Figure::new(
            pool.name(),
            a.pools[pool as usize][Place::Card as usize],
        ));
    }
    out.push(Figure::new(
        "kept mip textures (of the streamed)",
        crate::mips::kept_bytes(),
    ));
    out.push(Figure::new(
        "free in the layer's heaps on the card",
        a.free[Place::Card as usize],
    ));
    out.push(Figure::new(
        "the layer's in the PC's memory",
        a.total(Place::Pc),
    ));
    out.push(Figure::new("process commit", crate::host::private_bytes()));
    if let Some((used, _)) = crate::host::system_commit() {
        out.push(Figure::new("system commit", used));
    }
    out
}

/// Once a second, from the frame line (`crate::host`'s meter): the
/// second's length, frame rate, wait for the card of a frame and draws a
/// frame.
pub(crate) fn second(watch: &mut Watch, secs: f64, fps: f64, gpu_ms: f64, draws: f64) {
    if !enabled() {
        return;
    }
    for line in watch.feed(
        Sample {
            secs,
            fps,
            gpu_ms,
            draws,
        },
        &mut figures,
    ) {
        match line {
            // The minute's line, with the copy queue's waits for the host
            // queues over the minute (`crate::host` `copy_order_minute`):
            // empty unless VICITY_PIECES_COPY_ORDERED turns them on.
            Line::Info(l) => tracing::info!("{l}{}", crate::host::copy_order_minute()),
            Line::Warn(l) => tracing::warn!("{l}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(fps: f64, gpu_ms: f64, draws: f64) -> Sample {
        Sample {
            secs: 1.0,
            fps,
            gpu_ms,
            draws,
        }
    }

    /// Feeds `n` seconds with figures from `mb` (the card's use and one
    /// pool, in MB), counting the reads.
    fn run(w: &mut Watch, n: u32, sample: Sample, mb: (u64, u64), reads: &mut u32) -> Vec<Line> {
        let mut lines = Vec::new();
        for _ in 0..n {
            lines.extend(w.feed(sample, &mut || {
                *reads += 1;
                vec![
                    Figure::new("card in use", mb.0 << 20),
                    Figure::new("streamed textures", mb.1 << 20),
                ]
            }));
        }
        lines
    }

    fn warns(lines: &[Line]) -> usize {
        lines.iter().filter(|l| matches!(l, Line::Warn(_))).count()
    }

    #[test]
    fn the_switch_is_on_unless_turned_off() {
        assert!(on_by(None));
        assert!(on_by(Some("1")));
        assert!(on_by(Some("")));
        for off in ["0", "off", "FALSE", " no "] {
            assert!(!on_by(Some(off)), "{off}");
        }
    }

    #[test]
    fn the_line_format() {
        let (mut w, mut reads) = (Watch::default(), 0);
        assert!(run(&mut w, 59, s(60.0, 2.0, 5000.0), (6000, 3000), &mut reads).is_empty());
        assert_eq!(reads, 0, "a second with no line reads nothing");
        let lines = run(&mut w, 1, s(60.0, 2.0, 5000.0), (6000, 3000), &mut reads);
        assert_eq!(reads, 1);
        assert_eq!(
            lines,
            [Line::Info(
                "session watch: minute 1: in the world 60.0 fps, 2.0 ms a frame waiting for the GPU; MB, with the \
                 change since the last line: card in use 6000, streamed textures 3000"
                    .to_owned()
            )]
        );
        let lines = run(&mut w, 60, s(58.0, 2.5, 5000.0), (6400, 2990), &mut reads);
        assert_eq!(
            lines,
            [Line::Info(
                "session watch: minute 2: in the world 58.0 fps, 2.5 ms a frame waiting for the GPU (best minute so \
                 far 60.0 fps, 2.0 ms); MB, with the change since the last line: card in use 6400 (+400), streamed \
                 textures 2990 (-10)"
                    .to_owned()
            )]
        );
        // A minute of menus only.
        let lines = run(&mut w, 60, s(60.0, 0.5, 40.0), (6400, 0), &mut reads);
        let [Line::Info(l)] = &lines[..] else {
            panic!("{lines:?}")
        };
        assert!(
            l.starts_with("session watch: minute 3: no second of it in the world (best minute"),
            "{l}"
        );
        // A pool that fell to 0 still says its change; one at 0 since is left out.
        assert!(
            l.ends_with("card in use 6400, streamed textures 0 (-2990)"),
            "{l}"
        );
        let lines = run(&mut w, 60, s(60.0, 0.5, 40.0), (6400, 0), &mut reads);
        let [Line::Info(l)] = &lines[..] else {
            panic!("{lines:?}")
        };
        assert!(l.ends_with("the last line: card in use 6400"), "{l}");
    }

    #[test]
    fn a_step_to_four_times_the_best_minute_is_warned_once_with_what_changed() {
        let (mut w, mut reads) = (Watch::default(), 0);
        assert_eq!(
            run(&mut w, 60, s(30.0, 10.0, 6000.0), (6000, 3000), &mut reads).len(),
            1
        );
        assert_eq!(
            run(&mut w, 60, s(29.0, 12.0, 6000.0), (6500, 3400), &mut reads).len(),
            1
        );
        // Three times the best (10 ms): no warning, and not near the best either.
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(12.0, 30.0, 6000.0),
                (6600, 3500),
                &mut reads
            )),
            0
        );
        // Four times: warned, with what changed since minute 2, the last near the best.
        let lines = run(&mut w, 60, s(8.0, 40.0, 6000.0), (6850, 3720), &mut reads);
        let [Line::Info(_), Line::Warn(l)] = &lines[..] else {
            panic!("{lines:?}")
        };
        assert!(
            l.starts_with(
                "session watch: frames wait for the GPU 40.0 ms in the world this minute, 4 times the \
                 best minute's (10.0 ms): 8.0 fps against 30.0."
            ),
            "{l}"
        );
        assert!(
            l.ends_with(
                "changed since minute 2, the last near the best, MB: card in use +350 (now 6850), \
                 streamed textures +320 (now 3720)"
            ),
            "{l}"
        );
        // It stays, or eases to between twice and four times: no second warning.
        assert_eq!(
            warns(&run(
                &mut w,
                120,
                s(5.0, 115.0, 8000.0),
                (6850, 3720),
                &mut reads
            )),
            0
        );
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(20.0, 30.0, 8000.0),
                (6850, 3720),
                &mut reads
            )),
            0
        );
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(5.0, 115.0, 8000.0),
                (6850, 3720),
                &mut reads
            )),
            0
        );
        // Back near the best, then up again: warned again.
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(30.0, 12.0, 6000.0),
                (6000, 3000),
                &mut reads
            )),
            0
        );
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(5.0, 100.0, 8000.0),
                (6900, 3800),
                &mut reads
            )),
            1
        );
    }

    #[test]
    fn a_short_wait_or_a_thin_minute_is_never_a_step() {
        // Under the least wait nothing is a step, whatever the ratio.
        let (mut w, mut reads) = (Watch::default(), 0);
        run(&mut w, 60, s(60.0, 0.1, 4000.0), (6000, 3000), &mut reads);
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(40.0, 19.0, 9000.0),
                (6000, 3000),
                &mut reads
            )),
            0
        );
        // A minute with under 20 world seconds is not compared.
        let (mut w, mut reads) = (Watch::default(), 0);
        run(&mut w, 60, s(60.0, 2.0, 4000.0), (6000, 3000), &mut reads);
        run(&mut w, 41, s(60.0, 0.1, 40.0), (6000, 3000), &mut reads);
        assert_eq!(
            warns(&run(
                &mut w,
                19,
                s(5.0, 200.0, 4000.0),
                (6000, 3000),
                &mut reads
            )),
            0
        );
        // Menus do not set the best: their seconds are not the world's.
        let (mut w, mut reads) = (Watch::default(), 0);
        run(&mut w, 60, s(200.0, 0.2, 50.0), (6000, 3000), &mut reads);
        run(&mut w, 60, s(30.0, 8.0, 4000.0), (6000, 3000), &mut reads);
        // 25 ms: a step from the menus' 0.2 ms, not from the world's 8 ms.
        assert_eq!(
            warns(&run(
                &mut w,
                60,
                s(25.0, 25.0, 4000.0),
                (6000, 3000),
                &mut reads
            )),
            0
        );
    }

    #[test]
    fn lines_stay_on_the_minute() {
        let (mut w, mut reads) = (Watch::default(), 0);
        let late = Sample {
            secs: 1.3,
            ..s(60.0, 2.0, 5000.0)
        };
        // 1.3 s samples over 2418 s: a line on each minute, 40 (the 40th at 2400.2 s); a line 61.1 s
        // after the last, as the second that passed the minute was carried on, would make 39.
        let lines = run(&mut w, 1860, late, (6000, 3000), &mut reads);
        assert_eq!(lines.len(), 40);
        // A stall of several minutes is one line, and the next comes a minute after it.
        let mut w = Watch::default();
        assert!(run(&mut w, 30, s(60.0, 2.0, 5000.0), (6000, 3000), &mut reads).is_empty());
        let stall = Sample {
            secs: 300.0,
            ..s(1.0, 2.0, 5000.0)
        };
        assert_eq!(run(&mut w, 1, stall, (6000, 3000), &mut reads).len(), 1);
        assert!(run(&mut w, 59, s(60.0, 2.0, 5000.0), (6000, 3000), &mut reads).is_empty());
        assert_eq!(
            run(&mut w, 1, s(60.0, 2.0, 5000.0), (6000, 3000), &mut reads).len(),
            1
        );
    }

    #[test]
    fn a_negative_figure_rounds_toward_0() {
        let from = [Figure {
            name: "a",
            bytes: 0,
        }];
        let to = [Figure {
            name: "a",
            bytes: -(300 << 10),
        }];
        assert_eq!(all(Some(&from), &to), "");
    }

    #[test]
    fn the_rule() {
        assert!(stepped_up(20.0, 5.0));
        assert!(!stepped_up(19.9, 4.0));
        assert!(!stepped_up(39.9, 10.0));
        assert!(stepped_up(40.0, 10.0));
        assert!(stepped_up(25.0, 0.0));
        assert!(near_best(19.9, 1.0));
        assert!(near_best(40.0, 20.0));
        assert!(!near_best(40.1, 20.0));
    }

    #[test]
    fn changes_leave_out_what_moved_under_8_mb() {
        let from = [Figure::new("a", 100 << 20), Figure::new("b", 100 << 20)];
        let to = [Figure::new("a", 107 << 20), Figure::new("b", 40 << 20)];
        assert_eq!(changes(&from, &to), "b -60 (now 40)");
        assert_eq!(changes(&from, &from), "nothing by 8 MB or more");
    }
}
