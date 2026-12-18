//! Step A. One real multi-segment run per side. The gate checks the full
//! sampled trace and pins its cards. Never manufacture a v1 proof or PASS.
use super::*;

const IDS: [&str; 7] = [
    "yard",
    "wet-street",
    "metro",
    "mixer",
    "underwater",
    "interior",
    "low-flyover",
];

const R10: &str = "bf430b724b283558d51522e1d63d42e49201af43b27d4a6addc04b78555840ca";

pub(super) fn definition(spec: Json, text: &str) -> Result<Suite> {
    expect(&spec, "suite", "full7-v2")?;
    // Read the original r10 definition for offline replay only. Never
    // relabel a historical run with the new definition or observer.
    if count(&spec, "revision")? == 10 {
        if sha256::digest(text.as_bytes()) != R10 {
            return Err("unknown r10 definition".into());
        }
    } else {
        expect(&spec, "revision", 11usize)?;
        expect(&spec, "unscored_before", "wet-street")?;
    }
    expect(&spec, "validated", false)?;
    expect(&spec, "render_policy", "native")?;
    for key in ["render", "output"] {
        expect(&spec, key, "2560x1440")?;
    }
    expect(&spec, "preset", "Ultra")?;
    expect(&spec, "rt", true)?;
    expect(&spec, "fg", false)?;
    expect(&spec, "duration_ms", 30000usize)?;
    expect(&spec, "guard_ms", 3000usize)?;
    expect(
        &spec,
        "checkpoints_ms",
        vec![Json::from(10000usize), Json::from(20000usize)],
    )?;
    hash(&spec, "scenario_sha256")?;
    let entries = array(&spec, "scenes")?;
    if entries.len() != IDS.len() {
        return Err("expected seven diagnostic scenes".into());
    }
    for (scene, id) in entries.iter().zip(IDS) {
        expect(scene, "id", id)?;
        let camera = array(scene, "camera")?;
        if camera.len() != 6 || camera.iter().any(|n| n.num().is_none()) {
            return Err(format!("{id}: missing camera pose"));
        }
    }
    Ok(Suite {
        spec,
        scenes: Vec::new(),
        validated: false,
        definition_sha256: sha256::digest(text.as_bytes()),
    })
}

// The gate reports the first sustained burst. Recheck ALL samples before
// localizing a CPU-only rejection, including any later bursts or lost counters.
fn cpu_faults(dir: &Path, run: &report::Summary, legacy: bool) -> Result<BTreeSet<String>> {
    let mut faults = BTreeSet::new();
    if run.verdict == report::Verdict::Pass {
        return Ok(faults);
    }
    let Some(error) = run.gate.settings.get("gate.measurement_error") else {
        return Err("log does not confirm PASS".into());
    };
    if run.verdict != report::Verdict::Fail
        || run.reasons != [format!("measurement rejected by gate checks ({error})")]
        || !error.starts_with("CPU outside the game exceeded 12% for 3 s in ")
    {
        return Err(format!("gate rejection: {}", run.reasons.join(", ")));
    }
    let text = read_lossy(dir, "background-cpu.json")?;
    if !legacy && run.gate.build.get("cpu_sha256") != Some(&sha256::digest(text.as_bytes())) {
        return Err("missing or changed CPU evidence".into());
    }
    let Json::Arr(samples) = parse(&text)? else {
        return Err("missing CPU samples".into());
    };
    let mut iter = samples.iter().peekable();
    let mut first = None;
    for id in IDS {
        let mut elapsed = 0_f64;
        let mut busy = 0.;
        while let Some(sample) = iter.next_if(|s| s.get("Segment").and_then(Json::str) == Some(id))
        {
            let percent = number(sample, "Percent")?;
            let seconds = number(sample, "Seconds")?;
            if (number(sample, "From")? - elapsed).abs() > 0.000001
                || seconds <= 0.
                || percent > 100.
            {
                return Err("invalid CPU evidence".into());
            }
            elapsed += seconds;
            busy = if percent > 12. { busy + seconds } else { 0. };
            if busy >= 3. {
                first.get_or_insert(id);
                faults.insert(id.to_owned());
            }
        }
        if elapsed < 30. {
            return Err(format!("incomplete CPU samples for {id}"));
        }
    }
    if iter.next().is_some()
        || first
            .is_none_or(|id| *error != format!("CPU outside the game exceeded 12% for 3 s in {id}"))
    {
        return Err("CPU rejection disagrees with samples".into());
    }
    Ok(faults)
}

struct Arm<'a> {
    side: &'static str,
    dir: &'a Path,
    summary: compare::Selection,
    run: report::Summary,
    cpu: BTreeSet<String>,
    used: BTreeSet<String>,
}

fn load<'a>(suite: &Suite, side: &'static str, dir: &'a Path) -> Result<Arm<'a>> {
    let summary = compare::summary_of("Full7", read_json(dir, "summary.json")?, None)?;
    let log = read_lossy(dir, "vicity.log")?;
    let run = rebuild(
        dir,
        &summary,
        &log,
        &report::Thresholds {
            min_play_s: 208.,
            ..Default::default()
        },
    )?;
    if !run.requested_by_gate
        || run.gate.ended_by_itself.is_some()
        || run.gate.person_input.is_some()
    {
        return Err("exit or manual input".into());
    }
    if run.gate.segments.len() != IDS.len()
        || !run.gate.segments.iter().map(|s| s.name.as_str()).eq(IDS)
    {
        return Err("missing or reordered segments".into());
    }
    let identity = field(&summary, "identity")?;
    expect(identity, "scenario", "s93-v2-full7")?;
    expect(identity, "nominal_seconds", 210usize)?;
    let build = field(identity, "build")?;
    for key in [
        "vicity_sha256",
        "launcher_sha256",
        "title_sha256",
        "save",
        "lane_sha256",
        "replacement_sha256",
    ] {
        hash(build, key)?;
    }
    expect(
        build,
        "input",
        format!("scenario:{}", string(&suite.spec, "scenario_sha256")?),
    )?;
    expect(build, "suite_sha256", suite.definition_sha256.as_str())?;
    expect(field(&summary, "adapter")?, "name", "AMD Radeon RX 9070 XT")?;
    let settings = field(&summary, "settings")?;
    expect(settings, "gate.full7", suite.definition_sha256.as_str())?;
    expect(
        settings,
        "gate.replacement_sha256",
        string(build, "replacement_sha256")?,
    )?;
    let observer = string(settings, "gate.observer")?;
    if observer.split('/').count() != 3 || !observer.split('/').all(valid_hash) {
        return Err("missing gate, script or reporter hash".into());
    }
    for (key, value) in [
        ("gate.audited_scene", "2560x1440 to 2560x1440"),
        ("gate.verify_render", "native1440"),
        ("gate.pictures", "on"),
        ("gate.max_background_cpu_percent", "12"),
        ("VICITY_RESOLUTION", "2560x1440"),
        ("VICITY_RENDER_AUDIT", "1"),
        ("VICITY_FRAME_RATE", "0"),
        ("VICITY_UPSCALER", "off"),
        ("game.scaling_mode", "1/1"),
        ("game.rt_dynamic_shadows", "on"),
        ("game.rt_directional_shadows", "ultra"),
        ("game.frame_generation", "off"),
    ] {
        expect(settings, key, value)?;
    }
    if settings.get("VICITY_RT").and_then(Json::str) == Some("off") {
        return Err("RT disabled".into());
    }
    let legacy = count(&suite.spec, "revision")? == 10;
    if !legacy {
        expect(build, "rain_warmup", "wet-street")?;
    }
    let thresholds = field(&summary, "thresholds")?;
    expect(thresholds, "min_draws", run.thresholds.min_draws)?;
    expect(thresholds, "skip_s", run.thresholds.skip_s)?;
    let cpu = cpu_faults(dir, &run, legacy)?;
    expect(&summary, "verdict", run.verdict.name())?;
    // Projection must never hide a broken shared clock, ordering, log,
    // Present result or CSV. Only problems generated inside the segment
    // loop can be retried locally. Unknown future problems fail closed.
    let proof = field(field(&summary, "board")?, "eligibility")?;
    for problem in array(proof, "problems")? {
        match problem.str().ok_or("invalid eligibility problem")? {
            "gap or overlap"
            | "scored row begins before its segment"
            | "missing CSV drop count or dropped work"
            | "missing current or previous draws"
            | "estimated frame times"
            | "incomplete present evidence"
            | "present time exceeds segment duration"
            | "no kept interior row between segment guards"
            | "incomplete or empty segment"
            | "stall across segment boundary"
            | "gap at segment boundary" => {}
            other => return Err(format!("run-wide eligibility: {other}")),
        }
    }
    Ok(Arm {
        side,
        dir,
        summary,
        run,
        cpu,
        used: BTreeSet::new(),
    })
}

fn timestamp(j: &Json, key: &str) -> Result<i64> {
    let t = report::parse_time(string(j, key)?).ok_or_else(|| format!("invalid {key} time"))?;
    Ok((t * 1e6).round() as i64)
}

fn checkpoint(span: &Json, us: i64, target: i64) -> Result<()> {
    if !(0..=500_000).contains(&(us - target * 1000)) {
        return Err(format!("late or early checkpoint {target}"));
    }
    let at = us as f64 / 1000.;
    let kept = array(span, "intervals")?.iter().any(|row| {
        matches!(row, Json::Arr(p) if matches!(p.as_slice(),
            [Json::Num(start), Json::Num(end), Json::Bool(true)] if *start <= at && at < *end))
    });
    if !kept {
        return Err(format!("checkpoint {target} outside kept rows"));
    }
    Ok(())
}

fn measure(
    dir: &Path,
    summary: &Json,
    run: &report::Summary,
    i: usize,
    used: &mut BTreeSet<String>,
) -> Result<(Metrics, f64)> {
    let id = IDS[i];
    let seg = &run.gate.segments[i];
    let end = seg.end.ok_or("unfinished segment")?;
    let start_us = (seg.start * 1e6).round() as i64;
    let end_us = (end * 1e6).round() as i64;
    let spans = array(
        summary
            .at(&["board", "eligibility"])
            .ok_or("missing eligibility")?,
        "segments",
    )?;
    let span = spans.get(i).ok_or("missing span")?;
    expect(span, "name", id)?;
    // One ms per perf edge, far below one 100 ms observer tick.
    // The independently rounded span can differ by one more ms.
    if !(29_998_000..30_500_000).contains(&(end_us - start_us))
        || !(29997..=30500).contains(&count(span, "duration_ms")?)
    {
        return Err("duration".into());
    }
    if seg.world_confirmed != Some(true) {
        return Err("world unconfirmed".into());
    }
    let bytes = std::fs::read(dir.join(format!("s93-{id}.json")))
        .map_err(|e| format!("missing card: {e}"))?;
    let build = field(field(summary, "identity")?, "build")?;
    expect(build, &format!("card_{id}"), sha256::digest(&bytes))?;
    let card = parse(std::str::from_utf8(&bytes).map_err(|_| "invalid card encoding")?)?;
    expect(&card, "label", id)?;
    expect(&card, "definition_sha256", string(build, "suite_sha256")?)?;
    expect(&card, "validated", false)?;
    let issues = array(&card, "issues")?;
    let legacy_duration = issues == [Json::from("duration")]
        && summary
            .at(&["identity", "build", "suite_sha256"])
            .and_then(Json::str)
            == Some(R10)
        && end_us - start_us < 30_000_000;
    if !issues.is_empty() && !legacy_duration {
        return Err(issues
            .iter()
            .map(|s| s.str().unwrap_or("unknown property"))
            .collect::<Vec<_>>()
            .join(", "));
    }
    expect(
        &card,
        "status",
        if legacy_duration {
            "failed"
        } else {
            "diagnostic only"
        },
    )?;
    if count(span, "scored_us")? < 27_000_000 {
        return Err("less than 27 s kept".into());
    }
    for key in [
        "cameraConfirmed",
        "weatherConfirmed",
        "weatherIdentityConfirmed",
    ] {
        expect(&card, key, true)?;
    }
    if timestamp(&card, "start")? != start_us || timestamp(&card, "end")? != end_us {
        return Err("card marker mismatch".into());
    }
    let [_, ten, twenty, _] = array(&card, "pins")? else {
        return Err("missing pins".into());
    };
    let [a, b] = array(&card, "frames")? else {
        return Err("missing pictures".into());
    };
    let mut pictures = BTreeSet::new();
    for (pin, image, target) in [(ten, a, 10000), (twenty, b, 20000)] {
        checkpoint(span, timestamp(pin, "utc")? - start_us, target)?;
        let name = string(image, "name")?;
        let n = name
            .strip_prefix("frame-")
            .and_then(|s| s.strip_suffix(".png"))
            .and_then(|s| s.parse::<u64>().ok());
        let n = n.ok_or("invalid picture number")?;
        if n == 0 || n.is_power_of_two() || !used.insert(name.to_owned()) || !pictures.insert(n) {
            return Err("invalid or reused frame".into());
        }
        let png =
            std::fs::read(dir.join("frames").join(name)).map_err(|e| format!("{name}: {e}"))?;
        expect(image, "sha256", sha256::digest(&png))?;
    }
    let rows = board::inside(&run.perf, &[(seg.start, end)]);
    let b = board::board(&rows, report::SUSTAINED_DRAWS)
        .filter(|b| b.per_frame && b.rows_left_out == 0)
        .ok_or("missing exact presents or excluded rows")?;
    // host::frame records the first interval on present 2. PNGs are
    // one-based. Count from process start, including all unscored rows.
    let first = rows.first().ok_or("empty window")?.t;
    let offset = run
        .perf
        .iter()
        .take_while(|r| r.t < first)
        .map(|r| r.presents.len() as u64)
        .sum::<u64>()
        + 2;
    let mut other = 0_f64;
    for (frame, ms) in (offset..).zip(rows.iter().flat_map(|r| &r.presents)) {
        if !pictures.remove(&frame) {
            other = other.max(*ms);
        }
    }
    if !pictures.is_empty() || other <= 0. {
        return Err("picture frames outside kept presents".into());
    }
    Ok((Metrics::from_board(&b), other))
}

fn figures(m: &Metrics, mean: f64, other: f64) -> Json {
    let round = |v: f64| (v * 1000.).round() / 1000.;
    Metrics(m.0.map(round))
        .json()
        .with("mean_ms", round(mean))
        .with("max_ms_excluding_picture_frames", round(other))
}

pub(super) fn evaluate(suite: &Suite, a: &Path, b: Option<&Path>) -> compare::Outcome {
    let mut runs = vec![];
    let mut errors = vec![];
    let mut notes = vec![];
    let mut text = format!(
        "full7-v2 diagnostic only / validated=false / tested 0 of 7 / native 2560x1440\ndefinition_sha256={} scenario_sha256={}\n",
        suite.definition_sha256,
        string(&suite.spec, "scenario_sha256").unwrap()
    );
    let mut json = Json::obj()
        .with("schema", "vicity-diagnostic-result/2")
        .with("validated", false)
        .with("tested", 0usize)
        .with("required", IDS.len())
        .with("refused", true)
        .with("definition_sha256", suite.definition_sha256.as_str())
        .with("comparison", b.is_some());
    for key in [
        "suite",
        "scenario_sha256",
        "render_policy",
        "render",
        "output",
        "preset",
        "rt",
        "fg",
    ] {
        json = json.with(key, suite.spec.get(key).unwrap().clone());
    }
    for (side, dir) in [("A", Some(a)), ("B", b)] {
        let Some(dir) = dir else { continue };
        match load(suite, side, dir) {
            Ok(arm) => {
                let build = arm.summary.at(&["identity", "build"]).unwrap();
                json = json.with(side, build.clone());
                let _ = writeln!(
                    text,
                    "{side} vicity_sha256={}",
                    string(build, "vicity_sha256").unwrap()
                );
                runs.push(arm);
            }
            Err(e) => errors.push(format!("{side}: {e}")),
        }
    }
    if errors.is_empty() {
        if let [a, b] = runs.as_slice() {
            let (x, y) = (&a.run, &b.run);
            if x.play_start < y.play_end && y.play_start < x.play_end {
                errors.push("same or overlapping play clocks".into());
            }
            if x.gate.build["lane_sha256"] != y.gate.build["lane_sha256"] {
                errors.push("different lane files".into());
            }
            let repeat =
                x.gate.build["vicity_sha256"].eq_ignore_ascii_case(&y.gate.build["vicity_sha256"]);
            json = json.with("repeat", repeat);
            if repeat {
                text.push_str("A/A repeat\n");
            }
        }
    }
    let mut scenes = Vec::new();
    let mut usable = 0usize;
    for (i, id) in IDS.into_iter().enumerate() {
        let mut why = errors.clone();
        let mut entry = Json::obj().with("id", id);
        let mut metrics = vec![];
        if errors.is_empty() {
            // Recompute the same strict proof for just this marker pair.
            // Retain the complete perf log (including boundary rows),
            // gameplay clock, frame windows, exit and all settings.
            let mut projections = Vec::new();
            for arm in &mut runs {
                let side = arm.side;
                let mut scene = arm.run.clone();
                scene.gate.segments = vec![arm.run.gate.segments[i].clone()];
                match compare::summary_of(side, scene.to_json(), None) {
                    Ok(selection) => projections.push((side.to_owned(), selection)),
                    Err(e) => why.push(e),
                }
                if arm.cpu.contains(id) {
                    why.push(format!("{side}: CPU outside the game exceeded 12% for 3 s"));
                }
                match measure(arm.dir, &arm.summary, &arm.run, i, &mut arm.used) {
                    Ok(m) => metrics.push(m),
                    Err(e) => why.push(format!("{side}: {e}")),
                }
            }
            let mut misaligned = BTreeSet::new();
            match compare::admit_full7(&projections, &mut misaligned) {
                Ok((reasons, stalls)) => {
                    why.extend(reasons);
                    // A long row is itself a finding, even within a segment.
                    for stall in stalls {
                        let stall = stall.replace("segment 0 (", &format!("segment {i} ("));
                        why.push(stall.clone());
                        notes.push(stall);
                    }
                }
                Err(e) => why.push(e),
            }
            if misaligned.contains(id) {
                why.insert(0, "different scored intervals by segment row".into());
            }
        }
        if why.is_empty() {
            usable += 1;
            entry = entry.with("status", "diagnostic only");
            for (side, (m, other)) in ["A", "B"].into_iter().zip(&metrics) {
                entry = entry.with(side, figures(m, 1000. / m.0[0], *other));
                let _ = writeln!(
                    text,
                    "{id} {side} {}, max excluding picture frames {other:.3} ms",
                    m.text()
                );
            }
            if let [(x, a), (y, b)] = metrics.as_slice() {
                let delta = Metrics(std::array::from_fn(|i| y.0[i] - x.0[i]));
                entry = entry.with(
                    "delta",
                    figures(&delta, 1000. / y.0[0] - 1000. / x.0[0], b - a),
                );
                let _ = writeln!(text, "{id} B-A {}", delta.text());
            }
        } else {
            let _ = writeln!(text, "{id} failed, excluded: {}", why.join(", "));
            entry = entry.with("status", "failed");
        }
        scenes.push(entry.with("reasons", strings(why)));
    }
    for note in &notes {
        let _ = writeln!(text, "note: {note}");
    }
    let _ = writeln!(text, "{usable}/7 usable diagnostics, no winner");
    let json = json
        .with("usable", usable)
        .with("notes", strings(notes))
        .with("scenes", scenes);
    compare::Outcome {
        refused: true,
        text,
        json,
    }
}
