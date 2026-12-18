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

fn epoch(dir: &Path) -> u64 {
    if dir.parent().unwrap().ends_with("B") {
        EPOCH + 100
    } else {
        EPOCH
    }
}

const ROUTE: &str = "route started: low-flyover, seen 0 s after its start (2 legs, 300 m a lap; camera: the route's)";

struct Lab(PathBuf);
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
        let render = suite.get("render").unwrap().str().unwrap();
        let output = suite.get("output").unwrap().str().unwrap();
        let upscaled = suite.get("render_policy").unwrap().str() == Some("upscaled");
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
                    .with("output", output)
                    .with("fallback", false)
                    .with("manual_input", false)
                    .with("manual_held", false)
                    .with("menu_after_control", false)
                    .with("terminal_ok", true)
                    .with("streamed_triangles", 120usize)
                    .with("world_ready_ms", 2000usize)
                    .with("camera_ready_ms", 7000usize)
                    .with("route_ready_ms", 9900usize)
                    .with("start_unix_ms", (epoch(&dir) + 20) * 1000);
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
                    log.push_str(&format!(
                        "{}  INFO {target}: {msg}\n",
                        format_time((epoch(&dir) + t) as f64)
                    ))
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
                gate(0, &format!("setting gate.audited_scene={render} to {output}"));
                gate(0, &format!("setting VICITY_RESOLUTION={output}"));
                if upscaled {
                    gate(0, "setting VICITY_UPSCALER=fsr");
                } else {
                    gate(0, "setting VICITY_UPSCALER=off");
                    gate(0, "setting game.scaling_mode=1/1");
                }
                gate(0, "setting VICITY_FRAME_RATE=0");
                gate(10, "play clock starts at 10 s");
                gate(12, &format!("world step confirmed: {id}"));
                gate(20, &format!("segment {id} starts"));
                if id == "low-flyover" {
                    gate(20, ROUTE);
                }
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
        let Json::Arr(scenes) = result.json.get("scenes").unwrap() else {
            panic!()
        };
        assert!(
            scenes
                .iter()
                .any(|scene| scene.get("reasons").unwrap().pretty().contains(why)),
            "{}",
            result.text
        );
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
        let end = (epoch(dir) + t) * 1000 + offset;
        let clock = t as f64 + offset as f64 / 1000.;
        csv.push_str(&format!("{end},{clock},{fps},20,20,20,{draws},0,{times}\n"));
    }
    fs::write(dir.join("perf.csv"), &csv).unwrap();
    summarise(dir, &csv);
}

fn summarise(dir: &Path, csv: &str) {
    let mut run = report::summarise(
        "vicity.log",
        &fs::read_to_string(dir.join("vicity.log")).unwrap(),
        &report::Thresholds {
            min_play_s: 10.,
            ..Default::default()
        },
    );
    run.perf = perf::parse(csv).unwrap();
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
        assert!(human.contains("validated=false"));
        assert_eq!(json.get("validated"), Some(&Json::Bool(false)));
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
        for time in [10000usize, 10100] {
            lab.bad_proof("city", field, time, &format!("timing began before {field}"));
        }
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
    let mut equal = cps.clone();
    set(&mut equal[1], "at_ms", 2000usize);
    lab.bad_proof("city", "checkpoints", equal, "checkpoint times must increase");
    for key in ["at_ms", "distance_m", "position"] {
        let mut changed = cps.clone();
        set(
            &mut changed[1],
            key,
            if key == "position" {
                Json::from(vec![Json::from(0.); 3])
            } else {
                Json::from(if key == "at_ms" { 7000. } else { 1. })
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
fn native_requires_both_observations_even_with_a_matching_audit() {
    check_observations(&Lab::new(SMOKE));
}

fn upscaled(render: &str, output: &str) -> String {
    let mut definition = Json::parse(SMOKE).unwrap();
    set(&mut definition, "render_policy", "upscaled");
    set(&mut definition, "render", render);
    set(&mut definition, "output", output);
    definition.pretty()
}

#[test]
fn upscaled_requires_both_observations_even_with_a_matching_audit() {
    check_observations(&Lab::new(&upscaled("2560x1440", "3840x2160")));
}

fn check_observations(lab: &Lab) {
    lab.cli("compare", 0);
    for key in ["render", "output"] {
        let file = lab.0.join("A/city/proof.json");
        let original = get(&file);
        let Json::Obj(mut fields) = original.clone() else { panic!() };
        fields.retain(|(k, _)| k != key);
        save(&file, Json::Obj(fields));
        let (text, json) = lab.cli("check", 2);
        assert!(text.contains(&format!("missing {key}")), "{text}");
        assert_eq!(json.get("tested").unwrap().num(), Some(2.));
        save(&file, original);
        lab.bad_proof("city", key, Json::Null, &format!("wrong {key}"));
        lab.bad_proof("city", key, "2560x", &format!("wrong {key}"));
        lab.bad_proof("city", key, "1280x720", &format!("wrong {key}"));
    }
}

#[test]
fn policy_and_both_declared_sizes_are_required() {
    for key in ["render_policy", "render", "output"] {
        invalid(&SMOKE.replace(&format!("\"{key}\""), "\"other\""), &format!("missing {key}"));
    }
    invalid(&SMOKE.replace("\"native\"", "\"auto\""), "expected native or upscaled");
    invalid(
        &upscaled("2560x1440", "3840x2160").replace("\"upscaled\"", "\"native\""),
        "native requires identical",
    );
    for bad in ["0x1440", "+2560x1440", "2560x01440", "2560x", "2560x1440x1", "4294967296x1"] {
        invalid(&upscaled(bad, "3840x2160"), "expected render");
        invalid(&upscaled("2560x1440", bad), "expected output");
    }
}

#[test]
fn supplied_definitions_report_native_1440p() {
    for definition in [SMOKE, FULL] {
        let lab = Lab::new(definition);
        let (text, json) = lab.cli("check", 0);
        assert_eq!(json.get("render_policy"), Some(&Json::from("native")));
        assert!(text.contains("render_policy=native render=2560x1440 output=2560x1440"));
    }
}

#[test]
fn fsr_results_always_report_the_upscaled_policy() {
    for (render, output) in [
        ("1920x1088", "2560x1440"),
        ("2560x1440", "3840x2160"),
        ("2560x1440", "2560x1440"),
    ] {
        let lab = Lab::new(&upscaled(render, output));
        for mode in ["check", "compare"] {
            let (text, json) = lab.cli(mode, 0);
            assert_eq!(json.get("render_policy"), Some(&Json::from("upscaled")));
            assert!(text.contains(&format!("render_policy=upscaled render={render} output={output}")));
            assert_eq!(json.get("render").unwrap().str(), Some(render));
            assert_eq!(json.get("output").unwrap().str(), Some(output));
            assert_eq!(json.get("tested").unwrap().num(), Some(3.));
        }
    }
}

#[test]
fn upscaled_requires_matching_audit_display_and_active_upscaler() {
    for (before, after, why) in [
        ("to 3840x2160", "to 2560x1440", "conflicting audited render"),
        (
            "VICITY_RESOLUTION=3840x2160",
            "VICITY_RESOLUTION=2560x1440",
            "wrong VICITY_RESOLUTION",
        ),
        ("VICITY_UPSCALER=fsr", "VICITY_UPSCALER=off", "wrong VICITY_UPSCALER"),
    ] {
        let lab = Lab::new(&upscaled("2560x1440", "3840x2160"));
        change_log(&lab.0.join("A/city"), before, after);
        let (text, json) = lab.cli("check", 2);
        assert!(text.contains(why), "{text}");
        assert_eq!(json.get("tested").unwrap().num(), Some(2.));
    }
}

#[test]
fn native_rejects_matching_fsr_runs() {
    let lab = Lab::new(SMOKE);
    for side in ["A", "B"] {
        let dir = lab.0.join(side).join("city");
        change_log(&dir, "VICITY_UPSCALER=off", "VICITY_UPSCALER=fsr");
    }
    // Equal dimensions alone cannot rule out an active upscaler.
    lab.refuses("wrong VICITY_UPSCALER");
    for side in ["A", "B"] {
        let dir = lab.0.join(side).join("city");
        change_log(&dir, "to 2560x1440", "to 3840x2160");
        change_log(&dir, "VICITY_RESOLUTION=2560x1440", "VICITY_RESOLUTION=3840x2160");
        let file = dir.join("proof.json");
        let mut proof = get(&file);
        set(&mut proof, "output", "3840x2160");
        save(&file, proof);
    }
    let (text, json) = lab.cli("compare", 2);
    assert_eq!(json.get("tested").unwrap().num(), Some(2.));
    for side in ["A", "B"] {
        assert!(text.contains(&format!("{side}: wrong output")), "{text}");
        assert!(text.contains(&format!("{side}: conflicting audited render dimensions")), "{text}");
    }
}

#[test]
fn native_requires_exact_audit_and_consistent_settings() {
    for (key, value, wrong, why) in [
        (
            "gate.audited_scene",
            "2560x1440 to 2560x1440",
            "2560x1440 to 3840x2160",
            "conflicting audited render dimensions",
        ),
        ("VICITY_RESOLUTION", "2560x1440", "3840x2160", "wrong VICITY_RESOLUTION"),
        ("VICITY_UPSCALER", "off", "fsr", "wrong VICITY_UPSCALER"),
        ("game.scaling_mode", "1/1", "default", "wrong game.scaling_mode"),
    ] {
        let lab = Lab::new(SMOKE);
        let dir = lab.0.join("A/city");
        let setting = format!("setting {key}=");
        change_log(&dir, &format!("{setting}{value}"), &format!("{setting}{wrong}"));
        let (text, _) = lab.cli("check", 2);
        assert!(text.contains(why), "{text}");
        change_log(&dir, &setting, "omitted ");
        let (text, _) = lab.cli("check", 2);
        assert!(text.contains(&format!("missing {key}")), "{text}");
    }
}

#[test]
fn mismatched_build_settings_save_and_scenario() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    let file = dir.join("vicity.log");
    let log = fs::read_to_string(&file).unwrap();
    for (before, after, why) in [
        ("vicity_sha256=a", "vicity_sha256=f", "mixed B vicity_sha256"),
        ("vicity_sha256=a", "vicity_sha256=g", "invalid SHA-256 vicity_sha256"),
        ("title_sha256=b", "title_sha256=f", "wrong title_sha256"),
        ("settings_sha256=d", "settings_sha256=f", "wrong settings_sha256"),
        ("save=c", "save=f", "wrong save"),
        ("scenario:2", "scenario:1", "wrong input"),
        (
            "VICITY_FRAME_RATE=0",
            "VICITY_FRAME_RATE=60",
            "different settings: VICITY_FRAME_RATE",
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
    // The matched exclusion at +5..7 s misses both checkpoints.
    capture(&lab.0.join("A/city"), 50, 26, false);
    let result = lab.result();
    assert!(!result.refused, "{}", result.text);
}

fn checkpoint_time(dir: &Path, index: usize, ms: usize) {
    let path = dir.join("proof.json");
    let mut proof = get(&path);
    set(&mut items(&mut proof, "checkpoints")[index], "at_ms", ms);
    save(&path, proof);
}

#[test]
fn matching_exclusions_cannot_hide_a_checkpoint() {
    let lab = Lab::new(SMOKE);
    for side in ["A", "B"] {
        let dir = lab.0.join(side).join("city");
        // The low-draw second and its successor leave eight seconds kept.
        capture(&dir, 50, 22, false);
        checkpoint_time(&dir, 0, 2250);
    }
    for mode in ["check", "compare"] {
        let (text, json) = lab.cli(mode, 2);
        assert_eq!(json.get("tested").unwrap().num(), Some(2.));
        assert!(text.contains("city (drive) diagnostic-only"), "{text}");
        let reason = "checkpoint early at 2250 ms in excluded interval";
        assert!(text.contains(&format!("A: {reason}")), "{text}");
        assert_eq!(text.contains(&format!("B: {reason}")), mode == "compare");
        assert!(json.pretty().contains(reason));
        assert!(!text.contains("different scored intervals"));
    }
}

#[test]
fn checkpoint_uses_the_row_starting_at_a_shared_boundary() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("A/city");
    capture(&dir, 50, 23, false); // excluded [2000,4000)
    let (text, _) = lab.cli("check", 2);
    assert!(text.contains("checkpoint early at 2000 ms in excluded interval"), "{text}");
    checkpoint_time(&dir, 0, 1999);
    lab.cli("check", 0);
    capture(&dir, 50, 21, false); // excluded [0,2000)
    checkpoint_time(&dir, 0, 2000);
    lab.cli("check", 0);
    capture(&dir, 50, 28, false);
    let (text, _) = lab.cli("check", 2);
    assert!(text.contains("checkpoint late at 8000 ms in excluded interval"), "{text}");
}

#[test]
fn checkpoint_window_cannot_reach_the_uncovered_head() {
    for from in [0, 999] {
        invalid(
            &SMOKE.replace("\"from_ms\": 1500", &format!("\"from_ms\": {from}")),
            "house: checkpoint early window must be within 1000..=8500 ms",
        );
    }
}

#[test]
fn checkpoint_window_cannot_reach_the_uncovered_tail() {
    for to in [8501, 9000, 10000] {
        invalid(
            &SMOKE.replace("8500", &to.to_string()),
            "house: checkpoint late window must be within 1000..=8500 ms",
        );
    }
}

#[test]
fn inclusive_checkpoint_limits_work_with_partial_rows_at_both_ends() {
    let definition = SMOKE.replace("\"from_ms\": 1500", "\"from_ms\": 1000");
    let lab = Lab::new(&definition);
    let dir = lab.0.join("A/city");
    let path = dir.join("perf.csv");
    let mut csv = fs::read_to_string(&path).unwrap();
    // The row ending after the marker is outside the board. Nine seconds remain.
    for t in 19..=31 {
        let end = (epoch(&dir) + t) * 1000;
        csv = csv.replace(&format!("{end},{t},"), &format!("{},{}.6,", end - 400, t - 1));
    }
    fs::write(path, &csv).unwrap();
    summarise(&dir, &csv);
    checkpoint_time(&dir, 0, 1000);
    checkpoint_time(&dir, 1, 8500);
    lab.cli("check", 0);
}

#[test]
fn each_arm_must_keep_its_own_checkpoint_in_a_partly_excluded_window() {
    let lab = Lab::new(SMOKE);
    for side in ["A", "B"] {
        let dir = lab.0.join(side).join("city");
        capture(&dir, 50, 23, false); // both exclude [2000,4000)
        checkpoint_time(&dir, 0, 1999);
    }
    lab.cli("compare", 0);
    checkpoint_time(&lab.0.join("B/city"), 0, 2250);
    let (text, json) = lab.cli("compare", 2);
    assert_eq!(json.get("tested").unwrap().num(), Some(2.));
    assert!(text.contains("B: checkpoint early at 2250 ms in excluded interval"), "{text}");
    assert!(!text.contains("A: checkpoint"), "{text}");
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
    let mut changes = text.lines().filter(|l| l.contains("(one pair, observed)"));
    assert_eq!(
        changes.next(),
        Some("worse in B (one pair, observed): city average_fps 50 -> 25")
    );
    assert!(text.contains("better in B (one pair, observed): house average_fps 50 -> 100"));
    assert!(!text.contains("REGRESSION") && text.contains("no statistical winner"));
    assert!(text.contains("city p99_ms 20 -> 40") && text.contains("complete 3/3"));
    assert_eq!(text.matches(" scored").count(), 3);
    assert_eq!(json.get("refused"), Some(&Json::Bool(false)));
    for (key, first) in [
        ("worse_in_b", "city average_fps 50 -> 25"),
        ("better_in_b", "house average_fps 50 -> 100"),
    ] {
        let Json::Arr(changes) = json.get(key).unwrap() else {
            panic!()
        };
        assert_eq!(changes[0].str(), Some(first));
    }
}

#[test]
fn suite_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_vicity-gate"))
        .arg("--help")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("suite check <definition>") && text.contains("suite compare <definition>"));
}

#[test]
fn two_builds_and_repeat_provenance() {
    let lab = Lab::new(SMOKE);
    let (text, json) = lab.cli("compare", 0);
    assert!(text.contains("A/A repeat"));
    assert_eq!(json.get("repeat"), Some(&Json::Bool(true)));
    let definition = json.get("definition_sha256").unwrap().str().unwrap();
    assert_eq!(definition.len(), 64);
    assert!(text.contains(&format!("validated=true definition_sha256={definition}")));
    assert_eq!(json.get("validated"), Some(&Json::Bool(true)));
    assert_eq!(json.get("adapter").unwrap().str(), Some("Synthetic"));
    assert!(text.contains("adapter=Synthetic"));
    for (key, c) in [
        ("title_sha256", "b"),
        ("save", "c"),
        ("settings_sha256", "d"),
        ("launcher_sha256", "e"),
    ] {
        assert_eq!(json.get(key), Some(&Json::from(c.repeat(64))));
        assert!(text.contains(&format!("{key}={}", c.repeat(64))));
    }
    let Json::Arr(scenes) = json.get("scenes").unwrap() else {
        panic!()
    };
    for (scene, c) in scenes.iter().zip(["1", "2", "3"]) {
        let id = scene.get("id").unwrap().str().unwrap();
        assert_eq!(scene.get("scenario_sha256"), Some(&Json::from(c.repeat(64))));
        assert!(text.contains(&format!("{id} scenario_sha256={}", c.repeat(64))));
        change_log(&lab.0.join("B").join(id), &"a".repeat(64), &"f".repeat(64));
    }
    let (text, changed) = lab.cli("compare", 0);
    assert_eq!(changed.get("repeat"), Some(&Json::Bool(false)));
    assert!(!text.contains("A/A repeat"));
    for (side, c) in [("A", "a"), ("B", "f")] {
        assert_eq!(changed.at(&[side, "vicity_sha256"]), Some(&Json::from(c.repeat(64))));
        assert!(text.contains(&format!("{side} vicity_sha256={}", c.repeat(64))));
    }
    assert_eq!(changed.get("definition_sha256"), json.get("definition_sha256"));
    fs::write(lab.0.join("suite.json"), control(SMOKE) + " ").unwrap();
    assert_ne!(
        lab.result().json.get("definition_sha256"),
        json.get("definition_sha256")
    );
    change_log(&lab.0.join("B/city"), "VICITY_FRAME_RATE=0", "VICITY_FRAME_RATE=60");
    lab.refuses("different settings: VICITY_FRAME_RATE");
}

fn change_log(dir: &Path, before: &str, after: &str) {
    let file = dir.join("vicity.log");
    let log = fs::read_to_string(&file).unwrap();
    assert!(log.contains(before));
    fs::write(file, log.replace(before, after)).unwrap();
    capture(dir, 50, 0, false);
}

#[test]
fn mixed_set_is_never_scored() {
    for (from, to, reason) in [
        ("adapter=Synthetic", "adapter=Different", "mixed adapter across suite"),
        (
            "launcher_sha256=e",
            "launcher_sha256=f",
            "mixed launcher_sha256 across suite",
        ),
        (
            "vicity_sha256=a",
            "vicity_sha256=f",
            "mixed A vicity_sha256 across suite",
        ),
    ] {
        let lab = Lab::new(SMOKE);
        for side in ["A", "B"] {
            change_log(&lab.0.join(side).join("streaming"), from, to);
        }
        let (text, json) = lab.cli("check", 2);
        assert!(text.contains(reason), "{text}");
        assert_eq!(json.get("tested").unwrap().num(), Some(0.));
        lab.refuses(reason);
    }
}

#[test]
fn same_segment_on_both_sides() {
    let lab = Lab::new(SMOKE);
    let a = lab.0.join("A");
    let result = Suite::parse(&control(SMOKE)).unwrap().evaluate(&a, Some(&a));
    assert!(result.refused && result.text.matches("same segment start on both sides").count() == 3);
}

#[test]
fn missing_a_keeps_b_stall_label() {
    let lab = Lab::new(SMOKE);
    fs::remove_file(lab.0.join("A/city/summary.json")).unwrap();
    capture(&lab.0.join("B/city"), 50, 0, true);
    let result = lab.result();
    assert!(
        result.refused && result.text.contains("note: run B/city: stall"),
        "{}",
        result.text
    );
    assert!(!result.text.contains("pair 1"));
}

#[test]
fn lossy_log_like_report() {
    let lab = Lab::new(SMOKE);
    let file = lab.0.join("B/city/vicity.log");
    let mut bytes = fs::read(&file).unwrap();
    bytes.extend_from_slice(b"unrelated \xff\n");
    fs::write(file, bytes).unwrap();
    let result = lab.result();
    assert!(!result.refused, "{}", result.text);
}

#[test]
fn gate_input_and_exit_evidence() {
    let lab = Lab::new(SMOKE);
    let file = lab.0.join("B/city/vicity.log");
    let log = fs::read_to_string(&file).unwrap();
    for (from, to, reason) in [
        ("stop requested", "pad step not written", "B: pad step not written"),
        ("stop requested", ROUTE, "B: scripted flyover substitution"),
        ("stop requested", "no stop", "B: log does not confirm PASS"),
        ("0x00000000", "0x00000001", "B: log missing zero exit code"),
        ("0x00000000", "unavailable", "B: log missing zero exit code"),
        ("stop requested", "killed", "B: log reports killed process"),
    ] {
        fs::write(&file, log.replace(from, to)).unwrap();
        lab.refuses(reason);
    }
}

#[test]
fn flyover_needs_matching_gate_acknowledgement() {
    let lab = Lab::new(FULL);
    let file = lab.0.join("B/low-flyover/vicity.log");
    let log = fs::read_to_string(&file).unwrap();
    for (changed, why) in [
        (log.replace(ROUTE, ""), "missing gate route start"),
        (
            log.replace("gate.ps1: route started", "other: route started"),
            "missing gate route start",
        ),
        (log.replace("the route's", "the game's"), "route camera fallback"),
        (
            log.replace("the route's", "unknown"),
            "missing route camera confirmation",
        ),
        (
            log.replace("seen 0", "seen 0.1"),
            "route start contradicts route_ready_ms",
        ),
        (log.replace("low-flyover, seen", "city, seen"), "invalid route start"),
        (log.replace("stop requested", ROUTE), "duplicate route start"),
    ] {
        fs::write(&file, changed).unwrap();
        lab.refuses(why);
    }
}

fn member<'a>(j: &'a mut Json, key: &str) -> &'a mut Json {
    let Json::Obj(fields) = j else { panic!() };
    &mut fields.iter_mut().find(|(k, _)| k == key).unwrap().1
}
fn items<'a>(j: &'a mut Json, key: &str) -> &'a mut Vec<Json> {
    let Json::Arr(v) = member(j, key) else { panic!() };
    v
}

#[test]
fn summary_identity_and_segments() {
    let lab = Lab::new(SMOKE);
    let path = lab.0.join("B/city/summary.json");
    let original = get(&path);
    let check = |why: &str, edit: fn(&mut Json)| {
        let mut j = original.clone();
        edit(&mut j);
        save(&path, j);
        lab.refuses(&format!("B: {why}"));
    };
    check("manual input or missing person_input", |j| {
        set(j, "person_input", "held")
    });
    check("wrong game.frame_generation", |j| {
        set(member(j, "settings"), "game.frame_generation", "on")
    });
    check("conflicting audited render dimensions", |j| {
        set(member(j, "settings"), "gate.audited_scene", "1280x720 to 2560x1440")
    });
    check("invalid SHA-256 launcher_sha256", |j| {
        set(member(member(j, "identity"), "build"), "launcher_sha256", "bad")
    });
    check("invalid name", |j| set(member(j, "adapter"), "name", " "));
    check("expected one segment", |j| {
        let v = items(j, "segments");
        v.push(v[0].clone());
    });
    check("wrong name", |j| set(&mut items(j, "segments")[0], "name", "house"));
    check("wrong world_step", |j| {
        set(&mut items(j, "segments")[0], "world_step", "unconfirmed")
    });
}

#[test]
fn observed_duration_and_kept_time() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    let file = dir.join("summary.json");
    let original = get(&file);
    for (field, n, why) in [
        ("duration_ms", 9999usize, "observed duration too short"),
        ("duration_ms", 10500, "observed duration overrun"),
        ("scored_us", 7999999, "insufficient scored time"),
    ] {
        let mut j = original.clone();
        let segment = &mut items(member(member(&mut j, "board"), "eligibility"), "segments")[0];
        set(segment, field, n);
        save(&file, j);
        lab.refuses(why);
    }
}

#[test]
fn readiness_precedes_straddling_row() {
    let lab = Lab::new(SMOKE);
    let dir = lab.0.join("B/city");
    let path = dir.join("perf.csv");
    let marker = (epoch(&dir) + 20) * 1000;
    let csv = fs::read_to_string(&path)
        .unwrap()
        .replace(&format!("{marker},20,"), &format!("{},19.9,", marker - 100));
    fs::write(path, &csv).unwrap();
    summarise(&dir, &csv);
    lab.refuses("B: timing began before route_ready_ms");
}

fn invalid(text: &str, why: &str) {
    let err = Suite::parse(text).err().expect("definition should fail");
    assert!(err.contains(why), "{err}, expected {why}");
}

#[test]
fn definition_structure_and_windows() {
    let mut def = Json::parse(SMOKE).unwrap();
    let scenes = items(&mut def, "scenes");
    scenes.swap(1, 2);
    invalid(&def.pretty(), "city: wrong id");
    let mut def = Json::parse(SMOKE).unwrap();
    let scenes = items(&mut def, "scenes");
    scenes[2] = scenes[1].clone();
    invalid(&def.pretty(), "streaming: wrong id");
    let mut def = Json::parse(SMOKE).unwrap();
    let scenes = items(&mut def, "scenes");
    scenes.push(scenes[0].clone());
    invalid(&def.pretty(), "expected 3 scenes");
    let mut def = Json::parse(SMOKE).unwrap();
    items(&mut items(&mut def, "scenes")[1], "checkpoints").clear();
    invalid(&def.pretty(), "city: missing checkpoints");
    invalid(&SMOKE.replace("\"checkpoints\"", "\"other\""), "missing checkpoints");
    for from in [2500, 2499, 1500] {
        invalid(&SMOKE.replace("7500", &from.to_string()), "invalid checkpoint late");
    }
    invalid(
        &SMOKE
            .replace("1500, \"to_ms\": 2500", "2500, \"to_ms\": 2500")
            .replace("7500, \"to_ms\": 8500", "2500, \"to_ms\": 2500"),
        "invalid checkpoint late",
    );
    invalid(&SMOKE.replace("2500", "1499"), "invalid checkpoint early");
}

#[test]
fn definition_numbers_and_hashes() {
    for n in ["0", "4999", "3600001"] {
        invalid(&SMOKE.replace("10000", n).replace("8000", "1"), "invalid duration");
    }
    for n in ["NaN", "Infinity", "-Infinity"] {
        invalid(&SMOKE.replace("10000", n), "expected a value");
    }
    invalid(&SMOKE.replace("10000", "1e999"), "non-finite number");
    invalid(
        &SMOKE.replace("\"validated\": false", "\"validated\": 1"),
        "expected boolean validated",
    );
    invalid(
        &SMOKE.replace("\"validated\": false", "\"validated\": false, \"Validated\": true"),
        "duplicate key Validated",
    );
    for (field, c) in [
        ("title_sha256", "b"),
        ("save", "c"),
        ("settings_sha256", "d"),
        ("scenario_sha256", "1"),
    ] {
        invalid(
            &SMOKE.replace(&format!("\"{field}\""), "\"absent\""),
            &format!("missing {field}"),
        );
        invalid(&SMOKE.replace(&c.repeat(64), ""), &format!("invalid {field}"));
        for bad in ["a".repeat(63), "g".repeat(64)] {
            invalid(&SMOKE.replace(&c.repeat(64), &bad), &format!("invalid SHA-256 {field}"));
        }
    }
}

#[test]
fn bounded_tolerances_and_strict_zero() {
    let mut strict = SMOKE.to_owned();
    for (key, current) in [
        ("position_tolerance_m", 2),
        ("distance_tolerance_m", 3),
        ("heading_tolerance_deg", 5),
    ] {
        let field = format!("\"{key}\": {current}");
        invalid(
            &SMOKE.replace(&field, &format!("\"{key}\": -1")),
            &format!("invalid {key}"),
        );
        strict = strict.replace(&field, &format!("\"{key}\": 0"));
    }
    for (field, new, why) in [
        ("heading_tolerance_deg", 180, "invalid heading"),
        ("position_tolerance_m", 30, "position tolerance reaches"),
        ("position_tolerance_m", 999999, "position tolerance reaches"),
        ("distance_tolerance_m", 999999, "invalid route distance"),
    ] {
        let mut def = Json::parse(SMOKE).unwrap();
        set(&mut items(&mut def, "scenes")[1], field, new as usize);
        invalid(&def.pretty(), why);
    }
    // A non-adjacent checkpoint can be the closest point to the start.
    invalid(&SMOKE.replace("[120, 1, 0]", "[2, 1, 0]"), "position tolerance reaches");
    let lab = Lab::new(&strict);
    assert!(!lab.result().refused);
    lab.bad_proof("city", "heading_deg", 0.001, "wrong heading");
    lab.bad_proof(
        "city",
        "start",
        vec![Json::from(0.001), Json::from(1.), Json::from(0.)],
        "wrong start position",
    );
    lab.bad_proof("city", "end_distance_m", 150.001, "truncated route");
}

#[test]
fn unknown_fields_and_extra_folders_do_not_fill_slots() {
    let lab = Lab::new(&SMOKE.replace("\"schema\":", "\"extra\": 123, \"schema\":"));
    let proof = lab.0.join("B/city/proof.json");
    save(&proof, get(&proof).with("unknown", true));
    let extra = lab.0.join("B/extra");
    fs::create_dir(&extra).unwrap();
    fs::write(extra.join("summary.json"), "invalid").unwrap();
    let result = lab.result();
    assert!(
        !result.refused && result.text.contains("complete 3/3"),
        "{}",
        result.text
    );
    fs::remove_file(proof).unwrap();
    lab.refuses("B: proof.json");
}
