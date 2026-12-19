//! Play: everything `vicity.ps1` Start-Game does before and when it starts the
//! game, in the same order: the engine's update put in place, old mods out,
//! the mod menu and multiplayer in or out, the shader cache, a bundled save,
//! the launch plan, what the plan needs fetched (with the same fallbacks when
//! a download fails), OptiScaler, the game's own settings file, logs, a save
//! backup, and `bin\vicity-engine.exe` started with the plan's environment.
//!
//! Where the classic launcher showed a message box, this returns the text as
//! a warning for the window to show; the start goes on as it did there.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde::Serialize;

use crate::addons::{self, Dirs, OptiState};
use crate::fetch::R;
use crate::game;
use crate::hardware::Hardware;
use crate::i18n::tr;
use crate::launch::{self, Ctx, Plan, Settings};
use crate::settings;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    pub summary: String,
    pub warnings: Vec<String>,
    pub log: String,
    pub pid: u32,
}

/// What the start reads besides the install.
pub struct Input<'a> {
    pub root: &'a Path,
    pub hw: &'a Hardware,
    /// The Detail page's choices per `D_` key (a value changed in the game's
    /// F10 menu is taken into the launcher's pick when it is one of them).
    pub detail_choices: &'a BTreeMap<String, Vec<String>>,
    /// Holds the settings file while it is written.
    pub io: &'a std::sync::Mutex<()>,
}

/// `yyyyMMdd-HHmmss` in local time.
pub fn stamp() -> String {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime only fills the struct it returns.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        )
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        format!("{s}")
    }
}

/// `Get-Date -Format s`: `yyyy-MM-ddTHH:mm:ss` in local time.
pub(crate) fn sortable_now() -> String {
    let s = stamp();
    if s.len() == 15 {
        format!(
            "{}-{}-{}T{}:{}:{}",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..15]
        )
    } else {
        s
    }
}

fn save_keys(inp: &Input, values: &[(&str, &str)]) {
    let Ok(_lock) = inp.io.lock() else { return };
    let map: BTreeMap<String, String> = values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let _ = settings::save(&inp.root.join("vicity.ini"), &map);
}

// ---------- shader cache ----------

fn path_root(p: &Path) -> String {
    p.components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_uppercase())
        .unwrap_or_default()
}

fn full(p: &Path) -> String {
    std::path::absolute(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_lowercase()
}

/// One folder under two names (letter case, a link): moving it into itself would delete it.
fn same_dir(a: &Path, b: &Path) -> bool {
    full(a) == full(b)
        || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// `Merge-Tree`: `from` into `to`. On one drive a move is folder renames; else
/// robocopy (moving, or copying what is newer).
fn merge_tree(from: &Path, to: &Path, mv: bool) -> bool {
    if same_dir(from, to) {
        return true;
    }
    let _ = fs::create_dir_all(to);
    if mv && path_root(from) == path_root(to) {
        // What is in both stays the target's; `from` goes only once everything else moved (a failed
        // move leaves it, where the script deleted what had not moved).
        let mut ok = true;
        match fs::read_dir(from) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let dest = to.join(e.file_name());
                    if !dest.exists() {
                        ok &= fs::rename(e.path(), &dest).is_ok();
                    } else if e.file_type().is_ok_and(|t| t.is_dir()) {
                        ok &= merge_tree(&e.path(), &dest, true);
                    }
                }
            }
            Err(_) => ok = false,
        }
        if ok {
            let _ = fs::remove_dir_all(from);
        }
        return ok;
    }
    let mut cmd = Command::new("robocopy");
    cmd.arg(from)
        .arg(to)
        .args([
            "/E",
            if mv { "/MOVE" } else { "/XO" },
            "/MT:8",
            "/R:1",
            "/W:1",
            "/NFL",
            "/NDL",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(game::CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.code().is_some_and(|c| c < 8))
}

/// `Initialize-Cache`: the shared cache made; an install's old cache\ moved
/// into it (or, on another drive and while the shared one has no pipelines,
/// used where it is); a shipped cache-pack\ merged in once per version.
/// The cache folder to use.
pub(crate) fn initialize_cache(inp: &Input, s: &mut Settings, say: &dyn Fn(&str)) -> PathBuf {
    let mut cache = game::cache_dir(s.get("CacheDir"));
    let _ = fs::create_dir_all(&cache);
    let old = inp.root.join("cache");
    let shared = same_dir(&old, &cache);
    let other_drive = path_root(&old) != path_root(&cache);
    let shared_has = cache
        .join("pipelines")
        .join("created-pipelines.bin")
        .is_file();
    let old_non_empty = fs::read_dir(&old).is_ok_and(|mut rd| rd.next().is_some());
    if !shared && other_drive && !shared_has && s.get("CacheDir").is_empty() && old_non_empty {
        cache = old.clone();
        let v = old.display().to_string();
        s.set("CacheDir", &v);
        save_keys(inp, &[("CacheDir", &v)]);
    } else if !shared && old.exists() {
        say(&tr!("start.moving_cache"));
        merge_tree(&old, &cache, true);
    }
    let pack = inp.root.join("cache-pack");
    let stamp = cache.join(format!(
        "pack-merged-{}.txt",
        game::release_version(inp.root)
    ));
    if pack.exists() && !stamp.exists() {
        say(&tr!("start.adding_pack"));
        if merge_tree(&pack, &cache, false) {
            let _ = fs::write(&stamp, format!("{}\r\n", sortable_now()));
        }
    }
    cache
}

// ---------- saves ----------

fn is_slot(name: &str) -> bool {
    let Some((head, _)) = name.split_once('~') else {
        return false;
    };
    let head = head.to_ascii_uppercase();
    head == "PLAYER"
        || head
            .strip_prefix("SARC")
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// Every folder under `dir`, parents before their children.
fn all_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut subs: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    subs.sort();
    for d in subs {
        out.push(d.clone());
        all_dirs(&d, out);
    }
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Play's part with the saves, under their lock (returned, held until the game is started): a change of the saves
/// cut short is finished or undone first (Play is refused when it cannot be), then the bundled save is put in place
/// when there is none.
pub(crate) fn saves_for_play(root: &Path, title_id: &str) -> R<Option<crate::saves::Lock>> {
    if title_id.is_empty() {
        return Ok(None);
    }
    let lock = crate::saves::lock(root, title_id)?;
    crate::saves::recover(&root.join("data").join(title_id))?;
    install_bundled_save(&lock, root, title_id)?;
    Ok(Some(lock))
}

/// The title's own container in a saves folder (where the bundled slots go).
fn container(saves: &Path, title_id: &str) -> PathBuf {
    saves.join("0009000000000001").join(format!(
        "00000000-0000-0000-0000-0000{}",
        title_id.to_ascii_lowercase()
    ))
}

/// Whether a saves folder holds a slot (a game saved there).
fn has_slot(saves: &Path) -> bool {
    let mut dirs = Vec::new();
    all_dirs(saves, &mut dirs);
    dirs.iter().any(|d| is_slot(&name_of(d)))
}

/// The bundled save (the first saves\*.zip) unpacked into `t`: its slot folders and its storage folder. None when
/// there is none, or one that cannot be unpacked safely (the game starts as it would without it).
fn bundled_unpacked(
    root: &Path,
    t: &crate::fetch::TempDir,
) -> R<Option<(Vec<PathBuf>, Option<PathBuf>)>> {
    let mut zips: Vec<PathBuf> = fs::read_dir(root.join("saves"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip"))
                })
                .collect()
        })
        .unwrap_or_default();
    zips.sort();
    let Some(zip) = zips.first() else {
        return Ok(None);
    };
    let x = t.join("x");
    if crate::fetch::unzip_capped(
        zip,
        &x,
        crate::fetch::SAVE_UNPACKED,
        crate::fetch::SAVE_ENTRIES,
    )
    .is_err()
    {
        return Ok(None);
    }
    let mut found = Vec::new();
    all_dirs(&x, &mut found);
    let slots: Vec<PathBuf> = found
        .iter()
        .filter(|d| is_slot(&name_of(d)))
        .cloned()
        .collect();
    if slots.is_empty() {
        return Ok(None);
    }
    let storage = found
        .into_iter()
        .find(|d| name_of(d).eq_ignore_ascii_case("storage"));
    Ok(Some((slots, storage)))
}

fn copy_dir(from: &Path, to: &Path) -> R<()> {
    crate::fetch::copy_tree(from, to, crate::fetch::Existing::Replace, &[])
        .map_err(|e| e.to_string())
}

/// `Install-BundledSave` with `Import-SaveFrom` (quiet): a save shipped in saves\*.zip, put in place at the first
/// start of an install that has none. As a restore is: what it replaces is kept as a backup the Saves page lists
/// (restoring it undoes this), and the folders are swapped with a journal.
fn install_bundled_save(lock: &crate::saves::Lock, root: &Path, title_id: &str) -> R<()> {
    let here = root.join("data").join(title_id);
    // The saves or the storage linked to another place: left as they are (a folder would take the link's place).
    if crate::saves::linked(&here).is_some() {
        return Ok(());
    }
    let saves = here.join("saves");
    if has_slot(&saves) {
        return Ok(());
    }
    let t = crate::fetch::TempDir::new("save")?;
    let Some((slots, storage)) = bundled_unpacked(root, &t)? else {
        return Ok(());
    };
    // The saves after it: these, with the title's container holding the bundled slots only.
    let composed = t.join("saves");
    fs::create_dir_all(&composed).map_err(|e| e.to_string())?;
    if saves.is_dir() {
        copy_dir(&saves, &composed)?;
    }
    let part = container(&composed, title_id);
    if part.exists() {
        fs::remove_dir_all(&part).map_err(|e| e.to_string())?;
    }
    for d in &slots {
        copy_dir(d, &part.join(name_of(d)))?;
    }
    crate::saves::put_for_play(lock, root, title_id, &composed, storage.as_deref())?;
    Ok(())
}

/// Play's bundled save for the runs' own data folder `data` (Tune, the Benchmark: a copy the launcher made there,
/// before any run): put in place in it as Play puts it in the install's, when that copy has no save. Nothing of the
/// install's own data is read or written but the zip.
pub(crate) fn bundled_into(root: &Path, data: &Path, title_id: &str) -> R<()> {
    let here = data.join(title_id);
    let saves = here.join("saves");
    if title_id.is_empty() || has_slot(&saves) {
        return Ok(());
    }
    let t = crate::fetch::TempDir::new("save")?;
    let Some((slots, storage)) = bundled_unpacked(root, &t)? else {
        return Ok(());
    };
    let part = container(&saves, title_id);
    // (The launcher's own copy, made for the runs a moment ago: no run has written there yet.)
    crate::tune::remove_no_follow(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    for d in &slots {
        copy_dir(d, &part.join(name_of(d)))?;
    }
    if let Some(st) = storage {
        let to = here.join("storage");
        crate::tune::remove_no_follow(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        copy_dir(&st, &to)?;
    }
    Ok(())
}

/// A copy of data\<title id>\saves before every start; the 3 newest kept.
fn backup_saves(root: &Path, title_id: &str) {
    if title_id.is_empty() {
        return;
    }
    let dir = root.join("data").join(title_id);
    let saves = dir.join("saves");
    if !fs::read_dir(&saves).is_ok_and(|mut rd| rd.next().is_some()) {
        return;
    }
    // (A name its list would take the place of: no copy, rather than one that leaves a file out.)
    if crate::saves::reserved_in(&saves).is_some() {
        return;
    }
    let bk = dir.join("auto-backups");
    // Written beside the others and renamed in when whole, with the manifest a restore checks it against.
    let id = format!("save-{}", stamp());
    let part = bk.join(format!("{id}.vicity-part"));
    let made = crate::fetch::copy_tree(&saves, &part, crate::fetch::Existing::Replace, &[])
        .and_then(|()| crate::saves::seal(&part))
        .and_then(|()| fs::rename(&part, bk.join(&id)));
    if made.is_err() {
        let _ = fs::remove_dir_all(&part);
        return;
    }
    let mut old: Vec<PathBuf> = fs::read_dir(&bk)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.file_type().is_ok_and(|t| t.is_dir())
                        && name_of(&e.path()).starts_with("save-")
                        && !name_of(&e.path()).ends_with(".vicity-part")
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    old.sort_by_key(|p| std::cmp::Reverse(name_of(p)));
    for p in old.iter().skip(3) {
        let _ = fs::remove_dir_all(p);
    }
}

// ---------- the game's settings file ----------

/// The value of `key = value` on a line (spaces and tabs around both).
fn line_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let l = line.strip_suffix('\r').unwrap_or(line);
    let rest = l.trim_start_matches([' ', '\t']).strip_prefix(key)?;
    let v = rest.trim_start_matches([' ', '\t']).strip_prefix('=')?;
    Some(v.trim_matches([' ', '\t']))
}

/// `Set-GameSettings`: the plan's keys into `<data>\<title id>\settings.ini` (`data`: the install's data folder,
/// or the runs' own for Tune and the Benchmark). A
/// key changed in the game's F10 menu since the launcher wrote it (while the
/// launcher's pick stayed the same) is kept, and taken into the Detail pick.
/// The `D_` settings it took, to save.
pub fn set_game_settings(
    data: &Path,
    title_id: &str,
    game: &mut BTreeMap<String, String>,
    s: &Settings,
    choices: &BTreeMap<String, Vec<String>>,
) -> std::io::Result<Vec<(String, String)>> {
    let mut taken = Vec::new();
    if title_id.is_empty() {
        return Ok(taken);
    }
    let dir = data.join(title_id);
    let file = dir.join("settings.ini");
    let wrote_file = dir.join("launcher-wrote.ini");
    fs::create_dir_all(&dir)?;
    let mut text = match fs::read(&file) {
        // As ReadAllText: without a byte-order mark.
        Ok(b) => {
            let t = String::from_utf8_lossy(&b);
            t.strip_prefix('\u{feff}').unwrap_or(&t).to_owned()
        }
        Err(_) => "[untested]\r\n".to_owned(),
    };
    let mut wrote: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(w) = fs::read_to_string(&wrote_file) {
        for l in w.lines() {
            if let Some((k, v)) = l.split_once('=')
                && !k.is_empty()
                && k.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                wrote.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    let ieq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    for v in game.values_mut() {
        *v = launch::unstar(v).to_owned();
    }
    // Independent controls leave F10 alone until the user picks a value.
    // Reverting to Profile clears a previous launcher override once, only
    // if the game file still holds the exact value we wrote.
    for &d in launch::ADVANCED_DETAIL {
        let k = &d[2..];
        if !game.contains_key(k)
            && ieq(s.get(d), "Profile")
            && let Some(previous) = wrote.get(k)
            && !ieq(previous, "default")
            && text
                .split('\n')
                .find_map(|l| line_value(l, k))
                .is_some_and(|current| ieq(current, previous))
        {
            game.insert(k.to_owned(), "default".to_owned());
        }
    }
    let keys: Vec<String> = game.keys().cloned().collect();
    for k in keys {
        let in_file = text
            .split('\n')
            .find_map(|l| line_value(l, &k))
            .map(str::to_owned);
        let d = format!("D_{k}");
        if let (Some(f), Some(w)) = (&in_file, wrote.get(&k))
            && !ieq(f, w)
            && ieq(&game[&k], w)
            && s.iter().any(|(sk, _)| ieq(sk, &d))
            && let Some(pick) = choices
                .get(&d)
                .and_then(|c| c.iter().find(|c| ieq(launch::unstar(c), f)))
        {
            taken.push((d, pick.clone()));
            game.insert(k.clone(), f.clone());
            continue;
        }
        let v = &game[&k];
        if in_file.is_some() {
            text = text
                .split('\n')
                .map(|l| {
                    if line_value(l, &k).is_some() {
                        format!("{k} = {v}{}", if l.ends_with('\r') { "\r" } else { "" })
                    } else {
                        l.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        } else {
            text = format!("{}\r\n{k} = {v}\r\n", text.trim_end());
        }
    }
    fs::write(&file, &text)?;
    let lines: String = game.iter().map(|(k, v)| format!("{k}={v}\r\n")).collect();
    fs::write(&wrote_file, lines)?;
    Ok(taken)
}

// ---------- start ----------

/// What would start now: the plan for the saved settings (for `--plan`).
pub fn plan_for(root: &Path, hw: &Hardware) -> Plan {
    let entries = settings::load(&root.join("vicity.ini")).unwrap_or_default();
    let s = Settings::from_entries(&entries);
    launch::plan(hw, &s, &ctx(root, hw))
}

pub(crate) fn ctx(root: &Path, hw: &Hardware) -> Ctx {
    Ctx {
        monitor_width: hw.monitor_width,
        monitor_height: hw.monitor_height,
        monitor_hz: hw.monitor_hz,
        mode_height: hw.mode_height,
        release: fs::read_to_string(root.join("version.txt")).unwrap_or_default(),
        ultrawide_dll: addons::ultrawide_dll(root).display().to_string(),
    }
}

fn fall_back_fsr_fg(p: &mut Plan, hw: &Hardware) {
    p.env.set("VICITY_FRAME_GENERATION", "2x");
    p.env.set("VICITY_FRAME_GENERATOR", "fsr");
    p.game.insert("frame_generation".into(), "2x".into());
    p.game.insert("frame_generator".into(), "fsr".into());
    if hw.family != "RDNA4" {
        p.env.set("VICITY_FSR_FG_VERSION", "3.1");
    }
}

/// The engine to start: `bin\vicity-engine.exe`, with a newer build put beside it while the game ran taken in first.
pub(crate) fn engine_exe(d: &Dirs, warnings: &mut Vec<String>) -> R<PathBuf> {
    let exe = d.bin.join(crate::names::ENGINE_EXE);
    // Downloaded files carry Windows' "from the internet" mark: a marked vicity-engine.exe asks before it starts.
    fetch_unblock(d);
    // A newer build put beside the exe while the game ran takes its place now.
    let new = d.bin.join(format!("{}.new", crate::names::ENGINE_EXE));
    if new.is_file()
        && let Err(e) = fs::rename(&new, &exe)
    {
        warnings.push(tr!("start.engine_update_failed", error = e));
    }
    if !exe.is_file() {
        return Err(tr!("start.no_engine", path = d.root.display()));
    }
    Ok(exe)
}

/// The saved settings as a start uses them: an older install's one-time changes made, the game folder found
/// when none is saved, and no scripted pad press left in the switches.
pub(crate) fn saved_settings(inp: &Input) -> R<Settings> {
    let root = inp.root;
    let mut entries = settings::load(&root.join("vicity.ini")).map_err(|e| e.to_string())?;
    // An older install's one-time changes (the window makes them when it opens; --play may come first).
    let up = settings::migrate(&entries);
    if !up.is_empty() {
        if !entries.is_empty() {
            let pairs: Vec<(&str, &str)> =
                up.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            save_keys(inp, &pairs);
        }
        for (k, v) in up {
            match entries.iter_mut().find(|(ek, _)| *ek == k) {
                Some(slot) => slot.1 = v,
                None => entries.push((k, v)),
            }
        }
    }
    let mut s = Settings::from_entries(&entries);
    // No game folder saved: the one the classic launcher finds by itself (the install's parent or itself).
    if s.get("GameDir").trim().is_empty()
        && let Some(g) = game::guess_game_dir(root)
    {
        s.set("GameDir", &g.display().to_string());
    }
    // A scripted pad press is the Tune benchmark's alone: one left in the switches would press A in play.
    let extra: Vec<&str> = s
        .get("Extra")
        .split(';')
        .filter(|kv| !kv.is_empty() && !launch::is_input_script(kv))
        .collect();
    let extra = extra.join(";");
    s.set("Extra", &extra);
    Ok(s)
}

/// How a start differs from Play's (Tune's runs).
#[derive(Default)]
pub struct Opts<'a> {
    /// Changes the saved settings for this start only (nothing is saved).
    pub adjust: Option<&'a dyn Fn(&mut Settings)>,
    /// A Tune run: no rolling save backup (Tune keeps a copy of the saves itself and puts them back, and six
    /// starts would push the player's three backups out).
    pub tune: bool,
    /// The saves' lock, held by the caller (Tune, the Benchmark) for all its runs: the start uses it instead of
    /// taking its own.
    pub saves: Option<&'a crate::saves::Lock>,
    /// The game's data folder for this start in place of the install's `data` (Tune's and the Benchmark's runs: a
    /// folder of their own, see `tune::RunData`): the engine's `VICITY_DATA_DIR` and the game's settings file are
    /// there, and nothing of the install's `data\<title id>` is written (no bundled save, no backup).
    pub data: Option<&'a Path>,
}

/// The game's data folder for a start: the install's `data`, or the one `opts` gives.
fn data_of(root: &Path, opts: &Opts) -> PathBuf {
    opts.data
        .map_or_else(|| root.join("data"), Path::to_path_buf)
}

/// Prepares and starts the game. `say` reports each step for the window.
pub fn start(inp: &Input, say: &dyn Fn(&str)) -> R<(Started, Child)> {
    start_with(inp, say, &Opts::default())
}

/// [`start`], with the settings changed for this start (see [`Opts`]).
pub fn start_with(inp: &Input, say: &dyn Fn(&str), opts: &Opts) -> R<(Started, Child)> {
    start_observed(inp, say, opts, None)
}

pub fn start_observed(
    inp: &Input,
    say: &dyn Fn(&str),
    opts: &Opts,
    report: Option<&dyn Fn(crate::fetch::Progress)>,
) -> R<(Started, Child)> {
    let root = inp.root;
    let hw = inp.hw;
    let mut d = Dirs::new(root);
    d.report = report;
    let _install = crate::transaction::lock(root)?;
    let mut warnings: Vec<String> = Vec::new();
    let exe = engine_exe(&d, &mut warnings)?;
    let mut s = saved_settings(inp)?;
    if let Some(f) = opts.adjust {
        f(&mut s);
    }
    let game_dir = PathBuf::from(s.get("GameDir"));
    let title = game::read_title(&game_dir)
        .filter(|t| !s.get("GameDir").is_empty() && game_dir.join(&t.exe).is_file())
        .ok_or_else(|| tr!("start.pick_game_dir"))?;
    let on = |k: &str| s.get(k).eq_ignore_ascii_case("On");
    let data = data_of(root, opts);

    say(&tr!("start.checking_mods"));
    addons::remove_old_mods(&d)?;
    // The mod menu and multiplayer together crashed at start: with multiplayer on the mod menu stays out.
    let vise_on = on("ModMenu") && !on("Multiplayer");
    if vise_on {
        say(&tr!("start.vise"));
        if !addons::set_vise(&d, true) {
            warnings.push(tr!("start.vise_failed"));
        }
    } else {
        addons::set_vise(&d, false);
    }
    if on("Multiplayer") && s.get("Mods").eq_ignore_ascii_case("Off") {
        warnings.push(tr!("start.sixm_needs_mods"));
    } else if on("Multiplayer") {
        say(&tr!("start.sixm"));
        if !addons::set_sixm(&d, true) {
            warnings.push(tr!("start.sixm_failed"));
        }
    }
    if !on("Multiplayer") {
        addons::set_sixm(&d, false);
    }
    say(&tr!("start.preparing_cache"));
    let cache = initialize_cache(inp, &mut s, say);
    // (Held until the game is started: nothing changes the saves meanwhile.)
    let _saves = match (opts.saves, opts.data) {
        (Some(held), own) => {
            crate::saves::recover_under(held, root, &title.title_id)?;
            // A run's own data folder got its save when it was made (`tune::RunData`).
            if own.is_none() {
                install_bundled_save(held, root, &title.title_id)?;
            }
            None
        }
        (None, Some(_)) => None,
        (None, None) => saves_for_play(root, &title.title_id)?,
    };

    let mut p = launch::plan(hw, &s, &ctx(root, hw));
    if p.env
        .get("VICITY_ULTRAWIDE_DLL")
        .is_some_and(|v| !v.is_empty())
    {
        say(&tr!("start.ultrawide"));
        let size = launch::ultrawide_size(s.get("Ultrawide"), &ctx(root, hw)).unwrap_or_default();
        if !addons::get_ultrawide(&d, &size) {
            warnings.push(tr!("start.ultrawide_failed"));
            p.env.remove("VICITY_ULTRAWIDE_DLL");
        }
    }
    if p.env.val("VICITY_UPSCALER").eq_ignore_ascii_case("dlss") {
        say(&tr!("start.dlss"));
        if !addons::get_dlss(&d) {
            warnings.push(tr!("start.dlss_failed"));
            p.env.set("VICITY_UPSCALER", "fsr");
            p.summary = replace_word(&p.summary, "DLSS", "FSR");
        }
    }
    let xefg = p.opti.as_ref().is_some_and(|o| o.mode == "xefg");
    let need_xess = p.env.val("VICITY_UPSCALER").eq_ignore_ascii_case("xess")
        || !p.env.val("VICITY_XESS_FG").is_empty()
        || xefg;
    if need_xess && !addons::has_xess(&d) {
        say(&tr!("start.xess"));
        if !addons::get_xess(&d) {
            warnings.push(tr!("start.xess_failed"));
            if p.env.val("VICITY_UPSCALER").eq_ignore_ascii_case("xess") {
                p.env.set("VICITY_UPSCALER", "fsr");
                if let Some(o) = p.opti.as_mut() {
                    o.upscaler = "fsr".into();
                }
            }
            if !p.env.val("VICITY_XESS_FG").is_empty() || xefg {
                p.env.remove("VICITY_XESS_FG");
                if xefg {
                    p.opti = None;
                }
                fall_back_fsr_fg(&mut p, hw);
            }
        }
    }
    if p.opti.as_ref().is_some_and(|o| o.mode == "anr") && !addons::has_anr(&d) {
        say(&tr!("start.anr"));
        if !addons::get_anr(&d) {
            warnings.push(tr!("start.anr_failed"));
            p.opti = None;
            fall_back_fsr_fg(&mut p, hw);
        }
    }
    match (addons::set_optiscaler(&d, p.opti.as_ref()), &p.opti) {
        (OptiState::Theirs, Some(_)) => {
            warnings.push(tr!("start.own_optiscaler"));
            for k in [
                "VICITY_XESS_FG",
                "VICITY_XESS_FG_UNCAPPED",
                "VICITY_FRAME_GENERATION",
                "VICITY_FRAME_GENERATOR",
            ] {
                p.env.remove(k);
            }
            p.game.insert("frame_generation".into(), "off".into());
        }
        (OptiState::Off, Some(o)) => {
            if o.mode == "xefg" {
                warnings.push(tr!("start.no_optiscaler_xess"));
                p.env.set("VICITY_XESS_FG", "2");
            } else {
                warnings.push(tr!("start.no_optiscaler_fsr"));
                fall_back_fsr_fg(&mut p, hw);
            }
        }
        _ => {}
    }
    say(&tr!("start.game_settings"));
    match set_game_settings(&data, &title.title_id, &mut p.game, &s, inp.detail_choices) {
        Ok(taken) if !taken.is_empty() => {
            let pairs: Vec<(&str, &str)> = taken
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            save_keys(inp, &pairs);
        }
        Ok(_) => {}
        Err(e) => warnings.push(tr!("start.game_settings_failed", error = e)),
    }

    let env = engine_env(&data, &d, &s, &cache, &p.env);
    let _ = fs::create_dir_all(root.join("logs"));
    let _ = fs::create_dir_all(&data);
    let st = stamp();
    let log = root.join("logs").join(format!("run-{st}.log"));
    let mut lines = vec![
        format!(
            "{} | {} threads | {} GB RAM | {} {} {} GB",
            hw.cpu, hw.threads, hw.ram_gb, hw.gpu, hw.family, hw.vram_gb
        ),
        p.summary.clone(),
        format!("command: {}", p.cmd.join(" ")),
    ];
    let mut game_sorted: Vec<(&String, &String)> = p.game.iter().collect();
    game_sorted.sort_by_key(|(k, _)| k.to_ascii_lowercase());
    lines.extend(game_sorted.iter().map(|(k, v)| format!("game: {k} = {v}")));
    let mut env_sorted = env.clone();
    env_sorted.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    lines.extend(env_sorted.iter().map(|(k, v)| format!("{k}={v}")));
    let _ = fs::write(
        root.join("logs").join(format!("settings-{st}.txt")),
        lines.iter().map(|l| format!("{l}\r\n")).collect::<String>(),
    );
    if !opts.tune && opts.data.is_none() {
        backup_saves(root, &title.title_id);
    }

    say(&tr!("start.starting"));
    let out = fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err_log = PathBuf::from(format!("{}.err", log.display()));
    let err = fs::File::create(&err_log).map_err(|e| format!("{}: {e}", err_log.display()))?;
    let mut cmd = Command::new(&exe);
    cmd.current_dir(root)
        .arg("run")
        .arg(game_dir.join(&title.exe))
        .arg("--execute")
        .args(&p.cmd)
        .arg("--");
    if s.get("Intro").eq_ignore_ascii_case("Skip") {
        cmd.arg("-skipToIIS");
    }
    clear_vicity_env(&mut cmd);
    cmd.envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    #[cfg(windows)]
    cmd.creation_flags(game::CREATE_NO_WINDOW);
    let child = cmd
        .spawn()
        .map_err(|e| tr!("start.spawn_failed", error = e))?;
    Ok((
        Started {
            summary: p.summary,
            warnings,
            log: log.display().to_string(),
            pid: child.id(),
        },
        child,
    ))
}

/// The engine's environment: the install's folders (`data`: the game's data folder, the install's `data` or a run's
/// own), then the plan's (an empty value takes one away). None of this process's own VICITY_ or JAXE_ variables go
/// with it (`clear_vicity_env`).
pub(crate) fn engine_env(
    data: &Path,
    d: &Dirs,
    s: &Settings,
    cache: &Path,
    plan: &launch::Env,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vec![
        ("VICITY_GAME_DIR".into(), s.get("GameDir").to_owned()),
        ("VICITY_CACHE_DIR".into(), cache.display().to_string()),
        ("VICITY_DATA_DIR".into(), data.display().to_string()),
        (
            "VICITY_FSR_PATH".into(),
            d.bin.join("fsr").display().to_string(),
        ),
        (
            "VICITY_DLSS_PATH".into(),
            d.bin.join("dlss").display().to_string(),
        ),
        (
            "VICITY_XESS_PATH".into(),
            d.bin.join("xess").display().to_string(),
        ),
    ];
    for (k, v) in &plan.0 {
        env.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
        // An empty value takes the variable away, as PowerShell's Set-Item does.
        if !v.is_empty() {
            env.push((k.clone(), v.clone()));
        }
    }
    env
}

/// Takes this process's VICITY_ and JAXE_ variables away from a command (the plan sets the engine's own; the engine
/// takes `JAXE_<NAME>`, the name before the rename to ViCity, as `VICITY_<NAME>`). A gate run's `VICITY_GATE_` ones
/// stay, as `vicity.ps1` keeps them.
pub(crate) fn clear_vicity_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let k_up = k.to_string_lossy().to_ascii_uppercase();
        if k_up.starts_with("JAXE_")
            || (k_up.starts_with("VICITY_") && !k_up.starts_with("VICITY_GATE_"))
        {
            cmd.env_remove(&k);
        }
    }
}

fn fetch_unblock(d: &Dirs) {
    crate::fetch::unblock(&d.bin);
    crate::fetch::unblock(&d.root.join("optiscaler"));
}

/// `-replace '\bDLSS\b', 'FSR'`: the word alone, not inside a longer one.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let is_w = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(word) {
        out.push_str(&rest[..i]);
        let after = rest[i + word.len()..].chars().next();
        if is_w(out.chars().last()) || is_w(after) {
            out.push_str(word);
        } else {
            out.push_str(with);
        }
        rest = &rest[i + word.len()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> crate::fetch::TempDir {
        crate::fetch::TempDir::new(tag).unwrap()
    }

    #[test]
    fn game_settings_written_and_f10_kept() {
        let t = tmp("gs");
        let root = t.0.clone();
        let dir = root.join("data").join("ABC");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.ini"),
            "[graphics]\r\n  lod_scale = 1.5 \r\nother = x\r\nlod_scale=2\r\n",
        )
        .unwrap();
        // The launcher wrote 1 for lod_scale; F10 made it 1.5 since; the launcher's pick is still 1.
        fs::write(
            dir.join("launcher-wrote.ini"),
            "lod_scale=1\r\ngrass_lod=0.5\r\n",
        )
        .unwrap();
        let s = Settings::from_entries(&vec![("D_lod_scale".into(), "1".into())]);
        let mut choices = BTreeMap::new();
        choices.insert(
            "D_lod_scale".to_owned(),
            vec!["Profile".to_owned(), "0.5".into(), "1".into(), "1.5".into()],
        );
        let mut game: BTreeMap<String, String> = BTreeMap::new();
        game.insert("lod_scale".into(), "1".into());
        game.insert("grass_lod".into(), "\u{2605} 1.5".into());
        let taken = set_game_settings(&root.join("data"), "ABC", &mut game, &s, &choices).unwrap();
        assert_eq!(taken, vec![("D_lod_scale".to_owned(), "1.5".to_owned())]);
        let text = fs::read_to_string(dir.join("settings.ini")).unwrap();
        assert_eq!(
            text,
            "[graphics]\r\n  lod_scale = 1.5 \r\nother = x\r\nlod_scale=2\r\ngrass_lod = 1.5\r\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("launcher-wrote.ini")).unwrap(),
            "grass_lod=1.5\r\nlod_scale=1.5\r\n"
        );
        // Next start, the pick is the file's: written over all lines with the key.
        let mut game: BTreeMap<String, String> = BTreeMap::new();
        game.insert("lod_scale".into(), "0.5".into());
        let taken = set_game_settings(&root.join("data"), "ABC", &mut game, &s, &choices).unwrap();
        assert!(taken.is_empty());
        let text = fs::read_to_string(dir.join("settings.ini")).unwrap();
        assert_eq!(
            text,
            "[graphics]\r\nlod_scale = 0.5\r\nother = x\r\nlod_scale = 0.5\r\ngrass_lod = 1.5\r\n"
        );
    }

    #[test]
    fn reverting_a_manual_setting_clears_our_last_pick_but_respects_f10() {
        let t = tmp("gs-manual");
        let dir = t.0.join("data").join("ABC");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.ini");
        fs::write(
            &file,
            "manual_mip_bias = -0.5\ntree_quality = high\nwater_quality = medium\n",
        )
        .unwrap();
        fs::write(
            dir.join("launcher-wrote.ini"),
            "manual_mip_bias=-0.5\ntree_quality=low\n",
        )
        .unwrap();
        let s = Settings::from_entries(&vec![]);
        let mut game = BTreeMap::new();
        set_game_settings(&t.0.join("data"), "ABC", &mut game, &s, &BTreeMap::new()).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("manual_mip_bias = default"));
        assert!(text.contains("tree_quality = high"));
        assert!(text.contains("water_quality = medium"));
        assert_eq!(game.len(), 1);
        game.clear();
        set_game_settings(&t.0.join("data"), "ABC", &mut game, &s, &BTreeMap::new()).unwrap();
        assert!(game.is_empty());
    }

    #[test]
    fn game_settings_read_past_a_bom() {
        let t = tmp("gsbom");
        let dir = t.0.join("data").join("ABC");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.ini"), "\u{feff}lod_scale = 2\r\n").unwrap();
        let s = Settings::from_entries(&Vec::new());
        let mut game: BTreeMap<String, String> = BTreeMap::new();
        game.insert("lod_scale".into(), "0.5".into());
        set_game_settings(&t.0.join("data"), "ABC", &mut game, &s, &BTreeMap::new()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("settings.ini")).unwrap(),
            "lod_scale = 0.5\r\n"
        );
    }

    #[test]
    fn merge_never_into_itself() {
        let t = tmp("merge");
        let a = t.join("Cache");
        fs::create_dir_all(a.join("pipelines")).unwrap();
        fs::write(a.join("pipelines").join("x.bin"), "x").unwrap();
        // The same folder by another letter case: nothing moves, nothing is deleted.
        assert!(merge_tree(&a, &t.join("cache"), true));
        assert!(a.join("pipelines").join("x.bin").is_file());
        // Into another folder: moved, what was in both stays the target's, the source goes.
        let b = t.join("shared");
        fs::create_dir_all(b.join("pipelines")).unwrap();
        fs::write(b.join("pipelines").join("x.bin"), "keep").unwrap();
        fs::write(a.join("y.bin"), "y").unwrap();
        assert!(merge_tree(&a, &b, true));
        assert_eq!(
            fs::read_to_string(b.join("pipelines").join("x.bin")).unwrap(),
            "keep"
        );
        assert!(b.join("y.bin").is_file());
        assert!(!a.exists());
    }

    #[test]
    fn slots_and_words() {
        assert!(is_slot("SARC0001~abc"));
        assert!(is_slot("Player~x"));
        assert!(!is_slot("SARC~x"));
        assert!(!is_slot("SARC12"));
        assert_eq!(
            replace_word("High end | DLSS Quality, DLSSx", "DLSS", "FSR"),
            "High end | FSR Quality, DLSSx"
        );
    }

    #[test]
    fn bundled_save_and_backups() {
        let t = tmp("save");
        let root = t.0.clone();
        fs::create_dir_all(root.join("saves")).unwrap();
        let zip_path = root.join("saves").join("start.zip");
        {
            let f = fs::File::create(&zip_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let o: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("pack/SARC0001~slot/data.bin", o).unwrap();
            std::io::Write::write_all(&mut z, b"save").unwrap();
            z.start_file("pack/storage/s.bin", o).unwrap();
            std::io::Write::write_all(&mut z, b"st").unwrap();
            z.finish().unwrap();
        }
        saves_for_play(&root, "1A2B").unwrap();
        let slot = root.join("data/1A2B/saves/0009000000000001/00000000-0000-0000-0000-00001a2b/SARC0001~slot/data.bin");
        assert_eq!(fs::read_to_string(&slot).unwrap(), "save");
        assert!(root.join("data/1A2B/storage/s.bin").is_file());
        for _ in 0..2 {
            backup_saves(&root, "1A2B");
        }
        let n = fs::read_dir(root.join("data/1A2B/auto-backups"))
            .unwrap()
            .count();
        assert!((1..=3).contains(&n));
    }

    fn bundled_zip(root: &Path) {
        fs::create_dir_all(root.join("saves")).unwrap();
        let f = fs::File::create(root.join("saves").join("start.zip")).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("pack/SARC0001~slot/data.bin", o).unwrap();
        std::io::Write::write_all(&mut z, b"save").unwrap();
        z.start_file("pack/storage/s.bin", o).unwrap();
        std::io::Write::write_all(&mut z, b"st").unwrap();
        z.finish().unwrap();
    }

    #[test]
    fn a_bundled_save_keeps_what_it_replaces_as_a_backup() {
        let t = tmp("save-kept");
        let root = t.0.clone();
        bundled_zip(&root);
        let dir = root.join("data/1A2B");
        let cont = "saves/0009000000000001/00000000-0000-0000-0000-00001a2b";
        let settings = format!("{cont}/SettingsProfileSettings~x/v1/0");
        fs::create_dir_all(dir.join(&settings).parent().unwrap()).unwrap();
        fs::write(dir.join(&settings), b"my settings").unwrap();
        fs::create_dir_all(dir.join("storage")).unwrap();
        fs::write(dir.join("storage/mine"), b"my storage").unwrap();
        saves_for_play(&root, "1A2B").unwrap();
        // The game starts with the bundled save, as before.
        assert_eq!(
            fs::read_to_string(dir.join(format!("{cont}/SARC0001~slot/data.bin"))).unwrap(),
            "save"
        );
        assert!(!dir.join(&settings).exists());
        assert_eq!(fs::read_to_string(dir.join("storage/s.bin")).unwrap(), "st");
        // What it replaced is one of the backups the Saves page lists (restoring it undoes this).
        let l = crate::saves::list(&root, "1A2B");
        assert_eq!(l.backups.len(), 1, "{:?}", l.backups);
        let b = dir.join("backups").join(&l.backups[0].id);
        assert_eq!(
            fs::read(b.join(settings.strip_prefix("saves/").unwrap())).unwrap(),
            b"my settings"
        );
        assert_eq!(fs::read(b.join("storage/mine")).unwrap(), b"my storage");
        assert!(
            !fs::read_dir(root.join("data"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("save-backup-"))
        );
    }

    /// Saves kept through a junction (to another drive): Play's bundled save never takes the link's place, and
    /// nothing behind the link is touched.
    #[cfg(windows)]
    #[test]
    fn a_bundled_save_never_takes_the_place_of_linked_saves() {
        let t = tmp("save-linked");
        let root = t.0.clone();
        bundled_zip(&root);
        let dir = root.join("data").join("1A2B");
        fs::create_dir_all(&dir).unwrap();
        let outside = root.join("elsewhere");
        let cont = "0009000000000001/00000000-0000-0000-0000-00001a2b";
        let settings = outside.join(format!("{cont}/SettingsProfileSettings~x/v1/0"));
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(&settings, b"my settings").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("saves"))
            .arg(&outside)
            .output()
            .unwrap()
            .status
            .success();
        assert!(made);
        saves_for_play(&root, "1A2B").unwrap();
        assert_eq!(fs::read(&settings).unwrap(), b"my settings");
        assert!(
            fs::symlink_metadata(dir.join("saves"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!outside.join(format!("{cont}/SARC0001~slot")).exists());
    }

    #[test]
    fn a_runs_data_folder_reaches_the_engine_and_the_game_settings() {
        let t = tmp("start-data");
        let root = t.0.join("install");
        let run = root.join("data").join("vicity-tune").join("run-1");
        fs::create_dir_all(root.join("data").join("ABC")).unwrap();
        fs::write(
            root.join("data").join("ABC").join("settings.ini"),
            "lod_scale = 1\r\n",
        )
        .unwrap();
        let live_before = fs::read(root.join("data").join("ABC").join("settings.ini")).unwrap();
        assert_eq!(data_of(&root, &Opts::default()), root.join("data"));
        let opts = Opts {
            data: Some(&run),
            ..Opts::default()
        };
        let data = data_of(&root, &opts);
        assert_eq!(data, run);
        let s = Settings::from_entries(&vec![("GameDir".into(), "G:\\game".into())]);
        let env = engine_env(
            &data,
            &Dirs::new(&root),
            &s,
            &t.0.join("cache"),
            &launch::Env::default(),
        );
        let got: Vec<&(String, String)> =
            env.iter().filter(|(k, _)| k == "VICITY_DATA_DIR").collect();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, run.display().to_string());
        let mut game = BTreeMap::new();
        game.insert("lod_scale".to_owned(), "0.5".to_owned());
        set_game_settings(&data, "ABC", &mut game, &s, &BTreeMap::new()).unwrap();
        assert_eq!(
            fs::read_to_string(run.join("ABC").join("settings.ini")).unwrap(),
            "[untested]\r\nlod_scale = 0.5\r\n"
        );
        assert_eq!(
            fs::read_to_string(run.join("ABC").join("launcher-wrote.ini")).unwrap(),
            "lod_scale=0.5\r\n"
        );
        // The install's own settings file is not written.
        assert_eq!(
            fs::read(root.join("data").join("ABC").join("settings.ini")).unwrap(),
            live_before
        );
        assert!(
            !root
                .join("data")
                .join("ABC")
                .join("launcher-wrote.ini")
                .exists()
        );
    }

    #[test]
    fn the_bundled_save_goes_into_a_runs_copy_only() {
        let t = tmp("save-run");
        let root = t.0.clone();
        bundled_zip(&root);
        let run = root.join("data").join("vicity-tune").join("run-1");
        let cont = "saves/0009000000000001/00000000-0000-0000-0000-00001a2b";
        fs::create_dir_all(run.join("1A2B").join(cont)).unwrap();
        fs::create_dir_all(run.join("1A2B").join("storage")).unwrap();
        fs::write(run.join("1A2B").join("storage").join("old"), "copy").unwrap();
        bundled_into(&root, &run, "1A2B").unwrap();
        assert_eq!(
            fs::read_to_string(
                run.join("1A2B")
                    .join(format!("{cont}/SARC0001~slot/data.bin"))
            )
            .unwrap(),
            "save"
        );
        assert_eq!(
            fs::read_to_string(run.join("1A2B/storage/s.bin")).unwrap(),
            "st"
        );
        assert!(!run.join("1A2B/storage/old").exists());
        // The install's data folder is not touched: no saves, no backup.
        assert!(!root.join("data").join("1A2B").exists());
        // With a save there, nothing changes.
        fs::write(
            run.join("1A2B")
                .join(format!("{cont}/SARC0001~slot/data.bin")),
            "played",
        )
        .unwrap();
        bundled_into(&root, &run, "1A2B").unwrap();
        assert_eq!(
            fs::read_to_string(
                run.join("1A2B")
                    .join(format!("{cont}/SARC0001~slot/data.bin"))
            )
            .unwrap(),
            "played"
        );
    }

    #[test]
    fn play_finishes_a_cut_short_change_of_the_saves_first() {
        let t = tmp("save-recover");
        let root = t.0.clone();
        bundled_zip(&root);
        let dir = root.join("data/1A2B");
        let slot = |base: &Path, text: &str| {
            let d = base.join("0009000000000001/00000000-0000-0000-0000-00001a2b/SARC0001~x/v1");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("0"), text).unwrap();
        };
        // The launcher closed in a restore: the restored saves in place, the player's own set aside.
        slot(&dir.join("saves.vicity-old"), "mine");
        slot(&dir.join("saves"), "restored");
        crate::saves::test_journal_prepared(&dir, &[("saves", true)]);
        let _ = saves_for_play(&root, "1A2B");
        assert_eq!(
            fs::read_to_string(
                dir.join("saves/0009000000000001/00000000-0000-0000-0000-00001a2b/SARC0001~x/v1/0")
            )
            .unwrap(),
            "mine"
        );
    }
}
