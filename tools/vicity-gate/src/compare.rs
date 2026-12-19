//! `vicity-gate compare`: A/B pairs of gate summaries, compared only when
//! they differ in one intended thing (tools/gate/README.md).
//!
//! Pure: summaries in, an [`Outcome`] out.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::ops::Range;

use crate::json::Json;
use crate::report::{
    FRAME_CAP_SETTING, FRAME_EVIDENCE_GAP_MS, PER_RUN_SETTINGS, PRESENT_RESULTS_CHECKED, SCHEMA,
};

/// How far a run's time in gameplay may be from the median of all the runs
/// compared (a run that played half as long measured something else).
pub const MAX_PLAY_SPREAD: f64 = 0.20;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// What A and B are meant to differ in: `build` and/or setting names
    /// (comma-separated). Without it, at most one difference is accepted.
    pub intended: Option<String>,
    /// Compare FAIL runs too, except rejected Full7 launches. Never compare ERROR.
    pub allow_fail: bool,
    /// Display diagnostic numbers only, without declaring a winner.
    pub force: bool,
    /// Compare runs that rendered on different adapters.
    pub allow_other_adapters: bool,
    /// Runs of two PCs (a player's Benchmark beside a run of ours): other adapters allowed, the launcher and the
    /// save by content not asked to be the same (each PC has its own launcher program and its own profile in the
    /// save), and settings that name a place on the PC (a folder, a file) not counted as differences.
    pub other_pc: bool,
    /// The fewest A/B pairs a verdict needs (`--min-pairs`, never under
    /// [`MIN_PAIRS`]): a route that needs more says so. None: [`MIN_PAIRS`].
    pub min_pairs: Option<usize>,
    /// Pool runs of more than one calendar day (`--allow-multi-day`): the lab
    /// never does, so a verdict otherwise needs every run from one day.
    pub allow_multi_day: bool,
    /// The time zone the runs' calendar days are read in.
    pub zone: Zone,
}

/// The time zone of a calendar day.
#[derive(Clone, Copy, Debug, Default)]
pub enum Zone {
    /// UTC (the default of the library; the command reads this PC's zone).
    #[default]
    Utc,
    /// A fixed offset from UTC, in seconds (`--utc-offset`).
    Fixed(i64),
    /// This PC's zone: the offset from UTC, in seconds, at a time given in
    /// seconds since 1970 (None: unknown, no screen).
    Local(fn(i64) -> Option<i64>),
}

impl Zone {
    fn name(self) -> String {
        match self {
            Zone::Utc => "UTC".into(),
            Zone::Fixed(s) => format!("UTC{}{:02}:{:02}", if s < 0 { '-' } else { '+' }, s.abs() / 3600, s.abs() / 60 % 60),
            Zone::Local(_) => "local time".into(),
        }
    }

    /// The calendar day (`2026-12-18`) of `unix_us` microseconds since 1970.
    pub fn day(self, unix_us: i64) -> String {
        let s = unix_us.div_euclid(1_000_000);
        let offset = match self {
            Zone::Utc => 0,
            Zone::Fixed(o) => o,
            Zone::Local(f) => match f(s) {
                Some(offset) if (-50_400..=50_400).contains(&offset) => offset,
                _ => return "unknown".into(),
            },
        };
        let (y, m, d) = crate::report::civil_from_days((s + offset).div_euclid(86_400));
        format!("{y:04}-{m:02}-{d:02}")
    }
}

/// The fewest independent, interleaved A/B pairs (3 + 3 runs) for a verdict:
/// the lab's rule when nothing asks for more. The summaries carry no suite or
/// scenario minimum, so a route that needs more is named with `--min-pairs`
/// (the phone route: 6).
pub const MIN_PAIRS: usize = 3;

/// The launcher's Benchmark report (`launcher/src-tauri/src/bench.rs`): each of its passes holds the gate summary
/// of its run.
pub const BENCH_SCHEMA: &str = "vicity-benchmark/1";

/// Keep provenance outside the summary. No key in the input can impersonate it.
#[derive(Debug)]
pub struct Selection {
    summary: Json,
    benchmark: Option<Benchmark>,
}

impl std::ops::Deref for Selection {
    type Target = Json;
    fn deref(&self) -> &Json {
        &self.summary
    }
}

#[derive(Debug)]
struct Benchmark {
    pass: String,
    comparable: Option<bool>,
    issues: Option<Vec<String>>,
    stopped: Option<bool>,
    restore_problems: Option<u64>,
}

impl Selection {
    fn check(&self, file: &str, refusals: &mut Vec<String>) {
        let Some(b) = &self.benchmark else {
            // bench.rs hashes the preset archive. gate.ps1 hashes the save tree or writes "none".
            if self.at(&["identity", "build", "save"]).and_then(Json::str).is_some_and(|s| s.starts_with("preset:")) {
                refusals.push(format!("{file}: launcher summary without its Benchmark report"));
            }
            return;
        };
        let pass = &b.pass;
        if b.comparable != Some(true) || b.issues.as_ref().is_none_or(|v| !v.is_empty()) {
            let codes = b.issues.as_ref().map_or_else(|| "issues missing".into(), |v| v.join(", "));
            refusals.push(format!("{file}: Benchmark pass {pass} rejected or unverified ({codes})"));
        }
        if b.stopped != Some(false) {
            refusals.push(format!("{file}: Benchmark stopped or completion unverified"));
        }
        if b.restore_problems != Some(0) {
            refusals.push(format!("{file}: Benchmark restore_problems nonzero or missing"));
        }
    }
}

// Json preserves duplicate keys and get() reads the first. Check before any selection.
fn unique_keys(j: &Json, names: &[&str]) -> Result<(), String> {
    let Json::Obj(fields) = j else { return Ok(()) };
    let mut keys = BTreeSet::new();
    for (key, _) in fields {
        if names.iter().any(|name| key.eq_ignore_ascii_case(name)) && !keys.insert(key.to_ascii_lowercase()) {
            return Err(format!("duplicate or ambiguous key {key}"));
        }
    }
    Ok(())
}

// Settings are iterated by their original names. Only the cap is looked up directly.
fn summary_keys(j: &Json) -> Result<(), String> {
    unique_keys(j, &["schema", "verdict", "identity", "adapter", "settings", "segments", "gameplay",
        "thresholds", "fps", "frame_ms", "board"])?;
    let check = |path: &[&str], names: &[&str]| match j.at(path) {
        Some(obj) => unique_keys(obj, names),
        None => Ok(()),
    };
    check(&["identity"], &["nominal_seconds", "build"])?;
    check(&["identity", "build"], &["vicity_sha256", "jaxe_sha256", "title_sha256", "launcher_sha256", "input", "save"])?;
    check(&["adapter"], &["name"])?;
    check(&["settings"], &[FRAME_CAP_SETTING])?;
    if let Some(Json::Obj(fields)) = j.get("settings") {
        // Run::read collects these by exact name. An exact duplicate
        // would silently replace the first value in the map.
        let mut settings = BTreeSet::new();
        for (key, _) in fields {
            if !PER_RUN_SETTINGS.contains(&key.as_str()) && !settings.insert(key) {
                return Err(format!("duplicate setting {key}"));
            }
        }
    }
    check(&["gameplay"], &["seconds", "source", "start", "end", "windows"])?;
    check(&["thresholds"], &["skip_s", "min_draws"])?;
    check(&["fps"], &["median"])?;
    check(&["frame_ms"], &["median"])?;
    if let Some(Json::Arr(segments)) = j.get("segments") {
        for seg in segments {
            unique_keys(seg, &["name", "fps", "start", "end"])?;
            if let Some(fps) = seg.get("fps") {
                unique_keys(fps, &["median"])?;
            }
        }
    }
    check(&["board"], &["interior", "measured", "min_draws", "figures", "segments", "eligibility"])?;
    check(&["board", "figures"], &["frame_times", "frames", "seconds", "rows", "rows_left_out"])?;
    check(&["board", "interior"], &["fps", "frame_ms", "frame_times", "rows", "frames", "seconds", "rows_left_out"])?;
    check(&["board", "interior", "fps"], &["average"])?;
    check(&["board", "interior", "frame_ms"], &["p99"])?;
    check(&["board", "eligibility"], &["play_start", "schema", "clock", "source", "confidence", "present_results", "problems", "stalls",
        "frame_windows_ms", "segments"])?;
    if let Some(board) = j.get("board") {
        for seg in list(board, "segments").unwrap_or_default() {
            unique_keys(seg, &["name", "frame_times", "seconds", "rows", "rows_left_out"])?;
        }
        if let Some(proof) = board.get("eligibility") {
            for seg in list(proof, "segments").unwrap_or_default() {
                unique_keys(seg, &["id", "name", "origin_ms", "duration_ms", "scored_us", "intervals", "crossings", "interior_us"])?;
            }
        }
    }
    for (path, _, _) in BOARD {
        check(&["board", "figures"], &[path[0]])?;
        if path.len() == 2 {
            check(&["board", "figures", path[0]], &[path[1]])?;
        }
    }
    Ok(())
}

fn safe_numbers(j: &Json) -> bool {
    match j {
        // Even diagnostic sums and squares must stay representable.
        Json::Num(n) => n.is_finite() && n.abs() <= 1e100,
        Json::Arr(items) => items.iter().all(safe_numbers),
        Json::Obj(fields) => fields.iter().all(|(_, v)| safe_numbers(v)),
        _ => true,
    }
}

pub fn summary_of(file: &str, j: Json, pass: Option<&str>) -> Result<Selection, String> {
    if !safe_numbers(&j) {
        return Err(format!("{file}: non-finite or out-of-range numeric input"));
    }
    let context = |e| format!("{file}: {e}");
    unique_keys(&j, &["schema"]).map_err(context)?;
    if j.get("schema").and_then(Json::str) != Some(BENCH_SCHEMA) {
        if ["passes", "stopped", "restore_problems", "comparable", "issues", "summary", "pass"].iter().any(|k| j.get(k).is_some()) {
            return Err(format!("{file}: misplaced Benchmark fields"));
        }
        summary_keys(&j).map_err(context)?;
        return Ok(Selection { summary: j, benchmark: None });
    }
    unique_keys(&j, &["passes", "stopped", "restore_problems"]).map_err(context)?;
    let flag = |obj: &Json, key: &str| match obj.get(key) {
        Some(Json::Bool(v)) => Ok(Some(*v)),
        None => Ok(None),
        _ => Err(format!("{file}: expected boolean {key}")),
    };
    if ["pass", "summary", "issues", "comparable", "benchmark_rejection"].iter().any(|k| j.get(k).is_some()) {
        return Err(format!("{file}: misplaced Benchmark pass fields"));
    }
    let stopped = flag(&j, "stopped")?;
    let restore_problems = match j.get("restore_problems") {
        Some(Json::Num(n)) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
        None => None,
        _ => return Err(format!("{file}: invalid restore_problems count")),
    };
    let want = pass.unwrap_or("standard");
    let Some(Json::Arr(passes)) = j.get("passes") else {
        return Err(format!("{file}: a Benchmark report without passes"));
    };
    let mut have = Vec::new();
    let mut selected = None;
    for p in passes {
        unique_keys(p, &["pass", "summary", "issues", "comparable"]).map_err(context)?;
        let name = p.get("pass").and_then(Json::str).filter(|s| !s.is_empty() && s.trim() == *s)
            .ok_or_else(|| format!("{file}: invalid Benchmark pass name"))?;
        if have.iter().any(|other: &&str| name.eq_ignore_ascii_case(other)) {
            return Err(format!("{file}: ambiguous Benchmark pass {name}"));
        }
        have.push(name);
        if ["stopped", "restore_problems", "passes", "benchmark_rejection"].iter().any(|k| p.get(k).is_some()) {
            return Err(format!("{file}: ambiguous Benchmark pass fields"));
        }
        let comparable = flag(p, "comparable")?;
        let issues = match p.get("issues") {
            Some(Json::Arr(items)) => {
                let mut codes = Vec::new();
                for issue in items {
                    unique_keys(issue, &["code"]).map_err(context)?;
                    let code = issue.get("code").and_then(Json::str)
                        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
                        .ok_or_else(|| format!("{file}: invalid Benchmark issue code"))?;
                    codes.push(code.to_owned());
                }
                Some(codes)
            }
            None => None,
            _ => return Err(format!("{file}: invalid Benchmark issues")),
        };
        if name == want && let Some(summary @ Json::Obj(_)) = p.get("summary") {
            summary_keys(summary).map_err(context)?;
            selected = Some(Selection {
                summary: summary.clone(),
                benchmark: Some(Benchmark { pass: name.into(), comparable, issues, stopped, restore_problems }),
            });
        }
    }
    selected.ok_or_else(|| format!("{file}: no pass {want} with a summary in this Benchmark report (it has: {}; --pass names one)", have.join(", ")))
}

/// A setting's value that names a place on the PC: a drive's path, a share's, or a place the Benchmark's report
/// put in its stead (`<install>`, `<path>`).
pub fn names_a_place(v: &str) -> bool {
    let b = v.as_bytes();
    v.contains(":\\") || v.contains(":/") || v.starts_with("\\\\") || (b.first() == Some(&b'<') && v.contains('>'))
}

pub struct Outcome {
    pub refused: bool,
    pub text: String,
    pub json: Json,
}

/// The leaderboard figures compared ([`crate::board`], the summary's
/// `board.figures`): where each is in it, its name, and whether more is
/// better.
const BOARD: &[(&[&str], &str, bool)] = &[
    (&["fps", "average"], "average fps", true),
    (&["fps", "median"], "median fps (of the frames)", true),
    (&["fps", "low_1pct"], "1% low fps", true),
    (&["fps", "low_0_1pct"], "0.1% low fps", true),
    (&["frame_ms", "p95"], "p95 frame ms", false),
    (&["frame_ms", "p99"], "p99 frame ms", false),
    (&["frame_ms", "longest"], "longest frame ms", false),
    (&["within_60hz_pct"], "frames within 16.667 ms (%)", true),
    (&["over_50_ms_per_minute"], "frames over 50 ms a minute", false),
    (&["over_100_ms_per_minute"], "frames over 100 ms a minute", false),
    (&["vram_growth_mb"], "VRAM growth MB", false),
    (&["ram_growth_mb"], "RAM growth MB", false),
    (&["ms_per_1000_draws"], "ms a frame per 1,000 draws", false),
];

/// What the verdict is read from: the scored board's average fps and p99
/// frame ms, both naming the same side past the noise. Nothing else decides.
const VERDICT: [&str; 2] = ["average fps", "p99 frame ms"];

/// The whole gameplay after the skip and the segments, each by the medians of
/// its frame lines (report.rs `segment_stats`: one line every 5 s, not the
/// performance log's seconds), include time outside the scored rows: shown,
/// never a winner (#119).
const UNSCORED: &str = "whole gameplay after the skip (unscored: diagnostic only, never a winner)";
const UNSCORED_SEGMENTS: &str = "segments' frame-line medians (unscored: diagnostic only, never a winner)";

/// Compare by segment-local ordinal. Phase can change the number of complete
/// rows by one, but must never shift an exclusion or hide a missing row.
struct Stretch {
    name: String,
    duration: i64,
    scored_us: i64,
    intervals: Vec<(i64, i64, bool)>,
}

// Two independent edges used to allow at most 999 ms each. Bound the
// actual kept time too, even with multiple exclusions and present slack.
const MAX_SCORED_DIFF_US: u64 = 2 * 999_000;

fn aligned(left: &[Stretch], right: &[Stretch]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| {
        let (x, y) = (&a.intervals, &b.intervals);
        let trailing = |s: &Stretch| s.duration - s.intervals.last().unwrap().1;
        a.name == b.name && a.duration.abs_diff(b.duration) < 500
            && x.len().abs_diff(y.len()) <= 1
            // Measure phase from the respective marker. A slightly later
            // end can fit one more full row at the very same start phase.
            && x[0].0.abs_diff(y[0].0) < 1000
            && trailing(a).abs_diff(trailing(b)) < 1000
            && a.scored_us.abs_diff(b.scored_us) <= MAX_SCORED_DIFF_US
            && x.iter().zip(y).all(|(&(start, end, keep), &(s, e, k))| {
                keep == k && (keep || (start.abs_diff(s) < 1000 && end.abs_diff(e) < 1000))
            })
            && x.iter().skip(y.len()).chain(y.iter().skip(x.len())).all(|row| row.2)
    })
}

fn integer(value: &Json) -> Option<i64> {
    let n = value.num()?;
    (n.fract() == 0.0 && n.abs() < (1u64 << 53) as f64).then_some(n as i64)
}

fn list<'a>(obj: &'a Json, key: &str) -> Option<&'a [Json]> {
    match obj.get(key)? {
        Json::Arr(items) => Some(items),
        _ => None,
    }
}

fn interval_failure(summary: &Json) -> String {
    let Some(board @ Json::Obj(_)) = summary.get("board") else {
        return "missing interval evidence (no board)".into();
    };
    let Some(proof) = board.get("eligibility") else {
        return "legacy summary without interval evidence (regenerate from complete logs)".into();
    };
    if let Some(problems) = list(proof, "problems") && !problems.is_empty() {
        let details = problems.iter().filter_map(Json::str).collect::<Vec<_>>().join(", ");
        return format!("interval evidence failed ({details})");
    }
    if proof.get("schema").and_then(Json::str).is_some_and(|s| s != "vicity-eligibility/2")
        || list(proof, "segments").is_some_and(|segments| segments.iter().any(|seg| seg.get("scored_us").is_none()))
        // From before the Present results were looked for: no proof of them.
        || proof.get("present_results").and_then(Json::str) != Some(PRESENT_RESULTS_CHECKED)
    {
        return "legacy interval evidence (regenerate from complete logs)".into();
    }
    if list(proof, "segments").is_none_or(<[_]>::is_empty)
        || list(proof, "frame_windows_ms").is_none_or(<[_]>::is_empty)
    {
        return "missing interval evidence (need segment rows and frame windows)".into();
    }
    "interval evidence failed (inconsistent board, clock or row map)".into()
}

/// Validate each record independently before comparing it. Two equally
/// incomplete or estimated maps are no proof of equal observations.
fn windows(j: &Json) -> Option<Vec<Stretch>> {
    let board = j.get("board")?;
    let figures = board.get("figures")?;
    let proof = board.get("eligibility")?;
    let gameplay = j.get("gameplay")?;
    let draws = board.get("min_draws")?.num()?;
    if proof.get("schema")?.str()? != "vicity-eligibility/2"
        || proof.get("clock")?.str()? != "gate play clock"
        || proof.get("play_start")?.str()? != gameplay.get("start")?.str()?
        || gameplay.get("source")?.str()? != "gate play clock"
        || proof.get("source")?.str()? != "unix_ms+presents_us"
        || proof.get("confidence")?.str()? != "row"
        || proof.get("present_results")?.str()? != PRESENT_RESULTS_CHECKED
        || !list(proof, "problems")?.is_empty()
        || figures.get("frame_times")?.str()? != "per frame"
        || integer(figures.get("frames")?)? <= 0
        || figures.get("seconds")?.num()? <= 0.0
        || figures.at(&["fps", "average"])?.num()? <= 0.0
        || figures.at(&["frame_ms", "p99"])?.num()? < 0.0
        || !draws.is_finite() || draws < 0.0 || draws != j.at(&["thresholds", "min_draws"])?.num()?
        || board.get("measured")?.str()?.is_empty()
    {
        return None;
    }
    let micros = |obj: &Json, key: &str| {
        let t = crate::report::parse_time(obj.get(key)?.str()?)?;
        Some((t * 1e6).round() as i64)
    };
    let ms = |us: i64| (us as f64 / 1000.).round() as i64;
    let start_us = micros(gameplay, "start")?;
    let end_us = micros(gameplay, "end")?;
    let start = ms(start_us);
    let duration = ms(end_us) - start;
    let skip_us = (j.at(&["thresholds", "skip_s"])?.num()? * 1e6).round() as i64;
    if skip_us < 0 || skip_us >= end_us - start_us { return None; }
    let skip = ms(skip_us);
    let route = j.at(&["identity", "build", "input"])?.str()?;
    if route.trim().is_empty() || route == "none" || duration <= 0
        || ((gameplay.get("seconds")?.num()? * 1000.0).round() - duration as f64).abs() > 1.0
    {
        return None;
    }
    let mut frames = Vec::new();
    for span in list(proof, "frame_windows_ms")? {
        let Json::Arr(edges) = span else { return None };
        let [a, b] = edges.as_slice() else { return None };
        let (a, b) = (integer(a)?, integer(b)?);
        if a < skip.saturating_sub(501) || a >= b || b - a > FRAME_EVIDENCE_GAP_MS
            || b > duration || frames.last().is_some_and(|&(_, end)| end != a) {
            return None;
        }
        frames.push((a, b));
    }
    if frames.is_empty() || integer(gameplay.get("windows")?)? != frames.len() as i64
        || frames[0].0 > skip.saturating_add(FRAME_EVIDENCE_GAP_MS)
        || duration - frames.last()?.1 > FRAME_EVIDENCE_GAP_MS
    {
        return None;
    }
    let recorded = list(j, "segments")?;
    let boards = list(board, "segments")?;
    let stretches = list(proof, "segments")?;
    if recorded.len() != boards.len() || recorded.len().max(1) != stretches.len() {
        return None;
    }
    let mut segments = Vec::new();
    let mut interior_rows = 0;
    let mut interior_total = 0;
    let (mut measured, mut excluded, mut previous_end) = (0, 0, start_us);
    for (id, seg) in stretches.iter().enumerate() {
        let origin = integer(seg.get("origin_ms")?)?;
        let name = seg.get("name")?.str()?;
        let length = integer(seg.get("duration_ms")?)?;
        let (from_us, to_us) = match recorded.get(id) {
            Some(actual) => (micros(actual, "start")?, micros(actual, "end")?),
            None => (start_us + skip_us, end_us),
        };
        if integer(seg.get("id")?)? != segments.len() as i64 || name.is_empty()
            || from_us < previous_end || to_us > end_us || length <= 0
            || ms(from_us) - start != origin || ms(to_us) - ms(from_us) != length
        {
            return None;
        }
        let mut intervals = Vec::new();
        let mut cursor = 0;
        let (before, left_out) = (measured, excluded);
        for span in list(seg, "intervals")? {
            let Json::Arr(parts) = span else { return None };
            let [a, b, Json::Bool(keep)] = parts.as_slice() else { return None };
            let (a, b) = (integer(a)?, integer(b)?);
            // Restore absolute CSV stamps before checking the precise
            // markers. A zero offset in the rounded map can still straddle.
            if b - a < crate::perf::MIN_ROW_MS || b > length || a < 0
                || (ms(from_us) + a) * 1000 < from_us || (ms(from_us) + b) * 1000 > to_us
                || if intervals.is_empty() { a > 1000 || b < 1000 } else { a != cursor }
            {
                return None;
            }
            if *keep { measured += 1 } else { excluded += 1 }
            intervals.push((a, b, *keep));
            cursor = b;
        }
        if measured == before || length - cursor >= crate::perf::STALL_MS {
            return None;
        }
        let middle = intervals.iter().skip(1).take(intervals.len().saturating_sub(2));
        let kept = middle.clone().filter(|r| r.2).count();
        if kept == 0 { return None; }
        interior_rows += kept;
        interior_total += middle.count();
        let first = intervals[0];
        let mut start_crossing = false;
        let mut end_crossing = false;
        for crossing in list(seg, "crossings")? {
            let Json::Arr(edges) = crossing else { return None };
            let [a, b] = edges.as_slice() else { return None };
            let (a, b) = (integer(a)?, integer(b)?);
            if !(crate::perf::MIN_ROW_MS..=crate::perf::STALL_MS).contains(&(b - a)) {
                return None;
            }
            if a <= 0 && b >= 0 && !start_crossing && (b == first.0 || (a, b) == (first.0, first.1)) {
                start_crossing = true;
            } else if a == cursor && a <= length && b >= length && !end_crossing {
                end_crossing = true;
            } else {
                return None;
            }
        }
        if (first.0 != 0 && !start_crossing) || (length - cursor >= 1000 && !end_crossing) {
            return None;
        }
        previous_end = to_us;
        if recorded.is_empty() {
            if name != "gameplay" || origin.abs_diff(skip) > 1 { return None; }
        } else {
            let actual = &recorded[id];
            let stats = &boards[id];
            if actual.get("name")?.str()? != name || stats.get("name")?.str()? != name
                || stats.get("frame_times")?.str()? != "per frame"
                || integer(stats.get("rows")?)? != measured - before
                || integer(stats.get("rows_left_out")?)? != excluded - left_out
            {
                return None;
            }
        }
        let stats = if recorded.is_empty() { figures } else { &boards[id] };
        let rounded_us = (stats.get("seconds")?.num()? * 1e6).round() as i64;
        let scored_us = integer(seg.get("scored_us")?)?;
        let kept_ms: i64 = intervals.iter().filter(|row| row.2).map(|row| row.1 - row.0).sum();
        let slack_us = (measured - before) as u64 * 2000;
        let span_us = to_us - from_us;
        if scored_us > span_us || scored_us <= 0 || scored_us.abs_diff(rounded_us) > 5000
            || scored_us.abs_diff(kept_ms.checked_mul(1000)?) > slack_us
        {
            return None;
        }
        segments.push(Stretch { name: name.into(), duration: length, scored_us, intervals });
    }
    let interior = board.get("interior")?;
    if interior.get("frame_times")?.str()? != "per frame"
        || integer(interior.get("rows")?)? != interior_rows as i64
        || integer(interior.get("rows_left_out")?)? != (interior_total - interior_rows) as i64
        || integer(interior.get("frames")?)? <= 0 || interior.get("seconds")?.num()? <= 0.
        || interior.at(&["fps", "average"])?.num()? <= 0.
        || interior.at(&["frame_ms", "p99"])?.num()? < 0.
    {
        return None;
    }
    if segments.is_empty() || measured != integer(figures.get("rows")?)?
        || excluded != integer(figures.get("rows_left_out")?)?
    {
        return None;
    }
    Some(segments)
}

/// What of a summary the comparison needs.
struct Run {
    file: String,
    /// Which run it is: its play clock's start (gameplay.start), to the
    /// microsecond. Two files of one run have the same.
    identity: Option<i64>,
    end: Option<i64>,
    verdict: String,
    build: Option<String>,
    title: Option<String>,
    /// The launcher that started the run (its settings are the launcher's).
    launcher: Option<String>,
    /// The input played (gate.ps1's `build input=` line: the scenario's
    /// hash, or `none`).
    input: Option<String>,
    /// The save the run loaded (gate.ps1's `build save=` line: a hash of
    /// the save's files).
    save: Option<String>,
    /// The adapter the run rendered on (the runtime's line).
    adapter: Option<String>,
    /// An ordinal distinguishes repeated segment names.
    segments: BTreeMap<(usize, String), f64>,
    settings: Option<BTreeMap<String, String>>,
    nominal: Option<f64>,
    play_s: f64,
    play_source: String,
    skip_s: Option<f64>,
    fps: Option<f64>,
    ms: Option<f64>,
    /// The leaderboard figures (`board.figures`), if the report had the
    /// performance log: how the frame times were had, and the figures.
    /// How the frames were had, that and what was measured, and the figures.
    board: Option<(String, String, Vec<Option<f64>>)>,
    interior: [Option<f64>; 2],
}

impl Run {
    fn read(file: &str, j: &Json) -> Result<Run, String> {
        if j.get("schema").and_then(Json::str) != Some(SCHEMA) {
            return Err(format!("{file}: not a gate summary ({SCHEMA}); make one with vicity-gate report --json"));
        }
        let s = |k: &[&str]| j.at(k).and_then(Json::str).map(str::to_owned);
        let n = |k: &[&str]| j.at(k).and_then(Json::num);
        let settings = match j.get("settings") {
            Some(Json::Obj(fields)) => Some(
                fields
                    .iter()
                    .filter(|(k, _)| !PER_RUN_SETTINGS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.str().unwrap_or("").to_owned()))
                    .collect(),
            ),
            _ => None,
        };
        Ok(Run {
            file: file.to_owned(),
            identity: s(&["gameplay", "start"]).and_then(|t| crate::report::parse_time(&t)).map(|t| (t * 1e6).round() as i64),
            end: s(&["gameplay", "end"]).and_then(|t| crate::report::parse_time(&t)).map(|t| (t * 1e6).round() as i64),
            verdict: s(&["verdict"]).unwrap_or_default(),
            // (`jaxe_sha256`: a run's from before the rename to ViCity.)
            build: match (j.at(&["identity", "build", "vicity_sha256"]), j.at(&["identity", "build", "jaxe_sha256"])) {
                (Some(Json::Str(h)), None) | (None, Some(Json::Str(h)))
                    if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(h.to_ascii_lowercase()),
                _ => None,
            },
            title: s(&["identity", "build", "title_sha256"]),
            launcher: s(&["identity", "build", "launcher_sha256"]),
            input: s(&["identity", "build", "input"]),
            save: s(&["identity", "build", "save"]),
            adapter: s(&["adapter", "name"]),
            segments: match j.get("segments") {
                Some(Json::Arr(list)) => list
                    .iter()
                    .enumerate()
                    .filter_map(|(id, seg)| Some(((id, seg.get("name")?.str()?.to_owned()), seg.at(&["fps", "median"])?.num()?)))
                    .collect(),
                _ => BTreeMap::new(),
            },
            settings,
            nominal: n(&["identity", "nominal_seconds"]),
            play_s: n(&["gameplay", "seconds"]).unwrap_or(0.0),
            play_source: s(&["gameplay", "source"]).unwrap_or_default(),
            skip_s: n(&["thresholds", "skip_s"]),
            fps: n(&["fps", "median"]),
            ms: n(&["frame_ms", "median"]),
            interior: [n(&["board", "interior", "fps", "average"]), n(&["board", "interior", "frame_ms", "p99"])],
            board: j.at(&["board", "figures"]).filter(|f| !matches!(f, Json::Null)).map(|f| {
                let source = f.get("frame_times").and_then(Json::str).unwrap_or("?");
                // What was measured goes with how: figures of other stretches, or with other seconds left out,
                // are not set side by side.
                let measured = s(&["board", "measured"]).unwrap_or_else(|| "?".into());
                let draws = n(&["board", "min_draws"]).map_or("?".into(), |d| format!("{d}"));
                let how = format!("{source}, {measured}, seconds under {draws} draws left out");
                (source.to_owned(), how, BOARD.iter().map(|(path, _, _)| f.at(path).and_then(Json::num)).collect())
            }),
        })
    }
}

/// What two configurations differ in: `build`, then setting names.
fn differences(a: &Run, b: &Run, other_pc: bool) -> BTreeSet<String> {
    let mut out = setting_differences(a, b, other_pc);
    if a.build != b.build {
        out.insert("build".to_owned());
    }
    out
}

fn setting_differences(a: &Run, b: &Run, other_pc: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let (Some(x), Some(y)) = (&a.settings, &b.settings) {
        for k in x.keys().chain(y.keys()) {
            let place = |v: Option<&String>| v.is_some_and(|v| names_a_place(v));
            if other_pc && (place(x.get(k)) || place(y.get(k))) {
                continue;
            }
            if x.get(k) != y.get(k) {
                out.insert(k.clone());
            }
        }
    }
    out
}

fn describe(a: &Run, b: &Run, keys: &BTreeSet<String>) -> String {
    keys.iter()
        .map(|k| {
            if k == "build" {
                let short = |r: &Run| r.build.as_deref().map_or("?".to_owned(), |h| h.chars().take(12).collect());
                format!("build {} -> {}", short(a), short(b))
            } else {
                let v = |r: &Run| r.settings.as_ref().and_then(|s| s.get(k)).map_or("(unset)".to_owned(), Clone::clone);
                format!("{k} {} -> {}", v(a), v(b))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ceil(1e6 * t_{.975, df}), df 1..31. Compare refuses larger samples.
// The tests independently integrate the Student density at every entry.
const T95: [i128; 31] = [
    12706205, 4302653, 3182447, 2776446, 2570582, 2446912, 2364625, 2306005,
    2262158, 2228139, 2200986, 2178813, 2160369, 2144787, 2131450, 2119906,
    2109816, 2100923, 2093025, 2085964, 2079614, 2073874, 2068658, 2063899,
    2059539, 2055530, 2051831, 2048408, 2045230, 2042273, 2039514,
];

pub fn t95(df: usize) -> f64 {
    T95.get(df.wrapping_sub(1)).map_or(f64::INFINITY, |t| *t as f64 / 1e6)
}

// Board::json publishes both headline values in hundredths. Bound inputs
// before conversion so every squared product below fits in i128.
const MAX_HUNDREDTHS: i128 = 1_000_000_000;

fn hundredths(x: f64) -> Option<i128> {
    (x.abs() <= (MAX_HUNDREDTHS / 100) as f64).then(|| (x * 100.).round() as i128)
}

struct Paired {
    mean: f64,
    sd: f64,
    se: f64,
    t: Option<f64>,
    side: Option<&'static str>,
    reason: &'static str,
}

fn paired(d: &[i128], higher: bool) -> Paired {
    let n = d.len() as i128;
    let sum = d.iter().sum::<i128>();
    // v = sum over i<j of (d_i - d_j)^2, exactly. Sample variance
    // v/(n*(n-1)), t^2 = sum^2*(n-1)/v. No decision uses a float.
    let v = n * d.iter().map(|x| x * x).sum::<i128>() - sum * sum;
    let mean = sum as f64 / n as f64 / 100.;
    let sd = if n > 1 { (v as f64 / (n * (n - 1)) as f64).sqrt() / 100. } else { f64::NAN };
    let se = sd / (n as f64).sqrt();
    let mut result = Paired { mean, sd, se, t: (se > 0.).then(|| mean / se), side: None, reason: "" };
    if n < 2 {
        result.reason = "one pair";
    } else if v <= n * (n - 1) {
        result.reason = "no spread above input resolution";
    } else {
        let critical = T95[d.len()-2];
        // Retain a stricter historical cutoff where rounding to three
        // places on main raised it. Main used 2.0 for df 31.
        let old = if n == 32 { 2_000_000 } else { (critical + 500) / 1000 * 1000 };
        let limit = critical.max(old);
        if sum * sum * (n - 1) * 1_000_000_000_000 > v * limit * limit {
            result.side = Some(if (sum > 0) == higher { "B" } else { "A" });
        } else {
            result.reason = "does not clear the two-sided 95% cutoff";
        }
    }
    result
}

/// Mean, standard error `SE = sd(d) / sqrt(n)` (`sd` with `n - 1`) and the
/// 95 % interval `mean +- t95(n - 1) * SE` of `d`.
fn mean_se(d: &[f64]) -> (f64, f64, f64, f64) {
    let n = d.len() as f64;
    let mean = d[0] + d.iter().map(|x| x - d[0]).sum::<f64>() / n;
    if d.len() < 2 {
        return (mean, f64::NAN, f64::NAN, f64::NAN);
    }
    let var = d.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let se = (var / n).sqrt();
    let half = t95(d.len() - 1) * se;
    (mean, se, mean - half, mean + half)
}

// Interior ordinals, after removing each stretch's two guards. The
// alignment checks already require identical keep flags on shared rows
// and at most one extra candidate. The extra could be at either edge:
// discard both ends of a longer interior and use those same ordinals
// in every shorter one. Never choose rows by their times or side.
fn common_rows(verified: &[Vec<Stretch>]) -> Vec<Range<usize>> {
    let Some(first) = verified.first() else { return Vec::new() };
    (0..first.len()).map(|id| {
        let counts = verified.iter().map(|run| run[id].intervals.len() - 2);
        let min = counts.clone().min().unwrap();
        let start = if counts.max().unwrap() == min { 0 } else { 1 };
        start..min
    }).collect()
}

// Rebuild the headlines from all retained frames pooled across stretches.
// Check the full interior against the published board before trimming.
fn common_score(j: &Json, stretches: &[Stretch], ranges: &[Range<usize>]) -> Option<[i128; 2]> {
    let board = j.get("board")?;
    let interior = board.get("interior")?;
    let segments = list(board.get("eligibility")?, "segments")?;
    let mut full = Vec::new();
    let mut full_ms = 0.;
    let mut times = Vec::new();
    for ((segment, stretch), range) in segments.iter().zip(stretches).zip(ranges) {
        let rows = list(segment, "interior_us")?;
        if rows.len() + 2 != stretch.intervals.len() { return None; }
        let before = times.len();
        for (i, row) in rows.iter().enumerate() {
            let (start, end, keep) = stretch.intervals[i + 1];
            if !keep {
                if row != &Json::Null { return None; }
                continue;
            }
            let mut row_us = 0_i128;
            let mut row_ms = 0.;
            for value in row.str()?.split_ascii_whitespace() {
                let us = value.parse::<u32>().ok()?;
                row_us += i128::from(us);
                let ms = f64::from(us) / 1000.;
                full.push(ms);
                row_ms += ms;
                if range.contains(&i) { times.push(us); }
            }
            if (row_us - i128::from(end - start) * 1000).abs() > 2000 { return None; }
            full_ms += row_ms;
        }
        if times.len() == before { return None; }
    }
    full.sort_by(f64::total_cmp);
    let r2 = |x: f64| (x * 100.).round() / 100.;
    if full.len() as i64 != integer(interior.get("frames")?)?
        || r2(full_ms / 1000.) != interior.get("seconds")?.num()?
        || r2(full.len() as f64 * 1000. / full_ms) != interior.at(&["fps", "average"])?.num()?
        || r2(crate::board::nearest_rank(&full, 0.99)?) != interior.at(&["frame_ms", "p99"])?.num()?
    {
        return None;
    }
    // Exact hundredths, rounding half up. Neither a per-row FPS nor a
    // rounded duration is an input to the pooled average.
    let us: i128 = times.iter().copied().map(i128::from).sum();
    let n = times.len() as i128;
    if us == 0 || n * 100_000_000 > us * MAX_HUNDREDTHS { return None; }
    let fps = (n * 100_000_000 + us / 2) / us;
    let (_, p99, _) = times.select_nth_unstable((n * 99 / 100) as usize);
    let ms = (i128::from(*p99) + 5) / 10;
    (fps > 0 && ms <= MAX_HUNDREDTHS).then_some([fps, ms])
}

struct Admission {
    refusals: Vec<String>,
    notes: Vec<String>,
    stalls: Vec<String>,
    verified: Vec<Vec<Stretch>>,
}

enum Scope<'a> {
    Standalone,
    Scene,
    // Both Full7 arms already have the same ordered markers. Apply the
    // same alignment test to each pair of segments, excluding it by name.
    Full7(&'a mut BTreeSet<String>),
}

fn rejected_full7(summary: &Json) -> bool {
    summary.at(&["settings", "gate.full7"]).is_some()
        && summary.get("verdict").and_then(Json::str) != Some("PASS")
}

fn admission(summaries: &[(String, Selection)], runs: &[Run], o: &Options, mut scope: Scope<'_>) -> Admission {
    let mut refusals = Vec::new();
    let mut stalls = Vec::new();
    let mut verified: Vec<Vec<Stretch>> = Vec::new();
    for (i, (file, selected)) in summaries.iter().enumerate() {
        selected.check(file, &mut refusals);
        // Only interval_failure diagnoses a boundary stall. A long row by
        // itself says neither that comparison failed nor that the row was kept.
        if let Some(rows) = selected.at(&["board", "eligibility"]).and_then(|p| list(p, "stalls")) {
            let label = if !matches!(scope, Scope::Standalone) {
                format!("run {file}")
            } else {
                let side = if i % 2 == 0 { "A" } else { "B" };
                format!("run {side} ({file}), pair {}", i / 2 + 1)
            };
            for stall in rows.iter().filter_map(Json::str) {
                stalls.push(format!("{label}: {stall}"));
            }
        }
        match windows(selected) {
            None => refusals.push(format!("{file}: {}", interval_failure(selected))),
            Some(w) if verified.iter().any(|other| !aligned(other, &w)) => {
                if let Scope::Full7(failed) = &mut scope
                    && let [first] = verified.as_slice()
                    && first.len() == w.len()
                {
                    for (a, b) in first.iter().zip(&w) {
                        if !aligned(std::slice::from_ref(a), std::slice::from_ref(b)) {
                            failed.insert(a.name.clone());
                        }
                    }
                } else {
                    refusals.push(format!("{file}: different scored intervals by segment row"));
                }
            }
            Some(w) => verified.push(w),
        }
    }
    let sources: BTreeSet<&str> = runs.iter().map(|r| r.board.as_ref().map_or("none", |b| b.1.as_str())).collect();
    if sources.len() > 1 || sources.contains("none") {
        refusals.push(format!("leaderboard figures: not compared (the runs' frame times: {})",
            sources.into_iter().collect::<Vec<_>>().join(" / ")));
    }
    for (r, (_, selected)) in runs.iter().zip(summaries) {
        match r.verdict.as_str() {
            _ if rejected_full7(selected) => refusals.push(format!("{}: rejected launch, not scored", r.file)),
            "PASS" => {}
            "FAIL" if o.allow_fail => {}
            "FAIL" => refusals.push(format!("{} is a FAIL run (--allow-fail compares it)", r.file)),
            v => refusals.push(format!("{} is {v}: it cannot be judged, so it cannot be compared", r.file)),
        }
        if r.build.is_none() {
            refusals.push(format!("{}: the build is not recorded or is not one valid SHA-256", r.file));
        }
        if r.settings.is_none() {
            refusals.push(format!("{}: the settings are not recorded (not a gate.ps1 run)", r.file));
        }
        if r.fps.is_none() || r.ms.is_none() {
            refusals.push(format!("{}: no frame statistics in gameplay", r.file));
        }
    }
    let same =|what: &str, f: &dyn Fn(&Run) -> String, refusals: &mut Vec<String>| {
        let values: BTreeSet<String> = runs.iter().map(f).collect();
        if values.len() > 1 {
            refusals.push(format!("the runs differ in {what}: {}", values.into_iter().collect::<Vec<_>>().join(" / ")));
        }
    };
    same("the title's executable", &|r| r.title.clone().unwrap_or("?".into()), &mut refusals);
    // (Two PCs: each has its own launcher program and its own profile in the save; said, not refused.)
    let mut notes = Vec::new();
    if o.other_pc {
        for (what, f) in [("launcher", &(|r: &Run| r.launcher.clone()) as &dyn Fn(&Run) -> Option<String>), ("save", &|r: &Run| r.save.clone())] {
            let values: BTreeSet<String> = runs.iter().map(|r| f(r).unwrap_or("not recorded".into())).collect();
            if values.len() > 1 {
                notes.push(format!("the runs differ in the {what} by content (--other-pc: not compared): {}", values.into_iter().collect::<Vec<_>>().join(" / ")));
            }
        }
    } else {
        same("the launcher (vicity.ps1, by content)", &|r| r.launcher.clone().unwrap_or("not recorded".into()), &mut refusals);
    }
    same("run length (gate -Seconds)", &|r| r.nominal.map_or("?".into(), |n| format!("{n} s")), &mut refusals);
    same("skip (--skip-s)", &|r| r.skip_s.map_or("?".into(), |n| format!("{n} s")), &mut refusals);
    same("how gameplay was found", &|r| r.play_source.clone(), &mut refusals);
    same("the input played (the scenario, by content)", &|r| r.input.clone().unwrap_or("not recorded".into()), &mut refusals);
    if !o.other_pc {
        same("the save loaded (by content)", &|r| r.save.clone().unwrap_or("not recorded".into()), &mut refusals);
    }
    // Another card is another machine: its numbers say nothing of this one's.
    if !o.allow_other_adapters && !o.other_pc {
        same(
            "the adapter they rendered on (--allow-other-adapters compares them)",
            &|r| r.adapter.as_ref().map_or("not recorded".into(), |a| format!("\"{a}\"")),
            &mut refusals,
        );
    }
    // A frame cap measures another thing: compared only when it is what is meant to differ.
    let cap_intended = o.intended.as_deref().is_some_and(|i| i.split(',').any(|s| s.trim().eq_ignore_ascii_case(FRAME_CAP_SETTING)));
    if !cap_intended {
        let cap = |r: &Run| r.settings.as_ref().and_then(|s| s.get(FRAME_CAP_SETTING)).map_or("not recorded".into(), |v| format!("{FRAME_CAP_SETTING}={v}"));
        same("the frame cap (--intended VICITY_FRAME_RATE to compare caps)", &cap, &mut refusals);
    }
    let mut plays: Vec<f64> = runs.iter().map(|r| r.play_s).collect();
    plays.sort_by(f64::total_cmp);
    let median_play = plays[plays.len() / 2];
    for r in runs {
        if median_play > 0.0 && ((r.play_s - median_play) / median_play).abs() > MAX_PLAY_SPREAD {
            refusals.push(format!(
                "{}: {:.0} s in gameplay against a median of {:.0} s (more than {:.0}% off)",
                r.file,
                r.play_s,
                median_play,
                MAX_PLAY_SPREAD * 100.0
            ));
        }
    }
    Admission { refusals, notes, stalls, verified }
}

/// Suite pairs may differ only in the engine build.
pub(crate) fn admit_scene(summaries: &[(String, Selection)]) -> Result<(Vec<String>, Vec<String>), String> {
    suite_admission(summaries, Scope::Scene)
}

pub(crate) fn admit_full7(summaries: &[(String, Selection)], failed: &mut BTreeSet<String>) -> Result<(Vec<String>, Vec<String>), String> {
    suite_admission(summaries, Scope::Full7(failed))
}

fn suite_admission(summaries: &[(String, Selection)], scope: Scope<'_>) -> Result<(Vec<String>, Vec<String>), String> {
    if summaries.is_empty() {
        return Err("no readable scene summaries".into());
    }
    let runs = summaries.iter().map(|(f, j)| Run::read(f, j)).collect::<Result<Vec<_>, _>>()?;
    let options = Options::default();
    let Admission { mut refusals, stalls, .. } = admission(summaries, &runs, &options, scope);
    if let [a, b] = runs.as_slice() {
        let diff = setting_differences(a, b, false);
        if !diff.is_empty() {
            refusals.push(format!("different settings: {}", diff.into_iter().collect::<Vec<_>>().join(", ")));
        }
    }
    Ok((refusals, stalls))
}

/// Why no side may be named at all (empty: the runs can decide). The lab's
/// rule: every run independent (no run given twice, on one side or both),
/// B differing from A in something (an A/A comparison measures the noise),
/// at least `min` pairs, the runs in blocks of one A and one B (see
/// [`blocks`]), and every run from one calendar day of `zone` unless
/// `multi_day` allows more.
fn undecidable(runs: &[Run], a_b_differ: bool, min: usize, min_from: &str, zone: Zone, multi_day: bool) -> Vec<String> {
    let mut why = Vec::new();
    let mut by_identity: BTreeMap<i64, Vec<&str>> = BTreeMap::new();
    for r in runs {
        match r.identity {
            Some(id) => by_identity.entry(id).or_default().push(&r.file),
            None => {
                why.push(format!("{}: which run it is (its play clock start) is not recorded", r.file));
            }
        }
    }
    let repeated: Vec<String> = by_identity.values().filter(|files| files.len() > 1).map(|files| files.join(" = ")).collect();
    if !repeated.is_empty() {
        why.push(format!("the same run is given more than once ({}): each run counts once, runs must be independent", repeated.join(", ")));
    }
    if repeated.is_empty() {
        let mut clocks: Vec<_> = runs.iter().filter_map(|r| Some((r.identity?, r.end?))).collect();
        clocks.sort_unstable();
        if clocks.windows(2).any(|w| w[0].1 > w[1].0) {
            why.push("overlapping play clocks cannot establish independent runs".into());
        }
    }
    if !a_b_differ {
        why.push("A/A: B differs from A in nothing (it measures the noise)".into());
    }
    let pairs = runs.len() / 2;
    if pairs < min {
        why.push(format!("n too small ({pairs} pair{}; at least {min} + {min} independent, interleaved runs: {min_from})",
            if pairs == 1 { "" } else { "s" }));
    }
    if why.is_empty() && blocks(runs).is_none() {
        why.push("the runs are not interleaved in time: in play clock order they must form consecutive blocks of two, \
            each one A and one B (A B A B, A B B A, B A A B ...; not A A B B)".into());
    }
    let days = days(runs, zone);
    if days.contains("unknown") {
        why.push("unknown local date (use --utc-offset)".into());
    } else if days.len() > 1 && !multi_day {
        why.push(format!("the runs are from more than one day ({}, {}): the lab never pools across days \
            (--allow-multi-day to compare them anyway)", days.into_iter().collect::<Vec<_>>().join(", "), zone.name()));
    }
    why
}

/// The calendar days (in `zone`) of the runs whose play clock start is known.
fn days(runs: &[Run], zone: Zone) -> BTreeSet<String> {
    runs.iter().filter_map(|r| r.identity).map(|id| zone.day(id)).collect()
}

/// The A/B pairs by time: the runs (A at even places of the arguments, B at
/// odd) in the order of their play clock starts, taken two at a time; each
/// block must hold one A and one B, and pair k is block k, as (A, B) indices.
/// None when a run's play clock start is unknown, two runs share one, or a
/// block holds two runs of one side.
fn blocks(runs: &[Run]) -> Option<Vec<(usize, usize)>> {
    let mut order: Vec<(i64, usize)> = runs.iter().enumerate().map(|(i, r)| Some((r.identity?, i))).collect::<Option<_>>()?;
    order.sort_unstable();
    if order.len() % 2 != 0 || order.windows(2).any(|w| w[0].0 == w[1].0) {
        return None;
    }
    order.chunks(2).map(|c| match (c[0].1 % 2, c[1].1 % 2) {
        (0, 1) => Some((c[0].1, c[1].1)),
        (1, 0) => Some((c[1].1, c[0].1)),
        _ => None,
    }).collect()
}

pub fn compare(summaries: &[(String, Selection)], o: &Options) -> Result<Outcome, String> {
    if summaries.len() < 2 || !summaries.len().is_multiple_of(2) {
        return Err(format!("give A/B pairs: a1 b1 [a2 b2 ...] ({} files given)", summaries.len()));
    }
    if summaries.len() / 2 > T95.len() + 1 {
        return Err("at most 32 pairs (95% Student t table)".into());
    }
    if o.min_pairs.is_some_and(|n| n < MIN_PAIRS || n > T95.len() + 1) {
        return Err(format!("--min-pairs: at least {MIN_PAIRS}, at most 32 (the lab's rule: {MIN_PAIRS} + {MIN_PAIRS} runs)"));
    }
    let runs = summaries.iter().map(|(f, j)| Run::read(f, j)).collect::<Result<Vec<_>, _>>()?;
    // Pair k is the k-th block of two in play clock order (see blocks); when
    // the runs form no such blocks, the pairs as given (a1 b1 a2 b2 ...), for
    // the numbers only (undecidable then says why no side is named).
    let by_time = blocks(&runs);
    let pairing: Vec<(usize, usize)> = by_time.clone().unwrap_or_else(|| (0..runs.len() / 2).map(|k| (2 * k, 2 * k + 1)).collect());
    let (a_runs, b_runs): (Vec<&Run>, Vec<&Run>) = pairing.iter().map(|&(a, b)| (&runs[a], &runs[b])).unzip();
    let Admission { mut refusals, mut notes, stalls, verified } = admission(summaries, &runs, o, Scope::Standalone);
    // A Full7 board includes every marker. Never pool a failed scene into
    // a comparison. The suite reader isolates failures and verifies cards.
    for (file, summary) in summaries {
        if summary.at(&["settings", "gate.full7"]).is_some()
            && summary.at(&["board", "eligibility"]).and_then(|p| list(p, "stalls")).is_some_and(|s| !s.is_empty())
        {
            refusals.push(format!("{file}: Full7 stall, single-launch diagnostics only"));
        }
        if let Some(failed) = summary.at(&["identity", "build", "full7_failed"]).and_then(Json::str) {
            refusals.push(format!("{file}: failed scenes {failed}, use suite compare"));
        }
    }
    // Every A alike, every B alike.
    for (side, group) in [("A", &a_runs), ("B", &b_runs)] {
        // An ignored path cannot serve as a common baseline for two
        // different real settings. Compare every pair within a side.
        for (i, first) in group.iter().enumerate() {
            for r in &group[i+1..] {
                let d = differences(first, r, o.other_pc);
                if !d.is_empty() {
                    refusals.push(format!("the {side} runs differ among themselves: {} against {}: {}", first.file, r.file, describe(first, r, &d)));
                }
            }
        }
    }
    let diff = differences(a_runs[0], b_runs[0], o.other_pc);
    if o.other_pc && a_runs.iter().any(|a| b_runs.iter().any(|b| differences(a, b, true) != diff)) {
        refusals.push("inconsistent differences across PCs (path and non-path settings)".into());
    }
    let diff_text = if diff.is_empty() { "nothing (an A/A comparison: it measures the noise)".to_owned() } else { describe(a_runs[0], b_runs[0], &diff) };
    match &o.intended {
        Some(intended) => {
            let want: BTreeSet<String> = intended
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect();
            // (Setting names are compared without regard to case: `VICITY_X`, `game.lod_scale`.)
            let have: BTreeSet<String> = diff.iter().map(|d| d.to_ascii_lowercase()).collect();
            if want != have {
                refusals.push(format!("A and B differ in {diff_text}, not in what --intended names ({intended})"));
            }
        }
        None if diff.len() > 1 => {
            refusals.push(format!("A and B differ in more than one thing: {diff_text} (--intended names what is meant to differ)"))
        }
        None => {}
    }

    let mut text = String::new();
    let comparable = refusals.is_empty();
    // A clean Full7 pair can show the ordinary numbers, but its diagnostic
    // status must reach the CLI even when the runs match.
    let full7 = summaries.iter().any(|(_, s)| s.at(&["settings", "gate.full7"]).is_some());
    let skip_comparison = !comparable || o.force;
    let refused = skip_comparison || full7;
    if o.force {
        notes.push("warning (--force): diagnostic only, no winner".into());
    }
    if skip_comparison {
        if !comparable {
            let _ = writeln!(text, "REFUSED: these runs are not comparable");
        }
        for r in refusals.iter().chain(&notes) {
            let _ = writeln!(text, "  {r}");
        }
    }
    for stall in &stalls {
        let _ = writeln!(text, "note: {stall}");
    }
    let base = Json::obj()
        .with("schema", "vicity-gate-compare/1")
        .with("refused", refused)
        .with("comparable", comparable)
        .with("warnings", notes.iter().map(|n| Json::from(n.as_str())).collect::<Vec<_>>())
        .with("notes", stalls.into_iter().map(Json::from).collect::<Vec<_>>());
    if skip_comparison {
        let mut json = base.with("reasons", refusals.iter().map(|r| Json::from(r.as_str())).collect::<Vec<_>>());
        if o.force {
            let mut diagnostics = Vec::new();
            for (r, (_, summary)) in runs.iter().zip(summaries) {
                if rejected_full7(summary) {
                    continue;
                }
                if let (Some(fps), Some(ms)) = (r.fps, r.ms) {
                    let _ = writeln!(text, "diagnostic {}, {UNSCORED}: median fps {fps:.1}, median frame ms {ms:.1}", r.file);
                    diagnostics.push(Json::obj().with("file", r.file.as_str()).with("scope", UNSCORED)
                        .with("median_fps", fps).with("median_frame_ms", ms));
                }
            }
            json = json.with("diagnostics", diagnostics);
        }
        return Ok(Outcome { refused, text, json });
    }
    for n in &notes {
        let _ = writeln!(text, "note: {n}");
    }
    let _ = writeln!(text, "A: {}  B: {}", a_runs[0].file, b_runs[0].file);
    let _ = writeln!(text, "B differs from A in: {diff_text}");
    if let Some(order) = &by_time {
        let named: Vec<String> = order.iter().enumerate().map(|(k, &(a, b))| {
            let (first, second) = if runs[a].identity < runs[b].identity { (a, b) } else { (b, a) };
            format!("{} {} {}", k + 1, runs[first].file, runs[second].file)
        }).collect();
        let _ = writeln!(text, "pairs (blocks of two in play clock order): {}", named.join(", "));
    }
    let run_days: Vec<String> = days(&runs, o.zone).into_iter().collect();
    let _ = writeln!(text, "day{} of the runs ({}): {}", if run_days.len() == 1 { "" } else { "s" }, o.zone.name(),
        if run_days.is_empty() { "unknown".to_owned() } else { run_days.join(", ") });
    let pairs = a_runs.len();
    // Whole gameplay and the segments' frame-line medians first, labelled:
    // they include time outside the scored rows and never decide (#119).
    let dfps: Vec<f64> = a_runs.iter().zip(&b_runs).map(|(a, b)| b.fps.unwrap_or(f64::NAN) - a.fps.unwrap_or(f64::NAN)).collect();
    let dms: Vec<f64> = a_runs.iter().zip(&b_runs).map(|(a, b)| b.ms.unwrap_or(f64::NAN) - a.ms.unwrap_or(f64::NAN)).collect();
    let _ = writeln!(text, "{UNSCORED}:");
    for (i, (a, b)) in a_runs.iter().zip(&b_runs).enumerate() {
        let _ = writeln!(
            text,
            "  pair {}: median fps {:.1} -> {:.1} ({:+.2}), median frame ms {:.1} -> {:.1} ({:+.2})",
            i + 1,
            a.fps.unwrap_or(f64::NAN),
            b.fps.unwrap_or(f64::NAN),
            dfps[i],
            a.ms.unwrap_or(f64::NAN),
            b.ms.unwrap_or(f64::NAN),
            dms[i]
        );
    }
    let mut json = base
        .with("difference", diff_text.as_str())
        .with("pairs", pairs);
    for (name, d, key) in [("median fps", &dfps, "fps"), ("median frame ms", &dms, "frame_ms")] {
        let (mean, se, lo, hi) = mean_se(d);
        if pairs >= 2 {
            let _ = writeln!(text, "  {name}: B - A = {mean:+.2} ± {se:.2} (standard error, {pairs} pairs); 95% interval {lo:+.2} to {hi:+.2}");
        } else {
            let _ = writeln!(text, "  {name}: B - A = {mean:+.2}");
        }
        // The same fields as before, with no winner and the scope said.
        json = json.with(
            key,
            Json::obj()
                .with("scope", UNSCORED)
                .with("mean_difference", mean)
                .with("standard_error", se)
                .with("ci95_low", lo)
                .with("ci95_high", hi)
                .with("winner", Json::Null),
        );
    }
    // Each segment every run has statistics for, the same way (median fps).
    let common: Vec<_> = runs[0].segments.keys().filter(|name| runs.iter().all(|r| r.segments.contains_key(*name))).collect();
    if !common.is_empty() {
        let _ = writeln!(text, "{UNSCORED_SEGMENTS}:");
    }
    let mut segments = Vec::new();
    for key @ (id, name) in common {
        let d: Vec<f64> = a_runs.iter().zip(&b_runs).map(|(a, b)| b.segments[key] - a.segments[key]).collect();
        let (mean, se, lo, hi) = mean_se(&d);
        let a_mean = a_runs.iter().map(|r| r.segments[key]).sum::<f64>() / pairs as f64;
        if pairs >= 2 {
            let _ = writeln!(text, "  segment {name}: median fps A {a_mean:.1}, B - A = {mean:+.2} ± {se:.2}; 95% interval {lo:+.2} to {hi:+.2}");
        } else {
            let _ = writeln!(text, "  segment {name}: median fps A {a_mean:.1}, B - A = {mean:+.2}");
        }
        segments.push(
            Json::obj()
                .with("id", *id)
                .with("name", name.as_str())
                .with("scope", UNSCORED_SEGMENTS)
                .with("a_mean_fps", a_mean)
                .with("mean_difference", mean)
                .with("standard_error", se)
                .with("ci95_low", lo)
                .with("ci95_high", hi),
        );
    }
    json = json.with("segments", segments);
    // Retain full board diagnostics. Only the two interior metrics can
    // contribute to the joint screen.
    let min = o.min_pairs.unwrap_or(MIN_PAIRS);
    let min_from = if o.min_pairs.is_some() {
        "--min-pairs".to_owned()
    } else {
        format!("the default {MIN_PAIRS} (the summaries carry no suite or scenario minimum; a route that needs more, the phone 6 + 6, is given with --min-pairs)")
    };
    let mut block = undecidable(&runs, !diff.is_empty(), min, &min_from, o.zone, o.allow_multi_day);
    if full7 {
        block.push("unvalidated Full7 diagnostic, use suite compare for individual scenes".into());
    }
    let mut board = Vec::new();
    let source = runs.first().and_then(|r| r.board.as_ref()).map_or("?", |b| b.0.as_str());
    let _ = writeln!(text, "diagnostic leaderboard figures ({source}):");
    for (i, &(_, name, _)) in BOARD.iter().enumerate() {
        let value = |r: &Run| r.board.as_ref().and_then(|b| b.2[i]);
        if !runs.iter().all(|r| value(r).is_some()) {
            continue;
        }
        let scale = if name == "ms a frame per 1,000 draws" { 1000. } else { 100. };
        let units = |r: &Run| (value(r).unwrap() * scale).round();
        let d: Vec<f64> = a_runs.iter().zip(&b_runs).map(|(a, b)| (units(b) - units(a)) / scale).collect();
        let a_mean = a_runs.iter().filter_map(|r| value(r)).sum::<f64>() / pairs as f64;
        let (mean, se, lo, hi) = mean_se(&d);
        if pairs >= 2 {
            let _ = writeln!(text, "  {name}: A {a_mean:.2}, B - A = {mean:+.2} ± {se:.2}; 95% interval {lo:+.2} to {hi:+.2}: diagnostic");
        } else {
            let _ = writeln!(text, "  {name}: A {a_mean:.2}, B - A = {mean:+.2}");
        }
        board.push(
            Json::obj()
                .with("name", name)
                .with("a_mean", a_mean)
                .with("mean_difference", mean)
                .with("standard_error", se)
                .with("ci95_low", lo)
                .with("ci95_high", hi)
                .with("winner", Json::Null),
        );
    }
    json = json.with("board", board);
    let mut stats = Vec::new();
    let mut sides = Vec::new();
    let mut failed = Vec::new();
    let ranges = common_rows(&verified);
    let trimmed = ranges.iter().any(|r| r.start != 0);
    let scores = if trimmed {
        let counts: Vec<_> = ranges.iter().zip(&verified[0]).map(|(range, stretch)| {
            range.clone().filter(|i| stretch.intervals[i + 1].2).count()
        }).collect();
        let _ = writeln!(text, "common kept interior rows per stretch: {counts:?}");
        let scores = summaries.iter().zip(&verified)
            .map(|((_, j), stretches)| common_score(j, stretches, &ranges)).collect::<Option<Vec<_>>>();
        if counts.contains(&0) {
            block.push("no kept common interior row in at least one stretch".into());
        } else if scores.is_none() {
            block.push("invalid common row evidence (regenerate from complete logs)".into());
        }
        json = json.with("common_rows", Json::Arr(counts.into_iter().map(Json::from).collect()));
        scores
    } else {
        None
    };
    for (i, name) in VERDICT.iter().enumerate() {
        let units = |k: usize| {
            let published = hundredths(runs[k].interior[i]?)?;
            if trimmed { Some(scores.as_ref()?[k][i]) } else { Some(published) }
        };
        let d: Option<Vec<_>> = pairing.iter().map(|&(a, b)| Some(units(b)? - units(a)?)).collect();
        let Some(d) = d else {
            failed.push(format!("{name}: outside numeric range"));
            continue;
        };
        let p = paired(&d, i == 0);
        if let Some(side) = p.side {
            sides.push(side);
        } else {
            failed.push(format!("{name}: {}", p.reason));
        }
        if by_time.is_some() && pairs >= 2 {
            let t = p.t.map_or("undefined".into(), |v| format!("{v:+.6}"));
            let _ = writeln!(text, "  interior {name}: n {pairs}, mean d {:+.6}, sd {:.6}, SE {:.6}, t {t}", p.mean, p.sd, p.se);
        }
        stats.push(Json::obj().with("name", *name).with("n", pairs).with("mean_difference", p.mean)
            .with("sd", p.sd).with("standard_error", p.se).with("t", p.t));
    }
    json = json.with("interior", stats);
    let (verdict, why) = if !block.is_empty() {
        (None, block.join("; "))
    } else if !failed.is_empty() {
        (None, failed.join("; "))
    } else if let [a, b] = sides.as_slice() && a == b {
        (Some(*a), String::new())
    } else {
        (None, "average fps and p99 frame ms disagree".into())
    };
    let _ = writeln!(
        text,
        "decision rule: at least {min} + {min} independent runs ({min_from}), B differing from A, \
         in play clock order consecutive blocks of two runs each holding one A and one B (pair k = block k), \
         {}; interior d = B - A in hundredths, SE = sd(d) / sqrt(n), a side only when sd(d) exceeds one hundredth and \
         |mean(d)| > max(t95(n - 1), historical cutoff) * SE; the verdict when {} and {} name the same side \
         (a screening aid: a merge decision still needs the lab's predeclared reading rule)",
        if o.allow_multi_day { "runs of more than one day allowed (--allow-multi-day)".to_owned() } else { format!("every run from one calendar day ({})", o.zone.name()) },
        VERDICT[0], VERDICT[1]
    );
    let label = format!("verdict (interior board: {} and {})", VERDICT[0], VERDICT[1]);
    match verdict {
        Some(w) => { let _ = writeln!(text, "{label}: screen favors {w}"); }
        None => { let _ = writeln!(text, "{label}: no verdict: {why}"); }
    }
    json = json.with(
        "verdict",
        Json::obj()
            .with("source", if trimmed { "common interior rows" } else { "board.interior" })
            .with("metrics", VERDICT.iter().map(|m| Json::from(*m)).collect::<Vec<_>>())
            .with("winner", verdict)
            .with("reason", why)
            .with("rule", Json::obj()
                .with("pairs", pairs)
                .with("min_pairs", min)
                .with("min_pairs_from", if o.min_pairs.is_some() { "--min-pairs" } else { "default" })
                .with("pairing", if by_time.is_some() { "play clock blocks" } else { "as given (no play clock blocks)" })
                .with("pair_files", a_runs.iter().zip(&b_runs).map(|(a, b)| Json::from(vec![Json::from(a.file.as_str()), Json::from(b.file.as_str())])).collect::<Vec<_>>())
                .with("days", run_days.iter().map(|d| Json::from(d.as_str())).collect::<Vec<_>>())
                .with("day_zone", o.zone.name())
                .with("allow_multi_day", o.allow_multi_day)
                .with("standard_error", "sd(d) / sqrt(n), d = B - A of each pair, sd with n - 1")
                .with("side", "interior only, sd(d) > 0.01 and |mean(d)| > max(t95(n - 1), historical cutoff) * SE")),
    );
    if pairs < 2 {
        let _ = writeln!(text, "One pair proves nothing: runs of the same build differ by more than most changes. Run at least 3 A/B pairs (A B A B or A B B A ...).");
    }
    Ok(Outcome { refused, text, json })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_board(mut j: Json, figures: Json) -> Json {
        let play = j.at(&["gameplay", "seconds"]).unwrap().num().unwrap() as usize;
        let frames: Vec<_> = (30..play).step_by(5)
            .map(|s| Json::from(vec![Json::from(s * 1000), Json::from((s + 5).min(play) * 1000)]))
            .collect();
        let map = Json::parse(r#"{
            "schema":"vicity-eligibility/2","clock":"gate play clock",
            "source":"unix_ms+presents_us","confidence":"row","present_results":"strict log with Present prefixes and interior rows","play_start":"1970-01-01T00:00:00.000Z","problems":[],
            "segments":[{"id":0,"name":"spin","origin_ms":40000,"duration_ms":3000,"scored_us":3000000,
                         "intervals":[[0,1000,true],[1000,2000,true],[2000,3000,true]],"crossings":[]}]
        }"#).unwrap().with("frame_windows_ms", frames);
        let Json::Obj(fields) = &mut j else { unreachable!() };
        fields.retain(|(k, _)| k != "board");
        j.with("board", Json::obj().with("measured", "segments spin").with("min_draws", 1000.0)
            .with("segments", vec![Json::obj().with("name", "spin").with("frame_times", "per frame")
                .with("rows", 3usize).with("rows_left_out", 0usize).with("seconds", 3.0)])
            .with("interior", figures.clone().with("rows", 1usize).with("rows_left_out", 0usize).with("frames", 50usize).with("seconds", 1.0))
            .with("eligibility", map).with("figures", figures.with("rows", 3usize)
            .with("rows_left_out", 0usize).with("frames", 150usize).with("seconds", 3.0)))
    }

    fn summary(build: &str, rt: &str, fps: f64, play: f64) -> Json {
        let figures = Json::parse(r#"{"frame_times":"per frame","fps":{"average":50},"frame_ms":{"p99":20}}"#).unwrap();
        with_board(raw(build, rt, fps, play), figures)
    }

    fn raw(build: &str, rt: &str, fps: f64, play: f64) -> Json {
        Json::obj()
            .with("schema", SCHEMA)
            .with("verdict", "PASS")
            .with("thresholds", Json::obj().with("skip_s", 30.0).with("min_draws", 1000.0))
            .with("gameplay", Json::obj().with("seconds", play).with("windows", (play as usize).saturating_sub(30).div_ceil(5)).with("source", "gate play clock")
                .with("start", crate::report::format_time(0.0)).with("end", crate::report::format_time(play)))
            .with("segments", vec![Json::obj().with("name", "spin")
                .with("start", crate::report::format_time(40.0)).with("end", crate::report::format_time(43.0))
                .with("fps", Json::obj().with("median", fps))])
            .with("fps", Json::obj().with("median", fps))
            .with("frame_ms", Json::obj().with("median", 1000.0 / fps))
            .with(
                "identity",
                Json::obj()
                    .with("nominal_seconds", 420.0)
                    .with("build", Json::obj().with("vicity_sha256", if build == "x" { "a" } else { "b" }.repeat(64)).with("title_sha256", "t1").with("input", "scenario:spin")),
            )
            .with(
                "settings",
                Json::obj()
                    .with("VICITY_BVH_BUILDER", rt)
                    .with("VICITY_FAST", "1")
                    .with("VICITY_INPUT_LIVE", format!("C:\\out\\{fps}.txt")),
            )
    }

    fn admitted(summary: Json) -> Selection {
        Selection {
            summary,
            benchmark: Some(Benchmark {
                pass: "standard".into(), comparable: Some(true), issues: Some(vec![]),
                stopped: Some(false), restore_problems: Some(0),
            }),
        }
    }

    /// Each its own run, interleaved, all on one day: run `i`'s times `i` hours on.
    fn named(v: Vec<Json>) -> Vec<(String, Selection)> {
        v.into_iter().enumerate().map(|(i, j)| {
            let own = Json::parse(&j.pretty().replace("1970-01-01T00:", &format!("1970-01-01T{i:02}:"))).unwrap();
            (format!("{}{}.json", if i % 2 == 0 { "a" } else { "b" }, i / 2 + 1), admitted(own))
        }).collect()
    }

    #[test]
    fn one_pair_proves_nothing() {
        let runs = named(vec![summary("x", "1", 25.0, 330.0), summary("y", "1", 27.0, 330.0)]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(out.text.contains("One pair proves nothing"), "{}", out.text);
        assert!(out.text.contains("build aaaaaaaaaaaa -> bbbbbbbbbbbb"), "{}", out.text);
        assert_eq!(out.json.at(&["fps", "winner"]), Some(&Json::Null));
        assert_eq!(out.json.at(&["verdict", "winner"]), Some(&Json::Null));
        let reason = out.json.at(&["verdict", "reason"]).and_then(Json::str).unwrap();
        assert!(reason.starts_with("n too small (1 pair; at least 3 + 3 independent, interleaved runs"), "{reason}");
        assert!(out.text.contains("no verdict: n too small"), "{}", out.text);
    }

    /// `j` with the scored board's average fps and p99 frame ms (the verdict's figures).
    fn scored(j: Json, average: f64, p99: f64) -> Json {
        with_board(j, Json::obj().with("frame_times", "per frame")
            .with("fps", Json::obj().with("average", average)).with("frame_ms", Json::obj().with("p99", p99)))
    }

    #[test]
    fn unscored_medians_never_name_a_winner() {
        // #119: B's whole-gameplay medians are clearly better, the scored
        // board is the same. Before, this printed "median fps: ...: B is
        // better" and set fps.winner and frame_ms.winner to B.
        let clear: Vec<Json> =
            [(25.0, 27.0), (25.5, 27.2), (24.8, 26.9)].iter().flat_map(|&(a, b)| [summary("x", "1", a, 330.0), summary("x", "0", b, 330.0)]).collect();
        let out = compare(&named(clear), &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(!out.text.contains("screen favors"), "{}", out.text);
        for key in ["fps", "frame_ms"] {
            assert_eq!(out.json.at(&[key, "winner"]), Some(&Json::Null), "{}", out.text);
            assert_eq!(out.json.at(&[key, "scope"]).and_then(Json::str), Some(UNSCORED));
        }
        assert!(out.text.contains(&format!("{UNSCORED}:\n  pair 1: median fps 25.0 -> 27.0")), "{}", out.text);
        assert!(out.text.contains(&format!("{UNSCORED_SEGMENTS}:\n  segment spin:")), "{}", out.text);
        let Some(Json::Arr(segments)) = out.json.get("segments") else { panic!() };
        assert_eq!(segments[0].get("scope").and_then(Json::str), Some(UNSCORED_SEGMENTS));
        assert_eq!(out.json.at(&["verdict", "winner"]), Some(&Json::Null));
        assert_eq!(out.json.at(&["verdict", "source"]).and_then(Json::str), Some("board.interior"));
        assert!(out.text.contains("verdict (interior board: average fps and p99 frame ms): no verdict: average fps: no spread"), "{}", out.text);

        // The scored board decides, whatever the medians say: here they favour A.
        let board = [(50.0, 20.0, 55.0, 18.0), (50.5, 20.2, 55.2, 18.1), (49.8, 19.9, 54.9, 17.9)];
        let runs: Vec<Json> = board.iter().flat_map(|&(a, ap, b, bp)| {
            [scored(summary("x", "1", 27.0, 330.0), a, ap), scored(summary("y", "1", 25.0, 330.0), b, bp)]
        }).collect();
        let out = compare(&named(runs), &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert_eq!(out.json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{}", out.text);
        assert_eq!(out.json.at(&["fps", "winner"]), Some(&Json::Null));
        assert!(out.text.contains("verdict (interior board: average fps and p99 frame ms): screen favors B"), "{}", out.text);

        // The two scored figures disagree: no verdict.
        let runs: Vec<Json> = board.iter().zip([5.0, 5.2, 4.9]).flat_map(|(&(a, ap, b, _), worse)| {
            [scored(summary("x", "1", 25.0, 330.0), a, ap), scored(summary("y", "1", 25.0, 330.0), b, ap + worse)]
        }).collect();
        let out = compare(&named(runs), &Options::default()).unwrap();
        assert_eq!(out.json.at(&["verdict", "winner"]), Some(&Json::Null), "{}", out.text);
        assert!(out.text.contains("no verdict: average fps and p99 frame ms disagree"), "{}", out.text);

        assert!(!out.text.contains("screen favors"), "{}", out.text);
        assert!(!out.json.pretty().contains("\"winner\": \""));
        // Noise on the board: no verdict.
        let noisy: Vec<Json> = [(50.0, 52.0), (52.0, 50.0), (51.0, 51.5)].iter()
            .flat_map(|&(a, b)| [scored(summary("x", "1", 25.0, 330.0), a, 20.0), scored(summary("x", "0", 27.0, 330.0), b, 20.0)]).collect();
        let out = compare(&named(noisy), &Options::default()).unwrap();
        assert_eq!(out.json.at(&["verdict", "winner"]), Some(&Json::Null), "{}", out.text);
        assert!(!out.text.contains("screen favors"), "{}", out.text);
    }

    #[test]
    fn one_figure_cannot_name_a_side() {
        let runs = [4., 5., 6.].into_iter().flat_map(|d| [
            scored(summary("x", "1", 25., 330.), 50., 20.),
            scored(summary("y", "1", 25., 330.), 50. + d, 19.),
        ]).collect();
        let out = compare(&named(runs), &Options::default()).unwrap();
        assert!(out.text.contains("no verdict: p99 frame ms: no spread"), "{}", out.text);
        assert!(!out.text.contains("screen favors"));
    }

    fn winner(d: &[f64], higher: bool, enabled: bool) -> Option<&'static str> {
        let units = d.iter().copied().map(hundredths).collect::<Option<Vec<_>>>()?;
        paired(&units, higher).side.filter(|_| enabled)
    }

    #[test]
    fn a_side_needs_spread_past_the_standard_error() {
        // The same difference in every pair: no spread, the noise unmeasured.
        assert_eq!(winner(&[0.02, 0.02, 0.02], true, true), None);
        // Past t95(2) * SE: named; inside it: not.
        assert_eq!(winner(&[0.9, 1.0, 1.1], true, true), Some("B"));
        assert_eq!(winner(&[0.9, 1.0, 1.1], false, true), Some("A"));
        assert_eq!(winner(&[-0.5, 1.0, 1.1], true, true), None);
        // Not decidable (see undecidable): never.
        assert_eq!(winner(&[0.9, 1.0, 1.1], true, false), None);
        assert_eq!(winner(&[1.0], true, true), None);
    }

    #[test]
    fn the_runs_must_be_independent_and_interleaved() {
        let run = |file: &str, t: Option<i64>| Run {
            file: file.into(), identity: t, end: t, verdict: String::new(), build: None, title: None, launcher: None,
            input: None, save: None, adapter: None, segments: BTreeMap::new(), settings: None, nominal: None,
            play_s: 0.0, play_source: String::new(), skip_s: None, fps: None, ms: None, board: None, interior: [None; 2],
        };
        let runs = |times: &[i64]| times.iter().enumerate().map(|(i, &t)| run(&format!("r{i}"), Some(t))).collect::<Vec<_>>();
        let why = |times: &[i64], differ: bool| undecidable(&runs(times), differ, 3, "test", Zone::Utc, false).join("; ");
        assert_eq!(why(&[1, 2, 3, 4, 5, 6], true), "");
        assert_eq!(why(&[2, 1, 4, 3, 6, 5], true), "", "B A B A ...");
        assert!(why(&[1, 4, 2, 5, 3, 6], true).contains("not interleaved"), "A A A B B B");
        // Round three: blocks of two in time, each one A and one B.
        assert_eq!(why(&[2, 1, 3, 4, 6, 5], true), "", "B A A B B A");
        assert_eq!(why(&[1, 2, 4, 3, 5, 6], true), "", "A B B A A B");
        assert!(why(&[1, 3, 2, 4, 5, 6], true).contains("not interleaved"), "A A B B A B");
        assert!(why(&[1, 2, 3, 5, 4, 6], true).contains("not interleaved"), "A B A A B B");
        assert!(why(&[1, 2, 1, 2, 1, 2], true).contains("the same run is given more than once (r0 = r2 = r4, r1 = r3 = r5)"));
        assert!(why(&[1, 1, 3, 4, 5, 6], true).contains("more than once (r0 = r1)"), "one run on both sides");
        assert!(why(&[1, 2, 3, 4, 5, 6], false).contains("A/A"));
        assert!(why(&[1, 2, 3, 4], true).contains("n too small (2 pairs; at least 3 + 3"));
        assert!(undecidable(&runs(&[1, 2, 3, 4, 5, 6]), true, 6, "--min-pairs", Zone::Utc, false).join("").contains("n too small (3 pairs; at least 6 + 6"));
        let mut unknown = runs(&[1, 2, 3, 4, 5, 6]);
        unknown[3].identity = None;
        assert!(undecidable(&unknown, true, 3, "test", Zone::Utc, false).join("").contains("r3: which run it is"));
        assert_eq!(blocks(&unknown), None);
        // Pair k is block k: A B B A A B pairs (r0, r1), (r2, r3), (r4, r5) by time.
        let abba = runs(&[1, 2, 4, 3, 5, 6]);
        assert_eq!(blocks(&abba), Some(vec![(0, 1), (2, 3), (4, 5)]));
        // Given in another order (a1 at 1, b1 at 4, a2 at 3, b2 at 2): blocks by time.
        assert_eq!(blocks(&runs(&[1, 4, 3, 2, 5, 6])), Some(vec![(0, 3), (2, 1), (4, 5)]));
        // Days: the same hour is one day in one zone, two in another.
        const H: i64 = 3_600_000_000;
        let late = runs(&[20 * H, 21 * H, 22 * H, 23 * H, 24 * H + H / 2, 25 * H]);
        assert!(undecidable(&late, true, 3, "test", Zone::Utc, false).join("").contains("more than one day (1970-01-01, 1970-01-02, UTC)"));
        assert_eq!(undecidable(&late, true, 3, "test", Zone::Utc, true).join(""), "");
        assert_eq!(undecidable(&late, true, 3, "test", Zone::Fixed(-2 * 3600), false).join(""), "");
        assert_eq!(Zone::Fixed(-2 * 3600).name(), "UTC-02:00");
        assert_eq!(Zone::Fixed(5 * 3600 + 1800).day(0), "1970-01-01");
        assert_eq!(Zone::Fixed(-1).day(0), "1969-12-31");
        assert_eq!(Zone::Local(|_| Some(3600)).day(23 * H), "1970-01-02");
        assert!(undecidable(&late, true, 3, "test", Zone::Local(|_| None), false).join("").contains("unknown"));
    }

    #[test]
    fn a_scored_row_before_the_marker_or_unchecked_presents_refuse() {
        let first = |j: Json, a: i64| {
            let segments = Json::parse(&format!(
                r#"[{{"id":0,"name":"spin","origin_ms":40000,"duration_ms":3000,"scored_us":3000000,"intervals":[[{a},1000,true],[1000,2000,true],[2000,3000,true]],"crossings":[[{a},1000]]}}]"#
            )).unwrap();
            put(j, &["board", "eligibility", "segments"], segments)
        };
        let pair = |b: Json| named(vec![summary("x", "1", 25.0, 330.0), b]);
        let out = compare(&pair(first(summary("y", "1", 25.0, 330.0), 0)), &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        // No tolerance before the marker, even with no problem recorded.
        for a in [-1, -2, -3] {
            let out = compare(&pair(first(summary("y", "1", 25.0, 330.0), a)), &Options::default()).unwrap();
            assert!(out.refused && out.text.contains("interval evidence failed"), "{a}: {}", out.text);
        }
        // A record from before the Present results were looked for in a
        // complete log, or with the earlier rule's value.
        for value in [Json::Null, Json::from("checked in the log"), Json::from("strict log and interior rows")] {
            let old = put(summary("y", "1", 25.0, 330.0), &["board", "eligibility", "present_results"], value);
            let out = compare(&pair(old), &Options::default()).unwrap();
            assert!(out.refused && out.text.contains("legacy interval evidence (regenerate from complete logs)"), "{}", out.text);
        }
    }

    #[test]
    fn incomparable_runs_are_refused() {
        // Build and a setting both differ.
        let runs = named(vec![summary("x", "1", 25.0, 330.0), summary("y", "0", 27.0, 330.0)]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused);
        assert!(out.text.contains("more than one thing"), "{}", out.text);
        // ... unless both are intended.
        let o = Options { intended: Some("build,vicity_bvh_builder".into()), ..Options::default() };
        assert!(!compare(&runs, &o).unwrap().refused);
        // Intended the wrong thing.
        let runs = named(vec![summary("x", "1", 25.0, 330.0), summary("x", "0", 27.0, 330.0)]);
        let o = Options { intended: Some("build".into()), ..Options::default() };
        assert!(compare(&runs, &o).unwrap().refused);
        // Durations too far apart; forced, a warning.
        let runs = named(vec![summary("x", "1", 25.0, 330.0), summary("y", "1", 27.0, 200.0)]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("in gameplay"), "{}", out.text);
        let out = compare(&runs, &Options { force: true, ..Options::default() }).unwrap();
        assert!(out.refused && out.text.contains("warning (--force)"));
        // Not a gate run; an ERROR run; a FAIL run.
        let mut bare = summary("x", "1", 25.0, 330.0);
        if let Json::Obj(f) = &mut bare {
            f.retain(|(k, _)| k != "settings");
        }
        let out = compare(&named(vec![bare, summary("x", "1", 25.0, 330.0)]), &Options::default()).unwrap();
        assert!(out.text.contains("settings are not recorded"), "{}", out.text);
        let mut fail = summary("x", "1", 25.0, 330.0);
        if let Json::Obj(f) = &mut fail {
            f.retain(|(k, _)| k != "verdict");
            f.push(("verdict".into(), Json::from("FAIL")));
        }
        let runs = named(vec![fail, summary("y", "1", 25.0, 330.0)]);
        assert!(compare(&runs, &Options::default()).unwrap().refused);
        assert!(!compare(&runs, &Options { allow_fail: true, ..Options::default() }).unwrap().refused);
        // Per-run output paths are no difference; odd counts are an error.
        assert!(compare(&named(vec![summary("x", "1", 25.0, 330.0)]), &Options::default()).is_err());
    }

    /// `j` with `value` at `path` (objects on the way exist).
    fn set(j: Json, path: &[&str], value: &str) -> Json {
        put(j, path, Json::from(value))
    }

    /// `j` with `value` at `path`; Null takes the key away.
    fn put(mut j: Json, path: &[&str], value: Json) -> Json {
        let mut at = &mut j;
        for (i, key) in path.iter().enumerate() {
            let Json::Obj(fields) = at else { panic!("not an object at {key}") };
            if i + 1 == path.len() {
                fields.retain(|(k, _)| k != key);
                if !matches!(value, Json::Null) {
                    fields.push(((*key).to_owned(), value));
                }
                return j;
            }
            at = &mut fields.iter_mut().find(|(k, _)| k == key).unwrap().1;
        }
        unreachable!()
    }

    #[test]
    fn caps_and_inputs_must_match() {
        let capped = |j: Json, cap: &str| set(j, &["settings", "VICITY_FRAME_RATE"], cap);
        // The same build at 30 and at 60: refused, unless the cap is what is meant.
        let runs = named(vec![capped(summary("x", "1", 29.8, 330.0), "30"), capped(summary("x", "1", 45.0, 330.0), "60")]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("the frame cap"), "{}", out.text);
        let o = Options { intended: Some("VICITY_FRAME_RATE".into()), ..Options::default() };
        assert!(!compare(&runs, &o).unwrap().refused);
        // A build change at one cap is fine.
        let runs = named(vec![capped(summary("x", "1", 29.8, 330.0), "30"), capped(summary("y", "1", 29.9, 330.0), "30")]);
        assert!(!compare(&runs, &Options::default()).unwrap().refused);
        // Another scenario played: refused; the same one fed through another file: no difference.
        let input = |j: Json, hash: &str, path: &str| {
            set(set(j, &["identity", "build", "input"], hash), &["settings", "VICITY_INPUT_LIVE"], path)
        };
        let runs = named(vec![
            input(summary("x", "1", 25.0, 330.0), "scenario:aaaa", "C:\\a\\r.txt"),
            input(summary("y", "1", 26.0, 330.0), "scenario:bbbb", "C:\\a\\r.txt"),
        ]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("the input played"), "{}", out.text);
        let runs = named(vec![
            input(summary("x", "1", 25.0, 330.0), "scenario:aaaa", "C:\\a\\r.txt"),
            input(summary("y", "1", 26.0, 330.0), "scenario:aaaa", "D:\\b\\copy.txt"),
        ]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(out.text.contains("B differs from A in: build aaaaaaaaaaaa -> bbbbbbbbbbbb\n"), "{}", out.text);
        // Another save loaded: refused.
        let save = |j: Json, hash: &str| set(j, &["identity", "build", "save"], hash);
        let runs = named(vec![save(summary("x", "1", 25.0, 330.0), "s1"), save(summary("y", "1", 26.0, 330.0), "s2")]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("the save loaded"), "{}", out.text);
    }

    #[test]
    fn segments_every_run_has_are_compared() {
        let runs = named(vec![
            summary("x", "1", 30.0, 330.0), summary("y", "1", 33.0, 330.0),
            summary("x", "1", 31.0, 330.0), summary("y", "1", 33.0, 330.0),
        ]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(out.text.contains("segment spin: median fps A 30.5, B - A = +2.50"), "{}", out.text);
        let Some(Json::Arr(list)) = out.json.get("segments") else { panic!("no segments") };
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn runs_on_other_adapters_are_refused() {
        let on = |j: Json, name: &str| set(j, &["adapter", "name"], name);
        let with_adapter = |j: Json| {
            let Json::Obj(mut f) = j else { unreachable!() };
            f.push(("adapter".into(), Json::obj()));
            Json::Obj(f)
        };
        let runs = named(vec![
            on(with_adapter(summary("x", "1", 25.0, 330.0)), "AMD Radeon RX 9070 XT"),
            on(with_adapter(summary("y", "1", 12.0, 330.0)), "AMD Radeon(TM) Graphics"),
        ]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused, "{}", out.text);
        assert!(out.text.contains("the adapter they rendered on"), "{}", out.text);
        assert!(out.text.contains("\"AMD Radeon RX 9070 XT\" / \"AMD Radeon(TM) Graphics\"") || out.text.contains("\"AMD Radeon(TM) Graphics\" / \"AMD Radeon RX 9070 XT\""), "{}", out.text);
        let o = Options { allow_other_adapters: true, ..Options::default() };
        assert!(!compare(&runs, &o).unwrap().refused);
        // Recorded for one run and not the other: refused too.
        let runs = named(vec![on(with_adapter(summary("x", "1", 25.0, 330.0)), "AMD Radeon RX 9070 XT"), summary("y", "1", 26.0, 330.0)]);
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("not recorded"), "{}", out.text);
    }

    #[test]
    fn a_players_report_beside_a_run_of_ours() {
        let on = |j: Json, name: &str| {
            let Json::Obj(mut f) = j else { unreachable!() };
            f.push(("adapter".into(), Json::obj().with("name", name)));
            Json::Obj(f)
        };
        // Ours, and a player's on another card with other paths, another launcher and another profile in the save.
        let ours = set(set(on(summary("x", "1", 55.0, 330.0), "AMD Radeon RX 9070 XT"), &["identity", "build", "save"], "s1"), &["identity", "build", "launcher_sha256"], "l1");
        let theirs = set(
            set(
                set(set(on(summary("x", "1", 41.0, 330.0), "NVIDIA GeForce RTX 4070"), &["identity", "build", "save"], "preset:p"), &["identity", "build", "launcher_sha256"], "l2"),
                &["settings", "VICITY_GAME_DIR"],
                "<game>",
            ),
            &["settings", "command"],
            "<game>\\x.exe --res 1080",
        );
        let ours = set(set(ours, &["settings", "VICITY_GAME_DIR"], "E:\\Games\\Title"), &["settings", "command"], "E:\\Games\\x.exe --res 1080");
        let report = Json::obj().with("schema", BENCH_SCHEMA).with("stopped", false).with("restore_problems", 0.0).with(
            "passes",
            Json::Arr(vec![
                Json::obj().with("pass", "yours").with("summary", summary("x", "0", 30.0, 330.0)),
                Json::obj().with("pass", "standard").with("comparable", true).with("issues", vec![]).with("summary", theirs),
            ]),
        );
        let standard = summary_of("r.json", report.clone(), None).unwrap();
        assert!(summary_of("r.json", report.clone(), Some("none")).unwrap_err().contains("yours, standard"));
        assert_eq!(summary_of("r.json", report, Some("yours")).unwrap().at(&["fps", "median"]).and_then(Json::num), Some(30.0));
        let runs = vec![("ours".into(), admitted(ours)), ("theirs".into(), standard)];
        let out = compare(&runs, &Options::default()).unwrap();
        assert!(out.refused, "{}", out.text);
        let out = compare(&runs, &Options { other_pc: true, ..Options::default() }).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(out.text.contains("B differs from A in: nothing"), "{}", out.text);
        assert!(out.text.contains("note: the runs differ in the save"), "{}", out.text);
        assert!(out.text.contains("median fps 55.0 -> 41.0"), "{}", out.text);
        // A setting of substance still counts.
        let theirs = set(summary("x", "1", 41.0, 330.0), &["settings", "VICITY_FAST"], "0");
        let out = compare(&named(vec![summary("x", "1", 55.0, 330.0), theirs]), &Options { other_pc: true, ..Options::default() }).unwrap();
        assert!(out.text.contains("VICITY_FAST 1 -> 0"), "{}", out.text);
        // What names a place.
        for v in ["D:\\x", "C:/x", "\\\\server\\share", "<install>\\bin", "<path>"] {
            assert!(names_a_place(v), "{v}");
        }
        for v in ["1", "fsr", "High end", "a<b>"] {
            assert!(!names_a_place(v), "{v}");
        }
    }

    #[test]
    fn the_leaderboard_figures_are_compared_had_the_same_way() {
        let with = |j: Json, source: &str, avg: f64, low: f64, growth: Option<f64>| {
            let figures = Json::obj()
                .with("frame_times", source)
                .with("fps", Json::obj().with("average", avg).with("median", avg).with("low_1pct", low).with("low_0_1pct", low / 2.0))
                .with("frame_ms", Json::obj().with("p95", 1000.0 / avg).with("p99", 1000.0 / low).with("longest", 80.0))
                .with("over_50_ms_per_minute", 1.0)
                .with("over_100_ms_per_minute", 0.0)
                .with("vram_growth_mb", growth)
                .with("ram_growth_mb", 10.0)
                .with("ms_per_1000_draws", 3.0);
            with_board(j, figures)
        };
        let pairs = [(40.0, 30.0, 42.0, 33.0), (40.5, 29.5, 42.4, 33.5), (39.8, 30.2, 41.9, 32.6)];
        let runs: Vec<Json> = pairs
            .iter()
            .flat_map(|&(a, al, b, bl)| {
                [with(summary("x", "1", 25.0, 330.0), "per frame", a, al, Some(100.0)), with(summary("y", "1", 25.5, 330.0), "per frame", b, bl, None)]
            })
            .collect();
        let out = compare(&named(runs), &Options::default()).unwrap();
        assert!(!out.refused, "{}", out.text);
        assert!(out.text.contains("leaderboard figures (per frame):"), "{}", out.text);
        assert!(out.text.contains("  average fps: A 40.10, B - A = +2.00"), "{}", out.text);
        assert!(out.text.contains("  1% low fps: A 29.90, B - A = +3.13"), "{}", out.text);
        // A figure some run has not (no memory column): not compared.
        assert!(!out.text.contains("VRAM growth"), "{}", out.text);
        let Some(Json::Arr(list)) = out.json.get("board") else { panic!("no board") };
        let low = list.iter().find(|f| f.get("name").and_then(Json::str) == Some("1% low fps")).unwrap();
        assert_eq!(low.get("winner"), Some(&Json::Null));
        let p99 = list.iter().find(|f| f.get("name").and_then(Json::str) == Some("p99 frame ms")).unwrap();
        assert_eq!(p99.get("winner"), Some(&Json::Null));
        assert_eq!(out.json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{}", out.text);
        // Made up from the seconds on one side, every frame on the other: not compared.
        let mixed = named(vec![with(summary("x", "1", 25.0, 330.0), "per frame", 40.0, 30.0, None), with(summary("y", "1", 25.5, 330.0), "estimated from the seconds' percentiles", 42.0, 33.0, None)]);
        let out = compare(&mixed, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("leaderboard figures: not compared"), "{}", out.text);
        assert!(out.json.get("board").is_none());
        // Other stretches measured: not compared.
        let mut other = with(summary("y", "1", 25.5, 330.0), "per frame", 42.0, 33.0, None);
        if let Json::Obj(f) = &mut other
            && let Some((_, Json::Obj(b))) = f.iter_mut().find(|(k, _)| k == "board")
        {
            b.retain(|(k, _)| k != "measured");
            b.push(("measured".into(), Json::from("segments coast")));
        }
        let out = compare(&named(vec![with(summary("x", "1", 25.0, 330.0), "per frame", 40.0, 30.0, None), other]), &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("leaderboard figures: not compared") && out.text.contains("segments coast"), "{}", out.text);
        // Summaries from before the figures are unverified.
        let old = named(vec![raw("x", "1", 25.0, 330.0), raw("y", "1", 26.0, 330.0)]);
        let out = compare(&old, &Options::default()).unwrap();
        assert!(out.refused && out.text.contains("not compared (the runs' frame times: none"), "{}", out.text);
    }

    #[test]
    fn benchmark_admission_cannot_be_shadowed_or_forced() {
        let inner = summary("y", "1", 60.0, 330.0).with("benchmark_rejection", Json::Null);
        let pass = |ok, codes: Vec<Json>| Json::obj().with("pass", "standard").with("summary", inner.clone())
            .with("comparable", ok).with("issues", codes);
        let report = |p: Json, stopped: bool, problems: usize| Json::obj().with("schema", BENCH_SCHEMA)
            .with("passes", vec![p]).with("stopped", stopped).with("restore_problems", problems);
        let clean = pass(true, vec![]);
        for (input, reason) in [
            (report(pass(false, vec![Json::obj().with("code", "short")]), false, 0), "short"),
            (report(pass(true, vec![Json::obj().with("code", "touched")]), false, 0), "touched"),
            (report(clean.clone(), true, 0), "stopped"),
            (report(clean.clone(), false, 1), "restore_problems"),

        ] {
            for force in [true, false] {
                let options = Options { force, other_pc: true, allow_fail: true, ..Options::default() };
                let mut runs = Vec::new();
                for _ in 0..3 {
                    runs.push(("a".into(), admitted(summary("x", "1", 40.0, 330.0))));
                    let b = summary_of("b", input.clone(), None).unwrap();
                    assert_eq!(*b, inner);
                    runs.push(("b".into(), b));
                }
                let out = compare(&runs, &options).unwrap();
                assert!(out.refused && out.text.contains(reason) && !out.text.contains("is better"));
                assert_eq!(out.json.get("refused"), Some(&Json::Bool(true)));
                assert!(out.json.get("fps").is_none());
            }
        }
        for bad in [clean.clone().with("comparable", false), clean.with("Pass", "yours")] {
            assert!(summary_of("bad", report(bad, false, 0), None).is_err());
        }
    }

    #[test]
    fn standalone_and_forced_diagnostics() {
        let s = summary("x", "1", 40.0, 330.0);
        let gate = set(set(s.clone(), &["settings", "foo"], "a"), &["settings", "FOO"], "b");
        let pair = |j| vec![("a".into(), summary_of("a", j, None).unwrap()), ("b".into(), admitted(gate.clone()))];
        assert!(!compare(&pair(gate.clone()), &Options::default()).unwrap().refused);
        let force = Options { force: true, ..Options::default() };
        let out = compare(&pair(gate.clone()), &force).unwrap();
        assert!(out.refused && !out.text.contains("not comparable"));
        assert_eq!(out.json.get("comparable"), Some(&Json::Bool(true)));
        assert!(matches!(out.json.get("warnings"), Some(Json::Arr(v)) if !v.is_empty()));
        assert!(matches!(out.json.get("diagnostics"), Some(Json::Arr(v)) if v.len() == 2));
        let inner = set(gate.clone(), &["identity", "build", "save"], "preset:abc");
        let out = compare(&pair(inner), &Options { other_pc: true, ..Options::default() }).unwrap();
        assert!(out.refused && out.text.contains("without its Benchmark report"));
        let mut duplicate = gate.clone();
        let Json::Obj(fields) = &mut duplicate else { unreachable!() };
        let Some((_, Json::Obj(settings))) = fields.iter_mut().find(|(k, _)| k == "settings") else { unreachable!() };
        settings.push(("foo".into(), Json::from("shadow")));
        assert!(summary_of("bad", duplicate, None).is_err());
        let bad = set(s, &["fps", "MEDIAN"], "shadow");
        assert!(summary_of("bad", bad, None).is_err());
    }

    #[test]
    fn phase_and_duration_allowances_do_not_stack() {
        let run = |phase: i64, duration: i64| [Stretch {
            name: "spin".into(), duration,
            scored_us: (duration - phase) / 1000 * 1_000_000,
            intervals: (phase..duration).step_by(1000)
                .take_while(|start| start + 1000 <= duration)
                .map(|start| (start, start + 1000, true)).collect(),
        }];
        let a = run(999, 60999);
        assert!(aligned(&a, &run(502, 60800)));
        assert!(!aligned(&a, &run(2, 60001)));
        assert!(aligned(&run(0, 60000), &run(500, 60000)));
        assert!(aligned(&run(0, 60000), &run(0, 60499)));
        assert!(!aligned(&run(0, 60000), &run(0, 60500)));

        // Opposite phases can spend both 999 ms allowances. Even a
        // microsecond of present slack cannot increase that bound.
        let short = run(999, 5998);
        let mut long = [Stretch {
            name: "spin".into(), duration: 5998, scored_us: 5_998_000,
            intervals: vec![(0, 1200, true), (1200, 2400, true), (2400, 3600, true),
                            (3600, 4800, true), (4800, 5998, true)],
        }];
        assert!(aligned(&short, &long));
        long[0].scored_us += 1;
        assert!(!aligned(&short, &long));
    }

    #[test]
    fn last_bit_noise_never_decides() {
        let d = [1_000_000_000, 999_999_999, 999_999_998];
        assert_eq!(paired(&d, true).side, None);
        assert_eq!(paired(&[1_000_000_000, 999_999_999, 999_999_997], true).side, Some("B"));
        for d in [0.02_f64, 1e-100, 1e100] {
            assert_eq!(winner(&[d, d, d.next_up()], true, true), None);
        }
        assert_eq!(winner(&[1., 1.01, 1.02], true, true), None);
    }

    #[test]
    fn exact_cutoff_is_strict() {
        // With d = [m-k, m-k, m+2k], SE is k. For df=2 retain 4.303.
        for (m, side) in [(4302, None), (4303, None), (4304, Some("B"))] {
            assert_eq!(paired(&[m-1000, m-1000, m+2000], true).side, side);
        }
    }

    #[test]
    fn large_sample_cutoff() {
        let d: Vec<_> = (0..32).map(|i| if i < 16 { -0.70 } else { 1.50 }).collect();
        assert_eq!(winner(&d, true, true), None);
    }

    #[test]
    fn t_values() {
        // With x=sqrt(df)*tan(theta), integrate cos(theta)^(df-1)
        // by reduction to check both ends of each rounding cell.
        for df in 1..=31 {
            let area = |t: f64| {
                let theta = (t / (df as f64).sqrt()).atan();
                let (s, c) = theta.sin_cos();
                let mut a = if df % 2 == 1 { theta } else { s };
                for k in (2 + (df+1)%2..df).step_by(2) {
                    a = (s * c.powi(k as i32 - 1) + (k-1) as f64 * a) / k as f64;
                }
                a
            };
            let target = 0.95 * area(f64::INFINITY);
            assert!(area(t95(df)) >= target && area(t95(df)-1e-6) < target, "df {df}");
        }
        assert!(t95(32).is_infinite());
        let (mean, se, lo, hi) = mean_se(&[1.0, 2.0, 3.0]);
        assert_eq!(mean, 2.0);
        assert!((se - (1.0f64 / 3.0).sqrt()).abs() < 1e-12);
        assert!(lo < 0.0 && hi > 4.0);
    }
}

#[test]
fn empty_scene_is_refused() {
    assert_eq!(admit_scene(&[]).unwrap_err(), "no readable scene summaries");
}
