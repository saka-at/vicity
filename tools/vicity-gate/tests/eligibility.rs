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
        let fixture = variant.starts_with("fixture");
        let base = if fixture { 1_796_904_324 } else { 1_900_000_000 };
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
        for t in (2..420).step_by(5) {
            if matches!(variant, "frame-hole" | "stall-frame-hole") && t == 122 { continue; }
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
            gate(if variant.starts_with("straddle") { 100.48 } else { 100. + shift }, "segment spin starts");
            let end = match variant {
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
        gate(422., "vicity-engine.exe exited with 0x00000000 (ended normally)");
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
                let (n, ms) = if slow { (25, 40) } else if variant == "pin" { (100, 10) } else { (50, 20) };
                let shift: usize = variant.strip_prefix("move").and_then(|v| v.parse().ok()).unwrap_or_default();
                let offset = |end: usize| match end {
                    // The row ending at 101.49 began at 100.000, 480 ms before the marker.
                    101.. if variant.starts_with("straddle") => 490,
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
            let time = format_time(base as f64 + at.parse::<f64>().unwrap());
            log.push_str(&format!("{time}  WARN vicity_gpu::host: swap chain: Present did not plainly succeed \
                (said once per result) result=0x087a0001 message=\"The window content is not visible.\"\n"));
        }
        if variant == "round" {
            for (at, fraction) in [(100., "000400"), (160., "999800"), (60., "000600"), (420., "000400")] {
                let stamp = format_time(base as f64 + at);
                log = log.replace(&stamp, &stamp.replace("000Z", &format!("{fraction}Z")));
            }
        }
        fs::write(self.0.join("log"), log).unwrap();
        fs::write(self.0.join("perf.csv"), csv).unwrap();
        let out = Command::new(BIN).current_dir(&self.0)
            .args(["report", "log", "--perf", "perf.csv", "--json", "summary.json"]).output().unwrap();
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
            .args(flags).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(if refused { 2 } else { 0 }), "{text} {:?}", String::from_utf8_lossy(&out.stderr));
        let json = Json::parse(&fs::read_to_string(result).unwrap()).unwrap();
        assert_eq!(json.get("refused"), Some(&Json::Bool(refused)), "{text}");
        if refused {
            assert!(!text.contains("is better"), "{text}");
            assert!(text.contains("REFUSED") || text.contains("warning (--force)"));
            assert!(!json.pretty().contains("\"winner\""));
            assert!(json.get("board").is_none() && json.get("fps").is_none());
        }
        (text, json)
    }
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
    for variant in ["1", "999", "round", "window", "repeat"] {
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
    lab.compare(&a, &b, &[], false);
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
fn old_summary_without_scored_us_requires_short_rows() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    let old = |variant| {
        let b = lab.report("b", 0, variant).pretty();
        Json::parse(&b.lines().filter(|line| !line.contains("\"scored_us\"")).collect::<String>()).unwrap()
    };
    lab.compare(&a, &old(""), &[], false);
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
    let (text, win) = lab.compare(&left, &clean(&b), &[], false);
    assert!(text.contains("B is better"));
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
    // relabelled the unscored lines (no winner) and added the scored verdict.
    assert_eq!(text, include_str!("fixtures/compare-06114b1.txt").replace("\r\n", "\n"));
}

fn no_winner_anywhere(text: &str, json: &Json) {
    assert!(!text.contains("is better"), "{text}");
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
    // differ, 50 against 100 fps. Before, compare said "B is better" on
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
    assert!(text.contains("no verdict (no winner: the intervals include zero)"), "{text}");
    // Positive control: changed scored presents decide.
    let (text, json) = lab.compare(&a, &lab.report("b", 0, "pin"), &[], false);
    assert_eq!(json.at(&["verdict", "winner"]).and_then(Json::str), Some("B"), "{text}");
}

#[test]
fn a_present_not_ok_by_the_end_of_scored_time_refuses() {
    let lab = Lab::new();
    let a = lab.report("a", 0, "");
    assert_eq!(a.at(&["board", "eligibility", "present_results"]).and_then(Json::str), Some("checked in the log"));
    // Inside the segment, before it (said once per result, it can hide a
    // repeat inside), and at the end marker itself.
    for at in ["130", "70", "160"] {
        let b = lab.report("b", 0, &format!("present-{at}"));
        assert_eq!(b.at(&["board", "eligibility", "confidence"]).and_then(Json::str), Some("unverified"), "{at}");
        let (text, _) = lab.compare(&a, &b, &[], true);
        assert!(text.contains("interval evidence failed (Present did not plainly succeed by the end of scored time)"), "{at}: {text}");
        // The numbers themselves are not changed, only refused.
        assert_eq!(a.at(&["board", "figures"]), b.at(&["board", "figures"]), "{at}");
    }
    // After the end of scored time: no Present inside it had that result.
    let (text, json) = lab.compare(&a, &lab.report("b", 0, "present-160.5"), &[], false);
    no_winner_anywhere(&text, &json);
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
    // Positive control: a hitch right after a marker on a row's edge is scored.
    let (text, json) = lab.compare(&lab.report("a", 0, ""), &lab.report("b", 0, "first-hitch"), &[], false);
    let Some(Json::Arr(board)) = json.get("board") else { panic!("{text}") };
    let longest = board.iter().find(|m| m.get("name").and_then(Json::str) == Some("longest frame ms")).unwrap();
    assert_eq!(longest.get("mean_difference").and_then(Json::num), Some(440.), "{text}");
    assert_eq!(longest.get("winner").and_then(Json::str), Some("A"), "{text}");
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
