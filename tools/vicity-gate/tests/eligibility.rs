//! Synthetic CLI reproductions for #86. No game, launcher or gate script.
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use vicity_gate::json::Json;
use vicity_gate::report::format_time;

const BIN: &str = env!("CARGO_BIN_EXE_vicity-gate");

struct Lab(PathBuf);

impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

impl Lab {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vicity-eligibility-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn report(&self, build: &str, low: usize, variant: &str) -> Json {
        self.run(build, low, variant, 0, 0)
    }

    /// Run `k` (its own times: 1000 s after run k - 1, so runs given in k
    /// order are interleaved) with `jitter` (0: none) changing its scored
    /// presents a little: `jitter` more frames in the row ending at 140 s, and
    /// the slow rows' 40 ms frames 20 us shorter for each, one longer.
    fn run(&self, build: &str, low: usize, variant: &str, k: usize, jitter: usize) -> Json {
        self.run_with(build, low, variant, k, jitter, b"", b"")
    }

    /// [`Lab::report`] with `mid` put after the log's first line and `tail` at its end.
    fn report_with(&self, variant: &str, mid: &[u8], tail: &[u8]) -> Json {
        self.run_with("b", 0, variant, 0, 0, mid, tail)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_with(&self, build: &str, low: usize, variant: &str, k: usize, jitter: usize, mid: &[u8], tail: &[u8]) -> Json {
        let fixture = variant.starts_with("fixture");
        let base = if fixture { 1_796_904_324 } else { 1_900_000_000 + k * 1000 };
        let base = if variant == "midnight" || variant == "tomorrow" { 1_900_022_340 + k * 1000 } else { base };
        let mut log = String::new();
        let mut line = |t: f64, target: &str, msg: &str| {
            let time = format_time(base as f64 + t);
            log.push_str(&format!("{time}  INFO {target}: {msg}\n"));
        };
        // "outside": the frame lines (whole gameplay) twice as fast, the scored presents the same.
        let fps = match variant {
            "pin" | "fast" | "short" | "empty" => 60,
            "outside" => 100,
            _ => 50,
        };
        // The adapter: every Present comes after it (the start of a complete log).
        if variant != "truncated" {
            line(if variant == "equal-device" { 60. } else { 1. }, "vicity_gpu::host", "host device: selected adapter adapter=Synthetic vendor=0 vram_mb=123");
        }
        for t in (2..420).step_by(5) {
            if matches!(variant, "frame-hole" | "stall-frame-hole") && t == 122 { continue; }
            // A log cut at its start: the engine's lines through 60 s are gone.
            if variant == "truncated" && t <= 60 { continue; }
            let draws = if t < 60 { 12 } else { 3000 };
            let dropped = match (variant, t) {
                ("dropped", 122) => "1",
                ("unknown", 122) => "?",
                _ => "0",
            };
            line(t as f64, "vicity_gpu::host", &format!(
                "{fps}.0 fps, {:.1} ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; 9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), \
                 {draws} draws/frame; dropped per frame: {dropped} without a host pipeline (7 being made), 0 indirect executions",
                1000.0 / fps as f64
            ));
        }
        line(420.7, "vicity_hle::modules::lifecycle", "title: suspending (window closed) routines=2");
        line(421.7, "vicity_hle::modules::lifecycle", "title: ending (did not finish suspending in time)");
        let mut gate = |t, msg: &str| line(t, "gate.ps1", msg);
        gate(0., "run label=synthetic seconds=420 scenario=spin");
        gate(0., &format!("build vicity_sha256={}", build.repeat(64)));
        gate(0., "build input=scenario:same");
        gate(0., "build save=same-save");
        gate(0., "setting VICITY_UPSCALER=fsr");
        gate(if variant == "window" { 62.5 } else { 60. }, "play clock starts at 60 s");
        if variant == "reset" {
            gate(90., "play clock starts at 90 s");
        }
        let shift = match variant {
            "fixture-jitter" => 0.45,
            "short-phase" | "pin-short-phase" => 0.4,
            _ if fixture => 0.2,
            _ => variant.parse::<f64>().unwrap_or_default() / 1000.,
        };
        if variant.starts_with("churn") {
            let edge = if variant == "churn-long" { 106.070 } else { 106. };
            gate(100., "segment c01 starts");
            gate(edge, "segment c01 ends");
            gate(edge, "segment c02 starts");
            gate(edge + 8.060, "segment c02 ends");
        } else {
            // Markers 480 ms into a second: the timer's rows then cross them.
            let marked = variant.starts_with("straddle") || variant.starts_with("end-");
            let start = match variant {
                _ if variant.starts_with("straddle") => 100.48,
                // 2 ms after the timer's row began (#119 review): that row is [-2, 1000] ms.
                _ if variant.starts_with("pre2") => 100.002,
                _ => 100. + shift,
            };
            gate(start, "segment spin starts");
            let end = match variant {
                "edge-start" | "edge-end" => 102.,
                "longer-499" => 160.499,
                "longer-500" => 160.500,
                _ if marked => 160.48,
                _ if fixture => 115. + shift,
                _ => 160. + shift,
            };
            gate(end, "segment spin ends");
        }
        if variant == "repeat" {
            gate(170., "segment spin starts");
            gate(175., "segment spin ends");
        }
        gate(420., "stop requested (the window's close) at 420 s");
        if variant != "no-exit" {
            gate(422., "vicity-engine.exe exited with 0x00000000 (ended normally)");
        }
        gate(422., "commit left lowest 3500 MB at 100.0 s into the run");

        let mut csv = "unix_ms,seconds,fps,present_p50_ms,present_p99_ms,present_max_ms,draws,dropped,presents_us\n".to_owned();
        if fixture {
            // The archive predates presents_us. Use a continuous zero-drop
            // stretch, retaining the actual columns and timer phase. Supply
            // synthetic presents summing to each real span plus 650 us.
            let mut rows = include_str!("fixtures/perf-20261210-130520.csv").lines();
            csv = format!("{},presents_us\n", rows.next().unwrap());
            let mut before = None;
            for (i, row) in rows.enumerate().skip(99).take(18) {
                let mut fields: Vec<_> = row.split(',').collect();
                let end: u64 = fields[0].parse().unwrap();
                let span = end - before.unwrap_or(end - 1000);
                before = Some(end);
                if i == low { fields[15] = "500"; }
                if i == 108 {
                    match variant {
                        "fixture-hole" => continue,
                        "fixture-reset" => fields[1] = "0.0",
                        "fixture-drop" => fields[16] = "1.0",
                        "fixture-malformed" => csv.push_str("bad,row\n"),
                        _ => {}
                    }
                }
                let n = if i == 110 { 25 } else { 50 };
                let us = span * 1000 + 650;
                let times = (0..n).map(|k| (us / n + u64::from(k < us % n)).to_string()).collect::<Vec<_>>();
                let line = format!("{},{}\n", fields.join(","), times.join(" "));
                csv.push_str(&line);
                if variant == "fixture-order" && i == 108 { csv.push_str(&line); }
            }
        } else {
            for t in 98..=176 {
                if (t == 120 && matches!(variant, "hole" | "slow")) || (t == 100 && variant == "cross") {
                    continue;
                }
                let draws = if variant == "missing" && t == 100 {
                    ""
                } else if t == low || variant == "empty" || (variant == "short" && (110..131).contains(&t)) {
                    "500"
                } else {
                    "3000"
                };
                let slow = matches!(t, 130 | 131);
                let (n, ms) = if slow { (25, 40) } else if variant.starts_with("pin") { (100, 10) } else { (50, 20) };
                let shift: usize = variant.strip_prefix("move").and_then(|v| v.parse().ok()).unwrap_or_default();
                let offset = |end: usize| match end {
                    // The row ending at 101.49 began at 100.000, 480 ms before the marker.
                    101.. if variant.starts_with("straddle") => 490,
                    101.. if variant.starts_with("pre2") => 2,
                    106.. if variant == "churn-stall" => 610,
                    _ if variant.starts_with("churn") => if end < 106 { 10 } else { 15 },
                    120.. if matches!(variant, "stall-three" | "stall-frame-hole") => 2000,
                    120.. if matches!(variant, "stall" | "stall-short" | "stall-empty") => 600,
                    160.. if variant == "stall-end" => 600,
                    109..=111 => shift,
                    112 if shift == 1000 => 500, // keep both following spans positive
                    _ => 0,
                };
                let span = 1000 + offset(t) - offset(t - 1);
                let frames = |n: usize, us: u32| vec![us.to_string(); n].join(" ");
                let times = match (variant, t) {
                    // 480 ms before the start marker, then 1010 ms after it.
                    ("straddle-even", 101) => format!("{} {}", frames(24, 20000), frames(50, 20200)),
                    ("straddle-hitch", 101) => format!("480000 {}", frames(50, 20200)),
                    ("straddle-post", 101) => format!("{} 480000 {} 10000", frames(24, 20000), frames(26, 20000)),
                    // A hitch right after a marker on a row's edge: scored.
                    ("first-hitch", 101) => format!("480000 {}", frames(26, 20000)),
                    // 480 ms before the end marker, then 520 ms after it.
                    ("end-hitch", 161) => format!("{} 520000", frames(24, 20000)),
                    // Before the marker: one 2 ms frame, or two 1 ms frames. The same frames after it.
                    ("pre2-one", 101) => format!("2000 {}", frames(50, 20000)),
                    ("pre2-two", 101) => format!("1000 1000 {}", frames(50, 20000)),
                    ("edge-start", 101) | ("edge-end", 102) => {
                        format!("{} {}", frames(49, 20000), 20000 + jitter)
                    }
                    (v, 102) if v.ends_with("extra-start") => frames(5000, 200),
                    (v, 159) if v.ends_with("extra-end") => frames(5000, 200),
                    ("guard-start", 101) | ("guard-end", 160) => format!("{} 510000", frames(49, 10000)),
                    (_, 140) if jitter > 0 => {
                        let n = n + jitter;
                        (0..n).map(|k| (1_000_000 / n + usize::from(k < 1_000_000 % n)).to_string()).collect::<Vec<_>>().join(" ")
                    }
                    (_, 130 | 131) if jitter > 0 => format!("{} {}", frames(24, 40000 - 20 * jitter as u32), 40000 + 480 * jitter),
                    ("stall-empty", 120) => String::new(),
                    ("stall-short", 120) => "1597999".to_owned(),
                    ("stall", 120) => "998000 600000".to_owned(),
                    _ if span != 1000 => (span * 1000).to_string(),
                    ("estimated", _) => String::new(),
                    ("slow", 121) | ("cross", 101) => "2000000".to_owned(),
                    _ => vec![(ms * 1000).to_string(); n].join(" "),
                };
                let unix_ms = (base + t) * 1000 + offset(t);
                let seconds = if variant == "restart" && t >= 120 { (t - 120) as f64 } else {
                    t as f64 + offset(t) as f64 / 1000.0
                };
                csv.push_str(&format!("{unix_ms},{seconds},{n},{ms},{ms},{ms},{draws},0,{times}\n"));
            }
        }
        // host.rs presented(): said once per result code.
        if let Some(at) = variant.strip_prefix("present-") {
            // "untimed": the same line with its time taken away (#119 review).
            let time = match at {
                "untimed" => String::new(),
                _ => format!("{}  ", format_time(base as f64 + at.parse::<f64>().unwrap())),
            };
            log.push_str(&format!("{time}WARN vicity_gpu::host: swap chain: Present did not plainly succeed \
                (said once per result) result=0x087a0001 message=\"The window content is not visible.\"\n"));
        }
        if variant.starts_with("round") {
            for (at, fraction) in [(100., "000400"), (160., "999800"), (60., "000600"), (420., "000400")] {
                let stamp = format_time(base as f64 + at);
                if at == 100. && variant == "round-early" {
                    // The start marker 0.4 ms before the row that begins at 100 s.
                    log = log.replace(&stamp, &format_time(base as f64 + 99.999).replace("999Z", "999600Z"));
                    continue;
                }
                log = log.replace(&stamp, &stamp.replace("000Z", &format!("{fraction}Z")));
            }
        }
        if variant == "midnight" {
            let time = format_time(base as f64 + 60.);
            log = log.replace(&time, &format_time(base as f64 + 59.999).replace("999Z", "999600Z"));
        }
        if variant == "bad-target" {
            log = log.lines().filter(|l| l.contains("gate.ps1") || *l < format_time(base as f64 + 160.).as_str())
                .map(|l| format!("{l}\n")).collect();
            log.push_str(&format!("{}  INFO vicity_gpu::host: end\n", format_time(base as f64 + 160.)));
        }
        if variant == "bad-play" { log = log.replace("play clock starts at 60 s", "play clock starts at 60 s garbage"); }
        if variant == "bad-date" { log = log.replacen("2030-03-17", "2030-02-31", 1); }
        if variant == "bad-level" { log = log.replacen("INFO gate.ps1: vicity-engine", "WARN gate.ps1: vicity-engine", 1); }
        if variant == "bad-ansi" { log.push_str("\x1b[33xWARN vicity_gpu::host: swap chain: Present did not plainly succeed\n"); }
        if variant == "bad-exit" { log = log.replace("(ended normally)", "(ended normally)junk"); }
        if variant == "bad-device" { log = log.replace("vram_mb=123", "vram_mb=123junk"); }
        if variant == "csv-inf" {
            csv = csv.replace("draws,", "unused,draws,").replace(",3000,0,", ",1e999,3000,0,");
        }
        if let Some(msg) = variant.strip_prefix("final-") {
            log.push_str(&format!("{}  WARN vicity_gpu::host: {msg}", format_time(base as f64 + 423.)));
        }
        let mut log = log.into_bytes();
        if variant == "final-swap chain: Present did" { log.push(0xff); }
        // A byte that is no UTF-8 in a line that could be the warning, or in another line.
        match variant {
            "ansi-warning" => log.extend_from_slice(b"WARN vicity_gpu::host: swap chain: \x1b[33\xffPresent did not plainly succeed\n"),
            "bad-target" => {
                log.extend_from_slice(format!("{}  INFO gate.ps", format_time(base as f64 + 161.)).as_bytes());
                log.extend_from_slice(b"\xff: commit left lowest 3500 MB at 100.0 s into the run\n");
            }
            "broken-warning" => log.extend_from_slice(b"WARN vicity_gpu::host: swap chain: Prexent did not plainly succeed\n"),
            "garbled" => log.extend_from_slice(b"WARN vicity_gpu::host: swap chain: Present did not pl\xffainly succeed\n"),
            "unrelated-byte" => log.extend_from_slice(b"unrelated \xff\n"),
            _ => {}
        }
        let first = log.iter().position(|&b| b == b'\n').unwrap() + 1;
        log.splice(first..first, mid.iter().copied());
        log.extend_from_slice(tail);
        fs::write(self.0.join("log"), log).unwrap();
        fs::write(self.0.join("perf.csv"), csv).unwrap();
        let out = Command::new(BIN).current_dir(&self.0)
            .args(if variant == "bad-target" { &["report", "--min-play-s", "90"][..] } else { &["report"][..] })
            .args(["log", "--perf", "perf.csv", "--json", "summary.json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        Json::parse(&fs::read_to_string(self.0.join("summary.json")).unwrap()).unwrap()
    }

    fn compare(&self, a: &Json, b: &Json, flags: &[&str], refused: bool) -> (String, Json) {
        fs::write(self.0.join("a"), a.pretty()).unwrap();
        fs::write(self.0.join("b"), b.pretty()).unwrap();
        let result = self.0.join("out.json");
        if result.exists() {
            fs::remove_file(&result).unwrap();
        }
        let out = Command::new(BIN).current_dir(&self.0)
            .args(["compare", "a", "b", "a", "b", "a", "b", "--json", "out.json"])
            .args(utc(flags)).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(if refused { 2 } else { 0 }), "{text} {:?}", String::from_utf8_lossy(&out.stderr));
        let json = Json::parse(&fs::read_to_string(result).unwrap()).unwrap();
        assert_eq!(json.get("refused"), Some(&Json::Bool(refused)), "{text}");
        if refused {
            assert!(!text.contains("screen favors") && !text.contains("is better"), "{text}");
            assert!(text.contains("REFUSED") || text.contains("warning (--force)"));
            assert!(!json.pretty().contains("\"winner\""));
            assert!(json.get("board").is_none() && json.get("fps").is_none());
        }
        (text, json)
    }

    /// `vicity-gate compare` of `runs` as given (a1 b1 a2 b2 ...), each its own file: exit code, output, JSON.
    fn compare_runs(&self, runs: &[&Json], flags: &[&str]) -> (Option<i32>, String, Json) {
        let result = self.0.join("out.json");
        if result.exists() {
            fs::remove_file(&result).unwrap();
        }
        let mut names = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            let name = format!("{}{}", if i % 2 == 0 { "a" } else { "b" }, i / 2 + 1);
            fs::write(self.0.join(&name), run.pretty()).unwrap();
            names.push(name);
        }
        let out = Command::new(BIN).current_dir(&self.0)
            .arg("compare").args(&names).args(["--json", "out.json"]).args(utc(flags)).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8_lossy(&out.stderr);
        let json = fs::read_to_string(&result).ok().map_or(Json::Null, |t| Json::parse(&t).unwrap());
        (out.status.code(), text, json)
    }
}

/// `flags`, the runs' days read in UTC unless they name a zone (the tests'
/// days must not depend on this PC's zone).
fn utc<'a>(flags: &[&'a str]) -> Vec<&'a str> {
    let mut all = flags.to_vec();
    if !flags.contains(&"--utc-offset") {
        all.extend(["--utc-offset", "+00:00"]);
    }
    all
}

fn pass(name: &str, summary: &Json, issue: Option<&str>) -> Json {
    let issues: Vec<_> = issue.into_iter().map(|code| Json::obj().with("code", code)).collect();
    Json::obj().with("pass", name).with("comparable", issue.is_none()).with("issues", issues).with("summary", summary.clone())
}

fn wrap(passes: Vec<Json>) -> Json {
    Json::obj().with("schema", "vicity-benchmark/1").with("stopped", false).with("restore_problems", 0usize).with("passes", passes)
}

fn clean(j: &Json) -> Json {
    wrap(vec![pass("standard", j, None)])
}

#[test]
fn rejected_inner_pass_never_wins() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let b = lab.report("b", 0, "short").with("benchmark_rejection", Json::Null);
    assert_eq!(b.get("verdict").and_then(Json::str), Some("PASS"));
    assert_eq!(b.at(&["board", "figures", "rows"]).and_then(Json::num), Some(38.));
    let good = lab.report("b", 0, "");
    let left = wrap(vec![pass("standard", &a, None), pass("yours", &a, None)]);
    for code in ["short", "shaders", "touched"] {
        let bad = if code == "short" { &b } else { &good };
        let right = wrap(vec![pass("standard", bad, Some(code)), pass("yours", &good, None)]);
        for opts in [&[][..], &["--other-pc"], &["--allow-fail"], &["--allow-other-adapters"], &["--force"],
                     &["--pass", "standard", "--other-pc", "--allow-fail", "--force"]] {
            let (text, json) = lab.compare(&left, &right, opts, true);
            assert!(text.contains(code) && json.pretty().contains(code));
            if opts.contains(&"--force") {
                assert!(text.contains("warning (--force)") && json.pretty().contains("diagnostic"));
            }
        }
        lab.compare(&left, &right, &["--pass", "yours"], false);
        let other = wrap(vec![pass("standard", &good, None), pass("yours", &good, Some(code))]);
        lab.compare(&left, &other, &["--pass", "yours"], true);
    }
}

#[test]
fn relocated_exclusions_hide_identical_hitches() {
    let lab = Lab::new();
    let a = lab.report("a", 110, "");
    let b = lab.report("b", 130, "");
    for (j, p99) in [(&a, 40.), (&b, 20.)] {
        let f = j.at(&["board", "figures"]).unwrap();
        assert_eq!(f.get("rows").and_then(Json::num), Some(58.));
        assert_eq!(f.at(&["frame_ms", "p99"]).and_then(Json::num), Some(p99));
    }
    for flags in [&[][..], &["--force"]] {
        let (text, _) = lab.compare(&clean(&a), &clean(&b), flags, true);
        assert!(text.contains("different scored intervals"));
    }
    let (_, tie) = lab.compare(&clean(&a), &clean(&lab.report("b", 110, "")), &[], false);
    assert_eq!(tie.at(&["fps", "winner"]), Some(&Json::Null));
    let Some(Json::Arr(board)) = tie.get("board") else { panic!() };
    assert!(!board.is_empty());
    for metric in board {
        assert_eq!(metric.get("winner"), Some(&Json::Null));
        assert_eq!(metric.get("mean_difference").and_then(Json::num), Some(0.));
    }
}

#[test]
fn complete_rows_and_consistent_ordinals_required() {
    let lab = Lab::new();
    let a = clean(&lab.report("a", 110, ""));
    for variant in ["1", "999", "1000", "frame-hole", "estimated", "empty", "hole", "missing", "cross", "reset", "restart", "dropped", "unknown", "repeat"] {
        let b = lab.report("b", 110, variant);
        lab.compare(&a, &clean(&b), &[], true);
        if !matches!(variant, "1" | "999" | "1000" | "repeat") {
            assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"), "{variant}");
        }
    }
    // "round": the start marker at 100.0004 s (the row ending at 101 s is not
    // inside, the first kept row begins at 101 s); "round-early": at 99.9996 s.
    for variant in ["1", "999", "round", "round-early", "window", "repeat"] {
        let left = lab.report("a", 110, variant);
        let (_, result) = lab.compare(&clean(&left), &clean(&lab.report("b", 110, variant)), &[], false);
        if variant == "repeat" {
            let Some(Json::Arr(segments)) = result.get("segments") else { panic!() };
            assert_eq!(segments.len(), 2);
            assert_eq!(segments[1].get("id").and_then(Json::num), Some(1.));
        }
    }
}

#[test]
fn adjacent_churn_segments_can_fit_an_extra_trailing_row() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "churn");
    let b = lab.report("b", 0, "churn-long");
    for (run, length, last) in [(&a, 6000., 5010.), (&b, 6070., 6015.)] {
        let Some(Json::Arr(segments)) = run.at(&["board", "eligibility", "segments"]) else { panic!() };
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].get("duration_ms").and_then(Json::num), Some(length));
        let Some(Json::Arr(rows)) = segments[0].get("intervals") else { panic!() };
        let Some(Json::Arr(row)) = rows.last() else { panic!() };
        assert_eq!(row[1].num(), Some(last));
    }
    let (_, json) = lab.compare(&a, &b, &[], false);
    // Opposite runs have the extra candidate in the two stretches.
    assert_eq!(json.get("common_rows"), Some(&Json::parse("[2,4]").unwrap()));
    // Both still have an interior row, but none in the common range of c01.
    let (text, _) = lab.compare(&lab.report("a", 103, "churn"), &lab.report("b", 103, "churn-long"), &[], false);
    assert!(text.contains("no kept common interior row"), "{text}");
    lab.compare(&lab.report("a", 102, "churn"), &lab.report("b", 103, "churn-long"), &[], true);
}

// Lab::compare repeats the pair three times. Each input must have exactly
// one line per affected segment, with the same details in the JSON.
fn assert_b_notes(text: &str, json: &Json, stalls: &[&str]) {
    let mut notes = Vec::new();
    for pair in 1..=3 {
        for stall in stalls {
            notes.push(format!("run B (b), pair {pair}: {stall}"));
        }
    }
    let lines: Vec<_> = text.lines().filter_map(|line| line.strip_prefix("note: ")).collect();
    assert_eq!(lines, notes);
    assert_eq!(json.get("notes"), Some(&Json::Arr(notes.into_iter().map(Json::from).collect())));
}

#[test]
fn admitted_stall_is_a_note_even_with_force() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let b = lab.report("b", 0, "stall");
    for flags in [&[][..], &["--force"], &["--intended", "VICITY_UPSCALER"]] {
        let (text, json) = lab.compare(&a, &b, flags, !flags.is_empty());
        assert_b_notes(&text, &json, &["stall in segment 0 (spin), row ending at unix_ms 1900000120600, 1600 ms"]);
        assert_eq!(json.get("comparable"), Some(&Json::Bool(!flags.contains(&"--intended"))));
        match flags {
            [] => assert!(json.get("reasons").is_none()),
            ["--force"] => assert_eq!(json.get("reasons"), Some(&Json::Arr(vec![]))),
            _ => assert!(!json.get("reasons").unwrap().pretty().contains("stall")),
        }
    }
}

#[test]
fn shared_churn_stall_names_both_segments() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "churn");
    let b = lab.report("b", 0, "churn-stall");
    let (text, json) = lab.compare(&a, &b, &[], true);
    let reason = "interval evidence failed (stall across segment boundary)";
    assert!(text.contains(reason), "{text}");
    assert!(json.get("reasons").unwrap().pretty().contains(reason));
    assert_b_notes(&text, &json, &[
        "stall in segment 0 (c01), row ending at unix_ms 1900000106610, 1600 ms",
        "stall in segment 1 (c02), row ending at unix_ms 1900000106610, 1600 ms",
    ]);
}

#[test]
fn interior_stall_costing_two_rows_refuses() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let b = lab.report("b", 0, "stall-three");
    for (run, rows) in [(&a, 60.), (&b, 58.)] {
        assert_eq!(run.at(&["board", "figures", "rows"]).and_then(Json::num), Some(rows));
        assert_eq!(run.at(&["board", "figures", "seconds"]).and_then(Json::num), Some(60.));
    }
    let (text, json) = lab.compare(&a, &b, &[], true);
    let reason = "b: different scored intervals by segment row";
    assert!(text.contains(reason), "{text}");
    assert_eq!(json.get("reasons"), Some(&Json::Arr(vec![Json::from(reason); 3])));
    let stall = "stall in segment 0 (spin), row ending at unix_ms 1900000122000, 3000 ms";
    assert_b_notes(&text, &json, &[stall]);
    let (text, json) = lab.compare(&a, &lab.report("b", 0, "stall-frame-hole"), &[], true);
    assert!(text.contains("interval evidence failed (gap in frame lines)"), "{text}");
    assert_b_notes(&text, &json, &[stall]);
}

#[test]
fn excluded_stall_is_reported_but_unscored() {
    let lab = Lab::new();
    let a = lab.report("a", 120, "");
    let b = lab.report("b", 120, "stall");
    assert_eq!(b.at(&["board", "figures", "seconds"]).and_then(Json::num), Some(57.));
    assert_eq!(b.at(&["board", "figures", "frame_ms", "longest"]).and_then(Json::num), Some(40.));
    let (text, json) = lab.compare(&a, &b, &[], false);
    assert_b_notes(&text, &json, &["stall in segment 0 (spin), row ending at unix_ms 1900000120600, 1600 ms"]);
}

#[test]
fn missing_exact_time_requires_regeneration() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let old = |variant| {
        let b = lab.report("b", 0, variant).pretty();
        Json::parse(&b.lines().filter(|line| !line.contains("\"scored_us\"")).collect::<String>()).unwrap()
    };
    lab.compare(&a, &old(""), &[], true);
    let (text, _) = lab.compare(&a, &old("stall"), &[], true);
    assert!(text.contains("legacy interval evidence (regenerate from complete logs)"), "{text}");
}

#[test]
fn legacy_interval_schema_requests_regeneration() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let b = lab.report("b", 0, "");
    let old = Json::parse(&b.pretty().replace("vicity-eligibility/2", "vicity-eligibility/1")).unwrap();
    let (text, _) = lab.compare(&a, &old, &[], true);
    assert!(text.contains("legacy interval evidence (regenerate from complete logs)"), "{text}");
}

#[test]
fn segment_duration_difference_refuses_at_500_ms() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    lab.compare(&a, &lab.report("b", 0, "longer-499"), &[], false);
    let (text, _) = lab.compare(&a, &lab.report("b", 0, "longer-500"), &[], true);
    assert!(text.contains("different scored intervals by segment row"), "{text}");
}

#[test]
fn verified_stall_is_scored_but_lost_second_and_edge_stalls_refuse() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let stall = lab.report("b", 0, "stall");
    // The full 1598 ms of presents count, including the 998 ms hitch.
    assert_eq!(stall.at(&["board", "figures", "frame_ms", "longest"]).and_then(Json::num), Some(998.));
    assert_eq!(stall.at(&["board", "figures", "seconds"]).and_then(Json::num), Some(59.6));
    lab.compare(&a, &stall, &[], false);
    // Same 2 s between timestamps, but only one has 2 s of presents.
    lab.compare(&a, &lab.report("b", 0, "slow"), &[], false);
    for variant in ["hole", "stall-empty", "stall-short"] {
        let (text, _) = lab.compare(&a, &lab.report("b", 0, variant), &[], true);
        assert!(text.contains("interval evidence failed") && text.contains("stall in segment"), "{text}");
    }
    for (variant, end, ms) in [("cross", "1900000101000", 2000), ("stall-end", "1900000160600", 1600)] {
        let (text, json) = lab.compare(&a, &lab.report("b", 0, variant), &[], true);
        let message = format!("stall in segment 0 (spin), row ending at unix_ms {end}, {ms} ms");
        assert!(text.contains("stall across segment boundary") && text.contains(&message), "{text}");
        assert!(json.pretty().contains(&message));
    }
}

#[test]
fn legacy_and_malformed_evidence_cannot_win() {
    let lab = Lab::new();
    let a = lab.report("a", 110, "");
    // "fast" differs from "" only in the frame lines (whole gameplay), so it
    // won only on unscored medians before #119. "pin" changes the scored presents.
    let (text, json) = lab.compare(&clean(&a), &clean(&lab.report("b", 110, "fast")), &[], false);
    no_winner_anywhere(&text, &json);
    let b = lab.report("b", 110, "pin");
    let left = clean(&a);
    // One pair given three times names no side; independent, interleaved runs do.
    let (text, json) = lab.compare(&left, &clean(&b), &[], false);
    assert!(!text.contains("screen favors") && !text.contains("is better") && json.at(&["verdict", "winner"]) == Some(&Json::Null), "{text}");
    let runs: Vec<Json> = [(0, 1), (1, 2), (2, 0)].iter().enumerate()
        .flat_map(|(i, &(ja, jb))| [clean(&lab.run("a", 110, "", 2 * i + 1, ja)), clean(&lab.run("b", 110, "pin", 2 * i + 2, jb))]).collect();
    let (code, text, win) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("screen favors B"), "{text}");
    assert_eq!(win.at(&["verdict", "winner"]).and_then(Json::str), Some("B"));
    assert_eq!(win.at(&["fps", "winner"]), Some(&Json::Null));
    let valid = pass("standard", &b, None);
    let old = Json::obj().with("pass", "standard").with("summary", b.clone());
    lab.compare(&left, &wrap(vec![old.clone()]), &[], true);
    lab.compare(&a, &b, &[], false);
    lab.compare(&left, &clean(&b), &["--force"], true);
    let mut legacy = b.clone();
    if let Json::Obj(fields) = &mut legacy {
        fields.retain(|(k, _)| k != "board");
    }
    assert!(lab.compare(&left, &clean(&legacy), &[], true).0.contains("missing interval evidence"));
    let old_board = Json::parse(&b.pretty().replace("\"eligibility\":", "\"old\":")).unwrap();
    assert!(lab.compare(&left, &clean(&old_board), &[], true).0.contains("legacy summary without interval evidence"));
    let malformed = |stopped: Json, problems: Json| Json::obj().with("schema", "vicity-benchmark/1")
        .with("stopped", stopped).with("restore_problems", problems).with("passes", vec![valid.clone()]);
    for (bad, reason) in [
        (malformed(Json::Bool(true), Json::from(0usize)), "stopped"),
        (malformed(Json::Bool(false), Json::from(1usize)), "restore_problems"),
    ] {
        let (text, _) = lab.compare(&left, &bad, &[], true);
        assert!(text.contains(reason));
    }
    for bad in [
        malformed(Json::from("false"), Json::from(0usize)),
        malformed(Json::Bool(false), Json::Bool(false)),
        malformed(Json::Bool(false), Json::from(-1.)) ,
        wrap(vec![valid.clone(), valid.clone()]),
        wrap(vec![valid.clone().with("comparable", false)]),
        wrap(vec![valid.clone().with("Pass", "yours")]),
        wrap(vec![old.clone().with("comparable", "false")]),
        wrap(vec![old.with("comparable", Json::Null)]),
        clean(&b).with("Stopped", true),
        clean(&b).with("schema", "vicity-gate-summary/1"),
    ] {
        fs::write(lab.0.join("bad"), bad.pretty()).unwrap();
        let out = Command::new(BIN).current_dir(&lab.0)
            .args(["compare", "a", "bad", "--force", "--json", "invalid.json"]).output().unwrap();
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("is better"));
        assert!(!lab.0.join("invalid.json").exists());
    }
}

#[test]
fn stale_and_malformed_maps_are_not_alignment() {
    let lab = Lab::new();
    let a = lab.report("a", 110, "");
    let b = lab.report("b", 110, "fast");
    let change = |j: &Json, from: &str, to: &str| {
        let old = j.pretty();
        let new = old.replace(from, to);
        assert_ne!(old, new);
        clean(&Json::parse(&new).unwrap())
    };
    for (from, to) in [
        ("vicity-eligibility/2", "vicity-eligibility/1"),
        ("unix_ms+presents_us", "estimated"),
        ("per frame", "estimated from percentiles"),
        ("\"origin_ms\": 40000", "\"origin_ms\": 40001"),
        ("\"duration_ms\": 60000", "\"duration_ms\": 59999"),
        ("\"rows_left_out\": 2", "\"rows_left_out\": 0"),
        ("\"id\": 0", "\"id\": 1"),
    ] {
        lab.compare(&change(&a, from, to), &change(&b, from, to), &[], true);
    }
    // Shift just the excluded block, keeping total eligible time, segment
    // endpoints, interval counts and all sources unchanged.
    lab.compare(&clean(&a), &clean(&lab.report("b", 110, "move1")), &[], false);
    for shift in [999, 1000] {
        let shifted = lab.report("b", 110, &format!("move{shift}"));
        lab.compare(&clean(&a), &clean(&shifted), &[], true);
    }
    for t in [60., 100., 160.] {
        let start = 1_900_000_000. + t;
        for shift in [0.001, 0.999, 1.] {
            let bad = change(&b, &format_time(start), &format_time(start + shift));
            lab.compare(&clean(&a), &bad, &[], true);
        }
    }
}

#[test]
fn archived_row_phase_and_lost_evidence() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "fixture");
    for b in [&a, &lab.report("b", 0, "fixture-jitter")] {
        let (_, result) = lab.compare(&a, b, &[], false);
        assert_eq!(result.at(&["fps", "winner"]), Some(&Json::Null));
        let Some(Json::Arr(board)) = result.get("board") else { panic!() };
        assert!(board.iter().all(|m| m.get("winner") == Some(&Json::Null)));
    }
    // A phase change can cost one trailing kept row, without a gap.
    lab.compare(&lab.report("a", 0, ""), &lab.report("b", 0, "500"), &["--intended", "build"], false);
    let low = lab.report("a", 105, "fixture");
    lab.compare(&low, &lab.report("b", 105, "fixture-jitter"), &[], false);
    for pos in [106, 110] {
        lab.compare(&low, &lab.report("b", pos, "fixture"), &[], true);
    }
    lab.compare(&a, &lab.report("b", 114, "fixture"), &[], true);
    for variant in ["fixture-hole", "fixture-reset", "fixture-drop", "fixture-malformed", "fixture-order"] {
        let bad = lab.report("b", 0, variant);
        assert_eq!(bad.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"));
        lab.compare(&a, &bad, &[], true);
    }
}

#[test]
fn missing_option_values_do_not_consume_switches() {
    for args in [
        &["compare", "--pass", "--force"][..],
        &["compare", "--json", "--other-pc"],
        &["compare", "--intended=--force"],
        &["report", "--perf", "--json", "out.json"],
    ] {
        let out = Command::new(BIN).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("needs a value"));
    }
}

#[test]
fn matching_numbers_match_main() {
    let lab = Lab::new();
    let a = lab.report("a", 110, "");
    let b = lab.report("b", 110, "pin");
    let (text, _) = lab.compare(&a, &b, &[], false);
    // Captured by running this fixture against the gate at origin/main 06114b1. The numbers are still those; #119
    // relabelled the unscored lines (no winner) and added the scored verdict, which names no side here: the pair is
    // one run given three times (both summaries share one play clock start).
    assert_eq!(text, include_str!("fixtures/compare-06114b1.txt").replace("\r\n", "\n"));
}

fn no_winner_anywhere(text: &str, json: &Json) {
    assert!(!text.contains("screen favors") && !text.contains("is better"), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]), Some(&Json::Null), "{text}");
    for key in ["fps", "frame_ms"] {
        assert_eq!(json.at(&[key, "winner"]), Some(&Json::Null), "{text}");
    }
    let Some(Json::Arr(board)) = json.get("board") else { panic!("{text}") };
    assert!(!board.is_empty());
    for metric in board {
        assert_eq!(metric.get("winner"), Some(&Json::Null), "{text}");
        assert_eq!(metric.get("mean_difference").and_then(Json::num), Some(0.), "{text}");
    }
}

#[test]
fn whole_gameplay_pacing_names_no_winner() {
    // #119: only the frame lines (whole gameplay, outside the scored rows)
    // differ, 50 against 100 fps. Before, compare said "screen favors B" on
    // the medians and set fps.winner to B.
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let b = lab.report("b", 0, "outside");
    assert_eq!(b.at(&["fps", "median"]).and_then(Json::num), Some(100.));
    assert_eq!(a.at(&["board", "figures"]), b.at(&["board", "figures"]));
    let (text, json) = lab.compare(&a, &b, &[], false);
    assert!(text.contains("median fps 50.0 -> 100.0"), "{text}");
    assert!(text.contains("whole gameplay after the skip (unscored: diagnostic only, never a winner):"), "{text}");
    no_winner_anywhere(&text, &json);
    assert!(text.contains("no verdict: the same run is given more than once"), "{text}");
    // Independent, interleaved runs with a little noise: still no winner.
    let jitter = [(0, 1), (1, 2), (2, 0)];
    let runs: Vec<Json> = jitter.iter().enumerate()
        .flat_map(|(i, &(ja, jb))| [lab.run("a", 0, "", 2 * i + 1, ja), lab.run("b", 0, "outside", 2 * i + 2, jb)]).collect();
    let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("screen favors") && !text.contains("is better"), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]), Some(&Json::Null), "{text}");
    assert!(text.contains("no verdict: average fps: does not clear"), "{text}");
    // Positive control: changed scored presents decide.
    let runs: Vec<Json> = jitter.iter().enumerate()
        .flat_map(|(i, &(ja, jb))| [lab.run("a", 0, "", 2 * i + 1, ja), lab.run("b", 0, "pin", 2 * i + 2, jb)]).collect();
    let (_, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
}

#[test]
fn any_present_not_ok_in_the_log_refuses() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    assert_eq!(a.at(&["board", "eligibility", "present_results"]).and_then(Json::str), Some("strict log with Present prefixes and interior rows"));
    // Inside the segment, before it (said once per result, it can hide a
    // repeat inside), at the end marker itself, 0.6 ms and 500 ms after it
    // (the line only bounds its Present from above, and the rows carry no
    // count), and without a time.
    for at in ["130", "70", "160", "160.0006", "160.5", "untimed"] {
        let b = lab.report("b", 0, &format!("present-{at}"));
        assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"), "{at}");
        let (text, _) = lab.compare(&a, &b, &[], true);
        assert!(text.contains("interval evidence failed (Present did not plainly succeed (said in the log)"), "{at}: {text}");
        assert_eq!(text.contains("incomplete log"), at == "untimed", "{at}: {text}");
        // The numbers themselves are not changed, only refused.
        assert_eq!(a.at(&["board", "figures"]), b.at(&["board", "figures"]), "{at}");
    }
}

#[test]
fn a_scored_row_across_the_start_marker_refuses() {
    // #126: the first scored row spans 480 ms before the marker and 1010 ms
    // after. Only the part before the marker differs. Before, compare
    // admitted the pair and gave A a higher average fps.
    let lab = Lab::new();
    let a = lab.report("a", 0, "straddle-even");
    for variant in ["straddle-even", "straddle-hitch", "straddle-post"] {
        let b = lab.report("b", 0, variant);
        let problems = b.at(&["board", "eligibility", "problems"]).unwrap().pretty();
        assert!(problems.contains("scored row begins before its segment"), "{variant}: {problems}");
        let (text, _) = lab.compare(&a, &b, &[], true);
        assert!(text.contains("scored row begins before its segment"), "{variant}: {text}");
        // compare refuses such a row on its own too (a record without the problem).
        let unflagged = Json::parse(&b.pretty()
            .replace("\"scored row begins before its segment\"", "")
            .replace("\"unverified\"", "\"row\"")).unwrap();
        assert_eq!(unflagged.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])), "{variant}");
        let (text, _) = lab.compare(&unflagged, &unflagged, &[], true);
        assert!(text.contains("interval evidence failed (inconsistent board, clock or row map)"), "{variant}: {text}");
    }
    // A hitch on the guard remains in full board diagnostics
    // (one pair given three times: the numbers, no side named).
    let (text, json) = lab.compare(&lab.report("a", 0, ""), &lab.report("b", 0, "first-hitch"), &[], false);
    let Some(Json::Arr(board)) = json.get("board") else { panic!("{text}") };
    let longest = board.iter().find(|m| m.get("name").and_then(Json::str) == Some("longest frame ms")).unwrap();
    assert_eq!(longest.get("mean_difference").and_then(Json::num), Some(440.), "{text}");
    assert_eq!(longest.get("winner"), Some(&Json::Null), "{text}");
}

#[test]
fn a_difference_after_the_end_marker_is_a_tie() {
    // Mirror: the row across the end marker differs only after it. It is
    // not scored (the board takes rows ending by the end), in both runs.
    let lab = Lab::new();
    let a = lab.report("a", 0, "end-even");
    let b = lab.report("b", 0, "end-hitch");
    assert_eq!(a.at(&["board", "figures"]), b.at(&["board", "figures"]));
    let (text, json) = lab.compare(&a, &b, &[], false);
    no_winner_anywhere(&text, &json);
}

// ---- #119 review (g23-119-r2): one test per finding, with the reviewer's inputs ----

#[test]
fn a_scored_row_two_ms_before_the_start_marker_refuses() {
    // Finding 1: a kept row [-2, 1000] ms around the start marker. Before the
    // marker A has one 2 ms frame, B two 1 ms frames; every later frame is the
    // same. The scored figures differ on that alone, so it may not be scored.
    let lab = Lab::new();
    let a = lab.report("a", 0, "pre2-one");
    let b = lab.report("b", 0, "pre2-two");
    let frames = |j: &Json| j.at(&["board", "figures", "frames"]).and_then(Json::num).unwrap();
    assert_eq!(frames(&b), frames(&a) + 1.);
    for run in [&a, &b] {
        let problems = run.at(&["board", "eligibility", "problems"]).unwrap().pretty();
        assert!(problems.contains("scored row begins before its segment"), "{problems}");
    }
    let (text, _) = lab.compare(&a, &b, &[], true);
    assert!(text.contains("scored row begins before its segment"), "{text}");
    // compare refuses a negative offset by itself (a record without the problem).
    let unflagged = |j: &Json| Json::parse(&j.pretty()
        .replace("\"scored row begins before its segment\"", "")
        .replace("\"unverified\"", "\"row\"")).unwrap();
    assert_eq!(unflagged(&a).at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])));
    let (text, _) = lab.compare(&unflagged(&a), &unflagged(&b), &[], true);
    assert!(text.contains("interval evidence failed (inconsistent board, clock or row map)"), "{text}");
}

#[test]
fn an_untimed_present_warning_or_an_incomplete_log_refuses() {
    // Finding 2: the warning with its time taken away; a log whose engine
    // lines through 60 s are gone (first engine line at 62 s, play from
    // 60 s); a log without the exit line.
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    assert_eq!(a.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])));
    for (variant, problem) in [
        ("present-untimed", "Present did not plainly succeed"),
        ("garbled", "incomplete log: unreadable bytes"),
        ("truncated", "incomplete log"),
        ("no-exit", "incomplete log"),
    ] {
        let b = lab.report("b", 0, variant);
        assert_eq!(b.get("verdict").and_then(Json::str), Some("PASS"), "{variant}");
        let problems = b.at(&["board", "eligibility", "problems"]).unwrap().pretty();
        assert!(problems.contains(problem), "{variant}: {problems}");
        let (text, _) = lab.compare(&a, &b, &[], true);
        assert!(text.contains(problem), "{variant}: {text}");
        // The numbers themselves are not changed, only refused.
        assert_eq!(a.at(&["board", "figures"]), b.at(&["board", "figures"]), "{variant}");
    }
    // An unreadable byte in an unrelated line loses nothing judged here.
    let b = lab.report("b", 0, "unrelated-byte");
    assert_eq!(b.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])));
    lab.compare(&a, &b, &[], false);
}

/// The comparison printed its numbers and named no side, for `why`.
fn no_verdict(code: Option<i32>, text: &str, json: &Json, why: &str) {
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("screen favors") && !text.contains("is better"), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]), Some(&Json::Null), "{text}");
    let reason = json.at(&["verdict", "reason"]).and_then(Json::str).unwrap_or_default();
    assert!(reason.contains(why), "{why}: {reason}\n{text}");
    assert!(text.contains(&format!("no verdict: {}", reason.strip_prefix("no verdict: ").unwrap_or(reason))), "{text}");
    let Some(Json::Arr(board)) = json.get("board") else { panic!("{text}") };
    assert!(!board.is_empty(), "{text}");
    for metric in board {
        assert_eq!(metric.get("winner"), Some(&Json::Null), "{text}");
        assert!(metric.get("mean_difference").and_then(Json::num).is_some(), "{text}");
    }
}

#[test]
fn duplicated_runs_name_no_winner() {
    // Finding 3: one pair given three times (Lab::compare: a b a b a b), and
    // two files twice. Before, both said "screen favors B".
    let lab = Lab::new();
    let a = lab.report("a", 110, "");
    let b = lab.report("b", 110, "pin");
    let (text, json) = lab.compare(&a, &b, &[], false);
    no_verdict(Some(0), &text, &json, "more than once");
    let (code, text, json) = lab.compare_runs(&[&a, &b, &a, &b], &[]);
    no_verdict(code, &text, &json, "more than once");
    // The same run on both sides.
    let other = lab.run("a", 110, "", 1, 0);
    let (code, text, json) = lab.compare_runs(&[&a, &other, &other, &a, &lab.run("a", 110, "", 2, 1), &a], &[]);
    no_verdict(code, &text, &json, "more than once");
}

#[test]
fn an_a_a_comparison_names_no_winner() {
    // Finding 3: three independent, interleaved A/A pairs whose differences are
    // all the same tiny amount (+fps, -0.02 ms p99). Before, "screen favors B".
    let lab = Lab::new();
    let runs: Vec<Json> = (0..3).flat_map(|i| [lab.run("a", 110, "", 2 * i + 1, 0), lab.run("a", 110, "", 2 * i + 2, 1)]).collect();
    let p99 = |j: &Json| j.at(&["board", "figures", "frame_ms", "p99"]).and_then(Json::num).unwrap();
    assert_eq!(p99(&runs[0]), 40.);
    assert_eq!(p99(&runs[1]), 39.98);
    let refs: Vec<&Json> = runs.iter().collect();
    let (code, text, json) = lab.compare_runs(&refs, &[]);
    no_verdict(code, &text, &json, "A/A");
    assert!(text.contains("B differs from A in: nothing"), "{text}");
    // The same differences between two builds: no spread, so the noise is
    // not measured and no side is named either.
    let runs: Vec<Json> = (0..3).flat_map(|i| [lab.run("a", 110, "", 2 * i + 1, 0), lab.run("b", 110, "", 2 * i + 2, 1)]).collect();
    let refs: Vec<&Json> = runs.iter().collect();
    let (code, text, json) = lab.compare_runs(&refs, &[]);
    no_verdict(code, &text, &json, "no spread");
}

#[test]
fn a_verdict_needs_three_independent_interleaved_pairs() {
    // Finding 3: the decision rule. Pairs (A jitter, B jitter) vary a little.
    let lab = Lab::new();
    let jitter = [(0, 1), (1, 2), (2, 0)];
    let runs: Vec<Json> = jitter.iter().enumerate()
        .flat_map(|(i, &(ja, jb))| [lab.run("a", 110, "", 2 * i + 1, ja), lab.run("b", 110, "pin", 2 * i + 2, jb)]).collect();
    let refs: Vec<&Json> = runs.iter().collect();
    // Positive control: 3 + 3 independent, interleaved runs.
    let (code, text, json) = lab.compare_runs(&refs, &[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
    assert!(text.contains("verdict (interior board: average fps and p99 frame ms): screen favors B"), "{text}");
    assert_eq!(json.at(&["verdict", "rule", "min_pairs"]).and_then(Json::num), Some(3.), "{text}");
    // Fewer pairs: the numbers, and "no verdict: n too small".
    for n in [1, 2] {
        let (code, text, json) = lab.compare_runs(&refs[..2 * n], &[]);
        no_verdict(code, &text, &json, "n too small");
        assert!(text.contains("average fps: A "), "{text}");
    }
    let (code, text, json) = lab.compare_runs(&refs, &["--min-pairs", "7"]);
    no_verdict(code, &text, &json, "n too small");
    // A route that needs more (phone: 6 + 6).
    let (code, text, json) = lab.compare_runs(&refs, &["--min-pairs", "6"]);
    no_verdict(code, &text, &json, "n too small");
    // Never fewer than 3.
    let (code, text, _) = lab.compare_runs(&refs, &["--min-pairs", "2"]);
    assert_eq!(code, Some(1), "{text}");
    // Not interleaved: every A run before every B run.
    let late: Vec<Json> = jitter.iter().enumerate()
        .flat_map(|(i, &(ja, jb))| [lab.run("a", 110, "", i + 1, ja), lab.run("b", 110, "pin", i + 4, jb)]).collect();
    let refs: Vec<&Json> = late.iter().collect();
    let (code, text, json) = lab.compare_runs(&refs, &[]);
    no_verdict(code, &text, &json, "not interleaved");
}

#[test]
fn segment_medians_are_labelled_frame_line_medians() {
    // Finding 4: the segments' medians are of the frame lines, not of the seconds.
    let lab = Lab::new();
    let (text, json) = lab.compare(&lab.report("a", 0, ""), &lab.report("b", 0, "outside"), &[], false);
    assert!(text.contains("segments' frame-line medians (unscored: diagnostic only, never a winner):"), "{text}");
    assert!(!text.contains("per-second"), "{text}");
    let Some(Json::Arr(segments)) = json.get("segments") else { panic!("{text}") };
    assert!(segments[0].get("scope").and_then(Json::str).unwrap().starts_with("segments' frame-line medians"), "{text}");
}

/// Runs played in the order `pattern` gives (`A B B A ...`, run k at k * 1000
/// s), given as a1 b1 a2 b2 ... (the i-th A with the i-th B); B builds `b`
/// with the pin variant, and each pair's jitter varies a little.
fn played(lab: &Lab, pattern: &str) -> Vec<Json> {
    let jitter = [(0, 1), (1, 2), (2, 0)];
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for (k, side) in pattern.chars().filter(|c| !c.is_whitespace()).enumerate() {
        match side {
            'A' => { let j = jitter[a.len() % 3].0; a.push(lab.run("a", 110, "", k + 1, j)); }
            'B' => { let j = jitter[b.len() % 3].1; b.push(lab.run("b", 110, "pin", k + 1, j)); }
            _ => unreachable!(),
        }
    }
    assert_eq!(a.len(), b.len());
    a.into_iter().zip(b).flat_map(|(a, b)| [a, b]).collect()
}

#[test]
fn balanced_interleavings_decide_and_blocks_of_one_side_do_not() {
    // Round three: the lab's balanced batches (A B B A A B B A ...) form, in
    // play clock order, blocks of two with one A and one B each; pair k is block k.
    let lab = Lab::new();
    for pattern in ["A B B A A B B A A B B A", "A B A B A B", "A B B A A B", "B A A B B A"] {
        let runs = played(&lab, pattern);
        let refs: Vec<&Json> = runs.iter().collect();
        let (code, text, json) = lab.compare_runs(&refs, &[]);
        assert_eq!(code, Some(0), "{pattern}: {text}");
        assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{pattern}: {text}");
        assert_eq!(json.at(&["verdict", "rule", "pairing"]).and_then(Json::str), Some("play clock blocks"), "{text}");
        assert!(text.contains("pairs (blocks of two in play clock order): 1 "), "{text}");
        assert!(text.contains("day of the runs (UTC+00:00): 2030-03-17\n"), "{text}");
    }
    // A B B A: the second block plays b2 before a2.
    let runs = played(&lab, "A B B A A B");
    let refs: Vec<&Json> = runs.iter().collect();
    let (_, text, _) = lab.compare_runs(&refs, &[]);
    assert!(text.contains("pairs (blocks of two in play clock order): 1 a1 b1, 2 b2 a2, 3 a3 b3\n"), "{text}");
    // A block of two runs of one side: no verdict, the numbers still printed.
    for pattern in ["A A B B A A B B", "A A B B A B", "A B A A B B", "A A A B B B"] {
        let runs = played(&lab, pattern);
        let refs: Vec<&Json> = runs.iter().collect();
        let (code, text, json) = lab.compare_runs(&refs, &[]);
        no_verdict(code, &text, &json, "not interleaved");
        assert_eq!(json.at(&["verdict", "rule", "pairing"]).and_then(Json::str), Some("as given (no play clock blocks)"), "{text}");
    }
}

// In argument order, pair two played B first. Move the markers 400 ms
// against the CSV timer to get 59 candidates instead of 60.
fn phase_batch(lab: &Lab, a: &str, b: &str) -> Vec<Json> {
    [(1, 2), (4, 3), (5, 6)].into_iter().enumerate().flat_map(|(i, (ka, kb))| [
        lab.run("a", 0, a, ka, i),
        lab.run("b", 0, b, kb, (i + 1) % 3),
    ]).collect()
}

#[test]
fn common_rows_decide_independently_of_the_longer_side() {
    let lab = Lab::new();
    let mut scores = Vec::new();
    for (a, b) in [("", "pin-short-phase"), ("short-phase", "pin")] {
        let runs = phase_batch(&lab, a, b);
        let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
        assert_eq!(code, Some(0), "{text}");
        assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
        assert!(!text.contains("no verdict"), "{text}");
        assert_eq!(json.get("common_rows"), Some(&Json::parse("[56]").unwrap()));
        // In 56 seconds A has 2750, 2751, 2752 frames, B has 5451,
        // 5452, 5450. Round before subtracting (including 2751/56).
        let Some(Json::Arr(stats)) = json.get("interior") else { panic!("{text}") };
        assert_eq!(stats.len(), 2);
        for (metric, expected) in stats.iter().zip([48.23 + 48.23 + 48.18, -30. - 29.98 - 29.96]) {
            let mean = metric.get("mean_difference").and_then(Json::num).unwrap();
            assert!((mean - expected / 3.).abs() < 1e-10, "{text}");
        }
        scores.push(stats.clone());
    }
    assert_eq!(scores[0], scores[1]);
}

#[test]
fn one_short_run_sets_the_count_for_every_pair() {
    let lab = Lab::new();
    let mut runs = phase_batch(&lab, "", "pin");
    runs[3] = lab.run("b", 0, "pin-short-phase", 3, 2);
    let compare = |runs: &[Json]| lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    let (code, text, json) = compare(&runs);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
    // An extreme row in a different pair must also be trimmed.
    runs[0] = lab.run("a", 0, "extra-end", 1, 0);
    assert_eq!(compare(&runs).2.get("interior"), json.get("interior"));
    let summary = runs[0].pretty();
    for damaged in [summary.replace("interior_us", "missing"), summary.replacen("20000 20000", "1 2", 1)] {
        assert_ne!(damaged, summary);
        runs[0] = Json::parse(&damaged).unwrap();
        let (code, text, json) = compare(&runs);
        no_verdict(code, &text, &json, "invalid common row evidence");
    }
}

#[test]
fn mixed_counts_do_not_rescue_zero_spread() {
    let lab = Lab::new();
    let runs: Vec<_> = (0..3).flat_map(|i| [
        lab.run("a", 0, "extra-start", 2 * i, 0),
        lab.run("b", 0, "pin-short-phase", 2 * i + 1, 1),
    ]).collect();
    let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    no_verdict(code, &text, &json, "no spread");
}

#[test]
fn extreme_extra_at_either_edge_cannot_flip_or_create_a_verdict() {
    let lab = Lab::new();
    for (b, winner) in [("pin-short-phase", Some("B")), ("short-phase", None)] {
        let mut scores = Vec::new();
        for a in ["", "extra-start", "extra-end"] {
            let runs = phase_batch(&lab, a, b);
            let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
            assert_eq!(code, Some(0), "{text}");
            assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), winner, "{text}");
            scores.push(json.get("interior").unwrap().clone());
        }
        assert!(scores.windows(2).all(|p| p[0] == p[1]));
    }
}

#[test]
fn two_rows_apart_still_refuses_a_balanced_batch() {
    let lab = Lab::new();
    let runs = phase_batch(&lab, "stall-three", "pin");
    let (code, text, _) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("different scored intervals") && !text.contains("screen favors"));
}

#[test]
fn final_present_prefix_is_incomplete() {
    for msg in ["swap chain: Present did not plai", "swap chain: P", "swap chain:", "swap chain: Present did"] {
        rejects_damage(&format!("final-{msg}"));
    }
}

#[test]
fn complete_ordinary_final_line_needs_no_newline() {
    let lab = Lab::new();
    for msg in ["swap chain: not resized", "swap chain: presenting to a window", "ordinary message"] {
        let run = lab.report("b", 0, &format!("final-{msg}"));
        assert_eq!(run.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])), "{msg}");
    }
}

#[test]
fn runs_of_more_than_one_day_are_not_pooled() {
    // At UTC+05:45 the first run (18:03:20 UTC, 23:48:20 there) is on one
    // day and the others (from 00:05:00) the next: no verdict without
    // --allow-multi-day.
    let lab = Lab::new();
    let runs = played(&lab, "A B B A A B");
    let refs: Vec<&Json> = runs.iter().collect();
    let (code, text, json) = lab.compare_runs(&refs, &["--utc-offset", "+05:45"]);
    no_verdict(code, &text, &json, "more than one day (2030-03-17, 2030-03-18, UTC+05:45)");
    assert!(text.contains("days of the runs (UTC+05:45): 2030-03-17, 2030-03-18\n"), "{text}");
    assert!(text.contains("every run from one calendar day (UTC+05:45)"), "{text}");
    let (code, text, json) = lab.compare_runs(&refs, &["--utc-offset", "+05:45", "--allow-multi-day"]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
    assert_eq!(json.at(&["verdict", "rule", "allow_multi_day"]), Some(&Json::Bool(true)), "{text}");
    let Some(Json::Arr(days)) = json.at(&["verdict", "rule", "days"]) else { panic!("{text}") };
    assert_eq!(days.len(), 2, "{text}");
    // One day in UTC: decided.
    let (code, text, json) = lab.compare_runs(&refs, &[]);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
    // A bad zone is an error.
    for bad in ["6", "+6:00", "+15:00", "+06:60", "06:00"] {
        let (code, text, _) = lab.compare_runs(&refs, &["--utc-offset", bad]);
        assert_eq!(code, Some(1), "{bad}: {text}");
    }
}

#[test]
fn identical_reported_deltas_at_different_baselines() {
    let lab = Lab::new();
    let runs: Vec<_> = [1, 2, 2, 3, 4, 5].into_iter().enumerate()
        .map(|(i, j)| lab.run(if i % 2 == 0 { "a" } else { "b" }, 0, "", i, j)).collect();
    let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    no_verdict(code, &text, &json, "no spread");
    let Some(Json::Arr(board)) = json.get("board") else { panic!() };
    for m in board.iter().filter(|m| matches!(m.get("name").and_then(Json::str), Some("average fps" | "p99 frame ms"))) {
        assert_eq!(m.get("standard_error").and_then(Json::num), Some(0.));
    }
}

fn excess_at(edge: &str) {
    let lab = Lab::new();
    let runs: Vec<_> = [580, 700, 820].into_iter().enumerate().flat_map(|(i, extra)| [
        lab.run("a", 0, edge, i * 2, extra), lab.run("b", 0, edge, i * 2 + 1, 0)
    ]).collect();
    let (code, text, _) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("exceeds segment"), "{text}");
}

#[test]
fn excess_at_start() { excess_at("edge-start"); }
#[test]
fn excess_at_end() { excess_at("edge-end"); }

#[test]
fn changing_frames_at_either_edge_leaves_interior_identical() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    for variant in ["guard-start", "guard-end"] {
        let b = lab.report("b", 0, variant);
        assert_ne!(a.at(&["board", "figures"]), b.at(&["board", "figures"]));
        assert!(a.at(&["board", "interior"]).is_some());
        assert_eq!(a.at(&["board", "interior"]), b.at(&["board", "interior"]));
        let controls = played(&lab, "ABABAB");
        let mut shifted = controls.clone();
        for i in [0, 2, 4] {
            shifted[i] = lab.run("a", 110, variant, i + 1, i / 2);
        }
        let (_, _, before) = lab.compare_runs(&controls.iter().collect::<Vec<_>>(), &[]);
        let (_, _, after) = lab.compare_runs(&shifted.iter().collect::<Vec<_>>(), &[]);
        assert_eq!(before.at(&["verdict", "winner"]).and_then(Json::str), Some("B"));
        assert_eq!(before.get("interior"), after.get("interior"));
        assert_eq!(before.get("verdict"), after.get("verdict"));
    }
}

fn rejects_damage(variant: &str) {
    let lab = Lab::new();
    let b = lab.report("b", 0, variant);
    assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"), "{variant}");
    lab.compare(&lab.report("a", 0, ""), &b, &[], true);
}
#[test]
fn damaged_ansi_warning() { rejects_damage("ansi-warning"); }
#[test]
fn damaged_gate_is_not_engine() { rejects_damage("bad-target"); }
#[test]
fn strict_exit() { rejects_damage("bad-exit"); }
#[test]
fn strict_device() { rejects_damage("bad-device"); }
#[test]
fn device_must_precede_play() { rejects_damage("equal-device"); }
#[test]
fn malformed_warning() { rejects_damage("broken-warning"); }
#[test]
fn nonfinite_optional_csv() { rejects_damage("csv-inf"); }

#[test]
fn duplicate_cannot_move_a_microsecond() {
    let lab = Lab::new();
    let mut runs = played(&lab, "BAABAB");
    let start = runs[0].at(&["gameplay", "start"]).unwrap().str().unwrap();
    let copy = runs[0].pretty().replacen(start, &start.replace(".000Z", ".000001Z"), 1);
    runs[2] = Json::parse(&copy).unwrap();
    let (code, text, _) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(code, Some(2), "{text}");
}

#[test]
fn before_midnight_is_not_tomorrow() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "midnight");
    assert!(a.at(&["gameplay","start"]).unwrap().str().unwrap().ends_with("23:59:59.999600Z"));
    let mut runs = vec![a];
    for i in 1..6 {
        runs.push(lab.run(if i % 2 == 0 { "a" } else { "b" }, 0, "tomorrow", i, i));
    }
    let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    no_verdict(code, &text, &json, "more than one day (2030-03-17, 2030-03-18");
}

#[test]
fn path_between_real_settings_cannot_hide_a_difference() {
    let lab = Lab::new();
    let mut runs = played(&lab, "ABABAB");
    runs.swap(0, 2);
    for (i, value) in [(2, "C:/tmp"), (4, "xess")] {
        runs[i] = Json::parse(&runs[i].pretty().replace("fsr", value)).unwrap();
    }
    let (code, text, _) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &["--other-pc"]);
    assert_eq!(code, Some(2), "{text}");
}

#[test]
fn sha_case_is_not_a_change() {
    let lab = Lab::new();
    let mut runs = played(&lab, "ABABAB");
    for b in runs.iter_mut().skip(1).step_by(2) {
        *b = Json::parse(&b.pretty().replace(&"b".repeat(64), &"A".repeat(64))).unwrap();
    }
    let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    no_verdict(code, &text, &json, "A/A");
}

#[test]
fn missing_or_malformed_build_cannot_win() {
    let lab = Lab::new();
    let b = lab.report("b", 0, "pin").pretty();
    for bad in ["", "abc", &"g".repeat(64)] {
        lab.compare(&lab.report("a", 0, ""), &Json::parse(&b.replace(&"b".repeat(64), bad)).unwrap(), &[], true);
    }
}

#[test]
fn numeric_overflow_anywhere_refuses_even_in_wrapper() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let s = a.pretty();
    let score = a.at(&["board","figures","fps","average"]).unwrap().pretty();
    fs::write(lab.0.join("a"), &s).unwrap();
    for bad in [s.replace(score.trim(), "1e999"), clean(&a).pretty().replacen('{', "{\"unread\":[-1e999],", 1)] {
        fs::write(lab.0.join("b"), bad).unwrap();
        let out = Command::new(BIN).current_dir(&lab.0).args(["compare","a","b"]).output().unwrap();
        assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}

#[test]
fn thirty_two_pairs_use_df_thirty_one() {
    let t = 0.4 * 31_f64.sqrt() / 1.1;
    let cutoff = vicity_gate::compare::t95(31);
    assert!(t < cutoff && (cutoff - 2.039513).abs() < 0.00001);
}

#[test]
fn damaged_completeness_markers_and_truncated_warnings() {
    for variant in ["bad-date", "bad-level", "bad-ansi", "bad-play"] {
        rejects_damage(variant);
    }
}

#[test]
fn too_many_pairs_refuse_and_near_duplicate_clocks_do_not_decide() {
    let lab = Lab::new();
    let runs = played(&lab, "BAABAB");
    let (code, text, _) = lab.compare_runs(&[&runs[0]; 66], &[]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("at most 32 pairs"));
    let mut copies = runs.clone();
    let start = runs[0].at(&["gameplay", "start"]).unwrap().str().unwrap();
    copies[2] = Json::parse(&runs[0].pretty().replace(start, &start.replace(".000Z", ".000001Z"))).unwrap();
    let (code, text, json) = lab.compare_runs(&copies.iter().collect::<Vec<_>>(), &[]);
    no_verdict(code, &text, &json, "overlapping play clocks");
}

#[test]
fn missing_and_nonfinite_headlines_refuse() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let s = a.pretty();
    fs::write(lab.0.join("a"), &s).unwrap();
    for key in ["average", "p99"] {
        for token in ["null", "\"\"", "NaN", "inf", "1e999", "-1e999"] {
            let mut changed = 0;
            let bad: String = s.lines().map(|line| {
                if line.trim_start().starts_with(&format!("\"{key}\": ")) {
                    changed += 1;
                    format!("\"{key}\": {token}{}", if line.ends_with(',') { "," } else { "" })
                } else { line.into() }
            }).collect();
            assert!(changed >= 2);
            fs::write(lab.0.join("b"), bad).unwrap();
            let out = Command::new(BIN).current_dir(&lab.0).args(["compare", "a", "b"]).output().unwrap();
            assert!(!out.status.success(), "{key} {token}");
        }
    }
}

// ---- Cold shader cache (g23 review of #138, L2 and N3) ----

/// vicity-shader emit/sites.rs `note()` as a cold cache prints it: one line
/// per listed program, with no time.
fn rt_host(hash: u64, n: usize, counted: bool) -> String {
    let mode = if counted { "in place of the walks (with candidate bodies; counted)" } else { "in place of the walks" };
    format!("RT-HOST {hash:016x}: {n} sites as host ray queries, {mode}\n")
}

fn cold_notes() -> Vec<u8> {
    [(0x0123_4567_89ab_cdef, 2, false), (0xffff_ffff_ffff_ffff, 1, true), (0, 12, false), (0x00a0_0000_0000_0001, 0, false)]
        .into_iter().map(|(h, n, c)| rt_host(h, n, c)).collect::<String>().into_bytes()
}

const UNREADABLE: &str = "incomplete log: unreadable bytes, malformed line or non-finite value";

fn problems(j: &Json) -> String {
    j.at(&["board", "eligibility", "problems"]).unwrap().pretty()
}

#[test]
fn whole_translator_notes_keep_a_log_complete() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let control = lab.report("b", 0, "");
    for (mid, tail) in [(cold_notes(), Vec::new()), (Vec::new(), cold_notes()), (cold_notes(), cold_notes()),
                        (rt_host(7, 3, true).into_bytes(), Vec::new())] {
        let b = lab.report_with("", &mid, &tail);
        assert_eq!(b.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])), "{}", problems(&b));
        assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("row"));
        assert_eq!(b.at(&["board", "figures"]), control.at(&["board", "figures"]));
        assert_eq!(b.at(&["board", "interior"]), control.at(&["board", "interior"]));
        lab.compare(&a, &b, &[], false);
    }
}

#[test]
fn cut_damaged_or_joined_translator_notes_still_refuse() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let good = rt_host(0x0123_4567_89ab_cdef, 3, false);
    let counted = rt_host(0x0123_4567_89ab_cdef, 3, true);
    let line = good.trim_end();
    let stamp = format_time(1_900_000_001.5);
    let mut mid: Vec<(String, Vec<u8>)> = vec![
        ("cut".into(), format!("{}\n", &line[..line.len() - 3]).into_bytes()),
        ("cut counted".into(), format!("{}\n", &counted.trim_end()[..counted.len() - 10]).into_bytes()),
        ("upper-case hash".into(), good.replace("abcdef", "ABCDEF").into_bytes()),
        ("short hash".into(), good.replacen("0123", "123", 1).into_bytes()),
        ("leading zero".into(), good.replace(": 3 ", ": 03 ").into_bytes()),
        ("CR LF".into(), format!("{line}\r\n").into_bytes()),
        ("trailing space".into(), format!("{line} \n").into_bytes()),
        ("leading space".into(), format!(" {good}").into_bytes()),
        ("byte-order mark".into(), format!("\u{feff}{good}").into_bytes()),
        ("two joined".into(), format!("{line}{good}").into_bytes()),
        ("joined to an engine line".into(), format!("{line}{stamp}  INFO vicity_gpu::host: harmless\n").into_bytes()),
        ("walks kept".into(), b"RT-HOST 0123456789abcdef: translated with its walks: a wave64 program (the sites are read for wave32)\n".to_vec()),
        ("walks kept, fixed text".into(), b"RT-HOST 0123456789abcdef: translated with its walks: a per-lane resource loop proven on the program is not proven with the queries\n".to_vec()),
        ("other stderr".into(), b"placement changed 3 of 400 modules\n".to_vec()),
    ];
    let mut damaged = good.clone().into_bytes();
    damaged[30] = 0xff;
    mid.push(("damaged byte".into(), damaged));
    for (what, bytes) in &mid {
        for (m, t) in [(&bytes[..], &[][..]), (&cold_notes()[..], &bytes[..])] {
            let b = lab.report_with("", m, t);
            assert!(problems(&b).contains(UNREADABLE), "{what}: {}", problems(&b));
            let (text, _) = lab.compare(&a, &b, &[], true);
            assert!(text.contains(UNREADABLE), "{what}: {text}");
        }
    }
    // The last line of the log without its LF, whole or not: it may be cut.
    for tail in [line, counted.trim_end(), &counted.trim_end()[..line.len()]] {
        let b = lab.report_with("", &cold_notes(), tail.as_bytes());
        assert!(problems(&b).contains(UNREADABLE), "{tail}: {}", problems(&b));
        lab.compare(&a, &b, &[], true);
    }
}

#[test]
fn translator_notes_hide_no_present_warning() {
    let lab = Lab::new();
    let notes = cold_notes();
    for (variant, problem) in [
        ("present-untimed", "Present did not plainly succeed"),
        ("present-130", "Present did not plainly succeed"),
        ("garbled", UNREADABLE),
        ("broken-warning", UNREADABLE),
        ("ansi-warning", UNREADABLE),
        ("final-swap chain: Present did not plai", UNREADABLE),
        ("final-swap chain: P", UNREADABLE),
        ("final-swap chain:", UNREADABLE),
        ("final-swap chain: Present did", UNREADABLE),
    ] {
        let b = lab.report_with(variant, &notes, b"");
        assert!(problems(&b).contains(problem), "{variant}: {}", problems(&b));
        assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"), "{variant}");
    }
    // A note joined to the warning, cut or whole, with or without its time.
    let note = rt_host(1, 3, false);
    let note = note.trim_end();
    let stamp = format_time(1_900_000_001.5);
    for (joined, problem) in [
        (format!("{note}WARN vicity_gpu::host: swap chain: Present did not pl\n"), UNREADABLE),
        (format!("{note}{stamp}  WARN vicity_gpu::host: swap chain: Present did not pl\n"), UNREADABLE),
        (format!("{note}WARN vicity_gpu::host: swap chain: Present did not plainly succeed\n"), "Present did not plainly succeed"),
        (format!("{note}{stamp}  WARN vicity_gpu::host: swap chain: Present did not plainly succeed (said once per result)\n"),
         "Present did not plainly succeed"),
    ] {
        let b = lab.report_with("", joined.as_bytes(), b"");
        assert!(problems(&b).contains(problem), "{joined}: {}", problems(&b));
    }
    // Complete ordinary final lines still need no LF.
    for msg in ["swap chain: not resized", "ordinary message"] {
        let b = lab.report_with(&format!("final-{msg}"), &notes, b"");
        assert_eq!(b.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])), "{msg}");
    }
}

#[test]
fn known_limit_a_cut_warning_joined_to_a_whole_line_is_not_seen() {
    // Review L1 of #138, unchanged here: a host WARN cut in the middle of the
    // log, with the next timestamped line joined to it and no damaged byte.
    // Its message is no prefix of the warning and holds none of its words, so
    // nothing refuses it. Bytes would have to be lost from inside the file
    // with writing going on after them; the cut at the end is refused
    // (final_present_prefix_is_incomplete). If this starts to refuse, the
    // limit is gone: change this test and SUITES.md.
    let lab = Lab::new();
    let joined = format!("{}  WARN vicity_gpu::host: swap chain: Present did not pl{}  INFO vicity_gpu::host: harmless\n",
        format_time(1_900_000_001.5), format_time(1_900_000_001.6));
    let b = lab.report_with("", joined.as_bytes(), b"");
    assert_eq!(b.at(&["board", "eligibility", "problems"]), Some(&Json::Arr(vec![])), "{}", problems(&b));
}

#[test]
fn extreme_extra_on_the_b_side_cannot_flip_or_create_a_verdict() {
    let lab = Lab::new();
    for (b, winner) in [(["pin", "pin-extra-start", "pin-extra-end"], Some("B")), (["", "extra-start", "extra-end"], None)] {
        let mut scores = Vec::new();
        for b in b {
            let runs = phase_batch(&lab, "short-phase", b);
            let (code, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
            assert_eq!(code, Some(0), "{text}");
            assert_eq!(json.get("common_rows"), Some(&Json::parse("[56]").unwrap()), "{b}: {text}");
            assert_eq!(json.at(&["verdict", "source"]).and_then(Json::str), Some("common interior rows"), "{text}");
            assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), winner, "{b}: {text}");
            scores.push(json.get("interior").unwrap().clone());
        }
        assert!(scores.windows(2).all(|p| p[0] == p[1]));
    }
}

#[test]
fn verdict_source_names_the_rows_scored() {
    let lab = Lab::new();
    let runs = phase_batch(&lab, "", "pin-short-phase");
    let (_, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(json.at(&["verdict", "source"]).and_then(Json::str), Some("common interior rows"), "{text}");
    assert!(text.contains("common kept interior rows per stretch: [56]"), "{text}");
    let runs = phase_batch(&lab, "", "pin");
    let (_, text, json) = lab.compare_runs(&runs.iter().collect::<Vec<_>>(), &[]);
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
    assert_eq!(json.at(&["verdict", "source"]).and_then(Json::str), Some("board.interior"), "{text}");
    assert!(json.get("common_rows").is_none() && !text.contains("common kept interior rows"), "{text}");
}

#[test]
fn mixed_counts_keep_every_batch_refusal() {
    let lab = Lab::new();
    let runs = phase_batch(&lab, "", "pin-short-phase");
    let mixed = |code, text: &str, json: &Json, why| {
        no_verdict(code, text, json, why);
        assert_eq!(json.get("common_rows"), Some(&Json::parse("[56]").unwrap()), "{text}");
        assert_eq!(json.at(&["verdict", "source"]).and_then(Json::str), Some("common interior rows"), "{text}");
    };
    // The same pair given three times.
    let (code, text, json) = lab.compare_runs(&[&runs[0], &runs[1], &runs[0], &runs[1], &runs[0], &runs[1]], &[]);
    mixed(code, &text, &json, "more than once");
    // Two pairs.
    let (code, text, json) = lab.compare_runs(&runs[..4].iter().collect::<Vec<_>>(), &[]);
    mixed(code, &text, &json, "n too small");
    // Every A run before every B run.
    let late: Vec<Json> = (0..3).flat_map(|i| [lab.run("a", 0, "", i + 1, i), lab.run("b", 0, "pin-short-phase", i + 4, (i + 1) % 3)]).collect();
    let (code, text, json) = lab.compare_runs(&late.iter().collect::<Vec<_>>(), &[]);
    mixed(code, &text, &json, "not interleaved");
}
