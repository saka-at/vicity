//! Diagnostic drafts. Resolve only the explicitly scouted holes, in memory.
use std::fmt::Write;
use vicity_gate::{compare, perf, report, scenario};

#[test]
fn drafts_share_header_and_gate_canonical_text() {
    let ids = ["house", "city", "streaming", "sunset", "wet-night", "low-flyover", "water"];
    let mut prefix = None;
    for id in ids {
        let path = format!("{}/../gate/scenarios/suite-v1/{id}.scenario", env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(!raw.contains([':', '\\', '/']));
        let mut lines = Vec::new();
        for line in raw.lines() {
            lines.push(match line {
                "teleport <flat-road-X Y Z yaw>" | "teleport <straight-X Y Z yaw>"
                | "teleport <dry-dock-X Y Z yaw>" => "teleport 0 0 0 0",
                "<recorded steering, throttle and braking>" | "<recorded steering and speed control>"
                | "<recorded hull steering and speed control>" => "10 stick l 0 0",
                _ => line,
            });
        }
        let canonical = lines.join("\n");
        assert!(!canonical.contains(['<', '>']));
        let text = format!("# ignored\r\n  {}  # note\r\n", lines.join("  \r\n\t"));
        let sc = scenario::parse(id, &text).unwrap();
        assert_eq!(sc.hashed_text(), canonical);
        assert_eq!(sc.name, format!("s93-v1-{id}"));
        assert_eq!(sc.save.as_deref(), Some("progress-70"));
        assert_eq!(prefix.get_or_insert(sc.set.clone()), &sc.set);
        assert!(canonical.contains("set FrameGen=Off\n"));
        assert!(canonical.contains("set Resolution=1440p\n"));
        assert!(canonical.contains("set RayTracing=Profile\n"));
        assert_eq!(canonical.contains("weather RAIN"), id == "wet-night");
        assert_eq!(sc.warmup, 10.);
        let [seg] = &sc.segments[..] else { panic!("{id}") };
        assert_eq!(seg.name, id);
        assert!(seg.world && seg.seconds == 30.);
        assert_eq!(canonical.contains("\nroute "), id == "low-flyover");
        assert_eq!(canonical.matches("\npoint ").count(), if id == "low-flyover" { 2 } else { 0 });
        if matches!(id, "city" | "streaming" | "water") {
            assert!(seg.steps.iter().any(|s| s.t == 0. && s.text.starts_with("trigger r ")));
        } else {
            assert!(seg.steps.is_empty());
        }
    }
}

fn arm(build: &str, save: &str) -> (String, compare::Selection) {
    let base = 1_900_000_000 + if build == "a" { 0 } else { 500 };
    let mut log = String::new();
    let mut line = |t, target: &str, msg: &str| {
        let stamp = report::format_time((base + t) as f64);
        writeln!(log, "{stamp}  INFO {target}: {msg}").unwrap();
    };
    line(1, "vicity_gpu::host", "host device: selected adapter adapter=Synthetic vendor=0 vram_mb=123");
    for t in (2..150).step_by(5) {
        line(t, "vicity_gpu::host", "50.0 fps, 20.0 ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; 9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), 3000 draws/frame; dropped per frame: 0 without a host pipeline (7 being made), 0 indirect executions");
    }
    let mut gate = |t, msg: &str| line(t, "gate.ps1", msg);
    gate(0, "run label=synthetic seconds=30 scenario=s93-v1-city");
    gate(0, &format!("build vicity_sha256={}", build.repeat(64)));
    let lane = "c".repeat(64);
    let replacement = "d".repeat(64);
    gate(0, &format!("build lane_sha256={lane}"));
    gate(0, &format!("build replacement_sha256={replacement}"));
    gate(0, &format!("setting gate.replacement_sha256={replacement}"));
    gate(0, &format!("build save={save}"));
    gate(0, "build input=scenario:same");
    gate(0, "setting VICITY_UPSCALER=off");
    gate(60, "play clock starts at 60 s");
    gate(95, "world step confirmed: city time 12:00");
    gate(97, "route ready: city run=test");
    gate(100, "segment city starts");
    gate(130, "segment city ends");
    gate(150, "stop requested (the window's close) at 150 s");
    gate(152, "vicity-engine.exe exited with 0x00000000 (ended normally)");
    let mut s = report::summarise(build, &log, &report::Thresholds { min_play_s: 28., ..Default::default() });
    let mut csv = "unix_ms,seconds,fps,present_p50_ms,present_p99_ms,present_max_ms,draws,dropped,presents_us\n".to_owned();
    for t in 98..=132 {
        writeln!(csv, "{}000,{t},50,20,20,20,3000,0,{}", base + t, ["20000"; 50].join(" ")).unwrap();
    }
    s.perf = perf::parse(&csv).unwrap();
    let json = s.to_json();
    for (key, hash) in [("lane_sha256", lane), ("replacement_sha256", replacement)] {
        assert_eq!(json.at(&["identity", "build", key]).unwrap().str(), Some(hash.as_str()));
    }
    (build.into(), compare::summary_of(build, json, None).unwrap())
}

#[test]
fn survey_skip_has_no_segment_and_minimum_uses_elapsed_play() {
    for (end, short) in [(57, true), (58, false)] {
        let mut log = String::new();
        let mut line = |t, target: &str, msg: &str| {
            let stamp = report::format_time(1_900_000_000.0 + f64::from(t));
            writeln!(log, "{stamp}  INFO {target}: {msg}").unwrap();
        };
        line(0, "gate.ps1", "run label=survey seconds=60 scenario=s93-scout-survey");
        line(0, "gate.ps1", "play clock starts");
        line(20, "gate.ps1", "survey first unstreamed");
        line(25, "gate.ps1", "segment second starts");
        line(end, "vicity_gpu::host", "50.0 fps, 20.0 ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; 9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), 3000 draws/frame; dropped per frame: 0 without a host pipeline (7 being made), 0 indirect executions");
        line(55, "gate.ps1", "segment second ends");
        line(end, "gate.ps1", "measurement ends");
        line(end, "gate.ps1", "setting gate.measurement_error=scout or visual job only");
        let s = report::summarise("survey", &log, &report::Thresholds { min_play_s: 58., ..Default::default() });
        assert_eq!(s.gate.seconds, Some(60.));
        assert_eq!(s.gate.segments.len(), 1);
        assert_eq!(s.gate.segments[0].name, "second");
        assert_eq!(s.play_s, f64::from(end));
        assert_eq!(s.reasons.iter().any(|r| r.contains("--min-play-s")), short, "{:?}", s.reasons);
        assert!(s.reasons.iter().any(|r| r.contains("scout or visual job only")));
    }
}

#[test]
fn ordinary_comparison_still_controls_admission() {
    let options = compare::Options { intended: Some("build".into()), ..Default::default() };
    let pair = |save| compare::compare(&[arm("a", "same"), arm("b", save)], &options).unwrap();
    let ok = pair("same");
    assert!(!ok.refused, "{}", ok.text);
    assert!(pair("other").refused);
}
