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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
#[derive(Serialize, Clone, Debug, PartialEq)]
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
fn parse(raw: &[u8]) -> Option<Slot> {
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

fn is_slot_dir(name: &str) -> bool {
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

/// The save folders (`SARC0003~...`, `Player~...`, `SettingsProfileSettings~...`) under `dir`, a few levels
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
        // Both profile families (`Player~`, `SettingsProfileSettings~`): an import without the settings one loses the
        // player's settings.
        let save = is_slot_dir(&name) || crate::bench::is_profile(&name);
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
        fs::create_dir_all(&to)?;
        if !note.is_empty() {
            fs::write(to.join(NOTE), note)?;
        }
        write_manifest(&to)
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

// ---------- a backup's list of files (its manifest) ----------

/// The list a backup or an export made here keeps beside the saves: every file it holds, with its size and
/// SHA-256, so that a restore can say whether the copy is whole. Older backups have none (shown as such).
const MANIFEST: &str = "vicity-manifest.json";
const MANIFEST_VERSION: u32 = 1;
/// Left in the title's folder while a change swaps folders: what to finish or undo after a crash.
const JOURNAL: &str = "vicity-swap.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Entry {
    /// Relative to the manifest's folder, `/`-separated.
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u32,
    /// "backup": the saves at the top, the game's storage in `storage`; "export": in `saves` and `storage`.
    layout: String,
    /// What it holds: "saves", and "storage" when the game's storage is in it.
    scope: Vec<String>,
    files: Vec<Entry>,
}

type Files = BTreeMap<String, (u64, String)>;

fn sha_of(p: &Path) -> io::Result<(u64, String)> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((size, hex))
}

/// Every file under `dir` (`rel` -> size, SHA-256), the top-level names in `skip` left out. A missing `dir` has
/// none.
fn files_of(dir: &Path, skip: &[&str]) -> io::Result<Files> {
    fn go(base: &Path, dir: &Path, skip: &[&str], top: bool, out: &mut Files) -> io::Result<()> {
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if top && skip.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let t = e.file_type()?;
            if t.is_dir() {
                go(base, &e.path(), skip, false, out)?;
            } else if t.is_file() {
                let rel = e
                    .path()
                    .strip_prefix(base)
                    .map_err(io::Error::other)?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, sha_of(&e.path())?);
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    go(dir, dir, skip, true, &mut out)?;
    Ok(out)
}

fn manifest_of(files: &Files, layout: &str, scope: Vec<String>) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        layout: layout.to_owned(),
        scope,
        files: files
            .iter()
            .map(|(path, (size, sha))| Entry {
                path: path.clone(),
                size: *size,
                sha256: sha.clone(),
            })
            .collect(),
    }
}

/// Writes a file whole or not at all: beside it first, then renamed over it.
fn write_whole(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = p.with_extension("vicity-part");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, p).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The manifest of a backup folder (the saves at its top, the storage in `storage`).
fn write_manifest(backup: &Path) -> io::Result<()> {
    let files = files_of(backup, &[NOTE, MANIFEST])?;
    let mut scope = vec!["saves".to_owned()];
    if backup.join("storage").is_dir() {
        scope.push("storage".to_owned());
    }
    let m = manifest_of(&files, "backup", scope);
    write_whole(
        &backup.join(MANIFEST),
        &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?,
    )
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let m: Manifest = serde_json::from_slice(&fs::read(dir.join(MANIFEST)).ok()?).ok()?;
    (m.version == MANIFEST_VERSION && (m.layout == "backup" || m.layout == "export")).then_some(m)
}

/// How many files the manifest lists, and how many of them (and of the files it does not list) differ.
fn verify(dir: &Path, m: &Manifest) -> (usize, usize) {
    let have = files_of(dir, &[NOTE, MANIFEST]).unwrap_or_default();
    let mut differ = 0;
    let mut listed = BTreeSet::new();
    for e in &m.files {
        listed.insert(e.path.as_str());
        if have.get(&e.path) != Some(&(e.size, e.sha256.clone())) {
            differ += 1;
        }
    }
    differ += have.keys().filter(|k| !listed.contains(k.as_str())).count();
    (m.files.len(), differ)
}

// ---------- putting saves in place, crash-safe ----------

fn aside_name(n: &str, what: &str) -> String {
    format!("{n}.vicity-{what}")
}

/// Puts `saves` (and `storage`, when given) in place of the title's, the ones there now kept as a backup first
/// (with a manifest). The new ones are written beside the old ones, then swapped in by renames, with a journal
/// that [`recover`] finishes or undoes after a crash. The id of the backup made.
fn put_in_place(
    root: &Path,
    title_id: &str,
    saves: &Path,
    storage: Option<&Path>,
    note: &str,
) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let kept = backup_now(root, title_id, note, storage.is_some())?;
    let mut parts = vec![("saves", saves)];
    if let Some(s) = storage {
        parts.push(("storage", s));
    }
    match swap_in(&dir, &parts) {
        Ok(()) => Ok(kept),
        Err((e, back)) => {
            let what = tr!("saves.not_put_in_place", error = e);
            Err(match (back, &kept) {
                (true, _) => tr!("saves.undo.as_they_were", what = what),
                (false, Some(id)) => tr!(
                    "saves.undo.restore_backup",
                    what = what,
                    when = stamp_text(id)
                ),
                (false, None) => tr!("saves.undo.incomplete", what = what),
            })
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: an error after this many renames of the swap (`Some(n)`), or a crash there (`stop`: no undo).
    static FAIL_AT: std::cell::Cell<Option<(usize, bool)>> = const { std::cell::Cell::new(None) };
}

fn failpoint(renames: usize) -> Result<(), (io::Error, bool)> {
    #[cfg(test)]
    if let Some((n, crash)) = FAIL_AT.with(|f| f.get())
        && n == renames
    {
        return Err((io::Error::other("test failure"), crash));
    }
    let _ = renames;
    Ok(())
}

/// The swap: `Err((error, put back))`; put back says whether the folders are as they were.
fn swap_in(dir: &Path, parts: &[(&str, &Path)]) -> Result<(), (io::Error, bool)> {
    fs::create_dir_all(dir).map_err(|e| (e, true))?;
    // 1. The new ones, written beside the old ones under names nothing reads (a crash here leaves only those).
    let write = || -> io::Result<()> {
        for (n, from) in parts {
            let new = dir.join(aside_name(n, "new"));
            remove_dir_if(&new)?;
            fs::create_dir_all(&new)?;
            fetch::copy_tree(from, &new, Existing::Replace, &[])?;
            // A leftover of a change that could not be cleaned up: it is in that change's backup.
            remove_dir_if(&dir.join(aside_name(n, "old")))?;
        }
        Ok(())
    };
    if let Err(e) = write() {
        for (n, _) in parts {
            let _ = fs::remove_dir_all(dir.join(aside_name(n, "new")));
        }
        return Err((e, true));
    }
    // 2. The journal: which folders were there before.
    let had: Vec<(String, bool)> = parts
        .iter()
        .map(|(n, _)| ((*n).to_owned(), dir.join(n).exists()))
        .collect();
    let journal = serde_json::to_vec(&had).unwrap_or_default();
    if let Err(e) = write_whole(&dir.join(JOURNAL), &journal) {
        for (n, _) in parts {
            let _ = fs::remove_dir_all(dir.join(aside_name(n, "new")));
        }
        return Err((e, true));
    }
    // 3. The renames.
    let mut renames = 0;
    let swap = |renames: &mut usize| -> Result<(), (io::Error, bool)> {
        for (n, _) in parts {
            let cur = dir.join(n);
            if cur.exists() {
                failpoint(*renames)?;
                fs::rename(&cur, dir.join(aside_name(n, "old"))).map_err(|e| (e, false))?;
                *renames += 1;
            }
            failpoint(*renames)?;
            fs::rename(dir.join(aside_name(n, "new")), &cur).map_err(|e| (e, false))?;
            *renames += 1;
        }
        failpoint(*renames)
    };
    if let Err((e, crash)) = swap(&mut renames) {
        // A crash (tests) leaves everything as it is for `recover`; an error is undone now.
        return Err((e, !crash && recover(dir)));
    }
    // 4. Done: the journal, then what was set aside (a leftover is removed by the next change).
    let _ = fs::remove_file(dir.join(JOURNAL));
    for (n, _) in parts {
        let _ = fs::remove_dir_all(dir.join(aside_name(n, "old")));
    }
    Ok(())
}

fn remove_dir_if(p: &Path) -> io::Result<()> {
    match fs::remove_dir_all(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A folder a change cut short leaves (removed, or renamed out of the way when a file in it is held open).
fn set_aside(p: &Path) -> bool {
    !p.exists()
        || fs::remove_dir_all(p).is_ok()
        || fs::rename(
            p,
            p.with_extension(format!("vicity-failed-{}", crate::start::stamp())),
        )
        .is_ok()
}

/// Whether a change of the saves was cut short (the launcher closed or crashed in it): [`recover`] finishes it.
pub fn interrupted(root: &Path, title_id: &str) -> bool {
    let dir = title_dir(root, title_id);
    dir.join(JOURNAL).exists()
        || ["saves", "storage"].iter().any(|n| {
            dir.join(aside_name(n, "new")).exists()
                || (!dir.join(n).exists() && dir.join(aside_name(n, "old")).exists())
        })
}

/// Finishes or undoes a change of the saves that was cut short; whether the folders are whole now. With the
/// journal: every new folder in place means the change is kept, else it is undone. Without one: new folders
/// never swapped in are dropped, and a saves folder set aside with none in its place is put back.
pub fn recover(dir: &Path) -> bool {
    let journal = dir.join(JOURNAL);
    let Ok(raw) = fs::read(&journal) else {
        for n in ["saves", "storage"] {
            let _ = fs::remove_dir_all(dir.join(aside_name(n, "new")));
            let old = dir.join(aside_name(n, "old"));
            if !dir.join(n).exists() && old.exists() {
                let _ = fs::rename(&old, dir.join(n));
            }
        }
        return true;
    };
    let Ok(had) = serde_json::from_slice::<Vec<(String, bool)>>(&raw) else {
        return false;
    };
    if had.iter().any(|(n, _)| n != "saves" && n != "storage") {
        return false;
    }
    let done = had
        .iter()
        .all(|(n, _)| !dir.join(aside_name(n, "new")).exists());
    let mut ok = true;
    if done {
        for (n, _) in &had {
            let _ = fs::remove_dir_all(dir.join(aside_name(n, "old")));
        }
    } else {
        for (n, had_old) in had.iter().rev() {
            let cur = dir.join(n);
            let old = dir.join(aside_name(n, "old"));
            let new = dir.join(aside_name(n, "new"));
            if new.exists() {
                // Not swapped in yet: what is in place (if anything) is the old one.
                ok &= fs::remove_dir_all(&new).is_ok();
            } else if old.exists() || !had_old {
                // Swapped in: what is in place is the new one.
                ok &= set_aside(&cur);
            }
            if old.exists() {
                ok &= !cur.exists() && fs::rename(&old, &cur).is_ok();
            }
        }
    }
    if ok {
        let _ = fs::remove_file(&journal);
    }
    ok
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

// ---------- restore and import: a preview first, then the same plan applied ----------

/// Where saves come from.
#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "from", rename_all = "camelCase")]
pub enum Source {
    /// One of the backups here (`kind` "own" or "play").
    Backup { kind: String, id: String },
    /// A zip or a folder (an export, another copy of the saves).
    Path { path: String },
    /// Another install (its folder or its vicity-engine.exe); `expect` is the data folder the window showed.
    Other { path: String, expect: String },
    /// A save preset in `saves\presets` (its file name).
    Preset { file: String },
}

/// What a restore or an import takes.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// Everything in it: the story slots, the profile (Player, settings), other files, the storage it has.
    Full,
    /// Its story slots in place of these; the profile, other files and the storage stay.
    Story,
    /// One story slot; everything else stays.
    Slot,
}

/// A part of the saves before and after.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    /// "Player", "SettingsProfileSettings", "other" (files outside the slots and profile), "storage".
    pub name: String,
    /// "add", "replace", "remove", "same", "none" (in neither), "keep" (left as it is: not part of this mode).
    pub action: String,
    pub files_before: usize,
    pub files_after: usize,
    pub size_before: u64,
    pub size_after: u64,
}

/// A story slot before and after.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlotChange {
    /// `SARC0003`.
    pub slot: String,
    /// As [`Part::action`].
    pub action: String,
    pub before: Option<Slot>,
    pub after: Option<Slot>,
    pub size_before: u64,
    pub size_after: u64,
}

/// What a restore or an import would change, read only. `token` names exactly this: applying it with another
/// (the saves or the source changed since) is refused.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub token: String,
    pub mode: Mode,
    /// "manifest" (made here, every file as its list says), "damaged" (made here, files differ from its list),
    /// "legacy" (a backup with no list), "found" (save folders found in a zip or folder), "install" (another
    /// install's saves folder as it is).
    pub origin: String,
    /// Files its list names, and how many differ.
    pub checked: usize,
    pub differ: usize,
    /// The other install's data folder (Other), else "".
    pub from: String,
    pub slots: Vec<SlotChange>,
    /// `Player` and `SettingsProfileSettings`, always both.
    pub profiles: Vec<Part>,
    pub other: Part,
    pub storage: Part,
    /// The source's story slots (what one-slot mode can take).
    pub choices: Vec<Slot>,
    /// Parts that change.
    pub changes: usize,
    /// A backup of the saves now is made first.
    pub backup: bool,
    /// "no_profile": the saves after it have no profile (the game opens on its first-start screens).
    pub warnings: Vec<String>,
}

/// What an applied plan did: the backup it made of what it replaced (restoring it undoes the change).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub backup: Option<String>,
    pub changes: usize,
}

/// A source copied out (nothing is read from it again), as saves to put in place.
struct Staged {
    _tmp: TempDir,
    saves: PathBuf,
    storage: Option<PathBuf>,
    origin: &'static str,
    checked: usize,
    differ: usize,
    from: String,
    note: &'static str,
}

/// `SARC0003~...` -> `SARC0003`, `Player~...` -> `Player`.
fn part_of(name: &str) -> Option<&str> {
    (is_slot_dir(name) || crate::bench::is_profile(name))
        .then(|| name.split('~').next().unwrap_or(name))
}

fn standard_container(saves: &Path, title_id: &str) -> PathBuf {
    saves.join(USER).join(format!(
        "00000000-0000-0000-0000-0000{}",
        title_id.to_ascii_lowercase()
    ))
}

/// The save folders in an unpacked zip or a copied folder that was not made here, put where the title keeps them
/// (`saves\<user>\<container>\`), with the storage found beside them.
fn found_saves(inp: &Path, title_id: &str, out: &Path) -> R<Option<PathBuf>> {
    let mut dirs = Vec::new();
    container_dirs(inp, 6, &mut dirs);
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
    let container = standard_container(out, title_id);
    for d in &dirs {
        fetch::copy_tree(
            d,
            &container.join(d.file_name().unwrap_or_default()),
            Existing::Replace,
            &[],
        )
        .map_err(|e| e.to_string())?;
    }
    let mut storage = Vec::new();
    find_named(inp, "storage", 6, &mut storage);
    Ok(storage.into_iter().next())
}

/// The saves of a folder in a manifest's layout, copied to `out` (the storage beside them returned).
fn laid_out(dir: &Path, m: &Manifest, out: &Path) -> R<Option<PathBuf>> {
    let (saves, storage) = if m.layout == "export" {
        (dir.join("saves"), dir.join("storage"))
    } else {
        (dir.to_path_buf(), dir.join("storage"))
    };
    fetch::copy_tree(&saves, out, Existing::Replace, &["storage"]).map_err(|e| e.to_string())?;
    Ok(storage.is_dir().then_some(storage))
}

fn stage(root: &Path, title_id: &str, src: &Source, local: Option<&Path>) -> R<Staged> {
    let tmp = TempDir::new("stage")?;
    let saves = tmp.join("saves");
    let raw = tmp.join("in");
    let mut origin = "found";
    let (mut checked, mut differ) = (0, 0);
    let mut from = String::new();
    let verified = |m: &Manifest, dir: &Path| {
        let (c, d) = verify(dir, m);
        (if d == 0 { "manifest" } else { "damaged" }, c, d)
    };
    let (storage, note) = match src {
        Source::Backup { kind, id } => {
            let dir = backup_dir(root, title_id, kind, id)?;
            // Copied out first: the backup made of the saves now could otherwise replace it (Play's keep only 3).
            fetch::copy_tree(&dir, &raw, Existing::Replace, &[])
                .map_err(|e| tr!("saves.backup_unreadable", error = e))?;
            let storage = match read_manifest(&raw) {
                Some(m) => {
                    (origin, checked, differ) = verified(&m, &raw);
                    laid_out(&raw, &m, &saves)?
                }
                None => {
                    origin = "legacy";
                    fetch::copy_tree(&raw, &saves, Existing::Replace, &["storage"])
                        .map_err(|e| tr!("saves.backup_unreadable", error = e))?;
                    raw.join("storage").is_dir().then(|| raw.join("storage"))
                }
            };
            (storage, NOTE_RESTORE)
        }
        Source::Path { path } => {
            let path = Path::new(path);
            if path.is_dir() {
                fetch::copy_tree(path, &raw, Existing::Replace, &[]).map_err(|e| e.to_string())?;
            } else {
                fetch::unzip(path, &raw)?;
            }
            let storage = match read_manifest(&raw) {
                Some(m) => {
                    (origin, checked, differ) = verified(&m, &raw);
                    laid_out(&raw, &m, &saves)?
                }
                None => found_saves(&raw, title_id, &saves)?,
            };
            (storage, NOTE_IMPORT)
        }
        Source::Preset { file } => {
            if !presets(root).iter().any(|p| &p.file == file) {
                return Err(tr!("saves.preset_gone"));
            }
            fetch::unzip_capped(
                &presets_dir(root).join(file),
                &raw,
                fetch::SAVE_UNPACKED,
                fetch::SAVE_ENTRIES,
            )?;
            (found_saves(&raw, title_id, &saves)?, NOTE_PRESET)
        }
        Source::Other { path, expect } => {
            let o = other_in(root, title_id, Path::new(path), local)?;
            if &o.from != expect {
                return Err(tr!("saves.other_changed"));
            }
            origin = "install";
            from = o.from.clone();
            let data = PathBuf::from(&o.from);
            fetch::copy_tree(&data.join("saves"), &saves, Existing::Replace, &[])
                .and_then(|()| {
                    if o.storage {
                        fetch::copy_tree(
                            &data.join("storage"),
                            &raw.join("storage"),
                            Existing::Replace,
                            &[],
                        )
                    } else {
                        Ok(())
                    }
                })
                .map_err(|e| tr!("saves.other_unreadable", error = e))?;
            (o.storage.then(|| raw.join("storage")), NOTE_IMPORT)
        }
    };
    fs::create_dir_all(&saves).map_err(|e| e.to_string())?;
    for n in [NOTE, MANIFEST] {
        let _ = fs::remove_file(saves.join(n));
    }
    Ok(Staged {
        _tmp: tmp,
        saves,
        storage,
        origin,
        checked,
        differ,
        from,
        note,
    })
}

/// The save folders (story slots and profiles) under `saves` by part (`SARC0003`, `Player`), with their folders.
fn containers(saves: &Path) -> BTreeMap<String, Vec<PathBuf>> {
    let mut dirs = Vec::new();
    container_dirs(saves, 4, &mut dirs);
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for d in dirs {
        let name = d
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Some(p) = part_of(&name) {
            out.entry(p.to_owned()).or_default().push(d);
        }
    }
    out
}

/// The files of a saves folder by part (`SARC0003`, `Player`, `SettingsProfileSettings`, `other`).
fn parts(saves: &Path) -> R<BTreeMap<String, Files>> {
    let mut out: BTreeMap<String, Files> = BTreeMap::new();
    for (rel, f) in files_of(saves, &[]).map_err(|e| e.to_string())? {
        let part = rel
            .split('/')
            .find_map(part_of)
            .unwrap_or("other")
            .to_owned();
        out.entry(part).or_default().insert(rel, f);
    }
    Ok(out)
}

fn action(before: Option<&Files>, after: Option<&Files>, in_scope: bool) -> &'static str {
    let b = before.filter(|f| !f.is_empty());
    let a = after.filter(|f| !f.is_empty());
    match (b, a) {
        _ if !in_scope => {
            if b.is_some() {
                "keep"
            } else {
                "none"
            }
        }
        (None, None) => "none",
        (None, Some(_)) => "add",
        (Some(_), None) => "remove",
        (Some(b), Some(a)) => {
            if b == a {
                "same"
            } else {
                "replace"
            }
        }
    }
}

fn sum(f: Option<&Files>) -> (usize, u64) {
    f.map_or((0, 0), |f| (f.len(), f.values().map(|v| v.0).sum()))
}

fn part(name: &str, before: Option<&Files>, after: Option<&Files>, in_scope: bool) -> Part {
    let (files_before, size_before) = sum(before);
    let (files_after, size_after) = sum(after);
    Part {
        name: name.to_owned(),
        action: action(before, after, in_scope).to_owned(),
        files_before,
        files_after,
        size_before,
        size_after,
    }
}

const PROFILES: [&str; 2] = ["Player", "SettingsProfileSettings"];

/// `SARC` and 4 digits.
fn is_slot_name(s: &str) -> bool {
    s.len() == 8 && s.starts_with("SARC") && s[4..].bytes().all(|b| b.is_ascii_digit())
}

/// A source staged and composed into the saves it would leave, with the plan that says so.
struct Prepared {
    plan: Plan,
    saves: PathBuf,
    storage: Option<PathBuf>,
    note: &'static str,
    _staged: Staged,
    _work: TempDir,
}

fn prepare(
    root: &Path,
    title_id: &str,
    src: &Source,
    mode: Mode,
    slot: Option<&str>,
    local: Option<&Path>,
) -> R<Prepared> {
    let staged = stage(root, title_id, src, local)?;
    let theirs = containers(&staged.saves);
    // A preset has the story's slots only: its own profile is taken when it has one, else the player's stays.
    let mode = match src {
        Source::Preset { .. } if PROFILES.iter().any(|p| theirs.contains_key(*p)) => Mode::Full,
        Source::Preset { .. } => Mode::Story,
        _ => mode,
    };
    let dir = title_dir(root, title_id);
    let cur = dir.join("saves");
    let work = TempDir::new("plan")?;
    let copy_current = |to: &Path| -> R<()> {
        fetch::copy_tree(&cur, to, Existing::Replace, &[]).map_err(|e| e.to_string())
    };
    let put = |d: &Path, into: &Path| -> R<()> {
        fetch::copy_tree(
            d,
            &into.join(d.file_name().unwrap_or_default()),
            Existing::Replace,
            &[],
        )
        .map_err(|e| e.to_string())
    };
    let slot_parts = |c: &BTreeMap<String, Vec<PathBuf>>| -> Vec<PathBuf> {
        c.iter()
            .filter(|(k, _)| is_slot_name(k))
            .flat_map(|(_, v)| v.iter().cloned())
            .collect()
    };
    let (saves, storage) = match mode {
        Mode::Full => {
            if containers(&staged.saves).is_empty() {
                return Err(tr!("saves.no_slots"));
            }
            (staged.saves.clone(), staged.storage.clone())
        }
        Mode::Story => {
            let new = slot_parts(&theirs);
            if new.is_empty() {
                return Err(tr!("saves.no_slots"));
            }
            let r = work.join("saves");
            copy_current(&r)?;
            for d in slot_parts(&containers(&r)) {
                fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
            }
            let into = standard_container(&r, title_id);
            for d in &new {
                put(d, &into)?;
            }
            (r, None)
        }
        Mode::Slot => {
            let name = slot
                .filter(|s| is_slot_name(s))
                .ok_or_else(|| tr!("saves.slot_pick"))?;
            let pick = match theirs.get(name).map(Vec::as_slice) {
                Some([one]) => one.clone(),
                Some(_) => return Err(tr!("saves.slot_twice", slot = name)),
                None => return Err(tr!("saves.slot_missing", slot = name)),
            };
            let r = work.join("saves");
            copy_current(&r)?;
            let mine = containers(&r);
            let into = match mine.get(name).map(Vec::as_slice) {
                Some([one]) => {
                    let parent = one.parent().map(Path::to_path_buf).unwrap_or_default();
                    fs::remove_dir_all(one).map_err(|e| e.to_string())?;
                    parent
                }
                Some(_) => return Err(tr!("saves.slot_twice", slot = name)),
                None => standard_container(&r, title_id),
            };
            put(&pick, &into)?;
            (r, None)
        }
    };
    let before = parts(&cur)?;
    let after = parts(&saves)?;
    let st_before = files_of(&dir.join("storage"), &[]).map_err(|e| e.to_string())?;
    let st_after = match &storage {
        Some(s) => Some(files_of(s, &[]).map_err(|e| e.to_string())?),
        None => None,
    };
    let full = mode == Mode::Full;
    let mut slots = Vec::new();
    let names: BTreeSet<&String> = before
        .keys()
        .chain(after.keys())
        .filter(|k| is_slot_name(k))
        .collect();
    let (mine, new) = (containers(&cur), containers(&saves));
    let read = |c: &BTreeMap<String, Vec<PathBuf>>, k: &str| {
        c.get(k).and_then(|v| v.iter().find_map(|d| read_slot(d)))
    };
    for k in names {
        let in_scope = match mode {
            Mode::Full | Mode::Story => true,
            Mode::Slot => Some(k.as_str()) == slot,
        };
        let (b, a) = (before.get(k), after.get(k));
        slots.push(SlotChange {
            slot: k.clone(),
            action: action(b, a, in_scope).to_owned(),
            before: read(&mine, k),
            after: read(&new, k),
            size_before: sum(b).1,
            size_after: sum(a).1,
        });
    }
    slots.sort_by_key(|s| {
        let auto = s
            .after
            .as_ref()
            .or(s.before.as_ref())
            .is_some_and(|x| x.autosave)
            || s.slot == "SARC0015";
        (!auto, s.slot.clone())
    });
    let profiles: Vec<Part> = PROFILES
        .iter()
        .map(|p| part(p, before.get(*p), after.get(*p), full))
        .collect();
    let other = part("other", before.get("other"), after.get("other"), full);
    let storage_part = part(
        "storage",
        Some(&st_before),
        st_after.as_ref(),
        st_after.is_some(),
    );
    let changing = |a: &str| matches!(a, "add" | "replace" | "remove");
    let changes = slots.iter().filter(|s| changing(&s.action)).count()
        + profiles.iter().filter(|p| changing(&p.action)).count()
        + usize::from(changing(&other.action))
        + usize::from(changing(&storage_part.action));
    let mut warnings = Vec::new();
    if !after.contains_key("Player") {
        warnings.push("no_profile".to_owned());
    }
    let storage = storage.filter(|_| changing(&storage_part.action));
    // The token: the saves now, the storage now, what they become, and how.
    let token: String = {
        let mut h = Sha256::new();
        let body = serde_json::to_vec(&(&mode, slot, &before, &after, &st_before, &st_after))
            .unwrap_or_default();
        h.update(&body);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    };
    let plan = Plan {
        token,
        mode,
        origin: staged.origin.to_owned(),
        checked: staged.checked,
        differ: staged.differ,
        from: staged.from.clone(),
        slots,
        profiles,
        other,
        storage: storage_part,
        choices: slots_in(&staged.saves),
        changes,
        backup: !before.is_empty() || (storage.is_some() && !st_before.is_empty()),
        warnings,
    };
    Ok(Prepared {
        plan,
        saves,
        storage,
        note: staged.note,
        _staged: staged,
        _work: work,
    })
}

/// What a restore or an import would change; nothing is written but temporary copies.
pub fn plan(
    root: &Path,
    title_id: &str,
    src: &Source,
    mode: Mode,
    slot: Option<&str>,
    local: Option<&Path>,
) -> R<Plan> {
    prepare(root, title_id, src, mode, slot, local).map(|p| p.plan)
}

/// Applies the plan `token` names: worked out again first, and refused when anything changed since the preview.
/// The saves there now are kept as a backup (with its manifest) before anything is replaced.
pub fn apply(
    root: &Path,
    title_id: &str,
    src: &Source,
    mode: Mode,
    slot: Option<&str>,
    token: &str,
    local: Option<&Path>,
) -> R<Applied> {
    let dir = title_dir(root, title_id);
    if !recover(&dir) {
        return Err(tr!("saves.interrupted"));
    }
    let p = prepare(root, title_id, src, mode, slot, local)?;
    if p.plan.token != token {
        return Err(tr!("saves.plan_stale"));
    }
    if p.plan.changes == 0 {
        return Ok(Applied {
            backup: None,
            changes: 0,
        });
    }
    let backup = put_in_place(root, title_id, &p.saves, p.storage.as_deref(), p.note)?;
    Ok(Applied {
        backup,
        changes: p.plan.changes,
    })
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
fn other_data(root: &Path, title_id: &str, picked: &Path, local: Option<&Path>) -> Option<PathBuf> {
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

pub fn local_appdata() -> Option<PathBuf> {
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
/// them, with the manifest that lists them), which the import here and the classic launcher's take. Its path.
pub fn export(root: &Path, title_id: &str) -> R<PathBuf> {
    let dest =
        crate::reports::desktop().join(format!("ViCity-saves-{}.zip", crate::start::stamp()));
    export_to(root, title_id, &dest)?;
    Ok(dest)
}

/// The export, written beside `dest` and renamed to it when whole.
fn export_to(root: &Path, title_id: &str, dest: &Path) -> R<()> {
    let saves = title_dir(root, title_id).join("saves");
    let mut files = Vec::new();
    walk(&saves, &mut files);
    if files.is_empty() {
        return Err(tr!("saves.nothing_to_export"));
    }
    let part = dest.with_extension("zip.part");
    let write = || -> R<()> {
        let f = fs::File::create(&part).map_err(|e| format!("{}: {e}", dest.display()))?;
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut listed = Files::new();
        for p in files {
            let rel = p.strip_prefix(&saves).map_err(|e| e.to_string())?;
            let name = format!("saves/{}", rel.to_string_lossy().replace('\\', "/"));
            let bytes = fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            let sha: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            listed.insert(name.clone(), (bytes.len() as u64, sha));
            z.start_file(name, opts).map_err(|e| e.to_string())?;
            z.write_all(&bytes).map_err(|e| e.to_string())?;
        }
        let m = manifest_of(&listed, "export", vec!["saves".to_owned()]);
        z.start_file(MANIFEST, opts).map_err(|e| e.to_string())?;
        z.write_all(&serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        z.finish().map(drop).map_err(|e| e.to_string())?;
        fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })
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

    fn run(
        root: &Path,
        tid: &str,
        src: &Source,
        mode: Mode,
        slot: Option<&str>,
        local: Option<&Path>,
    ) -> R<(Plan, Applied)> {
        let p = plan(root, tid, src, mode, slot, local)?;
        let a = apply(root, tid, src, mode, slot, &p.token, local)?;
        Ok((p, a))
    }

    fn backup_src(kind: &str, id: &str) -> Source {
        Source::Backup {
            kind: kind.into(),
            id: id.into(),
        }
    }

    fn path_src(p: &Path) -> Source {
        Source::Path {
            path: p.display().to_string(),
        }
    }

    fn slots_after(p: &Plan) -> usize {
        p.slots.iter().filter(|s| s.after.is_some()).count()
    }

    /// Restore my backup (everything in it): the backup made of what it replaced.
    fn restore(root: &Path, tid: &str, kind: &str, id: &str) -> R<Option<String>> {
        run(root, tid, &backup_src(kind, id), Mode::Full, None, None).map(|(_, a)| a.backup)
    }

    fn import(root: &Path, tid: &str, path: &Path) -> R<(usize, Option<String>)> {
        run(root, tid, &path_src(path), Mode::Full, None, None)
            .map(|(p, a)| (slots_after(&p), a.backup))
    }

    fn load_preset(root: &Path, tid: &str, file: &str) -> R<(usize, Option<String>)> {
        let src = Source::Preset { file: file.into() };
        run(root, tid, &src, Mode::Full, None, None).map(|(p, a)| (slots_after(&p), a.backup))
    }

    fn import_other_in(
        root: &Path,
        tid: &str,
        picked: &Path,
        expect: &str,
        local: Option<&Path>,
    ) -> R<String> {
        let src = Source::Other {
            path: picked.display().to_string(),
            expect: expect.into(),
        };
        run(root, tid, &src, Mode::Full, None, local).map(|_| expect.to_owned())
    }

    const TID: &str = "7952987A";

    /// Three story slots and both profile families, each with its own sentinel.
    fn fixture(saves: &Path, tag: &str) {
        put(
            saves,
            "SARC0015",
            1,
            &header("SARC0015", 15, &format!("(Autosave) {tag}"), 30.0, 300),
        );
        put(
            saves,
            "SARC0001",
            1,
            &header("SARC0001", 1, &format!("{tag} one"), 10.0, 100),
        );
        put(
            saves,
            "SARC0002",
            2,
            &header("SARC0002", 2, &format!("{tag} two"), 20.0, 200),
        );
        put(saves, "Player", 1, format!("player {tag}").as_bytes());
        put(
            saves,
            "SettingsProfileSettings",
            1,
            format!("settings {tag}").as_bytes(),
        );
    }

    fn title(root: &Path) -> PathBuf {
        root.join("data").join(TID)
    }

    fn snap(dir: &Path) -> Files {
        files_of(dir, &[]).unwrap()
    }

    fn titles(root: &Path) -> Vec<String> {
        list(root, TID).slots.into_iter().map(|s| s.title).collect()
    }

    fn act<'a>(p: &'a Plan, slot: &str) -> &'a str {
        &p.slots.iter().find(|s| s.slot == slot).unwrap().action
    }

    #[test]
    fn an_export_restores_on_a_fresh_install_byte_for_byte() {
        let t = TempDir::new("saves-export").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("export.zip");
        export_to(&a, TID, &zip).unwrap();
        assert!(!t.join("export.zip.part").exists());
        let b = t.join("b");
        let src = path_src(&zip);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!((p.origin.as_str(), p.checked, p.differ), ("manifest", 5, 0));
        assert_eq!(p.slots.len(), 3);
        assert!(
            p.slots
                .iter()
                .all(|s| s.action == "add" && s.after.is_some())
        );
        assert_eq!(p.slots[0].slot, "SARC0015", "the Autosave first");
        assert_eq!(
            p.profiles
                .iter()
                .map(|x| (x.name.as_str(), x.action.as_str()))
                .collect::<Vec<_>>(),
            [("Player", "add"), ("SettingsProfileSettings", "add")]
        );
        assert_eq!(p.storage.action, "none");
        assert!(!p.backup && p.warnings.is_empty());
        assert_eq!(p.changes, 5);
        let done = apply(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap();
        assert_eq!((done.backup, done.changes), (None, 5));
        assert_eq!(
            snap(&title(&b).join("saves")),
            snap(&title(&a).join("saves"))
        );
        // The same plan again changes nothing.
        let again = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!(again.changes, 0);
        assert!(again.slots.iter().all(|s| s.action == "same"));

        // A zip not made here (no manifest): its save folders, both profile families included.
        let c = t.join("c");
        let plain = t.join("plain.zip");
        zip_of(&title(&a), &plain);
        let p = plan(&c, TID, &path_src(&plain), Mode::Full, None, None).unwrap();
        assert_eq!(p.origin, "found");
        assert_eq!(p.profiles[1].action, "add");
        apply(&c, TID, &path_src(&plain), Mode::Full, None, &p.token, None).unwrap();
        assert_eq!(
            snap(&title(&c).join("saves")),
            snap(&title(&a).join("saves"))
        );
    }

    #[test]
    fn story_import_keeps_profile_storage_and_other_files_and_undo_is_exact() {
        let t = TempDir::new("saves-story").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        let saves = title(&b).join("saves");
        fixture(&saves, "B");
        put(
            &saves,
            "SARC0007",
            1,
            &header("SARC0007", 7, "B seven", 70.0, 700),
        );
        fs::write(saves.join(USER).join("other.dat"), b"mine").unwrap();
        fs::create_dir_all(title(&b).join("storage")).unwrap();
        fs::write(title(&b).join("storage").join("s.bin"), b"storage B").unwrap();
        let before = snap(&title(&b));
        let src = path_src(&zip);
        let p = plan(&b, TID, &src, Mode::Story, None, None).unwrap();
        assert_eq!(act(&p, "SARC0001"), "replace");
        assert_eq!(act(&p, "SARC0007"), "remove");
        assert!(p.profiles.iter().all(|x| x.action == "keep"));
        assert_eq!(
            (p.other.action.as_str(), p.storage.action.as_str()),
            ("keep", "keep")
        );
        assert!(p.backup);
        let done = apply(&b, TID, &src, Mode::Story, None, &p.token, None).unwrap();
        assert_eq!(titles(&b), ["(Autosave) A", "A one", "A two"]);
        let c = standard_container(&saves, TID);
        let read = |n: &str| {
            fs::read(c.join(format!("{n}~0123456789abcdef")).join("v1").join("0")).unwrap()
        };
        assert_eq!(read("Player"), b"player B");
        assert_eq!(read("SettingsProfileSettings"), b"settings B");
        assert_eq!(
            fs::read(saves.join(USER).join("other.dat")).unwrap(),
            b"mine"
        );
        assert_eq!(
            fs::read(title(&b).join("storage").join("s.bin")).unwrap(),
            b"storage B"
        );
        // Undo: the backup this import made, restored whole, gives back every file as it was.
        let id = done.backup.unwrap();
        let undo = plan(&b, TID, &backup_src("own", &id), Mode::Full, None, None).unwrap();
        assert_eq!(undo.origin, "manifest");
        assert_eq!(act(&undo, "SARC0007"), "add");
        apply(
            &b,
            TID,
            &backup_src("own", &id),
            Mode::Full,
            None,
            &undo.token,
            None,
        )
        .unwrap();
        let now = snap(&title(&b));
        let only_saves = |f: &Files| -> Files {
            f.iter()
                .filter(|(k, _)| k.starts_with("saves/") || k.starts_with("storage/"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        assert_eq!(only_saves(&now), only_saves(&before));
    }

    #[test]
    fn one_slot_restore_leaves_everything_else() {
        let t = TempDir::new("saves-slot").unwrap();
        let b = t.join("b");
        let saves = title(&b).join("saves");
        fixture(&saves, "B");
        fs::create_dir_all(title(&b).join("storage")).unwrap();
        fs::write(title(&b).join("storage").join("s.bin"), b"storage B").unwrap();
        let id = make_backup(&b, TID).unwrap();
        put(
            &saves,
            "SARC0002",
            3,
            &header("SARC0002", 2, "B two later", 25.0, 250),
        );
        put(
            &saves,
            "SARC0001",
            2,
            &header("SARC0001", 1, "B one later", 15.0, 150),
        );
        let src = backup_src("own", &id);
        let before = snap(&title(&b));
        // No slot, a name that is not one, a slot the backup does not have: refused, nothing written.
        for (slot, want) in [
            (None, tr!("saves.slot_pick")),
            (Some("..\\x"), tr!("saves.slot_pick")),
            (
                Some("SARC0009"),
                tr!("saves.slot_missing", slot = "SARC0009"),
            ),
        ] {
            assert_eq!(
                plan(&b, TID, &src, Mode::Slot, slot, None).unwrap_err(),
                want
            );
        }
        assert_eq!(snap(&title(&b)), before);
        let p = plan(&b, TID, &src, Mode::Slot, Some("SARC0002"), None).unwrap();
        assert_eq!(act(&p, "SARC0002"), "replace");
        assert_eq!(act(&p, "SARC0001"), "keep");
        assert_eq!(act(&p, "SARC0015"), "keep");
        assert!(p.profiles.iter().all(|x| x.action == "keep"));
        assert_eq!(p.changes, 1);
        let s2 = p.slots.iter().find(|s| s.slot == "SARC0002").unwrap();
        assert_eq!(s2.before.as_ref().unwrap().title, "B two later");
        assert_eq!(s2.after.as_ref().unwrap().title, "B two");
        apply(&b, TID, &src, Mode::Slot, Some("SARC0002"), &p.token, None).unwrap();
        assert_eq!(titles(&b), ["(Autosave) B", "B one later", "B two"]);
        assert_eq!(
            fs::read(title(&b).join("storage").join("s.bin")).unwrap(),
            b"storage B"
        );
        // Two folders of that slot here: which one is meant is not clear, so nothing is done.
        let c = standard_container(&saves, TID)
            .join("SARC0002~ffffffffffffffff")
            .join("v1");
        fs::create_dir_all(&c).unwrap();
        fs::write(c.join("0"), header("SARC0002", 2, "copy", 1.0, 1)).unwrap();
        let e = plan(&b, TID, &src, Mode::Slot, Some("SARC0002"), None).unwrap_err();
        assert_eq!(e, tr!("saves.slot_twice", slot = "SARC0002"));
    }

    #[test]
    fn a_preview_writes_nothing_and_a_stale_one_is_refused() {
        let t = TempDir::new("saves-stale").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let src = path_src(&zip);
        let before = snap(&b);
        plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        plan(&b, TID, &src, Mode::Slot, Some("SARC0001"), None).unwrap();
        // An ambiguous source (two copies of a slot) and a folder with no saves: refused.
        let twice = t.join("twice");
        put(
            &twice.join("x"),
            "SARC0003",
            1,
            &header("SARC0003", 3, "X", 1.0, 1),
        );
        put(
            &twice.join("y"),
            "SARC0003",
            1,
            &header("SARC0003", 3, "Y", 1.0, 1),
        );
        assert!(
            plan(&b, TID, &path_src(&twice), Mode::Full, None, None)
                .unwrap_err()
                .contains("SARC0003")
        );
        let empty = t.join("empty");
        fs::create_dir_all(&empty).unwrap();
        fs::write(empty.join("readme.txt"), b"x").unwrap();
        assert_eq!(
            plan(&b, TID, &path_src(&empty), Mode::Full, None, None).unwrap_err(),
            tr!("saves.no_slots")
        );
        // Story progress from saves with no story slot: refused.
        let prof = t.join("profile-only");
        put(&prof, "Player", 1, b"p");
        assert_eq!(
            plan(&b, TID, &path_src(&prof), Mode::Story, None, None).unwrap_err(),
            tr!("saves.no_slots")
        );
        let p = plan(&b, TID, &src, Mode::Story, None, None).unwrap();
        assert_eq!(snap(&b), before, "a preview writes nothing");
        // The game saved after the preview: that preview is refused, nothing changes.
        put(
            &title(&b).join("saves"),
            "SARC0001",
            5,
            &header("SARC0001", 1, "B newer", 11.0, 110),
        );
        let now = snap(&b);
        let e = apply(&b, TID, &src, Mode::Story, None, &p.token, None).unwrap_err();
        assert_eq!(e, tr!("saves.plan_stale"));
        assert_eq!(snap(&b), now);
        assert!(list(&b, TID).backups.is_empty());
        // Another mode than the one previewed is refused too.
        let p = plan(&b, TID, &src, Mode::Story, None, None).unwrap();
        assert!(apply(&b, TID, &src, Mode::Full, None, &p.token, None).is_err());
        assert_eq!(snap(&b), now);
    }

    #[test]
    fn a_failed_or_cut_short_swap_is_undone_or_finished() {
        let t = TempDir::new("saves-swap").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        fs::create_dir_all(title(&a).join("storage")).unwrap();
        fs::write(title(&a).join("storage").join("s.bin"), b"storage A").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        fs::create_dir_all(title(&b).join("storage")).unwrap();
        fs::write(title(&b).join("storage").join("s.bin"), b"storage B").unwrap();
        let src = path_src(&title(&a));
        let parts_of = |root: &Path| {
            (
                snap(&title(root).join("saves")),
                snap(&title(root).join("storage")),
            )
        };
        let original = parts_of(&b);
        let clean = |root: &Path| {
            let dir = title(root);
            !dir.join(JOURNAL).exists()
                && ["saves", "storage"].iter().all(|n| {
                    !dir.join(aside_name(n, "new")).exists()
                        && !dir.join(aside_name(n, "old")).exists()
                })
        };
        let attempt = |fail: (usize, bool)| {
            let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
            assert_eq!(p.storage.action, "replace");
            FAIL_AT.with(|f| f.set(Some(fail)));
            let r = apply(&b, TID, &src, Mode::Full, None, &p.token, None);
            FAIL_AT.with(|f| f.set(None));
            r
        };
        // An error between the renames: put back at once.
        let e = attempt((1, false)).unwrap_err();
        assert!(e.contains("test failure"), "{e}");
        assert_eq!(parts_of(&b), original);
        assert!(clean(&b) && !interrupted(&b, TID));
        // A crash with the saves swapped and the storage not: the next start undoes it.
        attempt((2, true)).unwrap_err();
        assert!(interrupted(&b, TID));
        assert!(recover(&title(&b)));
        assert_eq!(parts_of(&b), original);
        assert!(clean(&b));
        // A crash after every rename, before the clean-up: the next start keeps the change.
        attempt((4, true)).unwrap_err();
        assert!(interrupted(&b, TID));
        assert!(recover(&title(&b)));
        assert_eq!(parts_of(&b), parts_of(&a));
        assert!(clean(&b));
        // A crash while the new folder was written (no journal yet): dropped, the saves as they are.
        let half = title(&b).join(aside_name("saves", "new"));
        fs::create_dir_all(&half).unwrap();
        assert!(interrupted(&b, TID));
        assert!(recover(&title(&b)));
        assert!(!half.exists() && clean(&b));
        // A crash right after the saves were set aside, with none in their place (an older launcher's): put back.
        fs::rename(
            title(&b).join("saves"),
            title(&b).join(aside_name("saves", "old")),
        )
        .unwrap();
        assert!(interrupted(&b, TID));
        recover(&title(&b));
        assert_eq!(parts_of(&b), parts_of(&a));
    }

    #[test]
    fn a_restore_says_whether_the_backup_is_whole() {
        let t = TempDir::new("saves-whole").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let id = make_backup(&b, TID).unwrap();
        let bk = title(&b).join("backups").join(&id);
        assert!(bk.join(MANIFEST).is_file());
        let p = plan(&b, TID, &backup_src("own", &id), Mode::Full, None, None).unwrap();
        assert_eq!(
            (p.origin.as_str(), p.checked, p.differ, p.changes),
            ("manifest", 5, 0, 0)
        );
        // A file changed in the backup: it is not called whole.
        let f = standard_container(&bk, TID)
            .join("Player~0123456789abcdef")
            .join("v1")
            .join("0");
        fs::write(&f, b"changed").unwrap();
        let p = plan(&b, TID, &backup_src("own", &id), Mode::Full, None, None).unwrap();
        assert_eq!((p.origin.as_str(), p.differ), ("damaged", 1));
        // A backup with no list (Play's, an older launcher's): it cannot be called whole.
        fs::remove_file(bk.join(MANIFEST)).unwrap();
        let p = plan(&b, TID, &backup_src("own", &id), Mode::Full, None, None).unwrap();
        assert_eq!((p.origin.as_str(), p.checked), ("legacy", 0));
        assert_eq!(p.profiles[0].action, "replace");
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
