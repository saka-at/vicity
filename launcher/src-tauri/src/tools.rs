//! The classic launcher's Tools that are not about saves: resetting settings, the
//! settings file (Export / Import Settings), the profile slots (`profiles.json`),
//! Copy Launch Info, moving the shader cache (Shader Cache Folder), what the
//! Downloads card shows, AMD Software (Fluid Motion Frames), bindings.ini and the
//! values the Switches guide lists. Ports of the same buttons in `vicity.ps1`,
//! with the same files and formats, so both launchers read what the other wrote.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::fetch::R;
use crate::hardware::Hardware;
use crate::i18n::tr;
use crate::launch::{self, Settings, unstar};
use crate::settings;

/// The choices of each setting the window offers (its lists, the star left off), by key.
pub type Choices = BTreeMap<String, Vec<String>>;

/// The canonical key of `k` among `choices` (keys compare without letter case, as a PowerShell hashtable's).
fn choice_key<'a>(choices: &'a Choices, k: &str) -> Option<(&'a str, &'a [String])> {
    choices
        .iter()
        .find(|(ck, _)| ck.eq_ignore_ascii_case(k))
        .map(|(ck, list)| (ck.as_str(), list.as_slice()))
}

/// The list's choice `v` names: equal, or equal once the star is off (`$_ -eq $v -or (Remove-Star $_) -eq
/// (Remove-Star $v)`; PowerShell's `-eq` ignores letter case).
fn choice_of<'a>(list: &'a [String], v: &str) -> Option<&'a str> {
    list.iter()
        .find(|c| c.eq_ignore_ascii_case(v) || unstar(c).eq_ignore_ascii_case(unstar(v)))
        .map(String::as_str)
}

/// The saved settings as the classic launcher's window holds them: every default with the file's values over
/// it, the game folder found when none is saved, and no Tune benchmark pad press left in the switches.
fn current(root: &Path) -> Settings {
    let entries = settings::load(&root.join("vicity.ini")).unwrap_or_default();
    let mut s = Settings::from_entries(&entries);
    if s.get("GameDir").trim().is_empty()
        && let Some(g) = crate::game::guess_game_dir(root)
    {
        s.set("GameDir", &g.display().to_string());
    }
    let extra = without_input_script(s.get("Extra"));
    s.set("Extra", &extra);
    s
}

/// The Advanced switches without a `VICITY_INPUT_SCRIPT` entry (the Tune benchmark's scripted pad presses), empty
/// entries dropped: `vicity.ps1`'s `-split ';' | Where-Object { $_ -and ... -cnotmatch 'INPUT_SCRIPT=' }`.
fn without_input_script(extra: &str) -> String {
    extra
        .split(';')
        .filter(|kv| !kv.is_empty() && !launch::is_input_script(kv))
        .collect::<Vec<_>>()
        .join(";")
}

// ---------- Reset All Settings, Reset Game Settings ----------

/// What Reset All Settings keeps (`vicity.ps1` `$keepK`): the game and cache folders, the classic launcher's look and
/// language, and the one-time marks.
const KEEP: [&str; 8] = [
    "GameDir",
    "CacheDir",
    "Shortcut",
    "SmoothOnce",
    "CrashSeen",
    "Theme",
    "Language",
    "ShaderOptSeen",
];

/// Reset All Settings: every setting of `$Defaults` back to its default but `KEEP`. Keys the classic launcher does
/// not know stay as they are.
pub fn reset_all(ini: &Path) -> io::Result<()> {
    let up: BTreeMap<String, String> = launch::DEFAULTS
        .iter()
        .filter(|(k, _)| !KEEP.contains(k))
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    settings::save(ini, &up).map(drop)
}

/// The game's own settings file, `data\<title id>\settings.ini` (the F10 menu's choices).
fn game_settings_file(root: &Path, title_id: &str) -> PathBuf {
    root.join("data").join(title_id).join("settings.ini")
}

/// Reset Game Settings (`Reset-GameSettings`): the game's settings file renamed to `settings.ini.old` (an older
/// `.old` replaced), so the game starts from its defaults and the profile applies at the next Play. Whether there
/// was a file.
pub fn reset_game_settings(root: &Path, title_id: &str) -> R<bool> {
    let file = game_settings_file(root, title_id);
    if !file.is_file() {
        return Ok(false);
    }
    let old = file.with_file_name("settings.ini.old");
    fs::rename(&file, &old).map_err(|e| tr!("tools.game_settings_not_renamed", error = e))?;
    Ok(true)
}

// ---------- Export Settings, Import Settings ----------

/// The install's own files an export must never write over.
fn own_file(root: &Path, to: &Path) -> bool {
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (Some(parent), Ok(root)) = (to.parent(), fs::canonicalize(root)) else {
        return false;
    };
    fs::canonicalize(parent).is_ok_and(|p| p == root)
        && [
            "vicity.ini",
            "profiles.json",
            "vicity.ps1",
            "jaxe.ini",
            "jaxe.ps1",
        ]
        .contains(&name.as_str())
}

/// Export Settings: the settings with a fixed list of choices (`keys`, the classic launcher's `$choices`), one
/// `Key=value` line each in `$Defaults` order, UTF-8 with a byte-order mark as `Set-Content -Encoding UTF8` writes
/// it. The game folder, the cache folder and the Advanced switches are not in it. The number of lines.
pub fn export_settings(root: &Path, to: &Path, keys: &[String]) -> R<usize> {
    let ext = to
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ini"));
    if !ext {
        return Err(tr!("tools.export_ini_only"));
    }
    if own_file(root, to) {
        return Err(tr!("tools.export_own_file"));
    }
    let s = current(root);
    let mut text = String::from("\u{feff}");
    let mut n = 0;
    for (k, _) in launch::DEFAULTS {
        if keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
            text.push_str(&format!("{k}={}\r\n", s.get(k)));
            n += 1;
        }
    }
    fs::write(to, text).map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(n)
}

/// Import Settings, the reading: the file's `Key=value` lines of settings with a fixed list of choices, each
/// value that is one of the choices (as the list writes it). Nothing free-form comes in: no game or cache folder
/// and no Advanced switches (some name a file to load). The settings, by key; an error when there are none.
pub fn read_settings_file(path: &Path, choices: &Choices) -> R<BTreeMap<String, String>> {
    let size = fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if size > 1 << 20 {
        return Err(tr!("tools.import_too_large"));
    }
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut got = BTreeMap::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.is_empty() || !k.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let Some((key, list)) = choice_key(choices, k) else {
            continue;
        };
        if let Some(c) = choice_of(list, v) {
            got.insert(key.to_owned(), c.to_owned());
        }
    }
    if got.is_empty() {
        return Err(tr!("tools.import_none"));
    }
    Ok(got)
}

// ---------- profile slots (profiles.json) ----------

const SLOTS: [&str; 4] = ["Slot1", "Slot2", "Slot3", "Slot4"];
/// Settings a slot does not keep: the classic launcher's look, language and help bar.
const NOT_IN_SLOT: [&str; 3] = ["Theme", "Language", "AutoHideHelp"];
const PROFILES: [&str; 4] = ["Auto", "Ultra", "High end", "Low end"]; // i18n-ignore: values vicity.ini keeps

/// One filled slot.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlotInfo {
    pub num: u8,
    /// When it was saved (`yyyy-MM-ddTHH:mm:ss`, local time), as the file has it.
    pub saved: String,
    pub profile: String,
}

/// What loading a slot sets.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Loaded {
    pub values: BTreeMap<String, String>,
    /// The slot's profile, when it is one of the four.
    pub profile: Option<String>,
    /// The Advanced switches it keeps (replacing the ones there now).
    pub extra: String,
}

fn profiles_file(root: &Path) -> PathBuf {
    root.join("profiles.json")
}

/// The slots file's object; an empty one when there is none. A file that cannot be read is an error (it is not
/// written over).
fn read_profiles(root: &Path) -> R<serde_json::Map<String, serde_json::Value>> {
    let p = profiles_file(root);
    let bytes = match fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(serde_json::Map::new()),
        Err(e) => return Err(tr!("tools.profiles_unreadable", error = e)),
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // An empty file (the classic launcher reads it as no slots) has none.
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(m)) => Ok(m),
        _ => Err(tr!("tools.profiles_not_slots", path = p.display())),
    }
}

/// A slot as `Get-ProfileSlots` takes one: an object with its `Settings`.
fn slot_of<'a>(
    m: &'a serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Option<&'a serde_json::Map<String, serde_json::Value>> {
    let o = m.get(name)?.as_object()?;
    o.get("Settings")?.as_object()?;
    Some(o)
}

fn text_of(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The four slots, `None` for an empty one.
pub fn slots(root: &Path) -> R<Vec<Option<SlotInfo>>> {
    let m = read_profiles(root)?;
    Ok(SLOTS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            slot_of(&m, name).map(|o| SlotInfo {
                num: i as u8 + 1,
                saved: o.get("Saved").map(text_of).unwrap_or_default(),
                profile: o.get("Profile").map(text_of).unwrap_or_default(),
            })
        })
        .collect())
}

fn slot_name(num: u8) -> R<&'static str> {
    SLOTS
        .get(usize::from(num).wrapping_sub(1))
        .copied()
        .ok_or_else(|| tr!("tools.no_slot", num = num))
}

/// Save Slot (`Save-ProfileSlot`): the saved choices of every setting with a list (`keys`, but the look, the
/// language and the help bar), the profile and the Advanced switches into the slot, the other slots kept.
pub fn slot_save(root: &Path, num: u8, keys: &[String]) -> R<()> {
    let name = slot_name(num)?;
    let mut m = read_profiles(root)?;
    let s = current(root);
    let mut keys: Vec<&String> = keys
        .iter()
        .filter(|k| !NOT_IN_SLOT.iter().any(|x| x.eq_ignore_ascii_case(k)))
        .collect();
    keys.sort_by_key(|k| k.to_ascii_lowercase());
    keys.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let mut set = serde_json::Map::new();
    for k in keys {
        let v = s.get(k);
        // The Console pick is saved without the Detail page's star (`Read-Form`).
        let v = if k.eq_ignore_ascii_case("Console") {
            unstar(v)
        } else {
            v
        };
        set.insert(k.clone(), serde_json::Value::String(v.to_owned()));
    }
    let mut slot = serde_json::Map::new();
    slot.insert("Profile".into(), s.get("Profile").into());
    slot.insert("Extra".into(), s.get("Extra").into());
    slot.insert("Settings".into(), serde_json::Value::Object(set));
    slot.insert("Saved".into(), crate::start::sortable_now().into());
    // As `Save-ProfileSlot` writes it: the filled slots only.
    let mut all = serde_json::Map::new();
    for n in SLOTS {
        if n == name {
            all.insert(n.into(), serde_json::Value::Object(slot.clone()));
        } else if slot_of(&m, n).is_some()
            && let Some(v) = m.remove(n)
        {
            all.insert(n.into(), v);
        }
    }
    let text =
        serde_json::to_string_pretty(&serde_json::Value::Object(all)).map_err(|e| e.to_string())?;
    let p = profiles_file(root);
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, format!("\u{feff}{text}\r\n"))
        .and_then(|()| fs::rename(&tmp, &p))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            tr!("tools.slot_not_saved", error = e)
        })
}

/// Load Slot (`Restore-ProfileSlot`): the slot's choices that are still choices (Streaming memory also as a
/// number of MB), its profile when it is one of the four, and its Advanced switches.
pub fn slot_load(root: &Path, num: u8, choices: &Choices) -> R<Loaded> {
    let name = slot_name(num)?;
    let m = read_profiles(root)?;
    let Some(o) = slot_of(&m, name) else {
        return Err(tr!("tools.slot_empty", num = num));
    };
    let mut values = BTreeMap::new();
    if let Some(set) = o.get("Settings").and_then(|v| v.as_object()) {
        for (k, v) in set {
            if NOT_IN_SLOT.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                continue;
            }
            let Some((key, list)) = choice_key(choices, k) else {
                continue;
            };
            let v = text_of(v);
            if let Some(c) = choice_of(list, &v) {
                values.insert(key.to_owned(), c.to_owned());
            } else if key.eq_ignore_ascii_case("StreamBudget") && is_mb(&v) {
                values.insert(key.to_owned(), v);
            }
        }
    }
    let profile = o.get("Profile").map(text_of).and_then(|p| {
        PROFILES
            .iter()
            .find(|x| x.eq_ignore_ascii_case(&p))
            .map(|x| (*x).to_owned())
    });
    let extra = without_input_script(&o.get("Extra").map(text_of).unwrap_or_default());
    Ok(Loaded {
        values,
        profile,
        extra,
    })
}

/// `^\d+(\s*MB)?$`, letter case ignored.
fn is_mb(v: &str) -> bool {
    let digits = v.bytes().take_while(u8::is_ascii_digit).count();
    let rest = v[digits..].trim_start();
    digits > 0 && (rest.is_empty() || rest.eq_ignore_ascii_case("MB"))
}

// ---------- Copy Launch Info ----------

/// Copy Launch Info: the PC, the profile, the main picks, the launch summary and the engine's `VICITY_` switches,
/// as the classic launcher puts them on the clipboard.
pub fn launch_info(root: &Path, hw: &Hardware) -> String {
    let s = current(root);
    let plan = launch::plan(hw, &s, &crate::start::ctx(root, hw));
    // For bug reports, read by the developers: English, as the logs.
    // i18n-ignore-start
    let mut rows = vec![
        format!("ViCity launch info ({})", crate::start::sortable_now()),
        format!("GPU: {} ({})", hw.gpu, hw.family),
        format!("VRAM: {} GB", hw.vram_gb),
        format!("RAM: {} GB, CPU threads: {}", hw.ram_gb, hw.threads),
        format!(
            "Profile: {} (setting: {})",
            launch::profile(hw, &s),
            s.get("Profile")
        ),
        format!("Resolution: {}", s.get("Resolution")),
        format!(
            "Upscaler: {}, quality: {}",
            s.get("Upscaler"),
            s.get("UpscaleQuality")
        ),
        format!(
            "Frame rate: {}, frame generation: {}",
            s.get("FrameRate"),
            s.get("FrameGen")
        ),
        format!("Launch summary: {}", plan.summary),
        "VICITY_* switches:".to_owned(),
    ];
    for (k, v) in &plan.env.0 {
        if k.to_ascii_uppercase().starts_with("VICITY_") {
            rows.push(format!("  {k}={v}"));
        }
    }
    if !s.get("Extra").is_empty() {
        rows.push(format!("Advanced switches: {}", s.get("Extra")));
    }
    // i18n-ignore-end
    rows.join("\r\n")
}

// ---------- the Switches guide ----------

/// The engine's switches with every setting at its default ("stock") and with the saved settings ("active"), as
/// the Switches guide lists them.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SwitchValues {
    pub stock: BTreeMap<String, String>,
    pub active: BTreeMap<String, String>,
}

pub fn switch_values(root: &Path, hw: &Hardware) -> SwitchValues {
    let cx = crate::start::ctx(root, hw);
    let s = current(root);
    let mut stock = Settings::from_entries(&Vec::new());
    stock.set("GameDir", s.get("GameDir"));
    let env = |s: &Settings| -> BTreeMap<String, String> {
        launch::plan(hw, s, &cx)
            .env
            .0
            .into_iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), v))
            .collect()
    };
    SwitchValues {
        stock: env(&stock),
        active: env(&s),
    }
}

// ---------- Shader Cache Folder ----------

/// What moving the shader cache into a picked folder would do.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CachePlan {
    /// The cache in use now.
    pub from: String,
    /// Where it goes: `vicity-cache` in the picked folder.
    pub to: String,
    pub bytes: u64,
    pub files: u64,
    /// The picked folder is where the cache already is: nothing to do.
    pub same: bool,
    /// `to` already holds files (those of the same name are replaced by the cache's).
    pub existing: u64,
}

/// Normalised for comparing: absolute, no trailing separator, lower case.
fn norm(p: &Path) -> String {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    p.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

/// `a` is `b` or inside it.
fn within(a: &Path, b: &Path) -> bool {
    let (a, b) = (norm(a), norm(b));
    a == b || a.starts_with(&format!("{b}\\"))
}

fn count(dir: &Path) -> (u64, u64) {
    let i = crate::game::cache_info(dir);
    (i.bytes, i.files)
}

/// The move into `picked` (a folder that exists) checked: not into the cache itself or a folder inside it, not
/// over a folder the cache is in, and not into the game folder.
pub fn cache_plan(from: &Path, picked: &Path, game_dir: Option<&Path>) -> R<CachePlan> {
    if !picked.is_absolute() || !picked.is_dir() {
        return Err(tr!("tools.cache.pick_existing"));
    }
    let to = picked.join("vicity-cache");
    let same = norm(&to) == norm(from);
    if !same {
        if within(&to, from) {
            return Err(tr!("tools.cache.inside_cache"));
        }
        if within(from, &to) {
            return Err(tr!("tools.cache.already_inside"));
        }
        if let Some(g) = game_dir.filter(|g| !g.as_os_str().is_empty())
            && within(&to, g)
        {
            return Err(tr!("tools.cache.in_game_folder"));
        }
    }
    let (bytes, files) = if from.is_dir() { count(from) } else { (0, 0) };
    let existing = if same || !to.is_dir() {
        0
    } else {
        count(&to).1
    };
    Ok(CachePlan {
        from: from.display().to_string(),
        to: to.display().to_string(),
        bytes,
        files,
        same,
        existing,
    })
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            files_under(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

/// One file of a move, done: renamed (same drive) or copied (another drive; the original goes once all are in).
/// `aside`: a file of the same name that was in `to`, renamed beside it until the move is done (a failed move
/// puts it back, a finished one deletes it).
enum Moved {
    Renamed {
        from: PathBuf,
        to: PathBuf,
        aside: Option<PathBuf>,
    },
    Copied {
        to: PathBuf,
        aside: Option<PathBuf>,
    },
}

/// `dest` renamed to `dest.vicity-old` (a free name), when it is there.
fn set_aside(dest: &Path) -> io::Result<Option<PathBuf>> {
    if !dest.exists() {
        return Ok(None);
    }
    let mut n = 0u32;
    loop {
        let mut name = dest.as_os_str().to_owned();
        name.push(if n == 0 {
            ".vicity-old".to_owned()
        } else {
            format!(".vicity-old{n}")
        });
        let aside = PathBuf::from(name);
        if !aside.exists() {
            fs::rename(dest, &aside)?;
            return Ok(Some(aside));
        }
        n += 1;
    }
}

/// Moves the cache `from` into `to` (merged with what is there; a file of the same name there is replaced). On
/// one drive files are renamed (nothing is copied); across drives they are copied, and the originals deleted
/// only once every one is in. A failure puts what was moved back (and the files it replaced) and leaves the cache
/// where it was. `progress` gets (bytes done, bytes in all) now and then.
pub fn move_cache(from: &Path, to: &Path, progress: &dyn Fn(u64, u64)) -> R<()> {
    if !from.is_dir() {
        return fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()));
    }
    // A folder of the same drive that is not there yet: one rename, instant.
    let to_was_there = to.exists();
    if !to_was_there && fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let mut files = Vec::new();
    files_under(from, &mut files).map_err(|e| tr!("tools.cache.unreadable", error = e))?;
    let total: u64 = files
        .iter()
        .map(|f| fs::metadata(f).map_or(0, |m| m.len()))
        .sum();
    let mut done_bytes = 0u64;
    let mut said = Instant::now();
    progress(0, total);
    let mut moved: Vec<Moved> = Vec::new();
    let step = |f: &Path| -> io::Result<Moved> {
        let rel = f.strip_prefix(from).map_err(io::Error::other)?;
        let dest = to.join(rel);
        if let Some(p) = dest.parent() {
            fs::create_dir_all(p)?;
        }
        let aside = set_aside(&dest)?;
        let back = |aside: &Option<PathBuf>| {
            if let Some(a) = aside {
                let _ = fs::rename(a, &dest);
            }
        };
        match fs::rename(f, &dest) {
            Ok(()) => Ok(Moved::Renamed {
                from: f.to_path_buf(),
                to: dest.clone(),
                aside,
            }),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices || e.raw_os_error() == Some(17) => {
                let part = dest.with_extension("vicity-part");
                match fs::copy(f, &part).and_then(|_| fs::rename(&part, &dest)) {
                    Ok(()) => Ok(Moved::Copied {
                        to: dest.clone(),
                        aside,
                    }),
                    Err(e) => {
                        let _ = fs::remove_file(&part);
                        back(&aside);
                        Err(e)
                    }
                }
            }
            Err(e) => {
                back(&aside);
                Err(e)
            }
        }
    };
    for f in &files {
        let len = fs::metadata(f).map_or(0, |m| m.len());
        match step(f) {
            Ok(m) => moved.push(m),
            Err(e) => {
                // Back as it was: renamed files return, copies made here go, files they replaced come back.
                let mut all_back = true;
                for m in moved.iter().rev() {
                    let (dest, aside) = match m {
                        Moved::Renamed { from, to, aside } => {
                            if fs::rename(to, from).is_err() {
                                all_back = false;
                                continue;
                            }
                            (to, aside)
                        }
                        Moved::Copied { to, aside } => {
                            if fs::remove_file(to).is_err() {
                                all_back = false;
                                continue;
                            }
                            (to, aside)
                        }
                    };
                    if let Some(a) = aside
                        && fs::rename(a, dest).is_err()
                    {
                        all_back = false;
                    }
                }
                if !all_back {
                    // Nothing more is deleted: what could not go back stays where it is now.
                    return Err(tr!(
                        "tools.cache.move_failed_stuck",
                        file = f.display(),
                        error = e,
                        to = to.display(),
                        from = from.display()
                    ));
                }
                // A folder made here holds nothing else now: its empty folders go.
                if !to_was_there {
                    remove_empty_dirs(to);
                }
                return Err(tr!(
                    "tools.cache.move_failed",
                    file = f.display(),
                    error = e
                ));
            }
        }
        done_bytes += len;
        if said.elapsed() > Duration::from_millis(250) {
            progress(done_bytes, total);
            said = Instant::now();
        }
    }
    progress(total, total);
    // Every file is in its new place: the files it replaced go, then the old folder (on another drive, the
    // originals with it).
    for m in &moved {
        if let Moved::Renamed { aside: Some(a), .. } | Moved::Copied { aside: Some(a), .. } = m {
            let _ = fs::remove_file(a);
        }
    }
    let _ = fs::remove_dir_all(from);
    Ok(())
}

/// Removes `dir` and the folders under it that hold no file (a folder with a file in it stays, with its parents).
fn remove_empty_dirs(dir: &Path) {
    if let Ok(list) = fs::read_dir(dir) {
        for e in list.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty_dirs(&e.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

// ---------- Downloads, AMD Software, bindings.ini ----------

/// What the Downloads card shows.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Downloads {
    pub xess: bool,
    pub dlss: bool,
    pub anr: bool,
    pub sixm_installed: bool,
    /// The sixm version in the install ("" for none).
    pub sixm: String,
}

pub fn downloads(root: &Path) -> Downloads {
    let d = crate::addons::Dirs::new(root);
    Downloads {
        xess: crate::addons::has_xess(&d),
        dlss: crate::addons::has_dlss(&d),
        sixm_installed: crate::addons::sixm_have(&d),
        anr: crate::addons::has_anr(&d),
        sixm: crate::addons::sixm_version(&d),
    }
}

/// AMD Fluid Motion Frames: AMD Software (Adrenalin), which alone turns it on.
pub fn open_amd_software() -> R<()> {
    let exe = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join(r"AMD\CNext\CNext\RadeonSoftware.exe");
    if !exe.is_file() {
        return Err(tr!("tools.amd_software_missing"));
    }
    std::process::Command::new(exe)
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Match the engine's default search order, including installs without a
/// bundled bindings.ini where F10 saves to the player's local folder.
fn bindings_file(root: &Path, local: impl FnOnce() -> Option<PathBuf>) -> PathBuf {
    let bundled = root.join("bin").join("bindings.ini");
    if bundled.is_file() {
        return bundled;
    }
    local().unwrap_or_else(|| root.join("bindings.ini"))
}

pub fn open_bindings(root: &Path) -> R<()> {
    let p = bindings_file(root, || crate::renamed::local_item("bindings.ini"));
    if !p.is_file() {
        return Err(tr!("tools.bindings_missing"));
    }
    std::process::Command::new("notepad.exe")
        .arg(p)
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::TempDir;

    #[test]
    fn controls_guide_prefers_the_installed_file_then_the_player_copy() {
        let temp = TempDir::new("tools-bindings").unwrap();
        let root = &temp.0;
        let local = root.join("player").join("bindings.ini");
        assert_eq!(bindings_file(root, || Some(local.clone())), local);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let bundled = bin.join("bindings.ini");
        fs::write(&bundled, "MoveUp = W").unwrap();
        assert_eq!(bindings_file(root, || panic!("unexpected migration")), bundled);
    }

    fn ini_of(root: &Path) -> BTreeMap<String, String> {
        settings::load(&root.join("vicity.ini"))
            .unwrap()
            .into_iter()
            .collect()
    }

    fn choices() -> Choices {
        let c = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        BTreeMap::from([
            (
                "Console".into(),
                c(&["Profile", "Ultra PC", "Series X", "Series S"]),
            ),
            ("FrameGen".into(), c(&["Off", "FSR 2x", "XeSS 2x"])),
            (
                "D_texture_detail".into(),
                c(&["Profile", "full", "1 level down"]),
            ),
            ("StreamBudget".into(), c(&["Auto", "1600 MB", "6000 MB"])),
            ("Theme".into(), c(&["Purple", "Red"])),
            ("Language".into(), c(&["English", "Deutsch"])),
            ("AutoHideHelp".into(), c(&["Off", "On"])),
            ("Window".into(), c(&["Borderless", "Windowed"])),
        ])
    }

    fn keys() -> Vec<String> {
        choices().into_keys().collect()
    }

    #[test]
    fn reset_all_keeps_folders_look_and_marks() {
        let t = TempDir::new("tools-reset").unwrap();
        let ini = t.join("vicity.ini");
        fs::write(
            &ini,
            "\u{feff}GameDir=D:\\Game\r\nCacheDir=E:\\c\\vicity-cache\r\nTheme=Red\r\nLanguage=Deutsch\r\nSmoothOnce=4\r\n\
             FrameGen=FSR 2x\r\nExtra=CAPTION=detail\r\nTesterKey=abc\r\nWindow=Windowed\r\nOwnKey=kept\r\n",
        )
        .unwrap();
        reset_all(&ini).unwrap();
        let s = ini_of(t.0.as_path());
        assert_eq!(s["GameDir"], "D:\\Game");
        assert_eq!(s["CacheDir"], "E:\\c\\vicity-cache");
        assert_eq!(s["Theme"], "Red");
        assert_eq!(s["Language"], "Deutsch");
        assert_eq!(s["SmoothOnce"], "4");
        assert_eq!(s["FrameGen"], "Off");
        assert_eq!(s["Extra"], "");
        assert_eq!(s["TesterKey"], "");
        assert_eq!(s["Window"], "Borderless");
        assert_eq!(s["Profile"], "Auto");
        assert_eq!(s["OwnKey"], "kept");
    }

    #[test]
    fn game_settings_reset_keeps_the_old_file() {
        let t = TempDir::new("tools-game").unwrap();
        let dir = t.join("data").join("1A2B3C4D");
        assert!(!reset_game_settings(&t.0, "1A2B3C4D").unwrap());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.ini"), "new").unwrap();
        fs::write(dir.join("settings.ini.old"), "older").unwrap();
        assert!(reset_game_settings(&t.0, "1A2B3C4D").unwrap());
        assert!(!dir.join("settings.ini").exists());
        assert_eq!(
            fs::read_to_string(dir.join("settings.ini.old")).unwrap(),
            "new"
        );
    }

    #[test]
    fn settings_export_and_import() {
        let t = TempDir::new("tools-export").unwrap();
        fs::write(
            t.join("vicity.ini"),
            "GameDir=D:\\Game\r\nFrameGen=XeSS 2x\r\nD_texture_detail=\u{2605} full\r\nExtra=DLL=evil.dll\r\n",
        )
        .unwrap();
        fs::write(t.join("vicity.ps1"), "").unwrap();
        let out = t.join("my-settings.vicity.ini");
        let n = export_settings(&t.0, &out, &keys()).unwrap();
        assert_eq!(n, keys().len());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains("FrameGen=XeSS 2x\r\n"));
        assert!(!text.contains("GameDir") && !text.contains("Extra") && !text.contains("evil"));
        // Never over the install's own files, and only to a .ini.
        assert!(export_settings(&t.0, &t.join("vicity.ini"), &keys()).is_err());
        assert!(export_settings(&t.0, &t.join("profiles.json"), &keys()).is_err());
        assert!(export_settings(&t.0, &t.join("x.dll"), &keys()).is_err());
        assert!(
            fs::read_to_string(t.join("vicity.ini"))
                .unwrap()
                .contains("Extra=DLL=evil.dll")
        );
        // Read back: values from the lists only, the star and letter case forgiven; nothing free-form.
        fs::write(
            &out,
            "\u{feff}FrameGen=fsr 2X\r\nD_texture_detail=\u{2605} full\r\nWindow=Huge\r\nGameDir=C:\\x\r\nExtra=A=1\r\nconsole=Ultra PC\r\n",
        )
        .unwrap();
        let got = read_settings_file(&out, &choices()).unwrap();
        assert_eq!(
            got,
            BTreeMap::from([
                ("Console".into(), "Ultra PC".into()),
                ("D_texture_detail".into(), "full".into()),
                ("FrameGen".into(), "FSR 2x".into()),
            ])
        );
        fs::write(&out, "nothing=here\r\n").unwrap();
        assert!(read_settings_file(&out, &choices()).is_err());
    }

    #[test]
    fn slots_save_and_load() {
        let t = TempDir::new("tools-slots").unwrap();
        fs::write(
            t.join("vicity.ini"),
            "Profile=Low end\r\nFrameGen=FSR 2x\r\nTheme=Red\r\nConsole=\u{2605} Ultra PC\r\nExtra=CAPTION=detail;INPUT_SCRIPT=a;;VICITY_X=1\r\n",
        )
        .unwrap();
        assert_eq!(slots(&t.0).unwrap(), vec![None, None, None, None]);
        fs::write(t.join("profiles.json"), "\u{feff}").unwrap();
        assert_eq!(slots(&t.0).unwrap(), vec![None, None, None, None]);
        fs::remove_file(t.join("profiles.json")).unwrap();
        assert!(
            slot_load(&t.0, 2, &choices())
                .unwrap_err()
                .contains("Slot 2 is empty")
        );
        slot_save(&t.0, 2, &keys()).unwrap();
        let got = slots(&t.0).unwrap();
        assert_eq!(got[1].as_ref().unwrap().profile, "Low end");
        assert!(got[0].is_none() && got[2].is_none());
        let raw = fs::read_to_string(t.join("profiles.json")).unwrap();
        assert!(raw.starts_with('\u{feff}'));
        let v: serde_json::Value =
            serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(v["Slot2"]["Extra"], "CAPTION=detail;VICITY_X=1");
        assert_eq!(v["Slot2"]["Settings"]["Console"], "Ultra PC");
        assert!(v["Slot2"]["Settings"].get("Theme").is_none());
        assert!(v["Slot2"]["Saved"].as_str().unwrap().contains('T'));
        // Another slot keeps the first.
        slot_save(&t.0, 4, &keys()).unwrap();
        assert!(slots(&t.0).unwrap()[1].is_some());
        // A slot from the classic launcher: values checked against the lists, stars and letter case forgiven.
        fs::write(
            t.join("profiles.json"),
            "\u{feff}{\"Slot1\":{\"Profile\":\"ultra\",\"Extra\":\"A=1;INPUT_SCRIPT=x\",\"Settings\":{\"FrameGen\":\"XeSS 2x\",\
             \"D_texture_detail\":\"\u{2605} full\",\"Window\":\"Huge\",\"StreamBudget\":\"4200 mb\",\"Theme\":\"Red\",\"Gone\":\"1\"},\
             \"Saved\":\"2026-12-10T10:00:00\"},\"Slot3\":{\"Profile\":\"Auto\"}}",
        )
        .unwrap();
        let l = slot_load(&t.0, 1, &choices()).unwrap();
        assert_eq!(l.profile.as_deref(), Some("Ultra"));
        assert_eq!(l.extra, "A=1");
        assert_eq!(
            l.values,
            BTreeMap::from([
                ("D_texture_detail".into(), "full".into()),
                ("FrameGen".into(), "XeSS 2x".into()),
                ("StreamBudget".into(), "4200 mb".into()),
            ])
        );
        // A slot without settings is empty, as the classic launcher reads it.
        assert!(slots(&t.0).unwrap()[2].is_none());
        assert!(slot_load(&t.0, 5, &choices()).is_err());
        // A file that cannot be read is not written over.
        fs::write(t.join("profiles.json"), "{ not json").unwrap();
        assert!(slots(&t.0).is_err());
        assert!(slot_save(&t.0, 1, &keys()).is_err());
        assert_eq!(
            fs::read_to_string(t.join("profiles.json")).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn mb_values() {
        assert!(is_mb("4200") && is_mb("4200 MB") && is_mb("4200mb"));
        assert!(!is_mb("MB") && !is_mb("42 GB") && !is_mb("") && !is_mb("-1"));
    }

    fn put(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn cache_move_checks_where_it_goes() {
        let t = TempDir::new("tools-cacheplan").unwrap();
        let cache = t.join("a").join("vicity-cache");
        put(&cache.join("pipelines").join("created-pipelines.bin"), "pp");
        put(&cache.join("x.bin"), "xxxx");
        let game = t.join("game");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(t.join("b")).unwrap();
        let p = cache_plan(&cache, &t.join("b"), Some(&game)).unwrap();
        assert!(!p.same);
        assert_eq!((p.files, p.bytes, p.existing), (2, 6, 0));
        assert_eq!(p.to, t.join("b").join("vicity-cache").display().to_string());
        assert!(cache_plan(&cache, &t.join("a"), Some(&game)).unwrap().same);
        // Not into itself, not around itself, not into the game folder, only a folder that exists.
        assert!(cache_plan(&cache, &cache.join("pipelines"), None).is_err());
        assert!(cache_plan(&cache, &cache, None).is_err());
        assert!(cache_plan(&cache.join("pipelines"), &cache.join(".."), None).is_err());
        assert!(cache_plan(&cache, &game, Some(&game)).is_err());
        assert!(cache_plan(&cache, &t.join("nope"), None).is_err());
        assert!(cache_plan(&cache, Path::new("relative"), None).is_err());
    }

    #[test]
    fn cache_moves_and_merges() {
        let t = TempDir::new("tools-cachemove").unwrap();
        let from = t.join("a").join("vicity-cache");
        put(&from.join("pipelines").join("created-pipelines.bin"), "new");
        put(&from.join("x.bin"), "x");
        // Into a folder that is not there: one rename.
        let to = t.join("b").join("vicity-cache");
        fs::create_dir_all(t.join("b")).unwrap();
        move_cache(&from, &to, &|_, _| {}).unwrap();
        assert!(!from.exists());
        assert_eq!(fs::read_to_string(to.join("x.bin")).unwrap(), "x");
        // Into one that has files: merged, the cache's file of the same name replacing the one there.
        let back = t.join("a").join("vicity-cache");
        put(&back.join("pipelines").join("created-pipelines.bin"), "old");
        put(&back.join("other.bin"), "o");
        let said = std::cell::Cell::new((0, 0));
        move_cache(&to, &back, &|d, a| said.set((d, a))).unwrap();
        assert!(!to.exists());
        assert_eq!(
            fs::read_to_string(back.join("pipelines").join("created-pipelines.bin")).unwrap(),
            "new"
        );
        assert_eq!(fs::read_to_string(back.join("other.bin")).unwrap(), "o");
        assert_eq!(fs::read_to_string(back.join("x.bin")).unwrap(), "x");
        assert_eq!(said.get(), (4, 4));
        // The replaced file set aside meanwhile is gone.
        assert!(
            !back
                .join("pipelines")
                .join("created-pipelines.bin.vicity-old")
                .exists()
        );
        // No cache yet: the folder is made.
        let none = t.join("c").join("vicity-cache");
        move_cache(&t.join("missing"), &none, &|_, _| {}).unwrap();
        assert!(none.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn cache_move_that_fails_puts_everything_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("tools-cachefail").unwrap();
        let from = t.join("a").join("vicity-cache");
        put(&from.join("1.bin"), "1");
        put(&from.join("2.bin"), "2");
        put(&from.join("3.bin"), "3");
        let to = t.join("b").join("vicity-cache");
        put(&to.join("keep.bin"), "k");
        // A file of the same name as one moved before the failure: it comes back as it was.
        put(&to.join("1.bin"), "theirs");
        // One file held open without sharing delete: it cannot be moved.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(from.join("2.bin"))
            .unwrap();
        let r = move_cache(&from, &to, &|_, _| {});
        drop(held);
        assert!(r.unwrap_err().contains("stays where it was"));
        for n in ["1.bin", "2.bin", "3.bin"] {
            assert_eq!(
                fs::read_to_string(from.join(n)).unwrap(),
                &n[..1],
                "{n} is back"
            );
        }
        assert!(!to.join("2.bin").exists() && !to.join("3.bin").exists());
        assert_eq!(fs::read_to_string(to.join("1.bin")).unwrap(), "theirs");
        assert!(to.join("keep.bin").is_file());
        assert!(!to.join("1.bin.vicity-old").exists());
        // Into a folder that was not there: it goes again (its rename as a whole fails while a file is held).
        let fresh = t.join("c").join("vicity-cache");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(from.join("2.bin"))
            .unwrap();
        let r = move_cache(&from, &fresh, &|_, _| {});
        drop(held);
        assert!(r.is_err());
        assert!(!fresh.exists());
        assert_eq!(fs::read_dir(&from).unwrap().count(), 3);
    }
}
