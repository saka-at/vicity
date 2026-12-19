//! The layer's performance log (`VICITY_PERF_LOG=1`: `logs\perf-<time>.csv`,
//! vicity-gpu perflog.rs): a row a second, where the frame lines of the log
//! come every five. With it a run's numbers stand on a second's frames each:
//! a segment of a minute has sixty of them, and each row has the times
//! between its presents (median, 95th and 99th percentile, the longest), the
//! CPU the process took and its busiest thread, and memory.
//!
//! The columns are found by their names in the header, so a log with more
//! or fewer of them still reads; a row that does not parse is left out.
//! A layer from this tree on also writes every time between the second's
//! presents (`presents_us`): the frames themselves, for the figures of
//! [`crate::board`].

use crate::json::Json;
use crate::report::percentile;

/// How far the PC's clock and the log's steady one may part over a row
/// before the steady one is taken: the steady one is written to the tenth.
const STEADY_SLACK_S: f64 = 0.2;

/// The layer samples after one second. Allow 1 ms timestamp error at each edge.
pub(crate) const MIN_ROW_MS: i64 = 998;
/// Longer rows need present evidence and must not straddle a marker.
pub(crate) const STALL_MS: i64 = 1500;

/// One second's row: what the report uses of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// When the row was written, seconds since 1970 (the log lines' clock).
    pub t: f64,
    /// The seconds the row tells: from the row before it (1 for the first).
    pub span: f64,
    /// Dropped work per frame. None means the log cannot establish zero.
    pub dropped: Option<f64>,
    /// The marks dropped so far (Ctrl+F3).
    pub mark: u32,
    pub fps: f64,
    /// The times between the second's presents, ms.
    pub present_p50: f64,
    /// (None in a log without the column.)
    pub present_p95: Option<f64>,
    pub present_p99: f64,
    pub present_max: f64,
    /// Every time between the second's presents, ms (empty in a log of a
    /// layer that does not write them).
    pub presents: Vec<f64>,
    /// Draws a frame (None in a log without the column).
    pub draws: Option<f64>,
    /// The draws a frame of the row before it in the log (None for the first).
    pub draws_before: Option<f64>,
    /// The process's share of every core, percent.
    pub process_cpu: f64,
    /// The busiest thread and its share of one core, percent.
    pub thread: String,
    pub thread_pct: f64,
    /// The submitting thread's share of one core, percent.
    pub submit_pct: f64,
    pub ram_private_mb: f64,
    pub vram_used_mb: f64,
    pub vram_budget_mb: f64,
    pub pipelines_making: f64,
    /// Time with work queued, including fence waits. Older logs can also
    /// report 100 when queue watchers were disabled.
    pub card_busy_pct: Option<f64>,
    /// Windows 3D engine use for this process, independent of queue waits.
    pub gpu_3d_pct: Option<f64>,
    /// ADLX load for the whole adapter, including other applications.
    pub adapter_load_pct: Option<f64>,
}

/// The rows of a performance log, or why it is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Log {
    rows: Vec<Row>,
    pub malformed: usize,
    pub out_of_order: usize,
    pub clock_reset: bool,
    pub invalid_cells: bool,
}

impl std::ops::Deref for Log {
    type Target = Vec<Row>;
    fn deref(&self) -> &Self::Target { &self.rows }
}

impl std::ops::DerefMut for Log {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.rows }
}

pub fn parse(text: &str) -> Result<Log, String> {
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap_or("").trim_start_matches('\u{feff}').split(',').map(str::trim).collect();
    let col = |name: &str| header.iter().position(|h| *h == name);
    let need = |name: &str| col(name).ok_or_else(|| format!("no column {name}: not a performance log (VICITY_PERF_LOG)"));
    let (t, fps, p50, p99, max) = (need("unix_ms")?, need("fps")?, need("present_p50_ms")?, need("present_p99_ms")?, need("present_max_ms")?);
    let optional = ["draws", "process_cpu_pct", "thread1", "thread1_pct", "submit_pct", "ram_private_mb", "vram_used_mb", "vram_budget_mb", "pipelines_making", "card_busy_pct"].map(col);
    let gpu_3d = col("gpu_3d_pct");
    let adapter_load = col("adapter_load_pct");
    let (p95, mark, presents, clock) = (col("present_p95_ms"), col("mark"), col("presents_us"), col("seconds"));
    let dropped = col("dropped");
    let mut log = Log::default();
    let rows = &mut log.rows;
    // The log's own clock (seconds since it started, a steady clock) of the row before, and its draws.
    let mut last_clock: Option<f64> = None;
    for line in lines {
        let cells: Vec<&str> = line.split(',').collect();
        // Optional columns otherwise silently turn overflow into missing data.
        log.invalid_cells |= cells.iter().any(|cell| cell.trim().parse::<f64>().is_ok_and(|n| !n.is_finite()));
        let num = |i: usize| cells.get(i).and_then(|c| c.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
        let opt = |i: Option<usize>| i.and_then(num).unwrap_or(0.0);
        let (Some(t), Some(fps), Some(p50), Some(p99), Some(max)) = (num(t), num(fps), num(p50), num(p99), num(max)) else {
            log.malformed += 1;
            continue;
        };
        let t = t / 1000.0;
        // (Times that are no number are left out: a cut row loses its last.)
        let presents: Vec<f64> = presents
            .and_then(|i| cells.get(i))
            .map(|c| c.split_whitespace().filter_map(|w| {
                let us = w.parse::<u32>().ok();
                log.invalid_cells |= us.is_none();
                us
            }).map(|us| f64::from(us) / 1000.0).collect())
            .unwrap_or_default();
        // The seconds a row tells: by the PC's clock (to the millisecond), unless the log's steady clock (to the
        // tenth, `seconds`) says otherwise: the PC's clock was set forward or back during the run.
        let steady = clock.and_then(num);
        log.invalid_cells |= clock.is_some() && steady.is_none();
        if let Some(prev) = rows.last() {
            log.clock_reset |= t <= prev.t || steady.zip(last_clock).is_some_and(|(now, before)| {
                now <= before || ((t - prev.t) - (now - before)).abs() > STEADY_SLACK_S
            });
        }
        let span = match (rows.last(), steady, last_clock) {
            (None, _, _) => 1.0,
            (Some(r), Some(now), Some(before)) => {
                let (wall, kept) = (t - r.t, now - before);
                if (wall - kept).abs() <= STEADY_SLACK_S { wall } else { kept }
            }
            (Some(r), _, _) => t - r.t,
        };
        if span <= 0.0 {
            log.out_of_order += 1;
            // A row out of order: its second cannot be placed.
            continue;
        }
        last_clock = steady.or(last_clock);
        rows.push(Row {
            t,
            span,
            dropped: dropped.and_then(num),
            mark: mark.and_then(num).map_or(0, |m| m as u32),
            fps,
            present_p50: p50,
            present_p95: p95.and_then(num),
            present_p99: p99,
            present_max: max,
            presents,
            draws: optional[0].and_then(num),
            draws_before: rows.last().and_then(|r| r.draws),
            process_cpu: opt(optional[1]),
            thread: optional[2].and_then(|i| cells.get(i)).map_or(String::new(), |c| c.trim().to_owned()),
            thread_pct: opt(optional[3]),
            submit_pct: opt(optional[4]),
            ram_private_mb: opt(optional[5]),
            vram_used_mb: opt(optional[6]),
            vram_budget_mb: opt(optional[7]),
            pipelines_making: opt(optional[8]),
            card_busy_pct: optional[9].and_then(num),
            gpu_3d_pct: gpu_3d.and_then(num).filter(|v| (0.0..=100.0).contains(v)),
            adapter_load_pct: adapter_load.and_then(num).filter(|v| (0.0..=100.0).contains(v)),
        });
    }
    Ok(log)
}

/// What the rows of a stretch of the run say.
#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    /// Rows (seconds) in the stretch.
    pub seconds: usize,
    /// Of the seconds' rates: the median, the 5th and the 1st percentile,
    /// the lowest.
    pub fps_median: f64,
    pub fps_p5: f64,
    pub fps_p1: f64,
    pub fps_min: f64,
    /// Of the seconds' 99th percentile times between presents: the median
    /// and the worst.
    pub present_p99_median: f64,
    pub present_p99_worst: f64,
    /// The longest time between two presents, and when its second ended.
    pub present_longest: f64,
    pub present_longest_at: f64,
    /// Seconds whose longest time between presents was over 50 and 100 ms.
    pub over_50: usize,
    pub over_100: usize,
    pub process_cpu_median: f64,
    /// The thread that was the busiest in most seconds, in how many, and
    /// the median of its share of one core in those.
    pub busiest: String,
    pub busiest_seconds: usize,
    pub busiest_pct_median: f64,
    pub submit_pct_median: f64,
    pub ram_private_max_mb: f64,
    pub vram_used_max_mb: f64,
    /// Seconds in which pipelines were being made (shader compilation).
    pub making_seconds: usize,
}

/// The statistics of the rows written in `from..=to` (a row tells the second
/// before it, so one right after `from` is not the stretch's: a row counts
/// from `from` + 1 s on).
pub fn stats(rows: &[Row], from: f64, to: f64) -> Option<Stats> {
    let inside: Vec<&Row> = rows.iter().filter(|r| r.t >= from + 1.0 && r.t <= to).collect();
    if inside.is_empty() {
        return None;
    }
    let sorted = |f: &dyn Fn(&Row) -> f64| {
        let mut v: Vec<f64> = inside.iter().map(|r| f(r)).collect();
        v.sort_by(f64::total_cmp);
        v
    };
    let q = |v: &[f64], q: f64| percentile(v, q).unwrap_or(0.0);
    let fps = sorted(&|r| r.fps);
    let p99 = sorted(&|r| r.present_p99);
    let longest = inside.iter().max_by(|a, b| a.present_max.total_cmp(&b.present_max))?;
    // The busiest thread: the name most seconds had on top.
    let mut names: Vec<(&str, usize)> = Vec::new();
    for r in inside.iter().filter(|r| !r.thread.is_empty()) {
        match names.iter_mut().find(|n| n.0 == r.thread) {
            Some(n) => n.1 += 1,
            None => names.push((&r.thread, 1)),
        }
    }
    let busiest = names.iter().max_by_key(|n| n.1).copied().unwrap_or(("", 0));
    let mut busiest_pct: Vec<f64> = inside.iter().filter(|r| r.thread == busiest.0).map(|r| r.thread_pct).collect();
    busiest_pct.sort_by(f64::total_cmp);
    Some(Stats {
        seconds: inside.len(),
        fps_median: q(&fps, 0.5),
        fps_p5: q(&fps, 0.05),
        fps_p1: q(&fps, 0.01),
        fps_min: fps[0],
        present_p99_median: q(&p99, 0.5),
        present_p99_worst: p99[p99.len() - 1],
        present_longest: longest.present_max,
        present_longest_at: longest.t,
        over_50: inside.iter().filter(|r| r.present_max > 50.0).count(),
        over_100: inside.iter().filter(|r| r.present_max > 100.0).count(),
        process_cpu_median: q(&sorted(&|r| r.process_cpu), 0.5),
        busiest: busiest.0.to_owned(),
        busiest_seconds: busiest.1,
        busiest_pct_median: q(&busiest_pct, 0.5),
        submit_pct_median: q(&sorted(&|r| r.submit_pct), 0.5),
        ram_private_max_mb: inside.iter().map(|r| r.ram_private_mb).fold(0.0, f64::max),
        vram_used_max_mb: inside.iter().map(|r| r.vram_used_mb).fold(0.0, f64::max),
        making_seconds: inside.iter().filter(|r| r.pipelines_making > 0.0).count(),
    })
}

impl Stats {
    /// One line of a report.
    pub fn text(&self) -> String {
        let r1 = |v: f64| (v * 10.0).round() / 10.0;
        let mut line = format!(
            "{} s: fps median {} p5 {} p1 {} min {}; between presents 99th percentile median {} ms, worst {} ms; longest {} ms; seconds with one over 50/100 ms {}/{}; CPU {}% of the PC",
            self.seconds,
            r1(self.fps_median),
            r1(self.fps_p5),
            r1(self.fps_p1),
            r1(self.fps_min),
            r1(self.present_p99_median),
            r1(self.present_p99_worst),
            r1(self.present_longest),
            self.over_50,
            self.over_100,
            r1(self.process_cpu_median),
        );
        if !self.busiest.is_empty() {
            line += &format!(
                ", busiest thread {} ({}% of a core, on top in {} of {} s), submitting thread {}%",
                self.busiest,
                r1(self.busiest_pct_median),
                self.busiest_seconds,
                self.seconds,
                r1(self.submit_pct_median)
            );
        }
        if self.making_seconds > 0 {
            line += &format!("; pipelines being made in {} s", self.making_seconds);
        }
        line
    }

    pub fn json(&self) -> Json {
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        Json::obj()
            .with("seconds", self.seconds as u64)
            .with(
                "fps",
                Json::obj().with("median", r2(self.fps_median)).with("p5", r2(self.fps_p5)).with("p1", r2(self.fps_p1)).with("min", r2(self.fps_min)),
            )
            .with(
                "present_ms",
                Json::obj()
                    .with("p99_median", r2(self.present_p99_median))
                    .with("p99_worst", r2(self.present_p99_worst))
                    .with("longest", r2(self.present_longest))
                    .with("longest_at", crate::report::format_time(self.present_longest_at))
                    .with("seconds_over_50", self.over_50 as u64)
                    .with("seconds_over_100", self.over_100 as u64),
            )
            .with(
                "cpu",
                Json::obj()
                    .with("process_pct_median", r2(self.process_cpu_median))
                    .with("busiest_thread", self.busiest.as_str())
                    .with("busiest_thread_pct_median", r2(self.busiest_pct_median))
                    .with("busiest_thread_seconds", self.busiest_seconds as u64)
                    .with("submit_thread_pct_median", r2(self.submit_pct_median)),
            )
            .with("ram_private_max_mb", self.ram_private_max_mb.round())
            .with("vram_used_max_mb", self.vram_used_max_mb.round())
            .with("pipelines_making_seconds", self.making_seconds as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "unix_ms,seconds,mark,fps,frame_ms,present_p50_ms,present_p95_ms,present_p99_ms,present_max_ms,\
preparing_ms,gpu_wait_ms,copy_ms,copy_mb,copyback_ms,copyback_mb,draws,dropped,indirect,\
process_cpu_pct,thread1,thread1_pct,thread2,thread2_pct,thread3,thread3_pct,submit_pct,\
ram_private_mb,ram_commit_mb,pc_free_mb,vram_used_mb,vram_budget_mb,shared_used_mb,\
pipelines_making,shader_cache_hits,shader_cache_misses";

    fn row(second: u64, fps: f64, max: f64, thread: &str) -> String {
        format!(
            "{},{second}.0,0,{fps:.1},20.00,19.50,22.00,25.00,{max:.2},1.5,0.1,0,0,0,0,7000,0,0,31.5,{thread},88.0,b,40.0,c,10.0,61.0,9000,9500,20000,7000,15000,300,0,10,2",
            1_000_000 + second * 1000
        )
    }

    fn log(rows: &[String]) -> String {
        format!("{HEADER}\n{}\n", rows.join("\n"))
    }

    #[test]
    fn rows_are_read_by_their_columns_names() {
        let rows = parse(&log(&[row(1, 48.0, 30.0, "vicity-sub"), "not,a,row".into(), row(2, 50.0, 60.0, "vicity-sub")])).unwrap();
        assert_eq!(rows.malformed, 1);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].t, 1001.0);
        assert_eq!((rows[1].fps, rows[1].present_max, rows[1].thread.as_str()), (50.0, 60.0, "vicity-sub"));
        assert_eq!((rows[0].process_cpu, rows[0].submit_pct, rows[0].vram_used_mb), (31.5, 61.0, 7000.0));
        // Fewer columns (an older layer): the ones there are read.
        let few = parse("unix_ms,fps,present_p50_ms,present_p99_ms,present_max_ms\n5000,40,25,30,35\n").unwrap();
        assert_eq!((few[0].t, few[0].fps, few[0].thread.as_str()), (5.0, 40.0, ""));
        assert!(parse("time,value\n1,2\n").is_err());
        // Every frame's time (µs, apart by spaces) and the marks; a row out of order is left out.
        let frames = parse(
            "unix_ms,mark,fps,present_p50_ms,present_p95_ms,present_p99_ms,present_max_ms,draws,presents_us\n\
             5000,0,2,25,30,30,35,900,25000 35000\n7500,1,1,25,25,25,25,4000,25000 x\n7000,1,1,25,25,25,25,4000,1\n",
        )
        .unwrap();
        assert_eq!(frames.out_of_order, 1);
        assert!(frames.clock_reset && frames.invalid_cells);
        assert_eq!(frames.len(), 2);
        assert_eq!(
            (frames[0].presents.clone(), frames[0].span, frames[0].present_p95, frames[0].draws),
            (vec![25.0, 35.0], 1.0, Some(30.0), Some(900.0))
        );
        assert_eq!((frames[1].presents.clone(), frames[1].span, frames[1].mark), (vec![25.0], 2.5, 1));
        assert_eq!((few[0].present_p95, few[0].draws, few[0].presents.len(), few[0].mark), (None, None, 0, 0));
    }

    #[test]
    fn a_stretchs_statistics() {
        let mut lines: Vec<String> = (1..=60).map(|s| row(s, 50.0, 30.0, "vicity-sub")).collect();
        lines[9] = row(10, 20.0, 140.0, "vicity-compile");
        lines[19] = row(20, 45.0, 70.0, "vicity-sub");
        let rows = parse(&log(&lines)).unwrap();
        // The row written at the stretch's first second tells the second before it.
        let s = stats(&rows, 1000.0, 1060.0).unwrap();
        assert_eq!(s.seconds, 60);
        assert_eq!((s.fps_median, s.fps_min), (50.0, 20.0));
        assert!(s.fps_p1 < 45.0 && s.fps_p5 == 50.0);
        assert_eq!((s.present_longest, s.present_longest_at), (140.0, 1010.0));
        assert_eq!((s.over_50, s.over_100), (2, 1));
        assert_eq!((s.busiest.as_str(), s.busiest_seconds, s.busiest_pct_median), ("vicity-sub", 59, 88.0));
        assert!(s.text().contains("fps median 50 p5 50"));
        // Only the rows of the stretch.
        assert_eq!(stats(&rows, 1030.0, 1040.0).unwrap().seconds, 10);
        assert_eq!(stats(&rows, 2000.0, 2010.0), None);
    }

    #[test]
    fn a_clock_set_forward_or_back_does_not_make_or_lose_seconds() {
        let text = "unix_ms,seconds,fps,present_p50_ms,present_p99_ms,present_max_ms
                    1000000,0.0,60,16,17,18
                    1001012,1.0,60,16,17,18
                    4601020,2.0,60,16,17,18
                    1002030,3.0,60,16,17,18
                    1003040,4.0,60,16,17,18
";
        let rows = parse(text).unwrap();
        assert!(rows.clock_reset);
        assert_eq!(rows.len(), 5);
        // By the PC's clock where the two agree (to the millisecond), else by the steady one.
        let spans: Vec<f64> = rows.iter().map(|r| r.span).collect();
        for (got, want) in spans.iter().zip([1.0, 1.012, 1.0, 1.0, 1.01]) {
            assert!((got - want).abs() < 1e-9, "{spans:?}");
        }
    }
}
