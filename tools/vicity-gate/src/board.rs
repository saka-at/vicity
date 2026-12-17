//! The figures benchmark leaderboards report, from the layer's performance
//! log ([`crate::perf`]): average and median fps, the 1% and 0.1% lows,
//! the 95th and 99th percentile frame time, the longest frame, the frames
//! over 50 and 100 ms (and how many a minute), the growth of the card's and
//! the process's memory from the first minute to the last, and the frame
//! time per 1,000 draws.
//!
//! The definitions are those of VIctory-xmem's benchmark (its
//! `bench_stats.txt`, which the leaderboards take; ported in our words from
//! its `crates/victory-core/src/bench.rs`, `Recorder::summarize`, and
//! `benchmarks/README.md`, GPL-3.0-or-later), so that the numbers can be set
//! beside theirs:
//!
//! - a frame's time is the time between two presents;
//! - average fps: the frames over the seconds they took;
//! - a percentile of the frame times is a frame's own time (nearest rank):
//!   the one at `floor(n * q)` of the `n` times sorted from the quickest, the
//!   last for `q` = 1;
//! - median fps: 1000 over the median frame time; 1% and 0.1% low: 1000
//!   over the 99th and the 99.9th percentile frame time;
//! - frames over 50 and 100 ms: longer than that.
//!
//! The frames are the layer's own (`presents_us`, every time between the
//! second's presents) where the log has them. A log of an older layer has
//! only each second's median, 95th and 99th percentile and longest: the
//! frames are then made up from those (see [`estimate`]) and the figures
//! that stand on them are estimates, which the report says. The average,
//! the longest frame, the memory and the frame time per draw are exact
//! either way.
//!
//! What is measured: the rows inside the stretches given (the gate's
//! segments; without them gameplay after the skip; the `perf` command takes
//! a whole log or the rows of one mark), less the rows of seconds that drew
//! under `min_draws` a frame (menus and loading screens draw tens) and the
//! row after each of them, whose second the loading's last frame reaches
//! into.

use crate::json::Json;
use crate::perf::Row;

/// The longest the first and the last stretch of the memory growth are:
/// a minute each (half the measurement each, when it is shorter than two).
pub const GROWTH_WINDOW_S: f64 = 60.0;

/// What a measurement's frames say.
#[derive(Clone, Debug, PartialEq)]
pub struct Board {
    /// The seconds the frames took, and how many there were.
    pub seconds: f64,
    pub frames: usize,
    /// Whether the frames are the layer's own (else made up from the
    /// seconds' percentiles: the percentiles and the counts over 50 and
    /// 100 ms are estimates).
    pub per_frame: bool,
    /// Rows (seconds) measured, and those left out for drawing under the
    /// least draws or coming right after one that did.
    pub rows: usize,
    pub rows_left_out: usize,
    pub fps_average: f64,
    pub fps_median: f64,
    pub low_1pct: f64,
    pub low_01pct: f64,
    pub ms_p95: f64,
    pub ms_p99: f64,
    pub longest_ms: f64,
    /// Share of observed present intervals within one 60 Hz refresh,
    /// rounded to the microsecond resolution of presents_us.
    pub within_60hz_pct: Option<f64>,
    pub over_50: usize,
    pub over_100: usize,
    /// The card's memory in use and the process's private memory: the
    /// last window's mean less the first's (MB), and how long each window
    /// is (s). None with one row, or a log without the column.
    pub vram_growth_mb: Option<f64>,
    pub ram_growth_mb: Option<f64>,
    pub growth_window_s: f64,
    /// The frame time a frame per 1,000 of its draws (None without draws).
    pub ms_per_1000_draws: Option<f64>,
}

/// The frame time at `q` (0..=1) of times sorted from the quickest: the
/// nearest rank, as the leaderboards' benchmark takes it.
pub fn nearest_rank(sorted: &[f64], q: f64) -> Option<f64> {
    let last = sorted.len().checked_sub(1)?;
    let i = (sorted.len() as f64 * q.clamp(0.0, 1.0)).floor() as usize;
    Some(sorted[i.min(last)])
}

/// The layer's own pick of a second's percentile: the time at
/// `round((n - 1) * q)` of its `n` times sorted (vicity-gpu perflog.rs).
fn layer_rank(n: usize, q: f64) -> usize {
    ((n.max(1) - 1) as f64 * q).round() as usize
}

/// A second's frames made up from what its row has: `n` times, each frame
/// at a rank whose time the row gives (its median, 95th and 99th percentile
/// and the longest, at the ranks the layer took them from) has that time,
/// and each frame between two of those the time of the one below it: a
/// floor of the frames' times, so the lows made from it are a ceiling and
/// the counts over 50 and 100 ms a floor. A frame below the median has no
/// floor in the row (None): it counts as no time for the percentiles and
/// the counts, and at the median for the median.
pub fn estimate(r: &Row, n: usize) -> Vec<Option<f64>> {
    let n = n.max(1);
    let mut known = vec![(layer_rank(n, 0.5), r.present_p50)];
    if let Some(p95) = r.present_p95 {
        known.push((layer_rank(n, 0.95), p95));
    }
    known.push((layer_rank(n, 0.99), r.present_p99));
    known.push((n - 1, r.present_max));
    (0..n)
        .map(|k| {
            known
                .iter()
                .rev()
                .find(|(rank, _)| *rank <= k)
                .map(|&(_, ms)| ms)
        })
        .collect()
}

/// The frames a row tells of when its own times are not in the log: the
/// rate times the seconds it tells.
fn frames_of(r: &Row) -> usize {
    ((r.fps * r.span).round() as usize).max(1)
}

/// The rows written inside any of `stretches` (`(from, to)` in the log's
/// clock; a row tells the second before it, so one counts from `from` + 1
/// s on, as [`crate::perf::stats`] takes them).
pub fn inside<'a>(rows: &'a [Row], stretches: &[(f64, f64)]) -> Vec<&'a Row> {
    rows.iter()
        .filter(|r| {
            stretches
                .iter()
                .any(|&(from, to)| r.t >= from + 1.0 && r.t <= to)
        })
        .collect()
}

/// Apply the same menu and transition exclusion to timing and load data.
pub fn in_world(row: &Row, min_draws: f64) -> bool {
    let low = |d: Option<f64>| d.is_some_and(|d| d < min_draws);
    !low(row.draws) && !low(row.draws_before)
}

/// Scoring and the comparison evidence must visit the same rows, including
/// the transition after a low-draw row outside the requested stretch.
pub(crate) fn eligibility<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    min_draws: f64,
) -> impl Iterator<Item = (&'a Row, bool)> {
    rows.into_iter().map(move |row| (row, in_world(row, min_draws)))
}

/// The figures of `rows` (in the log's order), less those that drew under
/// `min_draws` a frame. None when no frame is left.
pub fn board(rows: &[&Row], min_draws: f64) -> Option<Board> {
    // A second under the least draws is a menu's or a loading screen's, and
    // so is part of the one after it in the log (the frame that crossed
    // into the world), measured or not: both are left out.
    let measured: Vec<&Row> = eligibility(rows.iter().copied(), min_draws)
        .filter_map(|(row, keep)| keep.then_some(row))
        .collect();
    let rows_left_out = rows.len() - measured.len();
    let per_frame = !measured.is_empty() && measured.iter().all(|r| !r.presents.is_empty());
    // Each row's frames, and the time they took (ms); for the median, the
    // made-up frames below a second's median at that median.
    let mut times = Vec::new();
    let mut middle = Vec::new();
    let (mut total_ms, mut drawn, mut drawn_ms) = (0.0, 0.0, 0.0);
    for r in &measured {
        let (frames, ms) = if per_frame {
            (r.presents.clone(), r.presents.iter().sum::<f64>())
        } else {
            let made = estimate(r, frames_of(r));
            middle.extend(made.iter().map(|ms| ms.unwrap_or(r.present_p50)));
            (
                made.iter().map(|ms| ms.unwrap_or(0.0)).collect(),
                r.span * 1000.0,
            )
        };
        if let Some(d) = r.draws.filter(|d| *d > 0.0) {
            drawn += d * frames.len() as f64;
            drawn_ms += ms;
        }
        total_ms += ms;
        times.extend(frames);
    }
    if times.is_empty() || total_ms <= 0.0 {
        return None;
    }
    times.sort_by(f64::total_cmp);
    middle.sort_by(f64::total_cmp);
    let q = |q: f64| nearest_rank(&times, q).unwrap_or(0.0);
    let median = if per_frame {
        q(0.5)
    } else {
        nearest_rank(&middle, 0.5).unwrap_or(0.0)
    };
    // (A frame of no time at all: the clock's step, a microsecond.)
    let fps = |ms: f64| 1000.0 / ms.max(0.001);
    let (vram_growth_mb, ram_growth_mb, growth_window_s) = growth(&measured);
    Some(Board {
        seconds: total_ms / 1000.0,
        frames: times.len(),
        per_frame,
        rows: measured.len(),
        rows_left_out,
        fps_average: times.len() as f64 * 1000.0 / total_ms,
        fps_median: fps(median),
        low_1pct: fps(q(0.99)),
        low_01pct: fps(q(0.999)),
        ms_p95: q(0.95),
        ms_p99: q(0.99),
        longest_ms: times[times.len() - 1],
        within_60hz_pct: per_frame.then(|| {
            100.0 * times.partition_point(|&ms| ms <= 16.667) as f64 / times.len() as f64
        }),
        over_50: times.iter().filter(|&&ms| ms > 50.0).count(),
        over_100: times.iter().filter(|&&ms| ms > 100.0).count(),
        vram_growth_mb,
        ram_growth_mb,
        growth_window_s,
        ms_per_1000_draws: (drawn > 0.0).then(|| drawn_ms / drawn * 1000.0),
    })
}

/// The memory's growth over the rows (in time order): the mean of the last
/// window less the mean of the first, each a minute long, or half the time
/// the rows tell when that is under two minutes. A row belongs to the first
/// window when its second ended in it, to the last when it ended in it
/// (the rows' seconds laid end to end, the PC's clock aside). A reading of
/// 0 is none (a query that failed, a log without the column); a window
/// without a reading has no growth.
fn growth(rows: &[&Row]) -> (Option<f64>, Option<f64>, f64) {
    if rows.len() < 2 {
        return (None, None, 0.0);
    }
    // Where each row's second ended, from the first's start.
    let ends: Vec<f64> = rows
        .iter()
        .scan(0.0, |at, r| {
            *at += r.span;
            Some(*at)
        })
        .collect();
    let to = ends[ends.len() - 1];
    let window = GROWTH_WINDOW_S.min(to / 2.0);
    // (A window shorter than a row still has the row at its end.)
    let first = |i: usize| i == 0 || ends[i] <= window;
    let last = |i: usize| i == rows.len() - 1 || ends[i] > to - window;
    let mean = |pick: &dyn Fn(&Row) -> f64, of: &dyn Fn(usize) -> bool| {
        let v: Vec<f64> = (0..rows.len())
            .filter(|&i| of(i))
            .map(|i| pick(rows[i]))
            .filter(|&mb| mb > 0.0)
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    };
    let of = |pick: &dyn Fn(&Row) -> f64| Some(mean(pick, &last)? - mean(pick, &first)?);
    (of(&|r| r.vram_used_mb), of(&|r| r.ram_private_mb), window)
}

impl Board {
    /// Frames over 50 and 100 ms a minute.
    pub fn per_minute(&self, count: usize) -> f64 {
        count as f64 * 60.0 / self.seconds
    }

    /// How the frames were had, for a report.
    pub fn source(&self) -> &'static str {
        if self.per_frame {
            "per frame"
        } else {
            "estimated from the seconds' percentiles"
        }
    }

    /// One line of a report.
    pub fn text(&self, min_draws: f64) -> String {
        let r1 = |v: f64| format!("{v:.1}");
        let mb = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:+.0} MB"));
        let at_least = if self.per_frame { "" } else { " (at least)" };
        let mut line = format!(
            "{:.0} s, {} frames ({}): fps average {} median {} 1% low {} 0.1% low {}; frame time p95 {} ms p99 {} ms longest {} ms; \
             frames over 50/100 ms {}/{}{at_least}, {:.2}/{:.2} a minute; VRAM {}, RAM {} from the first {:.0} s to the last",
            self.seconds,
            self.frames,
            self.source(),
            r1(self.fps_average),
            r1(self.fps_median),
            r1(self.low_1pct),
            r1(self.low_01pct),
            r1(self.ms_p95),
            r1(self.ms_p99),
            r1(self.longest_ms),
            self.over_50,
            self.over_100,
            self.per_minute(self.over_50),
            self.per_minute(self.over_100),
            mb(self.vram_growth_mb),
            mb(self.ram_growth_mb),
            self.growth_window_s,
        );
        if let Some(pct) = self.within_60hz_pct {
            line += &format!(", {pct:.2}% of frames within 16.667 ms");
        }
        if let Some(ms) = self.ms_per_1000_draws {
            line += &format!("; {ms:.2} ms a frame per 1,000 draws");
        }
        if self.rows_left_out > 0 {
            line += &format!(
                "; {} s left out: under {min_draws:.0} draws a frame, or right after such a second (menus, loading)",
                self.rows_left_out
            );
        }
        line
    }

    pub fn json(&self) -> Json {
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        Json::obj()
            .with("frame_times", self.source())
            .with("seconds", r2(self.seconds))
            .with("frames", self.frames)
            .with("rows", self.rows)
            .with("rows_left_out", self.rows_left_out)
            .with(
                "fps",
                Json::obj()
                    .with("average", r2(self.fps_average))
                    .with("median", r2(self.fps_median))
                    .with("low_1pct", r2(self.low_1pct))
                    .with("low_0_1pct", r2(self.low_01pct)),
            )
            .with(
                "frame_ms",
                Json::obj()
                    .with("p95", r2(self.ms_p95))
                    .with("p99", r2(self.ms_p99))
                    .with("longest", r2(self.longest_ms)),
            )
            .with("within_60hz_pct", self.within_60hz_pct.map(r2))
            .with("frames_over_50_ms", self.over_50)
            .with("frames_over_100_ms", self.over_100)
            .with("over_50_ms_per_minute", r2(self.per_minute(self.over_50)))
            .with("over_100_ms_per_minute", r2(self.per_minute(self.over_100)))
            .with("vram_growth_mb", self.vram_growth_mb.map(r2))
            .with("ram_growth_mb", self.ram_growth_mb.map(r2))
            .with("growth_window_s", r2(self.growth_window_s))
            .with(
                "ms_per_1000_draws",
                self.ms_per_1000_draws
                    .map(|v| (v * 1000.0).round() / 1000.0),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::parse;

    /// The layer's performance logs of three runs by hand (10 December
    /// 2026, title 1.0.2.1, before the layer wrote every frame's time):
    /// menus, a loading screen, then the world.
    const RUNS: [&str; 3] = [
        include_str!("../tests/fixtures/perf-20261210-130520.csv"),
        include_str!("../tests/fixtures/perf-20261210-130925.csv"),
        include_str!("../tests/fixtures/perf-20261210-131332.csv"),
    ];

    fn whole(text: &str) -> Board {
        let rows = parse(text).unwrap();
        board(&rows.iter().collect::<Vec<_>>(), 1000.0).unwrap()
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-3 * b.abs().max(1.0)
    }

    /// Every figure of each run against one worked out apart from this
    /// code (the same definitions in a script of a few lines, over the
    /// same files).
    #[test]
    fn the_fixtures_figures() {
        // rows, left out, frames, seconds, average, median, 1% low, 0.1% low, p95, p99, longest,
        // over 50, over 100, VRAM growth, RAM growth, ms per 1,000 draws
        type Want = (usize, usize, usize, [f64; 8], [usize; 2], [f64; 3]);
        let want: [Want; 3] = [
            (
                166,
                49,
                7837,
                [
                    168.569, 46.4913, 47.4158, 33.6134, 17.1145, 25.31, 29.75, 1108.3,
                ],
                [10, 2],
                [823.421, 417.041, 3.07245],
            ),
            (
                168,
                39,
                6090,
                [
                    171.293, 35.5531, 36.6972, 23.3863, 11.919, 36.18, 42.76, 1565.67,
                ],
                [33, 2],
                [800.236, 424.294, 4.00052],
            ),
            (
                165,
                42,
                7018,
                [
                    167.073, 42.0056, 42.3908, 30.7882, 20.5677, 27.75, 32.48, 99.66,
                ],
                [6, 0],
                [841.73, 531.39, 3.39627],
            ),
        ];
        for (text, (rows, left, frames, f, over, mem)) in RUNS.iter().zip(want) {
            let b = whole(text);
            assert!(!b.per_frame);
            assert_eq!(
                (b.rows, b.rows_left_out, b.frames),
                (rows, left, frames),
                "{b:?}"
            );
            let got = [
                b.seconds,
                b.fps_average,
                b.fps_median,
                b.low_1pct,
                b.low_01pct,
                b.ms_p95,
                b.ms_p99,
                b.longest_ms,
            ];
            for (g, w) in got.iter().zip(f) {
                assert!(near(*g, w), "{g} against {w}: {b:?}");
            }
            assert_eq!([b.over_50, b.over_100], over, "{b:?}");
            assert!(
                near(b.per_minute(b.over_50), over[0] as f64 * 60.0 / f[0]),
                "{b:?}"
            );
            assert!(
                near(b.vram_growth_mb.unwrap(), mem[0]) && near(b.ram_growth_mb.unwrap(), mem[1]),
                "{b:?}"
            );
            assert!(near(b.ms_per_1000_draws.unwrap(), mem[2]), "{b:?}");
            assert_eq!(b.growth_window_s, 60.0);
        }
    }

    #[test]
    fn the_fixtures_menus_and_loading_are_left_out() {
        let rows = parse(RUNS[0]).unwrap();
        // Everything: the menus' and the loading screen's long frames count.
        let all = board(&rows.iter().collect::<Vec<_>>(), 0.0).unwrap();
        assert_eq!((all.rows, all.rows_left_out), (rows.len(), 0));
        assert!(near(all.longest_ms, 2078.36), "{all:?}");
        // Under 1000 draws (the boot screens and menus draw 1 to 40, the
        // loading screen 6 and 165) and the second after: the world only.
        let b = whole(RUNS[0]);
        let first = rows
            .iter()
            .position(|r| r.draws.unwrap() >= 1000.0)
            .unwrap();
        assert_eq!(
            rows[first].fps, 1.9,
            "the second that crossed into the world: its frame is the loading's"
        );
        assert_eq!(
            b.rows_left_out,
            first
                + 1
                + rows[first..]
                    .iter()
                    .filter(|r| r.draws.unwrap() < 1000.0)
                    .count()
                    * 2
        );
        assert!(b.longest_ms < 1200.0 && b.fps_average > all.fps_average - 5.0);
        // The gate's way: a stretch, its first second left out.
        let from = rows[first].t;
        let seg = inside(&rows, &[(from, from + 60.5)]);
        let (i, j) = (
            rows.iter().position(|r| r.t == seg[0].t).unwrap(),
            seg.len(),
        );
        assert!(rows[i - 1].t < from + 1.0 && seg[0].t >= from + 1.0);
        assert!(seg[j - 1].t <= from + 60.5 && rows[i + j].t > from + 60.5);
        assert!((55..=60).contains(&j), "{j}");
        let b = board(&seg, 1000.0).unwrap();
        assert_eq!((b.rows, b.rows_left_out), (j, 0));
        // Two stretches: their rows once each, in the log's order.
        let two = inside(&rows, &[(from, from + 30.0), (from + 20.0, from + 40.0)]);
        assert!(two.windows(2).all(|w| w[0].t < w[1].t));
        assert_eq!(two.len(), inside(&rows, &[(from, from + 40.0)]).len());
    }

    fn row(t: f64, presents: &[f64], draws: Option<f64>, vram: f64) -> Row {
        let mut sorted = presents.to_vec();
        sorted.sort_by(f64::total_cmp);
        let at = |q: f64| sorted[layer_rank(sorted.len(), q)];
        Row {
            t,
            span: presents.iter().sum::<f64>() / 1000.0,
            dropped: Some(0.0),
            mark: 0,
            fps: presents.len() as f64 * 1000.0 / presents.iter().sum::<f64>(),
            present_p50: at(0.5),
            present_p95: Some(at(0.95)),
            present_p99: at(0.99),
            present_max: at(1.0),
            presents: presents.to_vec(),
            draws,
            draws_before: None,
            process_cpu: 0.0,
            thread: String::new(),
            thread_pct: 0.0,
            submit_pct: 0.0,
            ram_private_mb: vram / 2.0,
            vram_used_mb: vram,
            vram_budget_mb: 0.0,
            pipelines_making: 0.0,
            card_busy_pct: None,
            gpu_3d_pct: None,
            adapter_load_pct: None,
        }
    }

    #[test]
    fn refresh_budget_uses_exact_intervals_only() {
        let mut r = row(1.0, &[16.668, 16.666, 16.667], None, 0.0);
        let b = board(&[&r], 0.0).unwrap();
        assert!(near(b.within_60hz_pct.unwrap(), 200.0 / 3.0));
        assert!(b.text(0.0).contains("66.67%"));
        r.presents.clear();
        assert_eq!(board(&[&r], 0.0).unwrap().within_60hz_pct, None);
    }

    #[test]
    fn every_frames_time_gives_the_leaderboards_figures() {
        // 1000 frames in ten seconds' rows: 990 of 10 ms, 9 of 40 ms, one of 120 ms.
        let mut frames = vec![10.0; 990];
        frames.extend([40.0; 9]);
        frames.push(120.0);
        frames.rotate_left(400);
        let rows: Vec<Row> = frames
            .chunks(100)
            .enumerate()
            .map(|(i, c)| row(i as f64 + 1.0, c, Some(5000.0), 1000.0 + i as f64 * 10.0))
            .collect();
        let b = board(&rows.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert!(b.per_frame);
        assert_eq!((b.frames, b.rows, b.rows_left_out), (1000, 10, 0));
        let ms = 990.0 * 10.0 + 9.0 * 40.0 + 120.0;
        assert!(near(b.seconds, ms / 1000.0));
        assert!(near(b.fps_average, 1000.0 * 1000.0 / ms));
        assert_eq!(b.fps_median, 100.0);
        // The 99th percentile is the frame at 990 of 1000 sorted: 40 ms; the 99.9th, at 999: 120 ms.
        assert_eq!((b.ms_p99, b.low_1pct), (40.0, 25.0));
        assert!(near(b.low_01pct, 1000.0 / 120.0));
        assert_eq!((b.ms_p95, b.longest_ms), (10.0, 120.0));
        assert_eq!((b.over_50, b.over_100), (1, 1));
        assert!(near(b.per_minute(1), 60.0 / b.seconds));
        // Draws: 5000 a frame, every frame.
        assert!(near(
            b.ms_per_1000_draws.unwrap(),
            ms / (5000.0 * 1000.0) * 1000.0
        ));
        // Ten rows of about a second: under two minutes, each window is half the time.
        assert!(near(
            b.growth_window_s,
            rows.iter().map(|r| r.span).sum::<f64>() / 2.0
        ));
        assert!(
            b.vram_growth_mb.unwrap() > 0.0
                && near(b.ram_growth_mb.unwrap(), b.vram_growth_mb.unwrap() / 2.0)
        );
        let j = b.json();
        assert_eq!(j.at(&["fps", "low_1pct"]).and_then(Json::num), Some(25.0));
        assert_eq!(j.get("frame_times").and_then(Json::str), Some("per frame"));
        assert!(
            b.text(1000.0).contains("1% low 25.0 0.1% low 8.3"),
            "{}",
            b.text(1000.0)
        );
    }

    #[test]
    fn memory_growth_is_the_last_minute_against_the_first() {
        // Ten minutes of rows, the card's memory 2 MB more each second.
        let rows: Vec<Row> = (1..=600)
            .map(|s| {
                row(
                    s as f64,
                    &[1000.0 / 60.0; 60],
                    Some(4000.0),
                    1000.0 + 2.0 * s as f64,
                )
            })
            .collect();
        let b = board(&rows.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!(b.growth_window_s, 60.0);
        // The first minute's rows 1..=60 (mean 61.5 s), the last's 541..=600 (mean 570.5 s).
        assert!(
            near(b.vram_growth_mb.unwrap(), 2.0 * (570.5 - 30.5)),
            "{b:?}"
        );
        // A log without the memory columns (0 in every row): no growth.
        let none: Vec<Row> = (1..=5)
            .map(|s| row(s as f64, &[16.0; 60], Some(4000.0), 0.0))
            .collect();
        let b = board(&none.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!((b.vram_growth_mb, b.ram_growth_mb), (None, None));
    }

    #[test]
    fn short_and_empty_measurements_divide_by_nothing() {
        assert_eq!(board(&[], 1000.0), None);
        // One row: figures, no growth.
        let one = [row(1.0, &[20.0; 50], Some(3000.0), 500.0)];
        let b = board(&one.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!(
            (b.frames, b.vram_growth_mb, b.growth_window_s),
            (50, None, 0.0)
        );
        assert!(b.fps_average.is_finite() && b.per_minute(b.over_50) == 0.0);
        // Only menus: nothing left.
        let menus = [
            row(1.0, &[16.0; 60], Some(20.0), 500.0),
            row(2.0, &[16.0; 60], Some(20.0), 500.0),
        ];
        assert_eq!(board(&menus.iter().collect::<Vec<_>>(), 1000.0), None);
        // No draws column: nothing is left out, and there is no frame time per draw.
        let unknown = [
            row(1.0, &[16.0; 60], None, 500.0),
            row(2.0, &[16.0; 60], None, 500.0),
        ];
        let b = board(&unknown.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!((b.rows, b.ms_per_1000_draws), (2, None));
        // Frames of no time (the clock's step): no division by zero.
        let zero = [row(1.0, &[0.0, 0.0], Some(3000.0), 1.0)];
        assert_eq!(board(&zero.iter().collect::<Vec<_>>(), 1000.0), None);
        let mut nearly = row(1.0, &[0.0, 16.0], Some(3000.0), 1.0);
        nearly.presents = vec![0.0, 16.0];
        let b = board(&[&nearly], 1000.0).unwrap();
        assert!(b.fps_median.is_finite() && b.fps_average.is_finite());
        // Percentiles of one, of none.
        assert_eq!(nearest_rank(&[7.0], 0.999), Some(7.0));
        assert_eq!(nearest_rank(&[], 0.5), None);
        assert_eq!(nearest_rank(&[1.0, 2.0, 3.0, 4.0], 1.0), Some(4.0));
        assert_eq!(nearest_rank(&[1.0, 2.0, 3.0, 4.0], 0.5), Some(3.0));
    }

    #[test]
    fn a_second_without_its_frames_is_made_up_from_its_percentiles() {
        let mut r = row(1.0, &[16.0; 60], Some(3000.0), 1.0);
        r.presents.clear();
        (r.present_p50, r.present_p95, r.present_p99, r.present_max) =
            (16.0, Some(20.0), 30.0, 90.0);
        // 60 frames: the layer took the median at 30 (of 0..60), the 95th at 56, the 99th at 58, the longest at 59.
        let f = estimate(&r, 60);
        assert_eq!(f.len(), 60);
        // Below the median nothing is known; from it on, the floor of each frame.
        assert!(f[..30].iter().all(Option::is_none));
        assert!(f[30..56].iter().all(|&ms| ms == Some(16.0)));
        assert_eq!(
            (f[56], f[57], f[58], f[59]),
            (Some(20.0), Some(20.0), Some(30.0), Some(90.0))
        );
        // One frame: the longest is the frame.
        assert_eq!(estimate(&r, 1), vec![Some(90.0)]);
        // Without the 95th percentile (an older log): the median up to the 99th.
        r.present_p95 = None;
        assert_eq!(estimate(&r, 60)[57], Some(16.0));
        // The frames a row tells of: its rate over its seconds.
        r.fps = 33.3;
        r.span = 1.5;
        assert_eq!(frames_of(&r), 50);
        let b = board(&[&r], 1000.0).unwrap();
        assert!(!b.per_frame && b.frames == 50 && near(b.seconds, 1.5));
        assert!(b.text(1000.0).contains("(at least)"));
        // A row with its frames among rows without: all are made up.
        let with = row(2.5, &[16.0; 60], Some(3000.0), 1.0);
        assert!(!board(&[&r, &with], 1000.0).unwrap().per_frame);
    }

    #[test]
    fn made_up_frames_are_counted_over_50_ms_only_where_the_row_says_so() {
        // A second of 15 frames with a median of 60 ms: half of them may have been quicker than 50 ms.
        let mut r = row(1.0, &[66.7; 15], Some(3000.0), 1.0);
        r.presents.clear();
        (r.present_p50, r.present_p95, r.present_p99, r.present_max) =
            (60.0, Some(65.0), 70.0, 80.0);
        (r.fps, r.span) = (15.0, 1.0);
        let b = board(&[&r], 1000.0).unwrap();
        // From the median's rank (7 of 0..15) on: 8 frames, each at least 60 ms.
        assert_eq!((b.frames, b.over_50, b.over_100), (15, 8, 0));
        // The median is the median.
        assert!(near(b.fps_median, 1000.0 / 60.0));
        assert_eq!(b.longest_ms, 80.0);
    }

    #[test]
    fn the_second_after_a_loading_screen_is_left_out_where_a_stretch_starts() {
        // A loading second, then one that carries its last long frame, then two of play.
        let mut loading = row(1.0, &[900.0], Some(10.0), 1.0);
        loading.span = 1.0;
        let mut crossed = row(2.0, &[900.0, 20.0], Some(3000.0), 1.0);
        crossed.draws_before = Some(10.0);
        let mut play = row(3.0, &[20.0; 50], Some(3000.0), 1.0);
        play.draws_before = Some(3000.0);
        let mut more = row(4.0, &[20.0; 50], Some(3000.0), 1.0);
        more.draws_before = Some(3000.0);
        let log = [loading, crossed, play, more];
        let whole = board(&log.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!((whole.rows_left_out, whole.longest_ms), (2, 20.0));
        // A stretch that starts with the crossing second leaves it out all the same.
        let stretch = board(&inside(&log, &[(0.5, 4.0)]), 1000.0).unwrap();
        assert_eq!((stretch.rows_left_out, stretch.longest_ms), (1, 20.0));
    }

    #[test]
    fn a_memory_reading_of_nothing_is_no_reading() {
        let mut rows: Vec<Row> = (1..=4)
            .map(|s| row(s as f64, &[20.0; 50], Some(3000.0), 5000.0))
            .collect();
        rows[0].vram_used_mb = 0.0;
        let b = board(&rows.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        // The first window (rows 1 and 2) has one reading, 5000: no growth.
        assert_eq!(b.vram_growth_mb, Some(0.0));
        // A window with no reading at all: no growth to tell.
        rows[1].vram_used_mb = 0.0;
        let b = board(&rows.iter().collect::<Vec<_>>(), 1000.0).unwrap();
        assert_eq!(b.vram_growth_mb, None);
        assert_eq!(b.ram_growth_mb, Some(0.0));
    }
}
