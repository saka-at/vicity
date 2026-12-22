//! Benchmark history: the reports the Benchmark left on this PC (`report.json`, written by [`crate::bench`]), read
//! back for the window. It only reads: no file is written, moved or deleted, and no game is started.
//!
//! A run is always listed, also when it was rejected, with the reasons its report gives. Only a run the gate would
//! compare is offered for a comparison ([`State::Comparable`]): the launcher found no issue, the report is whole, and
//! the gate's interval evidence (`vicity-eligibility/2`, tools/vicity-gate/src/report.rs) has no problem. What a report
//! does not have stays `None` and is shown blank, never as 0.

use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use vicity_gate::compare::BENCH_SCHEMA;
use vicity_gate::report::PRESENT_RESULTS_CHECKED;

/// The newest reports listed; the window says when there are more.
pub const MAX_REPORTS: usize = 200;
/// A report is under 1 MB; a larger file than this is not one of ours.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const REPORT: &str = "report.json";
/// The name of a report's folder in the install's `logs`, when there is no `%LOCALAPPDATA%` (`bench::report_dir`).
const IN_LOGS: &str = "benchmark-";
const ELIGIBILITY: &str = "vicity-eligibility/2";

/// What may be done with a run's numbers.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Comparable,
    /// The launcher or the gate rejected the run.
    Rejected,
    /// Not rejected, but its interval evidence has a problem: the gate compares it with nothing.
    Unverified,
    /// A report from before the frame intervals were kept: its summary only.
    Summary,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub code: String,
    /// The report's own words, for a code the window does not know.
    pub text: String,
}

/// One pass of a report.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    /// The report's folder name: with `pass`, what [`frames`] is asked for.
    pub report: String,
    pub pass: String,
    pub made: Option<String>,
    pub version: Option<String>,
    pub engine: Option<String>,
    pub cpu: Option<String>,
    pub gpu: Option<String>,
    pub driver: Option<String>,
    /// The scenario's hash: runs of another one measured something else.
    pub scenario: Option<String>,
    pub played_with: Option<String>,
    pub settings: BTreeMap<String, String>,
    pub fps_average: Option<f64>,
    pub low_1pct: Option<f64>,
    pub ms_p99: Option<f64>,
    /// The 1% low and the p99 were made up from each second's percentiles (an older log).
    pub estimated: bool,
    pub state: State,
    pub issues: Vec<Issue>,
    /// The gate's reasons, in its words.
    pub reasons: Vec<String>,
    pub has_frames: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct History {
    /// Newest first.
    pub runs: Vec<Run>,
    /// Reports there are, of which [`MAX_REPORTS`] at most are read.
    pub reports: usize,
    pub shown: usize,
    /// Reports that could not be read.
    pub unreadable: usize,
}

/// The title's frame intervals in one measured segment.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub name: String,
    pub duration_ms: f64,
    pub rows: Vec<Row>,
}

/// About a second of the segment (ms from its start). `us` is None where the report keeps no frames (the first and
/// the last row, and seconds the gate left out): a gap in the chart.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Row {
    pub from: f64,
    pub to: f64,
    pub us: Option<Vec<u32>>,
}

fn text(v: &Value, at: &str) -> Option<String> {
    v.pointer(at)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A figure of the report: a number above 0 (an fps or a frame time of 0 is none).
fn figure(v: &Value, at: &str) -> Option<f64> {
    v.pointer(at)?
        .as_f64()
        .filter(|n| n.is_finite() && *n > 0.0)
}

fn list<'a>(v: &'a Value, at: &str) -> &'a [Value] {
    v.pointer(at)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn words(v: &Value, at: &str) -> Vec<String> {
    list(v, at)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// A report's folders under `dir` (`%LOCALAPPDATA%\vicity\benchmark`, else the install's `logs`), newest first: they
/// are named by the time of the run. A link is not followed.
fn folders(dir: &Path, in_logs: bool) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !in_logs || n.starts_with(IN_LOGS))
        .filter(|n| fs::symlink_metadata(dir.join(n).join(REPORT)).is_ok_and(|m| m.is_file()))
        .collect();
    names.sort_by(|a, b| b.cmp(a));
    names
}

/// The folder the reports are in, from any report's (`bench::report_dir`), and whether it is the install's `logs`.
fn place(any: &Path) -> (PathBuf, bool) {
    let in_logs = any
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(IN_LOGS));
    (
        any.parent().map(Path::to_path_buf).unwrap_or_default(),
        in_logs,
    )
}

fn read(path: &Path) -> Option<Value> {
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    (v.get("schema").and_then(Value::as_str) == Some(BENCH_SCHEMA) && v.get("passes")?.is_array())
        .then_some(v)
}

/// The runs of every report beside `any` (a report's folder, there or not).
pub fn history(any: &Path) -> History {
    let (dir, in_logs) = place(any);
    let names = folders(&dir, in_logs);
    let mut h = History {
        reports: names.len(),
        shown: names.len().min(MAX_REPORTS),
        ..History::default()
    };
    for name in names.iter().take(MAX_REPORTS) {
        match read(&dir.join(name).join(REPORT)) {
            Some(j) => h.runs.extend(runs(name, &j)),
            None => h.unreadable += 1,
        }
    }
    h
}

/// The frame intervals of one pass: of a report [`history`] lists, no other file.
pub fn frames(any: &Path, report: &str, pass: &str) -> Vec<Segment> {
    let (dir, in_logs) = place(any);
    folders(&dir, in_logs)
        .iter()
        .find(|n| *n == report)
        .and_then(|n| read(&dir.join(n).join(REPORT)))
        .and_then(|j| {
            list(&j, "/passes")
                .iter()
                .find(|p| p.get("pass").and_then(Value::as_str) == Some(pass))
                .map(segments)
        })
        .unwrap_or_default()
}

fn runs(name: &str, j: &Value) -> Vec<Run> {
    list(j, "/passes").iter().map(|p| run(name, j, p)).collect()
}

fn run(name: &str, j: &Value, p: &Value) -> Run {
    let has_frames = segments(p)
        .iter()
        .any(|s| s.rows.iter().any(|r| r.us.is_some()));
    // The launcher leaves a stopped run's figures out: the gate's of the part it saw do not stand in for them. They
    // do for a figure an older launcher did not write.
    let given = p.get("result").is_some_and(Value::is_object);
    let of = |ours: &str, gates: &str| {
        figure(p, ours).or_else(|| given.then(|| figure(p, gates)).flatten())
    };
    let mut issues: Vec<Issue> = list(p, "/issues")
        .iter()
        .filter_map(|i| {
            Some(Issue {
                code: text(i, "/code")?,
                text: text(i, "/text").unwrap_or_default(),
            })
        })
        .collect();
    let mut reasons = words(p, "/summary/reasons");
    for r in words(p, "/result/reasons") {
        if !reasons.contains(&r) {
            reasons.push(r);
        }
    }
    reasons.extend(text(p, "/failed"));
    // The gate's own refusals of a report (`compare::Selection::check`), in its words.
    // i18n-ignore-start
    let mut say = |code: &str, words: &str| {
        if !issues.iter().any(|i| i.code == code) {
            issues.push(Issue {
                code: code.into(),
                text: words.into(),
            });
        }
    };
    if j.get("stopped").and_then(Value::as_bool) != Some(false) {
        say("stopped", "Benchmark stopped or completion unverified");
    }
    if j.get("restore_problems").and_then(Value::as_u64) != Some(0) {
        say("restore", "Benchmark restore_problems nonzero or missing");
    }
    let verdicts: Vec<String> = ["/result/verdict", "/summary/verdict"]
        .iter()
        .filter_map(|at| text(p, at))
        .collect();
    let passed = !verdicts.is_empty() && verdicts.iter().all(|v| v == "PASS");
    if issues.is_empty() && (!passed || p.get("comparable").and_then(Value::as_bool) != Some(true))
    {
        issues.push(Issue {
            code: "verdict".into(),
            text: "the run did not pass the gate's checks".into(),
        });
    }
    // i18n-ignore-end
    let evidence = evidence(p);
    let state = if !issues.is_empty() {
        State::Rejected
    } else if !has_frames {
        State::Summary
    } else if evidence.is_empty() {
        State::Comparable
    } else {
        State::Unverified
    };
    if has_frames {
        reasons.extend(evidence);
    }
    let settings = |at: &str| -> BTreeMap<String, String> {
        p.pointer(at)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    };
    let mut recorded = settings("/settings");
    if recorded.is_empty() {
        recorded = settings("/summary/settings");
    }
    Run {
        report: name.to_owned(),
        pass: text(p, "/pass").unwrap_or_default(),
        made: text(j, "/made"),
        version: text(j, "/vicity/version"),
        engine: text(j, "/vicity/engine_sha256"),
        cpu: text(j, "/pc/cpu"),
        gpu: text(j, "/pc/gpu"),
        driver: text(j, "/pc/driver"),
        scenario: text(j, "/scenario/sha256"),
        played_with: text(p, "/played_with"),
        settings: recorded,
        fps_average: of("/result/fps_average", "/summary/board/figures/fps/average"),
        low_1pct: of("/result/low_1pct", "/summary/board/figures/fps/low_1pct"),
        ms_p99: of("/result/ms_p99", "/summary/board/figures/frame_ms/p99"),
        estimated: text(p, "/summary/board/figures/frame_times")
            .is_some_and(|t| t.starts_with("estimated")),
        state,
        issues,
        reasons,
        has_frames,
    }
}

/// Why the gate would not take the run's intervals as proof of what was measured (empty: it would).
fn evidence(p: &Value) -> Vec<String> {
    let Some(proof) = p
        .pointer("/summary/board/eligibility")
        .filter(|v| v.is_object())
    else {
        return Vec::new();
    };
    let mut problems = words(proof, "/problems");
    if problems.is_empty()
        && (text(proof, "/confidence").as_deref() != Some("row")
            || text(proof, "/present_results").as_deref() != Some(PRESENT_RESULTS_CHECKED))
    {
        problems.push("legacy interval evidence".into()); // i18n-ignore: the gate's words
    }
    problems
}

/// The intervals a pass's summary keeps (`interior_us`, a text of microseconds a row; the segment's first and last row
/// are not in it), each row at its place in the segment. A segment whose parts do not fit each other has none.
fn segments(p: &Value) -> Vec<Segment> {
    let Some(proof) = p.pointer("/summary/board/eligibility") else {
        return Vec::new();
    };
    if proof.get("schema").and_then(Value::as_str) != Some(ELIGIBILITY) {
        return Vec::new();
    }
    list(proof, "/segments")
        .iter()
        .filter_map(|s| {
            let duration_ms = figure(s, "/duration_ms")?;
            let kept = list(s, "/interior_us");
            let spans = list(s, "/intervals");
            if kept.is_empty() || kept.len() + 2 != spans.len() {
                return None;
            }
            let mut rows = Vec::with_capacity(spans.len());
            let mut end = f64::MIN;
            for (i, span) in spans.iter().enumerate() {
                let (from, to) = (span.get(0)?.as_f64()?, span.get(1)?.as_f64()?);
                if from >= to || from < end {
                    return None;
                }
                end = to;
                let us = i
                    .checked_sub(1)
                    .and_then(|k| kept.get(k))
                    .and_then(Value::as_str)
                    .and_then(|t| {
                        t.split_ascii_whitespace()
                            .map(|n| n.parse::<u32>().ok())
                            .collect::<Option<Vec<_>>>()
                    })
                    .filter(|us| !us.is_empty());
                rows.push(Row { from, to, us });
            }
            Some(Segment {
                name: text(s, "/name").unwrap_or_default(),
                duration_ms,
                rows,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VALID: &str = include_str!("../fixtures/bench-history/valid.json");
    const FLYOVER: &str = include_str!("../fixtures/bench-history/rejected-low-flyover.json");
    const WA01: &str = include_str!("../fixtures/bench-history/valid-wa01-no-samples.json");
    const OLDER: &str = include_str!("../fixtures/bench-history/older-summary-only.json");
    /// What the window gets for the four (its own tests read it: tools/history.test.mjs).
    const READ: &str = include_str!("../fixtures/bench-history/read.json");

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir(tag: &str, reports: &[(&str, &str)]) -> Dir {
        let d = std::env::temp_dir().join(format!("vicity-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        for (name, text) in reports {
            fs::create_dir_all(d.join(name)).unwrap();
            fs::write(d.join(name).join(REPORT), text).unwrap();
        }
        Dir(d)
    }

    fn four(tag: &str) -> Dir {
        dir(
            tag,
            &[
                ("20261218-120000", OLDER),
                ("20261220-000200", VALID),
                ("20261221-031041", FLYOVER),
                ("20261222-013753", WA01),
            ],
        )
    }

    fn one(j: &Value) -> Run {
        runs("x", j).remove(0)
    }

    fn valid() -> Value {
        serde_json::from_str(VALID).unwrap()
    }

    #[test]
    fn the_fixtures_read_as_the_window_gets_them() {
        let d = four("read");
        let any = d.0.join("x");
        let h = history(&any);
        let f: Vec<_> = h
            .runs
            .iter()
            .map(|r| frames(&any, &r.report, &r.pass))
            .collect();
        let got = json!({ "history": h, "frames": f });
        assert!(
            got == serde_json::from_str::<Value>(READ).unwrap(),
            "fixtures/bench-history/read.json is not what the reader gives:\n{got}"
        );
    }

    #[test]
    fn a_valid_run_is_comparable_and_its_left_out_seconds_are_gaps() {
        let r = one(&valid());
        assert_eq!(r.state, State::Comparable);
        assert!(r.has_frames && r.issues.is_empty() && r.reasons.is_empty());
        assert_eq!(
            (r.fps_average, r.low_1pct, r.ms_p99),
            (Some(32.1), Some(28.9), Some(34.6))
        );
        let s = segments(&valid()["passes"][0]).remove(0);
        let gaps: Vec<usize> = (0..s.rows.len())
            .filter(|i| s.rows[*i].us.is_none())
            .collect();
        // The guard at each end, and the loading second in the middle with the one after it.
        assert_eq!(gaps.len(), 4);
        assert_eq!((gaps[0], gaps[3]), (0, s.rows.len() - 1));
        assert_eq!(gaps[2], gaps[1] + 1);
        // Every row's frames fill its time.
        for r in &s.rows {
            if let Some(us) = &r.us {
                let ms = us.iter().sum::<u32>() as f64 / 1000.0;
                assert!((ms - (r.to - r.from)).abs() <= 2.0);
            }
        }
    }

    #[test]
    fn the_rejected_low_flyover_stays_with_its_reason_and_frames() {
        let r = one(&serde_json::from_str(FLYOVER).unwrap());
        assert_eq!(r.state, State::Rejected);
        assert_eq!(r.reasons[0], "RT stream budget exceeded");
        assert!(r.reasons.iter().any(|x| x.contains("unreadable bytes")));
        assert!(r.has_frames);
        assert_eq!(
            (r.fps_average, r.low_1pct, r.ms_p99),
            (Some(28.2), Some(25.3), Some(39.5))
        );
        assert_eq!(r.settings["VICITY_RESOLUTION"], "2560x1440");
    }

    #[test]
    fn a_report_without_frames_is_its_summary_only() {
        for (text, avg) in [(WA01, 35.1), (OLDER, 29.8)] {
            let j: Value = serde_json::from_str(text).unwrap();
            let r = one(&j);
            assert_eq!(r.state, State::Summary);
            assert!(!r.has_frames && segments(&j["passes"][0]).is_empty());
            assert_eq!(r.fps_average, Some(avg));
        }
        let r = one(&serde_json::from_str(OLDER).unwrap());
        // A figure only the gate's summary has; what neither has stays blank.
        assert_eq!(r.ms_p99, Some(37.3));
        assert_eq!((&r.made, &r.version, &r.played_with), (&None, &None, &None));
        assert!(r.settings.is_empty());
    }

    #[test]
    fn anything_the_gate_refuses_is_never_comparable() {
        let change = |f: &dyn Fn(&mut Value)| {
            let mut j = valid();
            f(&mut j);
            one(&j)
        };
        for (at, to) in [
            ("/stopped", json!(true)),
            ("/stopped", Value::Null),
            ("/restore_problems", json!(1)),
            ("/restore_problems", Value::Null),
            ("/passes/0/comparable", json!(false)),
            ("/passes/0/comparable", Value::Null),
            (
                "/passes/0/issues",
                json!([{"code": "shaders", "text": "x"}]),
            ),
            ("/passes/0/result/verdict", json!("FAIL")),
            ("/passes/0/summary/verdict", json!("FAIL")),
        ] {
            let r = change(&|j| *j.pointer_mut(at).unwrap() = to.clone());
            assert_eq!(r.state, State::Rejected, "{at} {to}");
            assert!(!r.issues.is_empty(), "{at} {to}");
        }
        for (at, to) in [
            ("problems", json!(["gap or overlap"])),
            ("present_results", Value::Null),
            ("confidence", json!("unverified")),
        ] {
            let r = change(&|j| j["passes"][0]["summary"]["board"]["eligibility"][at] = to.clone());
            assert_eq!(r.state, State::Unverified, "{at}");
            assert!(!r.reasons.is_empty());
        }
    }

    #[test]
    fn a_stopped_run_shows_no_figures_and_damaged_frames_are_gaps() {
        let mut j = valid();
        j["passes"][0]["result"] = Value::Null;
        let r = one(&j);
        assert_eq!((r.fps_average, r.low_1pct, r.ms_p99), (None, None, None));

        let mut j = valid();
        let seg = "/passes/0/summary/board/eligibility/segments/0";
        *j.pointer_mut(&format!("{seg}/interior_us/3")).unwrap() = json!("31000 x 32000");
        let s = segments(&j["passes"][0]).remove(0);
        assert!(s.rows[4].us.is_none() && s.rows[5].us.is_some());
        // Rows that do not fit the frames, or run backwards: no chart rather than a wrong one.
        j.pointer_mut(&format!("{seg}/intervals"))
            .and_then(Value::as_array_mut)
            .unwrap()
            .pop();
        assert!(segments(&j["passes"][0]).is_empty());
        assert_eq!(one(&j).state, State::Summary);
    }

    #[test]
    fn only_reports_are_read_and_nothing_is_written() {
        let d = four("only");
        fs::create_dir_all(d.0.join("empty")).unwrap();
        for (name, text) in [
            ("20261223-000000", "{"),
            ("20261223-000001", "{\"schema\": \"other/1\", \"passes\": []}"),
        ] {
            fs::create_dir_all(d.0.join(name)).unwrap();
            fs::write(d.0.join(name).join(REPORT), text).unwrap();
        }
        let all = |p: &Path| {
            let mut v: Vec<_> = fs::read_dir(p)
                .unwrap()
                .flatten()
                .map(|e| {
                    let f = e.path().join(REPORT);
                    (
                        e.path(),
                        fs::metadata(&f).and_then(|m| m.modified()).ok(),
                        fs::read(&f).ok(),
                    )
                })
                .collect();
            v.sort();
            v
        };
        let before = all(&d.0);
        let any = d.0.join("x");
        let h = history(&any);
        assert_eq!((h.reports, h.shown, h.unreadable), (6, 6, 2));
        let names: Vec<&str> = h.runs.iter().map(|r| r.report.as_str()).collect();
        assert_eq!(
            names,
            [
                "20261222-013753",
                "20261221-031041",
                "20261220-000200",
                "20261218-120000"
            ]
        );
        assert_eq!(frames(&any, "20261220-000200", "standard").len(), 1);
        assert!(frames(&any, "20261220-000200", "yours").is_empty());
        for report in ["../x", "..", "", "nope"] {
            assert!(frames(&any, report, "standard").is_empty());
        }
        assert_eq!(all(&d.0), before);
        assert!(history(&d.0.join("none").join("x")).runs.is_empty());
    }

    #[test]
    fn the_installs_logs_hold_other_folders_too() {
        let d = dir("logs", &[("benchmark-1", VALID), ("other", VALID)]);
        let h = history(&d.0.join("benchmark-x"));
        assert_eq!((h.reports, h.runs.len()), (1, 1));
        assert_eq!(h.runs[0].report, "benchmark-1");
    }

    /// The Benchmark's own writer, read back: the names of the fields are the same in both.
    #[cfg(windows)]
    #[test]
    fn a_report_the_benchmark_writes_reads_back() {
        use crate::bench;
        let rep = bench::Report {
            passes: vec![bench::PassReport {
                pass: bench::Pass::Standard,
                comparable: true,
                issues: vec![],
                attempts: 1,
                played_with: "High end".into(),
                settings: vec![("Resolution".into(), "1080p".into())],
                figures: Some(bench::Figures {
                    verdict: "PASS".into(),
                    fps_average: 32.1,
                    low_1pct: 28.9,
                    ms_p99: 34.6,
                    ..bench::Figures::default()
                }),
                failed: None,
                failed_english: None,
                summary: Some(valid()["passes"][0]["summary"].clone()),
            }],
            pc: bench::Pc {
                gpu: "AMD Radeon RX 9070 XT".into(),
                ..bench::Pc::default()
            },
            version: "2026.12.12.1".into(),
            stopped: false,
            restore_problems: vec![],
            not_written: None,
            text: String::new(),
            dir: String::new(),
        };
        let sc = bench::scenario().unwrap();
        let mut j = bench::report_json(&rep, &sc, 1_797_724_800.0, "abc", "def");
        let r = one(&j);
        assert_eq!(r.state, State::Comparable, "{:?} {:?}", r.issues, r.reasons);
        assert_eq!(r.pass, "standard");
        assert_eq!(r.version.as_deref(), Some("2026.12.12.1"));
        assert_eq!(r.engine.as_deref(), Some("abc"));
        assert_eq!(r.gpu.as_deref(), Some("AMD Radeon RX 9070 XT"));
        assert_eq!(r.played_with.as_deref(), Some("High end"));
        assert_eq!(r.settings["Resolution"], "1080p");
        assert!(r.made.is_some() && r.scenario.is_some());
        assert_eq!(
            (r.fps_average, r.low_1pct, r.ms_p99),
            (Some(32.1), Some(28.9), Some(34.6))
        );
        j["passes"][0]["comparable"] = json!(false);
        j["passes"][0]["issues"] = json!([{"code": "short", "text": bench::issue_text("short")}]);
        assert_eq!(one(&j).state, State::Rejected);
    }
}
