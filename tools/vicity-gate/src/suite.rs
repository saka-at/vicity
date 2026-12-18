//! Offline suites. Strict v1 uses one run per scene. Full7 v2 is diagnostic only.
mod diagnostic;
mod sha256;

use crate::{board, compare, json::Json, perf, report};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

type Result<T> = std::result::Result<T, String>;

fn unambiguous(value: &Json) -> Result<()> {
    match value {
        Json::Obj(fields) => {
            let mut seen = BTreeSet::new();
            for (key, v) in fields {
                if !seen.insert(key.to_ascii_lowercase()) {
                    return Err(format!("duplicate key {key}"));
                }
                unambiguous(v)?;
            }
        }
        Json::Arr(items) => {
            for item in items {
                unambiguous(item)?;
            }
        }
        Json::Num(n) if !n.is_finite() => return Err("non-finite number".into()),
        _ => {}
    }
    Ok(())
}

fn parse(text: &str) -> Result<Json> {
    let value = Json::parse(text.trim_start_matches('\u{feff}'))?;
    unambiguous(&value)?;
    Ok(value)
}

fn field<'a>(j: &'a Json, key: &str) -> Result<&'a Json> {
    j.get(key).ok_or_else(|| format!("missing {key}"))
}

fn string<'a>(j: &'a Json, key: &str) -> Result<&'a str> {
    field(j, key)?
        .str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("invalid {key}"))
}

fn array<'a>(j: &'a Json, key: &str) -> Result<&'a [Json]> {
    match field(j, key)? {
        Json::Arr(items) => Ok(items),
        _ => Err(format!("invalid {key}")),
    }
}

fn number(j: &Json, key: &str) -> Result<f64> {
    field(j, key)?
        .num()
        .filter(|v| *v >= 0.0)
        .ok_or_else(|| format!("invalid {key}"))
}

fn count(j: &Json, key: &str) -> Result<u64> {
    let n = number(j, key)?;
    if n.fract() != 0.0 || n >= (1u64 << 53) as f64 {
        return Err(format!("invalid {key}"));
    }
    Ok(n as u64)
}

fn expect(j: &Json, key: &str, wanted: impl Into<Json>) -> Result<()> {
    if field(j, key)? != &wanted.into() {
        return Err(format!("wrong {key}"));
    }
    Ok(())
}

fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit())
}

fn hash(j: &Json, key: &str) -> Result<()> {
    let h = string(j, key)?;
    if !valid_hash(h) {
        return Err(format!("invalid SHA-256 {key}"));
    }
    Ok(())
}

fn position(j: &Json, key: &str) -> Result<[f64; 3]> {
    match array(j, key)? {
        [Json::Num(x), Json::Num(y), Json::Num(z)] => Ok([*x, *y, *z]),
        _ => Err(format!("invalid {key} position")),
    }
}

// Fix the v1 slots so removing a drive or relabelling it cannot shrink the denominator.
const SLOTS: [(&str, &str); 7] = [
    ("house", "on-foot"),
    ("city", "drive"),
    ("streaming", "drive"),
    ("sunset", "on-foot"),
    ("wet-night", "on-foot"),
    ("low-flyover", "flyover"),
    ("water", "boat"),
];

const SHARED_HASHES: [&str; 3] = ["title_sha256", "save", "settings_sha256"];

struct Checkpoint {
    id: String,
    from: u64,
    to: u64,
    point: [f64; 3],
    distance: f64,
}

struct Scene {
    id: &'static str,
    kind: &'static str,
    spec: Json,
    duration: u64,
    checkpoints: Vec<Checkpoint>,
}

impl Scene {
    fn parse(spec: &Json, (id, kind): (&'static str, &'static str)) -> Result<Self> {
        expect(spec, "id", id)?;
        expect(spec, "kind", kind)?;
        hash(spec, "scenario_sha256")?;
        string(spec, "weather")?;
        let camera = string(spec, "camera")?;
        if (kind == "flyover") != (camera == "scripted") {
            return Err("only a flyover uses the scripted route camera".into());
        }
        if count(spec, "minute_of_day")? >= 1440 || !matches!(spec.get("indoors"), Some(Json::Bool(_))) {
            return Err("invalid environment".into());
        }
        let mut points = vec![position(spec, "start")?, position(spec, "end")?];
        let radius = number(spec, "position_tolerance_m")?;
        let slack = number(spec, "distance_tolerance_m")?;
        if number(spec, "heading_deg")? >= 360. || number(spec, "heading_tolerance_deg")? >= 180. {
            return Err("invalid heading or tolerance".into());
        }
        let duration = count(spec, "duration_ms")?;
        let minimum = count(spec, "min_scored_ms")?;
        if !(5000..=3_600_000).contains(&duration)
            || minimum == 0
            || minimum > duration
            || number(spec, "min_draws")? < report::SUSTAINED_DRAWS
            || count(spec, "min_streamed_triangles")? == 0
        {
            return Err("invalid duration or workload minimum".into());
        }
        let steps = array(spec, "steps")?;
        let mut ids = BTreeSet::new();
        for step in steps {
            let name = step.str().ok_or("invalid step")?;
            if name.trim().is_empty() || !ids.insert(name) {
                return Err("empty or duplicate step".into());
            }
        }
        if steps.last().and_then(Json::str) != Some("neutral") || (kind == "drive" && steps.len() < 2) {
            return Err("missing drive input or final neutral reset".into());
        }
        let mut checkpoints = Vec::new();
        let mut names = BTreeSet::new();
        let mut last_distance = 0.;
        let mut previous_end = None;
        for cp in array(spec, "checkpoints")? {
            let name = string(cp, "id")?;
            let from = count(cp, "from_ms")?;
            let to = count(cp, "to_ms")?;
            let distance = number(cp, "distance_m")?;
            if !names.insert(name)
                || previous_end.is_some_and(|end| from <= end)
                || to == 0
                || from > to
                || to > duration
                || distance < last_distance
            {
                return Err(format!("invalid checkpoint {name}"));
            }
            // compare::windows admits a first start <= 1000 and a final
            // end > duration - STALL_MS. Rows are half-open, windows inclusive.
            let latest = duration - perf::STALL_MS as u64;
            if from < 1000 || to > latest {
                return Err(format!(
                    "checkpoint {name} window must be within 1000..={latest} ms to avoid partial CSV rows"
                ));
            }
            previous_end = Some(to);
            let point = position(cp, "position")?;
            points.push(point);
            last_distance = distance;
            checkpoints.push(Checkpoint {
                id: name.into(),
                from,
                to,
                point,
                distance,
            });
        }
        let end = number(spec, "end_distance_m")?;
        let moving = kind != "on-foot" || end > 0.;
        if checkpoints.is_empty() || end < last_distance || (moving && end <= slack) {
            return Err("missing checkpoints or invalid route distance".into());
        }
        if moving {
            for (i, &p) in points.iter().enumerate() {
                if points[..i].iter().any(|&q| near(p, q, radius)) {
                    return Err("position tolerance reaches another pinned point".into());
                }
            }
        }
        Ok(Self {
            id,
            kind,
            spec: spec.clone(),
            duration,
            checkpoints,
        })
    }
}

/// All scenes inherit one cache lane, traversal and rendering configuration.
pub struct Suite {
    spec: Json,
    scenes: Vec<Scene>,
    validated: bool,
    definition_sha256: String,
}

impl Suite {
    pub fn parse(text: &str) -> Result<Self> {
        let spec = parse(text)?;
        if spec.get("schema").and_then(Json::str) == Some("vicity-diagnostic/2") {
            return diagnostic::definition(spec, sha256::digest(text.as_bytes()));
        }
        expect(&spec, "schema", "vicity-suite/1")?;
        let n = match string(&spec, "suite")? {
            "smoke3-v1" => 3,
            "full7-v1" => 7,
            _ => return Err("unknown suite version".into()),
        };
        let Some(Json::Bool(validated)) = spec.get("validated").cloned() else {
            return Err("expected boolean validated".into());
        };
        if !matches!(string(&spec, "lane")?, "cold" | "warm")
            || !matches!(string(&spec, "traversal")?, "first" | "revisit")
        {
            return Err("invalid lane or traversal".into());
        }
        for key in SHARED_HASHES {
            hash(&spec, key)?;
        }
        expect(&spec, "fg", false)?;
        if !matches!(spec.get("rt"), Some(Json::Bool(_))) || (n == 7 && spec.get("rt") != Some(&Json::Bool(true))) {
            return Err("invalid RT state (Full7 requires RT)".into());
        }
        string(&spec, "preset")?;
        let valid_size = |s: &str| !s.starts_with(['+', '0']) && s.parse::<u32>().is_ok();
        for key in ["render", "output"] {
            if !string(&spec, key)?
                .split_once('x')
                .is_some_and(|(x, y)| valid_size(x) && valid_size(y))
            {
                return Err(format!("expected {key} widthxheight"));
            }
        }
        match string(&spec, "render_policy")? {
            "native" if spec.get("render") != spec.get("output") => {
                return Err("native requires identical render and output".into());
            }
            "native" | "upscaled" => {}
            _ => return Err("expected native or upscaled render_policy".into()),
        }
        let entries = array(&spec, "scenes")?;
        if entries.len() != n {
            return Err(format!("expected {n} scenes"));
        }
        let scenes = entries
            .iter()
            .zip(SLOTS)
            .map(|(entry, slot)| Scene::parse(entry, slot).map_err(|e| format!("{}: {e}", slot.0)))
            .collect::<Result<_>>()?;
        Ok(Self {
            spec,
            scenes,
            validated,
            definition_sha256: sha256::digest(text.as_bytes()),
        })
    }
}

fn near(a: [f64; 3], b: [f64; 3], tolerance: f64) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]) <= tolerance
}

impl Scene {
    fn progress(&self, proof: &Json, duration: u64, intervals: &[(Range<f64>, bool)]) -> Result<()> {
        let spec = &self.spec;
        let radius = number(spec, "position_tolerance_m")?;
        let slack = number(spec, "distance_tolerance_m")?;
        let heading = number(proof, "heading_deg")?;
        let delta = (heading - number(spec, "heading_deg")?).abs();
        if heading >= 360. || delta.min(360. - delta) > number(spec, "heading_tolerance_deg")? {
            return Err("wrong heading".into());
        }
        if !near(position(spec, "start")?, position(proof, "start")?, radius) {
            return Err("wrong start position".into());
        }
        let observed = array(proof, "checkpoints")?;
        if observed.len() != self.checkpoints.len() {
            return Err("missing or extra checkpoint".into());
        }
        let mut last_time = 0;
        let mut last_distance = 0.;
        for (cp, seen) in self.checkpoints.iter().zip(observed) {
            let time = count(seen, "at_ms")?;
            let distance = number(seen, "distance_m")?;
            if time <= last_time {
                return Err("checkpoint times must increase".into());
            }
            if string(seen, "id")? != cp.id
                || !(cp.from..=cp.to).contains(&time)
                || time > duration
                || distance < last_distance
                || (distance - cp.distance).abs() > slack
                || !near(position(seen, "position")?, cp.point, radius)
            {
                return Err(format!(
                    "wrong checkpoint {} (order, time, distance or position)",
                    cp.id
                ));
            }
            // Both clocks are relative to the segment marker. At a shared
            // boundary the new row owns the sample, as in the gate collector.
            let at = time as f64;
            let index = intervals.partition_point(|(row, _)| row.end <= at);
            let Some((_, kept)) = intervals.get(index).filter(|(row, _)| row.contains(&at)) else {
                return Err(format!("checkpoint {} at {time} ms has no scored interval", cp.id));
            };
            if !kept {
                return Err(format!("checkpoint {} at {time} ms in excluded interval", cp.id));
            }
            last_time = time;
            last_distance = distance;
        }
        let distance = number(proof, "end_distance_m")?;
        if !near(position(spec, "end")?, position(proof, "end")?, radius)
            || distance < last_distance
            || (distance - number(spec, "end_distance_m")?).abs() > slack
        {
            return Err("truncated route or wrong end position".into());
        }
        Ok(())
    }

    fn evidence(&self, suite: &Json, summary: &Json, proof: &Json) -> Result<()> {
        expect(proof, "schema", "vicity-scene-proof/1")?;
        // The audit's configured output cannot replace a Present observation.
        for key in ["suite", "lane", "traversal", "render", "output", "fg", "rt", "preset"] {
            expect(proof, key, field(suite, key)?.clone())?;
        }
        for key in ["id", "kind", "weather", "minute_of_day", "indoors", "camera"] {
            expect(proof, key, field(&self.spec, key)?.clone())?;
        }
        expect(proof, "fallback", false)?;
        expect(proof, "terminal_ok", true)?;
        expect(proof, "manual_held", false)?;
        expect(proof, "manual_input", false)?;
        expect(proof, "menu_after_control", false)?;
        for phase in ["requested", "written", "consumed"] {
            expect(proof, phase, field(&self.spec, "steps")?.clone())?;
        }
        if count(proof, "streamed_triangles")? < count(&self.spec, "min_streamed_triangles")? {
            return Err("insufficient streamed triangles".into());
        }
        let [segment] = array(summary, "segments")? else {
            return Err("expected one segment".into());
        };
        expect(segment, "name", self.id)?;
        expect(segment, "world_step", "confirmed")?;
        let start = report::parse_time(string(segment, "start")?).ok_or("invalid start time")?;
        expect(proof, "start_unix_ms", (start * 1000.).round())?;
        let eligibility = summary.at(&["board", "eligibility"]).ok_or("missing eligibility")?;
        let [span] = array(eligibility, "segments")? else {
            return Err("expected one eligibility segment".into());
        };
        let origin = count(span, "origin_ms")? as f64;
        // Admission checks row order and continuity. measure() independently
        // rebuilds the entire map from the log and CSV before a scene counts.
        let intervals = array(span, "intervals")?
            .iter()
            .map(|row| {
                if let Json::Arr(parts) = row
                    && let [Json::Num(start), Json::Num(end), Json::Bool(keep)] = parts.as_slice()
                    && start < end
                {
                    return Ok((*start..*end, *keep));
                }
                Err("invalid eligibility interval".into())
            })
            .collect::<Result<Vec<_>>>()?;
        // A kept row can straddle the start marker. Its presents also need
        // readiness, even when the marker itself came late enough.
        let first = intervals
            .iter()
            .find_map(|(row, keep)| keep.then_some(row.start))
            .ok_or("no kept intervals")?;
        for key in ["world_ready_ms", "camera_ready_ms", "route_ready_ms"] {
            if count(proof, key)? as f64 >= origin + first.min(0.) {
                return Err(format!("timing began before {key}"));
            }
        }
        let duration = count(span, "duration_ms")?;
        if duration < self.duration {
            return Err("observed duration too short".into());
        }
        if duration - self.duration >= 500 {
            return Err("observed duration overrun".into());
        }
        if count(proof, "duration_ms")? != duration {
            return Err("truncated route or wrong duration".into());
        }
        self.progress(proof, duration, &intervals)?;
        if count(span, "scored_us")? < count(&self.spec, "min_scored_ms")? * 1000 {
            return Err("insufficient scored time".into());
        }
        Ok(())
    }

    fn identity(&self, suite: &Json, summary: &Json) -> Result<()> {
        let build = summary.at(&["identity", "build"]).ok_or("missing build")?;
        for key in SHARED_HASHES {
            expect(build, key, string(suite, key)?)?;
        }
        hash(build, "vicity_sha256")?;
        hash(build, "launcher_sha256")?;
        expect(
            build,
            "input",
            format!("scenario:{}", string(&self.spec, "scenario_sha256")?),
        )?;
        string(field(summary, "adapter")?, "name")?;
        let settings = field(summary, "settings")?;
        expect(settings, "game.frame_generation", "off")?;
        let render = string(suite, "render")?;
        let output = string(suite, "output")?;
        if string(settings, "gate.audited_scene")? != format!("{render} to {output}") {
            return Err("conflicting audited render dimensions".into());
        }
        expect(settings, "VICITY_RESOLUTION", output)?;
        if string(suite, "render_policy")? == "native" {
            expect(settings, "VICITY_UPSCALER", "off")?;
            expect(settings, "game.scaling_mode", "1/1")?;
        } else if !matches!(string(settings, "VICITY_UPSCALER")?, "fsr" | "dlss" | "xess") {
            return Err("wrong VICITY_UPSCALER".into());
        }
        if summary.get("person_input") != Some(&Json::Null) {
            return Err("manual input or missing person_input".into());
        }
        Ok(())
    }

    // Reconstruct from the actual presents. Never accept an estimated board or
    // silently replace the saved summary (including launcher provenance).
    fn measure(&self, dir: &Path, summary: &Json) -> Result<Metrics> {
        let log = read_lossy(dir, "vicity.log")?;
        let mut started = false;
        for msg in log.lines().filter_map(report::gate_message) {
            if msg.starts_with("pad step not written") {
                return Err("pad step not written".into());
            }
            let Some(route) = msg.strip_prefix("route started: ") else {
                continue;
            };
            if self.kind != "flyover" {
                return Err("scripted flyover substitution".into());
            }
            if started {
                return Err("duplicate route start".into());
            }
            started = true;
            if route.contains("camera: the game's") {
                return Err("route camera fallback".into());
            }
            let (delay, camera) = route
                .strip_prefix(self.id)
                .and_then(|r| r.strip_prefix(", seen "))
                .and_then(|r| r.split_once(" s after its start"))
                .ok_or("invalid route start")?;
            if !camera.trim_end_matches(')').ends_with("camera: the route's") {
                return Err("missing route camera confirmation".into());
            }
            // The gate rounds to tenths of a second. Only zero is compatible
            // with the independent requirement that readiness precede timing.
            if !matches!(delay, "0" | "0.0") {
                return Err("route start contradicts route_ready_ms".into());
            }
        }
        if self.kind == "flyover" && !started {
            return Err("missing gate route start".into());
        }
        let thresholds = field(summary, "thresholds")?;
        let t = report::Thresholds {
            min_play_s: self.duration as f64 / 1000.,
            skip_s: number(thresholds, "skip_s")?,
            ..Default::default()
        };
        let run = rebuild(dir, summary, &log, &t)?;
        if run.verdict != report::Verdict::Pass {
            return Err("log does not confirm PASS".into());
        }
        let b = run
            .board_measured()
            .filter(|b| b.per_frame)
            .ok_or("missing exact presents")?;
        let minimum = number(&self.spec, "min_draws")?;
        let [seg] = run.gate.segments.as_slice() else {
            return Err("expected one segment".into());
        };
        let rows = board::inside(
            &run.perf,
            &[(seg.start, seg.end.ok_or("unfinished segment")?)],
        );
        if board::eligibility(rows, t.min_draws)
            .any(|(row, keep)| keep && row.draws.is_none_or(|d| d < minimum))
        {
            return Err("insufficient draws".into());
        }
        Ok(Metrics::from_board(&b))
    }
}

fn rebuild(
    dir: &Path,
    summary: &Json,
    log: &str,
    t: &report::Thresholds,
) -> Result<report::Summary> {
    let mut run = report::summarise("vicity.log", log, t);
    if run.gate.killed.is_some() {
        return Err("log reports killed process".into());
    }
    if run.exit_code != Some(0) {
        return Err("log missing zero exit code".into());
    }
    run.perf = perf::parse(&read_lossy(dir, "perf.csv")?)?;
    let regenerated = run.to_json();
    for key in [
        "identity",
        "adapter",
        "settings",
        "person_input",
        "segments",
        "gameplay",
        "board",
    ] {
        if field(summary, key)? != field(&regenerated, key)? {
            return Err(format!("{key} differs from log/perf.csv"));
        }
    }
    Ok(run)
}

fn read_lossy(dir: &Path, name: &str) -> Result<String> {
    let bytes = std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_json(dir: &Path, name: &str) -> Result<Json> {
    let text = std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    parse(&text).map_err(|e| format!("{name}: {e}"))
}

const METRICS: [&str; 5] = [
    "average_fps",
    "p99_ms",
    "over_50_ms_per_minute",
    "over_100_ms_per_minute",
    "max_ms",
];

struct Metrics([f64; 5]);

impl Metrics {
    fn from_board(b: &board::Board) -> Self {
        Self([
            b.fps_average,
            b.ms_p99,
            b.per_minute(b.over_50),
            b.per_minute(b.over_100),
            b.longest_ms,
        ])
    }
    fn json(&self) -> Json {
        METRICS.iter().zip(self.0).fold(Json::obj(), |j, (k, v)| j.with(k, v))
    }
    fn text(&self) -> String {
        let [fps, p99, h50, h100, max] = self.0;
        format!("average {fps:.3} fps, p99 {p99:.3} ms, >50/100 ms {h50:.3}/{h100:.3} per minute, max {max:.3} ms")
    }
}

// Only publish a pin when the supplied evidence identifies a single value.
#[derive(Default)]
struct Pin(BTreeSet<String>);

impl Pin {
    fn record(&mut self, value: Option<&str>) {
        if let Some(s) = value {
            self.0.insert(s.to_owned());
        }
    }

    fn record_hash(&mut self, summary: &Json, key: &str) {
        self.record(
            summary
                .at(&["identity", "build", key])
                .and_then(Json::str)
                .filter(|h| valid_hash(h)),
        );
    }

    fn value(&self) -> Option<&str> {
        self.0.first().filter(|_| self.0.len() == 1).map(String::as_str)
    }
}

impl Suite {
    /// Check a set, or compare the matched scenes of two sets. A single
    /// observation per side gives descriptive changes, never a statistical win.
    pub fn evaluate(&self, a: &Path, b: Option<&Path>) -> compare::Outcome {
        if self.spec.get("schema").and_then(Json::str) == Some("vicity-diagnostic/2") {
            return diagnostic::evaluate(self, a, b);
        }
        let mut scenes = Vec::new();
        let mut tested = 0;
        let mut details = String::new();
        let mut worse = Vec::new();
        let mut better = Vec::new();
        let mut pending = Vec::new();
        let mut builds = [Pin::default(), Pin::default()];
        let mut adapter = Pin::default();
        let mut launcher = Pin::default();
        let mut notes = Vec::new();
        for scene in &self.scenes {
            let mut summaries = Vec::new();
            let mut reasons = Vec::new();
            let mut metrics = Vec::new();
            if !self.validated {
                reasons.push("unvalidated route".to_string());
            }
            let mut first_start = None;
            for ((side, root), build) in [("A", Some(a)), ("B", b)].into_iter().zip(&mut builds) {
                let Some(root) = root else { continue };
                let dir = root.join(scene.id);
                let name = format!("{side}/{}", scene.id);
                let selected = read_json(&dir, "summary.json").and_then(|j| compare::summary_of(&name, j, None));
                let summary = match selected {
                    Ok(s) => s,
                    Err(e) => {
                        reasons.push(format!("{side}: {e}"));
                        metrics.push(None);
                        continue;
                    }
                };
                build.record_hash(&summary, "vicity_sha256");
                launcher.record_hash(&summary, "launcher_sha256");
                adapter.record(
                    summary
                        .at(&["adapter", "name"])
                        .and_then(Json::str)
                        .filter(|s| !s.trim().is_empty()),
                );
                if let Ok([segment]) = array(&summary, "segments")
                    && let Some(start) = segment.get("start").and_then(Json::str).and_then(report::parse_time)
                    && first_start.replace(start) == Some(start)
                {
                    reasons.push("same segment start on both sides".into());
                }
                let proof = read_json(&dir, "proof.json").and_then(|p| scene.evidence(&self.spec, &summary, &p));
                for result in [proof, scene.identity(&self.spec, &summary)] {
                    if let Err(e) = result {
                        reasons.push(format!("{side}: {e}"));
                    }
                }
                match scene.measure(&dir, &summary) {
                    Ok(m) => metrics.push(Some(m)),
                    Err(e) => {
                        reasons.push(format!("{side}: {e}"));
                        metrics.push(None);
                    }
                }
                summaries.push((name, summary));
            }
            match compare::admit_scene(&summaries) {
                Ok((errors, stalls)) => {
                    reasons.extend(errors);
                    notes.extend(stalls);
                }
                Err(e) => reasons.push(e),
            }
            pending.push((scene, reasons, metrics));
        }

        // Delay scoring until even the last scene has been checked for a
        // change of build, adapter or launcher.
        let mut conflicts = Vec::new();
        for (key, pin) in [
            ("A vicity_sha256", &builds[0]),
            ("B vicity_sha256", &builds[1]),
            ("adapter", &adapter),
            ("launcher_sha256", &launcher),
        ] {
            if pin.0.len() > 1 {
                conflicts.push(format!("mixed {key} across suite"));
            }
        }
        for (scene, mut reasons, metrics) in pending {
            reasons.extend(conflicts.iter().cloned());
            let status = if reasons.is_empty() {
                tested += 1;
                if let [Some(left), Some(right)] = metrics.as_slice() {
                    for (i, key) in METRICS.iter().enumerate() {
                        let (x, y) = (left.0[i], right.0[i]);
                        if x != y {
                            let decline = if i == 0 { y < x } else { y > x };
                            let changes = if decline { &mut worse } else { &mut better };
                            changes.push(format!("{} {key} {x} -> {y}", scene.id));
                        }
                    }
                }
                "scored"
            } else {
                "diagnostic-only"
            };
            let _ = writeln!(details, "{} ({}) {status} {}", scene.id, scene.kind, reasons.join(", "));
            let mut entry = Json::obj()
                .with("id", scene.id)
                .with("kind", scene.kind)
                .with("scenario_sha256", scene.spec.get("scenario_sha256").unwrap().clone())
                .with("status", status)
                .with("reasons", strings(reasons));
            for (side, m) in ["A", "B"].into_iter().zip(metrics) {
                let _ = writeln!(
                    details,
                    "  {side} {}",
                    m.as_ref().map_or_else(|| "unavailable".into(), Metrics::text)
                );
                entry = entry.with(side, m.as_ref().map_or(Json::Null, Metrics::json));
            }
            scenes.push(entry);
        }
        let required = self.scenes.len();
        let refused = tested != required;
        let status = if refused { "incomplete" } else { "complete" };
        let mut text = String::new();
        let mut json = Json::obj()
            .with("schema", "vicity-suite-result/1")
            .with("comparison", b.is_some());
        for key in ["suite", "lane", "traversal"] {
            let value = self.spec.get(key).and_then(Json::str).unwrap();
            let _ = write!(text, "{value} ");
            json = json.with(key, value);
        }
        // Equal sizes can still mean FSR. Always report the checked policy.
        for key in ["render_policy", "render", "output"] {
            let value = self.spec.get(key).and_then(Json::str).unwrap();
            let _ = write!(text, "{key}={value} ");
            json = json.with(key, value);
        }
        let _ = writeln!(text, "{status} {tested}/{required}");
        let _ = writeln!(
            text,
            "validated={} definition_sha256={}",
            self.validated, self.definition_sha256
        );
        json = json
            .with("validated", self.validated)
            .with("definition_sha256", self.definition_sha256.as_str());
        for key in SHARED_HASHES {
            let value = self.spec.get(key).and_then(Json::str).unwrap();
            let _ = writeln!(text, "{key}={value}");
            json = json.with(key, value);
        }
        for scene in &self.scenes {
            let hash = scene.spec.get("scenario_sha256").and_then(Json::str).unwrap();
            let _ = writeln!(text, "{} scenario_sha256={hash}", scene.id);
        }
        for (key, pin) in [("adapter", &adapter), ("launcher_sha256", &launcher)] {
            let _ = writeln!(text, "{key}={}", pin.value().unwrap_or("unavailable"));
            json = json.with(key, pin.value());
        }
        for (side, build) in ["A", "B"]
            .into_iter()
            .zip(&builds)
            .take(if b.is_some() { 2 } else { 1 })
        {
            let _ = writeln!(text, "{side} vicity_sha256={}", build.value().unwrap_or("unavailable"));
            json = json.with(side, Json::obj().with("vicity_sha256", build.value()));
        }
        if b.is_some() {
            let repeat = builds[0].value().zip(builds[1].value()).map(|(x, y)| x == y);
            json = json.with("repeat", repeat);
            if repeat == Some(true) {
                text.push_str("A/A repeat (same engine build)\n");
            }
            for (direction, changes) in [("worse", &worse), ("better", &better)] {
                for change in changes {
                    let _ = writeln!(text, "{direction} in B (one pair, observed): {change}");
                }
            }
            text.push_str(if refused {
                "REFUSED: incomplete comparison, no winner\n"
            } else {
                "One pair per scene, no statistical winner\n"
            });
        }
        text.push_str(&details);
        for note in &notes {
            let _ = writeln!(text, "note: {note}");
        }
        let json = json
            .with("status", status)
            .with("tested", tested)
            .with("required", required)
            .with("refused", refused)
            .with("worse_in_b", strings(worse))
            .with("better_in_b", strings(better))
            .with("scenes", scenes)
            .with("notes", strings(notes));
        compare::Outcome { refused, text, json }
    }
}

fn strings(values: Vec<String>) -> Vec<Json> {
    values.into_iter().map(Json::from).collect()
}
