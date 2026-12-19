//! Tune: the classic launcher's benchmark (`vicity.ps1` `$TuneSteps`,
//! `Measure-RunFps`, `Invoke-Tune`). The game runs once per step with less
//! world detail each time, loads the player's save by itself (scripted pad
//! presses) and turns the camera round the busiest view, uncapped; the step
//! kept is the most detailed one that reaches the frame rate picked, else the
//! one that came closest.
//!
//! Three parts:
//! - the pure part: the steps, reading a run's log ([`measure`]), and what to
//!   keep and recommend ([`decide`], [`recommend`]); unit tests feed it made-up
//!   log lines in the engine's format;
//! - [`Guard`]: a copy of everything a start can change in the install (the
//!   settings, `bin\`, the mods, the add-ons' folders), taken before the first
//!   run and put back after the last one, also after a Stop, a crash of the
//!   game or of the launcher (the copy and its journal stay in
//!   `data\vicity-tune` until they are put back: [`recover`]);
//! - [`RunData`]: the runs' own data folder (a copy of the player's saves,
//!   storage and game settings in `data\vicity-tune\run-<stamp>`), so that no
//!   run writes the install's `data\<title id>`; what the runs saved there is
//!   kept as a backup afterwards, never put back over or dropped;
//! - [`run`]: the runs themselves.
//!
//! Unlike the classic launcher, nothing is applied at the end: the result
//! names the settings, and the player takes them or not.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::fetch::R;
use crate::game;
use crate::hardware::Hardware;
use crate::i18n::tr;
use crate::launch::Settings;
use crate::start;

// ---------- the steps ----------

/// The highest frame rate Tune aims for. The window offers the classic launcher's list (30, 40, 45, 50, 60, 75,
/// 90, 120 fps); the command line takes any up to this one, as the classic `-Tune <fps>` took any.
pub const MAX_TARGET: u32 = 1000;

/// One step: a name (for the report file; the window has its own words for each step, by number) and the
/// settings it sets over the run's base.
pub struct Step {
    pub name: &'static str,
    pub set: &'static [(&'static str, &'static str)],
}

/// `$TuneSteps`, in order: the most detail first.
// i18n-ignore-start: the report file's step names (English; `--tune` shows `step_shown`)
pub const STEPS: [Step; 6] = [
    Step {
        name: "the profile's detail",
        set: &[],
    },
    Step {
        name: "draw distance 0.75, grass 0.5",
        set: &[("D_lod_scale", "0.75"), ("D_grass_lod", "0.5")],
    },
    Step {
        name: "draw distance 0.75, grass 0.25, small objects 2",
        set: &[
            ("D_lod_scale", "0.75"),
            ("D_grass_lod", "0.25"),
            ("D_small_cull_threshold", "2"),
        ],
    },
    Step {
        name: "draw distance 0.5, grass 0.25, small objects 4",
        set: &[
            ("D_lod_scale", "0.5"),
            ("D_grass_lod", "0.25"),
            ("D_small_cull_threshold", "4"),
        ],
    },
    Step {
        name: "as above, shadows and reflections medium",
        set: &[
            ("D_lod_scale", "0.5"),
            ("D_grass_lod", "0.25"),
            ("D_small_cull_threshold", "4"),
            ("D_directional_shadow_quality", "medium"),
            ("D_reflection_quality", "medium"),
        ],
    },
    Step {
        name: "as above, upscaler Quality (renders at 2/3 size)",
        set: &[
            ("D_lod_scale", "0.5"),
            ("D_grass_lod", "0.25"),
            ("D_small_cull_threshold", "4"),
            ("D_directional_shadow_quality", "medium"),
            ("D_reflection_quality", "medium"),
            ("UpscaleQuality", "Quality"),
        ],
    },
];
// i18n-ignore-end

/// A step's name in the player's words (`--tune`'s report; English: the report file's [`STEPS`] name).
fn step_shown(i: usize) -> String {
    match i {
        0 => tr!("tune.step_1"),
        1 => tr!("tune.step_2"),
        2 => tr!("tune.step_3"),
        3 => tr!("tune.step_4"),
        4 => tr!("tune.step_5"),
        5 => tr!("tune.step_6"),
        _ => "?".to_owned(),
    }
}

/// The world-detail settings a run starts from the profile's values for (the classic launcher set every `D_`
/// setting to Profile; the picture and comfort ones, field of view, HDR, exposure, film grain, lens flares,
/// sharpening and motion blur, stay the player's here, so what is measured is what is recommended).
pub const DETAIL_KEYS: [&str; 14] = [
    "DetailPreset",
    "D_texture_detail",
    "D_texture_streaming_quality",
    "D_lod_scale",
    "D_grass_lod",
    "D_small_cull_threshold",
    "D_directional_shadow_quality",
    "D_reflection_quality",
    "D_global_illumination_quality",
    "D_volumetrics_quality",
    "D_particle_quality",
    "D_hair_gpu_memory_budget",
    "D_rt_directional_shadows",
    "D_rt_dynamic_shadows",
];

/// The scripted pad presses: A through the start screens (press to start, Continue: the save loads), then the
/// right stick turns the camera. Seconds since the engine started (`vicity-hle` gameinput script.rs).
pub const INPUT_SCRIPT: &str =
    "45s press A\r\n60s press A\r\n75s press A\r\n90s press A\r\n20s stick r 0.6 0\r\n";

/// Overall run limit, including loading and sampling (a first start compiles shaders).
pub const MAX_RUN: Duration = Duration::from_secs(7 * 60);
/// This long in the world, then the game is closed.
pub const IN_WORLD: Duration = Duration::from_secs(100);
/// How often the log is looked at for the world.
pub const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long a closed game has to go before it is ended.
pub const CLOSE_WAIT: Duration = Duration::from_secs(25);
/// Draws a frame from which a log line is the world (the menus draw tens): `, (\d{4,}) draws/frame`.
pub const WORLD_DRAWS: u64 = 1000;
/// Draws a frame from which a line counts for the frame rate.
pub const MEASURE_DRAWS: u64 = 1500;
/// Seconds after the first such line before lines count (the world still streams in).
pub const SETTLE_S: u32 = 40;
/// Lines needed for a reading.
pub const MIN_READINGS: usize = 8;

/// The settings a run starts with: the player's, with the world detail from the profile, 1080p, DLSS on a GeForce
/// RTX and FSR elsewhere at native size (anti-aliasing only), the step's own, no frame rate cap, no frame
/// generation, and the pad presses (`Invoke-Tune`'s loop).
pub fn run_settings(s: &mut Settings, rtx: bool, step: &Step, script: &Path) {
    base(s, rtx);
    s.set("Intro", "Skip");
    s.set("FsrVersion", "Auto");
    for (k, v) in step.set {
        s.set(k, v);
    }
    s.set("FrameRate", "Uncapped");
    s.set("FrameGen", "Off");
    let extra: Vec<String> = [
        s.get("Extra").to_owned(),
        format!("VICITY_INPUT_SCRIPT={}", script.display()),
    ]
    .into_iter()
    .filter(|e| !e.is_empty())
    .collect();
    s.set("Extra", &extra.join(";"));
}

fn base(s: &mut Settings, rtx: bool) {
    for k in DETAIL_KEYS {
        s.set(k, "Profile");
    }
    s.set("Resolution", "1080p");
    s.set("Upscaler", if rtx { "DLSS" } else { "FSR" });
    s.set("UpscaleQuality", "Native");
}

/// What the player is offered for the step kept: the settings the classic launcher saved by itself (the run's
/// picture and the step's detail, with the frame rate capped at the target).
pub fn recommend(rtx: bool, target: u32, step: usize) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = DETAIL_KEYS
        .iter()
        .map(|k| ((*k).to_owned(), "Profile".to_owned()))
        .collect();
    let mut put = |k: &str, v: &str| match out.iter_mut().find(|(ok, _)| ok == k) {
        Some(slot) => slot.1 = v.to_owned(),
        None => out.push((k.to_owned(), v.to_owned())),
    };
    put("Resolution", "1080p");
    put("Upscaler", if rtx { "DLSS" } else { "FSR" });
    put("UpscaleQuality", "Native");
    if let Some(st) = STEPS.get(step) {
        for (k, v) in st.set {
            put(k, v);
        }
    }
    put("FrameRate", &target.to_string());
    out
}

// ---------- reading a run's log ----------

/// A line without its colour codes (`ESC [ ... m`).
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            let mut j = it.clone();
            j.next();
            let mut ok = false;
            while let Some(&d) = j.peek() {
                if d.is_ascii_digit() || d == ';' {
                    j.next();
                } else {
                    ok = d == 'm';
                    break;
                }
            }
            if ok {
                j.next();
                it = j;
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// The digits right before `at` in `s` (as many as there are).
fn digits_before(s: &str, at: usize) -> &str {
    let head = &s[..at];
    let start = head
        .char_indices()
        .rev()
        .find(|&(_, c)| !c.is_ascii_digit())
        .map_or(0, |(i, c)| i + c.len_utf8());
    &head[start..]
}

/// The draws of a `, <n> draws/frame` in `s` (the first), if it has one.
fn draws_in(s: &str) -> Option<(u64, usize)> {
    let mut from = 0;
    while let Some(i) = s[from..].find(" draws/frame") {
        let at = from + i;
        let d = digits_before(s, at);
        if !d.is_empty() && s[..at - d.len()].ends_with(", ") {
            return d.parse().ok().map(|n| (n, d.len()));
        }
        from = at + 1;
    }
    None
}

/// The first `hh:mm:ss.<digits>Z` of a line, as seconds of the day.
fn time_of(s: &str) -> Option<(u32, usize)> {
    let b = s.as_bytes();
    let dig = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    for i in 0..b.len() {
        if dig(i)
            && dig(i + 1)
            && b.get(i + 2) == Some(&b':')
            && dig(i + 3)
            && dig(i + 4)
            && b.get(i + 5) == Some(&b':')
            && dig(i + 6)
            && dig(i + 7)
            && b.get(i + 8) == Some(&b'.')
            && dig(i + 9)
        {
            let mut j = i + 9;
            while dig(j) {
                j += 1;
            }
            if b.get(j) == Some(&b'Z') {
                let n = |a: usize| u32::from(b[a] - b'0') * 10 + u32::from(b[a + 1] - b'0');
                return Some((n(i) * 3600 + n(i + 3) * 60 + n(i + 6), j + 1));
            }
        }
    }
    None
}

/// The engine's frame line (vicity-gpu host.rs, about every 5 s):
/// `<date>T<hh:mm:ss.ffffff>Z  INFO vicity_gpu::host: 57.3 fps, 17.5 ms/frame (...), 9654 draws/frame; ...`.
/// Its time (seconds of the day), frame rate and draws, as `Measure-RunFps` reads it:
/// `(\d\d:\d\d:\d\d)\.\d+Z.*host: ([\d.]+) fps, .*?, (\d+) draws/frame`.
pub fn frame_line(line: &str) -> Option<(u32, f64, u64)> {
    let (t, after_time) = time_of(line)?;
    let rest = &line[after_time..];
    // The last "host: <number> fps, " of the line (the regex's greedy `.*`).
    let mut best = None;
    let mut from = 0;
    while let Some(i) = rest[from..].find("host: ") {
        let at = from + i + "host: ".len();
        let num_len = rest[at..]
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len() - at);
        if num_len > 0 && rest[at + num_len..].starts_with(" fps, ") {
            best = Some((at, num_len));
        }
        from = at;
    }
    let (at, num_len) = best?;
    // `[\d.]+` read as a number: "57.3", not "5.7.3".
    let fps: f64 = rest[at..at + num_len].parse().ok()?;
    let (draws, _) = draws_in(&rest[at + num_len + " fps, ".len()..])?;
    Some((t, fps, draws))
}

/// Whether the log shows the world: a `, <4 or more digits> draws/frame` anywhere.
pub fn in_world(text: &str) -> bool {
    text.lines().any(|l| {
        let l = strip_ansi(l);
        draws_in(&l).is_some_and(|(n, len)| len >= 4 && n >= WORLD_DRAWS)
    })
}

/// What a run's log gave.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    /// The median frame rate (the upper one of an even count, as the classic launcher took it), None below
    /// [`MIN_READINGS`] lines.
    pub fps: Option<f64>,
    /// Frame lines counted.
    pub lines: usize,
}

/// `Measure-RunFps`: the frame lines at [`MEASURE_DRAWS`] or more, from [`SETTLE_S`] seconds after the first of
/// them, their median. A day turning over during the run counts on (the classic launcher lost those lines).
pub fn measure(text: &str) -> Reading {
    let mut v: Vec<f64> = Vec::new();
    let mut from: Option<u32> = None;
    let mut last = 0u32;
    let mut days = 0u32;
    for raw in text.lines() {
        let line = strip_ansi(raw);
        let Some((t, fps, draws)) = frame_line(&line) else {
            continue;
        };
        if draws < MEASURE_DRAWS || !fps.is_finite() {
            continue;
        }
        if from.is_some() && t + 3600 < last {
            days += 1;
        }
        last = t;
        let t = t + days * 86_400;
        let f = *from.get_or_insert(t);
        if t >= f && t - f >= SETTLE_S {
            v.push(fps);
        }
    }
    let lines = v.len();
    if lines < MIN_READINGS {
        return Reading { fps: None, lines };
    }
    v.sort_by(f64::total_cmp);
    // `$v[[int]($v.Count / 2)]`: PowerShell rounds half the count to even, so an odd count whose half rounds up
    // (11, 15, 19 lines) takes the line above the middle one.
    let half = lines / 2;
    let m = v[if lines % 2 == 1 && half % 2 == 1 {
        half + 1
    } else {
        half
    }];
    // `if ($fps)`: a reading of 0 is none.
    Reading {
        fps: (m > 0.0).then_some(m),
        lines,
    }
}

// ---------- deciding ----------

/// How measurement finished, independent of the reading and subsequent teardown.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RunEnd {
    Completed,
    EndedEarly,
    Stopped,
    WorldTimedOut,
    SamplingTimedOut,
}

/// Only a child confirmed running at the close request can complete a measurement.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Close {
    NotRunning,
    Clean,
    Failed,
    TimedOut,
}

impl Close {
    fn after_request(exit_success: Option<bool>, deadline_reached: bool) -> Option<Self> {
        match exit_success {
            Some(true) => Some(Self::Clean),
            Some(false) => Some(Self::Failed),
            None if deadline_reached => Some(Self::TimedOut),
            None => None,
        }
    }
}

fn measurement_end(
    running: bool,
    stopped: bool,
    elapsed: Duration,
    in_world: Option<Duration>,
) -> Option<RunEnd> {
    if stopped {
        Some(RunEnd::Stopped)
    } else if !running {
        Some(RunEnd::EndedEarly)
    } else if in_world.is_some_and(|t| t >= IN_WORLD) {
        Some(RunEnd::Completed)
    } else if elapsed >= MAX_RUN {
        Some(if in_world.is_some() {
            RunEnd::SamplingTimedOut
        } else {
            RunEnd::WorldTimedOut
        })
    } else {
        None
    }
}

impl RunEnd {
    fn at_close(self, close: Close) -> Self {
        // The game can exit between the last poll and the close request.
        if self == Self::Completed && close == Close::NotRunning {
            Self::EndedEarly
        } else {
            self
        }
    }
}

/// One run of the game.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    /// Its step (index into [`STEPS`]).
    pub step: usize,
    pub fps: Option<f64>,
    pub lines: usize,
    /// The log showed the world.
    pub world: bool,
    pub end: RunEnd,
    pub close: Close,
    /// Kept for launchers reading the original progress and report format.
    pub ended_early: bool,
    /// Seconds the game ran.
    pub secs: u64,
}

/// What the runs come to.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// The step to recommend: the first (most detailed) that reached the target, else the fastest one.
    pub kept: Option<usize>,
    /// Its frame rate.
    pub fps: Option<f64>,
    pub reached: bool,
    pub restore_failed: bool,
}

/// Whether the runs can stop here: this run reached the target (`if ($fps -ge $target) { break }`).
pub fn reached(target: u32, run: &Run) -> bool {
    run.end == RunEnd::Completed && run.fps.is_some_and(|f| f >= f64::from(target))
}

/// `Invoke-Tune`'s choice: the most detailed step that reaches the target, else the step closest to it (the
/// fastest; the earlier of two alike). No reading at all: nothing (the classic launcher then kept the first step).
pub fn decide(target: u32, runs: &[Run]) -> Outcome {
    if let Some(r) = runs.iter().find(|r| reached(target, r)) {
        return Outcome {
            kept: Some(r.step),
            fps: r.fps,
            reached: true,
            restore_failed: false,
        };
    }
    let mut best: Option<&Run> = None;
    for r in runs.iter().filter(|r| r.end == RunEnd::Completed) {
        if let Some(f) = r.fps
            && best.and_then(|b| b.fps).is_none_or(|bf| f > bf)
        {
            best = Some(r);
        }
    }
    Outcome {
        kept: best.map(|r| r.step),
        fps: best.and_then(|r| r.fps),
        reached: false,
        restore_failed: false,
    }
}

/// A stopped or failed session cannot offer even an earlier step. A journal left
/// behind can mean cleanup failed even when the file copies all succeeded.
fn final_outcome(
    target: u32,
    runs: &[Run],
    stopped: bool,
    failed: Option<&str>,
    restore_problems: &[String],
    journal_pending: bool,
) -> Outcome {
    let restore_failed = !restore_problems.is_empty() || journal_pending;
    if stopped || failed.is_some() || restore_failed {
        return Outcome {
            restore_failed,
            ..Outcome::default()
        };
    }
    decide(target, runs)
}

/// The report file's text (`logs\tune-*.txt`, the classic launcher's format, in English).
// i18n-ignore-start: the report file stays English (`report_shown` is the player's)
pub fn report_text(
    target: u32,
    runs: &[Run],
    o: &Outcome,
    stopped: bool,
    failed: Option<&str>,
    save: Option<&str>,
) -> String {
    let name = |i: usize| STEPS.get(i).map_or("?", |s| s.name);
    let head = match (o.kept, o.reached) {
        (Some(k), true) => format!("Recommended: {} (reaches {target} fps).", name(k)),
        (Some(k), false) => format!(
            "No step reached {target} fps; the closest: {} ({} fps).",
            name(k),
            o.fps.unwrap_or_default()
        ),
        (None, _) if o.restore_failed => {
            "Nothing to recommend. Recommendations withheld because restore did not finish.".into()
        }
        (None, _) if runs.iter().any(|r| r.fps.is_some()) => "Nothing to recommend.".to_owned(),
        (None, _) => "No run gave a frame rate reading: nothing to recommend.".to_owned(),
    };
    let mut lines = vec![head];
    if stopped {
        lines.push("Stopped before the end.".into());
    }
    if let Some(e) = failed {
        lines.push(format!("The game did not start: {e}"));
    }
    if o.kept.is_some() {
        lines.push(match save {
            Some(n) => format!("Played on the save preset {n}; your own save was put back."),
            None => "Played on your own save.".into(),
        });
        lines.push("Nothing was changed: the launcher offers these settings to take.".into());
    }
    lines.push(String::new());
    for r in runs {
        let mut line = match r.fps {
            Some(f) => format!("{}: {f} fps", name(r.step)),
            None => format!("{}: no reading", name(r.step)),
        };
        line.push_str(match r.end {
            RunEnd::Completed if r.fps.is_none() => " (excluded: no usable samples)",
            RunEnd::Completed => "",
            RunEnd::EndedEarly => " (excluded: game exited or could not be tracked before close)",
            RunEnd::Stopped => " (excluded: stopped by the user)",
            RunEnd::WorldTimedOut => " (excluded: never reached the world in time)",
            RunEnd::SamplingTimedOut => " (excluded: sampling window cut short by the run limit)",
        });
        line.push_str(match r.close {
            Close::Failed => " (warning: non-zero exit during close)",
            Close::TimedOut => " (warning: close timed out, forced termination requested)",
            Close::Clean | Close::NotRunning => "",
        });
        lines.push(line);
    }
    lines.iter().map(|l| format!("{l}\r\n")).collect()
}
// i18n-ignore-end

/// Localized CLI summary. Detailed diagnostics are in the English report file.
pub fn report_shown(
    target: u32,
    runs: &[Run],
    o: &Outcome,
    stopped: bool,
    failed: Option<&str>,
    save: Option<&str>,
) -> String {
    if crate::i18n::code() == "en" {
        return report_text(target, runs, o, stopped, failed, save);
    }
    let head = match (o.kept, o.reached) {
        (Some(k), true) => tr!("tune.report.reached", step = step_shown(k), target = target),
        (Some(k), false) => tr!(
            "tune.report.closest",
            target = target,
            step = step_shown(k),
            fps = o.fps.unwrap_or_default()
        ),
        (None, _) if runs.iter().any(|r| r.fps.is_some()) => tr!("ui.tune.head_none"),
        (None, _) => tr!("tune.report.none"),
    };
    let mut lines = vec![head];
    if stopped {
        lines.push(tr!("tune.report.stopped"));
    }
    if let Some(e) = failed {
        lines.push(tr!("tune.report.failed", error = e));
    }
    if o.kept.is_some() {
        lines.push(match save {
            Some(n) => tr!("tune.report.save_preset", name = n),
            None => tr!("tune.report.save_own"),
        });
        lines.push(tr!("tune.report.nothing_changed"));
    }
    lines.push(String::new());
    for r in runs {
        lines.push(match r.fps {
            Some(f) => tr!("tune.report.run_fps", step = step_shown(r.step), fps = f),
            None => tr!("tune.report.run_none", step = step_shown(r.step)),
        });
    }
    lines.iter().map(|l| format!("{l}\r\n")).collect()
}

// ---------- putting everything back ----------

/// What was at a guarded place before the runs.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Dir,
    Absent,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    /// Under the install, `\`-separated.
    pub rel: String,
    pub kind: Kind,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Journal {
    entries: Vec<Entry>,
    /// The game a run started, ended if it still runs when the copy is put back.
    game_pid: Option<u32>,
    /// The pad presses' file, deleted.
    input: Option<String>,
}

/// The folder the copy and its journal are kept in until they are put back.
pub fn work_dir(root: &Path) -> PathBuf {
    root.join("data").join("vicity-tune")
}

/// Everything a start can change in the install, under it: the settings, `bin\` (the engine's folder: the mod menu,
/// OptiScaler, DLSS and XeSS are put there, an update of the engine takes its place), the mods folder and the
/// add-ons' own folders. Not guarded: the logs (each run writes its own, kept), the shader cache (it only gains the
/// shaders a run compiles), the game folder (nothing writes there) and the game's data folder `data\<title id>`
/// (the runs play in their own, [`RunData`]: the saves are never put back over what is there). A link (a junction
/// or a symbolic link) inside a guarded folder is left as it is, and what it points to is not copied.
pub fn guarded() -> Vec<String> {
    [
        "vicity.ini",
        "profiles.json",
        "bin",
        "mods",
        "vise",
        "vise-scripts",
        "sixm",
        "ultrawide",
        "menyoo",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// What a Tune of an earlier version also guarded in the game's data folder, `data\<title id>\<name>`: a journal
/// may still list them, with their copy in `backup\data\<title id>`. The saves and the storage among them are
/// never put back ([`keep_old_copies`]); the others are, as then.
const OLD_TITLE_PLACES: [&str; 5] = [
    "settings.ini",
    "launcher-wrote.ini",
    "saves",
    "storage",
    "temp",
];

/// An entry of an earlier version's journal that is the saves or the storage of a title (`data\<id>\saves`).
fn is_old_save_place(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('\\').collect();
    parts.len() == 3
        && parts[0].eq_ignore_ascii_case("data")
        && (parts[2].eq_ignore_ascii_case("saves") || parts[2].eq_ignore_ascii_case("storage"))
}

fn rel_path(rel: &str) -> PathBuf {
    rel.split('\\').collect()
}

/// A run's logs are left as it left them (a crash can still be reported).
fn is_log(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("log"))
}

fn modified(m: &fs::Metadata) -> Option<std::time::SystemTime> {
    m.modified().ok()
}

/// The same file: size and time of the last write.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => {
            x.is_file() && y.is_file() && x.len() == y.len() && modified(&x) == modified(&y)
        }
        _ => false,
    }
}

/// A copy with the source's time of the last write.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    if let Ok(m) = fs::symlink_metadata(to)
        && m.permissions().readonly()
    {
        let mut p = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        let _ = fs::set_permissions(to, p);
    }
    fs::copy(from, to)?;
    let src = fs::metadata(from)?;
    if let (Some(t), Ok(dst)) = (modified(&src), fs::metadata(to))
        && modified(&dst) != Some(t)
    {
        // A read-only copy keeps the time fs::copy gave it (Windows copies it already).
        if let Ok(f) = fs::OpenOptions::new().write(true).open(to) {
            let _ = f.set_modified(t);
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    copy_dir_but(from, to, &|_| false)
}

/// [`copy_dir`] without the folders `skip` names (at any depth).
fn copy_dir_but(from: &Path, to: &Path, skip: &dyn Fn(&str) -> bool) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let ft = e.file_type()?;
        let dest = to.join(e.file_name());
        if ft.is_dir() {
            if skip(&e.file_name().to_string_lossy()) {
                continue;
            }
            copy_dir_but(&e.path(), &dest, skip)?;
        } else if ft.is_file() {
            copy_file(&e.path(), &dest)?;
        }
    }
    Ok(())
}

/// A link (a junction or a symbolic link): not followed, not copied, left in place.
fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn remove_any(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        // The link only, not what it points to.
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(p).or_else(|_| fs::remove_dir(p)),
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(m) => {
            if m.permissions().readonly() {
                let mut perm = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = fs::set_permissions(p, perm);
            }
            fs::remove_file(p)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// What a run made that was not there before goes, except its logs (and the folders they are in).
fn remove_new(c: &Path, problems: &mut Vec<String>) {
    if is_link(c) {
        return;
    }
    if c.is_dir() {
        if let Ok(rd) = fs::read_dir(c) {
            for e in rd.flatten() {
                remove_new(&e.path(), problems);
            }
        }
        // Left when a log is still in it.
        let _ = fs::remove_dir(c);
    } else if !is_log(c)
        && let Err(e) = remove_any(c)
    {
        problems.push(format!("{}: {e}", c.display()));
    }
}

fn names(d: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    fs::read_dir(d)?.map(|e| e.map(|e| e.file_name())).collect()
}

/// `cur` made as `bk` is: what is not in `bk` goes (a log stays), what differs is copied back. A link in `cur` is
/// left alone. An unreadable copy changes nothing.
fn sync_dir(bk: &Path, cur: &Path, problems: &mut Vec<String>) {
    let kept = match names(bk) {
        Ok(n) => n,
        Err(e) => {
            problems.push(format!("{}: {e}", bk.display()));
            return;
        }
    };
    if let Err(e) = fs::create_dir_all(cur) {
        problems.push(format!("{}: {e}", cur.display()));
        return;
    }
    match names(cur) {
        Ok(now) => {
            for n in now {
                if !kept.contains(&n) {
                    remove_new(&cur.join(&n), problems);
                }
            }
        }
        Err(e) => problems.push(format!("{}: {e}", cur.display())),
    }
    for n in kept {
        let c = cur.join(&n);
        let b = bk.join(&n);
        if is_link(&c)
            && let Err(e) = remove_any(&c)
        {
            problems.push(format!("{}: {e}", c.display()));
            continue;
        }
        if b.is_dir() {
            if c.exists()
                && !c.is_dir()
                && let Err(e) = remove_any(&c)
            {
                problems.push(format!("{}: {e}", c.display()));
                continue;
            }
            sync_dir(&b, &c, problems);
        } else if b.is_file() {
            if c.is_file() && (is_log(&c) || same_file(&b, &c)) {
                continue;
            }
            if c.is_dir()
                && let Err(e) = remove_any(&c)
            {
                problems.push(format!("{}: {e}", c.display()));
                continue;
            }
            if let Err(e) = copy_file(&b, &c) {
                problems.push(format!("{}: {e}", c.display()));
            }
        }
    }
}

/// The copy of the guarded places, and its journal.
pub struct Guard {
    root: PathBuf,
    journal: Journal,
}

impl Guard {
    fn dir(&self) -> PathBuf {
        work_dir(&self.root)
    }

    /// Copies every guarded place into `data\vicity-tune\backup` and writes the journal last: with no journal,
    /// nothing was changed yet. Fails (and leaves nothing) if a copy fails, or if an earlier copy is still there.
    pub fn take(root: &Path, rels: &[String]) -> R<Guard> {
        let dir = work_dir(root);
        if dir.join("journal.json").exists() || dir.join("backup").exists() {
            return Err(tr!("tune.copy_still_there", path = dir.display()));
        }
        let bk = dir.join("backup");
        let made = (|| -> io::Result<Vec<Entry>> {
            fs::create_dir_all(&bk)?;
            let mut entries = Vec::new();
            for rel in rels {
                let src = root.join(rel_path(rel));
                // Its folder in the copy, even with nothing in it: the title's folder names the title if the
                // journal cannot be read (`rebuild`).
                if let Some(p) = bk.join(rel_path(rel)).parent() {
                    fs::create_dir_all(p)?;
                }
                if is_link(&src) && fs::metadata(&src).is_err() {
                    // A link to a drive that is not there: it would read as missing, and be removed at the end.
                    return Err(io::Error::other(tr!(
                        "tune.link_missing",
                        path = src.display()
                    )));
                }
                let kind = match fs::metadata(&src) {
                    Ok(m) if m.is_dir() => {
                        copy_dir(&src, &bk.join(rel_path(rel)))?;
                        Kind::Dir
                    }
                    Ok(_) => {
                        copy_file(&src, &bk.join(rel_path(rel)))?;
                        Kind::File
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Kind::Absent,
                    Err(e) => return Err(e),
                };
                entries.push(Entry {
                    rel: rel.clone(),
                    kind,
                });
            }
            Ok(entries)
        })();
        let entries = match made {
            Ok(e) => e,
            Err(e) => {
                let _ = fs::remove_dir_all(&bk);
                return Err(tr!("tune.copy_failed", error = e));
            }
        };
        let g = Guard {
            root: root.to_path_buf(),
            journal: Journal {
                entries,
                ..Journal::default()
            },
        };
        if let Err(e) = g.write() {
            let _ = fs::remove_dir_all(&bk);
            return Err(tr!("tune.copy_failed", error = e));
        }
        Ok(g)
    }

    /// The journal, written whole or not at all.
    fn write(&self) -> io::Result<()> {
        let dir = self.dir();
        let tmp = dir.join("journal.tmp");
        {
            use std::io::Write as _;
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(&self.journal).map_err(io::Error::other)?)?;
            // On the disk before it takes the old one's place (a power cut leaves one whole journal).
            f.sync_all()?;
        }
        fs::rename(&tmp, dir.join("journal.json"))
    }

    /// Remembers the game a run started (and the pad presses' file), for [`recover`].
    pub fn note(&mut self, game_pid: Option<u32>, input: Option<&Path>) {
        self.journal.game_pid = game_pid;
        if let Some(i) = input {
            self.journal.input = Some(i.display().to_string());
        }
        let _ = self.write();
    }

    fn load(root: &Path) -> Option<Guard> {
        let text = fs::read(work_dir(root).join("journal.json")).ok()?;
        let journal: Journal = serde_json::from_slice(&text).ok()?;
        Some(Guard {
            root: root.to_path_buf(),
            journal,
        })
    }

    /// A journal that cannot be read: it is only written once the copy is whole, so the copy says what was there
    /// (a guarded place missing from it was not there). The game's folders are found by the title's folder in the
    /// copy.
    fn rebuild(root: &Path) -> Option<Guard> {
        let bk = work_dir(root).join("backup");
        if !bk.is_dir() {
            return None;
        }
        let mut rels = guarded();
        // An earlier version's copy: the title's folder names the title.
        if let Ok(rd) = fs::read_dir(bk.join("data")) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    let tid = e.file_name().to_string_lossy().into_owned();
                    rels.extend(OLD_TITLE_PLACES.iter().map(|p| format!("data\\{tid}\\{p}")));
                }
            }
        }
        let entries = rels
            .into_iter()
            .map(|rel| {
                let kind = match fs::symlink_metadata(bk.join(rel_path(&rel))) {
                    Ok(m) if m.is_dir() => Kind::Dir,
                    Ok(_) => Kind::File,
                    Err(_) => Kind::Absent,
                };
                Entry { rel, kind }
            })
            .collect();
        Some(Guard {
            root: root.to_path_buf(),
            journal: Journal {
                entries,
                ..Journal::default()
            },
        })
    }

    /// Puts every guarded place back as it was. The problems (a file still in use); with none, the copy goes.
    pub fn restore(self) -> Vec<String> {
        let bk = self.dir().join("backup");
        let mut problems = Vec::new();
        // A copy that is gone cannot be put back by trying again: told, and the journal goes all the same.
        let mut lost = Vec::new();
        for e in &self.journal.entries {
            // An earlier version's copy of the saves or the storage is never put back over them (the runs' saves
            // would be lost, and anything an import or a restore put there since): it was kept as a backup instead
            // ([`keep_old_copies`]).
            if is_old_save_place(&e.rel) {
                continue;
            }
            let cur = self.root.join(rel_path(&e.rel));
            let b = bk.join(rel_path(&e.rel));
            match e.kind {
                Kind::Absent => {
                    if is_link(&cur) {
                        continue;
                    }
                    if let Err(x) = remove_any(&cur) {
                        problems.push(format!("{}: {x}", cur.display()));
                    }
                }
                Kind::File => {
                    if !b.is_file() {
                        lost.push(tr!("tune.copy_missing", path = b.display()));
                        continue;
                    }
                    if same_file(&b, &cur) {
                        continue;
                    }
                    if cur.is_dir()
                        && let Err(x) = remove_any(&cur)
                    {
                        problems.push(format!("{}: {x}", cur.display()));
                        continue;
                    }
                    if let Err(x) = copy_file(&b, &cur) {
                        problems.push(format!("{}: {x}", cur.display()));
                    }
                }
                Kind::Dir => {
                    if !b.is_dir() {
                        lost.push(tr!("tune.copy_missing", path = b.display()));
                        continue;
                    }
                    if cur.exists()
                        && !cur.is_dir()
                        && let Err(x) = remove_any(&cur)
                    {
                        problems.push(format!("{}: {x}", cur.display()));
                        continue;
                    }
                    sync_dir(&b, &cur, &mut problems);
                }
            }
        }
        if let Some(i) = &self.journal.input {
            let _ = fs::remove_file(i);
        }
        if problems.is_empty() {
            // The lock is held by the caller: the folder is cleared before another launcher can take it.
            let dir = self.dir();
            let _ = fs::remove_file(dir.join("journal.json"));
            // Never while it holds a copy of saves (an earlier version's, not kept yet): left for the next recovery.
            if !has_old_copies(&self.root) {
                let _ = fs::remove_dir_all(dir.join("backup"));
            }
            // Only once empty: a held lock keeps it (the caller lets go, then removes it).
            let _ = fs::remove_dir(&dir);
        }
        problems.extend(lost);
        problems
    }
}

/// Holds `data\vicity-tune\lock` open, unshared, while Tune runs: another launcher window then leaves the copy
/// alone. Gone with the process.
pub struct Lock(#[allow(dead_code)] fs::File);

pub(crate) fn lock(root: &Path) -> io::Result<Lock> {
    let dir = work_dir(root);
    fs::create_dir_all(&dir)?;
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(dir.join("lock")).map(Lock)
}

/// After the lock is let go: its file and the folder go if nothing else is in it (another launcher may hold a new
/// lock by now, and its copy is never touched).
pub(crate) fn let_go(root: &Path) -> io::Result<()> {
    let dir = work_dir(root);
    fs::remove_file(dir.join("lock"))?;
    fs::remove_dir(&dir)
}

/// Whether a Tune runs now (in this or another launcher).
pub fn running_elsewhere(root: &Path) -> bool {
    held_elsewhere(&work_dir(root).join("lock"))
}

/// Whether another handle holds the lock file `lock` (without sharing).
pub(crate) fn held_elsewhere(lock: &Path) -> bool {
    if !lock.exists() {
        return false;
    }
    let mut o = fs::OpenOptions::new();
    o.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(lock).is_err()
}

/// Whether an earlier Tune's copy still waits to be put back (or a Tune runs now): what it puts back would undo a
/// change made meanwhile.
pub fn pending(root: &Path) -> bool {
    work_dir(root).join("journal.json").exists()
}

/// A Tune cut short (the launcher closed or crashed mid-run): its game ended, everything put back. None when there
/// was nothing to do or another launcher holds the lock (its Tune runs, or it puts the copy back now);
/// Some(problems) else (empty: all put back).
pub fn recover(root: &Path) -> Option<Vec<String>> {
    recover_if(root, game::running)
}

/// [`recover`], `game_runs` telling whether a game runs (after the run's own was ended).
fn recover_if(root: &Path, game_runs: fn() -> bool) -> Option<Vec<String>> {
    let dir = work_dir(root);
    if !dir.exists() {
        return None;
    }
    let held = lock(root).ok()?;
    let r = recover_held(root, game_runs, None);
    drop(held);
    let _ = let_go(root);
    r
}

/// [`recover`], the lock held (and the saves' lock of the title `saves_held`, if one is). The runs' data folders
/// left behind are kept ([`keep_run`]), an earlier version's copy of the saves made a backup ([`keep_old_copies`]),
/// then the rest is put back.
pub(crate) fn recover_held(
    root: &Path,
    game_runs: fn() -> bool,
    saves_held: Option<&str>,
) -> Option<Vec<String>> {
    let dir = work_dir(root);
    let journal = dir.join("journal.json").exists();
    let runs = run_dirs(root);
    if !journal && runs.is_empty() && !has_old_copies(root) {
        // The copy was being made when the launcher stopped (the journal comes last): nothing was changed yet.
        let _ = fs::remove_dir_all(dir.join("backup"));
        let _ = fs::remove_file(dir.join("journal.tmp"));
        return None;
    }
    let g = if journal {
        Guard::load(root).or_else(|| Guard::rebuild(root))
    } else {
        None
    };
    if let Some(pid) = g.as_ref().and_then(|g| g.journal.game_pid)
        && game::game_pids().contains(&pid)
    {
        game::end_pid(pid);
    }
    if game_runs() {
        // A game started meanwhile (the classic launcher): its files are not put back under it.
        return Some(vec![tr!("tune.game_running")]);
    }
    let mut out = Vec::new();
    for r in &runs {
        out.extend(keep_run(root, r, saves_held));
    }
    let (notices, problems) = keep_old_copies(root, saves_held);
    out.extend(problems);
    if journal {
        match g {
            Some(g) => out.extend(g.restore()),
            None => {
                // Neither the journal nor the copy: nothing to put back with.
                let _ = fs::remove_file(dir.join("journal.json"));
                out.push(tr!("tune.copy_lost", path = dir.join("backup").display()));
            }
        }
    } else {
        // A copy cut short changed nothing; one holding a copy of saves stays until that is kept.
        if !has_old_copies(root) {
            let _ = fs::remove_dir_all(dir.join("backup"));
        }
        let _ = fs::remove_file(dir.join("journal.tmp"));
    }
    out.extend(notices);
    Some(out)
}

// ---------- the runs' own data folder ----------

/// A run data folder's name starts so (`run-<yyyyMMdd-HHmmss>`).
const RUN_PREFIX: &str = "run-";
/// What the launcher put in a run data folder, written last when it is made.
const RUN_RECORD: &str = "vicity-run.json";

/// Every file of the saves and storage the launcher put in a run data folder (size and SHA-256): a copy no run
/// wrote in is told by it from one a run changed.
#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
struct RunRecord {
    title: String,
    saves: std::collections::BTreeMap<String, (u64, String)>,
    storage: std::collections::BTreeMap<String, (u64, String)>,
}

/// The data folder of Tune's or the Benchmark's runs, `data\vicity-tune\run-<stamp>` (made new, never one there
/// before): the game's data root for the runs (`VICITY_DATA_DIR`, [`start::Opts::data`]), so that no run writes
/// the install's `data\<title id>`. It holds `<title id>\` with a copy of the player's saves (or a save preset
/// in place of the story's slots), the storage, the game's settings file and what the launcher last wrote into it,
/// and an empty `temp`. Made and kept with the title's saves' lock held.
pub struct RunData {
    root: PathBuf,
    dir: PathBuf,
    title: String,
}

impl RunData {
    /// A new run data folder for the title, with the save preset `preset` (a zip) when given, else Play's bundled
    /// save when the player has none.
    pub(crate) fn make(root: &Path, title_id: &str, preset: Option<&Path>) -> R<RunData> {
        let base = work_dir(root);
        let made = (|| -> io::Result<PathBuf> {
            fs::create_dir_all(&base)?;
            let stamp = start::stamp();
            for n in 0..1000 {
                let name = if n == 0 {
                    format!("{RUN_PREFIX}{stamp}")
                } else {
                    format!("{RUN_PREFIX}{stamp}-{n}")
                };
                let d = base.join(name);
                // Exclusively: a folder that is there already is never taken.
                match fs::create_dir(&d) {
                    Ok(()) => return Ok(d),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            Err(io::ErrorKind::AlreadyExists.into())
        })();
        let dir = made.map_err(|e| tr!("tune.run_data_failed", error = e))?;
        let rd = RunData {
            root: root.to_path_buf(),
            dir,
            title: title_id.to_owned(),
        };
        if let Err(e) = rd.fill(preset) {
            rd.drop_copies();
            return Err(tr!("tune.run_data_failed", error = e));
        }
        Ok(rd)
    }

    /// A folder whose making failed (no run played in it): each copy of a save goes only where the player's own
    /// file is the same (that proves it a copy), the folder only once none is left. What stays is kept as a backup
    /// by the next recovery ([`keep_run`]).
    fn drop_copies(&self) {
        // (Nothing goes through a reparse point on the way from the install: left for the recovery, which says so.)
        if !matches!(crate::saves::link_on_way(&self.root, &self.dir), Ok(None)) {
            return;
        }
        let live = self.root.join("data").join(&self.title);
        let t = self.dir.join(&self.title);
        let mut clean = true;
        for n in ["saves", "storage"] {
            let p = t.join(n);
            if fs::symlink_metadata(&p).is_err() {
                continue;
            }
            let proof = crate::saves::listing(&live.join(n)).unwrap_or_default();
            clean &= crate::saves::remove_listed(&p, &proof).is_ok_and(|left| left.is_empty())
                && fs::symlink_metadata(&p).is_err();
        }
        if clean {
            let _ = remove_no_follow(&self.dir);
        }
    }

    fn fill(&self, preset: Option<&Path>) -> R<()> {
        let at = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
        let live = self.root.join("data").join(&self.title);
        let t = self.dir.join(&self.title);
        fs::create_dir(&t).map_err(|e| at(&t, e))?;
        for n in ["saves", "storage"] {
            let src = live.join(n);
            if is_link(&src) && fs::metadata(&src).is_err() {
                // A link to a drive that is not there: the runs would play without the player's save.
                return Err(tr!("tune.link_missing", path = src.display()));
            }
            if fs::metadata(&src).is_ok_and(|m| m.is_dir()) {
                // With a save preset its story slots take the place of the player's, so those are not copied
                // (and nothing in the copy is deleted for it).
                let skip =
                    |d: &str| n == "saves" && preset.is_some() && crate::bench::is_story_slot(d);
                copy_dir_but(&src, &t.join(n), &skip).map_err(|e| at(&src, e))?;
            }
        }
        fs::create_dir_all(t.join("saves")).map_err(|e| at(&t, e))?;
        for n in ["settings.ini", "launcher-wrote.ini"] {
            let src = live.join(n);
            if src.is_file() {
                copy_file(&src, &t.join(n)).map_err(|e| at(&src, e))?;
            }
        }
        fs::create_dir(t.join("temp")).map_err(|e| at(&t, e))?;
        match preset {
            Some(zip) => crate::bench::install_preset(&self.dir, &self.title, zip)?,
            None => start::bundled_into(&self.root, &self.dir, &self.title)?,
        }
        let rec = RunRecord {
            title: self.title.clone(),
            saves: crate::saves::listing(&t.join("saves")).map_err(|e| at(&t, e))?,
            storage: crate::saves::listing(&t.join("storage")).map_err(|e| at(&t, e))?,
        };
        let file = self.dir.join(RUN_RECORD);
        (|| -> io::Result<()> {
            use std::io::Write as _;
            let mut f = fs::File::create(&file)?;
            f.write_all(&serde_json::to_vec_pretty(&rec).map_err(io::Error::other)?)?;
            f.sync_all()
        })()
        .map_err(|e| at(&file, e))
    }

    /// The game's data root for the runs.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// After the runs (their games gone): what they saved kept, the rest removed ([`keep_run`]). The problems.
    pub(crate) fn keep(self) -> Vec<String> {
        keep_run(&self.root, &self.dir, Some(&self.title))
    }
}

/// The run data folders in `data\vicity-tune` (real folders only: a link there is left alone).
fn run_dirs(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(work_dir(root))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(RUN_PREFIX))
        .map(|e| e.path())
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_reparse(&m)))
        .collect();
    v.sort();
    v
}

/// A junction, a symbolic link, a mount point or any other reparse point (FILE_ATTRIBUTE_REPARSE_POINT).
fn is_reparse(m: &fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    false
}

/// A real folder (no reparse point).
fn real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_reparse(&m))
}

/// Removes `p` and everything in it, a file at a time, never through a reparse point: a junction or a link (at
/// `p` or anywhere in it) is removed itself, and what it leads to is never looked into or touched. A missing `p`
/// is fine.
pub(crate) fn remove_no_follow(p: &Path) -> io::Result<()> {
    let m = match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    if is_reparse(&m) {
        return fs::remove_dir(p).or_else(|_| fs::remove_file(p));
    }
    if m.is_dir() {
        for e in fs::read_dir(p)? {
            remove_no_follow(&e?.path())?;
        }
        return fs::remove_dir(p);
    }
    if m.permissions().readonly() {
        let mut perm = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = fs::set_permissions(p, perm);
    }
    fs::remove_file(p)
}

/// The run's logs (the crash log, the stalls the engine wrote into its data root) into `logs\<run folder>`, kept as
/// a run's logs always are. Nothing is read through a reparse point.
fn keep_logs(root: &Path, run: &Path, problems: &mut Vec<String>) {
    fn go(base: &Path, d: &Path, to: &Path, problems: &mut Vec<String>) {
        let Ok(rd) = fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            if is_reparse(&m) {
                continue;
            }
            if m.is_dir() {
                go(base, &p, to, problems);
            } else if is_log(&p)
                && let Ok(rel) = p.strip_prefix(base)
            {
                let dest = to.join(rel);
                let moved = dest
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::rename(&p, &dest));
                if let Err(x) = moved {
                    problems.push(format!("{}: {x}", p.display()));
                }
            }
        }
    }
    let name = run.file_name().unwrap_or_default();
    go(run, run, &root.join("logs").join(name), problems);
}

/// Runs `f` with the title's saves' lock (taken here unless `held` names the title: the caller holds it).
fn with_saves_lock<T>(
    root: &Path,
    title_id: &str,
    held: Option<&str>,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    if held.is_some_and(|h| h.eq_ignore_ascii_case(title_id)) {
        return Ok(f());
    }
    let _lock = crate::saves::lock(root, title_id)?;
    Ok(f())
}

/// A run data folder after its runs (or found by the recovery): the saves and the storage are moved (renamed: the
/// folder is the launcher's own) into a new backup of the title, `data\<title id>\backups\<stamp>`, with its
/// manifest and the note "Played in Tune or the Benchmark", so that what the game wrote is kept. It is the player's
/// to restore or delete in Saves: the game wrote those files, so no rolling pruning ever deletes them. A copy no run
/// wrote in (every file as the launcher's record of it lists it) is the launcher's alone, and goes. Then the rest
/// (the copies of the game's settings, its temporary drive) goes, its logs kept ([`keep_logs`]), never through a
/// junction or a link ([`remove_no_follow`]). Anything that cannot be kept leaves the whole folder as it is, for the
/// next recovery. The problems.
fn keep_run(root: &Path, run: &Path, saves_held: Option<&str>) -> Vec<String> {
    // A reparse point on the way from the install to the run folder (data, vicity-tune, the run folder itself):
    // nothing there is moved or deleted (it is another place), and the player is told.
    match crate::saves::link_on_way(root, run) {
        Ok(None) => {}
        Ok(Some(l)) => return vec![tr!("saves.linked", path = l.display())],
        Err(e) => return vec![format!("{}: {e}", run.display())],
    }
    let mut problems = Vec::new();
    let record: Option<RunRecord> = fs::read(run.join(RUN_RECORD))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let titles: Vec<PathBuf> = fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| real_dir(p))
        .collect();
    for t in titles {
        let id = t
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let saves = t.join("saves");
        let storage = t.join("storage");
        if fs::symlink_metadata(&saves).is_err() && fs::symlink_metadata(&storage).is_err() {
            continue;
        }
        let unchanged = record.as_ref().is_some_and(|r| {
            r.title.eq_ignore_ascii_case(&id)
                && crate::saves::listing(&saves).is_ok_and(|l| l == r.saves)
                && crate::saves::listing(&storage).is_ok_and(|l| l == r.storage)
        });
        if unchanged && let Some(r) = &record {
            // Every file one the launcher copied there, its hash as the record has it: no run saved in it. Each
            // goes only as the record proves it (a file not as listed stays, and the folder is kept below).
            for (p, l) in [(&saves, &r.saves), (&storage, &r.storage)] {
                match crate::saves::remove_listed(p, l) {
                    Ok(left) if left.is_empty() => {}
                    Ok(_) => problems.push(tr!("tune.run_saves_left", path = p.display())),
                    Err(e) => problems.push(format!("{}: {e}", p.display())),
                }
            }
            continue;
        }
        let kept = with_saves_lock(root, &id, saves_held, || {
            crate::saves::keep_moved(
                &root.join("data").join(&id),
                "backups",
                &saves,
                &storage,
                crate::saves::NOTE_RUN,
            )
        });
        match kept {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => problems.push(format!("{}: {e}", t.display())),
            Err(e) => problems.push(e),
        }
        if real_dir(&saves) || real_dir(&storage) {
            problems.push(tr!("tune.run_saves_left", path = t.display()));
        }
    }
    if !problems.is_empty() {
        return problems;
    }
    keep_logs(root, run, &mut problems);
    if problems.is_empty()
        && let Err(e) = remove_no_follow(run)
    {
        problems.push(format!("{}: {e}", run.display()));
    }
    problems
}

/// Whether an earlier version's copy (`backup\data\<title id>\saves` or `storage`) is still there.
fn has_old_copies(root: &Path) -> bool {
    old_copy_titles(root)
        .iter()
        .any(|t| real_dir(&t.join("saves")) || real_dir(&t.join("storage")))
}

fn old_copy_titles(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(work_dir(root).join("backup").join("data"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| real_dir(p))
        .collect()
}

/// Whether a folder holds nothing but folders (no file, no link).
fn only_folders(p: &Path) -> bool {
    match fs::symlink_metadata(p) {
        Err(_) => true,
        Ok(m) if m.is_dir() && !is_reparse(&m) => {
            fs::read_dir(p).is_ok_and(|rd| rd.flatten().all(|e| only_folders(&e.path())))
        }
        Ok(_) => false,
    }
}

/// Removes empty folders only (never a file or a link: one left in makes it fail).
fn remove_empty(p: &Path) -> io::Result<()> {
    if !real_dir(p) {
        return Ok(());
    }
    for e in fs::read_dir(p)? {
        remove_empty(&e?.path())?;
    }
    fs::remove_dir(p)
}

/// An earlier version's Tune copied the saves and the storage to put them back: they are not put back (what the
/// runs saved, an import or a restore made since would be lost). The copy is made a backup of the title by renames,
/// `data\<title id>\backups\<stamp>` with its manifest and the note "Before Tune (kept)", which the player can
/// restore from Saves. (The notices for the player, the problems.)
fn keep_old_copies(root: &Path, saves_held: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut notices = Vec::new();
    let mut problems = Vec::new();
    for t in old_copy_titles(root) {
        let id = t
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let saves = t.join("saves");
        let storage = t.join("storage");
        if !real_dir(&saves) && !real_dir(&storage) {
            continue;
        }
        if only_folders(&saves) && only_folders(&storage) {
            // Not one file in it: nothing to keep.
            for p in [&saves, &storage] {
                if let Err(e) = remove_empty(p) {
                    problems.push(format!("{}: {e}", p.display()));
                }
            }
            continue;
        }
        let kept = with_saves_lock(root, &id, saves_held, || {
            crate::saves::keep_moved(
                &root.join("data").join(&id),
                "backups",
                &saves,
                &storage,
                crate::saves::NOTE_TUNE_KEPT,
            )
        });
        match kept {
            Ok(Ok(Some(b))) => notices.push(tr!("tune.saves_kept", id = b)),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => problems.push(format!("{}: {e}", t.display())),
            Err(e) => problems.push(e),
        }
    }
    (notices, problems)
}

// ---------- the runs ----------

/// How far Tune is, for the window.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub target: u32,
    /// The step running (index into [`STEPS`]).
    pub step: usize,
    pub steps: usize,
    /// "copying" (the copy of the files), "preparing" (the start's steps), "loading" (the game starts and
    /// loads into the world), "measuring" (in the world), "closing", "restoring" (putting things back), "stopping".
    pub phase: &'static str,
    /// Seconds in this phase ("loading": since the start; "measuring": in the world).
    pub secs: u64,
    pub runs: Vec<Run>,
}

/// Tune's answer.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub target: u32,
    pub steps: usize,
    pub runs: Vec<Run>,
    pub outcome: Outcome,
    /// The settings to take (empty with no reading).
    pub picks: Vec<(String, String)>,
    pub stopped: bool,
    /// Why a start failed, if one did (the runs end there).
    pub failed: Option<String>,
    /// What could not be put back (empty: all of it was).
    pub restore_problems: Vec<String>,
    /// The report file in logs\.
    pub file: String,
    /// The save preset the runs played on (`saves\presets\<name>.zip`); None: the player's own save.
    pub save: Option<String>,
}

/// What a run needs.
pub struct Ctx<'a> {
    pub root: &'a Path,
    pub hw: &'a Hardware,
    /// The settings file's lock (`App::io`).
    pub io: &'a Mutex<()>,
    pub stop: &'a AtomicBool,
    /// The game a run started (so closing the launcher can end it).
    pub game: &'a Mutex<Option<Child>>,
}

/// Runs Tune for `target` fps, on the player's own save or on the save preset `save` (`saves\presets\<save>.zip`,
/// swapped in for the story's slots as the Benchmark does), both in the runs' own data folder ([`RunData`]: the
/// player's saves are never written, and what the runs saved is kept as a backup). Nothing else is changed for
/// good: everything a start changes in the install is put back before this returns (see [`Guard`]).
pub fn run(cx: &Ctx, target: u32, save: Option<&str>, on: &dyn Fn(&Progress)) -> R<Report> {
    if !(1..=MAX_TARGET).contains(&target) {
        return Err(tr!("tune.bad_target", target = target, max = MAX_TARGET));
    }
    let root = cx.root;
    if game::running() {
        return Err(tr!("main.close_game"));
    }
    if !root.join("bin").join("vicity-engine.exe").is_file() {
        return Err(tr!("start.no_engine", path = root.display()));
    }
    let choices = std::collections::BTreeMap::new();
    let inp = start::Input {
        root,
        hw: cx.hw,
        // None: a value changed in the game's F10 menu is not taken into the settings during a run.
        detail_choices: &choices,
        io: cx.io,
    };
    let saved = start::saved_settings(&inp)?;
    let game_dir = PathBuf::from(saved.get("GameDir"));
    let title = game::read_title(&game_dir)
        .filter(|t| !saved.get("GameDir").is_empty() && game_dir.join(&t.exe).is_file())
        .ok_or_else(|| tr!("start.pick_game_dir"))?;
    // A save preset in place of the story's slots: checked before anything is copied.
    let preset = match save {
        Some(name) => {
            let zip = crate::bench::preset_zip(root, name);
            if name.is_empty()
                || name.starts_with('.')
                || name.contains(['/', '\\', ':'])
                || !zip.is_file()
            {
                return Err(tr!("tune.no_preset", name = name));
            }
            if !crate::bench::has_profile(root, &title.title_id) {
                return Err(tr!("tune.preset_no_profile"));
            }
            if let Some(l) = crate::bench::save_link(root, &title.title_id) {
                return Err(tr!("tune.save_link", path = l.display()));
            }
            Some((name.to_owned(), zip))
        }
        None => None,
    };
    if held_elsewhere(&root.join(crate::update::WORK).join("lock")) {
        return Err(tr!("main.tune.updating"));
    }
    // Held until everything is put back: another launcher leaves the copy alone meanwhile.
    let held = lock(root).map_err(|_| tr!("tune.elsewhere"))?;
    // The saves' lock (the Saves page, Play, the classic launcher take it too), held to the end: nothing else changes
    // the saves while they are copied, played with and put back.
    let saves_held = match crate::saves::lock(root, &title.title_id) {
        Ok(l) => l,
        Err(e) => {
            drop(held);
            let _ = let_go(root);
            return Err(e);
        }
    };
    if let Some(p) = recover_held(root, game::running, Some(&title.title_id))
        && !p.is_empty()
    {
        return Err(tr!("tune.not_all_put_back", problems = p.join("\n")));
    }
    let mut runs: Vec<Run> = Vec::new();
    let say = |phase: &'static str, step: usize, secs: u64, runs: &[Run]| {
        on(&Progress {
            target,
            step,
            steps: STEPS.len(),
            phase,
            secs,
            runs: runs.to_vec(),
        });
    };
    // A change of the saves cut short is finished or undone first: the runs play on a copy of the saves, which would
    // hold the half-done change.
    if let Err(e) = crate::saves::recover_under(&saves_held, root, &title.title_id) {
        drop(held);
        let _ = let_go(root);
        return Err(e);
    }
    say("copying", 0, 0, &runs);
    let mut guard = match Guard::take(root, &guarded()) {
        Ok(g) => g,
        Err(e) => {
            drop(held);
            let _ = let_go(root);
            return Err(e);
        }
    };
    let script = std::env::temp_dir().join("vicity-tune-input.txt");
    guard.note(None, Some(&script));
    let mut stopped = false;
    // Why a start failed: (the report file's English, the window's words).
    let mut failed: Option<(String, String)> = None;
    let job = Job::new();
    if let Err(e) = fs::write(&script, INPUT_SCRIPT) {
        let why = format!("{}: {e}", script.display());
        failed = Some((why.clone(), why));
    }
    // The runs' own data folder: a copy of the player's saves (the preset's story in place of theirs), kept after.
    let mut run_data: Option<RunData> = None;
    if failed.is_none() {
        let (res, english) = crate::i18n::with_english(|| {
            RunData::make(
                root,
                &title.title_id,
                preset.as_ref().map(|p| p.1.as_path()),
            )
        });
        match res {
            Ok(rd) => run_data = Some(rd),
            Err(e) => failed = Some((english.of(&e), e)),
        }
    }
    for (i, st) in STEPS.iter().enumerate() {
        if failed.is_some() {
            break;
        }
        if cx.stop.load(Ordering::SeqCst) {
            stopped = true;
            break;
        }
        if game::running() {
            // Started from another launcher window or the classic launcher: two games would share the GPU.
            failed = Some((
                "The game was started outside Tune, so Tune stopped.".to_owned(), // i18n-ignore: the report file's
                tr!("tune.outside"),
            ));
            break;
        }
        say("preparing", i, 0, &runs);
        let adjust = |s: &mut Settings| run_settings(s, cx.hw.rtx, st, &script);
        let opts = start::Opts {
            adjust: Some(&adjust),
            tune: true,
            saves: Some(&saves_held),
            data: run_data.as_ref().map(RunData::dir),
        };
        // The report file is read by the developers: its line in English, the window's in the player's language.
        let (res, english) = crate::i18n::with_english(|| start::start_with(&inp, &|_| {}, &opts));
        let (started, child) = match res {
            Ok(x) => x,
            Err(e) => {
                failed = Some((english.of(&e), e));
                break;
            }
        };
        let pid = child.id();
        guard.note(Some(pid), None);
        let in_job = job.add(&child);
        if let Ok(mut g) = cx.game.lock() {
            *g = Some(child);
        }
        if !in_job {
            // Without the job, a game it started would outlive the launcher: no run like that.
            end_game(cx.game, pid, Duration::ZERO);
            guard.note(None, None);
            failed = Some((
                // i18n-ignore-start: the report file's
                "Windows did not let the launcher keep track of the game, so Tune stopped."
                    .to_owned(),
                // i18n-ignore-end
                tr!("tune.no_job"),
            ));
            break;
        }
        let err_log = PathBuf::from(format!("{}.err", started.log));
        let t0 = Instant::now();
        let mut world_at: Option<Instant> = None;
        let mut next_look = t0 + LOOK_EVERY;
        let end = loop {
            let running =
                cx.game.lock().ok().is_some_and(|mut g| {
                    g.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
                });
            let now = Instant::now();
            stopped = cx.stop.load(Ordering::SeqCst);
            if let Some(end) =
                measurement_end(running, stopped, now - t0, world_at.map(|w| now - w))
            {
                break end;
            }
            if world_at.is_none() && now >= next_look {
                next_look = now + LOOK_EVERY;
                if in_world(&read_log(&err_log)) {
                    world_at = Some(now);
                }
            }
            match world_at {
                Some(w) => say("measuring", i, w.elapsed().as_secs(), &runs),
                None => say("loading", i, t0.elapsed().as_secs(), &runs),
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        let secs = t0.elapsed().as_secs();
        say(if stopped { "stopping" } else { "closing" }, i, 0, &runs);
        let close = end_game(
            cx.game,
            pid,
            if stopped {
                Duration::from_secs(10)
            } else {
                CLOSE_WAIT
            },
        );
        let end = end.at_close(close);
        // A game the run's game started in its place (a title that starts itself again) ends with it.
        job.end_all();
        guard.note(None, None);
        let text = read_log(&err_log);
        let r = measure(&text);
        let run = Run {
            step: i,
            fps: r.fps,
            lines: r.lines,
            world: in_world(&text),
            end,
            close,
            ended_early: end == RunEnd::EndedEarly,
            secs,
        };
        let done = reached(target, &run);
        runs.push(run);
        if stopped || done {
            break;
        }
    }
    say("restoring", runs.last().map_or(0, |r| r.step), 0, &runs);
    // The game of the last run is gone (closed above); one left by a panic above would hold files.
    if let Ok(mut g) = cx.game.lock()
        && let Some(mut c) = g.take()
    {
        let _ = c.kill();
        let _ = c.wait();
    }
    job.end_all();
    drop(job);
    // What the runs wrote is kept (never put back over or dropped), whether or not a game runs now: theirs are gone.
    let mut restore_problems = run_data.map(RunData::keep).unwrap_or_default();
    restore_problems.extend(if game::running() {
        // A game started meanwhile (another window, the classic launcher): its files are not put back under it.
        vec![tr!("tune.game_running")]
    } else {
        guard.restore()
    });
    stopped |= cx.stop.load(Ordering::SeqCst);
    let outcome = final_outcome(
        target,
        &runs,
        stopped,
        failed.as_ref().map(|f| f.0.as_str()),
        &restore_problems,
        pending(root),
    );
    drop(held);
    let _ = let_go(root);
    let _ = fs::remove_file(&script);
    let picks = outcome
        .kept
        .map(|k| recommend(cx.hw.rtx, target, k))
        .unwrap_or_default();
    let text = report_text(
        target,
        &runs,
        &outcome,
        stopped,
        failed.as_ref().map(|f| f.0.as_str()),
        preset.as_ref().map(|p| p.0.as_str()),
    );
    let file = root
        .join("logs")
        .join(format!("tune-{}.txt", start::stamp()));
    let _ = fs::create_dir_all(root.join("logs"));
    let _ = fs::write(&file, &text);
    Ok(Report {
        target,
        steps: STEPS.len(),
        runs,
        outcome,
        picks,
        stopped,
        failed: failed.map(|f| f.1),
        restore_problems,
        file: file.display().to_string(),
        save: preset.map(|p| p.0),
    })
}

fn read_log(p: &Path) -> String {
    fs::read(p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// Closes the game as its window's close button would (`CloseMainWindow`), and ends it after `wait`.
fn end_game(hold: &Mutex<Option<Child>>, pid: u32, wait: Duration) -> Close {
    let Ok(mut g) = hold.lock() else {
        return Close::NotRunning;
    };
    let Some(mut c) = g.take() else {
        return Close::NotRunning;
    };
    match c.try_wait() {
        Ok(None) => {}
        Ok(Some(_)) => return Close::NotRunning,
        Err(_) => {
            let _ = c.kill();
            let _ = c.wait();
            return Close::NotRunning;
        }
    }
    game::close_windows(pid);
    let until = Instant::now() + wait;
    loop {
        let success = c.try_wait().ok().flatten().map(|status| status.success());
        if let Some(close) = Close::after_request(success, Instant::now() >= until) {
            if close == Close::TimedOut {
                let _ = c.kill();
                let _ = c.wait();
            }
            return close;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The games of the runs, ended with the launcher however it ends (a Windows job object that kills what is in it
/// once its last handle closes).
pub(crate) struct Job(#[cfg(windows)] Option<windows::Win32::Foundation::HANDLE>);

impl Job {
    #[cfg(windows)]
    pub(crate) fn new() -> Job {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: a new unnamed job, given its limit with a struct of the size passed.
        unsafe {
            let Ok(h) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else {
                return Job(None);
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            Job(Some(h))
        }
    }
    #[cfg(not(windows))]
    pub(crate) fn new() -> Job {
        Job()
    }

    /// Whether the game is in the job now.
    #[cfg(windows)]
    pub(crate) fn add(&self, c: &Child) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        let Some(h) = self.0 else { return false };
        // SAFETY: the child's own process handle, open while `c` lives.
        unsafe { AssignProcessToJobObject(h, HANDLE(c.as_raw_handle())).is_ok() }
    }
    #[cfg(not(windows))]
    pub(crate) fn add(&self, _c: &Child) -> bool {
        true
    }

    /// Ends every process in the job and waits (up to 10 s) until none is left.
    #[cfg(windows)]
    pub(crate) fn end_all(&self) {
        use windows::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
            QueryInformationJobObject, TerminateJobObject,
        };
        let Some(h) = self.0 else { return };
        let left = || {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: the job's handle, read into a struct of the size passed.
            unsafe {
                QueryInformationJobObject(
                    Some(h),
                    JobObjectBasicAccountingInformation,
                    std::ptr::from_mut(&mut info).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
                .map_or(0, |()| info.ActiveProcesses)
            }
        };
        if left() == 0 {
            return;
        }
        // SAFETY: the job's handle.
        unsafe {
            let _ = TerminateJobObject(h, 1);
        }
        let until = Instant::now() + Duration::from_secs(10);
        while left() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    #[cfg(not(windows))]
    pub(crate) fn end_all(&self) {}
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            // SAFETY: the job's handle, closed once.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t: &str, fps: f64, draws: u64) -> String {
        format!(
            "2026-12-10T{t}Z  INFO vicity_gpu::host: {fps:.1} fps, {:.1} ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; \
             9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), {draws} draws/frame; dropped per frame: 0 without a host \
             pipeline (0 being made), 0 indirect executions",
            1000.0 / fps
        )
    }

    /// Lines every 5 s from `h:m:s`, `n` of them, at `fps` (each next one 0.1 faster).
    fn run_log(h: u32, m: u32, s: u32, n: u32, fps: f64, draws: u64) -> String {
        (0..n)
            .map(|i| {
                let t = h * 3600 + m * 60 + s + i * 5;
                let t = format!(
                    "{:02}:{:02}:{:02}.123456",
                    t / 3600 % 24,
                    t / 60 % 60,
                    t % 60
                );
                line(&t, fps + f64::from(i) * 0.1, draws) + "\n"
            })
            .collect()
    }

    #[test]
    fn reads_the_frame_line() {
        let l = line("20:26:21.371781", 57.3, 9654);
        assert_eq!(frame_line(&l), Some((20 * 3600 + 26 * 60 + 21, 57.3, 9654)));
        // Coloured as a terminal shows it.
        let c = String::from(
            "\u{1b}[2m2026-12-10T01:02:03.5Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mvicity_gpu::host\u{1b}[0m\u{1b}[2m:\u{1b}[0m 44.0 fps, 22.7 ms/frame (x), 3000 draws/frame; y",
        );
        assert_eq!(frame_line(&c), None);
        assert_eq!(frame_line(&strip_ansi(&c)), Some((3723, 44.0, 3000)));
        // Not frame lines.
        assert_eq!(
            frame_line("2026-12-10T01:02:03.5Z INFO vicity_hle: 5 fps, 10 draws/frame"),
            None
        );
        assert_eq!(
            frame_line("INFO vicity_gpu::host: 60.0 fps, 16.7 ms/frame, 7 draws/frame"),
            None
        );
        assert_eq!(
            frame_line(
                "2026-12-10T01:02:03.5Z INFO vicity_gpu::host: NaN fps, 1 ms/frame, 4000 draws/frame"
            ),
            None
        );
        assert_eq!(
            frame_line(
                "2026-12-10T01:02:03.5Z INFO vicity_gpu::host: 5.0.1 fps, 1 ms, 4000 draws/frame"
            ),
            None
        );
        assert_eq!(
            frame_line("2026-12-10T01:02:03.5Z INFO vicity_gpu::host: 50.0 fps, 1 ms/frame"),
            None
        );
        assert_eq!(
            frame_line(
                "2026-12-10T01:02:03.5Z INFO vicity_gpu::host: 50.0 fps, 1 ms/frame 4000 draws/frame"
            ),
            None
        );
    }

    #[test]
    fn world_needs_four_digits() {
        assert!(!in_world(&run_log(10, 0, 0, 30, 60.0, 999)));
        assert!(in_world(
            &(run_log(10, 0, 0, 3, 60.0, 7) + &run_log(10, 1, 0, 1, 40.0, 1000))
        ));
        assert!(!in_world("a line, 12000 draws\n"));
        assert!(!in_world("a line 12000 draws/frame\n"));
        assert!(in_world("whatever, 12000 draws/frame\n"));
    }

    #[test]
    fn median_after_the_first_forty_seconds() {
        // Menus (few draws), then 30 lines in the world: the first 8 (0-35 s) are left out, 22 count.
        let log = run_log(10, 0, 0, 10, 60.0, 8) + &run_log(10, 1, 0, 30, 40.0, 5000);
        let r = measure(&log);
        assert_eq!(r.lines, 22);
        // 40.8 .. 42.9: the upper median of 22 is the 12th, 40.8 + 1.1.
        assert!((r.fps.unwrap() - 41.9).abs() < 1e-9, "{r:?}");
        // Lines under 1500 draws neither start the clock nor count.
        let log = run_log(10, 0, 0, 20, 30.0, 1499) + &run_log(10, 2, 0, 12, 50.0, 1500);
        let r = measure(&log);
        assert_eq!(r.lines, 4);
        assert_eq!(r.fps, None);
    }

    #[test]
    fn too_few_lines_or_odd_ones_are_no_reading() {
        // A crash soon after loading in: 7 lines from 40 s on.
        assert_eq!(measure(&run_log(10, 0, 0, 15, 50.0, 4000)).fps, None);
        assert_eq!(measure(&run_log(10, 0, 0, 16, 50.0, 4000)).lines, 8);
        assert!(measure(&run_log(10, 0, 0, 16, 50.0, 4000)).fps.is_some());
        // Nothing at all, garbage, or every line at 0 fps.
        assert_eq!(measure("").fps, None);
        assert_eq!(
            measure("\u{0}\u{1b}[\n random text 60 fps, 5000 draws/frame\n").fps,
            None
        );
        let zero: String = (0..20)
            .map(|i| line(&format!("10:00:{:02}.0", i * 3), 0.0, 5000) + "\n")
            .collect();
        assert_eq!(measure(&zero).fps, None);
        // CRLF line ends and colour codes.
        let crlf = run_log(10, 0, 0, 20, 45.0, 4000).replace('\n', "\r\n");
        assert!(measure(&crlf).fps.is_some());
    }

    #[test]
    fn a_run_past_midnight_counts_on() {
        let log = run_log(23, 59, 0, 30, 50.0, 4000);
        let r = measure(&log);
        assert_eq!(r.lines, 22);
    }

    fn run(step: usize, fps: Option<f64>) -> Run {
        Run {
            step,
            fps,
            lines: 20,
            world: true,
            end: RunEnd::Completed,
            close: Close::Clean,
            ended_early: false,
            secs: 200,
        }
    }

    #[test]
    fn teardown_warnings_preserve_mains_first_target_and_fastest_tie() {
        let end = measurement_end(true, false, IN_WORLD, Some(IN_WORLD)).unwrap();
        assert_eq!(Close::after_request(None, false), None);
        for (exit, expected) in [
            (Some(true), Close::Clean),
            (None, Close::TimedOut),
            (Some(false), Close::Failed),
        ] {
            let close = Close::after_request(exit, true).unwrap();
            assert_eq!(close, expected);
            let runs = [48.0, 60.0, 60.0]
                .into_iter()
                .enumerate()
                .map(|(step, fps)| Run {
                    end: end.at_close(close),
                    close,
                    ..run(step, Some(fps))
                })
                .collect::<Vec<_>>();
            for target in [60, 90] {
                let o = final_outcome(target, &runs, false, None, &[], false);
                assert_eq!(o.kept, Some(1));
                assert_eq!(o.fps, Some(60.0));
                assert_eq!(o.reached, target == 60);
                let text = report_text(target, &runs, &o, false, None, None);
                match close {
                    Close::Clean => assert!(!text.contains("warning")),
                    Close::TimedOut => assert_eq!(text.matches("close timed out").count(), 3),
                    Close::Failed => assert_eq!(text.matches("non-zero exit").count(), 3),
                    Close::NotRunning => unreachable!(),
                }
            }
        }
    }

    #[test]
    fn sampling_requires_the_full_window_and_a_live_child_at_close() {
        let short = Some(IN_WORLD - Duration::from_secs(1));
        assert_eq!(measurement_end(true, false, IN_WORLD, short), None);
        assert_eq!(
            measurement_end(true, false, MAX_RUN, None),
            Some(RunEnd::WorldTimedOut)
        );
        assert_eq!(
            measurement_end(true, false, MAX_RUN, short),
            Some(RunEnd::SamplingTimedOut)
        );
        assert_eq!(
            measurement_end(true, true, IN_WORLD, short),
            Some(RunEnd::Stopped)
        );
        let early = measurement_end(false, false, IN_WORLD, short).unwrap();
        assert_eq!(early, RunEnd::EndedEarly);
        assert_eq!(RunEnd::Completed.at_close(Close::NotRunning), early);
        let mut runs = [run(0, Some(60.0)), run(1, Some(60.0))];
        runs[0].end = early;
        for target in [60, 90] {
            assert_eq!(decide(target, &runs).kept, Some(1));
        }
    }

    #[test]
    fn sampled_early_exit_cannot_stop_tune_or_win_the_fallback() {
        let reading = measure(&run_log(10, 0, 0, 16, 95.0, 4000));
        let early = Run {
            end: RunEnd::EndedEarly,
            ended_early: true,
            lines: reading.lines,
            ..run(0, reading.fps)
        };
        let runs = [early, run(1, Some(55.0))];
        assert!(runs[0].fps.unwrap() > 90.0);
        assert_eq!(runs[0].lines, MIN_READINGS);
        assert!(!reached(60, &runs[0]));
        assert_eq!(decide(60, &runs), decide(60, &runs[1..]));
        assert_eq!(decide(50, &runs).kept, Some(1));
    }

    #[test]
    fn no_pick_from_incomplete_runs_even_with_samples() {
        let runs = [RunEnd::Stopped, RunEnd::WorldTimedOut, RunEnd::EndedEarly]
            .into_iter()
            .enumerate()
            .map(|(step, end)| Run {
                end,
                ended_early: end == RunEnd::EndedEarly,
                ..run(step, Some(90.0))
            })
            .collect::<Vec<_>>();
        assert!(runs.iter().all(|r| !reached(60, r)));
        assert_eq!(decide(60, &runs), Outcome::default());
        assert_eq!(decide(120, &runs), Outcome::default());
        let o = decide(60, &runs);
        let text = report_text(60, &runs, &o, true, None, Some("preset"));
        assert!(text.starts_with("Nothing to recommend.\r\n"));
        assert!(text.contains("stopped by the user"));
        assert!(text.contains("never reached the world"));
        assert!(text.contains("game exited or could not be tracked"));
        assert!(text.contains("90 fps"));
        assert!(!text.contains("put back"));
        assert!(!text.contains("offers"));
        assert_eq!(
            text,
            report_shown(60, &runs, &o, true, None, Some("preset"))
        );
    }

    #[test]
    fn interrupted_session_or_incomplete_restore_suppresses_every_pick() {
        let runs = [run(0, Some(65.0)), run(1, Some(70.0))];
        for target in [60, 90] {
            let finish = |stopped, problems: &[String], pending| {
                final_outcome(target, &runs, stopped, None, problems, pending)
            };
            assert_eq!(finish(true, &[], false), Outcome::default());
            let failed = Some("launch failed");
            let o = final_outcome(target, &runs, false, failed, &[], false);
            assert_eq!(o, Outcome::default());
            assert!(report_text(target, &runs, &o, false, failed, None).contains("launch failed"));
            for o in [
                finish(false, &["locked".into()], false),
                finish(false, &[], true),
            ] {
                assert_eq!(o.kept, None);
                assert!(o.restore_failed);
                assert!(report_text(target, &runs, &o, false, None, None).contains("restore"));
            }
            assert_eq!(finish(false, &[], false), decide(target, &runs));
        }
        assert_eq!(decide(60, &runs).kept, Some(0));
        assert_eq!(decide(90, &runs).kept, Some(1));
    }

    #[test]
    fn keeps_the_most_detail_that_reaches_the_target() {
        let runs = [run(0, Some(48.0)), run(1, Some(55.2)), run(2, Some(61.0))];
        assert!(!reached(60, &runs[1]));
        assert!(reached(60, &runs[2]));
        assert_eq!(
            decide(60, &runs),
            Outcome {
                kept: Some(2),
                fps: Some(61.0),
                reached: true,
                restore_failed: false,
            }
        );
        // Exactly the target reaches it.
        assert!(decide(60, &[run(0, Some(60.0))]).reached);
    }

    #[test]
    fn none_reaching_keeps_the_closest() {
        let runs = [
            run(0, Some(30.0)),
            run(1, None),
            run(2, Some(41.5)),
            run(3, Some(41.5)),
            run(4, Some(39.0)),
            run(5, None),
        ];
        assert_eq!(
            decide(60, &runs),
            Outcome {
                kept: Some(2),
                fps: Some(41.5),
                reached: false,
                restore_failed: false,
            }
        );
        // No reading at all: nothing (the classic launcher kept the first step at "0 fps").
        assert_eq!(
            decide(60, &[run(0, None), run(1, None)]),
            Outcome {
                kept: None,
                fps: None,
                reached: false,
                restore_failed: false,
            }
        );
        assert_eq!(decide(60, &[]).kept, None);
    }

    #[test]
    fn settings_for_a_run_and_the_recommendation() {
        let mut s = Settings::from_entries(&vec![
            ("D_lod_scale".into(), "1.5".into()),
            ("D_fov_third_on_foot".into(), "90".into()),
            ("DetailPreset".into(), "Ultra".into()),
            ("FrameGen".into(), "FSR 2x".into()),
            ("Intro".into(), "Play".into()),
            ("FrameRate".into(), "60".into()),
            ("Extra".into(), "CAPTION=detail".into()),
            ("UpscaleQuality".into(), "Balanced".into()),
        ]);
        run_settings(&mut s, false, &STEPS[5], Path::new("C:\\t\\in.txt"));
        assert_eq!(s.get("D_lod_scale"), "0.5");
        assert_eq!(s.get("D_reflection_quality"), "medium");
        assert_eq!(s.get("D_texture_detail"), "Profile");
        assert_eq!(s.get("DetailPreset"), "Profile");
        // The picture and comfort ones stay the player's.
        assert_eq!(s.get("D_fov_third_on_foot"), "90");
        assert_eq!(s.get("Resolution"), "1080p");
        assert_eq!(s.get("Upscaler"), "FSR");
        assert_eq!(s.get("UpscaleQuality"), "Quality");
        assert_eq!(s.get("FrameRate"), "Uncapped");
        assert_eq!(s.get("FrameGen"), "Off");
        assert_eq!(s.get("Intro"), "Skip");
        assert_eq!(
            s.get("Extra"),
            "CAPTION=detail;VICITY_INPUT_SCRIPT=C:\\t\\in.txt"
        );
        let mut s = Settings::from_entries(&Vec::new());
        run_settings(&mut s, true, &STEPS[0], Path::new("x"));
        assert_eq!(s.get("Upscaler"), "DLSS");
        assert_eq!(s.get("UpscaleQuality"), "Native");
        assert_eq!(s.get("Extra"), "VICITY_INPUT_SCRIPT=x");

        let r = recommend(true, 45, 3);
        let get = |k: &str| r.iter().find(|(rk, _)| rk == k).map(|(_, v)| v.as_str());
        assert_eq!(get("FrameRate"), Some("45"));
        assert_eq!(get("Intro"), None);
        assert_eq!(get("Upscaler"), Some("DLSS"));
        assert_eq!(get("UpscaleQuality"), Some("Native"));
        assert_eq!(get("D_small_cull_threshold"), Some("4"));
        assert_eq!(get("D_texture_detail"), Some("Profile"));
        assert_eq!(get("FrameGen"), None);
        assert_eq!(get("FsrVersion"), None);
        assert_eq!(get("D_fov_third_on_foot"), None);
        assert_eq!(r.iter().filter(|(k, _)| k == "D_lod_scale").count(), 1);
        assert_eq!(get("UpscaleQuality").unwrap(), "Native");
        let r = recommend(false, 60, 5);
        assert!(r.contains(&("UpscaleQuality".into(), "Quality".into())));
        assert!(r.contains(&("Upscaler".into(), "FSR".into())));
        // Every key is a setting the launcher knows.
        for (k, _) in recommend(false, 30, 5) {
            assert!(crate::launch::DEFAULTS.iter().any(|(d, _)| *d == k), "{k}");
        }
    }

    #[test]
    fn report_file_text() {
        let runs = [run(0, Some(48.0)), run(1, None), run(2, Some(61.25))];
        let o = decide(60, &runs);
        let t = report_text(60, &runs, &o, false, None, None);
        assert!(t.contains("\r\nPlayed on your own save.\r\n"));
        assert!(t.starts_with(
            "Recommended: draw distance 0.75, grass 0.25, small objects 2 (reaches 60 fps).\r\n"
        ));
        assert!(t.contains("\r\nthe profile's detail: 48 fps\r\n"));
        assert!(t.contains("grass 0.5: no reading (excluded: no usable samples)"));
        assert!(t.contains(": 61.25 fps\r\n"));
        let t = report_text(
            90,
            &runs,
            &decide(90, &runs),
            true,
            Some("boom"),
            Some("chapter-3-car-service"),
        );
        assert!(t.starts_with("No step reached 90 fps; the closest: draw distance 0.75, grass 0.25, small objects 2 (61.25 fps).\r\nStopped before the end.\r\nThe game did not start: boom\r\nPlayed on the save preset chapter-3-car-service; your own save was put back.\r\n"));
        let t = report_text(60, &[], &decide(60, &[]), false, None, None);
        assert!(t.starts_with("No run gave a frame rate reading"));
        // `--tune`'s report is the file's, in English word for word.
        for (target, stopped, failed, save) in [
            (60, false, None, None),
            (90, true, Some("boom"), Some("chapter-3-car-service")),
            (30, false, None, Some("x")),
        ] {
            let all = [
                run(0, Some(48.0)),
                run(1, None),
                run(2, Some(61.25)),
                run(5, Some(29.5)),
            ];
            for runs in [&all[..], &[]] {
                let o = decide(target, runs);
                assert_eq!(
                    report_shown(target, runs, &o, stopped, failed, save),
                    report_text(target, runs, &o, stopped, failed, save)
                );
            }
        }
    }

    // ---- putting back, on temporary folders ----

    /// The tests' recovery does not look at the games running on this PC.
    fn no_game() -> bool {
        false
    }

    fn tmp(tag: &str) -> crate::fetch::TempDir {
        crate::fetch::TempDir::new(tag).unwrap()
    }

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// Every file under `dir` with its contents and time of the last write (logs left out).
    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>, Option<std::time::SystemTime>)> {
        fn walk(
            base: &Path,
            d: &Path,
            out: &mut Vec<(String, Vec<u8>, Option<std::time::SystemTime>)>,
        ) {
            let Ok(rd) = fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let p = e.path();
                let rel = p.strip_prefix(base).unwrap().display().to_string();
                if rel.starts_with("data\\vicity-tune") || rel.starts_with("logs") {
                    continue;
                }
                if p.is_dir() {
                    out.push((format!("{rel}\\"), Vec::new(), None));
                    walk(base, &p, out);
                } else {
                    let m = fs::metadata(&p).unwrap();
                    out.push((rel, fs::read(&p).unwrap(), m.modified().ok()));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn install(root: &Path) {
        write(&root.join("vicity.ini"), "Profile=Auto\r\nFrameRate=60\r\n");
        write(&root.join("bin").join("vicity-engine.exe"), "engine");
        write(&root.join("bin").join("xinput1_4.dll"), "vise proxy");
        write(&root.join("bin").join("vise.ini"), "[vise]\r\n");
        write(
            &root.join("bin").join("scripts").join("mine.luau"),
            "print(1)",
        );
        write(&root.join("bin").join("vise.log"), "old log");
        write(&root.join("vise").join("vise_core.dll"), "core");
        write(
            &root.join("data").join("ABC").join("settings.ini"),
            "lod_scale = 1\r\n",
        );
        write(
            &root
                .join("data")
                .join("ABC")
                .join("saves")
                .join("0009")
                .join("SARC0001~a")
                .join("s.bin"),
            "my save",
        );
        write(&root.join("data").join("ABC").join("crashes.log"), "");
        fs::create_dir_all(root.join("data").join("ABC").join("saves").join("empty")).unwrap();
    }

    /// What starts and the game do: settings written, files added, changed, removed, replaced by folders.
    fn mess_up(root: &Path) {
        write(
            &root.join("vicity.ini"),
            "Profile=Auto\r\nFrameRate=Uncapped\r\nExtra=VICITY_INPUT_SCRIPT=x\r\n",
        );
        fs::remove_file(root.join("bin").join("xinput1_4.dll")).unwrap();
        write(&root.join("bin").join("winmm.dll"), "optiscaler");
        write(
            &root
                .join("bin")
                .join("OptiScaler")
                .join("plugins")
                .join("a.asi"),
            "x",
        );
        write(
            &root.join("bin").join("vise.ini"),
            "[vise]\r\noverlay=1\r\n",
        );
        write(&root.join("bin").join("vise.log"), "old log\r\nnew run");
        write(&root.join("bin").join("new.log"), "a run's log");
        write(
            &root.join("bin").join("dlss").join("nvngx_dlss.dll"),
            "dlss",
        );
        fs::remove_dir_all(root.join("bin").join("scripts")).unwrap();
        write(
            &root.join("bin").join("scripts"),
            "a file where a folder was",
        );
        write(&root.join("mods").join("sixm_host.dll"), "host");
        write(&root.join("ultrawide").join("uw-options.ini"), "res_x = 1");
    }

    /// What an earlier version's runs did to the game's data folder (they played in it).
    fn mess_up_data(root: &Path) {
        write(
            &root.join("data").join("ABC").join("settings.ini"),
            "lod_scale = 0.5\r\n",
        );
        write(
            &root.join("data").join("ABC").join("launcher-wrote.ini"),
            "lod_scale=0.5\r\n",
        );
        write(
            &root.join(SLOT).join("SARC0001~x").join("v9").join("0"),
            "the run saved",
        );
        write(
            &root.join("data").join("ABC").join("storage").join("x.bin"),
            "storage",
        );
    }

    /// An earlier version's guarded places: the game's data folder too.
    fn old_guarded(title_id: &str) -> Vec<String> {
        let mut v = guarded();
        v.extend(
            OLD_TITLE_PLACES
                .iter()
                .map(|p| format!("data\\{title_id}\\{p}")),
        );
        v
    }

    /// The live saves' container in the tests' install.
    const SLOT: &str = "data\\ABC\\saves\\0009";

    #[test]
    fn everything_is_put_back() {
        let t = tmp("tune-guard");
        let root = t.0.join("install");
        install(&root);
        // Times in the past, so a copy made now would differ.
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400 * 30);
        for p in ["vicity.ini", "bin\\vise.ini", "data\\ABC\\settings.ini"] {
            fs::OpenOptions::new()
                .write(true)
                .open(root.join(p))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let before = snapshot(&root);
        let mut g = Guard::take(&root, &guarded()).unwrap();
        assert!(work_dir(&root).join("journal.json").is_file());
        let input = t.0.join("in.txt");
        write(&input, INPUT_SCRIPT);
        g.note(Some(1), Some(&input));
        mess_up(&root);
        assert_ne!(snapshot(&root), before);
        let problems = g.restore();
        assert!(problems.is_empty(), "{problems:?}");
        let mut after = snapshot(&root);
        // A run's logs stay: a new one, and one it wrote on.
        assert_eq!(
            fs::read_to_string(root.join("bin").join("vise.log")).unwrap(),
            "old log\r\nnew run"
        );
        after.retain(|(p, _, _)| p != "bin\\new.log");
        let fix = |v: &mut Vec<(String, Vec<u8>, Option<std::time::SystemTime>)>| {
            for e in v.iter_mut().filter(|e| e.0 == "bin\\vise.log") {
                e.1.clear();
                e.2 = None;
            }
        };
        let mut before = before;
        fix(&mut before);
        fix(&mut after);
        assert_eq!(after, before);
        assert!(!work_dir(&root).exists());
        assert!(!input.exists());
    }

    #[test]
    fn a_tune_cut_short_is_put_back_at_the_next_start() {
        let t = tmp("tune-recover");
        let root = t.0.join("install");
        install(&root);
        let before = snapshot(&root);
        let mut g = Guard::take(&root, &guarded()).unwrap();
        g.note(None, None);
        mess_up(&root);
        // The launcher stops here (closed, crashed): the guard is lost, the journal stays.
        drop(g);
        let problems = recover_if(&root, no_game).expect("there was something to put back");
        assert!(problems.is_empty(), "{problems:?}");
        let mut after = snapshot(&root);
        after.retain(|(p, _, _)| !p.ends_with(".log"));
        let mut before = before;
        before.retain(|(p, _, _)| !p.ends_with(".log"));
        assert_eq!(after, before);
        assert!(recover_if(&root, no_game).is_none());
    }

    #[test]
    fn a_copy_cut_short_changed_nothing() {
        let t = tmp("tune-partial");
        let root = t.0.join("install");
        install(&root);
        // A copy being made when the launcher stopped: no journal yet.
        write(&work_dir(&root).join("backup").join("vicity.ini"), "half");
        let before = snapshot(&root);
        assert!(recover_if(&root, no_game).is_none());
        assert!(!work_dir(&root).exists());
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn a_running_tune_is_left_alone_and_a_second_refused() {
        let t = tmp("tune-lock");
        let root = t.0.join("install");
        install(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        let held = lock(&root).unwrap();
        assert!(Guard::take(&root, &guarded()).is_err());
        #[cfg(windows)]
        {
            assert!(running_elsewhere(&root));
            assert!(recover_if(&root, no_game).is_none());
            assert!(work_dir(&root).join("journal.json").is_file());
        }
        drop(held);
        assert!(!running_elsewhere(&root));
        assert!(g.restore().is_empty());
    }

    #[test]
    fn a_file_in_use_keeps_the_copy_for_later() {
        let t = tmp("tune-busy");
        let root = t.0.join("install");
        install(&root);
        let before = snapshot(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        write(&root.join("bin").join("winmm.dll"), "optiscaler");
        // Held open without sharing, as a game still running holds a file.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let f = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(root.join("bin").join("winmm.dll"))
                .unwrap();
            let problems = g.restore();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(work_dir(&root).join("journal.json").is_file());
            drop(f);
            assert_eq!(recover_if(&root, no_game), Some(Vec::new()));
        }
        #[cfg(not(windows))]
        assert!(g.restore().is_empty());
        let mut after = snapshot(&root);
        after.retain(|(p, _, _)| !p.ends_with(".log"));
        let mut before = before;
        before.retain(|(p, _, _)| !p.ends_with(".log"));
        assert_eq!(after, before);
    }

    #[test]
    fn the_median_rounds_as_the_classic_one() {
        // 8 lines inside the first 40 s, then n readings: 60.8, 60.9, ...
        let reading = |n: u32| measure(&run_log(20, 0, 0, 8 + n, 60.0, 9000)).fps;
        // 9 readings: [int]4.5 = 4 (even).
        assert_eq!(reading(9), Some(61.2));
        // 11 readings: [int]5.5 = 6 (even), one above the middle.
        assert_eq!(reading(11), Some(61.4));
        // 10 readings: 5.
        assert_eq!(reading(10), Some(61.3));
    }

    #[test]
    fn pending_until_put_back() {
        let t = tmp("tune-pending");
        let root = t.0.join("install");
        install(&root);
        assert!(!pending(&root));
        let g = Guard::take(&root, &guarded()).unwrap();
        assert!(pending(&root));
        assert!(g.restore().is_empty());
        assert!(!pending(&root));
    }

    #[test]
    fn a_missing_copy_deletes_nothing() {
        let t = tmp("tune-missing");
        let root = t.0.join("install");
        install(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        write(&root.join("bin").join("new.dll"), "made meanwhile");
        write(
            &root.join("vicity.ini"),
            "FrameRate=Uncapped
",
        );
        // The copy of bin\ is gone (another launcher put it back and removed it, or it was deleted by hand).
        fs::remove_dir_all(work_dir(&root).join("backup").join("bin")).unwrap();
        let problems = g.restore();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(root.join("bin").join("new.dll").is_file());
        assert!(root.join("bin").join("vicity-engine.exe").is_file());
        // The rest was put back; a copy that is gone cannot be tried again, so nothing waits for it.
        assert!(
            fs::read_to_string(root.join("vicity.ini"))
                .unwrap()
                .contains("FrameRate=60")
        );
        assert!(!pending(&root));
    }

    #[test]
    fn no_journal_and_no_copy_deletes_nothing() {
        let t = tmp("tune-nothing");
        let root = t.0.join("install");
        install(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        drop(g);
        fs::write(work_dir(&root).join("journal.json"), "{").unwrap();
        fs::remove_dir_all(work_dir(&root).join("backup")).unwrap();
        let problems = recover_if(&root, no_game).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(root.join("vicity.ini").is_file());
        assert!(root.join("bin").join("vicity-engine.exe").is_file());
        assert!(!pending(&root));
    }

    #[test]
    fn a_rebuilt_old_journal_puts_back_the_settings_and_never_the_saves() {
        let t = tmp("tune-rebuild-new");
        let root = t.0.join("install");
        install(&root);
        fs::remove_dir_all(root.join("data")).unwrap();
        // An earlier version's copy, its title's folder in it with nothing of the title there before.
        let g = Guard::take(&root, &old_guarded("ABC")).unwrap();
        write(
            &root.join("data").join("ABC").join("settings.ini"),
            "made by the run",
        );
        write(
            &root.join("data").join("ABC").join("saves").join("s.bin"),
            "x",
        );
        drop(g);
        fs::write(work_dir(&root).join("journal.json"), "").unwrap();
        assert_eq!(recover_if(&root, no_game), Some(Vec::new()));
        assert!(!root.join("data").join("ABC").join("settings.ini").exists());
        // The saves are never put back (here: taken away): what is there stays.
        assert_eq!(
            fs::read_to_string(root.join("data").join("ABC").join("saves").join("s.bin")).unwrap(),
            "x"
        );
        assert!(!work_dir(&root).exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_link_to_a_missing_folder_stops_tune_before_anything() {
        let t = tmp("tune-dangling");
        let root = t.0.join("install");
        install(&root);
        let gone = t.0.join("unplugged");
        fs::create_dir_all(&gone).unwrap();
        let link = root.join("mods");
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&gone)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
        fs::remove_dir(&gone).unwrap();
        assert!(Guard::take(&root, &guarded()).is_err());
        assert!(is_link(&link));
        assert!(!pending(&root));
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn an_unreadable_journal_is_rebuilt_from_the_copy() {
        let t = tmp("tune-badjournal");
        let root = t.0.join("install");
        install(&root);
        let mut before = snapshot(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        mess_up(&root);
        drop(g);
        // A power cut left it empty.
        fs::write(work_dir(&root).join("journal.json"), "").unwrap();
        assert_eq!(recover_if(&root, no_game), Some(Vec::new()));
        let mut after = snapshot(&root);
        after.retain(|(p, _, _)| !p.ends_with(".log"));
        before.retain(|(p, _, _)| !p.ends_with(".log"));
        assert_eq!(after, before);
        assert!(!work_dir(&root).exists());
    }

    #[test]
    fn a_game_running_waits_for_the_put_back() {
        let t = tmp("tune-gamerunning");
        let root = t.0.join("install");
        install(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        mess_up(&root);
        drop(g);
        let problems = recover_if(&root, || true).unwrap();
        assert_eq!(problems.len(), 1);
        assert!(pending(&root));
        assert!(
            fs::read_to_string(root.join("vicity.ini"))
                .unwrap()
                .contains("Uncapped")
        );
        assert_eq!(recover_if(&root, no_game), Some(Vec::new()));
        assert!(!pending(&root));
    }

    #[test]
    fn new_folders_keep_only_their_logs() {
        let t = tmp("tune-newdirs");
        let root = t.0.join("install");
        install(&root);
        let g = Guard::take(&root, &guarded()).unwrap();
        write(
            &root.join("bin").join("logs").join("run.log"),
            "a run's log",
        );
        write(&root.join("bin").join("logs").join("dump.bin"), "x");
        write(
            &root.join("bin").join("made").join("deep").join("a.txt"),
            "x",
        );
        assert!(g.restore().is_empty());
        assert!(root.join("bin").join("logs").join("run.log").is_file());
        assert!(!root.join("bin").join("logs").join("dump.bin").exists());
        assert!(!root.join("bin").join("made").exists());
    }

    #[cfg(windows)]
    #[test]
    fn links_inside_are_left_alone() {
        let t = tmp("tune-links");
        let root = t.0.join("install");
        install(&root);
        let elsewhere = t.0.join("elsewhere");
        write(&elsewhere.join("big.pak"), "a mod kept on another drive");
        fs::create_dir_all(root.join("mods")).unwrap();
        let link = root.join("mods").join("MyMod");
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&elsewhere)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
        let g = Guard::take(&root, &guarded()).unwrap();
        // Not copied: the copy has no MyMod.
        assert!(
            !work_dir(&root)
                .join("backup")
                .join("mods")
                .join("MyMod")
                .exists()
        );
        write(&root.join("mods").join("sixm_host.dll"), "host");
        assert!(g.restore().is_empty());
        assert!(is_link(&link));
        assert!(link.join("big.pak").is_file());
        assert!(!root.join("mods").join("sixm_host.dll").exists());
        assert!(!work_dir(&root).exists());
        fs::remove_dir(&link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_job_takes_a_process_and_ends_it_and_what_it_started() {
        // A process that starts another and waits (as a game that starts itself again would leave one behind).
        let mut c = std::process::Command::new("cmd")
            .args([
                "/C",
                "start",
                "/B",
                "/WAIT",
                "ping",
                "-n",
                "60",
                "127.0.0.1",
            ])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let job = Job::new();
        assert!(job.add(&c));
        std::thread::sleep(Duration::from_millis(500));
        job.end_all();
        let t0 = Instant::now();
        while c.try_wait().unwrap().is_none() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(c.try_wait().unwrap().is_some());
    }

    #[test]
    fn guarded_places() {
        let g = guarded();
        for want in ["vicity.ini", "bin", "mods", "vise"] {
            assert!(g.iter().any(|x| x == want), "{want}");
        }
        assert!(!g.iter().any(|x| x.contains("logs") || x.contains("cache")));
        // The game's data folder is never put back: the runs play in their own.
        assert!(!g.iter().any(|x| x.starts_with("data")));
        assert!(is_old_save_place("data\\7952987A\\saves"));
        assert!(is_old_save_place("data\\7952987A\\Storage"));
        assert!(!is_old_save_place("data\\7952987A\\settings.ini"));
        assert!(!is_old_save_place("saves"));
    }

    // ---- the runs' own data folder ----

    /// Every file under `dir`, with its bytes (nothing else is compared).
    fn files(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn go(base: &Path, d: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    go(base, &p, out);
                } else {
                    let rel = p.strip_prefix(base).unwrap().display().to_string();
                    out.insert(rel, fs::read(&p).unwrap());
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        go(dir, dir, &mut out);
        out
    }

    fn sha(p: &Path) -> String {
        use sha2::Digest as _;
        sha2::Sha256::digest(fs::read(p).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// The backups in `data\ABC\<folder>`.
    fn backups(root: &Path, folder: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(root.join("data").join("ABC").join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        v.sort();
        v
    }

    /// The backup's manifest lists exactly its files (the note and itself left out), each with its SHA-256.
    fn manifest_matches(b: &Path) -> Vec<String> {
        let m: serde_json::Value =
            serde_json::from_slice(&fs::read(b.join("vicity-manifest.json")).unwrap()).unwrap();
        assert_eq!(m["layout"], "backup");
        let mut listed = Vec::new();
        for f in m["files"].as_array().unwrap() {
            let path = f["path"].as_str().unwrap().to_owned();
            let p = b.join(rel_path(&path.replace('/', "\\")));
            assert_eq!(f["sha256"].as_str().unwrap(), sha(&p), "{path}");
            assert_eq!(f["size"].as_u64().unwrap(), fs::metadata(&p).unwrap().len());
            listed.push(path);
        }
        let mut there: Vec<String> = files(b)
            .into_keys()
            .map(|k| k.replace('\\', "/"))
            .filter(|k| k != "vicity-manifest.json" && k != "vicity-backup.txt")
            .collect();
        there.sort();
        listed.sort();
        assert_eq!(listed, there);
        listed
    }

    /// What the game does in a run's data folder: a new version of a slot, a new file in its storage, its crash log.
    fn play_in(data: &Path) {
        let t = data.join("ABC");
        write(
            &t.join("saves")
                .join("0009")
                .join("SARC0001~x")
                .join("v9")
                .join("0"),
            "the run saved",
        );
        write(&t.join("storage").join("new.bin"), "the run's storage");
        write(&t.join("crashes.log"), "a crash");
        write(&t.join("temp").join("t.bin"), "temporary");
    }

    /// Something an import puts into the live saves while the runs play.
    fn import_into_live(root: &Path) {
        write(
            &root.join(SLOT).join("SARC0002~imp").join("v1").join("0"),
            "imported",
        );
    }

    fn with_storage(root: &Path) {
        write(
            &root
                .join("data")
                .join("ABC")
                .join("storage")
                .join("mine.bin"),
            "my storage",
        );
    }

    #[test]
    fn a_session_keeps_what_its_runs_saved_and_never_writes_the_live_saves() {
        let t = tmp("tune-rundata");
        let root = t.0.join("install");
        install(&root);
        with_storage(&root);
        let live = root.join("data").join("ABC");
        let saves_lock = crate::saves::lock(&root, "ABC").unwrap();
        let rd = RunData::make(&root, "ABC", None).unwrap();
        let data = rd.dir().to_path_buf();
        assert!(data.starts_with(work_dir(&root)));
        assert!(
            data.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(RUN_PREFIX)
        );
        // The copy the runs play on.
        assert_eq!(
            files(&data.join("ABC").join("saves")),
            files(&live.join("saves"))
        );
        assert_eq!(
            files(&data.join("ABC").join("storage")),
            files(&live.join("storage"))
        );
        assert_eq!(
            fs::read(data.join("ABC").join("settings.ini")).unwrap(),
            fs::read(live.join("settings.ini")).unwrap()
        );
        assert!(!data.join("ABC").join("launcher-wrote.ini").exists());
        assert_eq!(
            fs::read_dir(data.join("ABC").join("temp")).unwrap().count(),
            0
        );
        // A second one is another folder.
        let other = RunData::make(&root, "ABC", None).unwrap();
        assert_ne!(other.dir(), rd.dir());
        assert!(other.keep().is_empty());

        play_in(&data);
        import_into_live(&root);
        let live_before = files(&live.join("saves"));
        let storage_before = files(&live.join("storage"));
        let problems = rd.keep();
        assert!(problems.is_empty(), "{problems:?}");
        drop(saves_lock);
        // The live saves and storage as they were, the import among them.
        assert_eq!(files(&live.join("saves")), live_before);
        assert_eq!(files(&live.join("storage")), storage_before);
        assert!(live_before.keys().any(|k| k.contains("SARC0002~imp")));
        // What the run saved is a backup of the player's (never pruned by itself) with its manifest.
        let b = backups(&root, "backups");
        assert_eq!(b.len(), 1, "{b:?}");
        let id = b[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(!id.starts_with("save-"));
        assert!(backups(&root, "auto-backups").is_empty());
        let listed = manifest_matches(&b[0]);
        assert!(
            listed.contains(&"0009/SARC0001~x/v9/0".to_owned()),
            "{listed:?}"
        );
        assert!(listed.contains(&"0009/SARC0001~a/s.bin".to_owned()));
        assert!(listed.contains(&"storage/new.bin".to_owned()));
        assert!(listed.contains(&"storage/mine.bin".to_owned()));
        assert_eq!(
            fs::read_to_string(b[0].join("vicity-backup.txt")).unwrap(),
            crate::saves::NOTE_RUN
        );
        // The Saves page lists it.
        assert!(
            crate::saves::list(&root, "ABC")
                .backups
                .iter()
                .any(|x| x.id == id)
        );
        // The rest of the run's folder went; its log is kept.
        assert!(!data.exists());
        assert_eq!(
            fs::read_to_string(
                root.join("logs")
                    .join(data.file_name().unwrap())
                    .join("ABC")
                    .join("crashes.log")
            )
            .unwrap(),
            "a crash"
        );
    }

    #[test]
    fn a_run_copy_nothing_wrote_in_goes_as_its_record_proves() {
        let t = tmp("tune-rundata-same");
        let root = t.0.join("install");
        install(&root);
        with_storage(&root);
        let before = snapshot(&root);
        let rd = RunData::make(&root, "ABC", None).unwrap();
        let data = rd.dir().to_path_buf();
        // The game's settings and its temporary drive are not saves.
        write(
            &data.join("ABC").join("settings.ini"),
            "lod_scale = 0.5\r\n",
        );
        write(&data.join("ABC").join("temp").join("t.bin"), "temporary");
        assert!(rd.keep().is_empty());
        assert!(backups(&root, "backups").is_empty());
        assert!(!data.exists());
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn a_session_cut_short_keeps_its_saves_and_an_import_made_meanwhile() {
        let t = tmp("tune-rundata-crash");
        let root = t.0.join("install");
        install(&root);
        let live = root.join("data").join("ABC");
        let mut g = Guard::take(&root, &guarded()).unwrap();
        g.note(None, None);
        let rd = RunData::make(&root, "ABC", None).unwrap();
        let data = rd.dir().to_path_buf();
        mess_up(&root);
        play_in(&data);
        import_into_live(&root);
        let live_before = files(&live);
        // The launcher stops here (closed, crashed).
        drop(g);
        drop(rd);
        assert!(pending(&root));
        let problems = recover_if(&root, no_game).expect("there was something to do");
        assert!(problems.is_empty(), "{problems:?}");
        // The import is there, nothing of the live data folder changed but the new backup beside it.
        // (The saves' lock file stays once made: the launcher no longer deletes it.)
        let mut live_after = files(&live);
        live_after.retain(|k, _| !k.starts_with("backups") && k != crate::saves::LOCK);
        assert_eq!(live_after, live_before);
        let b = backups(&root, "backups");
        assert_eq!(b.len(), 1);
        assert!(manifest_matches(&b[0]).contains(&"0009/SARC0001~x/v9/0".to_owned()));
        assert_eq!(
            fs::read_to_string(b[0].join("0009").join("SARC0001~x").join("v9").join("0")).unwrap(),
            "the run saved"
        );
        // The install's own files were put back.
        assert!(
            fs::read_to_string(root.join("vicity.ini"))
                .unwrap()
                .contains("FrameRate=60")
        );
        assert!(!pending(&root));
        assert!(!work_dir(&root).exists());
        assert!(recover_if(&root, no_game).is_none());
    }

    #[test]
    fn a_save_preset_goes_into_the_run_copy_only() {
        let t = tmp("tune-rundata-preset");
        let root = t.0.join("install");
        install(&root);
        let live = root.join("data").join("ABC");
        let before = files(&live);
        let zip = t.0.join("preset.zip");
        {
            use std::io::Write as _;
            let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            z.start_file(
                "saves/SARC0003~p/v1/0",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"preset story").unwrap();
            z.finish().unwrap();
        }
        let rd = RunData::make(&root, "ABC", Some(&zip)).unwrap();
        let slot = crate::bench::slot_in(rd.dir(), "ABC");
        assert_eq!(
            fs::read_to_string(slot.join("SARC0003~p").join("v1").join("0")).unwrap(),
            "preset story"
        );
        assert_eq!(files(&live), before);
        // No run played on it: the copy is the launcher's own, as its record proves, and goes.
        let data = rd.dir().to_path_buf();
        assert!(rd.keep().is_empty());
        assert!(!data.exists());
        assert_eq!(files(&live), before);
        assert!(backups(&root, "backups").is_empty());
    }

    /// A run folder whose making failed: the copies of the player's saves go as the player's own files prove them
    /// copies, then the folder; nothing of the live data changes.
    #[test]
    fn a_run_folder_that_failed_goes_only_as_its_copies_are_proven() {
        let t = tmp("tune-rundata-failed");
        let root = t.0.join("install");
        install(&root);
        with_storage(&root);
        let live = root.join("data").join("ABC");
        let before = files(&live);
        let zip = t.0.join("empty.zip");
        {
            use std::io::Write as _;
            let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            z.start_file("readme.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"no slots").unwrap();
            z.finish().unwrap();
        }
        assert!(RunData::make(&root, "ABC", Some(&zip)).is_err());
        assert!(run_dirs(&root).is_empty());
        assert_eq!(files(&live), before);
    }

    #[test]
    fn an_older_journals_copy_of_the_saves_becomes_a_backup() {
        let t = tmp("tune-oldjournal");
        let root = t.0.join("install");
        install(&root);
        with_storage(&root);
        let live = root.join("data").join("ABC");
        let original_save = fs::read(root.join(SLOT).join("SARC0001~a").join("s.bin")).unwrap();
        let original_settings = fs::read(live.join("settings.ini")).unwrap();
        // An earlier version's Tune: it copied the game's data folder too, and its runs played in it.
        let g = Guard::take(&root, &old_guarded("ABC")).unwrap();
        assert!(
            work_dir(&root)
                .join("backup")
                .join("data")
                .join("ABC")
                .join("saves")
                .is_dir()
        );
        mess_up(&root);
        mess_up_data(&root);
        import_into_live(&root);
        let saves_before = files(&live.join("saves"));
        let storage_before = files(&live.join("storage"));
        drop(g);
        let problems = recover_if(&root, no_game).expect("there was something to put back");
        // One notice: the copy is kept as a backup, the saves keep what the runs wrote.
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(files(&live.join("saves")), saves_before);
        assert_eq!(files(&live.join("storage")), storage_before);
        // The game's settings are put back as before.
        assert_eq!(
            fs::read(live.join("settings.ini")).unwrap(),
            original_settings
        );
        assert!(!live.join("launcher-wrote.ini").exists());
        let b = backups(&root, "backups");
        assert_eq!(b.len(), 1, "{b:?}");
        let id = b[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(problems[0].contains(&id), "{problems:?}");
        assert_eq!(
            fs::read_to_string(b[0].join("vicity-backup.txt")).unwrap(),
            "Before Tune (kept)"
        );
        let listed = manifest_matches(&b[0]);
        assert!(
            listed.contains(&"0009/SARC0001~a/s.bin".to_owned()),
            "{listed:?}"
        );
        assert!(listed.contains(&"storage/mine.bin".to_owned()));
        assert!(!listed.iter().any(|l| l.contains("SARC0001~x")));
        assert_eq!(
            fs::read(b[0].join("0009").join("SARC0001~a").join("s.bin")).unwrap(),
            original_save
        );
        assert!(!pending(&root));
        assert!(!work_dir(&root).exists());
    }

    #[test]
    fn an_older_copy_cut_short_is_kept_and_never_removed_whole() {
        let t = tmp("tune-oldpartial");
        let root = t.0.join("install");
        install(&root);
        // An earlier version's copy being made when the launcher stopped: no journal yet, the saves in it.
        let bk_saves = work_dir(&root)
            .join("backup")
            .join("data")
            .join("ABC")
            .join("saves");
        write(
            &bk_saves.join("0009").join("SARC0001~a").join("s.bin"),
            "my save",
        );
        let live_before = files(&root.join("data").join("ABC").join("saves"));
        let problems = recover_if(&root, no_game).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        let b = backups(&root, "backups");
        assert_eq!(b.len(), 1);
        manifest_matches(&b[0]);
        assert_eq!(
            files(&root.join("data").join("ABC").join("saves")),
            live_before
        );
        assert!(!work_dir(&root).exists());
    }

    #[cfg(windows)]
    fn junction(link: &Path, to: &Path) {
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_in_a_run_folder_is_never_followed() {
        let t = tmp("tune-rundata-junction");
        let root = t.0.join("install");
        install(&root);
        let outside = t.0.join("outside");
        write(&outside.join("sentinel.txt"), "keep me");
        write(&outside.join("deep").join("x.log"), "not the run's log");
        // After the runs.
        let rd = RunData::make(&root, "ABC", None).unwrap();
        let data = rd.dir().to_path_buf();
        junction(&data.join("ABC").join("temp").join("link"), &outside);
        junction(&data.join("top-link"), &outside);
        assert!(rd.keep().is_empty());
        assert!(!data.exists());
        // At a recovery, a link inside the saves too.
        let rd = RunData::make(&root, "ABC", None).unwrap();
        let data = rd.dir().to_path_buf();
        junction(&data.join("ABC").join("temp").join("link"), &outside);
        junction(&data.join("ABC").join("saves").join("link"), &outside);
        drop(rd);
        let problems = recover_if(&root, no_game).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            fs::read_to_string(outside.join("sentinel.txt")).unwrap(),
            "keep me"
        );
        assert_eq!(
            fs::read_to_string(outside.join("deep").join("x.log")).unwrap(),
            "not the run's log"
        );
        // The saves holding the link were kept (as they are: a link is never read through, so no manifest).
        let b = backups(&root, "backups");
        assert_eq!(b.len(), 1);
        assert!(is_link(&b[0].join("link")));
        assert!(!b[0].join("vicity-manifest.json").exists());
        fs::remove_dir(b[0].join("link")).unwrap();
        // A link on the way to the run folders (data\vicity-tune elsewhere): nothing there is deleted.
        let rd = RunData::make(&root, "ABC", None).unwrap();
        drop(rd);
        let elsewhere = t.0.join("elsewhere");
        fs::rename(work_dir(&root), &elsewhere).unwrap();
        junction(&work_dir(&root), &elsewhere);
        let there_before = files(&elsewhere);
        assert!(!there_before.is_empty());
        let problems = recover_if(&root, no_game).unwrap();
        assert!(!problems.is_empty());
        assert_eq!(files(&elsewhere), there_before);
        // (The recovery may take the link itself away, never what it leads to.)
        let _ = fs::remove_dir(work_dir(&root));
        assert!(elsewhere.is_dir());
        // The remover alone: the link goes, never what it leads to.
        let d = t.0.join("d");
        fs::create_dir_all(&d).unwrap();
        junction(&d.join("j"), &outside);
        remove_no_follow(&d).unwrap();
        assert!(!d.exists());
        assert!(outside.join("sentinel.txt").is_file());
    }
}
