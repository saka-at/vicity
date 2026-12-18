//! Offline, one gate run per scene. See SUITES.md for the two v1 contracts.
use crate::{board, compare, json::Json, perf, report};
use std::collections::BTreeSet;
use std::fmt::Write as _;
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

fn hash(j: &Json, key: &str) -> Result<()> {
    let h = string(j, key)?;
    if h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()) {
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
        position(spec, "start")?;
        position(spec, "end")?;
        number(spec, "position_tolerance_m")?;
        number(spec, "distance_tolerance_m")?;
        if number(spec, "heading_deg")? >= 360. || number(spec, "heading_tolerance_deg")? > 180. {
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
        let mut earliest = 0;
        for cp in array(spec, "checkpoints")? {
            let name = string(cp, "id")?;
            let from = count(cp, "from_ms")?;
            let to = count(cp, "to_ms")?;
            let distance = number(cp, "distance_m")?;
            earliest = from.max(earliest + 1);
            if !names.insert(name) || earliest > to || to > duration || distance < last_distance {
                return Err(format!("invalid checkpoint {name}"));
            }
            last_distance = distance;
            checkpoints.push(Checkpoint {
                id: name.into(),
                from,
                to,
                point: position(cp, "position")?,
                distance,
            });
        }
        let end = number(spec, "end_distance_m")?;
        if checkpoints.is_empty()
            || end < last_distance
            || (kind != "on-foot" && end <= number(spec, "distance_tolerance_m")?)
        {
            return Err("missing checkpoints or invalid route distance".into());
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

/// All scenes inherit one cache lane, traversal, build and rendering configuration.
pub struct Suite {
    spec: Json,
    scenes: Vec<Scene>,
    validated: bool,
}

impl Suite {
    pub fn parse(text: &str) -> Result<Self> {
        let spec = parse(text)?;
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
        for key in ["vicity_sha256", "title_sha256", "save", "settings_sha256"] {
            hash(&spec, key)?;
        }
        expect(&spec, "fg", false)?;
        if !matches!(spec.get("rt"), Some(Json::Bool(_))) || (n == 7 && spec.get("rt") != Some(&Json::Bool(true))) {
            return Err("invalid RT state (Full7 requires RT)".into());
        }
        string(&spec, "preset")?;
        let valid_size = |s: &str| s.parse::<u32>().is_ok_and(|v| v > 0);
        if !string(&spec, "render")?
            .split_once('x')
            .is_some_and(|(x, y)| valid_size(x) && valid_size(y))
        {
            return Err("expected render widthxheight".into());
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
        })
    }
}

fn near(a: [f64; 3], b: [f64; 3], tolerance: f64) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]) <= tolerance
}

impl Scene {
    fn progress(&self, proof: &Json, duration: u64) -> Result<()> {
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
            if string(seen, "id")? != cp.id
                || time <= last_time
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
        for key in ["suite", "lane", "traversal", "render", "fg", "rt", "preset"] {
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
        // A kept row can straddle the start marker. Its presents also need
        // readiness, even when the marker itself came late enough.
        let first = array(span, "intervals")?
            .iter()
            .find_map(|row| match row {
                Json::Arr(parts) => match parts.as_slice() {
                    [Json::Num(start), _, Json::Bool(true)] => Some(*start),
                    _ => None,
                },
                _ => None,
            })
            .ok_or("no kept intervals")?;
        for key in ["world_ready_ms", "camera_ready_ms", "route_ready_ms"] {
            if count(proof, key)? as f64 >= origin + first.min(0.) {
                return Err(format!("timing began before {key}"));
            }
        }
        let duration = count(span, "duration_ms")?;
        if count(proof, "duration_ms")? != duration || duration < self.duration || duration - self.duration >= 500 {
            return Err("truncated route or wrong duration".into());
        }
        if count(span, "scored_us")? < count(&self.spec, "min_scored_ms")? * 1000 {
            return Err("insufficient scored time".into());
        }
        self.progress(proof, duration)
    }

    fn identity(&self, suite: &Json, summary: &Json) -> Result<()> {
        let build = summary.at(&["identity", "build"]).ok_or("missing build")?;
        for key in ["vicity_sha256", "title_sha256", "save", "settings_sha256"] {
            expect(build, key, string(suite, key)?)?;
        }
        hash(build, "launcher_sha256")?;
        expect(
            build,
            "input",
            format!("scenario:{}", string(&self.spec, "scenario_sha256")?),
        )?;
        string(field(summary, "adapter")?, "name")?;
        let settings = field(summary, "settings")?;
        expect(settings, "game.frame_generation", "off")?;
        if let Some(audit) = settings.get("gate.audited_scene") {
            if audit.str().and_then(|s| s.split_once(" to ")).map(|(size, _)| size) != Some(string(suite, "render")?) {
                return Err("conflicting audited render dimensions".into());
            }
        }
        if summary.get("person_input") != Some(&Json::Null) {
            return Err("manual input or missing person_input".into());
        }
        Ok(())
    }

    // Reconstruct from the actual presents. Never accept an estimated board or
    // silently replace the saved summary (including launcher provenance).
    fn measure(&self, dir: &Path, summary: &Json) -> Result<Metrics> {
        let log = read(dir, "vicity.log")?;
        for line in log.lines() {
            if line.contains("gate.ps1: pad step not written") {
                return Err("pad step not written".into());
            }
            if line.contains("gate.ps1: route started:")
                && (self.kind != "flyover" || line.contains("camera: the game's"))
            {
                return Err("scripted flyover substitution or camera fallback".into());
            }
        }
        let thresholds = field(summary, "thresholds")?;
        let t = report::Thresholds {
            min_play_s: self.duration as f64 / 1000.,
            skip_s: number(thresholds, "skip_s")?,
            ..Default::default()
        };
        let mut run = report::summarise("vicity.log", &log, &t);
        if run.verdict != report::Verdict::Pass || run.exit_code != Some(0) || run.gate.killed.is_some() {
            return Err("log does not confirm PASS and clean exit".into());
        }
        run.perf = perf::parse(&read(dir, "perf.csv")?)?;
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
        let b = run
            .board_measured()
            .filter(|b| b.per_frame)
            .ok_or("missing exact presents")?;
        let minimum = number(&self.spec, "min_draws")?;
        let [seg] = run.gate.segments.as_slice() else {
            return Err("expected one segment".into());
        };
        let rows = board::inside(&run.perf, &[(seg.start, seg.end.ok_or("unfinished segment")?)]);
        if board::eligibility(rows, t.min_draws).any(|(row, keep)| keep && row.draws.is_none_or(|d| d < minimum)) {
            return Err("insufficient draws".into());
        }
        Ok(Metrics([
            b.fps_average,
            b.ms_p99,
            b.per_minute(b.over_50),
            b.per_minute(b.over_100),
            b.longest_ms,
        ]))
    }
}

fn read(dir: &Path, name: &str) -> Result<String> {
    std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{name}: {e}"))
}

fn read_json(dir: &Path, name: &str) -> Result<Json> {
    parse(&read(dir, name)?).map_err(|e| format!("{name}: {e}"))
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
    fn json(&self) -> Json {
        METRICS.iter().zip(self.0).fold(Json::obj(), |j, (k, v)| j.with(k, v))
    }
    fn text(&self) -> String {
        let [fps, p99, h50, h100, max] = self.0;
        format!("average {fps:.3} fps, p99 {p99:.3} ms, >50/100 ms {h50:.3}/{h100:.3} per minute, max {max:.3} ms")
    }
}

impl Suite {
    /// Check a set, or compare the matched scenes of two sets. A single
    /// observation per side gives descriptive changes, never a statistical win.
    pub fn evaluate(&self, a: &Path, b: Option<&Path>) -> compare::Outcome {
        let mut scenes = Vec::new();
        let mut tested = 0;
        let mut details = String::new();
        let mut regressions = Vec::new();
        let mut notes = Vec::new();
        for scene in &self.scenes {
            let mut summaries = Vec::new();
            let mut reasons = Vec::new();
            let mut metrics = Vec::new();
            if !self.validated {
                reasons.push("unvalidated route".to_string());
            }
            for (side, root) in [("A", Some(a)), ("B", b)] {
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
            if !summaries.is_empty() {
                match compare::admit_scene(&summaries) {
                    Ok((errors, stalls)) => {
                        reasons.extend(errors);
                        notes.extend(stalls);
                    }
                    Err(e) => reasons.push(e),
                }
            }
            let status = if reasons.is_empty() {
                tested += 1;
                if let [Some(left), Some(right)] = metrics.as_slice() {
                    for (i, key) in METRICS.iter().enumerate() {
                        let (x, y) = (left.0[i], right.0[i]);
                        let worse = if i == 0 { y < x } else { y > x };
                        if worse {
                            regressions.push(format!("{} {key} {x} -> {y}", scene.id));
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
        for change in &regressions {
            let _ = writeln!(text, "REGRESSION: {change}");
        }
        let mut json = Json::obj()
            .with("schema", "vicity-suite-result/1")
            .with("comparison", b.is_some());
        for key in ["suite", "lane", "traversal"] {
            let value = self.spec.get(key).and_then(Json::str).unwrap();
            let _ = write!(text, "{value} ");
            json = json.with(key, value);
        }
        let _ = writeln!(text, "{status} {tested}/{required}");
        if b.is_some() {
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
            .with("regressions", strings(regressions))
            .with("scenes", scenes)
            .with("notes", strings(notes));
        compare::Outcome { refused, text, json }
    }
}

fn strings(values: Vec<String>) -> Vec<Json> {
    values.into_iter().map(Json::from).collect()
}
