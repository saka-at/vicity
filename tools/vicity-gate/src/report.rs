//! `vicity-gate report`: one run's log read into a summary and a verdict.
//!
//! Pure: text in, [`Summary`] out. The lines it reads are the runtime's own
//! (their wording is quoted from the code that writes them, see each
//! constant) and the `gate.ps1:` lines `tools/gate/gate.ps1` adds to its copy
//! of a run's log (tools/gate/README.md).

use std::collections::BTreeMap;

use crate::json::Json;

/// Seconds in gameplay a run needs to pass (`--min-play-s`).
pub const MIN_PLAY_S: f64 = 300.0;
/// The longest a run may go without a frame line in gameplay (`--max-gap-s`).
/// The runtime writes one every ~5 s while frames are presented.
pub const MAX_FRAME_GAP_S: f64 = 10.0;

/// Evidence for comparisons needs continuity at the 5 s frame-line cadence.
/// This limit does not affect the report verdict.
pub(crate) const FRAME_EVIDENCE_GAP_MS: i64 = 7500;
/// Without the gate's play clock, gameplay starts with the first
/// [`SUSTAINED_WINDOWS`] frame lines in a row at [`SUSTAINED_DRAWS`] or more
/// draws a frame less the work dropped a frame (the line's "N draws/frame,
/// dropped M without a host pipeline": draws the host ran, and draws and
/// dispatches it could not run yet). The gate's play clock is the same test
/// over fewer lines; the boot screens and menus draw tens, and a frame
/// whose pipelines are still being made drops about as much as it draws.
pub const SUSTAINED_DRAWS: f64 = 1000.0;
pub const SUSTAINED_WINDOWS: usize = 3;
/// The intervals (pacing lines) whose longest frame was over each of these
/// (ms) are counted (tools/gate/README.md).
pub const LONG_FRAME_MS: [f64; 3] = [33.3, 50.0, 100.0];
/// "Under 30 fps": a run capped at 30 measures 29.7 to 30.0 in a window, so
/// a window counts as under 30 below this.
pub const UNDER_30_FPS: f64 = 29.5;
pub const UNDER_25_FPS: f64 = 25.0;
/// The summary's format, for `gate-compare`.
pub const SCHEMA: &str = "vicity-gate-summary/1";

/// Settings that name a run's own output files: they differ from run to run
/// and say nothing about what was measured. (The input played is compared by
/// the hash gate.ps1 records of it, not by its path.) `VICITY_GATE_SETTINGS`, the gate's own file for the
/// launcher, is among them: the launcher wrote it into the run's settings from the rename to ViCity on (its
/// settings were `JAXE_` ones before) until it left the gate's variables out.
pub const PER_RUN_SETTINGS: &[&str] =
    &["VICITY_INPUT_LIVE", "VICITY_INPUT_SCRIPT", "VICITY_CAPTURE", "VICITY_INPUT_RECORD", "VICITY_GATE_SETTINGS"];
/// The frame cap's setting: the launcher's `VICITY_FRAME_RATE`, frames a
/// second, 0 for none.
pub const FRAME_CAP_SETTING: &str = "VICITY_FRAME_RATE";

/// Where the verdict's lines are drawn (each has a CLI override).
#[derive(Clone, Debug)]
pub struct Thresholds {
    pub min_play_s: f64,
    pub min_p5_fps: Option<f64>,
    pub skip_s: f64,
    pub max_gap_s: f64,
    /// Seconds of the performance log that drew fewer a frame are menus or
    /// loading screens: the leaderboard figures leave them out
    /// (`--min-draws`; [`crate::board`]).
    pub min_draws: f64,
    /// FAIL a run whose end the gate did not ask for.
    pub require_gate_stop: bool,
    /// FAIL a run the gate's memory stop ended.
    pub fail_on_memory_stop: bool,
    /// FAIL a run with a world step (teleport, time, weather) the gate did
    /// not see confirmed: its segment may have measured another place.
    pub fail_on_unconfirmed_world: bool,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            min_play_s: MIN_PLAY_S,
            min_p5_fps: None,
            skip_s: 0.0,
            max_gap_s: MAX_FRAME_GAP_S,
            min_draws: SUSTAINED_DRAWS,
            require_gate_stop: true,
            fail_on_memory_stop: true,
            fail_on_unconfirmed_world: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Error,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Error => "ERROR",
        }
    }

    /// The process exit code `gate-report` ends with (1 is left to errors
    /// of the command itself: a log that cannot be read).
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::Pass => 0,
            Verdict::Fail => 2,
            Verdict::Error => 3,
        }
    }
}

/// One `vicity_gpu::host` frame line (every ~5 s).
#[derive(Clone, Copy, Debug)]
struct Frame {
    t: f64,
    fps: f64,
    ms: f64,
    prep: f64,
    gpu: f64,
    /// Draws the host ran, a frame.
    draws: f64,
    /// Draws, mesh dispatches and dispatches it dropped (no host pipeline).
    dropped: f64,
    dropped_recorded: bool,
}

impl Frame {
    /// What gameplay is found by: draws less the work dropped.
    fn net_draws(&self) -> f64 {
        self.draws - self.dropped
    }
}

/// One "times between presents" line of `vicity_gpu::host` (every ~5 s, all
/// the frames since the one before; ms).
#[derive(Clone, Copy, Debug)]
struct Pace {
    t: f64,
    frames: f64,
    median: f64,
    p99: f64,
    longest: f64,
}

/// A part of the run the gate named (`segment <name> starts` / `ends`).
#[derive(Clone, Debug)]
pub struct Segment {
    pub name: String,
    pub start: f64,
    pub end: Option<f64>,
    /// Its world step, if it had one: whether the gate saw it confirmed.
    pub world_confirmed: Option<bool>,
}

/// Counts of the events that matter, by kind.
#[derive(Clone, Debug, Default)]
pub struct Events {
    pub device_loss: u64,
    pub panic: u64,
    pub crash: u64,
    pub out_of_memory: u64,
    pub hang_dump: u64,
    /// The runtime's "host device: no D3D12 device" errors.
    pub no_host_device: u64,
}

/// What the log says of the adapter the run rendered on (the runtime's
/// `host device: selected high-performance adapter adapter=...` line).
#[derive(Clone, Debug, Default)]
pub struct AdapterSeen {
    pub name: Option<String>,
    pub vram_mb: Option<f64>,
}

/// What `gate.ps1` recorded about the run.
#[derive(Clone, Debug, Default)]
pub struct Gate {
    pub label: Option<String>,
    pub seconds: Option<f64>,
    pub build: BTreeMap<String, String>,
    pub settings: BTreeMap<String, String>,
    /// Where the gate ended the measurement: right before it asked for the
    /// close, so the shutdown never counts as gameplay.
    pub measure_end: Option<f64>,
    pub stop_at: Option<f64>,
    pub stop_how: Option<String>,
    pub memory_stop: Option<String>,
    pub killed: Option<String>,
    /// What a person did on the pad during the run (`person input: ...`:
    /// the layer's recording, counted by the gate).
    pub person_input: Option<String>,
    pub ended_by_itself: Option<String>,
    pub commit_left_min_mb: Option<f64>,
    /// Seconds into the run of that low.
    pub commit_left_min_at_s: Option<f64>,
    pub screenshots: Vec<String>,
    /// The gate's stall stop: the runtime's stall line seen while running.
    pub stall_stop: Option<String>,
    /// The gate's no-device stop: the runtime made no host D3D12 device.
    pub no_device_stop: Option<String>,
    /// The gate's device-loss stop: the host GPU device was removed.
    pub device_loss_stop: Option<String>,
    /// When the gate's play clock started (it saw the world drawn).
    pub play_clock: Option<f64>,
    /// More than one play clock or an unmatched segment marker.
    pub ambiguous_clock: bool,
    /// The scenario's name.
    pub scenario: Option<String>,
    pub segments: Vec<Segment>,
    /// The world steps' outcomes, by segment name (`world step confirmed: /
    /// not confirmed: <name>`).
    pub world: Vec<(String, bool)>,
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub log: String,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    pub notes: Vec<String>,
    pub thresholds: Thresholds,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub play_start: Option<f64>,
    pub play_source: &'static str,
    pub play_end: Option<f64>,
    pub play_s: f64,
    frames: Vec<Frame>,
    /// Indices into `frames` of the windows the statistics use.
    window: Vec<usize>,
    /// The pacing lines in gameplay after the skip.
    pace: Vec<Pace>,
    /// Every pacing line of the log (the segments take theirs from these).
    all_pace: Vec<Pace>,
    pace_lines: usize,
    pub gap_play_s: f64,
    pub gap_play_at: Option<f64>,
    pub gap_run_s: f64,
    /// The card's memory (the "card memory: over the budget" lines; a run
    /// that stayed under its budget has none).
    pub vram_budget_min: Option<f64>,
    pub vram_in_use_max: Option<f64>,
    /// The process's private memory (the "memory: process" lines).
    pub process_mb_max: Option<f64>,
    pub commit_left_min: Option<f64>,
    pub warns: BTreeMap<String, u64>,
    pub errors: BTreeMap<String, u64>,
    /// The WARN and ERROR lines themselves, alike ones as one (numbers
    /// aside): level, module, the first one's time and text, how many.
    pub messages: Vec<Message>,
    /// Lines of kinds there was no room for (64 kinds a level).
    pub messages_left_out: u64,
    /// The rows of the layer's performance log, one a second, when the
    /// report was given it (`--perf`; [`crate::perf`]).
    pub perf: crate::perf::Log,
    pub events: Events,
    pub exit_code: Option<u32>,
    pub end_how: Option<String>,
    pub requested_by_gate: bool,
    pub gate: Gate,
    pub mentioned: BTreeMap<String, String>,
    pub input: Vec<String>,
    pub adapter: AdapterSeen,
    /// The runtime's "host device: no D3D12 device" error, its error.
    pub no_device: Option<String>,
    /// The last stall line (time, "no frame begun for N s (frame M)").
    pub hang_last: Option<(f64, String)>,
    /// When it was not followed by a frame line: the title stalled to the
    /// end of the log (or to the gate's stall stop).
    pub stalled: Option<(f64, String)>,
    /// The lines that say a swap chain Present did not plainly succeed
    /// ([`PRESENT_NOT_OK`]), with a time or not, the engine's or quoted.
    pub present_not_ok: usize,
    /// When the engine said which host device it made (`host device:
    /// selected`, vicity-gpu host.rs): no Present comes before it.
    pub device_at: Option<f64>,
    /// Positive coverage evidence, separate from the diagnostic log bounds.
    engine_through: Option<f64>,
    exit_at: Option<f64>,
    /// Damaged or unclassifiable lines.
    pub unreadable: usize,
}

/// vicity-gpu host.rs `presented()`: a Present whose result was not S_OK. The
/// performance log's meter still counts that call as a frame, and the line
/// comes once per result code, so it proves only the first of each. Its time
/// bounds that Present only from above (the line follows the call), and the
/// CSV's rows carry no such count, so no time in the log proves that Present
/// outside the scored rows: any such line in the log refuses the run.
pub const PRESENT_NOT_OK: &str = "Present did not plainly succeed";

// Only a prefix of the actual warning is suspect. The host also logs
// ordinary swap-chain creation, presentation and resize messages.
fn present_prefix(p: &Parts<'_>) -> bool {
    if p.target != "vicity_gpu::host" || p.level != "WARN" { return false; }
    const INTRO: &str = "swap chain: ";
    INTRO.starts_with(p.msg) || PRESENT_NOT_OK.starts_with(p.msg.strip_prefix(INTRO).unwrap_or(p.msg))
}

/// The shader translator's note on a listed program whose structure walks it
/// replaced with host ray queries (vicity-shader emit/sites.rs `note()`, an
/// `eprintln!` of `RT-HOST {hash:016x}: {what}` with `what` from
/// `substituted()`: `{} sites as host ray queries, {}` of `Plan::len()` and
/// `Plan::mode()`). It has no time, so it is no evidence and proves nothing
/// missing; a cold shader cache prints one per such program. Only that whole
/// line is accepted: 16 lowercase hex digits, a decimal count as `usize`
/// prints it, one of `mode()`'s two texts, nothing before or after. The notes
/// of a program translated with its walks carry free text (an error's) and
/// stay malformed lines, as does any cut, damaged or joined copy.
fn rt_host_note(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("RT-HOST ") else { return false };
    let Some((hash, rest)) = rest.split_once(": ") else { return false };
    let Some((n, mode)) = rest.split_once(" sites as host ray queries, ") else { return false };
    hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && n.parse::<u64>().is_ok_and(|v| v.to_string() == n)
        && matches!(mode, "in place of the walks" | "in place of the walks (with candidate bodies; counted)")
}

/// The eligibility record's `present_results`: every line of a complete log
/// (see [`Summary::eligibility_json`]) was searched for [`PRESENT_NOT_OK`]. A
/// record without it, or with another value (an earlier rule's), proves
/// nothing of the Presents' results.
pub const PRESENT_RESULTS_CHECKED: &str = "strict log with Present prefixes and interior rows";

/// What an exit code of `vicity-engine.exe` means.
pub fn exit_meaning(code: u32) -> &'static str {
    match code {
        0x0000_0000 => "ended normally",
        0xC000_0409 => "a fast fail: an abort (Rust: a failed allocation or a panic while panicking), or the C runtime's",
        0xC000_00FD => "a stack overflow",
        0xC000_0005 => "an access violation",
        0xC000_013A => "Ctrl+C or the console window closed",
        0x887A_0005 => "the host GPU device was lost",
        0x0000_0001 => "ended from outside (Task Manager and the like) or an error",
        0xFFFF_FFFF => "ended from outside (the gate's kill, Stop-Process)",
        _ => "see the log's last lines",
    }
}

// The runtime's wording (grep the code for each before changing it).
/// vicity-gpu host.rs `fail()` ("host GPU device removed ...; device removed:
/// ..."), draw.rs ("host device: removed while ..."), vicity-hle d3d12x.rs
/// ("vicity: host GPU failure: ...", which repeats the first).
pub const DEVICE_LOSS: &[&str] = &["host GPU device removed", "host device: removed", "vicity: host GPU failure"];
/// vicity-loader crash.rs (panic hook) and apps/vicity-engine run.rs; Rust's own.
const PANIC: &[&str] = &["vicity: panic on thread", "panicked at", "title main thread panicked"];
/// vicity-loader crash.rs `report` (unhandled only: first-chance reports are
/// exceptions the title may handle).
const CRASH: &[&str] = &["vicity: unhandled exception"];
/// vicity-hle xmem.rs.
const OUT_OF_MEMORY: &[&str] = &["Windows commit limit reached"];
/// vicity-gpu stall.rs (`VICITY_STALL_S`): said at 20 s without a frame and
/// once more at 60 s.
pub const HANG_DUMP: &[&str] = &["no frame begun for"];
/// vicity-gpu host.rs: no device was made, so nothing is drawn.
pub const NO_HOST_DEVICE: &[&str] = &["host device: no D3D12 device"];

/// Seconds since 1970 of `2026-12-02T05:22:00.546245Z`.
pub fn parse_time(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || !s.ends_with('Z') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| {
        let digits = s.get(r)?;
        digits.bytes().all(|c| c.is_ascii_digit()).then(|| digits.parse::<i64>().ok())?
    };
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let frac = match b[19] {
        b'.' if (22..=27).contains(&b.len()) => n(20..b.len()-1)? * 10_i64.pow(27 - b.len() as u32),
        b'Z' if b.len() == 20 => 0,
        _ => return None,
    };
    let days = days_from_civil(y, mo, d);
    if civil_from_days(days) != (y, mo, d) || h >= 24 || mi >= 60 || se >= 60 {
        return None;
    }
    let us = (days * 86_400 + h * 3600 + mi * 60 + se) * 1_000_000 + frac;
    // Keep a single reversible microsecond clock through the seconds API.
    if us.unsigned_abs() >= 1 << 52 { return None; }
    let t = us as f64 / 1e6;
    ((t * 1e6).round() as i64 == us).then_some(t)
}

fn precise_time(t: f64) -> String {
    let us = (t * 1e6).round() as i64;
    let ms = us.div_euclid(1000);
    let mut time = format_time(ms as f64 / 1000.);
    if us.rem_euclid(1000) != 0 {
        time.pop();
        time.push_str(&format!("{:03}Z", us.rem_euclid(1000)));
    }
    time
}

/// UTC to milliseconds for display.
pub fn format_time(t: f64) -> String {
    let ms = (t * 1000.0).round() as i64;
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s, f) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{f:03}Z")
}

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A line of a build from before the rename to ViCity (or of the gate then) with the names read here as they are
/// now: its modules (`jaxe_gpu::host`), its own lines (`jaxe: panic on thread`), the gate's (`jaxe.exe exited with`,
/// `build jaxe_sha256=`) and its switches (`JAXE_NAME=value`). Other mentions (file names) stay.
fn from_old_names(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains("jaxe") && !line.contains("JAXE_") {
        return line.into();
    }
    let mut out = line
        .replace(" jaxe_", " vicity_")
        .replace("jaxe.exe exited with", "vicity-engine.exe exited with")
        .replace("jaxe.exe ended by itself", "vicity-engine.exe ended by itself")
        .replace("JAXE_", "VICITY_");
    for own in ["jaxe: host GPU failure", "jaxe: panic on thread", "jaxe: unhandled exception"] {
        out = out.replace(own, &own.replacen("jaxe", "vicity", 1));
    }
    out.into()
}

/// Only SGR colour sequences are formatting. Leave malformed bytes visible
/// to the diagnostic parser and reject the line as eligibility evidence.
fn strip_ansi(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains('\x1b') {
        return line.into();
    }
    let mut parts = line.split('\x1b');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let Some((args, text)) = part.strip_prefix('[').and_then(|s| s.split_once('m')) else {
            return line.into();
        };
        if !args.bytes().all(|b| b.is_ascii_digit() || b == b';') {
            return line.into();
        }
        out.push_str(text);
    }
    out.into()
}

fn selected_device(msg: &str) -> bool {
    let Some((kind, fields)) = msg.split_once(" adapter=") else { return false };
    let Some((name, fields)) = fields.split_once(" vendor=") else { return false };
    let Some((vendor, mb)) = fields.split_once(" vram_mb=") else { return false };
    matches!(kind, "host device: selected high-performance adapter" | "host device: selected adapter")
        && !name.trim().is_empty()
        && (vendor == "0" || vendor.strip_prefix("0x").is_some_and(|v| v.len() == 4 && v.bytes().all(|b| b.is_ascii_hexdigit())))
        && !mb.is_empty() && mb.bytes().all(|b| b.is_ascii_digit()) && mb.parse::<u64>().is_ok()
}

fn driver_exit(msg: &str) -> Option<u32> {
    let value = msg.strip_prefix("vicity-engine.exe exited with 0x")?;
    let hex = value.get(..8)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let code = u32::from_str_radix(hex, 16).ok()?;
    (value.len() == 8 || value[8..] == format!(" ({})", exit_meaning(code))).then_some(code)
}

// Unlike the diagnostic parser, coverage needs the complete message.
// The short form omits copy and pipeline details.
fn complete_frame(msg: &str) -> bool {
    fn fields(mut msg: &str, delimiters: &[&str]) -> bool {
        for &delimiter in delimiters {
            let Some((number, rest)) = msg.split_once(delimiter) else { return false };
            if !number.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                || !number.parse::<f64>().is_ok_and(f64::is_finite) {
                return false;
            }
            msg = rest;
        }
        msg.is_empty()
    }
    fields(msg, &[" fps, ", " ms/frame (", " ms preparing; ", " ms on the GPU), ",
        " draws/frame; dropped per frame: ", " without a host pipeline"])
    || fields(msg, &[" fps, ", " ms/frame (", " ms preparing: copies ", " ms ", " MB; ",
        " ms on the GPU; ", " ms copying back ", " MB), ", " draws/frame; dropped per frame: ",
        " without a host pipeline (", " being made), ", " indirect executions"])
}

fn play_marker(msg: &str) -> bool {
    let Some((at, rest)) = msg.strip_prefix("play clock starts at ").and_then(|s| s.split_once(" s")) else {
        return false;
    };
    if !at.parse::<f64>().is_ok_and(|t| t.is_finite() && t >= 0.) { return false; }
    if rest.is_empty() { return true; }
    let Some((lines, tail)) = rest.strip_prefix(" (").and_then(|s| s.split_once(" frame lines in a row at ")) else {
        return false;
    };
    let Some(draws) = tail.strip_suffix(" draws or more, less those dropped)") else { return false };
    lines.parse::<u32>().is_ok() && draws.parse::<u32>().is_ok()
}

fn nonfinite_token(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '+'))
        .any(|token| token.parse::<f64>().is_ok_and(|n| !n.is_finite()))
}

/// One of the gate's own lines as `gate.ps1` writes it (`Add-Line`): `<time>  INFO gate.ps1: <msg>`, the time to
/// the microsecond. A driver of runs other than the gate (the launcher's Benchmark) writes the same lines after the
/// layer's log, so that [`summarise`] reads its run as a gate run.
pub fn own_line(t: f64, msg: &str) -> String {
    let us = (t * 1_000_000.0).round() as i64;
    let (secs, frac) = (us.div_euclid(1_000_000), us.rem_euclid(1_000_000));
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{frac:06}Z  INFO gate.ps1: {msg}", rest / 3600, rest / 60 % 60, rest % 60)
}

/// What a driver that watches the log as it grows needs of a frame line (`gate.ps1`'s look at it): the draws a
/// frame less those dropped without a host pipeline (the world is drawn from [`SUSTAINED_DRAWS`] on), and the
/// pipelines being made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveFrame {
    pub t: f64,
    pub net_draws: f64,
    pub making: f64,
}

/// A line of the log, if it is a frame line of `vicity_gpu::host`.
pub fn live_frame(raw: &str) -> Option<LiveFrame> {
    let line = strip_ansi(raw);
    let line = from_old_names(&line);
    let p = split(line.trim_start_matches('\u{feff}').trim_end())?;
    if p.target != "vicity_gpu::host" {
        return None;
    }
    let f = frame(p.t, p.msg, false)?;
    Some(LiveFrame { t: p.t, net_draws: f.net_draws(), making: number_before(p.msg, " being made").unwrap_or(0.0) })
}

/// A log line's parts: time, level, target, message.
struct Parts<'a> {
    t: f64,
    level: &'a str,
    target: &'a str,
    msg: &'a str,
}

fn split(line: &str) -> Option<Parts<'_>> {
    let (stamp, rest) = line.split_once(' ')?;
    let t = parse_time(stamp)?;
    let (level, rest) = rest.trim_start().split_once(' ')?;
    if !matches!(level, "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE") {
        return None;
    }
    let (target, msg) = rest.trim_start().split_once(": ")?;
    if target.contains(' ') {
        return None;
    }
    Some(Parts { t, level, target, msg })
}

/// Use the report parser to distinguish gate evidence from quoted engine output.
pub(crate) fn gate_message(raw: &str) -> Option<String> {
    let line = strip_ansi(raw);
    let p = split(line.trim_start_matches('\u{feff}').trim_end())?;
    (p.target == "gate.ps1").then(|| p.msg.to_owned())
}

fn is_number_char(c: char) -> bool {
    c.is_ascii_digit() || c == '.' || c == '-'
}

/// The number right before the first `needle`.
fn number_before(text: &str, needle: &str) -> Option<f64> {
    let head = &text[..text.find(needle)?];
    let start = head.char_indices().rev().find(|&(_, c)| !is_number_char(c)).map_or(0, |(i, c)| i + c.len_utf8());
    head[start..].parse().ok()
}

/// The number right after the first `needle`.
fn number_after(text: &str, needle: &str) -> Option<f64> {
    let tail = &text[text.find(needle)? + needle.len()..];
    let end = tail.find(|c: char| !is_number_char(c)).unwrap_or(tail.len());
    tail[..end].parse().ok()
}

fn frame(t: f64, msg: &str, retain_invalid_fps: bool) -> Option<Frame> {
    let (fps, rest) = msg.split_once(" fps, ")?;
    // Keep an otherwise recognizable frame in its original window so the
    // optional floor sees the same invalid-sample check as a logged NaN.
    let fps = match fps.parse() {
        Ok(value) => value,
        Err(_) if retain_invalid_fps => f64::NAN,
        Err(_) => return None,
    };
    let dropped = number_before(rest, " without a host pipeline");
    Some(Frame {
        t,
        fps,
        ms: number_before(rest, " ms/frame")?,
        prep: number_after(rest, "ms/frame (")?,
        gpu: number_before(rest, " ms on the GPU")?,
        draws: number_before(rest, " draws/frame")?,
        dropped: dropped.unwrap_or(0.0),
        dropped_recorded: dropped.is_some(),
    })
}

/// `times between presents over 303 frames: shortest 14.6 ms, median 16.7,
/// 95th percentile 17.2, 99th 17.6, longest 17.8; change from one to the
/// next: median 0.4 ms, 95th percentile 1.2, largest 3.2` (vicity-gpu host.rs
/// `intervals_line`).
fn pace(t: f64, msg: &str) -> Option<Pace> {
    let rest = msg.strip_prefix("times between presents over ")?;
    // (The part after the `;` has a median and a 95th percentile of its own.)
    let (times, _) = rest.split_once(';')?;
    Some(Pace {
        t,
        frames: number_before(times, " frames:")?,
        median: number_after(times, "median ")?,
        p99: number_after(times, "99th ")?,
        longest: number_after(times, "longest ")?,
    })
}

fn any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

fn min_opt(a: Option<f64>, b: f64) -> Option<f64> {
    Some(a.map_or(b, |a| a.min(b)))
}

fn max_opt(a: Option<f64>, b: f64) -> Option<f64> {
    Some(a.map_or(b, |a| a.max(b)))
}

/// Every `VICITY_NAME=value` the text mentions (the runtime names its
/// switches with their values in many lines).
fn mentions(text: &str, into: &mut BTreeMap<String, String>) {
    let mut rest = text;
    while let Some(i) = rest.find("VICITY_") {
        let tail = &rest[i..];
        let name_len = tail.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(tail.len());
        let (name, after) = tail.split_at(name_len);
        rest = after;
        if let Some(value) = after.strip_prefix('=') {
            let len = value.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))).unwrap_or(value.len());
            if len > 0 && name.len() > "VICITY_".len() {
                into.insert(name.to_owned(), value[..len].to_owned());
            }
        }
    }
}

/// Linear-interpolated percentile (`q` in 0..=1) of sorted values.
pub fn percentile(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64))
}

fn sorted(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    v
}

/// Reads a whole log.
pub fn summarise(log_name: &str, text: &str, thresholds: &Thresholds) -> Summary {
    let mut frames = Vec::new();
    let mut paces = Vec::new();
    let (mut start, mut end) = (None::<f64>, None::<f64>);
    let mut play_clock = None;
    let mut s = Summary {
        log: log_name.to_owned(),
        verdict: Verdict::Error,
        reasons: Vec::new(),
        notes: Vec::new(),
        thresholds: thresholds.clone(),
        start: None,
        end: None,
        play_start: None,
        play_source: "none",
        play_end: None,
        play_s: 0.0,
        frames: Vec::new(),
        window: Vec::new(),
        pace: Vec::new(),
        all_pace: Vec::new(),
        pace_lines: 0,
        gap_play_s: 0.0,
        gap_play_at: None,
        gap_run_s: 0.0,
        vram_budget_min: None,
        vram_in_use_max: None,
        process_mb_max: None,
        commit_left_min: None,
        warns: BTreeMap::new(),
        errors: BTreeMap::new(),
        messages: Vec::new(),
        messages_left_out: 0,
        perf: crate::perf::Log::default(),
        events: Events::default(),
        exit_code: None,
        end_how: None,
        requested_by_gate: false,
        gate: Gate::default(),
        mentioned: BTreeMap::new(),
        input: Vec::new(),
        adapter: AdapterSeen::default(),
        no_device: None,
        hang_last: None,
        stalled: None,
        present_not_ok: 0,
        device_at: None,
        engine_through: None,
        exit_at: None,
        unreadable: 0,
    };
    // The times the title's end began, by what began it.
    let mut ended_at: Option<f64> = None;
    for raw in text.lines() {
        let line = strip_ansi(raw);
        let line = from_old_names(&line);
        // (PowerShell may start what it appends with a byte-order mark.)
        let line = line.trim_start_matches('\u{feff}');
        if raw.contains(PRESENT_NOT_OK) || line.contains(PRESENT_NOT_OK) {
            s.present_not_ok += 1;
        }
        // A single short word after a verified exit cannot contain a
        // timestamp, target or warning. Never use such a line as evidence.
        if s.exit_at.is_some() && raw.strip_suffix(" \u{fffd}").is_some_and(|word|
            (1..=10).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_alphabetic())
                && !nonfinite_token(word) && !PRESENT_NOT_OK.to_ascii_lowercase().contains(&word.to_ascii_lowercase()))
        {
            continue;
        }
        let parsed = split(line);
        // `eprintln!` ends the translator's note with LF: one at the end of
        // the log without it, or with CR LF, may have lost its counted text.
        let after = raw.as_ptr() as usize - text.as_ptr() as usize + raw.len();
        let translator_note = text.as_bytes().get(after) == Some(&b'\n') && rt_host_note(raw);
        if !raw.is_empty() && !translator_note && (raw.contains('\u{fffd}') || line.chars().any(char::is_control)
            || parsed.as_ref().is_none_or(|p| p.msg.is_empty() || p.target.is_empty()
                || !p.target.bytes().all(|c| c.is_ascii_alphanumeric() || b"_:.-".contains(&c)))
            || (!line.contains(PRESENT_NOT_OK) && (line.contains("swap chain:") && line.contains("succeed")
                || parsed.as_ref().is_some_and(present_prefix)
                || line.contains("did not plainly") || line.contains("plainly succeed")))
            || nonfinite_token(line))
        {
            s.unreadable += 1;
        }
        let Some(p) = parsed else {
            // A line of a crash report, or of the title's own output.
            count_events(line, &mut s.events);
            continue;
        };
        let own = p.target == "gate.ps1";
        if !own {
            if p.target.starts_with("gate.") || p.msg.starts_with("vicity-engine.exe exited with")
                || p.msg.starts_with("play clock starts") || p.msg.starts_with("segment ") {
                s.unreadable += 1;
            }
            start = Some(start.map_or(p.t, |s: f64| s.min(p.t)));
            end = Some(end.map_or(p.t, |e: f64| e.max(p.t)));
        }
        if own {
            gate_line(p.t, p.msg, &mut s);
            if p.level != "INFO" || (p.msg.starts_with("play clock starts") && !play_marker(p.msg)) {
                s.unreadable += 1;
            }
            if p.msg.starts_with("vicity-engine.exe exited") {
                // Keep reporting nonzero codes even with a damaged suffix.
                s.exit_code = p.msg.strip_prefix("vicity-engine.exe exited with 0x")
                    .and_then(|hex| u32::from_str_radix(hex.get(..8)?, 16).ok());
                if driver_exit(p.msg).is_none() || s.exit_at.replace(p.t).is_some() {
                    s.unreadable += 1;
                }
            }
        }
        // (The gate's copy of what the crash log gained is searched too.)
        count_events(p.msg, &mut s.events);
        match p.level {
            "WARN" => *s.warns.entry(p.target.to_owned()).or_default() += 1,
            "ERROR" => *s.errors.entry(p.target.to_owned()).or_default() += 1,
            _ => {}
        }
        match p.level {
            "WARN" | "ERROR" if !note_message(&mut s.messages, p.level, p.target, p.t, p.msg) => s.messages_left_out += 1,
            _ => {}
        }
        if own {
            continue;
        }
        mentions(p.msg, &mut s.mentioned);
        if p.target == "vicity_gpu::host" && p.msg.starts_with("host device: selected ") {
            if p.level != "INFO" || !selected_device(p.msg) || s.device_at.replace(p.t).is_some() {
                s.unreadable += 1;
            }
        }
        if let Some(i) = p.msg.find("no frame begun for ") {
            let what = &p.msg[i..];
            s.hang_last = Some((p.t, what[..what.find(')').map_or(what.len(), |e| e + 1)].to_owned()));
        }
        match p.target {
            "vicity_gpu::host" => {
                if let Some(f) = frame(p.t, p.msg, thresholds.min_p5_fps.is_some()) {
                    if p.level == "INFO" && complete_frame(p.msg) {
                        s.engine_through = Some(p.t);
                    }
                    frames.push(f);
                } else if let Some(x) = pace(p.t, p.msg) {
                    paces.push(x);
                } else {
                    host_line(p.msg, &mut s);
                }
            }
            // "memory: process 9105 MB private and resident; ..." (shadow.rs).
            "vicity_gpu::shadow" => {
                if let Some(mb) = number_after(p.msg, "memory: process ") {
                    s.process_mb_max = max_opt(s.process_mb_max, mb);
                }
            }
            // "title: suspending (window closed)", then "title: ending
            // (suspended)" (lifecycle.rs).
            "vicity_hle::modules::lifecycle" => {
                if p.level == "INFO" && matches!(p.msg, "title: ending (suspended)"
                    | "title: ending (did not finish suspending in time)") {
                    s.engine_through = Some(p.t);
                }
                if let Some(why) = p.msg.strip_prefix("title: suspending (") {
                    ended_at.get_or_insert(p.t);
                    s.end_how.get_or_insert_with(|| why.split(')').next().unwrap_or("").to_owned());
                } else if p.msg.starts_with("title: ending") {
                    ended_at.get_or_insert(p.t);
                    s.end_how.get_or_insert_with(|| p.msg.to_owned());
                }
            }
            _ => {}
        }
        // "input live: ...", "input script: ..." (gameinput script.rs).
        if p.target.starts_with("vicity_hle::modules::gameinput") && p.msg.starts_with("input ") && s.input.len() < 16 {
            s.input.push(format!("{} {}", format_time(p.t), p.msg));
        }
    }
    play_clock = play_clock.or(s.gate.play_clock);
    // One unconfirmed step of a segment's is enough to say so.
    let world = std::mem::take(&mut s.gate.world);
    for seg in &mut s.gate.segments {
        for (_, confirmed) in world.iter().filter(|(name, _)| *name == seg.name) {
            seg.world_confirmed = Some(seg.world_confirmed.unwrap_or(true) && *confirmed);
        }
    }
    s.gate.world = world;
    if let Some(left) = s.gate.commit_left_min_mb {
        s.commit_left_min = min_opt(s.commit_left_min, left);
    }
    s.start = start;
    s.end = end;
    frames.sort_by(|a, b| a.t.total_cmp(&b.t));
    s.pace_lines = paces.len();
    judge(&mut s, frames, play_clock, ended_at);
    // The pacing lines in gameplay after the skip: each covers the 5 s
    // before it, so one counts once it ends past the start and the skip.
    if let (Some(a), Some(b)) = (s.play_start, s.play_end) {
        let from = a + s.thresholds.skip_s;
        s.pace = paces.iter().copied().filter(|x| x.t >= from + 4.5 && x.t <= b).collect();
    }
    s.all_pace = paces;
    s
}

fn count_events(text: &str, e: &mut Events) {
    if !text.contains(' ') {
        return;
    }
    e.device_loss += u64::from(any(text, DEVICE_LOSS));
    e.panic += u64::from(any(text, PANIC));
    e.crash += u64::from(any(text, CRASH));
    e.out_of_memory += u64::from(any(text, OUT_OF_MEMORY));
    e.hang_dump += u64::from(any(text, HANG_DUMP));
    e.no_host_device += u64::from(any(text, NO_HOST_DEVICE));
}

/// A `vicity_gpu::host` line other than the frame and pacing lines: the
/// adapter, the card's memory, no device (vicity-gpu host.rs).
fn host_line(msg: &str, s: &mut Summary) {
    if msg.starts_with("host device: selected ") {
        // "... adapter adapter=AMD Radeon RX 9070 XT vendor=0x1002 vram_mb=16191"
        if let Some((_, rest)) = msg.split_once(" adapter=") {
            s.adapter.name = Some(rest.split(" vendor=").next().unwrap_or(rest).trim().to_owned());
        }
        s.adapter.vram_mb = number_after(msg, "vram_mb=");
    } else if msg.starts_with("card memory: over the budget") {
        // "...; used 15800 / budget 15200 MB"
        if let Some(u) = number_after(msg, "; used ") {
            s.vram_in_use_max = max_opt(s.vram_in_use_max, u);
        }
        if let Some(b) = number_after(msg, " / budget ") {
            s.vram_budget_min = min_opt(s.vram_budget_min, b);
        }
    } else if let Some(rest) = msg.strip_prefix("host device: no D3D12 device") {
        let why = rest.split_once("error=").map_or(rest.trim_start_matches([';', ' ']), |(_, e)| e);
        s.no_device.get_or_insert_with(|| why.trim().to_owned());
    }
}

/// A WARN or ERROR line kept for the report: with the ones like it (the
/// same words before the first `name=value` field, numbers aside) as one,
/// the first one's text.
#[derive(Clone, Debug)]
pub struct Message {
    pub level: &'static str,
    pub target: String,
    pub first: f64,
    pub text: String,
    pub count: u64,
    key: String,
}

/// How many different messages of a level a report keeps (a log that warns
/// in a thousand ways is told by the counts by module). Each level has its
/// own room, so that warnings never crowd an error out.
const MESSAGES: usize = 64;

/// What makes two lines alike: the words before the line's first
/// `name=value` field, without numbers (decimal digits, and whole `0x...`
/// words).
fn message_key(msg: &str) -> String {
    let words = msg.find('=').and_then(|eq| msg[..eq].rfind(' ')).map_or(msg, |sp| &msg[..sp]);
    let mut key = String::new();
    for word in words.split(' ').filter(|w| !w.trim_start_matches(['(', '[', '"']).starts_with("0x")) {
        key.extend(word.chars().filter(|c| !c.is_ascii_digit()));
        key.push(' ');
        if key.len() >= 200 {
            break;
        }
    }
    key
}

/// Notes the line; whether it was kept or counted (`false`: a new kind with
/// no room left).
fn note_message(all: &mut Vec<Message>, level: &str, target: &str, t: f64, msg: &str) -> bool {
    let level = if level == "ERROR" { "ERROR" } else { "WARN" };
    let key = message_key(msg);
    if let Some(m) = all.iter_mut().find(|m| m.level == level && m.target == target && m.key == key) {
        m.count += 1;
    } else if all.iter().filter(|m| m.level == level).count() < MESSAGES {
        let text: String = msg.chars().take(220).collect();
        all.push(Message { level, target: target.to_owned(), first: t, text, count: 1, key });
    } else {
        return false;
    }
    true
}

/// One `gate.ps1: ...` line (tools/gate/gate.ps1 writes them; tools/gate/README.md).
fn gate_line(t: f64, msg: &str, s: &mut Summary) {
    let g = &mut s.gate;
    if let Some(rest) = msg.strip_prefix("setting ") {
        if let Some((k, v)) = rest.split_once('=') {
            g.settings.insert(k.trim().to_owned(), v.to_owned());
        }
    } else if let Some(rest) = msg.strip_prefix("build ") {
        if let Some((k, v)) = rest.split_once('=') {
            g.build.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    } else if let Some(rest) = msg.strip_prefix("run ") {
        for part in rest.split_whitespace() {
            match part.split_once('=') {
                Some(("label", v)) => g.label = Some(v.to_owned()),
                Some(("seconds", v)) => g.seconds = v.parse().ok(),
                Some(("scenario", v)) => g.scenario = Some(v.to_owned()),
                _ => {}
            }
        }
    } else if msg.starts_with("play clock starts") {
        g.ambiguous_clock |= g.play_clock.is_some();
        g.play_clock.get_or_insert(t);
    } else if let Some(rest) = msg.strip_prefix("segment ") {
        // "segment <name> starts" / "segment <name> ends" (a name has no spaces).
        match rest.split_once(' ') {
            Some((name, what)) if what == "starts" && g.segments.len() < 256 => {
                g.segments.push(Segment { name: name.to_owned(), start: t, end: None, world_confirmed: None });
            }
            Some((name, what)) if what == "ends" => {
                if let Some(seg) = g.segments.iter_mut().rev().find(|s| s.name == name && s.end.is_none()) {
                    seg.end = Some(t);
                } else {
                    g.ambiguous_clock = true;
                }
            }
            _ => g.ambiguous_clock = true,
        }
    } else if let Some(rest) = msg.strip_prefix("world step ") {
        // "world step confirmed: <name> ..." / "world step not confirmed: <name>: why".
        let (confirmed, rest) = match rest.strip_prefix("not confirmed: ") {
            Some(r) => (false, r),
            None => (true, rest.strip_prefix("confirmed: ").unwrap_or(rest)),
        };
        // (Given to its segment once the log is read: the step is made
        // before the segment's clock starts.)
        let name = rest.split([' ', ':']).next().unwrap_or("");
        if g.world.len() < 256 {
            g.world.push((name.to_owned(), confirmed));
        }
    } else if msg.starts_with("measurement ends") {
        g.measure_end.get_or_insert(t);
    } else if let Some(how) = msg.strip_prefix("stop requested") {
        g.stop_at.get_or_insert(t);
        g.stop_how.get_or_insert_with(|| how.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("memory stop") {
        g.memory_stop = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("stall stop") {
        g.stall_stop = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("no-device stop") {
        g.no_device_stop = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("device-loss stop") {
        g.device_loss_stop = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("person input: ") {
        g.person_input = Some(what.to_owned());
    } else if let Some(what) = msg.strip_prefix("killed") {
        g.killed = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(what) = msg.strip_prefix("ended by itself") {
        g.ended_by_itself = Some(what.trim_start_matches([' ', ':']).to_owned());
    } else if let Some(n) = number_after(msg, "commit left lowest ") {
        g.commit_left_min_mb = Some(n);
        g.commit_left_min_at_s = number_after(msg, " MB at ");
    } else if msg.starts_with("screenshot") && g.screenshots.len() < 64 {
        g.screenshots.push(msg.to_owned());
    }
}

/// Gameplay, the statistics' windows, gaps and the verdict.
fn judge(s: &mut Summary, frames: Vec<Frame>, play_clock: Option<f64>, ended_at: Option<f64>) {
    let th = s.thresholds.clone();
    // Gameplay starts at the play clock, else at the start of the first
    // window of a sustained run of high draw counts.
    let sustained = frames
        .windows(SUSTAINED_WINDOWS)
        .position(|w| w.iter().all(|f| f.net_draws() >= SUSTAINED_DRAWS));
    (s.play_start, s.play_source) = match (play_clock, sustained) {
        (Some(t), _) => (Some(t), "gate play clock"),
        (None, Some(i)) => (Some(if i > 0 { frames[i - 1].t } else { frames[i].t - 5.0 }), "draw count"),
        (None, None) => (None, "none"),
    };
    // Gameplay ends where the gate ended the measurement (right before its
    // close) or asked for the end, else where the title's end began, else at
    // the last line.
    let stop = s.gate.stop_at;
    let play_end = [s.gate.measure_end, stop, ended_at, s.end].into_iter().flatten().reduce(f64::min);
    s.play_end = play_end;
    s.play_s = match (s.play_start, play_end) {
        (Some(a), Some(b)) => (b - a).max(0.0),
        _ => 0.0,
    };
    // A window counts once it lies wholly after the start and the skip.
    if let (Some(a), Some(b)) = (s.play_start, play_end) {
        let from = a + th.skip_s;
        s.window = (1..frames.len()).filter(|&i| frames[i - 1].t >= from - 0.5 && frames[i].t <= b).collect();
    }
    // Gaps between frame lines (and from the last one to the end).
    let gaps = |lo: f64, hi: f64| -> (f64, Option<f64>) {
        let times: Vec<f64> = frames.iter().map(|f| f.t).filter(|&t| t >= lo && t <= hi).collect();
        let mut best = (0.0, None);
        let mut prev = lo;
        for &t in times.iter().chain(std::iter::once(&hi)) {
            if t - prev > best.0 {
                best = (t - prev, Some(prev));
            }
            prev = t;
        }
        best
    };
    if let (Some(first), Some(b)) = (frames.first(), play_end) {
        s.gap_run_s = gaps(first.t, b).0;
    }
    if let (Some(a), Some(b)) = (s.play_start, play_end) {
        (s.gap_play_s, s.gap_play_at) = gaps(a, b);
    }
    // Did the gate ask for the end, and before anything else ended it?
    s.requested_by_gate = match stop {
        Some(t) => s.gate.ended_by_itself.is_none() && ended_at.is_none_or(|e| e >= t - 0.5),
        None => false,
    };
    // A hang line with no frame line after it: the title stalled and never
    // came back (to the end of the log, or to the gate's stall stop).
    let last_frame = frames.last().map(|f| f.t);
    s.stalled = s.hang_last.clone().filter(|(t, _)| last_frame.is_none_or(|f| f < *t));
    s.frames = frames;

    let e = &s.events;
    let crashed_by_code = matches!(s.exit_code, Some(0xC000_0005 | 0xC000_0409 | 0xC000_00FD));
    let lost_by_code = s.exit_code == Some(0x887A_0005);
    let ended = ended_at.is_some() || s.exit_code.is_some() || stop.is_some() || e.crash + e.panic + e.device_loss > 0;
    let stall = stall_reason(s, ended);
    let no_device = s.no_device.clone().or_else(|| s.gate.no_device_stop.clone());
    if let Some(why) = no_device {
        let stop = if s.gate.no_device_stop.is_some() { "; the gate's no-device stop ended the run" } else { "" };
        s.reasons.push(format!("no host D3D12 device: {why}; the layer rendered nothing, so the run cannot be judged{stop}"));
        s.verdict = Verdict::Error;
    } else if s.frames.is_empty()
        && let Some(stall) = stall.clone()
    {
        // Never one frame line, but the title stopped making frames: a
        // stall of the run, not a log that cannot be read.
        s.reasons.push(stall);
        s.verdict = Verdict::Fail;
    } else if s.frames.is_empty() {
        s.reasons.push("no frame lines (vicity_gpu::host: ... fps): the log cannot be judged".into());
        s.verdict = Verdict::Error;
    } else if s.play_start.is_none() && !ended && stall.is_none() {
        s.reasons.push("the log ends before gameplay, with no end recorded (truncated?)".into());
        s.verdict = Verdict::Error;
    } else {
        if let Some(target) = th.min_p5_fps {
            if s.window.is_empty() || s.window.iter().any(|&i| !s.frames[i].fps.is_finite() || s.frames[i].fps < 0.0) {
                s.reasons.push(format!("cannot judge the {target} fps target: missing or invalid gameplay FPS samples"));
            } else if let Some(p5) = s.stats(|f| f.fps).p5
                && p5 < target
            {
                s.reasons.push(format!("gameplay window p5 is {p5} fps (at least {target} fps required)"));
            }
        }
        let r = &mut s.reasons;
        if let Some(problem) = s.gate.settings.get("gate.measurement_error") {
            r.push(format!("measurement rejected by gate checks ({problem})"));
        }
        match s.play_start {
            None => r.push(format!(
                "gameplay never started (no play clock of the gate's, no {SUSTAINED_WINDOWS} frame lines in a row at {SUSTAINED_DRAWS} draws or more less those dropped); at least {} s needed",
                th.min_play_s
            )),
            Some(_) if s.play_s < th.min_play_s => {
                r.push(format!("only {:.0} s in gameplay (at least {} s, --min-play-s)", s.play_s, th.min_play_s))
            }
            _ => {}
        }
        if e.device_loss > 0 || lost_by_code {
            let stop = s.gate.device_loss_stop.as_ref().map_or(String::new(), |m| format!("; the gate's device-loss stop ended the run ({m})"));
            r.push(format!("the host GPU device was lost ({} lines{}){stop}", e.device_loss, if lost_by_code { ", exit 0x887A0005" } else { "" }));
        }
        if e.panic > 0 {
            r.push(format!("a panic ({} lines)", e.panic));
        }
        if e.crash > 0 || crashed_by_code {
            let code = s.exit_code.filter(|_| crashed_by_code).map(|c| format!(", exit {c:#010X}")).unwrap_or_default();
            r.push(format!("a crash ({} lines{code})", e.crash));
        }
        if s.gap_play_s > th.max_gap_s {
            r.push(format!(
                "{:.1} s without a frame line in gameplay from {} (at most {} s, --max-gap-s)",
                s.gap_play_s,
                s.gap_play_at.map_or("?".into(), format_time),
                th.max_gap_s
            ));
        }
        if let Some(stall) = stall {
            r.push(stall);
        }
        if th.fail_on_memory_stop
            && let Some(m) = &s.gate.memory_stop
        {
            r.push(format!("the gate's memory stop ended the run: {m}"));
        }
        if th.fail_on_unconfirmed_world {
            for seg in s.gate.segments.iter().filter(|g| g.world_confirmed == Some(false)) {
                r.push(format!(
                    "segment {}: its world step (teleport, time, weather) was not confirmed, so it may have measured another place (--allow-unconfirmed-world)",
                    seg.name
                ));
            }
        }
        // A run the gate ended at its boot timeout measured no segment,
        // whatever the draw counts say (the gate's own rule for the world
        // may be stricter than the one here).
        if s.gate.play_clock.is_none() && s.gate.stop_how.as_deref().is_some_and(|h| h.contains("boot timeout")) {
            r.push("the gate's boot timeout ended the run: the gate did not see the world, so no segment was measured".into());
        }
        // An exit code that is no crash's or device loss's, and not that of
        // the gate's own kill: still an error of the title's or the layer's.
        if let Some(code) = s.exit_code
            && code != 0
            && !crashed_by_code
            && !lost_by_code
            && s.gate.killed.is_none()
        {
            r.push(format!("vicity-engine.exe exited with {code:#010X} ({})", exit_meaning(code)).replacen("0X", "0x", 1));
        }
        // (A stall already says how the run ended.)
        if th.require_gate_stop && !s.requested_by_gate && s.stalled.is_none() {
            let g = &s.gate;
            let gate_run = g.label.is_some() || !g.build.is_empty() || !g.settings.is_empty();
            r.push(match (stop, &g.ended_by_itself, &s.end_how) {
                (_, Some(what), _) => format!("vicity-engine.exe ended by itself before the gate's stop ({what})"),
                (None, None, how) if gate_run => format!(
                    "the run ended without a stop from the gate ({}; the gate recorded the run but no stop)",
                    how.as_deref().unwrap_or("how it ended is not recorded")
                ),
                (None, None, Some(how)) => format!("the run ended without a stop from the gate ({how}; no gate.ps1 lines at all: not a gate run?)"),
                (None, None, None) => "the run ended without a stop from the gate (no gate.ps1 lines at all: not a gate run?)".into(),
                (Some(_), None, how) => format!("the title's end began before the gate's stop ({})", how.as_deref().unwrap_or("?")),
            });
        }
        s.verdict = if s.reasons.is_empty() { Verdict::Pass } else { Verdict::Fail };
    }
    // Worth knowing, not failing.
    let n = &mut s.notes;
    if let Some(p) = &s.gate.person_input {
        n.push(format!("a person used the pad during the run: {p}"));
    }
    if let Some(k) = &s.gate.killed {
        n.push(format!("the gate killed vicity-engine.exe: {k}"));
    }
    if s.events.hang_dump > 0 {
        n.push(format!("{} stall lines (no frame begun for VICITY_STALL_S seconds)", s.events.hang_dump));
    }
    if s.events.out_of_memory > 0 {
        n.push(format!("{} refused-allocation lines (commit limit)", s.events.out_of_memory));
    }
    if s.exit_code.is_none() {
        n.push("no exit code recorded (gate.ps1 writes it once vicity-engine.exe has ended; a launcher's log has none)".into());
    }
    if s.gate.settings.is_empty() {
        n.push("no settings recorded (gate.ps1 writes them: not a gate run, or the gate never got to the end of it): vicity-gate compare cannot prove this run comparable".into());
    }
    for seg in s.gate.segments.iter().filter(|g| g.end.is_none()) {
        n.push(format!("segment {} never ended (the run ended in it): it has no statistics", seg.name));
    }
    if s.play_source == "draw count" {
        n.push(format!(
            "gameplay detected by draw count ({SUSTAINED_WINDOWS} frame lines in a row at {SUSTAINED_DRAWS}+ draws run a frame less those dropped without a host pipeline): loading screens or an engine cutscene may count"
        ));
    }
    if !s.frames.is_empty() && s.pace_lines == 0 {
        n.push("no \"times between presents\" lines: no per-frame statistics, only the frame lines' one-second samples".into());
    }
    if s.window.is_empty() && !s.frames.is_empty() {
        n.push("no frame line in gameplay after the skip: no frame statistics".into());
    }
}

/// Why a stalled run fails: the hang line, when, and how the log ends.
fn stall_reason(s: &Summary, ended: bool) -> Option<String> {
    let g = &s.gate;
    let Some((t, what)) = &s.stalled else {
        return g.stall_stop.as_ref().map(|m| format!("the gate's stall stop ended the run: {m}"));
    };
    let mut r = format!("the title stalled: \"{what}\" at {}, and no frame line after it", format_time(*t));
    if let Some(m) = &g.stall_stop {
        r += &format!("; the gate's stall stop ended the run ({m})");
    } else if !ended && let Some(end) = s.end {
        r += &format!(
            "; the log ends {:.0} s later with no end recorded (no exit code, no stop of the gate's: the run, or the PC, stopped there)",
            end - t
        );
    }
    Some(r)
}

/// The pacing lines over a stretch of the run.
struct Pacing {
    lines: usize,
    frames: f64,
    /// The median of the lines' medians.
    median: Option<f64>,
    p99_worst: Option<f64>,
    p99_median: Option<f64>,
    longest: Option<f64>,
    /// Lines (5 s intervals) whose longest frame was over each of
    /// [`LONG_FRAME_MS`].
    lines_over: [usize; 3],
}

impl Pacing {
    fn of<'a>(lines: impl Iterator<Item = &'a Pace> + Clone) -> Pacing {
        let p99 = sorted(lines.clone().map(|x| x.p99));
        let medians = sorted(lines.clone().map(|x| x.median));
        let mut lines_over = [0; 3];
        for x in lines.clone() {
            for (n, ms) in lines_over.iter_mut().zip(LONG_FRAME_MS) {
                *n += usize::from(x.longest > ms);
            }
        }
        Pacing {
            lines: p99.len(),
            frames: lines.clone().map(|x| x.frames).sum(),
            median: percentile(&medians, 0.5),
            p99_worst: p99.last().copied(),
            p99_median: percentile(&p99, 0.5),
            longest: lines.map(|x| x.longest).reduce(f64::max),
            lines_over,
        }
    }

    /// The frame rate of the slowest hundredth of the frames: from the
    /// median of the intervals' 99th percentile frame times.
    fn low_1pct_fps(&self) -> Option<f64> {
        self.p99_median.filter(|ms| *ms > 0.0).map(|ms| 1000.0 / ms)
    }

    fn to_json(&self) -> Json {
        Json::obj()
            .with("lines", self.lines)
            .with("frames", self.frames)
            .with("median_ms", self.median)
            .with("p99_ms_median", self.p99_median)
            .with("p99_ms_worst", self.p99_worst)
            .with("low_1pct_fps", self.low_1pct_fps())
            .with("longest_ms", self.longest)
            .with("lines_longest_over_33_3_ms", self.lines_over[0])
            .with("lines_longest_over_50_ms", self.lines_over[1])
            .with("lines_longest_over_100_ms", self.lines_over[2])
    }
}

/// A segment's own statistics: the frame lines from a second after its
/// start (a line is a sample of the second before it) and the pacing lines
/// that lie wholly in it.
struct SegmentStats {
    seconds: f64,
    windows: usize,
    fps_median: Option<f64>,
    fps_p5: Option<f64>,
    fps_min: Option<f64>,
    ms_median: Option<f64>,
    draws_median: Option<f64>,
    pacing: Pacing,
}

/// Statistics of a quantity over the windows.
struct Stats {
    median: Option<f64>,
    p5: Option<f64>,
    p95: Option<f64>,
    max: Option<f64>,
}

impl Summary {
    /// The performance log's rows of gameplay (after the skip, to its end).
    pub fn per_second_gameplay(&self) -> Option<crate::perf::Stats> {
        let (a, b) = (self.play_start?, self.play_end?);
        crate::perf::stats(&self.perf, a + self.thresholds.skip_s, b)
    }

    /// The performance log's rows of each segment that ended.
    pub fn per_second_segments(&self) -> Vec<(&str, crate::perf::Stats)> {
        self.gate
            .segments
            .iter()
            .filter_map(|seg| Some((seg.name.as_str(), crate::perf::stats(&self.perf, seg.start, seg.end?)?)))
            .collect()
    }

    /// What the leaderboard figures measure: the gate's segments that
    /// ended (the menus, the warm-up, the world steps and their settling
    /// left out), else gameplay after the skip. Their name for a report.
    fn measured(&self) -> (Vec<(f64, f64)>, String) {
        if !self.gate.segments.is_empty() {
            let ended: Vec<&Segment> = self.gate.segments.iter().filter(|g| g.end.is_some()).collect();
            let names = ended.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", ");
            return (ended.iter().filter_map(|g| Some((g.start, g.end?))).collect(), format!("segments {names}"));
        }
        match (self.play_start, self.play_end) {
            (Some(a), Some(b)) => (vec![(a + self.thresholds.skip_s, b)], "gameplay".to_owned()),
            _ => (Vec::new(), "gameplay".to_owned()),
        }
    }

    /// The leaderboard figures of what was measured ([`Summary::measured`]).
    pub fn board_measured(&self) -> Option<crate::board::Board> {
        let (stretches, _) = self.measured();
        crate::board::board(&crate::board::inside(&self.perf, &stretches), self.thresholds.min_draws)
    }

    /// The leaderboard figures of each segment that ended.
    pub fn board_segments(&self) -> Vec<(&str, crate::board::Board)> {
        self.gate
            .segments
            .iter()
            .filter_map(|g| {
                let rows = crate::board::inside(&self.perf, &[(g.start, g.end?)]);
                Some((g.name.as_str(), crate::board::board(&rows, self.thresholds.min_draws)?))
            })
            .collect()
    }

    /// Record the actual observations, never a clipped intersection. The
    /// play clock is common to all stretches, including repeated names.
    fn eligibility_json(&self) -> (Json, Json) {
        use crate::board::{eligibility, inside};
        let ms = |t: f64| (t * 1000.0).round() as i64;
        let origin = ms(self.play_start.unwrap_or_default());
        let mut problems = std::collections::BTreeSet::new();
        if self.play_source != "gate play clock" || self.gate.ambiguous_clock {
            problems.insert("missing or restarted play clock");
        }
        if self.gate.segments.iter().any(|g| g.end.is_none()) {
            problems.insert("unfinished segment");
        }
        if self.perf.malformed > 0 {
            problems.insert("discarded malformed performance rows");
        }
        if self.perf.out_of_order > 0 {
            problems.insert("discarded out-of-order performance rows");
        }
        if self.perf.invalid_cells {
            problems.insert("invalid performance clock or present value");
        }
        if self.perf.clock_reset || self.perf.windows(2).any(|w| {
            ms(w[1].t) <= ms(w[0].t) || ms(w[1].t - w[1].span) != ms(w[0].t)
        }) {
            problems.insert("performance clock discontinuity");
        }
        let frames: Vec<_> = self.window.iter().map(|&i| {
            let frame = &self.frames[i];
            // host.rs emits a frame line on the first tick after 5 s.
            if ms(frame.t) - ms(self.frames[i-1].t) > FRAME_EVIDENCE_GAP_MS {
                problems.insert("gap in frame lines");
            }
            if !frame.dropped_recorded || frame.dropped != 0.0 {
                problems.insert("missing drop count or dropped work");
            }
            Json::from(vec![Json::from((ms(self.frames[i-1].t) - origin) as f64),
                            Json::from((ms(frame.t) - origin) as f64)])
        }).collect();

        // Complete evidence: the whole log read, from the host device (no
        // Present before it) to past the scored time and the driver's exit line.
        let scored_end = self.measured().0.iter().map(|&(_, b)| b).reduce(f64::max);
        if self.unreadable > 0 {
            problems.insert("incomplete log: unreadable bytes, malformed line or non-finite value");
        }
        if self.device_at.zip(self.play_start).is_none_or(|(device, play)| device >= play) {
            problems.insert("incomplete log: no host device line before the play clock");
        }
        if self.exit_code.is_none() || scored_end.zip(self.engine_through).zip(self.exit_at)
            .is_none_or(|((scored, last), exit)| last <= scored || exit < last) {
            problems.insert("incomplete log: no engine line after the scored time or no exit line");
        }
        if self.present_not_ok > 0 {
            problems.insert("Present did not plainly succeed (said in the log)");
        }
        let mut segments = Vec::new();
        let mut stalls = Vec::new();
        let mut previous_end = self.play_start.unwrap_or_default();
        let mut interior = Vec::new();
        let mut names = self.gate.segments.iter().filter(|g| g.end.is_some());
        for (id, (start, end)) in self.measured().0.into_iter().enumerate() {
            let name = names.next().map_or("gameplay", |g| g.name.as_str());
            let (a, b) = (ms(start), ms(end));
            // The marker to the microsecond, as the log has it.
            let marker_us = (start * 1e6).round() as i64;
            let duration_us = (end * 1e6).round() as i64 - marker_us;
            if start < previous_end || a >= b || self.play_end.is_none_or(|t| end > t) {
                problems.insert("invalid segment order or bounds");
            }
            previous_end = end;
            let mut cursor = None;
            let mut intervals = Vec::new();
            let mut scored_us = 0_i64;
            let mut total_us = 0_i64;
            let mut any = false;
            let rows = inside(&self.perf, &[(start, end)]);
            let count = rows.len();
            let mut has_interior = false;
            let mut interior_us = Vec::new();
            for (i, (row, keep)) in eligibility(rows, self.thresholds.min_draws).enumerate() {
                let (from, to) = (ms(row.t - row.span), ms(row.t));
                if cursor.is_some_and(|last| from != last) || to - from < crate::perf::MIN_ROW_MS {
                    problems.insert("gap or overlap");
                }
                // inside() takes a row by its end. One that began before the
                // marker, by any amount, would score time before the segment
                // as inside it: no tolerance (#119 review). Its start is the
                // previous row's unix_ms, a whole millisecond.
                if (((row.t - row.span) * 1e6).round() as i64) < marker_us {
                    problems.insert("scored row begins before its segment");
                }
                if row.dropped != Some(0.0) {
                    problems.insert("missing CSV drop count or dropped work");
                }
                if row.draws.is_none() || row.draws_before.is_none() {
                    problems.insert("missing current or previous draws");
                }
                let present_ms = row.presents.iter().sum::<f64>();
                if row.presents.is_empty() {
                    problems.insert("estimated frame times");
                } else if (present_ms - (to - from) as f64).abs() > 2.0 + 1e-6 {
                    // unix_ms has one millisecond of uncertainty at each edge.
                    problems.insert("incomplete present evidence");
                }
                let present_us = (present_ms * 1000.0).round() as i64;
                total_us += present_us;
                if keep { scored_us += present_us; }
                // The presenting thread stamps each row after cutting it.
                // Keep one guard on BOTH ends, before draw exclusions.
                if i > 0 && i + 1 < count {
                    interior.push(row);
                    has_interior |= keep;
                    // Keep exact per-frame times compact, in candidate order.
                    // Exclusions retain their positions. Neither guard is stored.
                    interior_us.push(if keep {
                        Json::from(row.presents.iter().map(|ms| ((ms * 1000.).round() as u32).to_string())
                            .collect::<Vec<_>>().join(" "))
                    } else { Json::Null });
                }
                any |= keep;
                intervals.push(Json::from(vec![
                    Json::from((from - a) as f64), Json::from((to - a) as f64), Json::Bool(keep),
                ]));
                cursor = Some(to);
            }
            if total_us > duration_us && !problems.contains("scored row begins before its segment") {
                problems.insert("present time exceeds segment duration");
            }
            if !has_interior { problems.insert("no kept interior row between segment guards"); }
            // The timer is independent of the markers. A partial trailing
            // period is normal. A whole missing second needs a crossing row.
            if !any || cursor.is_none_or(|last| b - last >= 1000 && !self.perf.iter().any(|r| {
                ms(r.t - r.span) == last && r.t > end
            })) {
                problems.insert("incomplete or empty segment");
            }
            // Even a row outside the end-time filter may straddle a
            // boundary. Preserve its full extent for diagnosis.
            let crossings: Vec<_> = self.perf.iter().filter_map(|row| {
                let (from, to) = (ms(row.t - row.span), ms(row.t));
                let span = to - from;
                if span > crate::perf::STALL_MS && row.t > start && row.t - row.span < end {
                    stalls.push(Json::from(format!("stall in segment {id} ({name}), row ending at unix_ms {to}, {span} ms")));
                }
                [start, end].iter().any(|&edge| row.t - row.span < edge && edge < row.t).then(|| {
                    if span > crate::perf::STALL_MS {
                        problems.insert("stall across segment boundary");
                    } else if span < crate::perf::MIN_ROW_MS {
                        problems.insert("gap at segment boundary");
                    }
                    Json::from(vec![Json::from((from - a) as f64), Json::from((to - a) as f64)])
                })
            }).collect();
            segments.push(Json::obj()
                .with("id", id).with("name", name)
                .with("origin_ms", (a - origin) as f64).with("duration_ms", (b - a) as f64)
                .with("scored_us", scored_us as f64)
                .with("interior_us", interior_us)
                .with("intervals", intervals).with("crossings", crossings));
        }
        let score = if problems.is_empty() {
            crate::board::board(&interior, self.thresholds.min_draws).map_or(Json::Null, |b| b.json())
        } else {
            Json::Null
        };
        let proof = Json::obj()
            .with("schema", "vicity-eligibility/2")
            .with("clock", self.play_source)
            .with("source", "unix_ms+presents_us")
            .with("confidence", if problems.is_empty() { "row" } else { "unverified" })
            .with("present_results", PRESENT_RESULTS_CHECKED)
            .with("play_start", self.play_start.map(precise_time))
            .with("stalls", stalls)
            .with("problems", problems.into_iter().map(Json::from).collect::<Vec<_>>())
            .with("frame_windows_ms", frames)
            .with("segments", segments);
        (proof, score)
    }

    fn board_json(&self) -> Json {
        if self.perf.is_empty() {
            return Json::Null;
        }
        let (_, what) = self.measured();
        let (proof, score) = self.eligibility_json();
        let segments = self.board_segments().into_iter().map(|(name, b)| b.json().with("name", name)).collect();
        Json::obj()
            .with("measured", what.as_str())
            .with("eligibility", proof)
            .with("min_draws", self.thresholds.min_draws)
            .with("interior", score)
            .with("figures", self.board_measured().map_or(Json::Null, |b| b.json()))
            .with("segments", Json::Arr(segments))
    }

    fn per_second_json(&self) -> Json {
        if self.perf.is_empty() {
            return Json::Null;
        }
        let segments = self.per_second_segments().into_iter().map(|(name, st)| st.json().with("name", name)).collect();
        Json::obj()
            .with("rows", self.perf.len() as u64)
            .with("gameplay", self.per_second_gameplay().map_or(Json::Null, |st| st.json()))
            .with("segments", Json::Arr(segments))
    }

    fn stats(&self, f: impl Fn(&Frame) -> f64) -> Stats {
        let v = sorted(self.window.iter().map(|&i| f(&self.frames[i])));
        Stats {
            median: percentile(&v, 0.5),
            p5: percentile(&v, 0.05),
            p95: percentile(&v, 0.95),
            max: v.last().copied(),
        }
    }

    fn share_under(&self, fps: f64) -> Option<f64> {
        (!self.window.is_empty())
            .then(|| self.window.iter().filter(|&&i| self.frames[i].fps < fps).count() as f64 / self.window.len() as f64)
    }

    fn pacing(&self) -> Pacing {
        Pacing::of(self.pace.iter())
    }

    fn segment_stats(&self, seg: &Segment) -> Option<SegmentStats> {
        let (a, b) = (seg.start, seg.end?);
        let inside: Vec<&Frame> = self.frames.iter().filter(|f| f.t >= a + 1.0 && f.t <= b).collect();
        let of = |f: fn(&Frame) -> f64| sorted(inside.iter().map(|x| f(x)));
        let fps = of(|f| f.fps);
        Some(SegmentStats {
            seconds: b - a,
            windows: inside.len(),
            fps_median: percentile(&fps, 0.5),
            fps_p5: percentile(&fps, 0.05),
            fps_min: fps.first().copied(),
            ms_median: percentile(&of(|f| f.ms), 0.5),
            draws_median: percentile(&of(|f| f.draws), 0.5),
            pacing: Pacing::of(self.all_pace.iter().filter(|x| x.t >= a + 4.5 && x.t <= b)),
        })
    }

    /// The frame cap the gate recorded for the run (`VICITY_FRAME_RATE`),
    /// else the one the log mentions.
    pub fn frame_cap_setting(&self) -> Option<String> {
        let (v, whose) = match self.gate.settings.get(FRAME_CAP_SETTING) {
            Some(v) => (v, "recorded by the gate"),
            None => (self.mentioned.get(FRAME_CAP_SETTING)?, "mentioned in the log"),
        };
        Some(match v.trim().parse::<f64>() {
            Ok(fps) if fps <= 0.0 => format!("uncapped ({FRAME_CAP_SETTING}={v}, {whose})"),
            Ok(fps) => format!("{fps:.0} fps ({FRAME_CAP_SETTING}={v}, {whose})"),
            Err(_) => format!("{FRAME_CAP_SETTING}={v} ({whose})"),
        })
    }

    #[cfg(test)]
    fn fps_median(&self) -> Option<f64> {
        self.stats(|f| f.fps).median
    }

    pub fn to_json(&self) -> Json {
        let th = &self.thresholds;
        let fps = self.stats(|f| f.fps);
        let ms = self.stats(|f| f.ms);
        let prep = self.stats(|f| f.prep);
        let gpu = self.stats(|f| f.gpu);
        let e = &self.events;
        let map = |m: &BTreeMap<String, u64>| Json::Obj(m.iter().map(|(k, v)| (k.clone(), Json::from(*v))).collect());
        let smap = |m: &BTreeMap<String, String>| Json::Obj(m.iter().map(|(k, v)| (k.clone(), Json::from(v.as_str()))).collect());
        let g = &self.gate;
        Json::obj()
            .with("schema", SCHEMA)
            .with("log", self.log.as_str())
            .with("verdict", self.verdict.name())
            .with("reasons", self.reasons.iter().map(|r| Json::from(r.as_str())).collect::<Vec<_>>())
            .with("notes", self.notes.iter().map(|r| Json::from(r.as_str())).collect::<Vec<_>>())
            .with(
                "thresholds",
                Json::obj()
                    .with("min_play_s", th.min_play_s)
                    .with("min_p5_fps", th.min_p5_fps)
                    .with("skip_s", th.skip_s)
                    .with("max_gap_s", th.max_gap_s)
                    .with("min_draws", th.min_draws)
                    .with("require_gate_stop", th.require_gate_stop)
                    .with("fail_on_memory_stop", th.fail_on_memory_stop)
                    .with("fail_on_unconfirmed_world", th.fail_on_unconfirmed_world)
                    .with("under_30_fps", UNDER_30_FPS)
                    .with("under_25_fps", UNDER_25_FPS),
            )
            .with("start", self.start.map(format_time))
            .with("end", self.end.map(format_time))
            .with("duration_s", self.start.zip(self.end).map(|(a, b)| b - a))
            .with(
                "gameplay",
                Json::obj()
                    .with("source", self.play_source)
                    .with("start", self.play_start.map(precise_time))
                    .with("end", self.play_end.map(precise_time))
                    .with("seconds", self.play_s)
                    .with("windows", self.window.len())
                    .with("measurement_end_by_gate", g.measure_end.map(format_time)),
            )
            .with(
                "fps",
                Json::obj()
                    .with("median", fps.median)
                    .with("p5", fps.p5)
                    .with("p95", fps.p95)
                    .with("share_under_30", self.share_under(UNDER_30_FPS))
                    .with("share_under_25", self.share_under(UNDER_25_FPS)),
            )
            .with("frame_ms", Json::obj().with("median", ms.median).with("p95", ms.p95).with("max", ms.max))
            .with("preparing_ms", Json::obj().with("median", prep.median).with("max", prep.max))
            .with("gpu_ms", Json::obj().with("median", gpu.median).with("max", gpu.max))
            .with("pacing", self.pacing().to_json().with("lines_in_log", self.pace_lines))
            .with(
                "segments",
                g.segments
                    .iter()
                    .map(|seg| {
                        let st = self.segment_stats(seg);
                        let world = seg.world_confirmed.map(|c| if c { "confirmed" } else { "not confirmed" });
                        let j = Json::obj()
                            .with("name", seg.name.as_str())
                            .with("start", precise_time(seg.start))
                            .with("end", seg.end.map(precise_time))
                            .with("world_step", world);
                        match st {
                            None => j,
                            Some(st) => j
                                .with("seconds", st.seconds)
                                .with("windows", st.windows)
                                .with("fps", Json::obj().with("median", st.fps_median).with("p5", st.fps_p5).with("min", st.fps_min))
                                .with("frame_ms_median", st.ms_median)
                                .with("draws_median", st.draws_median)
                                .with("pacing", st.pacing.to_json()),
                        }
                    })
                    .collect::<Vec<_>>(),
            )
            .with(
                "frame_gap",
                Json::obj()
                    .with("longest_in_gameplay_s", self.gap_play_s)
                    .with("at", self.gap_play_at.map(format_time))
                    .with("longest_in_run_s", self.gap_run_s),
            )
            .with(
                "memory",
                Json::obj()
                    .with("vram_budget_min_mb", self.vram_budget_min)
                    .with("vram_in_use_max_mb", self.vram_in_use_max)
                    .with("process_private_max_mb", self.process_mb_max)
                    .with("commit_left_min_mb", self.commit_left_min)
                    .with("gate_commit_left_min_mb", g.commit_left_min_mb)
                    .with("gate_commit_left_min_at_run_s", g.commit_left_min_at_s),
            )
            .with("warns_by_module", map(&self.warns))
            .with("errors_by_module", map(&self.errors))
            .with("messages_left_out", self.messages_left_out)
            .with("per_second", self.per_second_json())
            .with("board", self.board_json())
            .with("person_input", self.gate.person_input.as_deref())
            .with(
                "messages",
                Json::Arr(
                    self.messages
                        .iter()
                        .map(|m| {
                            Json::obj()
                                .with("level", m.level)
                                .with("module", m.target.as_str())
                                .with("first", format_time(m.first))
                                .with("count", m.count)
                                .with("text", m.text.as_str())
                        })
                        .collect(),
                ),
            )
            .with(
                "events",
                Json::obj()
                    .with("device_loss", e.device_loss)
                    .with("panic", e.panic)
                    .with("crash", e.crash)
                    .with("out_of_memory", e.out_of_memory)
                    .with("stall_lines", e.hang_dump)
                    .with("no_host_device", e.no_host_device),
            )
            .with(
                "stall",
                self.stalled.as_ref().map(|(t, what)| {
                    Json::obj().with("at", format_time(*t)).with("line", what.as_str()).with("gate_stall_stop", g.stall_stop.as_deref())
                }),
            )
            .with("no_host_device", self.no_device.as_deref().or(g.no_device_stop.as_deref()))
            .with(
                "adapter",
                Json::obj().with("name", self.adapter.name.as_deref()).with("vram_mb", self.adapter.vram_mb),
            )
            .with(
                "exit",
                Json::obj()
                    .with("code", self.exit_code.map(|c| format!("{c:#010X}").replace("0X", "0x")))
                    .with("meaning", self.exit_code.map(exit_meaning))
                    .with("end_began_with", self.end_how.as_deref())
                    .with("requested_by_gate", self.requested_by_gate)
                    .with("stop", g.stop_how.as_deref())
                    .with("memory_stop", g.memory_stop.as_deref())
                    .with("stall_stop", g.stall_stop.as_deref())
                    .with("no_device_stop", g.no_device_stop.as_deref())
                    .with("device_loss_stop", g.device_loss_stop.as_deref())
                    .with("killed", g.killed.as_deref())
                    .with("ended_by_itself", g.ended_by_itself.as_deref()),
            )
            .with(
                "identity",
                Json::obj()
                    .with("label", g.label.as_deref())
                    .with("scenario", g.scenario.as_deref())
                    .with("nominal_seconds", g.seconds)
                    .with("build", if g.build.is_empty() { Json::Null } else { smap(&g.build) })
                    .with("frame_cap_setting", self.frame_cap_setting().as_deref()),
            )
            .with("settings", if g.settings.is_empty() { Json::Null } else { smap(&g.settings) })
            .with("settings_mentioned_in_log", smap(&self.mentioned))
            .with("input", self.input.iter().map(|l| Json::from(l.as_str())).collect::<Vec<_>>())
            .with("screenshots", g.screenshots.iter().map(|l| Json::from(l.as_str())).collect::<Vec<_>>())
    }

    /// The summary for people.
    pub fn text(&self) -> String {
        use std::fmt::Write as _;
        let mut o = String::new();
        let f1 = |v: Option<f64>| v.map_or("-".into(), |v| format!("{v:.1}"));
        let f0 = |v: Option<f64>| v.map_or("-".into(), |v| format!("{v:.0}"));
        let pct = |v: Option<f64>| v.map_or("-".into(), |v| format!("{:.0}%", v * 100.0));
        let _ = writeln!(o, "{}  {}", self.verdict.name(), self.log);
        for r in &self.reasons {
            let _ = writeln!(o, "  reason: {r}");
        }
        for n in &self.notes {
            let _ = writeln!(o, "  note:   {n}");
        }
        let dur = self.start.zip(self.end).map(|(a, b)| b - a);
        let _ = writeln!(o, "duration     {} s ({} to {})", f0(dur), self.start.map_or("-".into(), format_time), self.end.map_or("-".into(), format_time));
        let _ = writeln!(
            o,
            "gameplay     {:.0} s from {} (by {}), {} windows after a skip of {} s",
            self.play_s,
            self.play_start.map_or("-".into(), format_time),
            self.play_source,
            self.window.len(),
            self.thresholds.skip_s
        );
        let fps = self.stats(|f| f.fps);
        let _ = writeln!(
            o,
            "fps          median {}  p5 {}  p95 {}  windows under 30 {}  under 25 {}",
            f1(fps.median),
            f1(fps.p5),
            f1(fps.p95),
            pct(self.share_under(UNDER_30_FPS)),
            pct(self.share_under(UNDER_25_FPS))
        );
        if let Some(target) = self.thresholds.min_p5_fps {
            let _ = writeln!(o, "fps target   gameplay window p5 at least {target} fps");
        }
        let (ms, prep, gpu) = (self.stats(|f| f.ms), self.stats(|f| f.prep), self.stats(|f| f.gpu));
        let _ = writeln!(o, "frame ms     median {}  p95 {}  max {}", f1(ms.median), f1(ms.p95), f1(ms.max));
        let _ = writeln!(o, "preparing ms median {}  max {}   GPU ms median {}  max {}", f1(prep.median), f1(prep.max), f1(gpu.median), f1(gpu.max));
        let pc = self.pacing();
        if pc.lines > 0 {
            let _ = writeln!(
                o,
                "pacing       every frame, {} lines of 5 s in gameplay ({:.0} frames): median {} ms; 99th percentile median {} ms \
                 (1% low {} fps), worst {} ms; longest frame {} ms; lines whose longest was over 33.3/50/100 ms {}/{}/{}",
                pc.lines,
                pc.frames,
                f1(pc.median),
                f1(pc.p99_median),
                f1(pc.low_1pct_fps()),
                f1(pc.p99_worst),
                f1(pc.longest),
                pc.lines_over[0],
                pc.lines_over[1],
                pc.lines_over[2]
            );
        } else {
            let _ = writeln!(o, "pacing       - ({} \"times between presents\" lines in the log, none in gameplay)", self.pace_lines);
        }
        for seg in &self.gate.segments {
            let world = match seg.world_confirmed {
                Some(true) => "; world step confirmed",
                Some(false) => "; WORLD STEP NOT CONFIRMED",
                None => "",
            };
            match self.segment_stats(seg) {
                Some(st) => {
                    let _ = writeln!(
                        o,
                        "segment      {}: {:.0} s, {} windows: fps median {} p5 {} min {}; frame ms median {}; 1% low {} fps, longest frame {} ms; draws median {}{world}",
                        seg.name,
                        st.seconds,
                        st.windows,
                        f1(st.fps_median),
                        f1(st.fps_p5),
                        f1(st.fps_min),
                        f1(st.ms_median),
                        f1(st.pacing.low_1pct_fps()),
                        f1(st.pacing.longest),
                        f0(st.draws_median)
                    );
                }
                None => {
                    let _ = writeln!(o, "segment      {}: never ended{world}", seg.name);
                }
            }
        }
        // By the second (the layer's performance log), when the report has it.
        if let Some(st) = self.per_second_gameplay() {
            let _ = writeln!(o, "per second   gameplay, {}", st.text());
        }
        for (name, st) in self.per_second_segments() {
            let _ = writeln!(o, "per second   {name}, {}", st.text());
        }
        // The leaderboards' figures (frames, not seconds), when the report has the performance log.
        if !self.perf.is_empty() {
            let min = self.thresholds.min_draws;
            match self.board_measured() {
                Some(b) => {
                    let _ = writeln!(o, "board        {}, {}", self.measured().1, b.text(min));
                }
                None => {
                    let _ = writeln!(o, "board        {}: no frames of the performance log in it", self.measured().1);
                }
            }
            if self.gate.segments.len() > 1 {
                for (name, b) in self.board_segments() {
                    let _ = writeln!(o, "board        {name}, {}", b.text(min));
                }
            }
        }
        let _ = writeln!(
            o,
            "frame gap    longest {:.1} s in gameplay (from {}), {:.1} s in the run",
            self.gap_play_s,
            self.gap_play_at.map_or("-".into(), format_time),
            self.gap_run_s
        );
        let _ = writeln!(
            o,
            "memory       process private max {} MB; card over its budget: in use max {} MB, budget min {} MB (- when it never was); lowest left to commit {} MB{}",
            f0(self.process_mb_max),
            f0(self.vram_in_use_max),
            f0(self.vram_budget_min),
            f0(self.commit_left_min),
            match (self.gate.commit_left_min_mb, self.gate.commit_left_min_at_s) {
                (Some(mb), Some(at)) => format!(" (the gate's sampling: {mb:.0} MB at {at:.1} s into the run)"),
                _ => String::new(),
            }
        );
        let e = &self.events;
        let _ = writeln!(
            o,
            "events       device loss {}, panic {}, crash {}, out of memory {}, stall lines {}, no host device {}",
            e.device_loss, e.panic, e.crash, e.out_of_memory, e.hang_dump, e.no_host_device
        );
        let a = &self.adapter;
        let _ = writeln!(
            o,
            "adapter      {}{}",
            a.name.as_deref().map_or("not in the log".to_owned(), |n| format!("\"{n}\"")),
            a.vram_mb.map_or(String::new(), |mb| format!(" ({mb:.0} MB)"))
        );
        let list = |m: &BTreeMap<String, u64>| {
            let mut v: Vec<_> = m.iter().collect();
            v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            v.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
        };
        let _ = writeln!(o, "WARN         {}", if self.warns.is_empty() { "none".into() } else { list(&self.warns) });
        if !self.errors.is_empty() {
            let _ = writeln!(o, "ERROR        {}", list(&self.errors));
        }
        // What they say: every ERROR, then the WARNs, the most frequent first.
        let mut shown: Vec<&Message> = self.messages.iter().collect();
        shown.sort_by_key(|m| (m.level != "ERROR", std::cmp::Reverse(m.count)));
        for m in shown.iter().take(12) {
            let _ = writeln!(o, "  {:<5} x{:<4} {} {}: {}", m.level, m.count, format_time(m.first), m.target, m.text);
        }
        if shown.len() > 12 {
            let _ = writeln!(o, "  ... and {} more kinds (summary.json: messages)", shown.len() - 12);
        }
        if self.messages_left_out > 0 {
            let _ = writeln!(o, "  ... and {} lines of kinds not kept (over {MESSAGES} kinds of a level; the log has them)", self.messages_left_out);
        }
        let code = self.exit_code.map_or("not recorded".into(), |c| format!("{c:#010X} ({})", exit_meaning(c)).replacen("0X", "0x", 1));
        let _ = writeln!(
            o,
            "exit         {code}; the end began with: {}; requested by the gate: {}",
            self.end_how.as_deref().unwrap_or("-"),
            if self.requested_by_gate { "yes" } else { "no" }
        );
        let g = &self.gate;
        if let Some(k) = &g.killed {
            let _ = writeln!(o, "             killed: {k}");
        }
        let build = if g.build.is_empty() {
            "not recorded (no gate.ps1 lines: not a gate run, or the gate never got to the end of it)".to_owned()
        } else {
            g.build.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
        };
        let _ = writeln!(o, "build        {build}");
        let _ = writeln!(o, "frame cap    {}", self.frame_cap_setting().unwrap_or_else(|| "not recorded".into()));
        let _ = writeln!(
            o,
            "settings     {} recorded by the gate; {} VICITY_ names with a value mentioned in the log",
            g.settings.len(),
            self.mentioned.len()
        );
        for l in &self.input {
            let _ = writeln!(o, "input        {l}");
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_line_reads_back() {
        let t = parse_time("2026-12-11T13:05:07.250001Z").unwrap();
        let l = own_line(t, "segment spin starts");
        assert_eq!(l, "2026-12-11T13:05:07.250001Z  INFO gate.ps1: segment spin starts");
        let p = split(&l).unwrap();
        assert_eq!((p.target, p.msg), ("gate.ps1", "segment spin starts"));
        assert!((p.t - t).abs() < 1e-5);
    }

    #[test]
    fn a_live_frame() {
        let l = "2026-12-11T13:05:07.250001Z  INFO vicity_gpu::host: 57.3 fps, 17.5 ms/frame (1.3 ms preparing: copies 0.0 ms \
                 0.3 MB; 9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), 9654 draws/frame; dropped per frame: 120 without a \
                 host pipeline (3 being made), 0 indirect executions";
        let f = live_frame(l).unwrap();
        assert_eq!((f.net_draws, f.making), (9534.0, 3.0));
        assert!(live_frame("2026-12-11T13:05:07.25Z  INFO vicity_gpu::stall: no frame begun for 20 s (frame 5)").is_none());
        assert!(live_frame("garbage").is_none());
    }

    const T0: f64 = 1_893_456_000.0;

    /// A synthetic time: seconds after 2030-01-01T00:00:00Z.
    fn ts(t: f64) -> String {
        format_time(T0 + t)
    }

    #[test]
    fn a_log_from_before_the_rename_reads_the_same() {
        let new = {
            let mut log = gate(0.0, "build vicity_sha256=abc123");
            log += &line(1.0, "INFO", "vicity_gpu::host", "57.3 fps, 17.5 ms/frame (1.0 ms preparing), 2.0 ms on the GPU, 9654 draws/frame");
            log += &line(2.0, "ERROR", "vicity_gpu::host", "vicity: host GPU failure VICITY_RT=off");
            log += &gate(3.0, "vicity-engine.exe exited with 0x00000000 (ended normally)");
            log
        };
        let old = new.replace("vicity_", "jaxe_").replace("vicity: ", "jaxe: ").replace("vicity-engine.exe", "jaxe.exe").replace("VICITY_", "JAXE_");
        assert_ne!(old, new);
        let (a, b) = (summarise("new.log", &new, &Thresholds::default()), summarise("old.log", &old, &Thresholds::default()));
        assert_eq!(a.exit_code, Some(0));
        assert_eq!(a.exit_code, b.exit_code);
        assert_eq!(a.mentioned, b.mentioned);
        assert_eq!(a.errors, b.errors);
        assert_eq!(a.reasons, b.reasons);
    }

    fn line(t: f64, level: &str, target: &str, msg: &str) -> String {
        format!("{}  {level} {target}: {msg}\n", ts(t))
    }

    fn gate(t: f64, msg: &str) -> String {
        line(t, "INFO", "gate.ps1", msg)
    }

    /// The runtime's frame line (vicity-gpu host.rs), our own numbers.
    fn frame_line(t: f64, fps: f64, draws: u32) -> String {
        frame_line_dropping(t, fps, draws, 0)
    }

    fn frame_line_dropping(t: f64, fps: f64, draws: u32, dropped: u32) -> String {
        line(
            t,
            "INFO",
            "vicity_gpu::host",
            &format!(
                "{fps:.1} fps, {:.1} ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; 9.5 ms on the GPU; 0.0 ms copying back 0.0 MB), {draws} draws/frame; dropped per frame: {dropped} without a host pipeline (7 being made), 0 indirect executions",
                1000.0 / fps
            ),
        )
    }

    /// The runtime's "times between presents" line, our own numbers.
    fn pace_line(t: f64, median: f64, p99: f64, longest: f64) -> String {
        line(
            t,
            "INFO",
            "vicity_gpu::host",
            &format!(
                "times between presents over 150 frames: shortest 14.6 ms, median {median:.1}, 95th percentile 17.2, 99th {p99:.1}, longest {longest:.1}; change from one to the next: median 0.4 ms, 95th percentile 1.2, largest 3.2"
            ),
        )
    }

    /// A gate run: boot, `play_from` s of menus, then gameplay at `fps`
    /// until the gate's stop at `stop`; ends cleanly.
    fn gate_run(play_from: f64, stop: f64, fps: f64) -> String {
        let mut log = String::new();
        let mut t = 2.0;
        while t < stop {
            let draws = if t < play_from { 12 } else { 3000 };
            log += &frame_line(t, if t < play_from { 60.0 } else { fps }, draws);
            if t as u64 % 10 == 2 {
                log += &line(t + 0.1, "INFO", "vicity_gpu::shadow", "memory: process 9105 MB private and resident; host copies of title memory 6340 alive 1144 MB");
            }
            t += 5.0;
        }
        log += &line(stop + 0.7, "INFO", "vicity_hle::modules::lifecycle", "title: suspending (window closed) routines=2");
        log += &line(stop + 1.7, "INFO", "vicity_hle::modules::lifecycle", "title: ending (did not finish suspending in time)");
        log += &gate(stop + 2.0, "vicity-engine.exe exited with 0x00000000 (ended normally)");
        log += &gate(0.0, "run label=test seconds=420 scenario=spin");
        log += &gate(0.0, "build vicity_sha256=abc123");
        log += &gate(0.0, "setting VICITY_UPSCALER=fsr");
        log += &gate(0.0, "setting VICITY_INPUT_LIVE=C:\\out\\live.txt");
        log += &gate(stop, "stop requested (the window's close) at 420 s");
        log += &gate(stop + 2.0, "commit left lowest 3500 MB at 100.0 s into the run");
        log
    }

    #[test]
    fn times_go_both_ways() {
        let t = parse_time("2026-12-02T05:22:00.546245Z").unwrap();
        assert_eq!(format_time(t), "2026-12-02T05:22:00.546Z");
        assert_eq!(parse_time("2030-01-01T00:00:00Z"), Some(T0));
        assert_eq!(parse_time("2024-02-29T12:00:00.5Z").map(format_time).as_deref(), Some("2024-02-29T12:00:00.500Z"));
        assert!(parse_time("2026-12-02 05:22:00Z").is_none());
    }

    #[test]
    fn colour_codes_go() {
        let coloured = "\u{1b}[2m2030-01-01T00:00:01.000000Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mvicity_gpu::host\u{1b}[0m\u{1b}[2m:\u{1b}[0m hi";
        let plain = strip_ansi(coloured);
        let p = split(&plain).unwrap();
        assert_eq!((p.level, p.target, p.msg), ("INFO", "vicity_gpu::host", "hi"));
    }

    #[test]
    fn the_runtimes_own_lines_read() {
        // Copied from a run's log (2026-12-09), not made here.
        let l = "2026-12-09T11:03:20.490278Z  INFO vicity_gpu::host: 39.5 fps, 25.3 ms/frame (1.3 ms preparing: copies 0.0 ms 0.3 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 9654 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions";
        let p = split(l).unwrap();
        let f = frame(p.t, p.msg, false).unwrap();
        assert_eq!((f.fps, f.ms, f.prep, f.gpu, f.draws, f.dropped), (39.5, 25.3, 1.3, 0.0, 9654.0, 0.0));
        let l = "2026-12-09T11:00:52.721992Z  INFO vicity_gpu::host: times between presents over 218 frames: shortest 0.6 ms, median 16.7, 95th percentile 17.5, 99th 54.6, longest 1269.0; change from one to the next: median 0.5 ms, 95th percentile 4.4, largest 1252.6";
        let p = split(l).unwrap();
        assert!(frame(p.t, p.msg, false).is_none());
        let x = pace(p.t, p.msg).unwrap();
        assert_eq!((x.frames, x.median, x.p99, x.longest), (218.0, 16.7, 54.6, 1269.0));
        let mut log = gate_run(60.0, 420.0, 40.0);
        log += "2026-12-09T21:29:12.837563Z  INFO vicity_gpu::host: host device: selected high-performance adapter adapter=AMD Radeon RX 9070 XT vendor=0x1002 vram_mb=16191\n";
        log += &line(100.0, "INFO", "vicity_gpu::host", "card memory: over the budget, 3 empty pool heaps given back (192 MB); used 15800 / budget 15200 MB");
        let s = summarise("x.log", &log, &Thresholds { require_gate_stop: false, ..Thresholds::default() });
        assert_eq!(s.adapter.name.as_deref(), Some("AMD Radeon RX 9070 XT"));
        assert_eq!(s.adapter.vram_mb, Some(16191.0));
        assert_eq!((s.vram_in_use_max, s.vram_budget_min, s.process_mb_max), (Some(15800.0), Some(15200.0), Some(9105.0)));
        assert!(s.text().contains("adapter      \"AMD Radeon RX 9070 XT\" (16191 MB)"), "{}", s.text());
    }

    #[test]
    fn a_rejected_measurement_keeps_its_statistics_but_cannot_pass() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        log += &gate(0.0, "setting gate.verify_render=native1080");
        let good = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(good.verdict, Verdict::Pass);
        log += &gate(421.0, "setting gate.measurement_error=CPU outside the game exceeded 10% for 3 s in coast");
        let bad = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(bad.verdict, Verdict::Fail);
        assert_eq!(bad.window, good.window);
        assert!(bad.reasons.iter().any(|r| r.contains("CPU outside the game exceeded 10%")));
    }

    #[test]
    fn optional_fps_target_uses_only_measured_gameplay() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        // Six slow gameplay windows lower p5 while leaving the median at 40.
        for t in (62..92).step_by(5) {
            log = log.replace(&frame_line(t as f64, 40.0, 3000), &frame_line(t as f64, 25.0, 3000));
        }
        let judge = |target, skip_s| {
            let thresholds = Thresholds { min_p5_fps: Some(target), skip_s, ..Thresholds::default() };
            summarise("x.log", &log, &thresholds)
        };
        assert_eq!(judge(25.0, 0.0).verdict, Verdict::Pass);
        assert_eq!(judge(30.0, 0.0).verdict, Verdict::Fail);
        assert_eq!(judge(40.0, 40.0).verdict, Verdict::Pass);
        let empty = judge(1.0, 420.0);
        assert_eq!(empty.verdict.exit_code(), 2);
        assert!(empty.reasons.iter().any(|r| r.contains("missing or invalid gameplay FPS samples")));
        assert_eq!(judge(40.0, 40.0).to_json().at(&["thresholds", "min_p5_fps"]).and_then(Json::num), Some(40.0));
    }

    #[test]
    fn a_run_ended_at_the_boot_timeout_fails() {
        let log = gate_run(60.0, 420.0, 40.0);
        assert_eq!(summarise("x.log", &log, &Thresholds::default()).verdict, Verdict::Pass);
        let timeout = log.replace("stop requested (the window's close) at 420 s", "stop requested (the window's close) at 420 s: boot timeout: no world 400 s after the game's start");
        assert_ne!(timeout, log);
        let s = summarise("x.log", &timeout, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons.iter().any(|r| r.contains("boot timeout ended the run")), "{:?}", s.reasons);
    }

    #[test]
    fn warnings_alike_are_told_once_with_their_count() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        log += &line(70.0, "WARN", "vicity_gpu::list", "indirect execution: dropped (said once per signature) stride=12 address=Some(\"0xd49401c20\")");
        log += &line(71.0, "WARN", "vicity_gpu::list", "indirect execution: dropped (said once per signature) stride=20 address=Some(\"0xa54e828\")");
        log += &line(72.0, "ERROR", "vicity_gpu::regions", "title memory read inside a buffer the GPU owns at=0xd6816e680");
        let s = summarise("x.log", &log, &Thresholds::default());
        let m: Vec<_> = s.messages.iter().map(|m| (m.level, m.count)).collect();
        assert_eq!(m, [("WARN", 2), ("ERROR", 1)]);
        assert!(s.messages[0].text.contains("stride=12"));
        assert!(s.text().contains("ERROR x1"));
    }

    #[test]
    fn warnings_never_crowd_an_error_out_and_addresses_do_not_part_lines() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        for i in 0..70 {
            log += &line(70.0, "WARN", "vicity_gpu::list", &format!("kind {} of warning", ["a", "b", "c", "d", "e", "f", "g"][i % 7].repeat(i / 7 + 1)));
        }
        log += &line(72.0, "ERROR", "vicity_gpu::regions", "freed block 0xabc0 twice");
        log += &line(73.0, "ERROR", "vicity_gpu::regions", "freed block 0xdef0 twice");
        let s = summarise("x.log", &log, &Thresholds::default());
        let errors: Vec<_> = s.messages.iter().filter(|m| m.level == "ERROR").map(|m| m.count).collect();
        assert_eq!(errors, [2]);
        assert_eq!(s.messages.iter().filter(|m| m.level == "WARN").count(), 64);
        assert_eq!(s.messages_left_out, 6);
        assert!(s.text().contains("6 lines of kinds not kept"));
    }

    #[test]
    fn the_performance_logs_rows_are_told_by_segment() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        log += &gate(60.0, "play clock starts at 60 s");
        log += &gate(100.0, "segment downtown starts");
        log += &gate(160.0, "segment downtown ends");
        log += &gate(400.0, "person input: 12 steps by a person on the pad, 3 of them inside segments");
        let mut s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.to_json().get("per_second"), Some(&Json::Null));
        let rows: String = (0..400).map(|i| format!("{},{},25,30,{}
", ((T0 + i as f64) * 1000.0) as u64, if i < 100 { 60 } else { 45 }, if i == 130 { 120 } else { 35 })).collect();
        s.perf = crate::perf::parse(&format!("unix_ms,fps,present_p50_ms,present_p99_ms,present_max_ms
{rows}")).unwrap();
        let segments = s.per_second_segments();
        assert_eq!(segments.len(), 1);
        assert_eq!((segments[0].0, segments[0].1.seconds, segments[0].1.fps_median, segments[0].1.over_100), ("downtown", 60, 45.0, 1));
        assert!(s.text().contains("per second   downtown, 60 s: fps median 45"), "{}", s.text());
        assert!(matches!(s.to_json().at(&["per_second", "segments"]), Some(Json::Arr(a)) if a.len() == 1));
        assert!(s.notes.iter().any(|n| n.contains("a person used the pad during the run: 12 steps")));
    }

    #[test]
    fn the_leaderboard_figures_measure_the_segments_only() {
        let mut log = gate_run(60.0, 420.0, 40.0);
        log += &gate(60.0, "play clock starts at 60 s");
        log += &gate(100.0, "segment coast starts");
        log += &gate(160.0, "segment coast ends");
        log += &gate(175.0, "world step confirmed: night time 23:00");
        log += &gate(190.0, "segment night starts");
        log += &gate(250.0, "segment night ends");
        // Every second 50 frames of 20 ms; in the menus (to 60 s) a loading screen's 900 ms frame each
        // second, and between the segments (the world step, its settling) one of 300 ms.
        let rows: String = (0..400)
            .map(|i| {
                let long = match i {
                    0..60 => 900_000,
                    161..190 => 300_000,
                    _ => 20_000,
                };
                let us: Vec<String> = (0..50).map(|k| if k == 0 { long } else { 20_000 }).map(|u: u32| u.to_string()).collect();
                format!("{},50,20,20,{},{},{}
", ((T0 + i as f64) * 1000.0) as u64, f64::from(long) / 1000.0, if i < 60 { 12 } else { 3000 }, us.join(" "))
            })
            .collect();
        let mut s = summarise("x.log", &log, &Thresholds::default());
        s.perf = crate::perf::parse(&format!("unix_ms,fps,present_p50_ms,present_p99_ms,present_max_ms,draws,presents_us
{rows}")).unwrap();
        let b = s.board_measured().unwrap();
        // The rows written from a second after each segment's start to its end: 60 + 60 of 50 frames of 20 ms.
        assert!(b.per_frame);
        assert_eq!((b.rows, b.frames, b.longest_ms, b.over_50), (120, 120 * 50, 20.0, 0), "{b:?}");
        assert_eq!((b.fps_average, b.low_1pct, b.low_01pct), (50.0, 50.0, 50.0));
        assert!((b.ms_per_1000_draws.unwrap() - 20.0 / 3.0).abs() < 1e-9);
        let segs = s.board_segments();
        assert_eq!(segs.iter().map(|(n, b)| (*n, b.rows)).collect::<Vec<_>>(), [("coast", 60), ("night", 60)]);
        let text = s.text();
        assert!(text.contains("board        segments coast, night, 120 s, 6000 frames (per frame): fps average 50.0"), "{text}");
        assert!(text.contains("board        night, 60 s"), "{text}");
        let j = Json::parse(&s.to_json().pretty()).unwrap();
        assert_eq!(j.at(&["board", "figures", "fps", "low_1pct"]).and_then(Json::num), Some(50.0));
        assert_eq!(j.at(&["board", "measured"]).and_then(Json::str), Some("segments coast, night"));
        assert_eq!(j.at(&["thresholds", "min_draws"]).and_then(Json::num), Some(SUSTAINED_DRAWS));
        // A log of a run by hand: gameplay after the skip, the world step's long frames in it.
        s.gate.segments.clear();
        let th = Thresholds { skip_s: 10.0, ..Thresholds::default() };
        s.thresholds = th;
        let b = s.board_measured().unwrap();
        assert_eq!(b.longest_ms, 300.0);
        assert!(s.text().contains("board        gameplay, "), "{}", s.text());
        // Without the performance log, no figures and no line.
        s.perf.clear();
        assert_eq!(s.to_json().get("board"), Some(&Json::Null));
        assert!(!s.text().contains("board "));
    }

    #[test]
    fn an_exit_code_that_is_not_zero_fails() {
        let log = gate_run(60.0, 420.0, 40.0).replace("exited with 0x00000000", "exited with 0xC0000374");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons.iter().any(|r| r.contains("exited with 0xC0000374")), "{:?}", s.reasons);
    }

    #[test]
    fn invalid_fps_fails_the_floor_only_in_the_measured_window() {
        let clean = gate_run(60.0, 420.0, 40.0);
        let sample = frame_line(102.0, 40.0, 3000);
        for bad in ["oops", "NaN", "inf", "-1"] {
            let log = clean.replace(&sample, &sample.replace("40.0 fps", &format!("{bad} fps")));
            let baseline = summarise("x.log", &log, &Thresholds::default());
            assert_eq!(baseline.verdict.exit_code(), 0);
            let mut th = Thresholds { min_p5_fps: Some(40.0), ..Thresholds::default() };
            let failed = summarise("x.log", &log, &th);
            assert_eq!(failed.verdict.exit_code(), 2);
            assert!(failed.reasons.iter().any(|r| r.contains("missing or invalid gameplay FPS samples")));
            th.skip_s = 60.0;
            assert_eq!(summarise("x.log", &log, &th).verdict.exit_code(), 0);
        }
    }

    #[test]
    fn a_clean_gate_run_passes() {
        let s = summarise("x.log", &gate_run(60.0, 420.0, 29.8), &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Pass, "{}", s.text());
        assert_eq!(s.play_source, "draw count");
        // Gameplay from the window before the first high-draw line.
        assert!((s.play_s - (420.0 - 57.0)).abs() < 0.01, "{}", s.play_s);
        assert_eq!(s.fps_median(), Some(29.8));
        assert_eq!(s.share_under(UNDER_30_FPS), Some(0.0));
        assert_eq!(s.exit_code, Some(0));
        assert!(s.requested_by_gate);
        assert_eq!(s.end_how.as_deref(), Some("window closed"));
        assert_eq!(s.commit_left_min, Some(3500.0));
        assert_eq!(s.gate.scenario.as_deref(), Some("spin"));
        assert_eq!(s.gate.settings["VICITY_UPSCALER"], "fsr");
        let json = Json::parse(&s.to_json().pretty()).unwrap();
        assert_eq!(json.at(&["verdict"]).and_then(Json::str), Some("PASS"));
        assert_eq!(json.at(&["exit", "code"]).and_then(Json::str), Some("0x00000000"));
        assert_eq!(json.at(&["settings", "VICITY_UPSCALER"]).and_then(Json::str), Some("fsr"));
        assert_eq!(json.at(&["identity", "scenario"]).and_then(Json::str), Some("spin"));
    }

    #[test]
    fn the_gates_play_clock_wins_and_the_skip_skips() {
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &gate(100.0, "play clock starts at 100 s (2 frame lines in a row at 1000 draws or more)");
        // Slow at first, then steady.
        log += &frame_line(103.0, 10.0, 3000);
        let th = Thresholds { skip_s: 10.0, min_play_s: 200.0, ..Thresholds::default() };
        let s = summarise("x.log", &log, &th);
        assert_eq!(s.play_source, "gate play clock");
        assert!((s.play_s - 320.0).abs() < 0.01);
        assert_eq!(s.verdict, Verdict::Pass, "{}", s.text());
        assert!(s.window.iter().all(|&i| s.frames[i].t >= T0 + 110.0));
        assert_eq!(s.fps_median(), Some(29.8));
    }

    #[test]
    fn short_lost_gapped_and_unasked_runs_fail() {
        // Too short.
        let s = summarise("x.log", &gate_run(60.0, 200.0, 29.8), &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons[0].contains("in gameplay"), "{:?}", s.reasons);
        // Device lost: the runtime's own words (a run's log, 2026-12-09).
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += "vicity: host GPU failure: host GPU device removed after 5 submissions sent ahead of 106 lists; no breadcrumbs (0x887A0004); device removed: 0x887A0005\n";
        log += &gate(300.0, "device-loss stop: the host GPU device was removed at 300 s");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert_eq!(s.events.device_loss, 1, "one line, however many of the words it holds");
        assert!(s.reasons.iter().any(|r| r.contains("device was lost") && r.contains("device-loss stop")), "{:?}", s.reasons);
        // A panic in the gate's copy of the crash log, and a bare one.
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &gate(421.0, "crash log: thread 'x' panicked at src\\a.rs:1:2:");
        log += "vicity: panic on thread \"y\": boom\n";
        log += "vicity: unhandled exception 0xC0000005 at title+0x1234\n";
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!((s.events.panic, s.events.crash), (2, 1));
        assert_eq!(s.verdict, Verdict::Fail);
        // A hang: frames stop for 30 s.
        let log: String = gate_run(60.0, 420.0, 29.8)
            .lines()
            .filter(|l| !(l.contains(" fps, ") && (200..230).any(|t| l.contains(&ts(t as f64 + 2.0)[..19]))))
            .map(|l| format!("{l}\n"))
            .collect();
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!(s.gap_play_s > 30.0, "{}", s.gap_play_s);
        assert!(s.reasons.iter().any(|r| r.contains("without a frame line")), "{:?}", s.reasons);
        // Ended by itself first.
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &gate(380.0, "ended by itself at 380 s");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!(s.gate.stop_at.is_some() && !s.requested_by_gate);
        assert!(s.reasons.iter().any(|r| r.contains("ended by itself")), "{:?}", s.reasons);
        // Not a gate run at all (a launcher's log): fails unless told otherwise.
        let log: String = gate_run(60.0, 420.0, 29.8).lines().filter(|l| !l.contains("gate.ps1")).map(|l| format!("{l}\n")).collect();
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons.iter().any(|r| r.contains("not a gate run")), "{:?}", s.reasons);
        let s = summarise("x.log", &log, &Thresholds { require_gate_stop: false, ..Thresholds::default() });
        assert_eq!(s.verdict, Verdict::Pass, "{:?}", s.reasons);
        assert_eq!(s.end_how.as_deref(), Some("window closed"));
    }

    #[test]
    fn memory_stop_and_kill_are_recorded() {
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &gate(419.0, "memory stop: commit left under 638 MB (lowest 500 MB)");
        log += &gate(480.0, "killed after 30 s without exiting");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons.iter().any(|r| r.contains("memory stop")));
        assert!(s.notes.iter().any(|n| n.contains("killed")));
        let s = summarise("x.log", &log, &Thresholds { fail_on_memory_stop: false, ..Thresholds::default() });
        assert_eq!(s.verdict, Verdict::Pass, "{:?}", s.reasons);
    }

    #[test]
    fn unjudgeable_logs_are_errors() {
        let s = summarise("x.log", &line(1.0, "INFO", "vicity_loader::tls", "static TLS redirected"), &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Error);
        // Frames, menus only, and the log just stops.
        let log: String = (0..20).map(|i| frame_line(f64::from(i) * 5.0, 60.0, 10)).collect();
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Error, "{:?}", s.reasons);
        // Menus only but cleanly stopped by the gate: a FAIL (never played).
        let s = summarise("x.log", &gate_run(1000.0, 420.0, 60.0), &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons[0].contains("never started"));
        // No device: an ERROR with the runtime's reason.
        let mut log = line(0.5, "INFO", "vicity_loader::tls", "static TLS redirected");
        log += &line(0.7, "ERROR", "vicity_gpu::host", "host device: no D3D12 device; command lists will not run error=no adapter (0x887A0002)");
        log += &gate(1.0, "no-device stop: the layer made no host D3D12 device at 1 s");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Error);
        assert!(s.reasons[0].starts_with("no host D3D12 device: no adapter (0x887A0002)"), "{:?}", s.reasons);
        assert!(s.reasons[0].ends_with("the gate's no-device stop ended the run"), "{:?}", s.reasons);
        assert_eq!(s.events.no_host_device, 1);
    }

    #[test]
    fn dropped_work_is_not_gameplay() {
        // Menus to 60 s, then a minute of frames that run 1,920 draws and
        // drop 1,919 (pipelines being made), then the world from 120 s.
        let with = |dropped: u32| -> String {
            let mut log: String = gate_run(120.0, 480.0, 29.8)
                .lines()
                .filter(|l| !(l.contains(" fps, ") && split(l).is_some_and(|p| (60.0..120.0).contains(&(p.t - T0)))))
                .map(|l| format!("{l}\n"))
                .collect();
            for i in 0..12 {
                log += &frame_line_dropping(62.0 + 5.0 * f64::from(i), 25.0, 1920, dropped);
            }
            log
        };
        let s = summarise("x.log", &with(1919), &Thresholds::default());
        assert_eq!(s.play_source, "draw count");
        assert!((s.play_start.unwrap() - (T0 + 117.0)).abs() < 0.01, "{}", s.text());
        assert!(s.notes.iter().any(|n| n.contains("less those dropped")), "{:?}", s.notes);
        let p = split(frame_line_dropping(1.0, 30.0, 1920, 1919).trim_end()).map(|p| frame(p.t, p.msg, false).unwrap()).unwrap();
        assert_eq!((p.draws, p.dropped, p.net_draws()), (1920.0, 1919.0, 1.0));
        // The same draws with little dropped are gameplay.
        let s = summarise("x.log", &with(100), &Thresholds::default());
        assert!((s.play_start.unwrap() - (T0 + 57.0)).abs() < 0.01, "{}", s.text());
    }

    #[test]
    fn pacing_lines_count_in_gameplay_only() {
        let mut log = gate_run(60.0, 420.0, 29.8);
        // Before gameplay: ignored however bad.
        log += &pace_line(30.0, 90.0, 400.0, 900.0);
        log += &pace_line(100.0, 33.4, 40.0, 41.0);
        log += &pace_line(105.0, 33.6, 50.0, 120.0);
        log += &pace_line(110.0, 33.5, 36.0, 52.0);
        // After the measurement's end: the shutdown, ignored.
        log += &pace_line(424.0, 33.6, 2000.0, 3000.0);
        let s = summarise("x.log", &log, &Thresholds::default());
        let pc = s.pacing();
        assert_eq!(pc.lines, 3, "{}", s.text());
        assert_eq!((pc.median, pc.p99_worst, pc.p99_median, pc.longest), (Some(33.5), Some(50.0), Some(40.0), Some(120.0)));
        assert_eq!(pc.low_1pct_fps(), Some(25.0));
        assert_eq!(pc.lines_over, [3, 2, 1]);
        assert!(s.text().contains("(1% low 25.0 fps), worst 50.0 ms"), "{}", s.text());
        let json = Json::parse(&s.to_json().pretty()).unwrap();
        assert_eq!(json.at(&["pacing", "lines_longest_over_50_ms"]).and_then(Json::num), Some(2.0));
        assert_eq!(json.at(&["pacing", "lines_in_log"]).and_then(Json::num), Some(5.0));
        // A log without them says so.
        let s = summarise("x.log", &gate_run(60.0, 420.0, 29.8), &Thresholds::default());
        assert!(s.notes.iter().any(|n| n.contains("no \"times between presents\" lines")), "{:?}", s.notes);
    }

    #[test]
    fn segments_have_their_own_numbers() {
        // Gameplay from 60 s at 40 fps; the second segment runs at 20.
        let mut log = gate_run(60.0, 420.0, 40.0);
        for t in (202..300).step_by(5) {
            log = log.replace(&frame_line(t as f64, 40.0, 3000), &frame_line(t as f64, 20.0, 9000));
        }
        log += &gate(70.0, "play clock starts at 70 s");
        log += &gate(75.0, "world step confirmed: downtown teleport -1102 790 5.5, time 12:00");
        log += &gate(80.0, "segment downtown starts");
        log += &pace_line(100.0, 25.0, 30.0, 31.0);
        log += &gate(200.0, "segment downtown ends");
        log += &gate(200.0, "segment bridge starts");
        log += &gate(215.0, "world step not confirmed: bridge: no answer from the script in 15 s");
        log += &pace_line(250.0, 50.0, 80.0, 400.0);
        log += &gate(300.0, "segment bridge ends");
        log += &gate(300.0, "segment tail starts");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail, "{}", s.text());
        assert!(s.reasons.iter().any(|r| r.starts_with("segment bridge: its world step")), "{:?}", s.reasons);
        assert!(s.notes.iter().any(|n| n.contains("segment tail never ended")), "{:?}", s.notes);
        let stats: Vec<_> = s.gate.segments.iter().map(|g| s.segment_stats(g)).collect();
        let (a, b) = (stats[0].as_ref().unwrap(), stats[1].as_ref().unwrap());
        assert_eq!((a.seconds, a.fps_median, a.draws_median), (120.0, Some(40.0), Some(3000.0)));
        assert_eq!((b.seconds, b.fps_median, b.fps_min, b.draws_median), (100.0, Some(20.0), Some(20.0), Some(9000.0)));
        // A frame line is a sample of the second before it: 202 s is the bridge's first.
        assert_eq!(b.windows, 20);
        assert_eq!((a.pacing.lines, a.pacing.low_1pct_fps(), b.pacing.longest), (1, Some(1000.0 / 30.0), Some(400.0)));
        assert!(stats[2].is_none());
        let json = Json::parse(&s.to_json().pretty()).unwrap();
        let Some(Json::Arr(list)) = json.get("segments") else { panic!("no segments") };
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].at(&["world_step"]).and_then(Json::str), Some("confirmed"));
        assert_eq!(list[1].at(&["fps", "median"]).and_then(Json::num), Some(20.0));
        assert_eq!(list[2].get("fps"), None);
        assert!(s.text().contains("segment      bridge: 100 s, 20 windows: fps median 20.0"), "{}", s.text());
        // The unconfirmed step can be let through.
        let s = summarise("x.log", &log, &Thresholds { fail_on_unconfirmed_world: false, ..Thresholds::default() });
        assert_eq!(s.verdict, Verdict::Pass, "{:?}", s.reasons);
    }

    #[test]
    fn the_measurement_ends_before_the_close() {
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &gate(400.0, "measurement ends at 400 s: the scenario is done");
        log += &gate(403.0, "commit left lowest 412 MB at 399.5 s into the run (the system's, sampled every 0.5 s)");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!((s.play_end.unwrap() - (T0 + 400.0)).abs() < 0.01);
        assert!(s.frames.iter().enumerate().filter(|(i, _)| s.window.contains(i)).all(|(_, f)| f.t <= T0 + 400.0));
        assert_eq!((s.gate.commit_left_min_mb, s.gate.commit_left_min_at_s), (Some(412.0), Some(399.5)));
        assert_eq!(s.commit_left_min, Some(412.0));
        assert!(s.text().contains("412 MB at 399.5 s"), "{}", s.text());
    }

    #[test]
    fn the_frame_cap_is_read_from_the_settings() {
        let mut log = gate_run(60.0, 420.0, 29.8);
        assert_eq!(summarise("x.log", &log, &Thresholds::default()).frame_cap_setting(), None);
        log += &gate(0.0, "setting VICITY_FRAME_RATE=60");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.frame_cap_setting().as_deref(), Some("60 fps (VICITY_FRAME_RATE=60, recorded by the gate)"));
        log += &gate(0.0, "setting VICITY_FRAME_RATE=0");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!(s.frame_cap_setting().unwrap().starts_with("uncapped"));
    }

    /// The runtime's stall line (vicity-gpu stall.rs), then nothing: no exit,
    /// no gate lines.
    fn stalled_run() -> String {
        let mut log = line(0.5, "INFO", "vicity_loader::tls", "static TLS redirected");
        log += &line(21.5, "WARN", "vicity_gpu::stall", "no frame begun for 20 s (frame 6): 3 threads wait; guards free (last taken by 1)");
        log += &line(21.5, "WARN", "vicity_gpu::stall", "  stall: thread 12 (vicity-sub) waits for the journal");
        log += &line(34.2, "INFO", "vicity_hle::modules::net", "HTTP connection blocked destination=x:443");
        log
    }

    #[test]
    fn a_stalled_run_fails_and_says_where() {
        let s = summarise("x.log", &stalled_run(), &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail, "{}", s.text());
        assert_eq!(s.reasons.len(), 1, "{:?}", s.reasons);
        let r = &s.reasons[0];
        assert!(r.starts_with("the title stalled: \"no frame begun for 20 s (frame 6)\" at 2030-01-01T00:00:21.500Z"), "{r}");
        assert!(r.contains("the log ends 13 s later with no end recorded"), "{r}");
        let json = Json::parse(&s.to_json().pretty()).unwrap();
        assert_eq!(json.at(&["stall", "line"]).and_then(Json::str), Some("no frame begun for 20 s (frame 6)"));
        // Stopped by the gate's stall stop instead.
        let mut log = stalled_run();
        log += &gate(22.0, "run label=x seconds=420");
        log += &gate(22.0, "stall stop: the title stalled at 22 s: no frame begun for 20 s (frame 6)");
        log += &gate(22.0, "measurement ends at 22 s: stall stop");
        log += &gate(22.0, "stop requested (the window's close) at 22 s: stall stop");
        log += &gate(22.1, "killed: ViCity 1 had not ended 0 s after the close");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert_eq!(s.verdict, Verdict::Fail);
        assert!(s.reasons[0].contains("the gate's stall stop ended the run (the title stalled at 22 s"), "{:?}", s.reasons);
        // A stall the title came back from is a note and a gap, not a stall.
        let mut log = gate_run(60.0, 420.0, 29.8);
        log += &line(103.0, "WARN", "vicity_gpu::stall", "no frame begun for 20 s (frame 900): 1 thread waits");
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!(s.stalled.is_none() && !s.reasons.iter().any(|r| r.contains("stalled")), "{:?}", s.reasons);
        assert!(s.notes.iter().any(|n| n.contains("1 stall lines")), "{:?}", s.notes);
    }

    #[test]
    fn a_gate_run_is_not_called_no_gate_run() {
        // vicity-engine.exe ended by itself: the gate wrote that, and no stop.
        let log: String = gate_run(60.0, 420.0, 29.8).lines().filter(|l| !l.contains("stop requested")).map(|l| format!("{l}\n")).collect();
        let mut ended = log.clone();
        ended += &gate(421.0, "ended by itself at 421 s, before the gate's stop");
        let s = summarise("x.log", &ended, &Thresholds::default());
        assert!(s.reasons.iter().any(|r| r.starts_with("vicity-engine.exe ended by itself before the gate's stop")), "{:?}", s.reasons);
        assert!(!s.reasons.iter().any(|r| r.contains("not a gate run")), "{:?}", s.reasons);
        // The gate's lines without a stop line.
        let s = summarise("x.log", &log, &Thresholds::default());
        assert!(s.reasons.iter().any(|r| r.contains("the gate recorded the run but no stop")), "{:?}", s.reasons);
        assert!(!s.reasons.iter().any(|r| r.contains("not a gate run")), "{:?}", s.reasons);
    }

    #[test]
    fn only_the_whole_translator_note_is_accepted() {
        const H: &str = "RT-HOST 0123456789abcdef: ";
        for n in ["0", "3", "18446744073709551615"] {
            for mode in ["in place of the walks", "in place of the walks (with candidate bodies; counted)"] {
                assert!(rt_host_note(&format!("{H}{n} sites as host ray queries, {mode}")), "{n} {mode}");
            }
        }
        let good = format!("{H}3 sites as host ray queries, in place of the walks");
        let counted = format!("{H}3 sites as host ray queries, in place of the walks (with candidate bodies; counted)");
        // No cut of either is accepted, but the short mode cut from the
        // counted one: the line's LF tells them apart (see `summarise`).
        for line in [&good, &counted] {
            for i in 0..line.len() {
                assert!(!rt_host_note(&line[..i]) || line[..i] == *good, "{}", &line[..i]);
            }
            for (before, after) in [(" ", ""), ("", " "), ("\u{feff}", ""), ("", "\r"), ("", "x"), ("x", ""), ("", "\n"),
                ("", "2030-03-17T00:00:00.000000Z  INFO vicity_gpu::host: harmless"), ("", &good)] {
                assert!(!rt_host_note(&format!("{before}{line}{after}")), "{before:?} {after:?}");
            }
        }
        for bad in [
            // The hash: case, length, not hex.
            "RT-HOST 0123456789ABCDEF: 3 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcde: 3 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef0: 3 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdeg: 3 sites as host ray queries, in place of the walks",
            // The count: not as usize prints it, or over it.
            "RT-HOST 0123456789abcdef:  sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef: 03 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef: +3 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef: -3 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef: 18446744073709551616 sites as host ray queries, in place of the walks",
            "RT-HOST 0123456789abcdef: 3 sites as host ray queries, in place of the walks (with candidate bodies)",
            // Damage and a lost space.
            "RT-HOST 0123456789abcdef: 3 sites as host ray queries, in place of the w\u{fffd}lks",
            "RT-HOST 0123456789abcdef: 3 sites as host ray queries,in place of the walks",
            "RT-HOST 0123456789abcdef:3 sites as host ray queries, in place of the walks",
            // The notes of a program translated with its walks: free text.
            "RT-HOST 0123456789abcdef: translated with its walks: a wave64 program (the sites are read for wave32)",
            "RT-HOST 0123456789abcdef: translated with its walks: a per-lane resource loop proven on the program is not proven with the queries",
            // The Present warning behind a translator's prefix.
            "RT-HOST 0123456789abcdef: 3 sites as host ray queries, in place of the walks WARN vicity_gpu::host: swap chain: Present did not pl",
        ] {
            assert!(!rt_host_note(bad), "{bad}");
        }
    }

    #[test]
    fn percentiles_interpolate() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(percentile(&v, 0.5), Some(3.0));
        assert_eq!(percentile(&v, 0.05), Some(1.2));
        assert_eq!(percentile(&[], 0.5), None);
        assert_eq!(exit_meaning(0x887A_0005), "the host GPU device was lost");
    }
}
