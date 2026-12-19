//! Saves: what each story slot holds, read from the game's own save files,
//! and backups the player can make, restore and delete; import and export.
//!
//! A slot is a connected-storage container folder (`SARC0003~<hash>`) with
//! numbered versions (`v7`), each holding "Save Game Data" as file `0`: the
//! game's ASAV container. Its first 0x170 bytes are not encrypted and say what
//! the load menu shows (layout as Save Garage documents it, engine/xboxsave.py):
//!
//! ```text
//!   0x000  "ASAV"
//!   0x008  u32 kind: 1 a story save
//!   0x020  u64 when the game saved, Unix seconds (UTC)
//!   0x028  the title the load menu shows, UTF-16LE, 128 units ("(Autosave) Day Release")
//!   0x128  the slot's name, ASCII ("SARC0003"; SARC0015 is the Autosave)
//!   0x150  u32 0x10000 on the Autosave
//!   0x158  f32 completion percentage
//!   0x15C  u32 the slot's number (0-14 manual saves, 15 the Autosave)
//! ```
//!
//! Nothing here writes into a save: backups, restores and imports copy whole
//! folders, and every restore or import keeps what it replaces as a backup.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fetch::{self, Existing, R, TempDir};
use crate::i18n::tr;

const HEADER: usize = 0x170;
const STORY: u32 = 1;
/// The one player of the title's saves (as the engine keeps them).
const USER: &str = "0009000000000001";
/// The note an own backup keeps beside the saves (what it was made for).
const NOTE: &str = "vicity-backup.txt";
/// The notes the launcher writes there (English in the file; the window gets them in the player's language).
const NOTE_RESTORE: &str = "Before restoring"; // i18n-ignore
const NOTE_IMPORT: &str = "Before an import"; // i18n-ignore
const NOTE_PRESET: &str = "Before loading a preset"; // i18n-ignore

/// A backup's note as the window shows it.
fn note_shown(note: &str) -> String {
    match note {
        NOTE_RESTORE => tr!("saves.note.restoring"),
        NOTE_IMPORT => tr!("saves.note.import"),
        NOTE_PRESET => tr!("saves.note.preset"),
        _ => note.to_owned(),
    }
}

/// One story slot as the game's load menu shows it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Slot {
    pub slot: String,
    pub index: u32,
    pub autosave: bool,
    pub title: String,
    pub percent: f32,
    /// Unix seconds.
    pub saved: u64,
}

/// A copy of the saves.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// The folder's name, what restore and delete name it by.
    pub id: String,
    /// "play": made before a Play (the newest 3 are kept); "own": made here (kept until deleted).
    pub kind: String,
    /// What it was made for ("Before restoring", ...); "" for none.
    pub note: String,
    /// `yyyyMMdd-HHmmss`, local time.
    pub stamp: String,
    pub slots: Vec<Slot>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Saves {
    pub slots: Vec<Slot>,
    pub backups: Vec<Backup>,
}

/// The slot a container file holds, if it is a story save.
pub(crate) fn parse(raw: &[u8]) -> Option<Slot> {
    if raw.len() < HEADER || &raw[..4] != b"ASAV" {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap_or_default());
    if u32_at(0x8) != STORY {
        return None;
    }
    let saved = u64::from_le_bytes(raw[0x20..0x28].try_into().unwrap_or_default());
    let units: Vec<u16> = raw[0x28..0x128]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    let title = String::from_utf16_lossy(&units).trim().to_owned();
    let slot: String = raw[0x128..0x150]
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let percent = f32::from_le_bytes(raw[0x158..0x15C].try_into().unwrap_or_default());
    let index = u32_at(0x15C);
    Some(Slot {
        autosave: index == 15 || slot == "SARC0015",
        slot,
        index,
        title,
        percent: if percent.is_finite() {
            percent.clamp(0.0, 100.0)
        } else {
            0.0
        },
        saved,
    })
}

/// The header of a slot folder's newest version that reads as a story save.
fn read_slot(dir: &Path) -> Option<Slot> {
    let mut versions: Vec<(u32, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e
                .file_name()
                .to_string_lossy()
                .strip_prefix('v')?
                .parse()
                .ok()?;
            Some((n, e.path()))
        })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(v.0));
    // (The game may be writing the newest one right now: an unreadable one falls back to the one before.)
    versions.into_iter().find_map(|(_, v)| {
        let mut raw = vec![0u8; HEADER];
        fs::File::open(v.join("0"))
            .ok()?
            .read_exact(&mut raw)
            .ok()?;
        parse(&raw)
    })
}

pub(crate) fn is_slot_dir(name: &str) -> bool {
    name.split_once('~').is_some_and(|(n, _)| {
        n.len() == 8 && n.starts_with("SARC") && n[4..].bytes().all(|b| b.is_ascii_digit())
    })
}

/// Folders kept beside the saves that hold other copies of them: the backups,
/// and what a restore or import set aside. A folder of a title's data (what
/// Open folder shows) holds them; only its `saves` are the saves.
fn beside_saves(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // (`.jaxe-`: set aside by a launcher from before the rename to ViCity.)
    n == "backups" || n == "auto-backups" || n.contains(".vicity-") || n.contains(".jaxe-")
}

/// The save folders (`SARC0003~...`, `Player~...`) under `dir`, a few levels
/// down (not in backups beside them).
fn container_dirs(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if beside_saves(&name) {
            continue;
        }
        let save = is_slot_dir(&name) || name.starts_with("Player~");
        if save {
            out.push(e.path());
        } else if depth > 0 {
            container_dirs(&e.path(), depth - 1, out);
        }
    }
}

/// The story slots under a saves folder (or a backup of one): the Autosave
/// first, then by number; one per slot (the newest).
pub fn slots_in(dir: &Path) -> Vec<Slot> {
    let mut dirs = Vec::new();
    container_dirs(dir, 4, &mut dirs);
    let mut slots: Vec<Slot> = Vec::new();
    for d in dirs {
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !is_slot_dir(&name) {
            continue;
        }
        let Some(s) = read_slot(&d) else { continue };
        match slots.iter_mut().find(|x| x.slot == s.slot) {
            Some(x) if x.saved < s.saved => *x = s,
            Some(_) => {}
            None => slots.push(s),
        }
    }
    slots.sort_by_key(|s| (!s.autosave, s.index));
    slots
}

fn title_dir(root: &Path, title_id: &str) -> PathBuf {
    root.join("data").join(title_id)
}

fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
}

/// The saves and every backup, newest backup first.
pub fn list(root: &Path, title_id: &str) -> Saves {
    let dir = title_dir(root, title_id);
    let mut backups = Vec::new();
    for (folder, kind) in [("auto-backups", "play"), ("backups", "own")] {
        let Ok(rd) = fs::read_dir(dir.join(folder)) else {
            continue;
        };
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            let stamp = id.strip_prefix("save-").unwrap_or(&id).to_owned();
            if !e.file_type().is_ok_and(|t| t.is_dir()) || !is_stamp(&stamp) {
                continue;
            }
            backups.push(Backup {
                note: note_shown(
                    fs::read_to_string(e.path().join(NOTE))
                        .unwrap_or_default()
                        .trim(),
                ),
                slots: slots_in(&e.path()),
                kind: kind.to_owned(),
                id,
                stamp,
            });
        }
    }
    backups.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    Saves {
        slots: slots_in(&dir.join("saves")),
        backups,
    }
}

/// The folder of one backup, checked to be one (no other path can be named).
fn backup_dir(root: &Path, title_id: &str, kind: &str, id: &str) -> R<PathBuf> {
    let (folder, ok) = match kind {
        "play" => (
            "auto-backups",
            id.strip_prefix("save-").is_some_and(is_stamp),
        ),
        "own" => ("backups", is_stamp(id)),
        _ => ("", false),
    };
    let p = title_dir(root, title_id).join(folder).join(id);
    if !ok || !p.is_dir() {
        return Err(tr!("saves.backup_gone"));
    }
    Ok(p)
}

/// A backup of the saves as they are now (and of the game's storage, with
/// `storage`), kept until deleted. Its id; None when there is nothing to keep.
fn backup_now(root: &Path, title_id: &str, note: &str, storage: bool) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let saves = dir.join("saves");
    let full = |p: &Path| fs::read_dir(p).is_ok_and(|mut rd| rd.next().is_some());
    // The storage alone is kept, too (saves deleted to start afresh): an import replaces it.
    if !full(&saves) && !(storage && full(&dir.join("storage"))) {
        return Ok(None);
    }
    let mut id = crate::start::stamp();
    // Two in one second (a backup, then a restore): the next free second.
    while dir.join("backups").join(&id).exists() {
        id = next_second(&id);
    }
    let to = dir.join("backups").join(&id);
    let made = fetch::copy_tree(&saves, &to, Existing::Replace, &[]).and_then(|()| {
        if storage && dir.join("storage").is_dir() {
            fetch::copy_tree(
                &dir.join("storage"),
                &to.join("storage"),
                Existing::Replace,
                &[],
            )?;
        }
        if note.is_empty() {
            Ok(())
        } else {
            fs::create_dir_all(&to)?;
            fs::write(to.join(NOTE), note)
        }
    });
    if let Err(e) = made {
        let _ = fs::remove_dir_all(&to);
        return Err(tr!("saves.backup_not_made", error = e));
    }
    Ok(Some(id))
}

/// `yyyyMMdd-HHmmss` one second on (a name, not a date: 59 goes to 60).
fn next_second(id: &str) -> String {
    let n: u64 = id[9..].parse().unwrap_or(0) + 1;
    format!("{}-{n:06}", &id[..8])
}

pub fn make_backup(root: &Path, title_id: &str) -> R<String> {
    backup_now(root, title_id, "", false)?.ok_or_else(|| tr!("saves.nothing_to_back_up"))
}

pub fn delete_backup(root: &Path, title_id: &str, id: &str) -> R<()> {
    let p = backup_dir(root, title_id, "own", id)?;
    fs::remove_dir_all(&p).map_err(|e| tr!("saves.backup_not_deleted", error = e))
}

/// Puts `from` (a full saves folder) in place of the saves, the saves there
/// now kept as a backup first. `storage` in `from` replaces the game's storage.
fn put_in_place(root: &Path, title_id: &str, from: &Path, note: &str) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let has_storage = from.join("storage").is_dir();
    let kept = backup_now(root, title_id, note, has_storage)?;
    let mut names = vec!["saves"];
    if has_storage {
        names.push("storage");
    }
    // What is there now, set aside (renamed: nothing is copied or lost) until the new ones are in.
    let mut aside: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for n in names {
        let cur = dir.join(n);
        let old = dir.join(format!("{n}.vicity-old"));
        // A leftover of a change that could not be put back: it is in that change's backup.
        let set = fs::remove_dir_all(&old)
            .or_else(|e| if old.exists() { Err(e) } else { Ok(()) })
            .and_then(|()| {
                if cur.exists() {
                    fs::rename(&cur, &old).map(|()| Some(old))
                } else {
                    Ok(None)
                }
            });
        match set {
            Ok(old) => aside.push((cur, old)),
            Err(e) => {
                return Err(undo(&aside, &kept, &tr!("saves.not_replaced", error = e)));
            }
        }
    }
    let copied = fetch::copy_tree(from, &dir.join("saves"), Existing::Replace, &["storage"])
        .and_then(|()| {
            let _ = fs::remove_file(dir.join("saves").join(NOTE));
            if has_storage {
                fetch::copy_tree(
                    &from.join("storage"),
                    &dir.join("storage"),
                    Existing::Replace,
                    &[],
                )?;
            }
            Ok(())
        });
    if let Err(e) = copied {
        return Err(undo(
            &aside,
            &kept,
            &tr!("saves.not_put_in_place", error = e),
        ));
    }
    for (_, old) in aside {
        if let Some(old) = old {
            let _ = fs::remove_dir_all(old);
        }
    }
    Ok(kept)
}

/// Puts what `put_in_place` set aside back; the error to show, saying whether that worked.
fn undo(aside: &[(PathBuf, Option<PathBuf>)], kept: &Option<String>, what: &str) -> String {
    let mut ok = true;
    for (cur, old) in aside.iter().rev() {
        // The part of the new ones copied so far goes (aside, if it cannot be deleted: a file held open).
        if cur.exists() && fs::remove_dir_all(cur).is_err() {
            let failed = cur.with_extension(format!("vicity-failed-{}", crate::start::stamp()));
            ok &= fs::rename(cur, failed).is_ok();
        }
        if let Some(old) = old {
            ok &= !cur.exists() && fs::rename(old, cur).is_ok();
        }
    }
    match (ok, kept) {
        (true, _) => tr!("saves.undo.as_they_were", what = what),
        (false, Some(id)) => tr!(
            "saves.undo.restore_backup",
            what = what,
            when = stamp_text(id)
        ),
        (false, None) => tr!("saves.undo.incomplete", what = what),
    }
}

/// `yyyyMMdd-HHmmss` as `yyyy-MM-dd HH:mm:ss`.
fn stamp_text(id: &str) -> String {
    if !is_stamp(id) {
        return id.to_owned();
    }
    format!(
        "{}-{}-{} {}:{}:{}",
        &id[..4],
        &id[4..6],
        &id[6..8],
        &id[9..11],
        &id[11..13],
        &id[13..15]
    )
}

/// Restores a backup; the id of the backup made of the saves it replaced.
pub fn restore(root: &Path, title_id: &str, kind: &str, id: &str) -> R<Option<String>> {
    let from = backup_dir(root, title_id, kind, id)?;
    // Copied out first: the backup made of the saves now could otherwise replace it (Play's keep only 3).
    let tmp = TempDir::new("restore")?;
    fetch::copy_tree(&from, &tmp.join("saves"), Existing::Replace, &[])
        .map_err(|e| tr!("saves.backup_unreadable", error = e))?;
    put_in_place(root, title_id, &tmp.join("saves"), NOTE_RESTORE)
}

/// `Import-SaveFrom` for a zip or a folder: its save folders (`SARC...~`,
/// `Player~...`) become the title's saves, its `storage` the game's storage.
/// The number of save folders and the backup of what was there.
pub fn import(root: &Path, title_id: &str, path: &Path) -> R<(usize, Option<String>)> {
    import_noted(root, title_id, path, NOTE_IMPORT, false)
}

/// `preset`: a save preset (Load Save Preset), which holds the story's slots only: unpacked within a save's size
/// ([`fetch::SAVE_UNPACKED`]), and with no profile of its own the player's (`Player~`, `SettingsProfileSettings~`)
/// stays, as for the Benchmark and Tune ([`crate::bench::is_profile`]); without one the game opens with its
/// first-start screens.
fn import_noted(
    root: &Path,
    title_id: &str,
    path: &Path,
    note: &str,
    preset: bool,
) -> R<(usize, Option<String>)> {
    let tmp = TempDir::new("import")?;
    let inp = tmp.join("in");
    if path.is_dir() {
        fetch::copy_tree(path, &inp, Existing::Replace, &[]).map_err(|e| e.to_string())?;
    } else if preset {
        fetch::unzip_capped(path, &inp, fetch::SAVE_UNPACKED, fetch::SAVE_ENTRIES)?;
    } else {
        fetch::unzip(path, &inp)?;
    }
    let mut dirs = Vec::new();
    container_dirs(&inp, 6, &mut dirs);
    // A slot twice (two copies of the saves in it): their versions would mix into one.
    let mut seen = std::collections::HashSet::new();
    if let Some(d) = dirs
        .iter()
        .find(|d| !seen.insert(d.file_name().unwrap_or_default().to_ascii_lowercase()))
    {
        return Err(tr!(
            "saves.twice",
            name = d.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    if dirs.is_empty() {
        return Err(tr!("saves.no_slots"));
    }
    let container = tmp.join("saves").join(USER).join(format!(
        "00000000-0000-0000-0000-0000{}",
        title_id.to_ascii_lowercase()
    ));
    for d in &dirs {
        let name = d.file_name().unwrap_or_default();
        fetch::copy_tree(d, &container.join(name), Existing::Replace, &[])
            .map_err(|e| e.to_string())?;
    }
    let named = |d: &PathBuf| {
        d.file_name()
            .is_some_and(|n| crate::bench::is_profile(&n.to_string_lossy()))
    };
    if preset && !dirs.iter().any(named) {
        // The player's profile, copied (the saves there now are still kept whole as a backup first).
        for p in crate::bench::profile_dirs(root, title_id) {
            let to = container.join(p.file_name().unwrap_or_default());
            fetch::copy_tree(&p, &to, Existing::Replace, &[]).map_err(|e| e.to_string())?;
        }
    }
    let mut storage = Vec::new();
    find_named(&inp, "storage", 6, &mut storage);
    if let Some(st) = storage.first() {
        fetch::copy_tree(
            st,
            &tmp.join("saves").join("storage"),
            Existing::Replace,
            &[],
        )
        .map_err(|e| e.to_string())?;
    }
    let kept = put_in_place(root, title_id, &tmp.join("saves"), note)?;
    Ok((dirs.len(), kept))
}

/// A save shipped with the release in `saves\presets` (Load Save Preset).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    /// The zip's file name, what loading names it by.
    pub file: String,
    /// Its name without `.zip`.
    pub name: String,
    pub size: u64,
}

fn presets_dir(root: &Path) -> PathBuf {
    root.join("saves").join("presets")
}

/// The save presets in the install's `saves\presets\*.zip`, by name: downloaded from the saves catalogue
/// ([`crate::savecat`]; never in the release zip) or put there by the player.
pub fn presets(root: &Path) -> Vec<Preset> {
    let Ok(rd) = fs::read_dir(presets_dir(root)) else {
        return Vec::new();
    };
    let mut out: Vec<Preset> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let name = file
                .len()
                .checked_sub(4)
                .filter(|&n| {
                    n > 0 && file.is_char_boundary(n) && file[n..].eq_ignore_ascii_case(".zip")
                })
                .map(|n| file[..n].to_owned())?;
            Some(Preset {
                size: e.metadata().map_or(0, |m| m.len()),
                file,
                name,
            })
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Load Save Preset (`Load-SavePreset`): one of `presets` (named by its file name, nothing else) put in place of
/// the saves, which are kept as a backup first. As `import`, but the player's profile stays when the preset has
/// none (catalogue presets never do), and the zip may unpack to a save's size only.
pub fn load_preset(root: &Path, title_id: &str, file: &str) -> R<(usize, Option<String>)> {
    if !presets(root).iter().any(|p| p.file == file) {
        return Err(tr!("saves.preset_gone"));
    }
    import_noted(
        root,
        title_id,
        &presets_dir(root).join(file),
        NOTE_PRESET,
        true,
    )
}

/// Saves found in another install (Import Save with another install's vicity-engine.exe).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Other {
    /// The other install's folder of this title's data (`...\data\<title id>`).
    pub from: String,
    pub slots: Vec<Slot>,
    /// It has the game's storage, too (it replaces this install's).
    pub storage: bool,
}

/// The data folder of this title in the install `picked` names (its folder, or a file in it such as its
/// `bin\vicity-engine.exe`): `<folder>\data\<id>`, the one above it, or `%LOCALAPPDATA%\vicity\data\<id>` (`local`), the first
/// with saves that is not this install's own (as `Import-SaveFrom` looks).
pub(crate) fn other_data(
    root: &Path,
    title_id: &str,
    picked: &Path,
    local: Option<&Path>,
) -> Option<PathBuf> {
    let base = if picked.is_file() {
        picked.parent()?
    } else {
        picked
    };
    let mine = fs::canonicalize(title_dir(root, title_id)).ok();
    let mut cands = vec![base.join("data").join(title_id)];
    if let Some(up) = base.parent() {
        cands.push(up.join("data").join(title_id));
    }
    if let Some(l) = local {
        cands.push(l.join("vicity").join("data").join(title_id));
        // Its name before the rename to ViCity (an older install's, or one not moved yet).
        cands.push(l.join("jaxe").join("data").join(title_id));
    }
    cands.into_iter().find(|c| {
        c.join("saves").is_dir() && fs::canonicalize(c).is_ok_and(|c| mine.as_ref() != Some(&c))
    })
}

pub(crate) fn local_appdata() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

/// What another install holds (for the question before its saves are taken).
pub fn other_install(root: &Path, title_id: &str, picked: &Path) -> R<Other> {
    other_in(root, title_id, picked, local_appdata().as_deref())
}

fn other_in(root: &Path, title_id: &str, picked: &Path, local: Option<&Path>) -> R<Other> {
    let from = other_data(root, title_id, picked, local).ok_or_else(|| tr!("saves.other_none"))?;
    Ok(Other {
        slots: slots_in(&from.join("saves")),
        storage: from.join("storage").is_dir(),
        from: from.display().to_string(),
    })
}

/// Import Save from another install (`Import-SaveFrom` with a vicity-engine.exe): its saves (and the game's storage, when
/// it has some) in place of this install's, which are kept as a backup first. `expect` is the folder the window
/// showed: another one found now is refused. The folder the saves came from.
pub fn import_other(root: &Path, title_id: &str, picked: &Path, expect: &str) -> R<String> {
    import_other_in(root, title_id, picked, expect, local_appdata().as_deref())
}

fn import_other_in(
    root: &Path,
    title_id: &str,
    picked: &Path,
    expect: &str,
    local: Option<&Path>,
) -> R<String> {
    let o = other_in(root, title_id, picked, local)?;
    if o.from != expect {
        return Err(tr!("saves.other_changed"));
    }
    let from = PathBuf::from(&o.from);
    // Copied out first, as a backup is: this install's own backup could otherwise be what is read.
    let tmp = TempDir::new("other")?;
    let saves = tmp.join("saves");
    fetch::copy_tree(&from.join("saves"), &saves, Existing::Replace, &[])
        .and_then(|()| {
            if o.storage {
                fetch::copy_tree(
                    &from.join("storage"),
                    &saves.join("storage"),
                    Existing::Replace,
                    &[],
                )
            } else {
                Ok(())
            }
        })
        .map_err(|e| tr!("saves.other_unreadable", error = e))?;
    put_in_place(root, title_id, &saves, NOTE_IMPORT)?;
    Ok(o.from)
}

fn find_named(dir: &Path, name: &str, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if e.file_name().eq_ignore_ascii_case(name) {
            out.push(e.path());
        } else if depth > 0 && !beside_saves(&e.file_name().to_string_lossy()) {
            find_named(&e.path(), name, depth - 1, out);
        }
    }
}

/// Every save in one zip on the desktop (`saves\...` as the title keeps
/// them), which the import here and the classic launcher's take. Its path.
pub fn export(root: &Path, title_id: &str) -> R<PathBuf> {
    let saves = title_dir(root, title_id).join("saves");
    let mut files = Vec::new();
    walk(&saves, &mut files);
    if files.is_empty() {
        return Err(tr!("saves.nothing_to_export"));
    }
    let dest =
        crate::reports::desktop().join(format!("ViCity-saves-{}.zip", crate::start::stamp()));
    let write = || -> R<()> {
        let f = fs::File::create(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for p in files {
            let rel = p.strip_prefix(&saves).map_err(|e| e.to_string())?;
            let name = format!("saves/{}", rel.to_string_lossy().replace('\\', "/"));
            z.start_file(name, opts).map_err(|e| e.to_string())?;
            z.write_all(&fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?)
                .map_err(|e| e.to_string())?;
        }
        z.finish().map(drop).map_err(|e| e.to_string())
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&dest);
    })?;
    Ok(dest)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), out),
            Ok(t) if t.is_file() => out.push(e.path()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(slot: &str, index: u32, title: &str, pct: f32, saved: u64) -> Vec<u8> {
        let mut h = vec![0u8; HEADER + 64];
        h[..4].copy_from_slice(b"ASAV");
        h[4..8].copy_from_slice(&2u32.to_le_bytes());
        h[8..12].copy_from_slice(&STORY.to_le_bytes());
        h[0x20..0x28].copy_from_slice(&saved.to_le_bytes());
        for (i, u) in title.encode_utf16().enumerate() {
            h[0x28 + i * 2..0x2A + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        h[0x128..0x128 + slot.len()].copy_from_slice(slot.as_bytes());
        h[0x158..0x15C].copy_from_slice(&pct.to_le_bytes());
        h[0x15C..0x160].copy_from_slice(&index.to_le_bytes());
        h
    }

    fn put(saves: &Path, slot: &str, v: u32, raw: &[u8]) {
        let d = saves
            .join(USER)
            .join("00000000-0000-0000-0000-00007952987a")
            .join(format!("{slot}~0123456789abcdef"))
            .join(format!("v{v}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("0"), raw).unwrap();
    }

    #[test]
    fn reads_what_the_load_menu_shows() {
        let s = parse(&header(
            "SARC0015",
            15,
            "(Autosave) Day Release",
            70.29,
            1_765_000_000,
        ))
        .unwrap();
        assert_eq!(s.slot, "SARC0015");
        assert!(s.autosave);
        assert_eq!(s.title, "(Autosave) Day Release");
        assert!((s.percent - 70.29).abs() < 0.001);
        assert_eq!(s.saved, 1_765_000_000);
        assert!(parse(b"ASAV").is_none());
        let mut player = header("Player", 0, "Player", 0.0, 1);
        player[8] = 3;
        assert!(parse(&player).is_none());
    }

    #[test]
    fn backup_restore_import_and_export() {
        let root = std::env::temp_dir().join(format!("vicity-saves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "7952987A";
        let saves = root.join("data").join(tid).join("saves");
        put(
            &saves,
            "SARC0015",
            3,
            &header("SARC0015", 15, "(Autosave) A", 10.0, 100),
        );
        // The newest version is being written (cut short): the one before is read.
        put(&saves, "SARC0015", 4, b"ASAV");
        put(
            &saves,
            "SARC0002",
            1,
            &header("SARC0002", 2, "B", 20.0, 200),
        );
        let l = list(&root, tid);
        assert_eq!(l.slots.len(), 2);
        assert_eq!(l.slots[0].slot, "SARC0015");
        assert_eq!(l.slots[0].title, "(Autosave) A");

        let id = make_backup(&root, tid).unwrap();
        // Progress after the backup, then the backup restored.
        put(
            &saves,
            "SARC0015",
            5,
            &header("SARC0015", 15, "(Autosave) C", 30.0, 300),
        );
        assert_eq!(list(&root, tid).slots[0].title, "(Autosave) C");
        let kept = restore(&root, tid, "own", &id).unwrap().unwrap();
        let l = list(&root, tid);
        assert_eq!(l.slots[0].title, "(Autosave) A");
        let before = l.backups.iter().find(|b| b.id == kept).unwrap();
        assert_eq!(before.note, "Before restoring");
        assert_eq!(before.slots[0].title, "(Autosave) C");
        // Nothing but a backup's own folders can be named.
        assert!(restore(&root, tid, "own", "..\\..\\x").is_err());
        assert!(delete_backup(&root, tid, "save-20000101-000000").is_err());

        // An import: a zip of another install's saves.
        let other = root.join("other");
        put(
            &other.join("saves"),
            "SARC0007",
            1,
            &header("SARC0007", 7, "Imported", 55.0, 400),
        );
        let (n, _) = import(&root, tid, &other).unwrap();
        assert_eq!(n, 1);
        let l = list(&root, tid);
        assert_eq!(l.slots.len(), 1);
        assert_eq!(l.slots[0].title, "Imported");
        assert!(l.backups.iter().any(|b| b.note == "Before an import"));
        assert!(
            import(
                &root,
                tid,
                &root.join("data").join(tid).join("backups").join("nothing")
            )
            .is_err()
        );

        // A title's whole data folder (what Open folder shows): its saves, not the older copies in its backups.
        let data = root.join("other2").join(tid);
        put(
            &data.join("saves"),
            "SARC0003",
            2,
            &header("SARC0003", 3, "Now", 60.0, 500),
        );
        put(
            &data.join("backups").join("20260101-000000"),
            "SARC0003",
            9,
            &header("SARC0003", 3, "Old", 5.0, 50),
        );
        put(
            &data.join("auto-backups").join("save-20260101-000000"),
            "SARC0003",
            8,
            &header("SARC0003", 3, "Old", 5.0, 50),
        );
        fs::create_dir_all(data.join("storage")).unwrap();
        fs::write(data.join("storage").join("now"), b"1").unwrap();
        fs::create_dir_all(data.join("backups").join("20260101-000000").join("storage")).unwrap();
        fs::write(
            data.join("backups")
                .join("20260101-000000")
                .join("storage")
                .join("old"),
            b"1",
        )
        .unwrap();
        let (n, _) = import(&root, tid, &data).unwrap();
        assert_eq!(n, 1);
        let l = list(&root, tid);
        assert_eq!(l.slots[0].title, "Now");
        let title = root.join("data").join(tid);
        assert!(title.join("storage").join("now").is_file());
        assert!(!title.join("storage").join("old").exists());
        assert!(
            !title.join("saves.vicity-old").exists() && !title.join("storage.vicity-old").exists()
        );
        // Two copies of a slot (a folder of backups): refused, nothing changed.
        let twice = root.join("other3");
        put(
            &twice.join("a"),
            "SARC0003",
            1,
            &header("SARC0003", 3, "X", 1.0, 1),
        );
        put(
            &twice.join("b"),
            "SARC0003",
            1,
            &header("SARC0003", 3, "Y", 1.0, 1),
        );
        assert!(import(&root, tid, &twice).unwrap_err().contains("twice"));
        assert_eq!(list(&root, tid).slots[0].title, "Now");

        delete_backup(&root, tid, &id).unwrap();
        assert!(!list(&root, tid).backups.iter().any(|b| b.id == id));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn storage_alone_is_kept_before_an_import() {
        let root = std::env::temp_dir().join(format!("vicity-storage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "7952987A";
        let title = root.join("data").join(tid);
        fs::create_dir_all(title.join("saves")).unwrap();
        fs::create_dir_all(title.join("storage")).unwrap();
        fs::write(title.join("storage").join("mine"), b"1").unwrap();
        let other = root.join("other");
        put(
            &other.join("saves"),
            "SARC0001",
            1,
            &header("SARC0001", 1, "In", 9.0, 9),
        );
        fs::create_dir_all(other.join("storage")).unwrap();
        fs::write(other.join("storage").join("theirs"), b"1").unwrap();
        let (_, kept) = import(&root, tid, &other).unwrap();
        let kept = title.join("backups").join(kept.unwrap());
        assert!(kept.join("storage").join("mine").is_file());
        assert!(title.join("storage").join("theirs").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    fn zip_of(dir: &Path, to: &Path) {
        let mut files = Vec::new();
        walk(dir, &mut files);
        let mut z = zip::ZipWriter::new(fs::File::create(to).unwrap());
        for p in files {
            let rel = p
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            z.start_file(rel, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&fs::read(&p).unwrap()).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn presets_load_only_from_their_folder() {
        let t = TempDir::new("saves-presets").unwrap();
        let root = t.join("install");
        let tid = "7952987A";
        let mine = root.join("data").join(tid).join("saves");
        put(
            &mine,
            "SARC0001",
            1,
            &header("SARC0001", 1, "Mine", 12.0, 1),
        );
        put(&mine, "Player", 1, b"my profile");
        put(&mine, "SettingsProfileSettings", 1, b"my settings");
        assert!(presets(&root).is_empty());
        let src = t.join("src");
        put(
            &src.join("saves"),
            "SARC0015",
            1,
            &header("SARC0015", 15, "(Autosave) Late", 70.0, 2),
        );
        let dir = root.join("saves").join("presets");
        fs::create_dir_all(dir.join("folder.zip")).unwrap();
        zip_of(&src, &dir.join("70 percent.zip"));
        fs::write(dir.join("notes.txt"), "x").unwrap();
        // Elsewhere, not a preset.
        zip_of(&src, &root.join("saves").join("outside.zip"));
        let p = presets(&root);
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].file.as_str(), p[0].name.as_str()),
            ("70 percent.zip", "70 percent")
        );
        for bad in [
            "..\\outside.zip",
            "../outside.zip",
            "folder.zip",
            "notes.txt",
            "missing.zip",
            "",
        ] {
            assert!(load_preset(&root, tid, bad).is_err(), "{bad}");
        }
        assert_eq!(list(&root, tid).slots[0].title, "Mine");
        let (n, kept) = load_preset(&root, tid, "70 percent.zip").unwrap();
        assert_eq!(n, 1);
        let l = list(&root, tid);
        assert_eq!(l.slots.len(), 1);
        assert_eq!(l.slots[0].title, "(Autosave) Late");
        let b = l
            .backups
            .iter()
            .find(|b| Some(&b.id) == kept.as_ref())
            .unwrap();
        assert_eq!(b.note, "Before loading a preset");
        assert_eq!(b.slots[0].title, "Mine");
        // The preset holds story slots only: the player's profile stays (else the game opens on its first-start
        // screens), and is in the backup too.
        let c = mine.join(USER).join("00000000-0000-0000-0000-00007952987a");
        let read = |d: &Path, n: &str| {
            fs::read(d.join(format!("{n}~0123456789abcdef")).join("v1").join("0"))
        };
        assert_eq!(read(&c, "Player").unwrap(), b"my profile");
        assert_eq!(read(&c, "SettingsProfileSettings").unwrap(), b"my settings");
        let bc = backup_dir(&root, tid, "own", kept.as_ref().unwrap())
            .unwrap()
            .join(USER)
            .join("00000000-0000-0000-0000-00007952987a");
        assert_eq!(read(&bc, "Player").unwrap(), b"my profile");
        // A preset with a profile of its own: that one is taken, as Import takes it.
        put(&src.join("saves"), "Player", 1, b"the preset's profile");
        zip_of(&src, &dir.join("full.zip"));
        load_preset(&root, tid, "full.zip").unwrap();
        assert_eq!(read(&c, "Player").unwrap(), b"the preset's profile");
        assert_eq!(list(&root, tid).slots[0].title, "(Autosave) Late");
        fs::remove_file(dir.join("full.zip")).unwrap();
        // A preset that would unpack to more than a save holds is refused before anything changes.
        let mut z = zip::ZipWriter::new(fs::File::create(dir.join("many.zip")).unwrap());
        for i in 0..=fetch::SAVE_ENTRIES {
            z.start_file(
                format!("saves/SARC0002~x/v{i}/0"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
        let before = list(&root, tid).backups.len();
        let e = load_preset(&root, tid, "many.zip").unwrap_err();
        assert!(e.contains("many.zip"), "{e}");
        assert_eq!(list(&root, tid).backups.len(), before);
        assert_eq!(read(&c, "Player").unwrap(), b"the preset's profile");
    }

    #[test]
    fn a_save_zip_unpacks_within_its_cap() {
        let t = TempDir::new("saves-cap").unwrap();
        let zip = t.join("s.zip");
        let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        z.start_file(
            "saves/SARC0000~x/0",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        z.write_all(&[7u8; 4000]).unwrap();
        z.finish().unwrap();
        // Over the size (declared), over the entries: nothing written.
        assert!(fetch::unzip_capped(&zip, &t.join("a"), 3999, 10).is_err());
        assert!(!t.join("a").exists());
        assert!(fetch::unzip_capped(&zip, &t.join("b"), 4000, 0).is_err());
        assert!(!t.join("b").exists());
        // A zip that declares less than it holds (stored, its sizes made 10 in both headers): the bytes written are
        // counted, and it is refused all the same.
        let lie = t.join("lie.zip");
        let mut z = zip::ZipWriter::new(fs::File::create(&lie).unwrap());
        z.start_file(
            "saves/SARC0000~x/0",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(&[7u8; 4000]).unwrap();
        z.finish().unwrap();
        let mut raw = fs::read(&lie).unwrap();
        let mut patched = 0;
        for (sig, at) in [([0x50u8, 0x4b, 3, 4], 22), ([0x50, 0x4b, 1, 2], 24)] {
            let i = raw.windows(4).position(|w| w == sig).unwrap();
            raw[i + at..i + at + 4].copy_from_slice(&10u32.to_le_bytes());
            patched += 1;
        }
        assert_eq!(patched, 2);
        fs::write(&lie, &raw).unwrap();
        let e = fetch::unzip_capped(&lie, &t.join("d"), 100, 10).unwrap_err();
        assert_eq!(
            e,
            crate::i18n::tr!(
                "fetch.zip_too_big",
                path = lie.display(),
                mb = 100u64 >> 20,
                entries = 10
            )
        );
        fetch::unzip_capped(&zip, &t.join("c"), 4000, 1).unwrap();
        assert_eq!(
            fs::read(t.join("c").join("saves").join("SARC0000~x").join("0")).unwrap(),
            vec![7u8; 4000]
        );
    }

    #[test]
    fn saves_from_another_install() {
        let t = TempDir::new("saves-other").unwrap();
        let tid = "7952987A";
        let root = t.join("mine");
        put(
            &root.join("data").join(tid).join("saves"),
            "SARC0001",
            1,
            &header("SARC0001", 1, "Mine", 1.0, 1),
        );
        fs::create_dir_all(root.join("data").join(tid).join("storage")).unwrap();
        fs::write(
            root.join("data").join(tid).join("storage").join("mine"),
            b"1",
        )
        .unwrap();
        let other = t.join("old install");
        let data = other.join("data").join(tid);
        put(
            &data.join("saves"),
            "SARC0004",
            2,
            &header("SARC0004", 4, "Theirs", 44.0, 4),
        );
        fs::create_dir_all(data.join("storage")).unwrap();
        fs::write(data.join("storage").join("theirs"), b"1").unwrap();
        fs::create_dir_all(other.join("bin")).unwrap();
        fs::write(other.join("bin").join("vicity-engine.exe"), b"MZ").unwrap();
        let local = t.join("local");
        // The install's folder, its vicity-engine.exe in bin\ and its bin\ folder all name it.
        for picked in [
            other.clone(),
            other.join("bin").join("vicity-engine.exe"),
            other.join("bin"),
        ] {
            let o = other_in(&root, tid, &picked, Some(&local)).unwrap();
            assert_eq!(o.from, data.display().to_string());
            assert_eq!(o.slots[0].title, "Theirs");
            assert!(o.storage);
        }
        // This install itself is not another one; a folder with nothing is refused.
        assert!(other_in(&root, tid, &root, Some(&local)).is_err());
        assert!(other_in(&root, tid, &t.join("empty"), Some(&local)).is_err());
        // The window showed another folder: refused, nothing changed.
        assert!(import_other_in(&root, tid, &other, "C:\\elsewhere", Some(&local)).is_err());
        assert_eq!(list(&root, tid).slots[0].title, "Mine");
        let from = import_other_in(
            &root,
            tid,
            &other,
            &data.display().to_string(),
            Some(&local),
        )
        .unwrap();
        assert_eq!(from, data.display().to_string());
        let title = root.join("data").join(tid);
        let l = list(&root, tid);
        assert_eq!(l.slots[0].title, "Theirs");
        assert!(
            title.join("storage").join("theirs").is_file()
                && !title.join("storage").join("mine").exists()
        );
        let b = l
            .backups
            .iter()
            .find(|b| b.note == "Before an import")
            .unwrap();
        assert_eq!(b.slots[0].title, "Mine");
        assert!(
            title
                .join("backups")
                .join(&b.id)
                .join("storage")
                .join("mine")
                .is_file()
        );
        // The other install is only read.
        assert!(data.join("storage").join("theirs").is_file());
        assert_eq!(slots_in(&data.join("saves"))[0].title, "Theirs");
        // The fallback under %LOCALAPPDATA%\vicity when the picked folder has none.
        let shared = local.join("vicity").join("data").join(tid);
        put(
            &shared.join("saves"),
            "SARC0009",
            1,
            &header("SARC0009", 9, "Shared", 9.0, 9),
        );
        let o = other_in(&root, tid, &t.join("empty"), Some(&local)).unwrap();
        assert_eq!(o.from, shared.display().to_string());
        assert!(!o.storage);
    }

    /// Reads a real install's saves (nothing is written): `VICITY_ROOT=D:\Games\ViCity cargo test real_saves -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_saves() {
        let root = PathBuf::from(std::env::var("VICITY_ROOT").unwrap());
        let l = list(&root, "7952987A");
        for s in &l.slots {
            println!("{s:?}");
        }
        for b in &l.backups {
            println!(
                "{} {} {:?} {:?}",
                b.kind,
                b.id,
                b.note,
                b.slots
                    .iter()
                    .map(|s| (&s.title, s.percent))
                    .collect::<Vec<_>>()
            );
        }
        assert!(!l.slots.is_empty());
    }
}
