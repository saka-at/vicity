//! Synthetic Step A pair. No game, lab settings, screenshots or measured data.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use vicity_gate::{
    json::Json,
    perf,
    report::{self, format_time},
    suite::Suite,
};

#[path = "../src/suite/sha256.rs"]
mod sha256;

const DEF: &str = include_str!("../../gate/scenarios/suite-v2/routes.json");

#[test]
fn full7_normalized_scenario_pins_and_rehearsal() {
    let raw = include_str!("../../gate/scenarios/suite-v2/full7.scenario");
    let spec = Json::parse(DEF).unwrap();
    for (name, key) in [
        ("s93-v2-full7", "scenario_sha256"),
        ("s93-v2-full7-dry", "dry_sha256"),
    ] {
        let sc = vicity_gate::scenario::parse("full7", &raw.replace("s93-v2-full7", name)).unwrap();
        assert_eq!(sc.name, name);
        assert_eq!(sc.segments.len(), 7);
        assert!(
            sc.segments
                .iter()
                .all(|s| s.world && s.seconds == 30. && s.steps.is_empty())
        );
        assert_eq!(
            sha256::digest(sc.hashed_text().as_bytes()),
            spec.get(key).unwrap().str().unwrap()
        );
    }
}

struct Pair(PathBuf);

impl Drop for Pair {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

impl Pair {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("full7-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("routes.json"), DEF).unwrap();
        let pair = Self(path);
        pair.arm("A", "");
        pair.arm("B", name);
        pair
    }

    fn arm(&self, side: &str, fault: &str) {
        let dir = self.0.join(side);
        fs::create_dir_all(dir.join("frames")).unwrap();
        let epoch = if side == "A" { 1900000000 } else { 1900000500 };
        let time = |s: usize| match (fault, s) {
            ("edge", 50) => format_time((epoch + 49) as f64).replace(".000Z", ".999074Z"),
            ("short", 50) => format_time((epoch + 49) as f64).replace(".000Z", ".900Z"),
            _ => format_time((epoch + s) as f64),
        };
        let definition = Json::parse(DEF).unwrap();
        let sha = sha256::digest(DEF.as_bytes());
        let hash = "a".repeat(64);
        let mut log = String::new();
        let mut line = |t, target: &str, msg: &str| {
            log.push_str(&format!("{}  INFO {target}: {msg}\n", time(t)))
        };
        line(
            1,
            "vicity_gpu::host",
            "host device: selected adapter adapter=AMD Radeon RX 9070 XT vendor=0 vram_mb=123",
        );
        for t in (5..=305).step_by(5) {
            line(
                t,
                "vicity_gpu::host",
                "50 fps, 20 ms/frame (1 ms preparing; 9 ms on the GPU), 3000 draws/frame; dropped per frame: 0 without a host pipeline",
            );
        }
        let mut gate = |t, msg: &str| line(t, "gate.ps1", msg);
        gate(0, "run label=synthetic seconds=210 scenario=s93-v2-full7");
        for k in [
            "vicity_sha256",
            "launcher_sha256",
            "save",
            "lane_sha256",
            "replacement_sha256",
            "title_sha256",
        ] {
            gate(0, &format!("build {k}={hash}"));
        }
        let input = definition.get("scenario_sha256").unwrap().str().unwrap();
        gate(0, &format!("build input=scenario:{input}"));
        gate(0, &format!("build suite_sha256={sha}"));
        gate(0, &format!("setting gate.full7={sha}"));
        gate(0, &format!("setting gate.observer={hash}/{hash}/{hash}"));
        gate(0, &format!("setting gate.replacement_sha256={hash}"));
        for setting in [
            "gate.audited_scene=2560x1440 to 2560x1440",
            "gate.verify_render=native1440",
            "gate.pictures=on",
            "gate.max_background_cpu_percent=12",
            "VICITY_RESOLUTION=2560x1440",
            "VICITY_RENDER_AUDIT=1",
            "VICITY_FRAME_RATE=0",
            "VICITY_UPSCALER=off",
            "game.scaling_mode=1/1",
            "game.rt_dynamic_shadows=on",
            "game.rt_directional_shadows=ultra",
            "game.frame_generation=off",
        ] {
            gate(0, &format!("setting {setting}"));
        }
        gate(10, "play clock starts at 10 s");
        if fault != "no-warmup" {
            gate(55, "build rain_warmup=wet-street");
        }
        let Json::Arr(scenes) = definition.get("scenes").unwrap() else {
            panic!()
        };
        for (i, scene) in scenes.iter().enumerate() {
            let id = scene.get("id").unwrap().str().unwrap();
            let start = 20 + i * 40;
            gate(start - 3, &format!("world step confirmed: {id}"));
            gate(start, &format!("segment {id} starts"));
            gate(start + 30, &format!("segment {id} ends"));
            let pins = [0, 10, 20, 30].map(|s| Json::obj().with("utc", time(start + s)));
            let images = [0, 1].map(|n| {
                let name = format!("frame-{}.png", (start + 10 + n * 10) * 50 + 2);
                fs::write(dir.join("frames").join(&name), b"stub").unwrap();
                Json::obj()
                    .with("name", name)
                    .with("sha256", sha256::digest(b"stub"))
            });
            let wet = id == "wet-street" && fault == "rain";
            let issues = if wet {
                vec![Json::from("rain")]
            } else {
                vec![]
            };
            let card = Json::obj()
                .with("label", id)
                .with("definition_sha256", sha.as_str())
                .with("validated", false)
                .with("status", if wet { "failed" } else { "diagnostic only" })
                .with("issues", issues)
                .with("start", time(start))
                .with("end", time(start + 30))
                .with("pins", pins.to_vec())
                .with("frames", images.to_vec())
                .with("cameraConfirmed", true)
                .with("weatherConfirmed", !wet)
                .with("weatherIdentityConfirmed", true)
                .pretty();
            fs::write(dir.join(format!("s93-{id}.json")), &card).unwrap();
            gate(
                306,
                &format!("build card_{id}={}", sha256::digest(card.as_bytes())),
            );
            if wet {
                gate(306, "build full7_failed=wet-street");
            }
        }
        if fault == "quality" {
            gate(306, "setting gate.measurement_error=wrong quality");
        }
        if fault == "cpu" || fault == "mixed" {
            // Complete, pinned evidence used to allow unaffected scenes through.
            let samples = scenes
                .iter()
                .map(|scene| {
                    let id = scene.get("id").unwrap().str().unwrap();
                    Json::obj()
                        .with("Segment", id)
                        .with("Seconds", 30usize)
                        .with("From", 0usize)
                        .with("Percent", if id == "yard" { 13usize } else { 12usize })
                })
                .collect();
            let text = Json::Arr(samples).pretty();
            fs::write(dir.join("background-cpu.json"), &text).unwrap();
            gate(
                306,
                &format!("build cpu_sha256={}", sha256::digest(text.as_bytes())),
            );
            let extra = if fault == "mixed" {
                " | wrong quality"
            } else {
                ""
            };
            gate(
                306,
                &format!(
                    "setting gate.measurement_error=CPU outside the game exceeded 12% for 3 s in yard{extra}"
                ),
            );
        }
        gate(307, "stop requested (the window's close) at 307 s");
        gate(
            308,
            "vicity-engine.exe exited with 0x00000000 (ended normally)",
        );
        fs::write(dir.join("vicity.log"), &log).unwrap();
        let mut csv = "unix_ms,seconds,fps,present_p50_ms,present_p99_ms,present_max_ms,draws,dropped,presents_us\n".to_string();
        let times = vec!["20000"; 50].join(" ");
        for t in 1..=306 {
            // At a shared boundary +10 belongs to the row ending at +11.
            let draws = if fault == "excluded" && t == 31 {
                500
            } else {
                3000
            };
            if (fault == "stall" && t == 50) || (fault == "inside" && t == 35) {
                continue;
            }
            let mut end = (epoch + t) * 1000;
            let mut cells = times.clone();
            match (fault, t) {
                ("early", 20) => {
                    end -= 9;
                    cells = cells.replacen("20000", "11000", 1);
                }
                ("early", 21) => cells = cells.replacen("20000", "29000", 1),
                ("stall", 51) | ("inside", 36) => cells = format!("{times} {times}"),
                // Row 21 starts on frame 1002. Keep the neighbour of 1024.
                ("pictures", 21) => {
                    let mut frames = vec!["20000"; 50];
                    frames[22..25].copy_from_slice(&["28000", "22000", "10000"]);
                    cells = frames.join(" ");
                }
                ("pictures", 31) => {
                    cells = cells.replacen("20000 20000 20000", "25000 21000 14000", 1)
                }
                ("pictures", 41) => cells = cells.replacen("20000 20000", "24000 16000", 1),
                ("missing", 35) => cells = cells.replacen("20000", "15000", 1),
                _ => {}
            }
            csv.push_str(&format!("{end},{t},50,20,20,20,{draws},0,{cells}\n"));
        }
        if fault == "corrupt" {
            csv.push_str("bad row\n");
        }
        fs::write(dir.join("perf.csv"), &csv).unwrap();
        let mut run = report::summarise(
            "vicity.log",
            &log,
            &report::Thresholds {
                min_play_s: 208.,
                ..Default::default()
            },
        );
        run.perf = perf::parse(&csv).unwrap();
        fs::write(dir.join("summary.json"), run.to_json().pretty()).unwrap();
    }

    fn cli(&self, args: &[&str], code: i32) -> (String, Json) {
        let out = Command::new(env!("CARGO_BIN_EXE_vicity-gate"))
            .current_dir(&self.0)
            .args(args)
            .args(["--json", "out.json"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        (stdout, read(&self.0.join("out.json")))
    }
}

fn read(path: &Path) -> Json {
    Json::parse(&fs::read_to_string(path).unwrap()).unwrap()
}
const COMPARE: &[&str] = &["suite", "compare", "routes.json", "A", "B"];
const STANDALONE: &[&str] = &["compare", "A/summary.json", "B/summary.json"];

#[test]
fn full7_aa_and_standalone_are_diagnostic_only() {
    let lab = Pair::new("clean");
    let (text, j) = lab.cli(COMPARE, 2);
    assert_eq!(j.get("usable"), Some(&Json::Num(7.)), "{text}");
    assert_eq!(j.get("tested"), Some(&Json::Num(0.)));
    assert!(text.contains("A/A repeat"));
    let Json::Arr(rows) = j.get("scenes").unwrap() else {
        panic!()
    };
    assert_eq!(rows[0].at(&["B", "mean_ms"]), Some(&Json::Num(20.)));
    assert_eq!(rows[6].at(&["delta", "p99_ms"]), Some(&Json::Num(0.)));
    let (text, j) = lab.cli(STANDALONE, 2);
    assert!(text.contains("unvalidated Full7"), "{text}");
    assert_eq!(j.get("comparable"), Some(&Json::Bool(true)));
    assert_eq!(j.get("refused"), Some(&Json::Bool(true)));
    assert_eq!(j.at(&["verdict", "winner"]), Some(&Json::Null));
    let reason = j.at(&["verdict", "reason"]).and_then(Json::str).unwrap();
    assert!(reason.contains("unvalidated Full7"), "{reason}");
    assert!(j.get("interior").is_some());
    fs::write(lab.0.join("B/frames/frame-1502.png"), "changed").unwrap();
    let (text, j) = lab.cli(COMPARE, 2);
    assert_eq!(j.get("usable"), Some(&Json::Num(6.)), "{text}");
    assert!(text.contains("yard failed, excluded: B: wrong sha256"));
}

#[test]
fn full7_excludes_only_the_failed_property_and_refuses_pooled_compare() {
    let lab = Pair::new("rain");
    let (text, j) = lab.cli(COMPARE, 2);
    assert_eq!(j.get("usable"), Some(&Json::Num(6.)), "{text}");
    assert!(
        text.contains("wet-street failed, excluded: B: rain"),
        "{text}"
    );
    let Json::Arr(rows) = j.get("scenes").unwrap() else {
        panic!()
    };
    assert!(rows[1].get("B").is_none() && rows[1].get("delta").is_none());
    assert!(rows[2].get("delta").is_some());
    assert!(
        lab.cli(STANDALONE, 2)
            .0
            .contains("failed scenes wet-street")
    );
}

#[test]
fn full7_requires_kept_checkpoint_and_rejects_promotions() {
    let lab = Pair::new("excluded");
    let (text, j) = lab.cli(&["suite", "check", "routes.json", "B"], 2);
    assert_eq!(j.get("usable"), Some(&Json::Num(6.)), "{text}");
    assert!(
        text.contains("checkpoint 10000 outside kept rows"),
        "{text}"
    );
    assert!(Suite::parse(&DEF.replace("false", "true")).is_err());
    assert!(Suite::parse(&DEF.replace("native", "upscaled")).is_err());
}

#[test]
fn full7_misaligned_rows_exclude_the_affected_pair_only() {
    let lab = Pair::new("misaligned");
    lab.arm("C", "excluded");
    let (text, j) = lab.cli(&["suite", "compare", "routes.json", "A", "C"], 2);
    assert_eq!(j.get("usable"), Some(&Json::Num(6.)), "{text}");
    assert!(
        text.contains("yard failed, excluded: different scored intervals"),
        "{text}"
    );
    assert!(
        text.contains("checkpoint 10000 outside kept rows"),
        "{text}"
    );
    assert!(
        lab.cli(&["compare", "A/summary.json", "C/summary.json"], 2)
            .0
            .contains("different scored intervals")
    );
}

#[test]
fn missing_warmup_and_corrupt_csv_are_run_wide() {
    for name in ["no-warmup", "corrupt"] {
        let lab = Pair::new(name);
        let (text, j) = lab.cli(COMPARE, 2);
        assert_eq!(j.get("usable"), Some(&Json::Num(0.)), "{text}");
    }
}

#[test]
fn shortfall_is_bounded_by_two_millisecond_edges() {
    for (name, expected) in [("edge", 7.), ("short", 6.)] {
        let lab = Pair::new(name);
        let (text, j) = lab.cli(COMPARE, 2);
        assert_eq!(j.get("usable"), Some(&Json::Num(expected)), "{text}");
    }
}

#[test]
fn local_timing_fault_keeps_single_launch_diagnostics_only() {
    for (name, reason) in [
        ("early", "scored row begins before"),
        ("stall", "2000 ms"),
        ("inside", "2000 ms"),
        ("missing", "incomplete present evidence"),
    ] {
        let lab = Pair::new(name);
        let (text, j) = lab.cli(&["suite", "check", "routes.json", "B"], 2);
        assert_eq!(j.get("usable"), Some(&Json::Num(6.)), "{text}");
        assert!(
            text.contains(reason) && text.contains("yard failed, excluded"),
            "{text}"
        );
        assert_eq!(j.get("single_launch_only"), Some(&Json::Bool(true)));
        let Json::Arr(rows) = j.get("scenes").unwrap() else {
            panic!()
        };
        for row in &rows[1..] {
            assert_eq!(
                row.get("status").unwrap().str(),
                Some("single-launch diagnostic")
            );
            assert!(row.get("A").is_some());
        }
        let (_, pair) = lab.cli(COMPARE, 2);
        assert_no_figures(&pair);
        assert!(pair.get("repeat").is_none());
        lab.cli(STANDALONE, 2);
    }
}

fn assert_no_figures(j: &Json) {
    assert_eq!(j.get("usable"), Some(&Json::Num(0.)));
    let Json::Arr(rows) = j.get("scenes").unwrap() else {
        panic!()
    };
    assert_eq!(rows.len(), 7);
    for row in rows {
        for key in ["A", "B", "delta"] {
            assert!(row.get(key).is_none());
        }
    }
}

#[test]
fn gate_rejection_never_contributes_to_checks_or_pairs() {
    for name in ["cpu", "mixed", "quality"] {
        let lab = Pair::new(name);
        for args in [
            &["suite", "check", "routes.json", "B"][..],
            COMPARE,
            &["suite", "compare", "routes.json", "B", "A"],
        ] {
            let (text, j) = lab.cli(args, 2);
            assert!(text.contains("rejected launch, not scored"), "{text}");
            assert_no_figures(&j);
        }
        let mut args = STANDALONE.to_vec();
        args.push("--allow-fail");
        assert!(lab.cli(&args, 2).0.contains("rejected launch, not scored"));
        args.push("--force");
        let (text, _) = lab.cli(&args, 2);
        assert!(!text.contains("diagnostic B/summary.json"), "{text}");
    }
}

#[test]
fn picture_max_removes_requested_and_automatic_frames_only() {
    let lab = Pair::new("pictures");
    let (text, j) = lab.cli(COMPARE, 2);
    let Json::Arr(rows) = j.get("scenes").unwrap() else {
        panic!()
    };
    assert_eq!(
        rows[0].at(&["B", "max_ms"]),
        Some(&Json::Num(28.)),
        "{text}"
    );
    assert_eq!(
        rows[0].at(&["B", "max_ms_excluding_picture_frames"]),
        Some(&Json::Num(22.))
    );
    assert_eq!(
        rows[0].at(&["delta", "max_ms_excluding_picture_frames"]),
        Some(&Json::Num(2.))
    );
}
