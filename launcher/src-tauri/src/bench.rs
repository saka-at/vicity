//! The Benchmark: the game run on the gate's `bench` scenario (tools/gate/scenarios/bench.scenario: the preset save
//! chapter-3-car-service, ten seconds of warm-up, then sixty seconds of the camera turning), judged by the gate's own judge
//! (`vicity_gate`), so that the same log gives the same numbers here and in `vicity-gate report`.
//!
//! Two passes: Standard (the scenario's settings, the same on every PC: 1080p, FSR Quality, no frame generation, no
//! frame-rate cap, the High end profile's detail) and Your settings (the player's own, with the scenario's save and
//! pad steps). The run is driven as `tools/gate/gate.ps1 -Scenario bench -Foreground -NoPictures` drives it: the
//! same pad steps through the same live input file, and the same `gate.ps1:` lines after the layer's log.
//!
//! Nothing is changed for good: everything a start can change is copied first and put back after (Tune's [`Guard`],
//! its lock and its put-back at the next start when the launcher was closed or crashed mid-run). The report leaves
//! out the user's and the PC's names and every folder (see [`redact`]); nothing is sent anywhere.

use crate::fetch::R;
use crate::game;
use crate::hardware::Hardware;
use crate::i18n::tr;
use crate::launch::{self, Settings};
use crate::start;
use crate::tune::{self, Ctx, Guard};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vicity_gate::{board, perf, report, scenario};

/// The scenario, as the gate reads it (the same file).
pub const SCENARIO_TEXT: &str = include_str!("../../../tools/gate/scenarios/bench.scenario");
pub const SCENARIO_FILE: &str = "bench.scenario";
/// The report file's schema (`vicity-gate compare` reads a pass's summary out of it).
pub const SCHEMA: &str = vicity_gate::compare::BENCH_SCHEMA;

/// `gate.ps1`'s defaults: no world this long after the start ends the run; the world is drawn after this many frame
/// lines in a row with this many draws a frame or more (less those dropped); a closed game has this long to end.
const BOOT_TIMEOUT_S: f64 = 600.0;
const PLAY_LINES: u32 = 2;
const PLAY_DRAWS: f64 = 1000.0;
const CLOSE_TIMEOUT_S: u64 = 30;
/// A stall line and no frame line this long after it: the game does not come back.
const STALL_STOP_S: f64 = 30.0;
/// Seconds of the measurement in which shaders were still being made, above which the pass is run again (the first
/// run has compiled them by then), and after a second such run marked not comparable.
pub const COLD_SECONDS: usize = 2;
/// Runs of a pass at most (the second only when the first still compiled shaders).
pub const ATTEMPTS: u32 = 2;
/// Under this share of the scene's seconds measured (the gate's board leaves out seconds under 1000 draws a frame),
/// the city was still streaming in: a first run after the PC started, or after other games, often sees a thinner
/// city (fewer draws, more fps) than every run after it.
pub const SHORT_SHARE: f64 = 0.9;
/// Classification is advisory. Fence waits count as queued work, so use
/// the process's Windows 3D load and require a sustained reading.
pub const GPU_BOUND_PCT: f64 = 92.0;

/// Settings both passes take whatever the player's are: the intro skipped (the pad presses wait for the menu), the
/// pad as the only input (the scenario's steps are a pad's), and no multiplayer (a benchmark joins no session).
pub const PINNED: [(&str, &str); 3] = [
    ("Intro", "Skip"),
    ("Controls", "Controller only"), // i18n-ignore: a setting's value
    ("Multiplayer", "Off"),
];

/// Switches a run sets itself, taken out of the player's (Advanced) first.
const RUN_SWITCHES: [&str; 5] = [
    "VICITY_INPUT_SCRIPT",
    "VICITY_INPUT_LIVE",
    "VICITY_INPUT_RECORD",
    "VICITY_PERF_LOG",
    "VICITY_CAPTURE",
];

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pass {
    Standard,
    Yours,
}

impl Pass {
    pub fn name(self) -> &'static str {
        match self {
            Pass::Standard => "standard",
            Pass::Yours => "yours",
        }
    }
}

/// The scenario, read as the gate reads it. It names no world step: those need the mod menu (see README).
pub fn scenario() -> R<scenario::Scenario> {
    let sc = scenario::parse(SCENARIO_FILE, SCENARIO_TEXT)?;
    // i18n-ignore-start: the shipped file's checks (a test keeps them true)
    if sc.segments.is_empty() {
        return Err(format!("{SCENARIO_FILE}: no segment"));
    }
    if sc.has_world() {
        return Err(format!(
            "{SCENARIO_FILE}: a world step needs the mod menu, which the Benchmark does not turn on"
        ));
    }
    // i18n-ignore-end
    Ok(sc)
}

/// The settings of a pass's start: the scenario's (Standard) or the player's (Yours), the [`PINNED`] ones, and the
/// run's switches: the live pad file, the recording of a person's pad and the performance log (as `gate.ps1` sets
/// them; a scripted pad and pictures of the player's are taken out).
pub fn pass_settings(
    s: &mut Settings,
    pass: Pass,
    sc: &scenario::Scenario,
    live: &Path,
    recorded: &Path,
) {
    if pass == Pass::Standard {
        for (k, v) in &sc.set {
            s.set(k, v);
        }
    }
    for (k, v) in PINNED {
        s.set(k, v);
    }
    let mut extra: Vec<(String, String)> = Vec::new();
    // (An ordered table: a later value takes the earlier one's place, as `gate.ps1`'s.)
    fn put(extra: &mut Vec<(String, String)>, k: String, v: String) {
        match extra.iter_mut().find(|(ek, _)| *ek == k) {
            Some(slot) => slot.1 = v,
            None => extra.push((k, v)),
        }
    }
    for kv in s.get("Extra").split(';') {
        if let Some((k, v)) = kv.trim().split_once('=')
            && let Some(name) = launch::switch_name(k.trim())
            && k.trim()
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            put(&mut extra, name, v.trim().to_owned());
        }
    }
    for (k, v) in &sc.env {
        put(&mut extra, k.clone(), v.clone());
    }
    extra.retain(|(k, _)| !RUN_SWITCHES.contains(&k.as_str()));
    put(
        &mut extra,
        "VICITY_INPUT_LIVE".into(),
        live.display().to_string(),
    );
    put(
        &mut extra,
        "VICITY_INPUT_RECORD".into(),
        recorded.display().to_string(),
    );
    put(&mut extra, "VICITY_PERF_LOG".into(), "1".into());
    let joined: Vec<String> = extra.iter().map(|(k, v)| format!("{k}={v}")).collect();
    s.set("Extra", &joined.join(";"));
}

/// The settings a pass is shown and reported with: the scenario's keys and the pinned ones, with the values the
/// pass started with (the player's Advanced switches without the run's own).
pub fn shown_settings(s: &Settings, sc: &scenario::Scenario) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for k in sc
        .set
        .iter()
        .map(|(k, _)| k.as_str())
        .chain(PINNED.iter().map(|(k, _)| *k))
    {
        if out.iter().any(|(ok, _)| ok == k) {
            continue;
        }
        let v = if k == "Extra" {
            s.get("Extra")
                .split(';')
                .filter(|kv| {
                    kv.split_once('=')
                        .and_then(|(k, _)| launch::switch_name(k.trim()))
                        .is_none_or(|n| !RUN_SWITCHES.contains(&n.as_str()))
                })
                .filter(|kv| !kv.trim().is_empty())
                .collect::<Vec<_>>()
                .join(";")
        } else {
            s.get(k).to_owned()
        };
        out.push((k.to_owned(), v));
    }
    out
}

// ---------- the save ----------

/// The title's save slot under the install (`gate.ps1`'s `$slot`).
fn slot(root: &Path, title_id: &str) -> PathBuf {
    slot_in(&root.join("data"), title_id)
}

/// The title's save slot under a data folder (the install's `data`, or a run's own).
pub(crate) fn slot_in(data: &Path, title_id: &str) -> PathBuf {
    data.join(title_id)
        .join("saves")
        .join("0009000000000001")
        .join(format!(
            "00000000-0000-0000-0000-0000{}",
            title_id.to_ascii_lowercase()
        ))
}

fn dir_names(d: &Path) -> Vec<String> {
    fs::read_dir(d)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// `SARC<digits>~...`: one of the story's slots.
pub fn is_story_slot(name: &str) -> bool {
    name.strip_prefix("SARC").is_some_and(|r| {
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && r.as_bytes().get(digits) == Some(&b'~')
    })
}

/// `Player~...` or `SettingsProfileSettings~...`: the player's profile beside the story's slots. A save preset
/// holds story slots only, so the profile is always the player's own (the Benchmark, Tune and Load Save Preset).
pub fn is_profile(name: &str) -> bool {
    name.starts_with("Player~") || name.starts_with("SettingsProfileSettings~")
}

/// The player's profile folders in the install's save ([`is_profile`]).
pub fn profile_dirs(root: &Path, title_id: &str) -> Vec<PathBuf> {
    let sl = slot(root, title_id);
    let mut v: Vec<PathBuf> = dir_names(&sl)
        .into_iter()
        .filter(|n| is_profile(n))
        .map(|n| sl.join(n))
        .collect();
    v.sort();
    v
}

/// Whether the save holds the player's profile (`Player~`, `SettingsProfileSettings~`): without it the game opens
/// with its first-start screens, which pressing one button never gets through.
pub fn has_profile(root: &Path, title_id: &str) -> bool {
    !profile_dirs(root, title_id).is_empty()
}

/// The first link (junction or symbolic link) anywhere below `d`, if there is one.
fn link_below(d: &Path) -> Option<PathBuf> {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Some(p);
        }
        if e.file_type().is_ok_and(|t| t.is_dir())
            && let Some(l) = link_below(&p)
        {
            return Some(l);
        }
    }
    None
}

/// A link (junction or symbolic link) inside the saves folder on the way to the save's slots, among them, or
/// anywhere inside a story slot, if there is one. The guard's backup does not follow links below the folder it
/// takes, so the Benchmark and Tune do not touch a save that has one: the player's slots there would be replaced
/// without a copy to put back, and a link inside a story slot would be deleted with the slot and never made again.
pub fn save_link(root: &Path, title_id: &str) -> Option<PathBuf> {
    save_link_in(&root.join("data"), title_id)
}

/// [`save_link`] under a data folder (the install's `data`, or a run's own).
fn save_link_in(data: &Path, title_id: &str) -> Option<PathBuf> {
    let sl = slot_in(data, title_id);
    // `saves` itself (and the folders above it) may be links: the copy for the runs reads the folder it reaches.
    let saves = data.join(title_id).join("saves");
    let is_link = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let on_the_way = sl
        .ancestors()
        .take_while(|a| a.starts_with(&saves) && *a != saves)
        .find(|a| is_link(a));
    on_the_way.map(Path::to_path_buf).or_else(|| {
        fs::read_dir(&sl)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find_map(|p| {
                if is_link(&p) {
                    Some(p)
                } else if p
                    .file_name()
                    .is_some_and(|n| is_story_slot(&n.to_string_lossy()))
                {
                    link_below(&p)
                } else {
                    None
                }
            })
    })
}

/// A save preset's zip in the install (`saves\presets\<name>.zip`): downloaded from the saves catalogue
/// ([`crate::savecat`]), never in the release's zip.
pub fn preset_zip(root: &Path, name: &str) -> PathBuf {
    root.join("saves")
        .join("presets")
        .join(format!("{name}.zip"))
}

fn all_dirs(d: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            out.push(e.path());
            all_dirs(&e.path(), out);
        }
    }
}

/// The preset's story slots in place of the save's (`gate.ps1`'s `Install-Save`) under the data folder `data`: the
/// player's profile stays. Only into the runs' own data folder (a copy the launcher made there, see
/// `tune::RunData`), never the install's.
pub fn install_preset(data: &Path, title_id: &str, zip: &Path) -> R<()> {
    if let Some(l) = save_link_in(data, title_id) {
        return Err(tr!("bench.save_link", path = l.display()));
    }
    let sl = slot_in(data, title_id);
    let t = crate::fetch::TempDir::new("bench-save")?;
    crate::fetch::unzip_capped(
        zip,
        &t.join("x"),
        crate::fetch::SAVE_UNPACKED,
        crate::fetch::SAVE_ENTRIES,
    )?;
    let mut found = Vec::new();
    all_dirs(&t.join("x"), &mut found);
    let slots: Vec<&PathBuf> = found
        .iter()
        .filter(|d| {
            d.file_name()
                .is_some_and(|n| is_story_slot(&n.to_string_lossy()))
        })
        .collect();
    if slots.is_empty() {
        return Err(tr!("bench.preset_empty", path = zip.display()));
    }
    // Nothing is deleted for the preset: into a copy without story slots only (the run's, made without them).
    if let Some(n) = dir_names(&sl).into_iter().find(|n| is_story_slot(n)) {
        return Err(tr!("bench.preset_over_slots", path = sl.join(n).display()));
    }
    fs::create_dir_all(&sl).map_err(|e| format!("{}: {e}", sl.display()))?;
    for d in slots {
        let to = sl.join(d.file_name().unwrap_or_default());
        crate::fetch::copy_tree(d, &to, crate::fetch::Existing::Replace, &[])
            .map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(())
}

// ---------- the run ----------

/// When a process began, in Unix seconds (Windows' own record of it).
#[cfg(windows)]
fn process_born(c: &std::process::Child) -> Option<f64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::GetProcessTimes;
    let (mut made, mut a, mut b, mut d) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the child's own process handle, open while `c` lives; four FILETIMEs to write to.
    unsafe { GetProcessTimes(HANDLE(c.as_raw_handle()), &mut made, &mut a, &mut b, &mut d) }
        .ok()?;
    let ticks = (u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime);
    // 100 ns ticks since 1601; 11644473600 s from there to 1970.
    (ticks > 0).then(|| ticks as f64 / 1e7 - 11_644_473_600.0)
}
#[cfg(not(windows))]
fn process_born(_c: &std::process::Child) -> Option<f64> {
    None
}

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// A file's SHA-256 as the gate writes it (lower case; empty when it cannot be read).
fn sha256(p: &Path) -> String {
    crate::fetch::sha256(p).to_ascii_lowercase()
}

fn sha256_text(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The log as it grows: the whole lines written since the last look.
struct Tail {
    path: PathBuf,
    pos: u64,
    rest: String,
}

impl Tail {
    fn new(path: PathBuf) -> Tail {
        Tail {
            path,
            pos: 0,
            rest: String::new(),
        }
    }

    fn lines(&mut self) -> Vec<String> {
        let Ok(mut f) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        let len = f.metadata().map_or(0, |m| m.len());
        if len <= self.pos || f.seek(std::io::SeekFrom::Start(self.pos)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        let n = f
            .take((len - self.pos).min(4 << 20))
            .read_to_end(&mut buf)
            .unwrap_or(0);
        self.pos += n as u64;
        self.rest.push_str(&String::from_utf8_lossy(&buf[..n]));
        let mut out: Vec<String> = Vec::new();
        while let Some(i) = self.rest.find('\n') {
            let line: String = self.rest.drain(..=i).collect();
            out.push(line.trim_end_matches(['\r', '\n']).to_owned());
        }
        out
    }
}

/// The system's commit left and its limit, MB (`gate.ps1`'s `Mem.Read`).
#[cfg(windows)]
fn commit_mb() -> Option<(f64, f64)> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: a struct of the size it says.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    let mb = |b: u64| (b / (1 << 20)) as f64;
    Some((mb(m.ullAvailPageFile), mb(m.ullTotalPageFile)))
}
#[cfg(not(windows))]
fn commit_mb() -> Option<(f64, f64)> {
    None
}

/// What one run of a pass gave.
struct RunOut {
    /// The layer's log with the run's `gate.ps1:` lines after it.
    log: String,
    /// The layer's performance log, if it wrote one.
    perf: Option<String>,
    stopped: bool,
    started: start::Started,
    settings: Vec<(String, String)>,
    /// The world was never drawn: no city in [`BOOT_TIMEOUT_S`] after the game's start.
    no_world: bool,
}

/// How a run ended before it measured: why (the report file's English, the window's words).
type Failed = (String, String);

/// One run of a pass: the preset save in place, the game started, the scenario played on its pad as `gate.ps1`
/// plays it, the game closed, and the run's lines written. Its game is ended in every case.
#[allow(clippy::too_many_arguments)]
fn run_once(
    cx: &Ctx,
    inp: &start::Input,
    pass: Pass,
    sc: &scenario::Scenario,
    title: &game::Title,
    zip: &Path,
    guard: &mut Guard,
    job: &tune::Job,
    data: &Path,
    live: &Path,
    recorded: &Path,
    say: &dyn Fn(&'static str, u64),
    saves: &crate::saves::Lock,
) -> Result<RunOut, Failed> {
    let root = cx.root;
    let fail = |e: String| (e.clone(), e);
    if game::running() {
        return Err((
            "The game was started outside the Benchmark, so it stopped.".to_owned(), // i18n-ignore: the report file's
            tr!("bench.outside"),
        ));
    }
    say("preparing", 0);
    fs::write(live, "").map_err(|e| fail(format!("{}: {e}", live.display())))?;
    let _ = fs::remove_file(recorded);
    let nominal = sc.nominal();
    let game_dir = PathBuf::from(start::saved_settings(inp).map_err(fail)?.get("GameDir"));
    let mut lines: Vec<String> = Vec::new();
    let clock = Instant::now();
    let get_now = || (clock.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    // i18n-ignore-start: the run's own lines, as `gate.ps1` writes them (read by the gate's judge, not the player)
    let add = |lines: &mut Vec<String>, msg: String| lines.push(report::own_line(now_unix(), &msg));
    add(
        &mut lines,
        format!(
            "run label=benchmark-{} seconds={nominal} scenario={}",
            pass.name(),
            sc.name
        ),
    );
    add(
        &mut lines,
        format!(
            "build vicity_sha256={}",
            sha256(&root.join("bin").join("vicity-engine.exe"))
        ),
    );
    add(
        &mut lines,
        format!("build title_sha256={}", sha256(&game_dir.join(&title.exe))),
    );
    let me = std::env::current_exe()
        .map(|p| sha256(&p))
        .unwrap_or_default();
    add(&mut lines, format!("build launcher_sha256={me}"));
    add(
        &mut lines,
        format!("build input=scenario:{}", sha256_text(&sc.hashed_text())),
    );
    add(&mut lines, format!("build save=preset:{}", sha256(zip)));
    let crash_log = data.join(&title.title_id).join("crashes.log");
    let crash_from = fs::metadata(&crash_log).map_or(0, |m| m.len());
    add(&mut lines, "setting gate.window=foreground".into());
    add(&mut lines, "setting gate.pictures=off".into());
    let t0 = SystemTime::now();

    let mut shown: Vec<(String, String)> = Vec::new();
    let adjust = |s: &mut Settings| pass_settings(s, pass, sc, live, recorded);
    let opts = start::Opts {
        adjust: Some(&adjust),
        tune: true,
        saves: Some(saves),
        data: Some(data),
    };
    // The report file is read by the developers: its line in English, the window's in the player's language.
    let (res, english) = crate::i18n::with_english(|| start::start_with(inp, &|_| {}, &opts));
    let (started, child) = res.map_err(|e| (english.of(&e), e))?;
    if let Ok(mut s) = start::saved_settings(inp) {
        adjust(&mut s);
        shown = shown_settings(&s, sc);
    }
    let pid = child.id();
    // When the game's process began: the pad record counts its seconds from there.
    let born = process_born(&child).unwrap_or_else(now_unix);
    guard.note(Some(pid), None);
    let in_job = job.add(&child);
    if let Ok(mut g) = cx.game.lock() {
        *g = Some(child);
    }
    if !in_job {
        // Without the job, a game it started would outlive the launcher: no run like that.
        close_game(cx.game, pid, 0);
        guard.note(None, None);
        return Err((
            // (The report file's.)
            "Windows did not let the launcher keep track of the game, so the Benchmark stopped."
                .to_owned(),
            tr!("bench.no_job"),
        ));
    }
    let err_log = PathBuf::from(format!("{}.err", started.log));
    let rel_log = err_log.strip_prefix(root).map_or_else(
        |_| err_log.display().to_string(),
        |p| p.display().to_string(),
    );
    add(
        &mut lines,
        format!(
            "started: ViCity {pid} at {} s; its log is {rel_log}",
            get_now()
        ),
    );

    let memory_stop_mb = commit_mb().map_or(0.0, |(_, limit)| (limit * 0.02).clamp(256.0, 1024.0));
    let mut tail = Tail::new(err_log.clone());
    let boot_from = clock.elapsed().as_secs_f64();
    #[derive(PartialEq)]
    enum Phase {
        Boot,
        Warmup,
        Next,
        Settle,
        Segment,
    }
    let mut phase = Phase::Boot;
    let mut why = String::new();
    let mut no_world = false;
    let mut ended = false;
    let mut quick = false;
    let mut stopped = false;
    let mut first_frame = false;
    let mut run = 0u32;
    let mut next_press = 0.0f64;
    let mut stall_at: Option<(f64, String)> = None;
    let mut phase_end = 0.0f64;
    let mut seg_index: usize = 0;
    let mut seg_started = false;
    let mut seg_start = 0.0f64;
    let mut seg_from_unix: Vec<(f64, f64)> = Vec::new();
    let mut step_index = 0usize;
    let mut held: Vec<String> = Vec::new();
    let mut mem_low: Option<(f64, f64)> = None;
    let mut next_mem = 0.0f64;
    let send = |lines: &mut Vec<String>, step: &str| {
        use std::io::Write as _;
        for _ in 0..5 {
            if fs::OpenOptions::new()
                .append(true)
                .open(live)
                .and_then(|mut f| f.write_all(format!("{step}\n").as_bytes()))
                .is_ok()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        lines.push(report::own_line(
            now_unix(),
            &format!("pad step not written: {step}"),
        ));
    };
    let menu_press = format!("press {}", sc.menu_button);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = clock.elapsed().as_secs_f64();
        for l in tail.lines() {
            if let Some(f) = report::live_frame(&l) {
                first_frame = true;
                stall_at = None;
                if f.net_draws >= PLAY_DRAWS {
                    run += 1;
                } else {
                    run = 0;
                }
            } else if let Some(i) = l.find("_gpu::stall: no frame begun for ") {
                if stall_at.is_none() {
                    let s = &l[i + "_gpu::stall: ".len()..];
                    let s = s.find(')').map_or(s, |j| &s[..=j]);
                    stall_at = Some((now, s.to_owned()));
                }
            } else if report::DEVICE_LOSS.iter().any(|w| l.contains(w))
                || l.contains("jaxe: host GPU failure")
            {
                if why.is_empty() {
                    why = "device-loss stop".into();
                    quick = true;
                    add(
                        &mut lines,
                        format!(
                            "device-loss stop: the host GPU device was removed at {} s",
                            get_now()
                        ),
                    );
                }
            } else if report::NO_HOST_DEVICE.iter().any(|w| l.contains(w)) && why.is_empty() {
                why = "no-device stop".into();
                quick = true;
                add(
                    &mut lines,
                    format!(
                        "no-device stop: the layer made no host D3D12 device at {} s",
                        get_now()
                    ),
                );
            }
        }
        if !why.is_empty() {
            break;
        }
        let exited = cx
            .game
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().map(|c| c.try_wait().ok().flatten().is_some()))
            .unwrap_or(true);
        if exited {
            ended = true;
            add(
                &mut lines,
                format!("ended by itself at {} s, before the gate's stop", get_now()),
            );
            break;
        }
        if cx.stop.load(Ordering::SeqCst) {
            stopped = true;
            quick = true;
            why = "stopped by the player".into();
            break;
        }
        if let Some((at, what)) = &stall_at
            && phase != Phase::Boot
            && now - at >= STALL_STOP_S
        {
            why = "stall stop".into();
            quick = true;
            let msg = format!(
                "stall stop: the title stalled at {:.1} s: {what}; no frame line in the 30 s after",
                at
            );
            add(&mut lines, msg);
            break;
        }
        if now >= next_mem {
            next_mem = now + 0.5;
            if let Some((left, _)) = commit_mb() {
                if mem_low.is_none_or(|(l, _)| left < l) {
                    mem_low = Some((left, now));
                }
                if memory_stop_mb > 0.0 && left < memory_stop_mb {
                    why = "memory stop".into();
                    quick = true;
                    let low = mem_low.map_or(left, |m| m.0);
                    add(
                        &mut lines,
                        format!(
                            "memory stop: commit left under {memory_stop_mb:.0} MB at {} s (lowest {low:.0} MB)",
                            get_now()
                        ),
                    );
                    break;
                }
            }
        }
        if phase == Phase::Boot {
            say("loading", (now - boot_from) as u64);
            if run >= PLAY_LINES {
                add(
                    &mut lines,
                    format!(
                        "play clock starts at {} s ({PLAY_LINES} frame lines in a row at {PLAY_DRAWS} draws or more, less those dropped)",
                        get_now()
                    ),
                );
                phase = Phase::Warmup;
                phase_end = now + sc.warmup;
            } else if now - boot_from >= BOOT_TIMEOUT_S {
                why = format!("boot timeout: no world {BOOT_TIMEOUT_S} s after the game's start");
                no_world = true;
                break;
            } else if first_frame && now >= next_press {
                send(&mut lines, &menu_press);
                next_press = now + sc.menu_period;
            }
            continue;
        }
        if phase == Phase::Warmup {
            say("warmup", (phase_end - now).max(0.0) as u64);
            if now >= phase_end {
                phase = Phase::Next;
            }
        }
        if phase == Phase::Next {
            if seg_started {
                seg_index += 1;
            }
            seg_started = true;
            let Some(seg) = sc.segments.get(seg_index) else {
                why = "the scenario is done".into();
                break;
            };
            step_index = 0;
            phase = Phase::Settle;
            phase_end = now + seg.settle;
        }
        let seg = &sc.segments[seg_index];
        if phase == Phase::Settle && now >= phase_end {
            add(&mut lines, format!("segment {} starts", seg.name));
            phase = Phase::Segment;
            seg_start = now;
        }
        if phase == Phase::Segment {
            say("measuring", (now - seg_start) as u64);
            while step_index < seg.steps.len() && now - seg_start >= seg.steps[step_index].t {
                let text = seg.steps[step_index].text.clone();
                step_index += 1;
                send(&mut lines, &text);
                let w: Vec<&str> = text.split(' ').collect();
                match w.as_slice() {
                    ["down", b, ..] => {
                        let b = b.to_ascii_uppercase();
                        if !held.contains(&b) {
                            held.push(b);
                        }
                    }
                    ["up", b, ..] => held.retain(|h| *h != b.to_ascii_uppercase()),
                    _ => {}
                }
            }
            if now - seg_start >= seg.seconds {
                add(&mut lines, format!("segment {} ends", seg.name));
                seg_from_unix.push((now_unix() - (now - seg_start), now_unix()));
                for b in std::mem::take(&mut held) {
                    send(&mut lines, &format!("up {b}"));
                }
                for rest in ["stick l 0 0", "stick r 0 0", "trigger l 0", "trigger r 0"] {
                    send(&mut lines, rest);
                }
                phase = Phase::Next;
            }
        }
    }
    let ended_text = if ended {
        "vicity-engine.exe ended by itself"
    } else {
        ""
    };
    add(
        &mut lines,
        format!("measurement ends at {} s: {why}{ended_text}", get_now()),
    );
    say(if stopped { "stopping" } else { "closing" }, 0);
    let code = if ended {
        close_game(cx.game, pid, 0).1
    } else {
        add(
            &mut lines,
            format!(
                "stop requested (the window's close) at {} s: {why}",
                get_now()
            ),
        );
        let wait = if quick { 10 } else { CLOSE_TIMEOUT_S };
        let (killed, c) = close_game(cx.game, pid, wait);
        if killed {
            add(
                &mut lines,
                format!("killed: ViCity {pid} had not ended {wait} s after the close"),
            );
        }
        c
    };
    // A game the run's game started in its place ends with it.
    job.end_all();
    guard.note(None, None);
    if let Some(c) = code {
        add(
            &mut lines,
            format!("vicity-engine.exe exited with 0x{c:08X}"),
        );
    }
    if let Some((low, at)) = mem_low {
        add(
            &mut lines,
            format!(
                "commit left lowest {low:.0} MB at {:.1} s into the run (the system's, sampled every 0.5 s)",
                at
            ),
        );
    }
    // What the run was given: every setting the launcher wrote for it (`logs\settings-<time>.txt`).
    let settings_file = Path::new(&started.log)
        .file_name()
        .map(|n| {
            n.to_string_lossy()
                .replacen("run-", "settings-", 1)
                .replace(".log", ".txt")
        })
        .map(|n| root.join("logs").join(n))
        .unwrap_or_default();
    for l in read_text(&settings_file).lines() {
        if let Some((k, v)) = l.split_once('=')
            && k.starts_with("VICITY_")
            && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            add(&mut lines, format!("setting {k}={v}"));
        } else if let Some(rest) = l.strip_prefix("game: ")
            && let Some((k, v)) = rest.split_once(" = ")
        {
            add(&mut lines, format!("setting game.{k}={v}"));
        } else if let Some(c) = l.strip_prefix("command: ") {
            add(&mut lines, format!("setting command={c}"));
        }
    }
    // The crash log's lines this run added.
    if let Ok(mut f) = fs::File::open(&crash_log)
        && f.metadata().is_ok_and(|m| m.len() > crash_from)
        && f.seek(std::io::SeekFrom::Start(crash_from)).is_ok()
    {
        let mut b = Vec::new();
        let _ = f.read_to_end(&mut b);
        for l in String::from_utf8_lossy(&b)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(200)
        {
            add(&mut lines, format!("crash log: {l}"));
        }
    }
    // The performance log the layer wrote for this run.
    let perf_file = newest(
        &root.join("logs"),
        "perf-",
        ".csv",
        t0 - Duration::from_secs(2),
    );
    // What a person did on the pad: counted, and those inside the measurement.
    let rec = read_text(recorded);
    let (mut all, mut inside) = (0usize, 0usize);
    for l in rec.lines() {
        let Some((secs, _)) = l.split_once("s ") else {
            continue;
        };
        let Ok(secs) = secs.parse::<f64>() else {
            continue;
        };
        all += 1;
        let at = born + secs;
        if seg_from_unix.iter().any(|(a, b)| at >= *a && at <= *b) {
            inside += 1;
        }
    }
    if all > 0 {
        add(
            &mut lines,
            format!(
                "person input: {all} steps by a person on the pad, {inside} of them inside segments"
            ),
        );
    }
    // i18n-ignore-end
    let _ = fs::remove_file(recorded);
    let log = format!("{}\n{}\n", read_text(&err_log), lines.join("\n"));
    Ok(RunOut {
        log,
        perf: perf_file.map(|p| read_text(&p)),
        stopped,
        started,
        settings: shown,
        no_world,
    })
}

fn read_text(p: &Path) -> String {
    fs::read(p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// The newest file `<prefix>*<suffix>` in `dir` written since `since`.
fn newest(dir: &Path, prefix: &str, suffix: &str, since: SystemTime) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.starts_with(prefix) && n.ends_with(suffix)
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(t, _)| *t >= since)
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

/// Closes the game as its window's close button would, and ends it after `wait` seconds: whether it had to be
/// ended, and its exit code.
fn close_game(hold: &Mutex<Option<Child>>, pid: u32, wait: u64) -> (bool, Option<u32>) {
    let Ok(mut g) = hold.lock() else {
        return (false, None);
    };
    let Some(mut c) = g.take() else {
        return (false, None);
    };
    let mut killed = false;
    if c.try_wait().ok().flatten().is_none() {
        game::close_windows(pid);
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until && c.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(250));
        }
        if c.try_wait().ok().flatten().is_none() {
            let _ = c.kill();
            killed = true;
        }
    }
    let code = c.wait().ok().and_then(|s| s.code()).map(|c| c as u32);
    (killed, code)
}

// ---------- the judging ----------

/// A pass's figures, read from the gate's summary of its run.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Figures {
    pub verdict: String,
    pub reasons: Vec<String>,
    pub seconds: f64,
    pub frames: usize,
    pub fps_average: f64,
    pub fps_median: f64,
    pub low_1pct: f64,
    pub low_01pct: f64,
    pub ms_p50: f64,
    pub ms_p95: f64,
    pub ms_p99: f64,
    pub within_60hz_pct: Option<f64>,
    pub longest_ms: f64,
    pub over_50: usize,
    pub over_100: usize,
    /// "gpu" or "cpu" (None when the log does not tell).
    pub bound: Option<String>,
    pub card_busy_pct: Option<f64>,
    pub gpu_3d_pct: Option<f64>,
    pub adapter_load_pct: Option<f64>,
    /// Historical log field for host time waiting on the GPU.
    pub gpu_ms: Option<f64>,
    pub frame_ms: Option<f64>,
    pub busiest_thread: Option<String>,
    pub busiest_thread_pct: Option<f64>,
    pub vram_mb: Option<f64>,
    pub ram_mb: Option<f64>,
    pub device_lost: bool,
    pub crashed: bool,
    /// Seconds of the measurement in which shaders were still being made.
    pub shader_seconds: usize,
    /// Pad steps by a person inside the measurement.
    pub touched: bool,
    pub exit: Option<String>,
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[v.len() / 2])
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// The gate's summary of a run (`vicity-gate report <log> --perf <csv> --min-play-s <nominal-2> --skip-s 0`).
pub fn summarise(log: &str, perf_csv: Option<&str>, nominal: f64) -> report::Summary {
    let th = report::Thresholds {
        min_play_s: (nominal - 2.0).max(1.0),
        skip_s: 0.0,
        ..report::Thresholds::default()
    };
    let mut s = report::summarise("vicity.log", log, &th);
    if let Some(csv) = perf_csv
        && let Ok(rows) = perf::parse(csv)
    {
        s.perf = rows;
    }
    s
}

/// The summary as JSON (the gate's `summary.json`).
pub fn summary_json(s: &report::Summary) -> Value {
    serde_json::from_str(&s.to_json().pretty()).unwrap_or(Value::Null)
}

fn limiting_component(rows: &[&perf::Row]) -> Option<&'static str> {
    // Both observations must coincide. Time without a Windows sample
    // provides no support for either classification.
    let mut gpu = 0;
    let mut cpu = 0;
    for r in rows {
        match r.gpu_3d_pct {
            Some(g) if g >= GPU_BOUND_PCT => gpu += 1,
            Some(g) if g > 0.0 && g < 85.0 && r.thread_pct >= 95.0 => cpu += 1,
            _ => {}
        }
    }
    let sustained = (rows.len() / 2 + 1).max(3);
    if gpu >= sustained {
        Some("gpu")
    } else if cpu >= sustained {
        Some("cpu")
    } else {
        None
    }
}

/// The figures of a summary: the leaderboard figures of the measured segments, what bound the frame rate, memory
/// and how the run ended. None when no frame was measured.
pub fn figures(s: &report::Summary, j: &Value) -> Option<Figures> {
    let b = s.board_measured()?;
    let stretches: Vec<(f64, f64)> = s
        .gate
        .segments
        .iter()
        .filter_map(|g| Some((g.start, g.end?)))
        .collect();
    let mut rows = board::inside(&s.perf, &stretches);
    rows.retain(|r| board::in_world(r, s.thresholds.min_draws));
    let card_busy = median(rows.iter().filter_map(|r| r.card_busy_pct).collect());
    let readings: Vec<_> = rows.iter().filter_map(|r| r.gpu_3d_pct).collect();
    // Older builds can report 0% for every second, even while the GPU
    // renders continuously. That cannot support a CPU bottleneck verdict.
    let active = readings.iter().filter(|&&v| v > 0.0).count();
    let gpu_3d = if active >= 3 && active > readings.len() / 2 {
        median(readings)
    } else {
        None
    };
    // Display the adapter as context only. Its work can belong to
    // applications outside the game. Keep it out of limiting_component.
    let hardware: Vec<_> = rows.iter().filter_map(|r| r.adapter_load_pct).collect();
    let adapter_load = if hardware.len() >= (rows.len() / 2 + 1).max(3) {
        median(hardware)
    } else {
        None
    };
    let num = |keys: &[&str]| {
        let mut v = j;
        for k in keys {
            v = v.get(k)?;
        }
        v.as_f64()
    };
    let gpu_ms = num(&["gpu_ms", "median"]);
    let frame_ms = num(&["frame_ms", "median"]);
    let (from, to) = stretches
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), (x, y)| {
            (a.min(*x), b.max(*y))
        });
    let st = (from < to)
        .then(|| perf::stats(&s.perf, from, to))
        .flatten();
    let bound = limiting_component(&rows);
    let max = |f: &dyn Fn(&perf::Row) -> f64| {
        rows.iter()
            .map(|r| f(r))
            .filter(|v| *v > 0.0)
            .reduce(f64::max)
    };
    let e = &s.events;
    Some(Figures {
        verdict: s.verdict.name().to_owned(),
        reasons: s.reasons.clone(),
        seconds: r1(b.seconds),
        frames: b.frames,
        fps_average: r1(b.fps_average),
        fps_median: r1(b.fps_median),
        low_1pct: r1(b.low_1pct),
        low_01pct: r1(b.low_01pct),
        ms_p50: if b.fps_median > 0.0 {
            r1(1000.0 / b.fps_median)
        } else {
            0.0
        },
        ms_p95: r1(b.ms_p95),
        ms_p99: r1(b.ms_p99),
        within_60hz_pct: b.within_60hz_pct,
        longest_ms: r1(b.longest_ms),
        over_50: b.over_50,
        over_100: b.over_100,
        bound: bound.map(str::to_owned),
        card_busy_pct: card_busy.map(r1),
        gpu_3d_pct: gpu_3d.map(r1),
        adapter_load_pct: adapter_load.map(r1),
        gpu_ms: gpu_ms.map(r1),
        frame_ms: frame_ms.map(r1),
        busiest_thread: st
            .as_ref()
            .filter(|t| !t.busiest.is_empty())
            .map(|t| t.busiest.clone()),
        busiest_thread_pct: st
            .as_ref()
            .filter(|t| !t.busiest.is_empty())
            .map(|t| r1(t.busiest_pct_median)),
        vram_mb: max(&|r| r.vram_used_mb).map(f64::round),
        ram_mb: max(&|r| r.ram_private_mb).map(f64::round),
        device_lost: e.device_loss > 0 || s.gate.device_loss_stop.is_some(),
        crashed: e.crash > 0 || e.panic > 0 || s.gate.ended_by_itself.is_some(),
        shader_seconds: rows.iter().filter(|r| r.pipelines_making > 0.0).count(),
        touched: s
            .gate
            .person_input
            .as_deref()
            .is_some_and(|p| !p.contains(" 0 of them inside")),
        exit: s
            .exit_code
            .map(|c| format!("0x{c:08X} ({})", report::exit_meaning(c))),
    })
}

/// Why a pass's numbers are not to be compared (codes; the window and the report file word them).
/// `short_of`: the scene's seconds when a short measurement counts (the Standard pass; a player's own settings may
/// draw under the board's 1000 a frame in a city that has loaded).
pub fn issues(f: Option<&Figures>, stopped: bool, short_of: Option<f64>) -> Vec<&'static str> {
    let mut v = Vec::new();
    if stopped {
        v.push("stopped");
    }
    let Some(f) = f else {
        if !stopped {
            v.push("no_frames");
        }
        return v;
    };
    if f.device_lost {
        v.push("device_lost");
    }
    if f.crashed {
        v.push("crashed");
    }
    if f.shader_seconds > COLD_SECONDS {
        v.push("shaders");
    }
    if short_of.is_some_and(|n| f.seconds < n * SHORT_SHARE) {
        v.push("short");
    }
    if f.touched {
        v.push("touched");
    }
    if f.verdict != "PASS" && v.is_empty() {
        v.push("verdict");
    }
    v
}

/// Why a run with no figures has none, when the game went by itself: a device loss, or a crash or an exit nobody
/// asked for (the same signs as [`Figures`]' own).
pub fn why_gone(s: &report::Summary) -> Vec<&'static str> {
    let e = &s.events;
    let mut v = Vec::new();
    if e.device_loss > 0 || s.gate.device_loss_stop.is_some() {
        v.push("device_lost");
    }
    if e.crash > 0 || e.panic > 0 || s.gate.ended_by_itself.is_some() {
        v.push("crashed");
    }
    v
}

/// An issue in the report file's English.
pub fn issue_text(code: &str) -> &'static str {
    // i18n-ignore-start: the report file's (read by the developers)
    match code {
        "stopped" => "stopped before the end",
        "no_frames" => "no frame was measured",
        "no_world" => {
            "the world was never detected: the game drew no city (1000 draws a frame) in the 600 s after its start"
        }
        "device_lost" => "the graphics card was lost (device loss)",
        "crashed" => "the game crashed or ended by itself",
        "shaders" => "shaders were still being compiled during the measurement",
        "short" => "the city was still loading: under 90% of the scene could be measured",
        "touched" => "the pad was used during the measurement",
        "verdict" => "the run did not pass the gate's checks",
        _ => "?",
    }
    // i18n-ignore-end
}

// ---------- the report ----------

/// The PC, by model names and versions only.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Pc {
    pub cpu: String,
    pub logical_processors: u32,
    pub gpu: String,
    pub gpu_memory_gb: u32,
    pub driver: String,
    pub ram_gb: u32,
    pub windows: String,
    pub display: String,
}

pub fn pc(hw: &Hardware) -> Pc {
    Pc {
        cpu: hw.cpu.clone(),
        logical_processors: hw.threads,
        gpu: hw.gpu.clone(),
        gpu_memory_gb: hw.vram_gb,
        driver: crate::hardware::gpu_driver(),
        ram_gb: hw.ram_gb,
        windows: crate::reports::os_version(),
        display: if hw.monitor_width > 0 {
            format!(
                "{}x{} {} Hz",
                hw.monitor_width, hw.monitor_height, hw.monitor_hz
            )
        } else {
            String::new()
        },
    }
}

/// One pass's answer.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PassReport {
    pub pass: Pass,
    /// No issue: the numbers can be compared (Standard's with other PCs', Your settings' with your own runs).
    pub comparable: bool,
    pub issues: Vec<&'static str>,
    pub attempts: u32,
    /// The launcher's line for the start ("High end | Series X, 1080p, FSR Quality, ...").
    pub played_with: String,
    pub settings: Vec<(String, String)>,
    pub figures: Option<Figures>,
    /// Why the game did not start or the run ended before measuring (the window's words).
    pub failed: Option<String>,
    #[serde(skip)]
    pub failed_english: Option<String>,
    #[serde(skip)]
    pub summary: Option<Value>,
}

/// The Benchmark's answer.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub passes: Vec<PassReport>,
    pub pc: Pc,
    pub version: String,
    pub stopped: bool,
    /// What could not be put back (empty: all of it was).
    pub restore_problems: Vec<String>,
    /// Why report.json and report.txt could not be written (None: they were).
    pub not_written: Option<String>,
    /// The short text to paste (English; nothing personal).
    pub text: String,
    /// The folder of report.json and report.txt (on this PC only; not in the report).
    pub dir: String,
}

/// How far the Benchmark is, for the window.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub pass: Pass,
    /// The pass running (0-based) and how many there are.
    pub index: usize,
    pub passes: usize,
    pub attempt: u32,
    /// "copying", "preparing", "loading", "warmup", "measuring", "closing", "judging", "restoring", "stopping".
    pub phase: &'static str,
    /// Seconds in the phase ("warmup": left of it).
    pub secs: u64,
    /// Seconds measured in all.
    pub measure_s: u64,
}

/// Every place on this PC a report could name, each with the word it is replaced by (longest first, so that a
/// folder inside another is named by its own).
pub fn places(root: &Path, game_dir: &Path, cache: &Path) -> Vec<(String, &'static str)> {
    let mut v: Vec<(String, &'static str)> = vec![
        (root.display().to_string(), "<install>"),
        (game_dir.display().to_string(), "<game>"),
        (cache.display().to_string(), "<cache>"),
    ];
    for (var, word) in [
        ("TEMP", "<temp>"),
        ("TMP", "<temp>"),
        ("LOCALAPPDATA", "<localappdata>"),
        ("APPDATA", "<appdata>"),
        ("USERPROFILE", "<home>"),
        ("HOMEPATH", "<home>"),
        ("ProgramData", "<programdata>"),
        ("OneDrive", "<onedrive>"),
    ] {
        if let Ok(p) = std::env::var(var) {
            v.push((p, word));
        }
    }
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        v.push((d.display().to_string(), "<launcher>"));
    }
    v.retain(|(p, _)| p.trim_end_matches(['\\', '/']).len() >= 3);
    for (p, _) in &mut v {
        *p = p.trim_end_matches(['\\', '/']).to_owned();
    }
    v.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    v
}

/// The places (`places`, with either slash, and as JSON writes them inside a string) by their words.
fn without_places(text: &str, places: &[(String, &'static str)]) -> String {
    let mut t = text.to_owned();
    for (p, word) in places {
        t = crate::reports::replace_ci(&t, p, word);
        t = crate::reports::replace_ci(&t, &p.replace('\\', "/"), word);
        t = crate::reports::replace_ci(&t, &p.replace('\\', "\\\\"), word);
    }
    t
}

/// Free text (the game's log lines, the gate's reasons, what the player typed) without anything that names this PC
/// or its user: the places, the user's and the PC's names and IP addresses (`reports::Scrub`), then any other folder
/// (`X:\...`, `\\server\...`).
pub fn redact(
    text: &str,
    places: &[(String, &'static str)],
    scrub: &crate::reports::Scrub,
) -> String {
    other_paths(&scrub.words(&without_places(text, places)))
}

/// What the launcher and the gate write themselves, from numbers, settings and the PC's parts: without the places,
/// any other folder or IP address, but every word kept, so that a user or a PC called "pass", "PC" or "AMD" changes
/// none of it. A folder that names the user goes whole, as a place or as `<path>`.
pub fn redact_paths(text: &str, places: &[(String, &'static str)]) -> String {
    crate::reports::mask_ips(&other_paths(&without_places(text, places)))
}

/// `X:\...` and `\\server\...` (to the next space, quote or bracket) as `<path>`. A folder's name may hold spaces
/// (`E:\Robin Miller Stuff\x`): the path goes on over up to four more words joined by single spaces, as far as the
/// last of them with the path's own slash in it.
fn other_paths(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let stop = |ch: char| {
        ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | '|' | ',' | ';' | ')' | ']')
    };
    let mut i = 0;
    while i < c.len() {
        let drive = c[i].is_ascii_alphabetic()
            && (i == 0 || !c[i - 1].is_alphanumeric())
            && c.get(i + 1) == Some(&':')
            && matches!(c.get(i + 2), Some('\\' | '/'));
        let unc = c[i] == '\\'
            && c.get(i + 1) == Some(&'\\')
            && c.get(i + 2).is_some_and(|ch| ch.is_alphanumeric());
        if drive || unc {
            let slash = if drive { c[i + 2] } else { '\\' };
            out.push_str("<path>");
            loop {
                while i < c.len() && !stop(c[i]) {
                    i += 1;
                }
                let mut j = i;
                let mut through = None;
                for _ in 0..4 {
                    if c.get(j) != Some(&' ') {
                        break;
                    }
                    let from = j + 1;
                    let mut k = from;
                    while k < c.len() && !stop(c[k]) {
                        k += 1;
                    }
                    // A folder's name may hold brackets and commas too (`Program Files (x86)`): inside the
                    // path's further words only a space or a quote ends a word.
                    while k < c.len()
                        && !c[k].is_whitespace()
                        && !matches!(c[k], '"' | '\'' | '<' | '>' | '|')
                    {
                        k += 1;
                    }
                    // ... but not the sentence's comma after it, or a bracket it does not open.
                    while k > from
                        && (matches!(c[k - 1], ',' | ';')
                            || (c[k - 1] == ')' && !c[from..k].contains(&'(')))
                    {
                        k -= 1;
                    }
                    // A word that begins another path (`X:\`, `\\server`) is that path's own.
                    let begins = matches!(&c[from..k], [a, ':', '\\' | '/', ..] if a.is_ascii_alphabetic())
                        || c[from..k].starts_with(&['\\', '\\']);
                    if k == from || begins {
                        break;
                    }
                    if c[from..k].contains(&slash) {
                        through = Some(k);
                    }
                    j = k;
                }
                match through {
                    Some(k) => i = k,
                    None => break,
                }
            }
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// The keys of a gate's summary (and of the settings) whose strings are free text: lines from the game's log, the
/// gate's reasons and notes, what the player typed. These, and everything inside them, lose the user's and the PC's
/// names ([`redact`]); every other string is the launcher's or the gate's own and loses places only
/// ([`redact_paths`]), or goes whole when it is a lone folder ([`structured`]).
const FREE_TEXT: &[&str] = &[
    // The summary's `settings`: every `VICITY_*=value` and `game.k=v` line, the values of Advanced switches the
    // player typed among them (the keys stay: they are the engine's names).
    "settings",
    "reasons",
    "notes",
    "text",
    "line",
    "input",
    "person_input",
    "settings_mentioned_in_log",
    "end_began_with",
    "stop",
    "memory_stop",
    "stall_stop",
    "gate_stall_stop",
    "no_device_stop",
    "device_loss_stop",
    "killed",
    "ended_by_itself",
    "no_host_device",
    "Extra",
    "command",
];

/// Every string in a gate's summary redacted: free text ([`FREE_TEXT`]) by [`redact`], the rest by
/// [`redact_paths`].
pub fn redact_json(
    v: &mut Value,
    places: &[(String, &'static str)],
    scrub: &crate::reports::Scrub,
) {
    redact_json_in(v, places, Some(scrub), false);
}

/// A string the launcher or the gate wrote itself ([`redact_paths`]); one that is a folder outside the places goes
/// whole as `<path>`, so that a last folder's name with a space in it (`E:\Users\Robin Miller`) does not leave
/// its last word.
fn structured(s: &str, places: &[(String, &'static str)]) -> String {
    if lone_folder(s, places) {
        "<path>".to_owned()
    } else {
        redact_paths(s, places)
    }
}

/// Whether `s` is a folder outside the places (`X:\...`, `X:/...`, `\\server\...`, one line), which goes whole.
fn lone_folder(s: &str, places: &[(String, &'static str)]) -> bool {
    let t = without_places(s, places);
    let c: Vec<char> = t.trim_start().chars().take(3).collect();
    let raw = matches!(c[..], [a, ':', '\\' | '/'] if a.is_ascii_alphabetic())
        || matches!(c[..], ['\\', '\\', a] if a.is_alphanumeric());
    raw && !t.contains('\n')
}

/// Every string in a JSON value without places ([`redact_paths`]): no name is looked for.
pub fn redact_json_paths(v: &mut Value, places: &[(String, &'static str)]) {
    redact_json_in(v, places, None, false);
}

fn redact_json_in(
    v: &mut Value,
    places: &[(String, &'static str)],
    scrub: Option<&crate::reports::Scrub>,
    free: bool,
) {
    let one = |s: &str| match scrub {
        Some(scrub) if free => redact(s, places, scrub),
        Some(scrub) if crate::reports::looks_like_a_place(s) && !s.contains(' ') => {
            // A lone path (`log`, `screenshots`): names glued inside it go too.
            redact(s, places, scrub)
        }
        _ => redact_paths(s, places),
    };
    match v {
        Value::String(s) if !free => {
            *s = match scrub {
                // A lone path with no space: names glued inside it go too.
                Some(_) if crate::reports::looks_like_a_place(s) && !s.contains(' ') => one(s),
                _ => structured(s, places),
            }
        }
        Value::String(s) => *s = one(s),
        Value::Array(a) => a
            .iter_mut()
            .for_each(|x| redact_json_in(x, places, scrub, free)),
        Value::Object(o) => {
            let old = std::mem::take(o);
            for (k, mut x) in old {
                let free = free || FREE_TEXT.contains(&k.as_str());
                if k == "settings"
                    && let Value::Object(m) = &mut x
                {
                    // A setting whose value is a folder (one the player typed, `D:\Captures\Robin Miller`) goes
                    // whole, as a structured field's does; the command line (a program and its switches) is text.
                    for (sk, sv) in m.iter_mut() {
                        if let Value::String(s) = sv
                            && sk != "command"
                            && lone_folder(s, places)
                        {
                            *s = "<path>".to_owned();
                        }
                    }
                }
                redact_json_in(&mut x, places, scrub, free);
                // The keys are the report's own names (`ram_growth_mb`) and the engine's modules: only one that
                // looks like a place is redacted, so that a user called Ram leaves `ram_growth_mb` alone.
                let k = if crate::reports::looks_like_a_place(&k) {
                    one(&k)
                } else {
                    k
                };
                o.insert(k, x);
            }
        }
        _ => {}
    }
}

/// The passes' strings redacted: free text by [`redact`] (what the game's log, the gate or the player wrote), the
/// rest by [`redact_paths`] (the launcher's own words, numbers and settings).
fn redact_passes(
    out: &mut [PassReport],
    pl: &[(String, &'static str)],
    scrub: &crate::reports::Scrub,
) {
    for p in out {
        if let Some(j) = p.summary.as_mut() {
            redact_json(j, pl, scrub);
        }
        p.played_with = redact_paths(&p.played_with, pl);
        for (k, v) in &mut p.settings {
            *v = if FREE_TEXT.contains(&k.as_str()) {
                redact(v, pl, scrub)
            } else {
                structured(v, pl)
            };
        }
        if let Some(f) = p.failed_english.as_mut() {
            *f = redact(f, pl, scrub);
        }
        if let Some(f) = p.figures.as_mut() {
            f.reasons = f.reasons.iter().map(|r| redact(r, pl, scrub)).collect();
            if let Some(t) = f.busiest_thread.as_mut() {
                *t = redact_paths(t, pl);
            }
        }
    }
}

/// The report's text and file, from passes already redacted ([`redact_passes`]): both lose this PC's places once
/// more (the PC's parts, the settings), never a name, so the report's own words stay whole whatever the user is
/// called.
fn finish(
    rep: &mut Report,
    sc: &scenario::Scenario,
    made: f64,
    engine: &str,
    save_sha: &str,
    pl: &[(String, &'static str)],
) -> Value {
    rep.text = redact_paths(&report_text(rep, made), pl);
    let mut j = report_json(rep, sc, made, engine, save_sha);
    redact_json_paths(&mut j, pl);
    j
}

/// The report file (`vicity-benchmark/1`): the PC, the scenario, and each pass with its figures and the gate's
/// summary of its run (what `vicity-gate compare` reads).
pub fn report_json(
    r: &Report,
    sc: &scenario::Scenario,
    made: f64,
    engine: &str,
    preset_sha: &str,
) -> Value {
    let passes: Vec<Value> = r
        .passes
        .iter()
        .map(|p| {
            json!({
                "pass": p.pass.name(),
                "comparable": p.comparable,
                "issues": p.issues.iter().map(|c| json!({"code": c, "text": issue_text(c)})).collect::<Vec<_>>(),
                "attempts": p.attempts,
                "played_with": p.played_with,
                "settings": p.settings.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect::<serde_json::Map<_, _>>(),
                "failed": p.failed_english,
                "result": p.figures,
                "summary": p.summary,
            })
        })
        .collect();
    json!({
        "schema": SCHEMA,
        "made": report::format_time(made),
        "vicity": { "version": r.version, "engine_sha256": engine },
        "pc": r.pc,
        "scenario": {
            "name": sc.name,
            "sha256": sha256_text(&sc.hashed_text()),
            "save": sc.save,
            "save_id": sc.save,
            "save_sha256": preset_sha,
            "measured_s": sc.nominal(),
        },
        "stopped": r.stopped,
        "restore_problems": r.restore_problems.len(),
        "passes": passes,
    })
}

/// The short text to paste (English: it is read by whoever it is pasted to).
// i18n-ignore-start: the report file's text (read by the developers)
pub fn report_text(r: &Report, made: f64) -> String {
    let mut t = String::new();
    let pc = &r.pc;
    t += &format!(
        "ViCity Benchmark {} (scenario bench, {SCHEMA}), {} UTC\n",
        r.version,
        report::format_time(made)
            .get(..16)
            .unwrap_or_default()
            .replace('T', " ")
    );
    t += &format!(
        "PC: {} ({} logical processors), {} {} GB{}, {} GB RAM, Windows {}{}\n",
        pc.cpu,
        pc.logical_processors,
        pc.gpu,
        pc.gpu_memory_gb,
        if pc.driver.is_empty() {
            String::new()
        } else {
            format!(" (driver {})", pc.driver)
        },
        pc.ram_gb,
        pc.windows,
        if pc.display.is_empty() {
            String::new()
        } else {
            format!(", display {}", pc.display)
        },
    );
    for p in &r.passes {
        let name = match p.pass {
            Pass::Standard => "Standard",
            Pass::Yours => "Your settings",
        };
        t += &format!("{name}: {}\n", p.played_with);
        match &p.figures {
            Some(f) => {
                t += &format!(
                    "  average {:.1} fps, median {:.1}, 1% low {:.1}, 0.1% low {:.1}; longest frame {:.1} ms, {} frames over 50 ms ({} frames, {:.0} s)\n",
                    f.fps_average,
                    f.fps_median,
                    f.low_1pct,
                    f.low_01pct,
                    f.longest_ms,
                    f.over_50,
                    f.frames,
                    f.seconds
                );
                let bound = match f.bound.as_deref() {
                    Some("gpu") => "GPU-bound",
                    Some("cpu") => "CPU-bound",
                    _ => "No clear limiting component",
                };
                t += &format!("  {bound}");
                if let Some(c) = f.gpu_3d_pct {
                    t += &format!(" (game GPU 3D {c:.0}%)");
                } else if let Some(c) = f.adapter_load_pct {
                    t += &format!(" (whole card {c:.0}%)");
                }
                if let (Some(th), Some(pct)) = (&f.busiest_thread, f.busiest_thread_pct) {
                    t += &format!(" · busiest thread {pct:.0}% of a core ({th})");
                }
                t += &format!(
                    "\n  Frame time in ms · P50 {:.1} · P95 {:.1} · P99 {:.1}",
                    f.ms_p50, f.ms_p95, f.ms_p99
                );
                if let Some(pct) = f.within_60hz_pct {
                    let value = if (99.95..100.0).contains(&pct) {
                        "<100".to_owned()
                    } else {
                        format!("{pct:.1}")
                    };
                    t += &format!(" · {value}% within 16.67 ms");
                }
                t += "\n";
                t += &format!(
                    "  memory: card {} MB, RAM {} MB; {}; {}\n",
                    f.vram_mb.map_or("-".into(), |v| format!("{v:.0}")),
                    f.ram_mb.map_or("-".into(), |v| format!("{v:.0}")),
                    if f.device_lost {
                        "DEVICE LOST"
                    } else {
                        "no device loss"
                    },
                    if f.crashed { "CRASHED" } else { "no crash" },
                );
            }
            None => {
                let why = match &p.failed_english {
                    Some(f) => f.as_str(),
                    None if p.issues.contains(&"no_world") => issue_text("no_world"),
                    None => "no frame was measured",
                };
                t += &format!("  no result: {why}\n");
            }
        }
        if p.comparable {
            t += &format!(
                "  comparable ({} run{})\n",
                p.attempts,
                if p.attempts == 1 { "" } else { "s" }
            );
        } else {
            let why: Vec<&str> = p.issues.iter().map(|c| issue_text(c)).collect();
            t += &format!("  NOT COMPARABLE: {}\n", why.join("; "));
        }
    }
    if r.stopped {
        t += "Stopped before the end.\n";
    }
    t
}
// i18n-ignore-end

/// Where the report goes: `%LOCALAPPDATA%\vicity\benchmark\<time>` (the install's `logs\` when there is none).
pub fn report_dir(root: &Path, stamp: &str) -> PathBuf {
    match std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        Some(l) => PathBuf::from(l)
            .join("vicity")
            .join("benchmark")
            .join(stamp),
        None => root.join("logs").join(format!("benchmark-{stamp}")),
    }
}

// ---------- the whole ----------

/// What a Benchmark would meet now, for the window before it starts.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// Why it cannot run (the player's words), if it cannot, apart from its save ([`Check::save_missing`]).
    pub problem: Option<String>,
    /// No compiled shaders yet: the first pass compiles them, and is run again.
    pub cold: bool,
    /// The Benchmark's save (its id in the saves catalogue, `chapter-3-car-service`).
    pub save: String,
    /// That save is not downloaded yet: the window offers its download.
    pub save_missing: bool,
}

pub fn check(root: &Path, hw: &Hardware, io: &Mutex<()>) -> Check {
    let choices = BTreeMap::new();
    let inp = start::Input {
        root,
        hw,
        detail_choices: &choices,
        io,
    };
    // The save on its own: the window offers its download, and shows any other problem beside it.
    let save = scenario().ok().and_then(|s| s.save);
    let save_missing = save
        .as_deref()
        .is_some_and(|s| !preset_zip(root, s).is_file());
    let save = save.unwrap_or_default();
    let problem = (|| -> R<()> {
        scenario()?;
        let saved = start::saved_settings(&inp)?;
        let game_dir = PathBuf::from(saved.get("GameDir"));
        let title = game::read_title(&game_dir)
            .filter(|t| !saved.get("GameDir").is_empty() && game_dir.join(&t.exe).is_file())
            .ok_or_else(|| tr!("start.pick_game_dir"))?;
        if !has_profile(root, &title.title_id) {
            return Err(tr!("bench.no_profile"));
        }
        if let Some(l) = save_link(root, &title.title_id) {
            return Err(tr!("bench.save_link", path = l.display()));
        }
        Ok(())
    })()
    .err();
    let cache = start::saved_settings(&inp)
        .map(|s| game::cache_dir(s.get("CacheDir")))
        .unwrap_or_else(|_| game::cache_dir(""));
    Check {
        problem,
        cold: !cache
            .join("pipelines")
            .join("created-pipelines.bin")
            .is_file(),
        save,
        save_missing,
    }
}

/// Runs the Benchmark: Standard, and Your settings when `yours`. Nothing is changed for good: everything a start
/// changes is put back before this returns (see [`Guard`]).
pub fn run(cx: &Ctx, yours: bool, on: &dyn Fn(&Progress)) -> R<Report> {
    let root = cx.root;
    let sc = scenario()?;
    if game::running() {
        return Err(tr!("main.close_game"));
    }
    if !root.join("bin").join("vicity-engine.exe").is_file() {
        return Err(tr!("start.no_engine", path = root.display()));
    }
    let choices = BTreeMap::new();
    let inp = start::Input {
        root,
        hw: cx.hw,
        detail_choices: &choices,
        io: cx.io,
    };
    let saved = start::saved_settings(&inp)?;
    let game_dir = PathBuf::from(saved.get("GameDir"));
    let title = game::read_title(&game_dir)
        .filter(|t| !saved.get("GameDir").is_empty() && game_dir.join(&t.exe).is_file())
        .ok_or_else(|| tr!("start.pick_game_dir"))?;
    let preset = sc.save.clone().unwrap_or_default();
    let zip = preset_zip(root, &preset);
    if !zip.is_file() {
        return Err(tr!("bench.no_preset", name = preset));
    }
    if !has_profile(root, &title.title_id) {
        return Err(tr!("bench.no_profile"));
    }
    if let Some(l) = save_link(root, &title.title_id) {
        return Err(tr!("bench.save_link", path = l.display()));
    }
    if tune::held_elsewhere(&root.join(crate::update::WORK).join("lock")) {
        return Err(tr!("bench.updating"));
    }
    let held = tune::lock(root).map_err(|_| tr!("bench.elsewhere"))?;
    // The saves' lock (the Saves page, Play, the classic launcher take it too), held to the end: nothing else changes
    // the saves while they are copied, played with and put back.
    let saves_held = match crate::saves::lock(root, &title.title_id) {
        Ok(l) => l,
        Err(e) => {
            drop(held);
            let _ = tune::let_go(root);
            return Err(e);
        }
    };
    if let Some(p) = tune::recover_held(root, game::running, Some(&title.title_id))
        && !p.is_empty()
    {
        drop(held);
        let _ = tune::let_go(root);
        return Err(tr!("tune.not_all_put_back", problems = p.join("\n")));
    }
    let passes: Vec<Pass> = if yours {
        vec![Pass::Standard, Pass::Yours]
    } else {
        vec![Pass::Standard]
    };
    let measure_s = sc.nominal() as u64;
    let say = |pass: Pass, index: usize, attempt: u32, phase: &'static str, secs: u64| {
        on(&Progress {
            pass,
            index,
            passes: passes.len(),
            attempt,
            phase,
            secs,
            measure_s,
        });
    };
    // A change of the saves cut short is finished or undone first: the guard copies the saves and puts that copy
    // back afterwards (a half-done change would come back with it).
    if let Err(e) = crate::saves::recover_under(&saves_held, root, &title.title_id) {
        drop(held);
        let _ = tune::let_go(root);
        return Err(e);
    }
    say(Pass::Standard, 0, 1, "copying", 0);
    let mut guard = match Guard::take(root, &tune::guarded()) {
        Ok(g) => g,
        Err(e) => {
            drop(held);
            let _ = tune::let_go(root);
            return Err(e);
        }
    };
    let live = std::env::temp_dir().join("vicity-bench-input.txt");
    let recorded = std::env::temp_dir().join("vicity-bench-recorded.txt");
    guard.note(None, Some(&live));
    let job = tune::Job::new();
    let stamp = start::stamp();
    let made = now_unix();
    let mut out: Vec<PassReport> = Vec::new();
    let mut stopped = false;
    let mut engine = String::new();
    // Each run's own data folder (the preset's save in a copy of the player's), kept after the last game is gone.
    let mut run_data: Vec<tune::RunData> = Vec::new();
    'passes: for (index, &pass) in passes.iter().enumerate() {
        let mut attempt = 0;
        // A second run of the pass under way: the first stays in the report until the second has ended.
        let mut retrying = false;
        loop {
            attempt += 1;
            if cx.stop.load(Ordering::SeqCst) {
                stopped = true;
                break 'passes;
            }
            // Told only when the phase or its second changes (the run looks ten times a second).
            let told = std::cell::Cell::new(("", u64::MAX));
            let say_run = |phase: &'static str, secs: u64| {
                if told.get() != (phase, secs) {
                    told.set((phase, secs));
                    say(pass, index, attempt, phase, secs);
                }
            };
            say_run("preparing", 0);
            let (made, english) = crate::i18n::with_english(|| {
                tune::RunData::make(root, &title.title_id, Some(&zip))
            });
            let r = match made {
                Ok(rd) => {
                    let dir = rd.dir().to_path_buf();
                    run_data.push(rd);
                    run_once(
                        cx,
                        &inp,
                        pass,
                        &sc,
                        &title,
                        &zip,
                        &mut guard,
                        &job,
                        &dir,
                        &live,
                        &recorded,
                        &say_run,
                        &saves_held,
                    )
                }
                Err(e) => Err((english.of(&e), e)),
            };
            let mut rep = PassReport {
                pass,
                comparable: false,
                issues: Vec::new(),
                attempts: attempt,
                played_with: String::new(),
                settings: Vec::new(),
                figures: None,
                failed: None,
                failed_english: None,
                summary: None,
            };
            match r {
                Err((english, shown)) => {
                    rep.failed = Some(shown);
                    rep.failed_english = Some(english);
                    rep.issues = vec!["no_frames"];
                    if retrying {
                        out.pop();
                    }
                    out.push(rep);
                    // A start that fails fails again: the passes end here.
                    break 'passes;
                }
                Ok(run) => {
                    say_run("judging", 0);
                    let _ = fs::create_dir_all(root.join("logs"));
                    let _ = fs::write(
                        root.join("logs")
                            .join(format!("benchmark-{stamp}-{}-{attempt}.log", pass.name())),
                        &run.log,
                    );
                    let s = summarise(&run.log, run.perf.as_deref(), sc.nominal());
                    let j = summary_json(&s);
                    if engine.is_empty() {
                        engine = s
                            .gate
                            .build
                            .get("vicity_sha256")
                            .cloned()
                            .unwrap_or_default();
                    }
                    let f = if run.stopped { None } else { figures(&s, &j) };
                    rep.issues = issues(
                        f.as_ref(),
                        run.stopped,
                        (pass == Pass::Standard).then(|| sc.nominal()),
                    );
                    if f.is_none() && !run.stopped {
                        // No frame to show: the world never drawn, or why the game went when it went by itself.
                        if run.no_world {
                            rep.issues.retain(|c| *c != "no_frames");
                            rep.issues.push("no_world");
                        }
                        rep.issues.extend(why_gone(&s));
                    }
                    rep.comparable = rep.issues.is_empty();
                    rep.played_with = run.started.summary.clone();
                    rep.settings = run.settings;
                    rep.figures = f;
                    rep.summary = Some(j);
                    // Still compiling or still loading: the next run finds both done.
                    let cold = !rep.issues.is_empty()
                        && rep.issues.iter().all(|c| matches!(*c, "shaders" | "short"));
                    let stop_now = run.stopped;
                    if stop_now && retrying {
                        // Stopped in the second run: the first one's figures stay, not comparable as they were.
                        stopped = true;
                        break 'passes;
                    }
                    if retrying {
                        out.pop();
                    }
                    out.push(rep);
                    if stop_now {
                        stopped = true;
                        break 'passes;
                    }
                    if cold && attempt < ATTEMPTS {
                        // The first run compiled or loaded what it drew: the pass again, the earlier one left out
                        // once the second has ended.
                        retrying = true;
                        continue;
                    }
                    break;
                }
            }
        }
    }
    let last = out.len().saturating_sub(1).min(passes.len() - 1);
    say(passes[last], last, 1, "restoring", 0);
    if let Ok(mut g) = cx.game.lock()
        && let Some(mut c) = g.take()
    {
        let _ = c.kill();
        let _ = c.wait();
    }
    job.end_all();
    drop(job);
    // What the runs wrote is kept (never put back over or dropped), whether or not a game runs now: theirs are gone.
    let mut restore_problems: Vec<String> =
        run_data.into_iter().flat_map(tune::RunData::keep).collect();
    restore_problems.extend(if game::running() {
        vec![tr!("bench.game_running")]
    } else {
        guard.restore()
    });
    drop(held);
    let _ = tune::let_go(root);
    let _ = fs::remove_file(&live);
    let _ = fs::remove_file(&recorded);

    // The report: nothing in it names this PC's folders, its user or itself. Free text loses the names too; what the
    // launcher and the gate write themselves loses places only, so that no name changes one of its words.
    let cache = game::cache_dir(saved.get("CacheDir"));
    let pl = places(root, &game_dir, &cache);
    let scrub = crate::reports::Scrub::from_env();
    redact_passes(&mut out, &pl, &scrub);
    let preset_sha = sha256(&zip);
    let dir = report_dir(root, &stamp);
    let mut rep = Report {
        passes: out,
        pc: pc(cx.hw),
        version: game::version(root),
        stopped,
        restore_problems,
        not_written: None,
        text: String::new(),
        dir: dir.display().to_string(),
    };
    let j = finish(&mut rep, &sc, made, &engine, &preset_sha, &pl);
    let written = fs::create_dir_all(&dir).and_then(|()| {
        fs::write(
            dir.join("report.json"),
            serde_json::to_string_pretty(&j).unwrap_or_default(),
        )?;
        fs::write(dir.join("report.txt"), rep.text.replace('\n', "\r\n"))
    });
    if let Err(e) = written {
        rep.not_written = Some(tr!("bench.not_written", path = dir.display(), error = e));
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc() -> scenario::Scenario {
        scenario().unwrap()
    }

    #[test]
    fn the_scenario_is_the_gates_and_its_settings_are_the_launchers() {
        let sc = sc();
        assert_eq!(sc.name, "bench");
        assert_eq!(sc.save.as_deref(), Some("chapter-3-car-service"));
        assert_eq!(sc.nominal(), 60.0);
        // Every setting the scenario pins is one the launcher has (an unknown one would be dropped unseen).
        for (k, _) in sc.set.iter() {
            assert!(
                launch::DEFAULTS.iter().any(|(d, _)| d == k),
                "{k} is not a launcher setting"
            );
        }
        for (k, _) in PINNED {
            assert!(launch::DEFAULTS.iter().any(|(d, _)| *d == k), "{k}");
        }
        let get = |k: &str| {
            sc.set
                .iter()
                .find(|(sk, _)| sk == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("Resolution"), Some("1080p"));
        assert_eq!(get("Upscaler"), Some("FSR"));
        assert_eq!(get("UpscaleQuality"), Some("Quality"));
        assert_eq!(get("FrameGen"), Some("Off"));
        assert_eq!(get("FrameRate"), Some("Uncapped"));
        assert_eq!(get("Profile"), Some("High end"));
        assert_eq!(get("Anisotropy"), Some("Auto"));
        for &key in launch::ADVANCED_DETAIL {
            assert_eq!(get(key), Some("default"), "{key}");
        }
        assert_eq!(get("Mods"), Some("Off"));
        assert_eq!(get("ModMenu"), Some("Off"));
    }

    fn settings(pairs: &[(&str, &str)]) -> Settings {
        let entries: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Settings::from_entries(&entries)
    }

    #[test]
    fn standard_takes_the_scenario_and_yours_keeps_the_players() {
        let sc = sc();
        let live = Path::new(r"C:\t\live.txt");
        let rec = Path::new(r"C:\t\rec.txt");
        let player = [
            ("Resolution", "1440p"),
            ("FrameGen", "FSR 2x"),
            ("Profile", "Low end"),
            ("Intro", "Play"),
            ("Anisotropy", "8x"),
            ("D_tex_lod_scale_global", "1.5"),
            ("Multiplayer", "On"),
            (
                "Extra",
                r"JAXE_CPU_PROFILE=1;input_script=C:\x.txt;VICITY_CAPTURE=C:\f;perf_log=0;bad name=1",
            ),
        ];
        let mut s = settings(&player);
        pass_settings(&mut s, Pass::Standard, &sc, live, rec);
        assert_eq!(s.get("Resolution"), "1080p");
        assert_eq!(s.get("FrameGen"), "Off");
        assert_eq!(s.get("Profile"), "High end");
        assert_eq!(s.get("Intro"), "Skip");
        assert_eq!(s.get("Anisotropy"), "Auto");
        assert_eq!(s.get("D_tex_lod_scale_global"), "default");
        assert_eq!(s.get("Multiplayer"), "Off");
        // The scenario's Extra is empty: only the run's switches.
        assert_eq!(
            s.get("Extra"),
            r"VICITY_INPUT_LIVE=C:\t\live.txt;VICITY_INPUT_RECORD=C:\t\rec.txt;VICITY_PERF_LOG=1"
        );
        let mut y = settings(&player);
        pass_settings(&mut y, Pass::Yours, &sc, live, rec);
        assert_eq!(y.get("Resolution"), "1440p");
        assert_eq!(y.get("FrameGen"), "FSR 2x");
        assert_eq!(y.get("Profile"), "Low end");
        assert_eq!(y.get("Intro"), "Skip");
        assert_eq!(y.get("Anisotropy"), "8x");
        assert_eq!(y.get("D_tex_lod_scale_global"), "1.5");
        assert_eq!(y.get("Multiplayer"), "Off");
        assert_eq!(y.get("Controls"), "Controller only");
        // The player's switches under the engine's names, a scripted pad and pictures out, the log on.
        assert_eq!(
            y.get("Extra"),
            r"VICITY_CPU_PROFILE=1;VICITY_INPUT_LIVE=C:\t\live.txt;VICITY_INPUT_RECORD=C:\t\rec.txt;VICITY_PERF_LOG=1"
        );
        let shown = shown_settings(&y, &sc);
        let get = |k: &str| {
            shown
                .iter()
                .find(|(sk, _)| sk == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("Extra"), Some("VICITY_CPU_PROFILE=1"));
        assert_eq!(get("Resolution"), Some("1440p"));
        assert_eq!(get("Intro"), Some("Skip"));
    }

    #[test]
    fn story_slots() {
        assert!(is_story_slot("SARC0000~f3a9b4e1a0576c96"));
        assert!(is_story_slot("SARC15~x"));
        assert!(!is_story_slot("SARC~x"));
        assert!(!is_story_slot("SARCx~"));
        assert!(!is_story_slot("Player~333dc56ddffd8ea0"));
        assert!(!is_story_slot("SettingsProfileSettings~0b4e"));
    }

    fn tmp(tag: &str) -> crate::fetch::TempDir {
        crate::fetch::TempDir::new(tag).unwrap()
    }

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn zip_of(at: &Path, files: &[(&str, &str)]) {
        use std::io::Write as _;
        let f = fs::File::create(at).unwrap();
        let mut z = zip::ZipWriter::new(f);
        for (name, text) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn the_preset_takes_the_story_slots_and_leaves_the_profile() {
        let t = tmp("bench-preset");
        let root = t.join("install");
        let sl = slot(&root, "7952987A");
        write(&sl.join("Player~1").join("v20").join("0"), "profile");
        write(&sl.join("SettingsProfileSettings~2").join("0"), "settings");
        write(&sl.join("SARC0000~old").join("0"), "old story");
        write(&sl.join("SARC0015~old").join("0"), "old story 15");
        assert!(has_profile(&root, "7952987A"));
        // Story slots there: refused, nothing deleted (the runs' copy is made without them).
        let early = t.join("early.zip");
        zip_of(&early, &[("saves/SARC0000~new/v1/0", "preset story")]);
        assert!(install_preset(&root.join("data"), "7952987A", &early).is_err());
        assert_eq!(
            fs::read_to_string(sl.join("SARC0000~old").join("0")).unwrap(),
            "old story"
        );
        fs::remove_dir_all(sl.join("SARC0000~old")).unwrap();
        fs::remove_dir_all(sl.join("SARC0015~old")).unwrap();
        let zip = t.join("chapter-3-car-service.zip");
        zip_of(
            &zip,
            &[
                ("saves/SARC0000~new/v1/0", "preset story"),
                ("saves/Player~preset/0", "the preset's profile"),
            ],
        );
        install_preset(&root.join("data"), "7952987A", &zip).unwrap();
        let mut names = dir_names(&sl);
        names.sort();
        assert_eq!(
            names,
            ["Player~1", "SARC0000~new", "SettingsProfileSettings~2"]
        );
        assert_eq!(
            fs::read_to_string(sl.join("SARC0000~new").join("v1").join("0")).unwrap(),
            "preset story"
        );
        assert_eq!(
            fs::read_to_string(sl.join("Player~1").join("v20").join("0")).unwrap(),
            "profile"
        );
        // A zip without story slots changes nothing.
        let empty = t.join("empty.zip");
        zip_of(&empty, &[("readme.txt", "x")]);
        assert!(install_preset(&root.join("data"), "7952987A", &empty).is_err());
        assert!(sl.join("SARC0000~new").is_dir());
        // No profile: refused before anything.
        assert!(!has_profile(&t.join("other"), "7952987A"));
    }

    /// A layer's frame line at `t` seconds past 2026-12-11 12:00:00 UTC.
    fn frame(t: f64, fps: f64, gpu_ms: f64, draws: u32) -> String {
        let base = 1_796_990_400.0; // 2026-12-11T12:00:00Z
        let at = report::format_time(base + t);
        format!(
            "{at}  INFO vicity_gpu::host: {fps:.1} fps, {:.2} ms/frame (1.00 ms preparing; {gpu_ms:.2} ms on the GPU), {draws} draws/frame; dropped per frame: 0 without a host pipeline (0 being made)",
            1000.0 / fps
        )
    }

    fn gate(t: f64, msg: &str) -> String {
        report::own_line(1_796_990_400.0 + t, msg)
    }

    /// A made-up run: menus, the play clock, 10 s of warm-up, a 60 s segment, the close.
    fn made_up_log(gpu_ms: f64, extra: &[(f64, &str)]) -> String {
        let mut lines = vec![gate(
            0.0,
            "run label=benchmark-standard seconds=60 scenario=bench",
        )];
        lines.push(gate(0.1, "build vicity_sha256=abc"));
        lines.push(gate(0.2, "setting gate.window=foreground"));
        for i in 0..5 {
            lines.push(frame(20.0 + i as f64 * 5.0, 60.0, 5.0, 30));
        }
        let mut t = 45.0;
        while t < 130.0 {
            lines.push(frame(t, 55.0, gpu_ms, 4000));
            t += 1.0;
        }
        lines.push(gate(47.0, "play clock starts at 47 s (2 frame lines in a row at 1000 draws or more, less those dropped)"));
        lines.push(gate(57.0, "segment spin starts"));
        lines.push(gate(117.0, "segment spin ends"));
        lines.push(gate(
            117.1,
            "measurement ends at 117.1 s: the scenario is done",
        ));
        lines.push(gate(
            117.2,
            "stop requested (the window's close) at 117.2 s: the scenario is done",
        ));
        for (at, m) in extra {
            lines.push(gate(*at, m));
        }
        lines.push(gate(130.5, "vicity-engine.exe exited with 0x00000000"));
        lines.sort();
        lines.join("\n") + "\n"
    }

    /// A made-up performance log: a row a second, 55 frames of 18.18 ms each, the card busy `busy` percent.
    fn made_up_perf(busy: f64, making_from: Option<f64>) -> String {
        let mut csv = String::from(
            "unix_ms,seconds,fps,present_p50_ms,present_p95_ms,present_p99_ms,present_max_ms,draws,process_cpu_pct,thread1,thread1_pct,submit_pct,ram_private_mb,vram_used_mb,vram_budget_mb,pipelines_making,card_busy_pct,presents_us\n",
        );
        for i in 40..131 {
            let t = 1_796_990_400.0 + i as f64;
            let presents = vec!["18182"; 55].join(" ");
            let making = making_from.is_some_and(|m| i as f64 >= m && (i as f64) < m + 5.0);
            csv += &format!(
                "{},{i},55,18.18,18.18,18.18,18.18,4000,20,thread 4242,71,30,7000,9500,15000,{},{busy},{presents}\n",
                (t * 1000.0) as u64,
                if making { 3 } else { 0 }
            );
        }
        csv
    }

    #[test]
    fn a_cpu_limit_requires_joint_readings_inside_the_measured_rows() {
        let mut rows = perf::parse(&made_up_perf(100.0, None)).unwrap();
        for (i, r) in rows.iter_mut().take(6).enumerate() {
            r.gpu_3d_pct = (i < 3).then_some(60.0);
            r.thread_pct = if i < 3 { 40.0 } else { 99.0 };
        }
        let limit = |v: &[perf::Row]| limiting_component(&v[..6].iter().collect::<Vec<_>>());
        assert_eq!(limit(&rows), None);
        for r in &mut rows[..4] {
            r.gpu_3d_pct = Some(61.0);
            r.thread_pct = 98.0;
        }
        assert_eq!(limit(&rows), Some("cpu"));
        for r in &mut rows[1..6] {
            r.gpu_3d_pct = Some(0.0);
            r.thread_pct = 98.0;
        }
        assert_eq!(limit(&rows), None);
        rows[0].draws_before = Some(0.0);
        assert!(!board::in_world(&rows[0], 1000.0));
    }

    #[test]
    fn a_made_up_run_reads_as_the_gate_reads_it() {
        let log = made_up_log(17.5, &[]);
        let csv = made_up_perf(98.0, None)
            .replace(
                "card_busy_pct,presents_us",
                "card_busy_pct,gpu_3d_pct,presents_us",
            )
            .replace(",0,98,18182", ",0,98,96,18182");
        let s = summarise(&log, Some(&csv), 60.0);
        let j = summary_json(&s);
        assert_eq!(j["schema"], "vicity-gate-summary/1");
        assert_eq!(s.verdict.name(), "PASS", "{:?}", s.reasons);
        let f = figures(&s, &j).unwrap();
        assert_eq!(f.verdict, "PASS");
        assert_eq!(f.fps_median, 55.0);
        assert_eq!(f.fps_average, 55.0);
        assert_eq!(f.low_1pct, 55.0);
        assert_eq!(f.longest_ms, 18.2);
        assert_eq!(f.over_50, 0);
        assert_eq!(f.bound.as_deref(), Some("gpu"));
        assert_eq!(f.card_busy_pct, Some(98.0));
        assert_eq!(f.gpu_3d_pct, Some(96.0));
        assert_eq!(f.adapter_load_pct, None);
        let all_card = csv.replace("gpu_3d_pct", "adapter_load_pct");
        let a = summarise(&log, Some(&all_card), 60.0);
        let card = figures(&a, &summary_json(&a)).unwrap();
        assert_eq!(card.adapter_load_pct, Some(96.0));
        assert_eq!(card.gpu_3d_pct, None);
        assert_eq!(card.bound, None);
        assert_eq!(f.within_60hz_pct, Some(0.0));
        assert_eq!((f.ms_p50, f.ms_p95, f.ms_p99), (18.2, 18.2, 18.2));
        assert_eq!(f.busiest_thread.as_deref(), Some("thread 4242"));
        assert_eq!(f.busiest_thread_pct, Some(71.0));
        assert_eq!(f.vram_mb, Some(9500.0));
        assert_eq!(f.ram_mb, Some(7000.0));
        assert!(!f.device_lost && !f.crashed && !f.touched);
        assert_eq!(f.shader_seconds, 0);
        assert!(issues(Some(&f), false, Some(60.0)).is_empty());
        // The same as the gate's own report of the same log (`vicity-gate report`): one judge.
        let again = summarise(&log, Some(&csv), 60.0);
        assert_eq!(summary_json(&again), j);
        // No GPU reading or a low load alone cannot identify the limiter.
        for data in [
            made_up_perf(100.0, None),
            csv.replace(",98,96,", ",100,61,"),
        ] {
            let s = summarise(&log, Some(&data), 60.0);
            assert!(figures(&s, &summary_json(&s)).unwrap().bound.is_none());
        }
        let cpu = csv
            .replace(",98,96,", ",100,61,")
            .replace("thread 4242,71,", "thread 4242,98,");
        let silent = summarise(&log, Some(&cpu.replace(",100,61,", ",100,0,")), 60.0);
        let missing = figures(&silent, &summary_json(&silent)).unwrap();
        assert_eq!(missing.gpu_3d_pct, None);
        assert_eq!(missing.bound, None);
        let s = summarise(&log, Some(&cpu), 60.0);
        assert_eq!(
            figures(&s, &summary_json(&s)).unwrap().bound.as_deref(),
            Some("cpu")
        );
        // Old logs' time waiting for the GPU is not its execution time.
        let no_busy = made_up_perf(98.0, None)
            .replace(",card_busy_pct", ",other")
            .replace(",98,", ",x,");
        let s = summarise(&made_up_log(8.0, &[]), Some(&no_busy), 60.0);
        let f = figures(&s, &summary_json(&s)).unwrap();
        assert_eq!(f.card_busy_pct, None);
        assert_eq!(f.bound, None);
    }

    #[test]
    fn shaders_device_loss_and_a_person_make_it_not_comparable() {
        let s = summarise(
            &made_up_log(17.5, &[]),
            Some(&made_up_perf(98.0, Some(70.0))),
            60.0,
        );
        let f = figures(&s, &summary_json(&s)).unwrap();
        assert_eq!(f.shader_seconds, 5);
        assert_eq!(issues(Some(&f), false, Some(60.0)), ["shaders"]);
        // A city still streaming in: the board left a third of the scene out.
        let mut thin = f.clone();
        thin.shader_seconds = 0;
        thin.seconds = 38.0;
        assert_eq!(issues(Some(&thin), false, Some(60.0)), ["short"]);
        // Not on Your settings: a city can be loaded and still draw little.
        assert!(issues(Some(&thin), false, None).is_empty());
        thin.seconds = 58.0;
        assert!(issues(Some(&thin), false, Some(60.0)).is_empty());
        let log = made_up_log(
            17.5,
            &[(
                80.0,
                "person input: 4 steps by a person on the pad, 3 of them inside segments",
            )],
        );
        let s = summarise(&log, Some(&made_up_perf(98.0, None)), 60.0);
        let f = figures(&s, &summary_json(&s)).unwrap();
        assert!(f.touched);
        assert!(issues(Some(&f), false, Some(60.0)).contains(&"touched"));
        let log = made_up_log(
            17.5,
            &[(
                90.0,
                "device-loss stop: the host GPU device was removed at 90 s",
            )],
        );
        let s = summarise(&log, Some(&made_up_perf(98.0, None)), 60.0);
        let f = figures(&s, &summary_json(&s)).unwrap();
        assert!(f.device_lost);
        assert!(issues(Some(&f), false, Some(60.0)).contains(&"device_lost"));
        assert_eq!(issues(None, true, Some(60.0)), ["stopped"]);
        // A game that went by itself (here: ended from outside) before there was anything to show.
        let gone = made_up_log(
            17.5,
            &[(80.0, "ended by itself at 80 s, before the gate's stop")],
        );
        assert_eq!(why_gone(&summarise(&gone, None, 60.0)), ["crashed"]);
        assert!(why_gone(&summarise(&made_up_log(17.5, &[]), None, 60.0)).is_empty());
        assert_eq!(issues(None, false, Some(60.0)), ["no_frames"]);
    }

    #[test]
    fn nothing_personal_is_left_in_a_report() {
        let pl = vec![
            (r"D:\Games\ViCity\install".to_owned(), "<install>"),
            (
                r"C:\Users\Alice Smith\AppData\Local".to_owned(),
                "<localappdata>",
            ),
            (r"C:\Users\Alice Smith".to_owned(), "<home>"),
        ];
        let mut pl = pl;
        pl.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        let scrub = crate::reports::Scrub::for_test("alice", "ALICE-PC");
        let text = r"VICITY_DATA_DIR=d:\games\vicity\install\data; cache C:\Users\Alice Smith\AppData\Local\vicity\cache; E:\Other\thing.txt and \\nas\share\x; user alice on alice-pc at 192.168.1.20; D:/Games/ViCity/install/logs";
        let out = redact(text, &pl, &scrub);
        assert_eq!(
            out,
            r"VICITY_DATA_DIR=<install>\data; cache <localappdata>\vicity\cache; <path> and <path>; user user on user-pc at <ip>; <install>/logs"
        );
        // Inside JSON: every string and key.
        let mut j = json!({
            "log": r"C:\Users\Alice Smith\x.log",
            "settings": { r"D:\Games\ViCity\install": [r"VICITY_GAME_DIR=F:\Games\Title"] },
        });
        redact_json(&mut j, &pl, &scrub);
        let s = j.to_string();
        assert!(!s.to_lowercase().contains("alice"), "{s}");
        assert!(!s.contains(r":\\"), "{s}");
        assert!(s.contains("<home>"), "{s}");
        assert!(s.contains("<install>"), "{s}");
        // Short names only as words: the report's own words stay whole.
        let scrub = crate::reports::Scrub::for_test("Ian", "BEN-PC");
        assert_eq!(
            redact(
                "vicity-benchmark/1 median standard; ian on ben-pc, Ian's",
                &[],
                &scrub
            ),
            "vicity-benchmark/1 median standard; user on pc, user's"
        );
        // Inside places a name goes even when glued to more letters; hashes and the report's keys stay whole.
        let scrub = crate::reports::Scrub::for_test("robin", "DESKTOP-1");
        let out = redact(
            r"mods in D:\My Games\robin1 mods\x, robinson@mail.example, https://example.com/u/robin2/",
            &[],
            &scrub,
        );
        assert!(!out.to_lowercase().contains("robin"), "{out}");
        let scrub = crate::reports::Scrub::for_test("Ed", "RAM");
        assert_eq!(
            redact("sha256=ab12ed34 ed", &[], &scrub),
            "sha256=ab12ed34 user"
        );
        // Names go from free text only (the log's messages): the summary's own words stay whole.
        let mut j = json!({ "ram_growth_mb": 1.0, "board": { "min_draws": 2 }, "who": "ram", "messages": [{ "text": "ram" }] });
        redact_json(&mut j, &[], &scrub);
        assert_eq!(
            j,
            json!({ "ram_growth_mb": 1.0, "board": { "min_draws": 2 }, "who": "ram", "messages": [{ "text": "pc" }] })
        );
        // The summary's settings are free text (a name typed into an Advanced switch goes); their keys stay.
        let scrub = crate::reports::Scrub::for_test("Robin Miller", "DESKTOP-1");
        let pl = vec![(r"D:\Games\ViCity\install".to_owned(), "<install>")];
        let mut j = json!({
            "settings": {
                "VICITY_SOMETHING": "robin miller",
                "VICITY_UPSCALER": "fsr",
                "game.k": "Robin Miller's",
                "VICITY_CAPTURE": r"D:\Captures\Robin Miller",
                "VICITY_LOGS": r"D:\Games\ViCity\install\logs",
                "command": r"E:\Games\x.exe --res 1080",
            },
            "log": r"E:\Users\Robin Miller",
            "out": r"\\nas\share\Robin Miller",
            "dir": r"D:\Games\ViCity\install\logs",
            "scene": "spin camera",
        });
        redact_json(&mut j, &pl, &scrub);
        assert_eq!(
            j,
            json!({
                "settings": {
                    "VICITY_SOMETHING": "user",
                    "VICITY_UPSCALER": "fsr",
                    "game.k": "user's",
                    "VICITY_CAPTURE": "<path>",
                    "VICITY_LOGS": r"<install>\logs",
                    "command": "<path> --res 1080",
                },
                // A field that is only a folder goes whole: no last word of it is left.
                "log": "<path>",
                "out": "<path>",
                "dir": r"<install>\logs",
                "scene": "spin camera",
            })
        );
        let mut j = json!({ "log": r"E:/Users/Robin Miller", "sentence": r"saved E:\x y" });
        redact_json_paths(&mut j, &pl);
        assert_eq!(j, json!({ "log": "<path>", "sentence": "saved <path> y" }));
        assert_eq!(structured(r"E:\Users\Robin Miller", &pl), "<path>");
        assert_eq!(
            structured(r"D:\Games\ViCity\install\x y", &pl),
            r"<install>\x y"
        );
    }

    #[cfg(windows)]
    fn junction(link: &Path, to: &Path) {
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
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
    fn a_save_reached_through_a_link_inside_saves_is_left_alone() {
        let t = tmp("bench-link");
        let root = t.join("install");
        let saves = root.join("data").join("7952987A").join("saves");
        let sl = slot(&root, "7952987A");
        let below = sl.strip_prefix(&saves).unwrap().to_path_buf();
        // The player's save on another drive, `saves` a junction to it: the guard takes it whole.
        let away = t.join("away");
        write(&away.join(&below).join("Player~1").join("0"), "profile");
        write(
            &away.join(&below).join("SARC0000~mine").join("0"),
            "my story",
        );
        fs::create_dir_all(saves.parent().unwrap()).unwrap();
        junction(&saves, &away);
        assert_eq!(save_link(&root, "7952987A"), None);
        fs::remove_dir(&saves).unwrap();
        // A junction below `saves`: what the guard would not copy, so nothing is touched.
        let top = below.components().next().unwrap();
        fs::create_dir_all(&saves).unwrap();
        junction(&saves.join(top), &away.join(top));
        assert_eq!(save_link(&root, "7952987A"), Some(saves.join(top)));
        let zip = t.join("chapter-3-car-service.zip");
        zip_of(&zip, &[("saves/SARC0000~new/v1/0", "preset story")]);
        assert!(install_preset(&root.join("data"), "7952987A", &zip).is_err());
        assert_eq!(
            fs::read_to_string(away.join(&below).join("SARC0000~mine").join("0")).unwrap(),
            "my story"
        );
        fs::remove_dir(saves.join(top)).unwrap();
        // A link deeper inside a story slot: it would go with the slot, and the guard's copy has none to put back.
        let deep = sl.join("SARC0000~x").join("v1").join("deep");
        fs::create_dir_all(deep.parent().unwrap()).unwrap();
        junction(&deep, &away);
        assert_eq!(save_link(&root, "7952987A"), Some(deep.clone()));
        assert!(install_preset(&root.join("data"), "7952987A", &zip).is_err());
        assert!(deep.join(&below).is_dir());
        fs::remove_dir(&deep).unwrap();
        // One inside another folder of the slot is not touched by the preset, and is no reason to refuse.
        let other = sl.join("Player~1").join("deep");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        junction(&other, &away);
        assert_eq!(save_link(&root, "7952987A"), None);
        fs::remove_dir(&other).unwrap();
    }

    fn sample() -> Report {
        let f = Figures {
            verdict: "PASS".into(),
            seconds: 60.0,
            frames: 3300,
            fps_average: 55.9,
            fps_median: 55.6,
            low_1pct: 43.0,
            low_01pct: 38.2,
            longest_ms: 61.0,
            over_50: 1,
            bound: Some("gpu".into()),
            card_busy_pct: Some(97.0),
            gpu_3d_pct: Some(95.0),
            adapter_load_pct: None,
            ms_p50: 17.9,
            ms_p95: 21.3,
            ms_p99: 23.3,
            within_60hz_pct: Some(31.5),
            gpu_ms: Some(16.2),
            frame_ms: Some(17.9),
            busiest_thread: Some("thread 1234".into()),
            busiest_thread_pct: Some(62.0),
            vram_mb: Some(9800.0),
            ram_mb: Some(7100.0),
            ..Figures::default()
        };
        Report {
            passes: vec![
                PassReport {
                    pass: Pass::Standard,
                    comparable: true,
                    issues: vec![],
                    attempts: 1,
                    played_with: "High end | Series X, 1080p, FSR Quality, Uncapped fps".into(),
                    settings: vec![("Resolution".into(), "1080p".into())],
                    figures: Some(f),
                    failed: None,
                    failed_english: None,
                    summary: Some(json!({"schema": "vicity-gate-summary/1", "verdict": "PASS"})),
                },
                PassReport {
                    pass: Pass::Yours,
                    comparable: false,
                    issues: vec!["shaders"],
                    attempts: 2,
                    played_with: "x".into(),
                    settings: vec![],
                    figures: None,
                    failed: None,
                    failed_english: None,
                    summary: None,
                },
            ],
            pc: Pc {
                cpu: "AMD Ryzen 7 9800X3D 8-Core Processor".into(),
                logical_processors: 16,
                gpu: "AMD Radeon RX 9070 XT".into(),
                gpu_memory_gb: 16,
                driver: "32.0.21025.10016".into(),
                ram_gb: 32,
                windows: "10.0.26300.0".into(),
                display: "2560x1440 165 Hz".into(),
            },
            version: "2026.12.11.2".into(),
            stopped: false,
            restore_problems: vec![],
            not_written: None,
            text: String::new(),
            dir: String::new(),
        }
    }

    #[test]
    fn names_go_from_free_text_only() {
        // A user called "pass" on a PC called "AMD": the report's own words and the PC's parts stay whole.
        let scrub = crate::reports::Scrub::for_test("pass", "AMD");
        let pl = vec![(r"C:\Users\pass".to_owned(), "<home>")];
        let mut r = sample();
        r.passes[1].failed_english =
            Some(r"boot timeout: pass left C:\Users\pass\x.log at 10.0.0.2".into());
        r.passes[0].settings = vec![
            ("Extra".into(), "-name=pass".into()),
            ("Upscaler".into(), "pass".into()),
        ];
        r.passes[0].summary = Some(json!({
            "schema": "vicity-gate-summary/1",
            "verdict": "PASS",
            "log": r"C:\Users\pass\logs\run.log",
            "identity": { "label": "pass" },
            "messages": [{ "module": "pass", "text": "pass joined from AMD at 192.168.0.4" }],
            "exit": { "stop": "pass stopped it", "code": "0x00000000" },
        }));
        r.passes[0].figures.as_mut().unwrap().reasons = vec!["pass was slow".into()];
        redact_passes(&mut r.passes, &pl, &scrub);
        let sc = sc();
        let j = finish(&mut r, &sc, 1_796_990_400.0, "abc", "def", &pl);
        let p0 = &j["passes"][0];
        assert_eq!(j["schema"], SCHEMA);
        assert_eq!(p0["pass"], "standard");
        assert_eq!(j["pc"]["cpu"], "AMD Ryzen 7 9800X3D 8-Core Processor");
        assert_eq!(j["pc"]["gpu"], "AMD Radeon RX 9070 XT");
        assert_eq!(p0["summary"]["verdict"], "PASS");
        assert_eq!(p0["summary"]["identity"]["label"], "pass");
        assert_eq!(p0["summary"]["messages"][0]["module"], "pass");
        assert_eq!(p0["summary"]["log"], r"<home>\logs\run.log");
        assert_eq!(
            p0["summary"]["messages"][0]["text"],
            "user joined from pc at <ip>"
        );
        assert_eq!(p0["summary"]["exit"]["stop"], "user stopped it");
        assert_eq!(p0["settings"]["Extra"], "-name=user");
        assert_eq!(p0["settings"]["Upscaler"], "pass");
        assert_eq!(p0["result"]["reasons"][0], "user was slow");
        assert_eq!(
            j["passes"][1]["failed"],
            r"boot timeout: user left <home>\x.log at <ip>"
        );
        assert!(r.text.contains("PC: AMD Ryzen 7"), "{}", r.text);
        assert!(r.text.contains("\nStandard: High end"), "{}", r.text);
        assert!(
            r.text
                .contains(r"no result: boot timeout: user left <home>\x.log at <ip>"),
            "{}",
            r.text
        );
        // A name with a space in it, and a folder with spaces in its names.
        let scrub = crate::reports::Scrub::for_test("Robin Miller", "DESKTOP-1");
        assert_eq!(
            redact("by Robin Miller, robin miller's", &[], &scrub),
            "by user, user's"
        );
        assert_eq!(
            redact(r"at E:\Robin Miller Stuff\x now; F:\a b c", &[], &scrub),
            "at <path> now; <path> b c"
        );
        assert_eq!(
            other_paths(r"in E:\Robin Miller Stuff\x now, \\nas\My Share\y z"),
            "in <path> now, <path> z"
        );
        assert_eq!(other_paths("E:/a b/c d"), "<path> d");
        assert_eq!(
            other_paths(r"at C:\Program Files (x86)\Steam\userdata\1234\cfg, then (see D:\x) more"),
            "at <path>, then (see <path>) more"
        );
    }

    #[test]
    fn a_world_never_drawn_is_said_so() {
        let mut r = sample();
        r.passes[1].issues = vec!["no_world"];
        let t = report_text(&r, 1_796_990_400.0);
        assert!(t.contains("no result: the world was never detected"), "{t}");
        assert!(
            t.contains("NOT COMPARABLE: the world was never detected"),
            "{t}"
        );
    }

    #[test]
    fn the_report_files() {
        let r = sample();
        let made = 1_796_990_400.0;
        let t = report_text(&r, made);
        assert!(t.starts_with("ViCity Benchmark 2026.12.11.2 (scenario bench, vicity-benchmark/1), 2026-12-11 12:00 UTC\n"), "{t}");
        assert!(t.contains("average 55.9 fps, median 55.6, 1% low 43.0, 0.1% low 38.2; longest frame 61.0 ms, 1 frames over 50 ms"), "{t}");
        assert!(
            t.contains("GPU-bound (game GPU 3D 95%) · busiest thread 62% of a core (thread 1234)"),
            "{t}"
        );
        assert!(
            t.contains("P50 17.9 · P95 21.3 · P99 23.3 · 31.5% within 16.67 ms"),
            "{t}"
        );
        assert!(
            t.contains("NOT COMPARABLE: shaders were still being compiled"),
            "{t}"
        );
        let sc = sc();
        let j = report_json(&r, &sc, made, "abc", "def");
        assert_eq!(j["schema"], SCHEMA);
        assert_eq!(j["passes"][0]["pass"], "standard");
        assert_eq!(j["passes"][0]["summary"]["schema"], "vicity-gate-summary/1");
        assert_eq!(j["passes"][1]["issues"][0]["code"], "shaders");
        assert_eq!(j["pc"]["logical_processors"], 16);
        assert_eq!(j["scenario"]["sha256"], sha256_text(&sc.hashed_text()));
        assert_eq!(j["scenario"]["save_id"], "chapter-3-car-service");
        // `vicity-gate compare` reads the pass's summary out of it.
        let as_gate = vicity_gate::json::Json::parse(&j.to_string()).unwrap();
        let summary = vicity_gate::compare::summary_of("report.json", as_gate, None).unwrap();
        assert_eq!(summary.get("verdict").and_then(|v| v.str()), Some("PASS"));
    }

    #[test]
    fn the_tail_reads_whole_lines() {
        let t = tmp("bench-tail");
        let p = t.join("log.err");
        fs::write(&p, "one\r\ntw").unwrap();
        let mut tail = Tail::new(p.clone());
        assert_eq!(tail.lines(), ["one"]);
        use std::io::Write as _;
        fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(b"o\nthree\n")
            .unwrap();
        assert_eq!(tail.lines(), ["two", "three"]);
        assert!(tail.lines().is_empty());
    }
}
