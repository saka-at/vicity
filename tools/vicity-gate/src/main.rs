//! `vicity-gate`: a run's log judged (`report`) and runs compared (`compare`), plus offline suites (`suite`).
//! `tools/gate/gate.ps1` makes the runs; tools/gate/README.md.
//!
//! ```text
//! vicity-gate report <log> [--json <out>] [--perf <perf.csv>] [--min-play-s <n>] [--skip-s <n>] [--max-gap-s <n>]
//!                        [--min-p5-fps <n>] [--min-draws <n>] [--allow-unrequested-exit] [--allow-memory-stop]
//!                        [--allow-unconfirmed-world]
//! vicity-gate perf <perf.csv> [--json <out>] [--mark <n>] [--min-draws <n>]
//! vicity-gate compare <a1.json> <b1.json> [<a2.json> <b2.json> ...] [--json <out>]
//!                        [--intended <build|NAME,...>] [--allow-fail] [--allow-other-adapters] [--force]
//!                        [--other-pc] [--pass <standard|yours>] [--min-pairs <n>] [--allow-multi-day]
//!                        [--utc-offset <+HH:MM|-HH:MM>]
//! vicity-gate suite check <definition> <set> [--json <out>]
//! vicity-gate suite compare <definition> <A> <B> [--json <out>]
//! ```
//!
//! `report` ends with 0 for PASS, 2 for FAIL, 3 for ERROR; `compare` with 0,
//! or 2 when it refuses; `perf` (the leaderboard figures of a performance
//! log alone, a run by hand) with 0, or 2 when it has no frames to tell. 1: the command itself failed (a file that cannot be
//! read, a bad argument). Suites return 0 for complete and 2 for incomplete.

use vicity_gate::{board, compare, json, perf, report};

use std::path::{Path, PathBuf};

const USAGE: &str = "\
vicity-gate report <log> [--json <out>] [--perf <perf.csv>] [--min-play-s <n>] [--skip-s <n>] [--max-gap-s <n>] [--min-p5-fps <n>]
                 [--min-draws <n>] [--allow-unrequested-exit] [--allow-memory-stop] [--allow-unconfirmed-world]
vicity-gate perf <perf.csv> [--json <out>] [--mark <n>] [--min-draws <n>]
vicity-gate compare <a1.json> <b1.json> [<a2.json> <b2.json> ...] [--json <out>] [--intended <build|NAME,...>]
                 [--allow-fail] [--allow-other-adapters] [--force] [--other-pc] [--pass <standard|yours>] [--min-pairs <n>]
                 [--allow-multi-day] [--utc-offset <+HH:MM|-HH:MM>]
  (a winner needs at least 3 independent pairs, or --min-pairs (more), in play clock order blocks of two runs with one A
  and one B each (A B A B, A B B A ...), all from one calendar day of this PC's time zone (or of --utc-offset) unless
  --allow-multi-day; a file may be a launcher Benchmark report: the summary of its pass, standard unless --pass names another)
vicity-gate suite check <definition> <set> [--json <out>]
vicity-gate suite compare <definition> <A> <B> [--json <out>]
report: PASS 0, FAIL 2, ERROR 3. compare: 0, or 2 for refusal or --force. perf: 0, or 2 with no frames.
suite: complete 0, incomplete 2. See tools/vicity-gate/SUITES.md.
tools/gate/README.md";

/// The source tree's marker (vicity-core policy.rs): nothing that holds game
/// data, a run's log or its summary among it, is written below it.
const ROOT_MARKER: &str = ".vicity-root";
/// Its name before the rename to ViCity (older trees, upstream's).
const OLD_ROOT_MARKER: &str = ".jaxe-root";

/// Refuses a path inside the source tree: a summary names the run's files
/// and settings and quotes its log.
fn outside_repo(path: &Path) -> Result<(), String> {
    let full = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match full.ancestors().skip(1).find(|d| d.join(ROOT_MARKER).is_file() || d.join(OLD_ROOT_MARKER).is_file()) {
        Some(root) => Err(format!(
            "{} is inside the source tree ({}): a run's summary is not written there",
            path.display(),
            root.display()
        )),
        None => Ok(()),
    }
}

fn write_json(path: &Path, value: &json::Json) -> Result<(), String> {
    outside_repo(path)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    std::fs::write(path, value.pretty()).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// The command line after the subcommand: the files, `--name` switches and
/// `--name value` (or `--name=value`) options.
struct Args {
    files: Vec<PathBuf>,
    switches: Vec<String>,
    options: Vec<(String, String)>,
}

impl Args {
    fn read(args: &[String], switches: &[&str], options: &[&str]) -> Result<Args, String> {
        let mut out = Args { files: Vec::new(), switches: Vec::new(), options: Vec::new() };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let Some(name) = a.strip_prefix("--") else {
                out.files.push(PathBuf::from(a));
                continue;
            };
            let (name, inline) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (name, None),
            };
            if switches.contains(&name) && inline.is_none() {
                out.switches.push(name.to_owned());
            } else if options.contains(&name) {
                let value = match inline {
                    Some(v) => v,
                    None => it.next().ok_or(format!("--{name} needs a value"))?.clone(),
                };
                if value.is_empty() || value.starts_with("--") {
                    return Err(format!("--{name} needs a value, got '{value}'"));
                }
                out.options.push((name.to_owned(), value));
            } else {
                return Err(format!("unknown argument --{name}"));
            }
        }
        Ok(out)
    }

    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }

    fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// A number that is finite and not below `least`.
    fn number(&self, name: &str, least: f64) -> Result<Option<f64>, String> {
        let Some(text) = self.option(name) else { return Ok(None) };
        match text.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && v >= least => Ok(Some(v)),
            _ => Err(format!("--{name} {text}: a number, at least {least}")),
        }
    }
}

fn run_report(args: &[String]) -> Result<i32, String> {
    let a = Args::read(
        args,
        &["allow-unrequested-exit", "allow-memory-stop", "allow-unconfirmed-world"],
        &["json", "min-play-s", "skip-s", "max-gap-s", "min-p5-fps", "perf", "min-draws"],
    )?;
    let [log] = a.files.as_slice() else {
        return Err(format!("report takes one log ({} given)", a.files.len()));
    };
    let min_p5_fps = a.number("min-p5-fps", 0.0)?;
    if min_p5_fps == Some(0.0) {
        return Err("--min-p5-fps 0: a frame rate above 0".into());
    }
    let thresholds = report::Thresholds {
        min_play_s: a.number("min-play-s", 0.0)?.unwrap_or(report::MIN_PLAY_S),
        min_p5_fps,
        skip_s: a.number("skip-s", 0.0)?.unwrap_or(0.0),
        max_gap_s: a.number("max-gap-s", 0.0)?.unwrap_or(report::MAX_FRAME_GAP_S),
        min_draws: a.number("min-draws", 0.0)?.unwrap_or(report::SUSTAINED_DRAWS),
        require_gate_stop: !a.has("allow-unrequested-exit"),
        fail_on_memory_stop: !a.has("allow-memory-stop"),
        fail_on_unconfirmed_world: !a.has("allow-unconfirmed-world"),
    };
    let bytes = std::fs::read(log).map_err(|e| format!("reading {}: {e}", log.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut summary = report::summarise(&log.display().to_string(), &text, &thresholds);
    // The layer's performance log of the run, a row a second: numbers by the second beside the log's.
    if let Some(csv) = a.option("perf") {
        // (One that cannot be read costs the numbers by the second, not the report.)
        match std::fs::read(csv).map_err(|e| e.to_string()).and_then(|bytes| perf::parse(&String::from_utf8_lossy(&bytes))) {
            Ok(rows) => summary.perf = rows,
            Err(e) => eprintln!("vicity-gate: no numbers by the second, {csv}: {e}"),
        }
    }
    print!("{}", summary.text());
    if let Some(out) = a.option("json") {
        write_json(Path::new(out), &summary.to_json())?;
        println!("summary      {out}");
    }
    Ok(summary.verdict.exit_code())
}

/// The leaderboard figures of a performance log alone: the whole log, or
/// the rows of one mark (Ctrl+F3: `--mark 1`, the rows between the first
/// mark and the second), less the seconds under `--min-draws`.
fn run_perf(args: &[String]) -> Result<i32, String> {
    let a = Args::read(args, &[], &["json", "mark", "min-draws"])?;
    let [csv] = a.files.as_slice() else {
        return Err(format!("perf takes one performance log ({} given)", a.files.len()));
    };
    let bytes = std::fs::read(csv).map_err(|e| format!("reading {}: {e}", csv.display()))?;
    let rows = perf::parse(&String::from_utf8_lossy(&bytes))?;
    let min_draws = a.number("min-draws", 0.0)?.unwrap_or(report::SUSTAINED_DRAWS);
    let mark = match a.number("mark", 0.0)? {
        Some(m) if m.fract() == 0.0 && m <= f64::from(u32::MAX) => Some(m as u32),
        Some(m) => return Err(format!("--mark {m}: a whole number")),
        None => None,
    };
    let picked: Vec<&perf::Row> = rows.iter().filter(|r| mark.is_none_or(|m| r.mark == m)).collect();
    let what = mark.map_or("the whole log".to_owned(), |m| format!("mark {m}"));
    let Some(b) = board::board(&picked, min_draws) else {
        println!("{}: no frames in {what} ({} rows in the log)", csv.display(), rows.len());
        return Ok(2);
    };
    println!("{}: {what}, {}", csv.display(), b.text(min_draws));
    if let Some(out) = a.option("json") {
        let j = json::Json::obj().with("schema", "vicity-gate-board/1").with("log", csv.display().to_string()).with("measured", what.as_str()).with("min_draws", min_draws).with("figures", b.json());
        write_json(Path::new(out), &j)?;
    }
    Ok(0)
}

fn run_compare(args: &[String]) -> Result<i32, String> {
    let a = Args::read(args, &["allow-fail", "allow-other-adapters", "force", "other-pc", "allow-multi-day"],
        &["json", "intended", "pass", "min-pairs", "utc-offset"])?;
    let mut summaries = Vec::new();
    for f in &a.files {
        let text = std::fs::read_to_string(f).map_err(|e| format!("reading {}: {e}", f.display()))?;
        // (PowerShell 5 writes its files with a byte-order mark.)
        let value = json::Json::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", f.display()))?;
        // (A Benchmark report of the launcher's: the summary of one of its passes.)
        let value = compare::summary_of(&f.display().to_string(), value, a.option("pass"))?;
        summaries.push((f.display().to_string(), value));
    }
    let options = compare::Options {
        intended: a.option("intended").map(str::to_owned),
        allow_fail: a.has("allow-fail"),
        force: a.has("force"),
        allow_other_adapters: a.has("allow-other-adapters"),
        other_pc: a.has("other-pc"),
        min_pairs: a.option("min-pairs").map(|n| n.parse::<usize>().map_err(|_| format!("--min-pairs: not a count: {n}"))).transpose()?,
        allow_multi_day: a.has("allow-multi-day"),
        zone: match a.option("utc-offset") {
            Some(v) => compare::Zone::Fixed(utc_offset(v).ok_or_else(|| format!("--utc-offset: +HH:MM or -HH:MM, not {v}"))?),
            None if local_offset(0).is_some() => compare::Zone::Local(local_offset),
            None => {
                eprintln!("vicity-gate: this PC's time zone could not be read; the runs' days are read in UTC");
                compare::Zone::Utc
            }
        },
    };
    let outcome = compare::compare(&summaries, &options)?;
    print!("{}", outcome.text);
    if let Some(out) = a.option("json") {
        write_json(Path::new(out), &outcome.json)?;
    }
    Ok(if outcome.refused { 2 } else { 0 })
}

/// `+HH:MM` / `-HH:MM` in seconds.
fn utc_offset(v: &str) -> Option<i64> {
    let (sign, rest) = match v.as_bytes().first()? {
        b'+' => (1, &v[1..]),
        b'-' => (-1, &v[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
    ((0..=14).contains(&h) && (0..60).contains(&m)).then_some(sign * (h * 3600 + m * 60))
}

/// This PC's offset from UTC, in seconds, at `unix_s` seconds since 1970
/// (its daylight saving time included).
#[cfg(windows)]
fn local_offset(unix_s: i64) -> Option<i64> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(zone: *const std::ffi::c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }
    let (y, m, d) = report::civil_from_days(unix_s.div_euclid(86_400));
    let rest = unix_s.rem_euclid(86_400);
    let utc = SystemTime {
        year: u16::try_from(y).ok()?,
        month: m as u16,
        day: d as u16,
        hour: (rest / 3600) as u16,
        minute: (rest / 60 % 60) as u16,
        second: (rest % 60) as u16,
        ..SystemTime::default()
    };
    let mut local = SystemTime::default();
    // SAFETY: both structures are SYSTEMTIME's layout and live through the call; a null zone is the current one.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return None;
    }
    let days = report::days_from_civil(local.year.into(), local.month.into(), local.day.into());
    let local_s = days * 86_400 + i64::from(local.hour) * 3600 + i64::from(local.minute) * 60 + i64::from(local.second);
    Some(local_s - unix_s)
}

/// This PC's offset from UTC, in seconds, at `unix_s` seconds since 1970.
#[cfg(all(unix, target_pointer_width = "64"))]
fn local_offset(unix_s: i64) -> Option<i64> {
    unsafe extern "C" {
        fn localtime_r(time: *const i64, out: *mut [i64; 16]) -> *mut [i64; 16];
    }
    let mut tm = [0i64; 16];
    // SAFETY: 128 bytes hold any libc's struct tm; its first six ints (sec, min, hour, mday, mon, year) are standard.
    if unsafe { localtime_r(&unix_s, &mut tm) }.is_null() {
        return None;
    }
    // SAFETY: reading the start of the buffer as C ints.
    let f: &[i32; 6] = unsafe { &*tm.as_ptr().cast::<[i32; 6]>() };
    let days = report::days_from_civil(i64::from(f[5]) + 1900, i64::from(f[4]) + 1, i64::from(f[3]));
    Some(days * 86_400 + i64::from(f[2]) * 3600 + i64::from(f[1]) * 60 + i64::from(f[0]) - unix_s)
}

#[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
fn local_offset(_: i64) -> Option<i64> {
    None
}

fn run_suite(args: &[String]) -> Result<i32, String> {
    let usage = "suite check <definition> <set> [--json <out>] or suite compare <definition> <A> <B> [--json <out>]";
    let (mode, rest) = args.split_first().ok_or(usage)?;
    let args = Args::read(rest, &[], &["json"])?;
    let (file, a, b) = match (mode.as_str(), args.files.as_slice()) {
        ("check", [file, a]) => (file, a, None),
        ("compare", [file, a, b]) => (file, a, Some(b.as_path())),
        _ => return Err(usage.into()),
    };
    let definition = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let outcome = vicity_gate::suite::Suite::parse(&definition)?.evaluate(a, b);
    print!("{}", outcome.text);
    if let Some(out) = args.option("json") {
        write_json(Path::new(out), &outcome.json)?;
    }
    Ok(if outcome.refused { 2 } else { 0 })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        Some((cmd, rest)) if cmd == "suite" => run_suite(rest),
        Some((cmd, rest)) if cmd == "report" => run_report(rest),
        Some((cmd, rest)) if cmd == "compare" => run_compare(rest),
        Some((cmd, rest)) if cmd == "perf" => run_perf(rest),
        Some((cmd, _)) if matches!(cmd.as_str(), "-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => Err(format!("usage:\n{USAGE}")),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("vicity-gate: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_offsets_and_this_pcs_zone() {
        assert_eq!(utc_offset("+00:00"), Some(0));
        assert_eq!(utc_offset("+05:45"), Some(5 * 3600 + 45 * 60));
        assert_eq!(utc_offset("-03:30"), Some(-(3 * 3600 + 30 * 60)));
        for bad in ["", "6", "+6:00", "+15:00", "+06:60", "06:00", "+06:0x", "+-6:00"] {
            assert_eq!(utc_offset(bad), None, "{bad}");
        }
        // This PC's zone answers, within the world's offsets, in whole minutes.
        #[cfg(any(windows, all(unix, target_pointer_width = "64")))]
        for t in [0, 1_900_000_000, 1_900_000_000 + 180 * 86_400] {
            let o = local_offset(t).expect("this PC's time zone");
            assert!(o.abs() <= 14 * 3600 && o % 60 == 0, "{t}: {o}");
        }
    }
}
