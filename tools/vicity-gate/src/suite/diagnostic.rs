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

pub(super) fn definition(spec: Json, text: &str) -> Result<Suite> {
    expect(&spec, "suite", "full7-v2")?;
    expect(&spec, "revision", 10usize)?;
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

fn load(suite: &Suite, dir: &Path) -> Result<(compare::Selection, report::Summary)> {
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
    Ok((summary, run))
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
) -> Result<Metrics> {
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
    if seg.world_confirmed != Some(true)
        || !(30_000_000..30_500_000).contains(&(end_us - start_us))
        || !(30000..30500).contains(&count(span, "duration_ms")?)
        || count(span, "scored_us")? < 27_000_000
    {
        return Err("world, duration or kept time".into());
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
    if !issues.is_empty() {
        return Err(issues
            .iter()
            .map(|s| s.str().unwrap_or("unknown property"))
            .collect::<Vec<_>>()
            .join(", "));
    }
    expect(&card, "status", "diagnostic only")?;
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
    for (pin, image, target) in [(ten, a, 10000), (twenty, b, 20000)] {
        checkpoint(span, timestamp(pin, "utc")? - start_us, target)?;
        let name = string(image, "name")?;
        let n = name
            .strip_prefix("frame-")
            .and_then(|s| s.strip_suffix(".png"))
            .and_then(|s| s.parse::<u64>().ok());
        if n.is_none_or(|v| v == 0 || v.is_power_of_two()) || !used.insert(name.to_owned()) {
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
    Ok(Metrics::from_board(&b))
}

pub(super) fn evaluate(suite: &Suite, a: &Path, b: Option<&Path>) -> compare::Outcome {
    let mut summaries = vec![];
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
        match load(suite, dir) {
            Ok((summary, run)) => {
                let build = summary.at(&["identity", "build"]).unwrap();
                json = json.with(side, build.clone());
                let _ = writeln!(
                    text,
                    "{side} vicity_sha256={}",
                    string(build, "vicity_sha256").unwrap()
                );
                summaries.push((side.to_owned(), summary));
                runs.push((dir, run, BTreeSet::new()));
            }
            Err(e) => errors.push(format!("{side}: {e}")),
        }
    }
    let mut misaligned = BTreeSet::new();
    if errors.is_empty() {
        match compare::admit_full7(&summaries, &mut misaligned) {
            Ok((why, stalls)) => {
                errors.extend(why);
                notes = stalls;
            }
            Err(e) => errors.push(e),
        }
        if let [(_, x, _), (_, y, _)] = runs.as_slice() {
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
        if misaligned.contains(id) {
            why.push("different scored intervals by segment row".into());
        }
        let mut entry = Json::obj().with("id", id);
        let mut metrics = vec![];
        if errors.is_empty() {
            for ((side, summary), (dir, run, used)) in summaries.iter().zip(&mut runs) {
                match measure(dir, summary, run, i, used) {
                    Ok(m) => metrics.push(m),
                    Err(e) => why.push(format!("{side}: {e}")),
                }
            }
        }
        if why.is_empty() {
            usable += 1;
            entry = entry.with("status", "diagnostic only");
            for (side, m) in ["A", "B"].into_iter().zip(&metrics) {
                entry = entry.with(side, m.json().with("mean_ms", 1000. / m.0[0]));
                let _ = writeln!(text, "{id} {side} {}", m.text());
            }
            if let [x, y] = metrics.as_slice() {
                let delta = Metrics(std::array::from_fn(|i| y.0[i] - x.0[i]));
                entry = entry.with(
                    "delta",
                    delta
                        .json()
                        .with("mean_ms", 1000. / y.0[0] - 1000. / x.0[0]),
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
