//! Invented logs, positions, input IDs, hashes and presents. Nothing measured or scouted.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use vicity_gate::{
    json::Json,
    perf,
    report::{self, format_time},
    suite::Suite,
};

const SMOKE: &str = include_str!("fixtures/smoke3-v1.json");
const FULL: &str = include_str!("fixtures/full7-v1.json");
const EPOCH: u64 = 1_900_000_000;

struct Lab(PathBuf);
impl Drop for Lab {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn get(file: &Path) -> Json {
    Json::parse(&fs::read_to_string(file).unwrap()).unwrap()
}
fn save(file: &Path, value: Json) {
    fs::write(file, value.pretty()).unwrap();
}
fn set(j: &mut Json, key: &str, v: impl Into<Json>) {
    let Json::Obj(fields) = j else { panic!() };
    fields.iter_mut().find(|(k, _)| k == key).unwrap().1 = v.into();
}

// Only the temporary synthetic positive control exercises the scoring path.
fn control(text: &str) -> String {
    text.replace("\"validated\": false", "\"validated\": true")
}

impl Lab {
    fn new(text: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let lab = Self(std::env::temp_dir().join(format!(
            "vicity-suite-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&lab.0).unwrap();
        fs::write(lab.0.join("suite.json"), control(text)).unwrap();
        let suite = Json::parse(text).unwrap();
        let Json::Arr(scenes) = suite.get("scenes").unwrap() else {
            panic!()
        };
        for scene in scenes {
            for side in ["A", "B"] {
                let id = scene.get("id").unwrap().str().unwrap();
                let dir = lab.0.join(side).join(id);
                fs::create_dir_all(&dir).unwrap();
                let mut proof = Json::obj()
                    .with("schema", "vicity-scene-proof/1")
                    .with("fallback", false)
                    .with("manual_input", false)
                    .with("manual_held", false)
                    .with("menu_after_control", false)
                    .with("terminal_ok", true)
                    .with("streamed_triangles", 120usize)
                    .with("world_ready_ms", 2000usize)
                    .with("camera_ready_ms", 7000usize)
                    .with("route_ready_ms", 9900usize)
                    .with("start_unix_ms", (EPOCH + 20) * 1000);
                for key in ["suite", "lane", "traversal", "fg", "rt", "render", "preset"] {
                    proof = proof.with(key, suite.get(key).unwrap().clone());
                }
                for key in [
                    "id",
                    "kind",
                    "weather",
                    "minute_of_day",
                    "indoors",
                    "camera",
                    "start",
                    "heading_deg",
                    "end",
                    "end_distance_m",
                    "duration_ms",
                ] {
                    proof = proof.with(key, scene.get(key).unwrap().clone());
                }
                for key in ["requested", "written", "consumed"] {
                    proof = proof.with(key, scene.get("steps").unwrap().clone());
                }
                let Json::Arr(cps) = scene.get("checkpoints").unwrap() else {
                    panic!()
                };
                let observed = cps
                    .iter()
                    .zip([2000usize, 8000])
                    .map(|(cp, ms)| cp.clone().with("at_ms", ms))
                    .collect::<Vec<_>>();
                save(&dir.join("proof.json"), proof.with("checkpoints", observed));
                let hash = scene.get("scenario_sha256").unwrap().str().unwrap();
                let mut log = String::new();
                let mut line = |t: u64, target: &str, msg: &str| {
                    log.push_str(&format!("{}  INFO {target}: {msg}\n", format_time((EPOCH + t) as f64)))
                };
                line(
                    1,
                    "vicity_gpu::host",
                    "host device: selected adapter adapter=Synthetic vendor=0 vram_mb=123",
                );
                for t in (5..=35).step_by(5) {
                    line(
                        t,
                        "vicity_gpu::host",
                        "50 fps, 20 ms/frame (1 ms preparing; 9 ms on the GPU), 3000 draws/frame; dropped per frame: 0 without a host pipeline",
                    );
                }
                let mut gate = |t, msg: &str| line(t, "gate.ps1", msg);
                gate(0, "run label=invented seconds=10 scenario=fixture");
                for (key, c) in [
                    ("vicity_sha256", "a"),
                    ("title_sha256", "b"),
                    ("save", "c"),
                    ("settings_sha256", "d"),
                    ("launcher_sha256", "e"),
                ] {
                    gate(0, &format!("build {key}={}", c.repeat(64)));
                }
                gate(0, &format!("build input=scenario:{hash}"));
                gate(0, "setting game.frame_generation=off");
                gate(0, "setting VICITY_FRAME_RATE=0");
                gate(10, "play clock starts at 10 s");
                gate(12, &format!("world step confirmed: {id}"));
                gate(20, &format!("segment {id} starts"));
                gate(30, &format!("segment {id} ends"));
                gate(35, "stop requested (the window's close) at 35 s");
                gate(36, "vicity-engine.exe exited with 0x00000000 (ended normally)");
                fs::write(dir.join("vicity.log"), log).unwrap();
                capture(&dir, 50, 0, false);
            }
        }
        lab
    }

    fn result(&self) -> vicity_gate::compare::Outcome {
        Suite::parse(&fs::read_to_string(self.0.join("suite.json")).unwrap())
            .unwrap()
            .evaluate(&self.0.join("A"), Some(&self.0.join("B")))
    }
    fn refuses(&self, why: &str) {
        let result = self.result();
        assert!(
            result.refused && result.text.contains(why) && result.text.contains("no winner"),
            "{}",
            result.text
        );
        assert!(result.json.pretty().contains(why), "{}", result.json.pretty());
        assert!(result.json.get("winner").is_none());
    }
    fn bad_proof(&self, scene: &str, key: &str, value: impl Into<Json>, why: &str) {
        let path = self.0.join("B").join(scene).join("proof.json");
        let original = get(&path);
        let mut p = original.clone();
        set(&mut p, key, value);
        save(&path, p);
        self.refuses(why);
        save(&path, original);
    }
    fn cli(&self, mode: &str, code: i32) -> (String, Json) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vicity-gate"));
        cmd.current_dir(&self.0).args(["suite", mode, "suite.json", "A"]);
        if mode == "compare" {
            cmd.arg("B");
        }
        let out = cmd.args(["--json", "out.json"]).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        (text, get(&self.0.join("out.json")))
    }
}

fn capture(dir: &Path, fps: usize, low: u64, stall: bool) {
    let mut csv =
        "unix_ms,seconds,fps,present_p50_ms,present_p99_ms,present_max_ms,draws,dropped,presents_us\n".to_string();
    for t in 19..=31 {
        let offset = if stall && t >= 24 { 600 } else { 0 };
        let times = if stall && t == 24 {
            "998000 600000".into()
        } else {
            vec![(1_000_000 / fps).to_string(); fps].join(" ")
        };
        let draws = if low == t { 500 } else { 3000 };
        let end = (EPOCH + t) * 1000 + offset;
        let clock = t as f64 + offset as f64 / 1000.;
        csv.push_str(&format!("{end},{clock},{fps},20,20,20,{draws},0,{times}\n"));
    }
    fs::write(dir.join("perf.csv"), &csv).unwrap();
    let mut run = report::summarise(
        "vicity.log",
        &fs::read_to_string(dir.join("vicity.log")).unwrap(),
        &report::Thresholds {
            min_play_s: 10.,
            ..Default::default()
        },
    );
    run.perf = perf::parse(&csv).unwrap();
    save(&dir.join("summary.json"), run.to_json());
}

#[test]
fn examples_are_diagnostic_only() {
    for text in [SMOKE, FULL] {
        let lab = Lab::new(text);
        fs::write(lab.0.join("suite.json"), text).unwrap();
        let (human, json) = lab.cli("check", 2);
        assert!(human.contains("unvalidated route") && human.contains("average 50.000 fps"));
        assert_eq!(json.get("tested").unwrap().num(), Some(0.));
    }
}

#[test]
fn malformed_definitions_cannot_change_slots() {
    for changed in [
        SMOKE.replace("smoke3-v1", "smoke3-v2"),
        SMOKE.replace("drive", "flyover"),
        SMOKE.replace("neutral", ""),
        SMOKE.replace("2500", "100"),
        SMOKE.replace("false,", "false, \"validated\": true,"),
        SMOKE.replace("1500", "1e999"),
    ] {
        assert!(Suite::parse(&changed).is_err());
    }
}

#[test]
fn startup_jitter_and_stale_clock() {
    let lab = Lab::new(SMOKE);
    for field in ["world_ready_ms", "route_ready_ms", "camera_ready_ms"] {
        lab.bad_proof("city", field, 10100usize, field);
    }
    lab.bad_proof("city", "start_unix_ms", 100usize, "start_unix_ms");
    lab.bad_proof("city", "terminal_ok", false, "terminal_ok");
}

#[test]
fn fallback_and_flyover_for_drive() {
    let lab = Lab::new(SMOKE);
    lab.bad_proof("city", "fallback", true, "fallback");
    lab.bad_proof("city", "camera", "scripted", "camera");
    lab.bad_proof("city", "kind", "flyover", "kind");
}

#[test]
fn missing_checkpoint_same_duration_and_truncated_route() {
    let lab = Lab::new(SMOKE);
    let p = get(&lab.0.join("B/city/proof.json"));
    let Json::Arr(cps) = p.get("checkpoints").unwrap() else {
        panic!()
    };
    lab.bad_proof(
        "city",
        "checkpoints",
        vec![cps[0].clone()],
        "missing or extra checkpoint",
    );
    lab.bad_proof(
        "city",
        "checkpoints",
        vec![cps[1].clone(), cps[0].clone()],
        "wrong checkpoint",
    );
    for key in ["at_ms", "distance_m", "position"] {
        let mut changed = cps.clone();
        set(
            &mut changed[1],
            key,
            if key == "position" {
                Json::from(vec![Json::from(0.); 3])
            } else {
                Json::from(1.)
            },
        );
        lab.bad_proof("city", "checkpoints", changed, "checkpoint");
    }
    lab.bad_proof("city", "heading_deg", 90usize, "heading");
    lab.bad_proof("city", "end", vec![Json::from(0.); 3], "truncated");
    lab.bad_proof("city", "end_distance_m", 120usize, "truncated");
    lab.bad_proof("city", "duration_ms", 9000usize, "truncated");
}

#[test]
fn indoor_rain_is_not_wet_night() {
    let lab = Lab::new(FULL);
    lab.bad_proof("wet-night", "indoors", true, "indoors");
    lab.bad_proof("wet-night", "weather", "CLEAR", "weather");
    lab.bad_proof("wet-night", "minute_of_day", 720usize, "minute_of_day");
}

#[test]
fn lost_trigger_partial_write_or_neutral_reset() {
    let lab = Lab::new(SMOKE);
    for phase in ["requested", "written", "consumed"] {
        for step in ["neutral", "accelerate-1"] {
            lab.bad_proof("city", phase, vec![Json::from(step)], phase);
        }
    }
}

#[test]
fn manual_held_or_menu_input() {
    let lab = Lab::new(SMOKE);
    for key in ["manual_held", "manual_input", "menu_after_control"] {
        lab.bad_proof("city", key, true, key);
    }
}

#[test]
fn wrong_render_fg_rt_and_workload() {
    let lab = Lab::new(SMOKE);
    lab.bad_proof("city", "fg", true, "wrong fg");
    lab.bad_proof("city", "rt", false, "wrong rt");
    lab.bad_proof("city", "render", "1920x1088", "render");
    lab.bad_proof("city", "preset", "Low", "preset");
    lab.bad_proof("city", "streamed_triangles", 1usize, "insufficient streamed");
    let file = lab.0.join("suite.json");
    fs::write(
        &file,
        control(SMOKE).replace("\"min_draws\": 1500", "\"min_draws\": 3500"),
    )
    .unwrap();
    lab.refuses("insufficient draws");
}

#[test]
fn mismatched_build_settings_save_and_scenario() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    let file = dir.join("vicity.log");
    let log = fs::read_to_string(&file).unwrap();
    for (before, after, why) in [
        ("vicity_sha256=a", "vicity_sha256=f", "vicity_sha256"),
        ("settings_sha256=d", "settings_sha256=f", "settings_sha256"),
        ("save=c", "save=f", "wrong save"),
        ("scenario:2", "scenario:1", "wrong input"),
        (
            "VICITY_FRAME_RATE=0",
            "VICITY_FRAME_RATE=60",
            "different build or settings",
        ),
    ] {
        fs::write(&file, log.replace(before, after)).unwrap();
        capture(&dir, 50, 0, false);
        lab.refuses(why);
    }
}

#[test]
fn mixed_lanes_and_versions() {
    let lab = Lab::new(SMOKE);
    lab.bad_proof("house", "lane", "cold", "wrong lane");
    lab.bad_proof("house", "traversal", "revisit", "wrong traversal");
    lab.bad_proof("house", "suite", "smoke3-v2", "wrong suite");
}

#[test]
fn incomplete_full7() {
    let lab = Lab::new(FULL);
    let (text, _) = lab.cli("check", 0);
    assert!(text.contains("complete 7/7"));
    fs::remove_file(lab.0.join("B/water/summary.json")).unwrap();
    let (text, json) = lab.cli("compare", 2);
    assert!(
        text.contains("incomplete 6/7") && text.contains("water (boat) diagnostic-only") && text.contains("no winner")
    );
    assert_eq!(json.get("tested").unwrap().num(), Some(6.));
    assert_eq!(json.get("required").unwrap().num(), Some(7.));
}

#[test]
fn legacy_summary_without_proof() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    fs::remove_file(dir.join("proof.json")).unwrap();
    lab.refuses("proof.json");
    let summary = dir.join("summary.json");
    let old = fs::read_to_string(&summary)
        .unwrap()
        .replace("vicity-eligibility/2", "vicity-eligibility/1");
    fs::write(summary, old).unwrap();
    lab.refuses("legacy interval evidence");
}

#[test]
fn rejected_launcher_pass_and_relocated_exclusions() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    let file = dir.join("summary.json");
    let pass = Json::obj()
        .with("pass", "standard")
        .with("summary", get(&file))
        .with("comparable", false)
        .with("issues", vec![Json::obj().with("code", "touched")]);
    save(
        &file,
        Json::obj()
            .with("schema", "vicity-benchmark/1")
            .with("stopped", false)
            .with("restore_problems", 0usize)
            .with("passes", vec![pass]),
    );
    lab.refuses("touched");
    capture(&lab.0.join("A/city"), 50, 22, false);
    capture(&dir, 50, 26, false);
    lab.refuses("different scored intervals");
    capture(&dir, 50, 22, false);
    let result = lab.result();
    assert!(!result.refused, "{}", result.text);
}

#[test]
fn exact_hitches_stall_notes_and_stale_csv() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/house");
    capture(&dir, 50, 0, true);
    let result = lab.result();
    assert!(
        !result.refused && result.text.contains("note: run B") && result.text.contains("1600 ms"),
        "{}",
        result.text
    );
    let Json::Arr(scenes) = result.json.get("scenes").unwrap() else {
        panic!()
    };
    let m = scenes[0].get("B").unwrap();
    for key in ["over_50_ms_per_minute", "over_100_ms_per_minute"] {
        assert!((m.get(key).unwrap().num().unwrap() - 120. / 9.598).abs() < 0.00001);
    }
    assert_eq!(m.get("max_ms").unwrap().num(), Some(998.));
    assert_eq!(m.get("p99_ms").unwrap().num(), Some(20.));
    let csv = dir.join("perf.csv");
    fs::write(&csv, fs::read_to_string(&csv).unwrap().replace("998000 600000", "")).unwrap();
    lab.refuses("board differs");
}

#[test]
fn faster_aggregate_prints_slower_drive_first() {
    let lab = Lab::new(SMOKE);
    for (id, fps) in [("house", 100), ("city", 25), ("streaming", 100)] {
        capture(&lab.0.join("B").join(id), fps, 0, false);
    }
    let (text, json) = lab.cli("compare", 0);
    assert!(text.starts_with("REGRESSION: city average_fps 50 -> 25"), "{text}");
    assert!(text.contains("city p99_ms 20 -> 40") && text.contains("complete 3/3"));
    assert_eq!(text.matches(" scored").count(), 3);
    assert_eq!(json.get("refused"), Some(&Json::Bool(false)));
    assert!(json.get("winner").is_none());
}
