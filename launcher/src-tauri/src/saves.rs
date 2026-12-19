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
//! Nothing here moves, deletes or writes into a save the game wrote. Backups
//! are copies. A restore or an import copies its saves in beside the live ones
//! and switches each in one step: a container gets a new version beside the
//! one there (the engine reads the highest), a loose file is replaced with the
//! one it replaces kept. The launcher deletes only files it made itself, as a
//! backup's list of files proves, never through a reparse point.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fetch::{self, Existing, R, TempDir};
use crate::i18n::{tr, trn};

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
const NOTE_BUNDLED: &str = "Before the bundled save was put in place"; // i18n-ignore
const NOTE_UNDONE: &str = "Set aside when an interrupted change was undone"; // i18n-ignore
const NOTE_LEFTOVER: &str = "Copy of what an earlier launcher left"; // i18n-ignore
/// What Tune's or the Benchmark's runs played on and wrote (their own data folder, kept: see `tune::RunData`).
pub(crate) const NOTE_RUN: &str = "Played in Tune or the Benchmark"; // i18n-ignore
/// The copy of the saves an earlier Tune took to put back, kept instead (the saves keep what its runs wrote).
pub(crate) const NOTE_TUNE_KEPT: &str = "Before Tune (kept)"; // i18n-ignore

/// A backup's note as the window shows it.
fn note_shown(note: &str) -> String {
    match note {
        NOTE_RESTORE => tr!("saves.note.restoring"),
        NOTE_IMPORT => tr!("saves.note.import"),
        NOTE_PRESET => tr!("saves.note.preset"),
        NOTE_BUNDLED => tr!("saves.note.bundled"),
        NOTE_UNDONE => tr!("saves.note.undone"),
        NOTE_RUN => tr!("saves.note.tune_run"),
        NOTE_TUNE_KEPT => tr!("saves.note.tune_kept"),
        _ => match note.strip_prefix(NOTE_LEFTOVER) {
            Some(rest) => format!("{} {}", tr!("saves.note.leftover"), rest.trim()),
            None => note.to_owned(),
        },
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
    /// What an earlier launcher left beside the saves (Play waits while there is any).
    pub leftovers: Vec<Leftover>,
    /// A change of the saves was cut short and is not finished yet.
    pub interrupted: bool,
    /// Why it could not be finished just now (empty: not tried, or nothing to say).
    pub finish_error: String,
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

/// The part of a save folder's name after `~` as the engine writes it (a hash). A save the game deleted is renamed
/// `<folder>.gone` until the engine removes it: not one of the saves.
fn plain_suffix(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The folder the engine keeps the container `name` in, the one path it opens it at
/// (`crates/vicity-hle/src/modules/xgamesave.rs` `container_dir`): the name made safe (letters, digits, `-` and `_`
/// stay, every other byte `%XX`), cut to 100 characters, then `~` and the 64-bit FNV-1a hash of the exact name.
fn engine_folder(name: &str) -> String {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    readable.truncate(100);
    format!("{readable}~{hash:016x}")
}

/// A container version's list of names (`manifest`), as the engine reads it: length-prefixed UTF-8 (u32 LE), the
/// container's name, its display name, then each blob's (blob `i` is the file `i`).
const ENGINE_MANIFEST: &str = "manifest";

fn engine_names(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

fn is_slot_dir(name: &str) -> bool {
    name.split_once('~')
        .is_some_and(|(n, h)| is_slot_name(n) && plain_suffix(h))
}

/// `Player~...`, `SettingsProfileSettings~...`.
fn is_profile_dir(name: &str) -> bool {
    name.split_once('~')
        .is_some_and(|(n, h)| PROFILES.contains(&n) && plain_suffix(h))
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
        let save = is_slot_dir(&name) || is_profile_dir(&name);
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

/// Something is at `p` (a link that leads nowhere, too).
fn there(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

// ---------- links: never followed, never deleted through ----------

/// A reparse point (a junction, a symbolic link, a mount point, a cloud placeholder): never followed here to read,
/// copy, change or delete.
fn is_reparse(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0 || m.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}

fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| is_reparse(&m))
}

fn link_at(p: &Path) -> io::Error {
    io::Error::other(tr!("saves.linked", path = p.display()))
}

/// The first reparse point on the way from `root` (the install; not itself) down to `p` (itself too); a missing
/// folder ends the way (nothing there to follow). A `p` outside `root` counts as one.
pub(crate) fn link_on_way(root: &Path, p: &Path) -> io::Result<Option<PathBuf>> {
    let Ok(rel) = p.strip_prefix(root) else {
        return Ok(Some(p.to_path_buf()));
    };
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if is_reparse(&m) => return Ok(Some(cur)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// The first reparse point at or under `p` (none is entered).
fn link_under(p: &Path) -> io::Result<Option<PathBuf>> {
    let m = match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    if is_reparse(&m) {
        return Ok(Some(p.to_path_buf()));
    }
    if m.is_dir() {
        for e in fs::read_dir(p)? {
            if let Some(l) = link_under(&e?.path())? {
                return Ok(Some(l));
            }
        }
    }
    Ok(None)
}

/// No reparse point from the install down to `p`, nor at or under it.
fn unlinked(root: &Path, p: &Path) -> io::Result<()> {
    if let Some(l) = link_on_way(root, p)? {
        return Err(link_at(&l));
    }
    match link_under(p)? {
        Some(l) => Err(link_at(&l)),
        None => Ok(()),
    }
}

/// The first reparse point on the way from the install to the title's folder, in its saves or storage, or at its
/// backup folders: while there is one, nothing of the saves is changed, copied or backed up (it would act on
/// another place). (One in a backup refuses only deleting that backup.) One that cannot be looked through counts
/// as one.
pub(crate) fn linked(root: &Path, title_id: &str) -> Option<PathBuf> {
    let t = title_dir(root, title_id);
    let found = || -> io::Result<Option<PathBuf>> {
        if let Some(l) = link_on_way(root, &t)? {
            return Ok(Some(l));
        }
        for n in ["saves", "storage"] {
            if let Some(l) = link_under(&t.join(n))? {
                return Ok(Some(l));
            }
        }
        for n in ["backups", "auto-backups", LOCK] {
            if is_link(&t.join(n)) {
                return Ok(Some(t.join(n)));
            }
        }
        Ok(None)
    };
    found().unwrap_or_else(|_| Some(t.clone()))
}

fn title_unlinked(root: &Path, title_id: &str) -> R<()> {
    match linked(root, title_id) {
        Some(p) => Err(tr!("saves.linked", path = p.display())),
        None => Ok(()),
    }
}

/// Names at the top of a saves folder that a backup of it keeps beside the saves (its note, its list, a change's
/// files, the storage): such a folder cannot be backed up whole, and is not changed.
pub(crate) fn reserved_in(saves: &Path) -> Option<String> {
    fs::read_dir(saves).ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        (BESIDE.iter().any(|b| b.eq_ignore_ascii_case(&n)) || n.eq_ignore_ascii_case("storage"))
            .then_some(n)
    })
}

fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
}

/// A folder an earlier launcher left beside the saves, never moved or deleted here.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Leftover {
    /// The folder (`...\saves.vicity-old`).
    pub path: String,
    /// The backup that holds a copy of it ("" when none could be made yet).
    pub backup: String,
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
        leftovers: leftovers(&dir)
            .into_iter()
            .map(|p| Leftover {
                backup: kept_copy_of(&dir, &p).unwrap_or_default(),
                path: p.display().to_string(),
            })
            .collect(),
        interrupted: incomplete(&dir),
        finish_error: String::new(),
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

/// What a backup says of the game's storage: all of it is in it, or there was none. Not said (`""`, older
/// backups): nothing is known. A restore never takes storage away either way (the launcher deletes no save).
const STORAGE_PRESENT: &str = "present";
const STORAGE_ABSENT: &str = "absent";

/// A name for a new backup (`yyyyMMdd-HHmmss`: now, or the next free second) not taken in `backups`.
fn free_id(backups: &Path) -> String {
    let mut id = crate::start::stamp();
    while there(&backups.join(&id)) || there(&backups.join(format!("{id}.vicity-part"))) {
        id = next_second(&id);
    }
    id
}

/// `yyyyMMdd-HHmmss` one second on (a name, not a date: 59 goes to 60).
fn next_second(id: &str) -> String {
    let n: u64 = id[9..].parse().unwrap_or(0) + 1;
    format!("{}-{n:06}", &id[..8])
}

// ---------- a backup's list of files (its manifest) ----------

/// The list a backup or an export made here keeps beside the saves: every file it holds, with its size and
/// SHA-256, so that a restore can say whether the copy is whole, and so that the launcher deletes only what it can
/// prove it made. Older backups have none (shown as such, and never deleted by the launcher).
const MANIFEST: &str = "vicity-manifest.json";
const MANIFEST_VERSION: u32 = 1;
/// A change's journal, in its backup (see [`Change`]).
const CHANGE: &str = "vicity-change.json";
/// A change's new files before they are switched in.
const STAGE: &str = "vicity-stage";
/// Each file a change replaced, exactly as it was when it was replaced.
const REPLACED: &str = "vicity-replaced";
/// What the game wrote to a save after the backup of a change was made, copied before the change's version of it.
const LATE: &str = "vicity-late";
/// What a backup keeps beside the saves that is not one of them (its note, its list, a change's files, any of them
/// cut short).
const BESIDE: [&str; 9] = [
    NOTE,
    MANIFEST,
    CHANGE,
    STAGE,
    REPLACED,
    LATE,
    "vicity-backup.vicity-part",
    "vicity-manifest.vicity-part",
    "vicity-change.vicity-part",
];
/// Held open while the saves are changed (see [`lock`]).
pub(crate) const LOCK: &str = "vicity-saves.lock";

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
    /// "backup": the saves at the top, the game's storage in `storage`; "export": in `saves` (and `storage`).
    layout: String,
    /// What it holds: "saves", and "storage" when it says what the game's storage was.
    scope: Vec<String>,
    /// What it says of the game's storage ([`STORAGE_PRESENT`], [`STORAGE_ABSENT`]; `""`: not kept).
    #[serde(default)]
    storage: String,
    files: Vec<Entry>,
    /// The launcher's own files beside the copy (its note, a change's journal, the files a change replaced or kept
    /// late): not part of what a restore takes; deleted with the backup as proven.
    #[serde(default)]
    kept: Vec<Entry>,
}

type Files = BTreeMap<String, (u64, String)>;

fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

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
    Ok((size, hex(h)))
}

/// Every file under `dir` (`rel` -> size, SHA-256), the top-level names in `skip` left out (nothing below the top
/// is left out). A missing `dir` has none; a reparse point in it (or it) is an error: nothing is read through one,
/// and nothing is left out unsaid.
fn files_of(dir: &Path, skip: &[&str]) -> io::Result<Files> {
    fn go(base: &Path, dir: &Path, skip: &[&str], top: bool, out: &mut Files) -> io::Result<()> {
        // (A file or folder gone while it is read, as the game renames `v{n}.new`, is not there.)
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if gone(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if top && skip.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let m = match fs::symlink_metadata(e.path()) {
                Err(e) if gone(&e) => continue,
                r => r?,
            };
            if is_reparse(&m) || !(m.is_dir() || m.is_file()) {
                return Err(link_at(&e.path()));
            }
            if m.is_dir() {
                go(base, &e.path(), skip, false, out)?;
            } else {
                let rel = e
                    .path()
                    .strip_prefix(base)
                    .map_err(io::Error::other)?
                    .to_string_lossy()
                    .replace('\\', "/");
                match sha_of(&e.path()) {
                    Err(e) if gone(&e) => {}
                    r => {
                        out.insert(rel, r?);
                    }
                }
            }
        }
        Ok(())
    }
    if is_link(dir) {
        return Err(link_at(dir));
    }
    let mut out = Files::new();
    go(dir, dir, skip, true, &mut out)?;
    Ok(out)
}

fn entries(files: &Files) -> Vec<Entry> {
    files
        .iter()
        .map(|(path, (size, sha))| Entry {
            path: path.clone(),
            size: *size,
            sha256: sha.clone(),
        })
        .collect()
}

fn as_files(e: &[Entry]) -> Files {
    e.iter()
        .map(|e| (e.path.clone(), (e.size, e.sha256.clone())))
        .collect()
}

fn manifest_of(files: &Files, layout: &str, scope: Vec<String>, storage: &str) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        layout: layout.to_owned(),
        scope,
        storage: storage.to_owned(),
        files: entries(files),
        kept: Vec::new(),
    }
}

/// A folder made here that holds saves (at its top) and the storage (in `storage`), given its list: what makes it
/// a backup the launcher may later delete, file by file, as proven. It says the storage was there (`storage`
/// present) or not.
pub(crate) fn seal(backup: &Path) -> io::Result<()> {
    let storage = if backup.join("storage").is_dir() {
        STORAGE_PRESENT
    } else {
        STORAGE_ABSENT
    };
    let files = files_of(backup, &BESIDE)?;
    let mut m = manifest_of(
        &files,
        "backup",
        vec!["saves".to_owned(), "storage".to_owned()],
        storage,
    );
    if there(&backup.join(NOTE)) {
        let (size, sha256) = sha_of(&backup.join(NOTE))?;
        m.kept.push(Entry {
            path: NOTE.to_owned(),
            size,
            sha256,
        });
    }
    for (k, (size, sha256)) in files_of(&backup.join(LATE), &[])? {
        m.kept.push(Entry {
            path: format!("{LATE}/{k}"),
            size,
            sha256,
        });
    }
    write_synced(
        &backup.join(MANIFEST),
        &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?,
    )
}

/// A folder's manifest: None when it has none; an error when it has one that cannot be read.
fn read_manifest(dir: &Path) -> Result<Option<Manifest>, String> {
    let raw = match fs::read(dir.join(MANIFEST)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(r) => r,
    };
    let m: Manifest = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let ok = m.version == MANIFEST_VERSION
        && (m.layout == "backup" || m.layout == "export")
        && ["", STORAGE_PRESENT, STORAGE_ABSENT].contains(&m.storage.as_str());
    if ok {
        Ok(Some(m))
    } else {
        Err(tr!("saves.journal_format"))
    }
}

/// A path a list may name: relative, `/`-separated, each part a plain name (no `..`, no drive, no empty part).
fn plain_rel(p: &str) -> Option<PathBuf> {
    if p.is_empty() || p.contains('\\') || p.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.split('/') {
        if c.is_empty() || c == "." || c == ".." {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

/// What a manifest says against what is there: the files it lists, those of them missing or different, and the
/// files there it does not list (names compared as Windows does, case aside).
fn verify(dir: &Path, m: &Manifest) -> R<(usize, Vec<String>, Vec<String>)> {
    let have: BTreeMap<String, (String, (u64, String))> = files_of(dir, &BESIDE)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), (k, v)))
        .collect();
    let mut differ = Vec::new();
    let mut listed = BTreeSet::new();
    for e in &m.files {
        listed.insert(e.path.to_lowercase());
        if have.get(&e.path.to_lowercase()).map(|h| &h.1) != Some(&(e.size, e.sha256.clone())) {
            differ.push(e.path.clone());
        }
    }
    let extra = have
        .iter()
        .filter(|(k, _)| !listed.contains(k.as_str()))
        .map(|(_, v)| v.0.clone())
        .collect();
    Ok((m.files.len(), differ, extra))
}

// ---------- changes on disk, a step at a time, never through a link ----------

/// Tests: what runs before each step.
#[cfg(test)]
type StepHook = Option<Box<dyn Fn(usize)>>;

#[cfg(test)]
thread_local! {
    /// Tests: (steps taken, the step that fails, whether that is a crash: then every later step fails, gone).
    static CUT: std::cell::Cell<(usize, Option<usize>, bool, bool)> =
        const { std::cell::Cell::new((0, None, false, false)) };
    /// Tests: run before each step (the game saving at any moment).
    pub(crate) static AT_STEP: std::cell::RefCell<StepHook> =
        const { std::cell::RefCell::new(None) };
}

/// Before each change on disk the saves code makes (tests fail one of them, crash there, or write a save there).
fn step() -> io::Result<()> {
    #[cfg(test)]
    {
        let (n, at, crash, gone) = CUT.with(|c| c.get());
        AT_STEP.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f(n)
            }
        });
        if gone {
            return Err(io::Error::other("test: the launcher is gone")); // i18n-ignore
        }
        let hit = at == Some(n);
        CUT.with(|c| c.set((n + 1, at, crash, hit && crash)));
        if hit {
            return Err(io::Error::other("test failure")); // i18n-ignore
        }
    }
    Ok(())
}

/// A new folder; refused when anything is there already.
fn mkdir_new(p: &Path) -> io::Result<()> {
    step()?;
    fs::create_dir(p)
}

/// The folders of `rel` under `base`, each made new or already a plain folder (never a link).
fn mkdirs(base: &Path, rel: &Path) -> io::Result<()> {
    let mut cur = base.to_path_buf();
    for c in rel.components() {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if is_reparse(&m) => return Err(link_at(&cur)),
            Ok(m) if !m.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    cur.display().to_string(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => mkdir_new(&cur)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Copies the plain file `from` to the new file `to` (refused when anything is there), on disk before it
/// returns. What was copied (size, SHA-256).
fn copy_new(from: &Path, to: &Path) -> io::Result<(u64, String)> {
    let m = fs::symlink_metadata(from)?;
    if is_reparse(&m) || !m.is_file() {
        return Err(link_at(from));
    }
    step()?;
    let mut src = fs::File::open(from)?;
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        h.update(&buf[..n]);
        size += n as u64;
    }
    dst.sync_all()?;
    Ok((size, hex(h)))
}

/// Writes the launcher's own new file whole or not at all: beside it first (`.vicity-part`, made new), on disk,
/// then renamed over the launcher's own file of that name (its manifest, its journal: never a save).
fn write_synced(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = p.with_extension("vicity-part");
    if is_link(p) || is_link(&tmp) {
        return Err(link_at(p));
    }
    step()?;
    // Made new, never opened where a file is: one left there (by a crash, or a hard link to a save someone put
    // there) is not written into, and a name of its own is taken beside it.
    let mut tmp = tmp;
    let mut f = loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => break f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tmp = p.with_extension(format!("{}-{n}.vicity-part", std::process::id()));
                if is_link(&tmp) {
                    return Err(link_at(&tmp));
                }
            }
            Err(e) => return Err(e),
        }
    };
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    step()?;
    // (A rename replaces the name only: a hard link at `p` keeps what it holds.)
    fs::rename(&tmp, p)
}

#[cfg(windows)]
fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Moves `from` (the launcher's own file or folder) to `to`, where nothing may be: refused when something is (a
/// save the game wrote there meanwhile is never replaced).
fn place(from: &Path, to: &Path) -> io::Result<()> {
    step()?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let (a, b) = (wide(from), wide(to));
        // SAFETY: both are NUL-terminated wide strings that live through the call.
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if there(to) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)
    }
}

/// The file `live` replaced by `staged` in one step, the file it replaces kept at `keep` (a new name in the
/// change's backup) exactly as it was at that moment (ReplaceFileW): a save written to it until then is kept.
fn replace_keeping(live: &Path, staged: &Path, keep: &Path) -> io::Result<()> {
    step()?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        let (a, b, c) = (wide(live), wide(staged), wide(keep));
        // SAFETY: NUL-terminated wide strings that live through the call; no flags, nothing reserved.
        let ok = unsafe {
            ReplaceFileW(
                a.as_ptr(),
                b.as_ptr(),
                c.as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::rename(live, keep)?;
        fs::rename(staged, live)
    }
}

/// Removes a file (one marked read-only, too).
fn remove_one(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut perm = fs::metadata(p)?.permissions();
            // (Windows: clears the read-only attribute, nothing else.)
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            fs::set_permissions(p, perm)?;
            fs::remove_file(p)
        }
        r => r,
    }
}

/// The one way a file is deleted here: a file the launcher made, proven by its list (`size`, `sha`), a plain file
/// (no reparse point). Anything else is kept (false). A missing one is gone already (true).
fn remove_proven(p: &Path, size: u64, sha: &str) -> io::Result<bool> {
    let m = match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        r => r?,
    };
    if is_reparse(&m) || !m.is_file() || sha_of(p)? != (size, sha.to_owned()) {
        return Ok(false);
    }
    step()?;
    remove_one(p)?;
    Ok(true)
}

/// The folders at and under `dir` left empty, removed bottom up; a reparse point is neither entered nor removed.
/// Whether `dir` is gone.
fn remove_empty_dirs(dir: &Path) -> io::Result<bool> {
    let m = match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        r => r?,
    };
    if is_reparse(&m) || !m.is_dir() {
        return Ok(false);
    }
    let mut empty = true;
    for e in fs::read_dir(dir)? {
        if !remove_empty_dirs(&e?.path())? {
            empty = false;
        }
    }
    if !empty {
        return Ok(false);
    }
    step()?;
    // (Not empty after all: something was written meanwhile, and it stays.)
    Ok(fs::remove_dir(dir).is_ok())
}

/// Deletes a folder of the launcher's own (a backup) as its list proves: first that no reparse point is on the way
/// from the install to it or anywhere in it (else nothing at all is deleted), then each listed file that is exactly
/// as listed, the list itself once nothing else is left, and the folders left empty. What is kept (not as listed,
/// or not listed), by path in it.
fn delete_own(root: &Path, dir: &Path, m: &Manifest) -> io::Result<Vec<String>> {
    unlinked(root, dir)?;
    for e in m.files.iter().chain(&m.kept) {
        let Some(rel) = plain_rel(&e.path) else {
            continue;
        };
        remove_proven(&dir.join(rel), e.size, &e.sha256)?;
    }
    let left: Vec<String> = files_of(dir, &[])?
        .into_keys()
        .filter(|k| k != MANIFEST)
        .collect();
    if left.is_empty() {
        step()?;
        remove_one(&dir.join(MANIFEST))?;
    }
    remove_empty_dirs(dir)?;
    Ok(left)
}

// ---------- backups: copies ----------

/// Every file of the saves and the storage now, by path in a backup (the saves at the top, `storage/...`).
fn live_files(t: &Path) -> io::Result<Files> {
    let mut out = files_of(&t.join("saves"), &[])?;
    for (k, v) in files_of(&t.join("storage"), &[])? {
        out.insert(format!("storage/{k}"), v);
    }
    Ok(out)
}

fn live_path(t: &Path, rel: &str) -> PathBuf {
    let r: PathBuf = rel.split('/').collect();
    match r.strip_prefix("storage") {
        Ok(s) => t.join("storage").join(s),
        Err(_) => t.join("saves").join(r),
    }
}

/// Copies the saves and the storage as they are now into the new folder `to` (refused when anything is there):
/// copied, read again, and what changed meanwhile copied again beside (four rounds at most; the copy holds every
/// file as it was at least once, and the last round's files as they are). Nothing is taken from the saves.
fn copy_live(t: &Path, to: &Path) -> io::Result<()> {
    mkdir_new(to)?;
    let mut copied = Files::new();
    for round in 0..4 {
        let now = live_files(t)?;
        let todo: Vec<String> = now
            .iter()
            .filter(|(k, v)| copied.get(*k) != Some(v))
            .map(|(k, _)| k.clone())
            .collect();
        if todo.is_empty() {
            return Ok(());
        }
        for rel in todo {
            let r: PathBuf = rel.split('/').collect();
            if let Some(parent) = r.parent() {
                mkdirs(to, parent)?;
            }
            let mut dst = to.join(&r);
            if round > 0 && there(&dst) {
                // Written again meanwhile: this copy kept beside the earlier one, as the launcher's own.
                let late = Path::new(LATE).join(format!("copy{round}")).join(&r);
                mkdirs(to, late.parent().unwrap_or(Path::new("")))?;
                dst = to.join(late);
            }
            match copy_new(&live_path(t, &rel), &dst) {
                Ok(got) => {
                    copied.insert(rel, got);
                }
                // (Gone meanwhile: the game moved on; the next round sees what it wrote instead.)
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// A backup of the saves and the storage as they are now in `folder` (`backups`, `auto-backups`) as `name` (None:
/// the next free `yyyyMMdd-HHmmss`), with its note and the list of every file in it: made as `<name>.vicity-part`
/// (new, never through a link) and renamed in when whole. Its folder name.
fn backup_into(
    root: &Path,
    title_id: &str,
    folder: &str,
    name: Option<&str>,
    note: &str,
) -> R<String> {
    let t = title_dir(root, title_id);
    title_unlinked(root, title_id)?;
    if let Some(n) = reserved_in(&t.join("saves")) {
        return Err(tr!("saves.reserved_name", name = n));
    }
    let made = || -> io::Result<String> {
        mkdirs(root, &Path::new("data").join(title_id).join(folder))?;
        let dir = t.join(folder);
        let id = name.map_or_else(|| free_id(&dir), str::to_owned);
        let part = dir.join(format!("{id}.vicity-part"));
        copy_live(&t, &part)?;
        if !note.is_empty() {
            step()?;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(part.join(NOTE))?;
            f.write_all(note.as_bytes())?;
            f.sync_all()?;
        }
        seal(&part)?;
        place(&part, &dir.join(&id))?;
        Ok(id)
    };
    made().map_err(|e| tr!("saves.backup_not_made", error = e))
}

pub fn make_backup(root: &Path, title_id: &str) -> R<String> {
    let _lock = lock(root, title_id)?;
    finish_changes(root, title_id)?;
    let t = title_dir(root, title_id);
    if live_files(&t).map_err(|e| e.to_string())?.is_empty() {
        return Err(tr!("saves.nothing_to_back_up"));
    }
    backup_into(root, title_id, "backups", None, "")
}

/// Deletes one of the player's backups, as its list proves (see [`delete_own`]): one with no list (made by an
/// earlier launcher) or with a link on the way or in it is not deleted, and what is not as listed is kept; the
/// player is told.
pub fn delete_backup(root: &Path, title_id: &str, id: &str) -> R<()> {
    let _lock = lock(root, title_id)?;
    // A change cut short needs the backup it made: none is deleted until it is finished.
    if interrupted(root, title_id) {
        return Err(tr!("saves.interrupted"));
    }
    let p = backup_dir(root, title_id, "own", id)?;
    let m = match read_manifest(&p) {
        Ok(Some(m)) => m,
        // A deletion cut short after its list went holds only empty folders: those go (no file is deleted).
        Ok(None) if unlinked(root, &p).is_ok() && files_of(&p, &[]).is_ok_and(|f| f.is_empty()) => {
            remove_empty_dirs(&p).map_err(|e| tr!("saves.backup_not_deleted", error = e))?;
            return Ok(());
        }
        _ => return Err(tr!("saves.backup_unproven", path = p.display())),
    };
    let kept = delete_own(root, &p, &m).map_err(|e| tr!("saves.backup_not_deleted", error = e))?;
    if kept.is_empty() {
        Ok(())
    } else {
        Err(trn!(
            "saves.backup_kept_files",
            kept.len(),
            path = p.display()
        ))
    }
}

/// Play's backup of the saves and storage before every start (under the lock the caller holds), then the rolling
/// ones past the 3 newest deleted as proven: one with no list, or with a link on the way or in it, is never
/// deleted. What to tell the player.
pub(crate) fn auto_backup(_lock: &Lock, root: &Path, title_id: &str) -> Vec<String> {
    let t = title_dir(root, title_id);
    let mut said = Vec::new();
    if live_files(&t).is_ok_and(|f| f.is_empty()) {
        return said;
    }
    let bk = t.join("auto-backups");
    let mut id = format!("save-{}", crate::start::stamp());
    while there(&bk.join(&id)) || there(&bk.join(format!("{id}.vicity-part"))) {
        id = format!("save-{}", next_second(&id[5..]));
    }
    if let Err(e) = backup_into(root, title_id, "auto-backups", Some(&id), "") {
        said.push(e);
        return said;
    }
    let mut proven: Vec<(String, PathBuf, Manifest)> = fs::read_dir(&bk)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    let m = read_manifest(&e.path()).ok().flatten()?;
                    (n != id && n.strip_prefix("save-").is_some_and(is_stamp))
                        .then(|| (n, e.path(), m))
                })
                .collect()
        })
        .unwrap_or_default();
    proven.sort_by(|a, b| b.0.cmp(&a.0));
    // (The new one and the 2 newest others.)
    for (_, p, m) in proven.iter().skip(2) {
        match delete_own(root, p, m) {
            Ok(kept) if kept.is_empty() => {}
            Ok(kept) => said.push(trn!(
                "saves.backup_kept_files",
                kept.len(),
                path = p.display()
            )),
            Err(e) => said.push(tr!("saves.auto_not_pruned", path = p.display(), error = e)),
        }
    }
    said
}

// ---------- one change at a time: the lock ----------

/// Held while the saves are changed (a restore, an import, a backup, Play getting them ready): the file [`LOCK`]
/// in the title's folder, open for this process alone. Another launcher (the classic one opens it the same way),
/// or Play in this one, cannot take it meanwhile. Let go when dropped, and by Windows when the process ends. The
/// file itself stays (nothing is deleted beside the saves).
pub struct Lock {
    _file: fs::File,
}

pub fn lock(root: &Path, title_id: &str) -> R<Lock> {
    let dir = title_dir(root, title_id);
    if let Ok(Some(l)) = link_on_way(root, &dir) {
        return Err(tr!("saves.linked", path = l.display()));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(LOCK);
    if is_link(&path) {
        return Err(tr!("saves.linked", path = path.display()));
    }
    let mut o = fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    match o.open(&path) {
        Ok(f) => Ok(Lock { _file: f }),
        // ERROR_SHARING_VIOLATION: someone holds it.
        Err(e) if e.raw_os_error() == Some(32) => Err(tr!("saves.busy")),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

// ---------- a change: new files beside the saves, switched in one at a time ----------

/// One switch of a change. Nothing of the saves is moved or deleted: a container gets a new version beside the one
/// there (the engine reads the highest), a file is replaced in one step with the one it replaces kept.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Op {
    /// The version folder `v<number>` of the container `container` (relative to the title's folder), staged in
    /// `stage` (relative to the change's backup) with exactly `files`.
    #[serde(rename_all = "camelCase")]
    Version {
        container: String,
        number: u64,
        stage: String,
        files: Vec<Entry>,
    },
    /// The file `path` (relative to the title's folder), staged in `stage`.
    #[serde(rename_all = "camelCase")]
    File {
        path: String,
        stage: String,
        size: u64,
        sha256: String,
    },
}

/// The journal of a change ([`CHANGE`], in its backup): "staging" (the new files are copied in beside; a crash
/// undoes it, the staged files removed as proven), "switching" (each switch done or to do: a crash finishes it),
/// "done", "aborted", "stopped" (put back by a restore from its backup instead). `kept` names every file the
/// switches kept (what was replaced, what the game wrote late).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Change {
    version: u32,
    phase: String,
    ops: Vec<Op>,
    #[serde(default)]
    kept: Vec<Entry>,
}

const CHANGE_VERSION: u32 = 3;

/// What a change puts in place, read from a source copied out.
enum Want {
    Version {
        /// The live container folder (made when the save is new).
        container: PathBuf,
        /// The version folder to copy (in a temporary copy of the source).
        from: PathBuf,
        files: Files,
    },
    File {
        target: PathBuf,
        from: PathBuf,
        size: u64,
        sha: String,
    },
}

/// Whether every item of a change can be switched in one step: refused before anything is switched when something
/// is in the way (a file where a folder goes, a folder where a file goes, a file that is read-only or cannot be
/// replaced now). Checked when the change is worked out and again right before its switch.
fn blocked(t: &Path, wants: &[Want]) -> R<()> {
    let in_way =
        |p: &Path, why: String| Err(tr!("saves.in_the_way", path = p.display(), why = why));
    for w in wants {
        let (target, file) = match w {
            Want::Version { container, .. } => (container.as_path(), false),
            Want::File { target, .. } => (target.as_path(), true),
        };
        let rel = target
            .strip_prefix(t)
            .map_err(|_| tr!("saves.journal_format"))?;
        let parts: Vec<_> = rel.components().collect();
        let mut cur = t.to_path_buf();
        for (k, c) in parts.iter().enumerate() {
            cur.push(c);
            let m = match fs::symlink_metadata(&cur) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return in_way(&cur, tr!("saves.why_locked", error = e)),
                Ok(m) => m,
            };
            if is_reparse(&m) {
                return Err(tr!("saves.linked", path = cur.display()));
            }
            if k + 1 == parts.len() && file {
                if m.is_dir() {
                    return in_way(&cur, tr!("saves.why_folder"));
                }
                if m.permissions().readonly() {
                    return in_way(&cur, tr!("saves.why_read_only"));
                }
                if let Err(e) = replaceable(&cur) {
                    return in_way(&cur, tr!("saves.why_locked", error = e));
                }
            } else if !m.is_dir() {
                return in_way(&cur, tr!("saves.why_file"));
            }
        }
    }
    Ok(())
}

/// Opened as ReplaceFileW opens the file it replaces (read and delete; others may read, write and delete).
fn replaceable(p: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        fs::OpenOptions::new()
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(7)
            .open(p)
            .map(drop)
    }
    #[cfg(not(windows))]
    {
        fs::File::open(p).map(drop)
    }
}

fn rel_of(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn path_of(base: &Path, rel: &str) -> io::Result<PathBuf> {
    plain_rel(rel)
        .map(|r| base.join(r))
        .ok_or_else(|| io::Error::other(tr!("saves.journal_format")))
}

/// A version folder's number as the engine reads it (`v` and a u64; `v02` reads as 2).
fn version_number(name: &str) -> Option<u64> {
    name.strip_prefix('v')?.parse().ok()
}

/// The highest version number in a container (0: none), and its folder's name.
fn top_version(dir: &Path) -> io::Result<(u64, Option<String>)> {
    let rd = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, None)),
        r => r?,
    };
    let mut top = (0, None);
    for e in rd {
        let n = e?.file_name().to_string_lossy().into_owned();
        if let Some(v) = version_number(&n)
            && (top.1.is_none() || v > top.0)
        {
            top = (v, Some(n));
        }
    }
    Ok(top)
}

fn write_change(b: &Path, j: &Change) -> io::Result<()> {
    write_synced(
        &b.join(CHANGE),
        &serde_json::to_vec_pretty(j).map_err(io::Error::other)?,
    )
}

fn read_change(b: &Path) -> Result<Option<Change>, String> {
    let raw = match fs::read(b.join(CHANGE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(r) => r,
    };
    let j: Change = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let rels_ok = j.ops.iter().all(|o| match o {
        Op::Version {
            container,
            stage,
            files,
            ..
        } => {
            plain_rel(container).is_some()
                && plain_rel(stage).is_some()
                && files.iter().all(|f| plain_rel(&f.path).is_some())
        }
        Op::File { path, stage, .. } => plain_rel(path).is_some() && plain_rel(stage).is_some(),
    }) && j.kept.iter().all(|k| plain_rel(&k.path).is_some());
    let ok = j.version == CHANGE_VERSION
        && ["staging", "switching", "done", "aborted", "stopped"].contains(&j.phase.as_str())
        && rels_ok;
    if ok {
        Ok(Some(j))
    } else {
        Err(tr!("saves.journal_format"))
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: run right before a change's first switch (the game saving then).
    pub(crate) static BEFORE_SWITCH: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

fn before_switch() {
    #[cfg(test)]
    BEFORE_SWITCH.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f()
        }
    });
}

/// Puts `wants` in place under the held `_lock`: the saves and storage backed up first (a copy: the backup this
/// change's Undo restores), the new files copied in beside them into that backup with the journal, `busy` asked
/// again, then each switched in. The id of the backup.
fn change(
    _lock: &Lock,
    root: &Path,
    title_id: &str,
    wants: &[Want],
    note: &str,
    busy: &dyn Fn() -> R<()>,
) -> R<String> {
    let t = title_dir(root, title_id);
    title_unlinked(root, title_id)?;
    busy()?;
    let id = backup_into(root, title_id, "backups", None, note)?;
    let b = t.join("backups").join(&id);
    let mut ops = Vec::new();
    for (i, w) in wants.iter().enumerate() {
        let stage = format!("{STAGE}/{i}");
        ops.push(match w {
            Want::Version {
                container, files, ..
            } => Op::Version {
                container: rel_of(&t, container),
                number: top_version(container).map_err(|e| e.to_string())?.0 + 1,
                stage,
                files: entries(files),
            },
            Want::File {
                target, size, sha, ..
            } => Op::File {
                path: rel_of(&t, target),
                stage,
                size: *size,
                sha256: sha.clone(),
            },
        });
    }
    let mut j = Change {
        version: CHANGE_VERSION,
        phase: "staging".to_owned(),
        ops,
        kept: Vec::new(),
    };
    let staged = |j: &Change| -> R<()> {
        write_change(&b, j).map_err(|e| e.to_string())?;
        mkdir_new(&b.join(STAGE)).map_err(|e| e.to_string())?;
        for (i, w) in wants.iter().enumerate() {
            let to = b.join(STAGE).join(i.to_string());
            match w {
                Want::Version { from, files, .. } => {
                    mkdir_new(&to).map_err(|e| e.to_string())?;
                    for (rel, want) in files {
                        let r = plain_rel(rel).ok_or_else(|| tr!("saves.journal_format"))?;
                        if let Some(p) = r.parent() {
                            mkdirs(&to, p).map_err(|e| e.to_string())?;
                        }
                        let got =
                            copy_new(&from.join(&r), &to.join(&r)).map_err(|e| e.to_string())?;
                        if &got != want {
                            return Err(tr!("saves.plan_stale"));
                        }
                    }
                }
                Want::File {
                    from, size, sha, ..
                } => {
                    let got = copy_new(from, &to).map_err(|e| e.to_string())?;
                    if got != (*size, sha.clone()) {
                        return Err(tr!("saves.plan_stale"));
                    }
                }
            }
        }
        blocked(&t, wants)?;
        busy()
    };
    if let Err(e) = staged(&j) {
        // Nothing of the saves was touched: what was staged goes (as proven), the backup stays.
        return Err(match abort(root, &b, &mut j) {
            Ok(()) => e,
            Err(x) => tr!("saves.not_finished", error = format!("{e}; {x}")),
        });
    }
    let go = |j: &mut Change| -> io::Result<()> {
        j.phase = "switching".to_owned();
        write_change(&b, j)?;
        before_switch();
        switch_all(root, &t, &b, j)?;
        done(&b, j)
    };
    go(&mut j).map_err(|e| unfinished(&e))?;
    Ok(id)
}

/// Undoes a change still staging: its staged files removed as proven (the saves were not touched); the journal
/// says so. A journal not written yet: nothing was staged.
fn abort(root: &Path, b: &Path, j: &mut Change) -> io::Result<()> {
    if !there(&b.join(CHANGE)) {
        return Ok(());
    }
    unstage(root, b, j)?;
    j.phase = "aborted".to_owned();
    write_change(b, j)?;
    seal_change(b, j)
}

/// The staged files of a change still in its backup (switches not made), removed as proven.
fn unstage(root: &Path, b: &Path, j: &Change) -> io::Result<()> {
    unlinked(root, b)?;
    for o in &j.ops {
        match o {
            Op::Version { stage, files, .. } => {
                let d = path_of(b, stage)?;
                for f in files {
                    remove_proven(&path_of(&d, &f.path)?, f.size, &f.sha256)?;
                }
                remove_empty_dirs(&d)?;
            }
            Op::File {
                stage,
                size,
                sha256,
                ..
            } => {
                remove_proven(&path_of(b, stage)?, *size, sha256)?;
            }
        }
    }
    remove_empty_dirs(&b.join(STAGE)).map(drop)
}

/// Every switch of a change, each done once (run again after a crash, it goes on where it stopped).
fn switch_all(root: &Path, t: &Path, b: &Path, j: &mut Change) -> io::Result<()> {
    for i in 0..j.ops.len() {
        switch_one(root, t, b, j, i)?;
    }
    Ok(())
}

/// The files of a folder are exactly `files`.
fn holds(dir: &Path, files: &[Entry]) -> bool {
    files_of(dir, &[]).is_ok_and(|have| have == as_files(files))
}

/// Records a file the change kept (in its journal, so that deleting the backup later can prove it).
fn note_kept(b: &Path, j: &mut Change, rel: &str) -> io::Result<()> {
    if j.kept.iter().any(|k| k.path == rel) {
        return Ok(());
    }
    let (size, sha256) = sha_of(&path_of(b, rel)?)?;
    j.kept.push(Entry {
        path: rel.to_owned(),
        size,
        sha256,
    });
    write_change(b, j)
}

/// Copies of what the game wrote to the container `container` after the backup `b` was made: every version
/// below `below` (the change's own) that the backup does not hold as it is, kept in the backup. The engine deletes
/// the older versions the next time it reads the container; the launcher deletes none, so they are all still
/// there to copy after the change's version went in.
fn keep_late(b: &Path, j: &mut Change, t: &Path, container: &str, below: u64) -> io::Result<()> {
    let cont = path_of(t, container)?;
    let rd = match fs::read_dir(&cont) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let mut names = Vec::new();
    for e in rd {
        let n = e?.file_name().to_string_lossy().into_owned();
        if version_number(&n).is_some_and(|v| v < below) {
            names.push(n);
        }
    }
    names.sort();
    let in_saves = container.strip_prefix("saves/").unwrap_or(container);
    for vname in names {
        let live = match files_of(&cont.join(&vname), &[]) {
            Ok(f) if !f.is_empty() => f,
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if files_of(&path_of(b, in_saves)?.join(&vname), &[]).is_ok_and(|f| f == live) {
            continue;
        }
        keep_version(b, j, &cont, container, &vname, &live)?;
    }
    Ok(())
}

fn keep_version(
    b: &Path,
    j: &mut Change,
    cont: &Path,
    container: &str,
    vname: &str,
    live: &Files,
) -> io::Result<()> {
    for k in 1..100 {
        let rel = if k == 1 {
            format!("{LATE}/{container}/{vname}")
        } else {
            format!("{LATE}/{container}/{vname}~{k}")
        };
        let to = path_of(b, &rel)?;
        if there(&to) {
            if files_of(&to, &[]).is_ok_and(|f| f == *live) {
                for f in live.keys() {
                    note_kept(b, j, &format!("{rel}/{f}"))?;
                }
                return Ok(());
            }
            // (A copy cut short, or of another version: kept as it is; this one goes beside it.)
            continue;
        }
        mkdirs(b, Path::new(&rel))?;
        for f in live.keys() {
            let r = plain_rel(f).ok_or_else(|| io::Error::other(tr!("saves.journal_format")))?;
            if let Some(p) = r.parent() {
                mkdirs(&to, p)?;
            }
            copy_new(&cont.join(vname).join(&r), &to.join(&r))?;
            note_kept(b, j, &format!("{rel}/{f}"))?;
        }
        return Ok(());
    }
    Err(io::Error::other(tr!("saves.unclear", name = container)))
}

/// The version in the container that holds exactly `files`, the highest first.
fn version_holding(cont: &Path, files: &[Entry]) -> io::Result<Option<u64>> {
    let mut found = Vec::new();
    match fs::read_dir(cont) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        rd => {
            for e in rd? {
                let n = e?.file_name().to_string_lossy().into_owned();
                if let Some(v) = version_number(&n)
                    && n == format!("v{v}")
                {
                    found.push(v);
                }
            }
        }
    }
    found.sort_unstable_by(|a, b| b.cmp(a));
    Ok(found
        .into_iter()
        .find(|v| holds(&cont.join(format!("v{v}")), files)))
}

fn switch_one(root: &Path, t: &Path, b: &Path, j: &mut Change, i: usize) -> io::Result<()> {
    match j.ops[i].clone() {
        Op::Version {
            container,
            number,
            stage,
            files,
        } => {
            let cont = path_of(t, &container)?;
            let staged = path_of(b, &stage)?;
            if !there(&staged) {
                // Switched already: the version it became holds exactly its files (its number written down after
                // it went in, so looked for), and what the game wrote before it is kept.
                let Some(n) = version_holding(&cont, &files)? else {
                    return Err(io::Error::other(tr!("saves.unclear", name = container)));
                };
                return placed(b, j, t, i, &container, n);
            }
            if let Some(l) = link_on_way(root, &cont)? {
                return Err(link_at(&l));
            }
            mkdirs(t, Path::new(&container))?;
            // What the game wrote since the backup copied first (a newer version makes the engine delete the older
            // ones when it next reads the container); what it writes from here to the switch is copied after it.
            keep_late(b, j, t, &container, u64::MAX)?;
            // The version goes in after the newest there at that moment, with nothing written between the look
            // and the move: when the game took that number meanwhile, the move is refused and tried again after it.
            for _ in 0..64 {
                let n = number.max(top_version(&cont)?.0 + 1);
                let to = cont.join(format!("v{n}"));
                match place(&staged, &to) {
                    Ok(()) => return placed(b, j, t, i, &container, n),
                    Err(_) if there(&to) && there(&staged) => {}
                    Err(e) => return Err(e),
                }
            }
            Err(io::Error::other(tr!("saves.unclear", name = container)))
        }
        Op::File {
            path,
            stage,
            size,
            sha256,
        } => {
            let target = path_of(t, &path)?;
            let staged = path_of(b, &stage)?;
            let keep_rel = format!("{REPLACED}/{path}");
            let keep = path_of(b, &keep_rel)?;
            if !there(&staged) {
                if there(&keep) {
                    note_kept(b, j, &keep_rel)?;
                }
                return if sha_of(&target).is_ok_and(|h| h == (size, sha256.clone())) {
                    Ok(())
                } else {
                    Err(io::Error::other(tr!("saves.unclear", name = path)))
                };
            }
            if let Some(l) = link_on_way(root, &target)? {
                return Err(link_at(&l));
            }
            if let Some(parent) = Path::new(&path).parent() {
                mkdirs(t, parent)?;
            }
            for _ in 0..4 {
                if there(&target) {
                    if there(&keep) {
                        // A file kept for this path already and one there again: whose is which is not clear.
                        return Err(io::Error::other(tr!("saves.unclear", name = path)));
                    }
                    if let Some(p) = Path::new(&keep_rel).parent() {
                        mkdirs(b, p)?;
                    }
                    match replace_keeping(&target, &staged, &keep) {
                        Ok(()) => {}
                        // (Replaced but not moved in: the one replaced is kept; the new one goes in now.)
                        Err(_) if !there(&target) && there(&keep) && there(&staged) => {
                            place(&staged, &target)?;
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    match place(&staged, &target) {
                        Ok(()) => {}
                        Err(_) if there(&target) && there(&staged) => continue,
                        Err(e) => return Err(e),
                    }
                }
                if there(&keep) {
                    note_kept(b, j, &keep_rel)?;
                }
                return Ok(());
            }
            Err(io::Error::other(tr!("saves.unclear", name = path)))
        }
    }
}

/// After a version went in as `v{n}`: its number written down, and every version the game wrote before it kept.
fn placed(b: &Path, j: &mut Change, t: &Path, i: usize, container: &str, n: u64) -> io::Result<()> {
    if let Op::Version { number, .. } = &mut j.ops[i]
        && *number != n
    {
        *number = n;
        write_change(b, j)?;
    }
    keep_late(b, j, t, container, n)
}

/// A change done: the journal says so, and the backup's list names it and every file the change kept (so that
/// deleting the backup later can prove them); the staging folder, empty now, goes.
fn done(b: &Path, j: &mut Change) -> io::Result<()> {
    j.phase = "done".to_owned();
    write_change(b, j)?;
    seal_change(b, j)?;
    remove_empty_dirs(&b.join(STAGE)).map(drop)
}

/// The backup's list extended by the change's own files (its journal, what it kept). Run again, it changes nothing.
fn seal_change(b: &Path, j: &Change) -> io::Result<()> {
    let Ok(Some(mut m)) = read_manifest(b) else {
        return Err(io::Error::other(tr!("saves.journal_format")));
    };
    let (size, sha256) = sha_of(&b.join(CHANGE))?;
    let mut want: Vec<Entry> = m
        .kept
        .iter()
        .filter(|k| k.path != CHANGE && !j.kept.iter().any(|x| x.path == k.path))
        .cloned()
        .collect();
    want.extend(j.kept.iter().cloned());
    want.push(Entry {
        path: CHANGE.to_owned(),
        size,
        sha256,
    });
    if m.kept == want {
        return Ok(());
    }
    m.kept = want;
    write_synced(
        &b.join(MANIFEST),
        &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?,
    )
}

/// Every change's journal in the title's backups (by backup folder); one that cannot be read is an error.
fn changes_in(t: &Path) -> R<Vec<(PathBuf, Change)>> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(t.join("backups")) else {
        return Ok(out);
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir() && !is_reparse(&m)))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for b in dirs {
        if !there(&b.join(CHANGE)) {
            continue;
        }
        match read_change(&b) {
            Ok(Some(j)) => out.push((b, j)),
            Ok(None) => {}
            Err(e) => {
                return Err(tr!(
                    "saves.change_unreadable",
                    path = b.join(CHANGE).display(),
                    error = e
                ));
            }
        }
    }
    Ok(out)
}

/// A change not finished (staging or switching), or a journal that cannot be read.
fn incomplete(t: &Path) -> bool {
    changes_in(t).map_or(true, |c| {
        c.iter()
            .any(|(_, j)| j.phase == "staging" || j.phase == "switching")
    })
}

/// A change cut short (the launcher closed or crashed in it), or anything an earlier launcher left: Play waits,
/// and no backup is deleted.
pub fn interrupted(root: &Path, title_id: &str) -> bool {
    let t = title_dir(root, title_id);
    incomplete(&t) || !leftovers(&t).is_empty()
}

/// Changes cut short, finished: one still staging is undone (its staged files removed, as proven; the saves were
/// not touched), one switching is finished, one done gets its list completed. A journal that cannot be read, or a
/// link anywhere in the saves, stops it (nothing is changed).
fn finish_changes(root: &Path, title_id: &str) -> R<()> {
    let t = title_dir(root, title_id);
    let todo = changes_in(&t)?;
    if todo
        .iter()
        .all(|(_, j)| matches!(j.phase.as_str(), "aborted" | "stopped"))
    {
        return Ok(());
    }
    title_unlinked(root, title_id)?;
    for (b, mut j) in todo {
        let r = match j.phase.as_str() {
            "staging" => abort(root, &b, &mut j),
            "switching" => unlinked(root, &b)
                .and_then(|()| switch_all(root, &t, &b, &mut j))
                .and_then(|()| done(&b, &mut j)),
            "done" => seal_change(&b, &j),
            _ => Ok(()),
        };
        r.map_err(|e| unfinished(&e))?;
    }
    Ok(())
}

/// A change that could not be finished: why, and the way out.
fn unfinished(e: &dyn std::fmt::Display) -> String {
    format!(
        "{} {}",
        tr!("saves.not_finished", error = e),
        tr!("saves.put_back_hint")
    )
}

/// The way out of a change that cannot be finished (something came in its way after it began): the saves put back
/// as they were before it, by a restore from the backup it made (nothing is removed: what it added stays). When that
/// restore cannot be done either, the change stays unfinished as it was (Play waits) and why is said. The caller
/// has checked that the game does not run. The id of the restore's backup; None when nothing was unfinished.
pub fn put_back_unfinished(
    root: &Path,
    title_id: &str,
    busy: &dyn Fn() -> R<()>,
) -> R<Option<String>> {
    let held = lock(root, title_id)?;
    if finish_changes(root, title_id).is_ok() {
        return Ok(None);
    }
    let t = title_dir(root, title_id);
    let mut last = None;
    for (b, mut j) in changes_in(&t)? {
        if j.phase != "switching" {
            continue;
        }
        unlinked(root, &b).map_err(|e| e.to_string())?;
        let id = b
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        j.phase = "stopped".to_owned();
        write_change(&b, &j).map_err(|e| e.to_string())?;
        let src = Source::Backup {
            kind: "own".to_owned(),
            id,
        };
        let back = prepare(root, title_id, &src, Mode::Full, None, None).and_then(|p| {
            if p.plan.ack {
                return Err(tr!("saves.ack_needed"));
            }
            change(&held, root, title_id, &p.wants, NOTE_RESTORE, busy)
        });
        match back {
            Ok(n) => {
                // What it staged and never switched goes, as proven (the launcher's own, in its backup).
                let _ = unstage(root, &b, &j);
                let _ = seal_change(&b, &j);
                last = Some(n);
            }
            Err(e) => {
                j.phase = "switching".to_owned();
                let _ = write_change(&b, &j);
                return Err(e);
            }
        }
    }
    Ok(last)
}

/// The title's folder reached through a link (the game's data moved elsewhere by the player): Play goes on there
/// without the saves' lock, backup or bundled save (nothing is written or deleted through a link). The link.
pub(crate) fn reached_through_link(root: &Path, title_id: &str) -> Option<PathBuf> {
    let t = title_dir(root, title_id);
    link_on_way(root, &t).unwrap_or(Some(t))
}

/// Play through such a link: still refused while a change is unfinished there or an earlier launcher left
/// something (looked at only: nothing is changed through the link).
pub(crate) fn unfinished_there(root: &Path, title_id: &str) -> R<()> {
    let t = title_dir(root, title_id);
    changes_in(&t)?;
    if incomplete(&t) || !leftovers(&t).is_empty() {
        return Err(tr!("saves.interrupted"));
    }
    Ok(())
}

/// [`finish_changes`] under the lock a caller holds (Tune, the Benchmark).
pub fn recover_under(_lock: &Lock, root: &Path, title_id: &str) -> R<()> {
    finish_changes(root, title_id)
}

/// The Saves page opening: changes cut short finished, under the lock; what an earlier launcher left is copied into
/// a backup (once) and listed.
pub fn recover_title(root: &Path, title_id: &str) -> R<()> {
    let _lock = lock(root, title_id)?;
    finish_changes(root, title_id)?;
    keep_leftovers(root, title_id);
    Ok(())
}

/// Play getting the saves ready, under the lock it holds: changes cut short finished, and refused while an earlier
/// launcher's leftover is there (a copy of it is kept first).
pub(crate) fn ready_for_play(_lock: &Lock, root: &Path, title_id: &str) -> R<()> {
    finish_changes(root, title_id)?;
    leftovers_block(root, title_id)
}

// ---------- the launcher's own copies of the saves, kept as backups ----------

/// Every file under `dir` (`/`-separated, with its size and SHA-256), as a backup's manifest lists them. A missing
/// folder has none; a link in it is an error.
pub(crate) fn listing(dir: &Path) -> io::Result<Files> {
    files_of(dir, &[])
}

/// A folder of the launcher's own (a run's copy of the saves) deleted as its record `listed` proves, the way a
/// backup is: nothing when a reparse point is in it; each listed file only when exactly as listed; then the folders
/// left empty. What is kept (not as listed, or not listed), by path in it.
pub(crate) fn remove_listed(dir: &Path, listed: &Files) -> io::Result<Vec<String>> {
    if is_link(dir) {
        return Err(link_at(dir));
    }
    if let Some(l) = link_under(dir)? {
        return Err(link_at(&l));
    }
    for (rel, (size, sha)) in listed {
        if let Some(r) = plain_rel(rel) {
            remove_proven(&dir.join(r), *size, sha)?;
        }
    }
    let left: Vec<String> = files_of(dir, &[])?.into_keys().collect();
    remove_empty_dirs(dir)?;
    Ok(left)
}

/// A folder of the launcher's own holding saves and the game's storage (Tune's runs, an earlier Tune's copy), made
/// a backup of the title's folder `dir` by renames (nothing there is replaced: each goes to a new name): `saves`
/// at its top, `storage` in `storage`, the note, and the list. `folder` is "auto-backups" (the id
/// `save-<stamp>`) or "backups" (`<stamp>`). Nothing is copied or deleted, and nothing of the title's own saves is
/// touched. Its id; None when neither folder is there.
pub(crate) fn keep_moved(
    dir: &Path,
    folder: &str,
    saves: &Path,
    storage: &Path,
    note: &str,
) -> io::Result<Option<String>> {
    let is_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_reparse(&m));
    let (s, st) = (is_dir(saves), is_dir(storage));
    if !s && !st {
        return Ok(None);
    }
    if s && let Some(n) = reserved_in(saves) {
        return Err(io::Error::other(tr!("saves.reserved_name", name = n)));
    }
    if is_link(dir) {
        return Err(link_at(dir));
    }
    mkdirs(dir, Path::new(folder))?;
    let base = dir.join(folder);
    let prefix = if folder == "auto-backups" {
        "save-"
    } else {
        ""
    };
    let mut id = crate::start::stamp();
    while there(&base.join(format!("{prefix}{id}")))
        || there(&base.join(format!("{prefix}{id}.vicity-part")))
    {
        id = next_second(&id);
    }
    let name = format!("{prefix}{id}");
    let to = base.join(&name);
    if s {
        place(saves, &to)?;
    } else {
        mkdir_new(&to)?;
    }
    if st {
        place(storage, &to.join("storage"))?;
    }
    if !note.is_empty() {
        step()?;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to.join(NOTE))?;
        f.write_all(note.as_bytes())?;
        f.sync_all()?;
    }
    // (A link in it is kept as it is, the link itself: nothing is read through it, so it gets no list, and the
    // launcher never deletes it.)
    if link_under(&to)?.is_none() {
        seal(&to)?;
    }
    Ok(Some(name))
}

// ---------- what earlier launchers left ----------

/// What an earlier launcher left in the title's folder: the released one's `saves.vicity-old` and
/// `storage.vicity-old`, and the forms of this one before it was released. Never moved or deleted here.
const LEFTOVERS: [&str; 7] = [
    "saves.vicity-old",
    "storage.vicity-old",
    "saves.vicity-new",
    "storage.vicity-new",
    "saves.vicity-undone",
    "storage.vicity-undone",
    "vicity-swap.json",
];

fn leftovers(t: &Path) -> Vec<PathBuf> {
    LEFTOVERS
        .iter()
        .map(|n| t.join(n))
        .filter(|p| there(p))
        .collect()
}

fn leftover_note(p: &Path) -> String {
    format!(
        "{NOTE_LEFTOVER} ({})",
        p.file_name().unwrap_or_default().to_string_lossy()
    )
}

/// What a copy of the leftover `p` holds, by path in a backup.
fn leftover_files(p: &Path) -> io::Result<Files> {
    let n = p
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if fs::symlink_metadata(p)?.is_dir() {
        let storage = n.starts_with("storage");
        Ok(files_of(p, &[])?
            .into_iter()
            .map(|(k, v)| (if storage { format!("storage/{k}") } else { k }, v))
            .collect())
    } else {
        Ok([(format!("{n}.txt"), sha_of(p)?)].into_iter().collect())
    }
}

/// The backup that holds a copy of the leftover `p` as it is now.
fn kept_copy_of(t: &Path, p: &Path) -> Option<String> {
    let note = leftover_note(p);
    let want = leftover_files(p).ok()?;
    fs::read_dir(t.join("backups"))
        .ok()?
        .flatten()
        .find(|e| {
            fs::read_to_string(e.path().join(NOTE)).is_ok_and(|n| n == note)
                && files_of(&e.path(), &BESIDE).is_ok_and(|f| f == want)
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
}

/// Each leftover copied into a backup of its own (once; never through a link). The leftover itself stays.
fn keep_leftovers(root: &Path, title_id: &str) {
    let t = title_dir(root, title_id);
    for p in leftovers(&t) {
        if kept_copy_of(&t, &p).is_some() || unlinked(root, &p).is_err() {
            continue;
        }
        let made = || -> io::Result<()> {
            mkdirs(root, &Path::new("data").join(title_id).join("backups"))?;
            let dir = t.join("backups");
            let id = free_id(&dir);
            let part = dir.join(format!("{id}.vicity-part"));
            mkdir_new(&part)?;
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if fs::symlink_metadata(&p)?.is_dir() {
                let into = if n.starts_with("storage") {
                    mkdir_new(&part.join("storage"))?;
                    part.join("storage")
                } else {
                    part.clone()
                };
                for rel in files_of(&p, &[])?.into_keys() {
                    let r: PathBuf = rel.split('/').collect();
                    if let Some(parent) = r.parent() {
                        mkdirs(&into, parent)?;
                    }
                    copy_new(&p.join(&r), &into.join(&r))?;
                }
            } else {
                copy_new(&p, &part.join(format!("{n}.txt")))?;
            }
            step()?;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(part.join(NOTE))?;
            f.write_all(leftover_note(&p).as_bytes())?;
            f.sync_all()?;
            drop(f);
            // (A copy of saves says nothing of the storage; one of storage holds all of what was left.)
            let files = files_of(&part, &BESIDE)?;
            let mut m = if n.starts_with("storage") && fs::symlink_metadata(&p)?.is_dir() {
                manifest_of(
                    &files,
                    "backup",
                    vec!["saves".to_owned(), "storage".to_owned()],
                    STORAGE_PRESENT,
                )
            } else {
                manifest_of(&files, "backup", vec!["saves".to_owned()], "")
            };
            let (size, sha256) = sha_of(&part.join(NOTE))?;
            m.kept.push(Entry {
                path: NOTE.to_owned(),
                size,
                sha256,
            });
            write_synced(
                &part.join(MANIFEST),
                &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?,
            )?;
            place(&part, &dir.join(&id))
        };
        let _ = made();
    }
}

/// Refused while an earlier launcher's leftover is there (which saves are whole is not known); a copy of it is
/// kept first.
fn leftovers_block(root: &Path, title_id: &str) -> R<()> {
    let t = title_dir(root, title_id);
    let left = leftovers(&t);
    let Some(p) = left.first() else {
        return Ok(());
    };
    keep_leftovers(root, title_id);
    Err(tr!(
        "saves.leftover",
        folder = p.display(),
        backup = kept_copy_of(&t, p).unwrap_or_else(|| "-".to_owned())
    ))
}

// ---------- restores and imports: worked out from a copy, put in place as a change ----------

/// Where saves come from.
#[derive(Serialize, Deserialize, Clone, Debug)]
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
    /// Its story slots; the profile, other files and the storage stay.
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
    /// "add", "replace", "same", "stays" (there now and not in the source: it stays as it is; nothing is ever
    /// taken away), "none" (in neither), "keep" (left as it is: not part of this mode).
    pub action: String,
    pub files_before: usize,
    pub files_after: usize,
    pub size_before: u64,
    pub size_after: u64,
    /// Files there now that the source does not have: they stay.
    pub stays: usize,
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

/// What a restore or an import would change, read only. `token` names exactly this (the source, its list, the
/// install, the saves now and what goes in): applying it with another is refused.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub token: String,
    pub mode: Mode,
    /// "manifest" (made here, every file as its list says), "damaged" (made here, files differ from its list, or
    /// the list cannot be read), "legacy" (a backup with no list), "found" (save folders found in a zip or folder),
    /// "install" (another install's saves folder as it is).
    pub origin: String,
    /// Files its list names; how many of them are missing or differ; files in it its list does not name.
    pub checked: usize,
    pub differ: usize,
    pub extra: usize,
    /// Every one of those files (its list first when that cannot be trusted): the window shows them all before
    /// the second confirmation.
    pub problems: Vec<String>,
    /// Its list of files cannot be read, or says what its files contradict: nothing in it can be confirmed.
    pub list_bad: bool,
    /// It cannot be confirmed complete ("damaged", "legacy"): applying it needs a second, separate confirmation.
    pub ack: bool,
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
    /// Slots and parts with saves there now that the source does not have (they stay as they are).
    pub stays: usize,
    /// A backup of the saves now is made first (always, when anything changes).
    pub backup: bool,
    /// "no_profile": the saves after it have no profile (the game opens on its first-start screens).
    pub warnings: Vec<String>,
}

/// What an applied plan did: the backup it made of the saves before it (restoring it puts back each save it
/// replaced; what it added stays).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub backup: Option<String>,
    pub changes: usize,
}

/// The most a zip or a folder of saves picked for an import may hold (saves are 0.5 to 2 MB a slot).
const IMPORT_UNPACKED: u64 = 1 << 30;
const IMPORT_ENTRIES: usize = 4096;

/// A source copied out (nothing is read from it again), as saves to put in place.
struct Staged {
    _tmp: TempDir,
    saves: PathBuf,
    /// The game's storage it holds, if any.
    storage: Option<PathBuf>,
    origin: &'static str,
    checked: usize,
    differ: Vec<String>,
    extra: Vec<String>,
    list_bad: bool,
    from: String,
    note: &'static str,
}

/// `SARC0003~...` -> `SARC0003`, `Player~...` -> `Player`.
fn part_of(name: &str) -> Option<&str> {
    (is_slot_dir(name) || is_profile_dir(name)).then(|| name.split('~').next().unwrap_or(name))
}

/// The one folder the engine keeps the title's saves in (`saves\<user>\<title's container>`).
fn standard_container(saves: &Path, title_id: &str) -> PathBuf {
    saves.join(USER).join(format!(
        "00000000-0000-0000-0000-0000{}",
        title_id.to_ascii_lowercase()
    ))
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The version of a save folder the game would read, checked as the engine reads it
/// (`crates/vicity-hle/src/modules/xgamesave.rs` `current`): the highest `v<N>` (named exactly so: the engine opens
/// `v<N>`, and removes the others), its list naming the container this very folder is for, at least one blob and
/// every blob's file there, and a story slot's save there a save of that slot. Unfinished versions (`*.new`) and
/// older ones are left out; anything else in the folder refuses it (it would not be put in place). The version
/// folder and its files.
fn source_version(d: &Path, base: &Path) -> R<(PathBuf, Files)> {
    let folder = name_of(d);
    let part = part_of(&folder).unwrap_or_default();
    let unreadable = || tr!("saves.slot_unreadable", folder = folder);
    let mut top: Option<(u64, PathBuf)> = None;
    for e in fs::read_dir(d).map_err(|e| format!("{}: {e}", shown(d, base)))? {
        let e = e.map_err(|e| e.to_string())?;
        let n = e.file_name().to_string_lossy().into_owned();
        let m = fs::symlink_metadata(e.path()).map_err(|e| e.to_string())?;
        if is_reparse(&m) {
            return Err(tr!("saves.link", path = shown(&e.path(), base)));
        }
        if n.ends_with(".new") {
            continue;
        }
        match version_number(&n) {
            Some(v) if m.is_dir() && format!("v{v}") == n => {
                if top.as_ref().is_none_or(|t| v > t.0) {
                    top = Some((v, e.path()));
                }
            }
            Some(_) if m.is_dir() => {
                return Err(tr!("saves.version_name", folder = folder, name = n));
            }
            _ => return Err(tr!("saves.not_installed", path = shown(&e.path(), base))),
        }
    }
    let (_, v) = top.ok_or_else(unreadable)?;
    let names = fs::read(v.join(ENGINE_MANIFEST))
        .ok()
        .and_then(|b| engine_names(&b))
        .ok_or_else(unreadable)?;
    if engine_folder(&names[0]) != folder {
        return Err(tr!("saves.slot_identity", folder = folder, name = names[0]));
    }
    let blobs = names.len() - 2;
    if blobs == 0 || (0..blobs).any(|i| !v.join(i.to_string()).is_file()) {
        return Err(unreadable());
    }
    if is_slot_name(part) {
        let mut raw = vec![0u8; HEADER];
        let s = fs::File::open(v.join("0"))
            .and_then(|mut f| f.read_exact(&mut raw))
            .ok()
            .and_then(|()| parse(&raw))
            .ok_or_else(unreadable)?;
        if !s.slot.eq_ignore_ascii_case(part) {
            return Err(tr!("saves.slot_other", folder = folder, slot = s.slot));
        }
    }
    let files = files_of(&v, &[]).map_err(|e| e.to_string())?;
    Ok((v, files))
}

/// `p` under `base`, as the window shows it.
fn shown(p: &Path, base: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

/// The save folders in an unpacked zip or a copied folder that was not made here, put where the title keeps them
/// (`saves\<user>\<container>\`), with the storage beside them. Refused unless it is one clear set of saves: every
/// save folder in one folder and holding what the game reads, at most one storage folder, and that one beside them.
/// A save the game deleted (`...~<hash>.gone`) is not one of the saves.
fn found_saves(inp: &Path, title_id: &str, out: &Path) -> R<Option<PathBuf>> {
    let mut dirs = Vec::new();
    container_dirs(inp, 6, &mut dirs);
    if dirs.is_empty() {
        return Err(tr!("saves.no_slots"));
    }
    one_set(&dirs, inp)?;
    let places: BTreeSet<&Path> = dirs.iter().filter_map(|d| d.parent()).collect();
    let container = standard_container(out, title_id);
    for d in &dirs {
        fetch::copy_tree(d, &container.join(name_of(d)), Existing::Replace, &[])
            .map_err(|e| e.to_string())?;
    }
    found_storage(inp, places.into_iter().next().unwrap_or(inp))
}

/// Save folders that are one clear set: each slot or profile once, all in one folder, each holding what the game
/// reads.
fn one_set(dirs: &[PathBuf], inp: &Path) -> R<()> {
    // A slot twice (two copies of the saves in it, or two folders of one slot): which one is meant is not clear.
    let mut seen = std::collections::HashSet::new();
    if let Some(d) = dirs.iter().find(|d| {
        !seen.insert(
            part_of(&name_of(d))
                .unwrap_or_default()
                .to_ascii_lowercase(),
        )
    }) {
        return Err(tr!("saves.twice", name = name_of(d)));
    }
    let places: BTreeSet<&Path> = dirs.iter().filter_map(|d| d.parent()).collect();
    if let [a, b, ..] = places.iter().collect::<Vec<_>>()[..] {
        return Err(tr!(
            "saves.two_places",
            a = shown(a, inp),
            b = shown(b, inp)
        ));
    }
    dirs.iter()
        .try_for_each(|d| source_version(d, inp).map(drop))
}

/// The storage folder that goes with saves found in `place`: none, or exactly one beside them.
fn found_storage(inp: &Path, place: &Path) -> R<Option<PathBuf>> {
    let mut storage = Vec::new();
    find_named(inp, "storage", 6, &mut storage);
    match &storage[..] {
        [] => Ok(None),
        [one] if one.parent().is_some_and(|p| place.starts_with(p)) => Ok(Some(one.clone())),
        [one] => Err(tr!("saves.storage_where", path = shown(one, inp))),
        [a, b, ..] => Err(tr!(
            "saves.storage_twice",
            a = shown(a, inp),
            b = shown(b, inp)
        )),
    }
}

/// A picked folder (or a backup) copied out, at most `max_bytes` in `max_entries` files, reparse points refused,
/// the copies of the saves kept beside them (backups) left out.
fn copy_capped(from: &Path, to: &Path, max_bytes: u64, max_entries: usize) -> R<()> {
    fn go(from: &Path, to: &Path, left: &mut (u64, usize), top: &Path) -> R<()> {
        let too_big = || {
            tr!(
                "saves.folder_too_big",
                path = top.display(),
                mb = IMPORT_UNPACKED >> 20,
                entries = IMPORT_ENTRIES
            )
        };
        fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        let rd = fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
        for e in rd {
            let e = e.map_err(|e| format!("{}: {e}", from.display()))?;
            let m = fs::symlink_metadata(e.path()).map_err(|e| e.to_string())?;
            let name = e.file_name();
            if is_reparse(&m) || !(m.is_dir() || m.is_file()) {
                return Err(tr!("saves.link", path = e.path().display()));
            }
            if m.is_dir() && beside_saves(&name.to_string_lossy()) {
                continue;
            }
            left.1 = left.1.checked_sub(1).ok_or_else(&too_big)?;
            if m.is_dir() {
                go(&e.path(), &to.join(&name), left, top)?;
                continue;
            }
            left.0 = left.0.checked_sub(m.len()).ok_or_else(&too_big)?;
            fs::copy(e.path(), to.join(&name)).map_err(|e| format!("{}: {e}", from.display()))?;
        }
        Ok(())
    }
    if is_link(from) {
        return Err(tr!("saves.link", path = from.display()));
    }
    go(from, to, &mut (max_bytes, max_entries), from)
}

/// A folder made here (a backup, an export) checked against its manifest: how it is laid out, origin, files
/// listed, those missing or different, files not listed.
struct Listed {
    layout: String,
    origin: &'static str,
    checked: usize,
    differ: Vec<String>,
    extra: Vec<String>,
    /// The list cannot be read, or contradicts itself.
    list_bad: bool,
}

/// A list that says what its own files contradict, or that this launcher never writes: a path that is not a plain
/// relative one, or named twice (case aside, as Windows names files), a scope or storage it never says, a backup
/// with storage in it that says there was none, an export with anything outside its `saves`.
fn contradicts(m: &Manifest) -> bool {
    let mut seen = BTreeSet::new();
    for e in m.files.iter().chain(&m.kept) {
        if plain_rel(&e.path).is_none() || !seen.insert(e.path.to_lowercase()) {
            return true;
        }
    }
    let lower: Vec<String> = m.files.iter().map(|e| e.path.to_lowercase()).collect();
    let has = lower.iter().any(|p| p.starts_with("storage/"));
    let scope: Vec<&str> = m.scope.iter().map(String::as_str).collect();
    match m.layout.as_str() {
        "export" => {
            scope != ["saves"]
                || !m.storage.is_empty()
                || lower.iter().any(|p| !p.starts_with("saves/"))
        }
        "backup" => match (&scope[..], m.storage.as_str()) {
            (["saves"], "") => has,
            (["saves", "storage"], STORAGE_PRESENT) => false,
            (["saves", "storage"], STORAGE_ABSENT) => has,
            _ => true,
        },
        _ => true,
    }
}

fn listed(dir: &Path) -> R<Option<Listed>> {
    Ok(match read_manifest(dir) {
        Ok(None) => None,
        Ok(Some(m)) => {
            let (checked, differ, extra) = verify(dir, &m)?;
            let list_bad = contradicts(&m);
            Some(Listed {
                origin: if differ.is_empty() && extra.is_empty() && !list_bad {
                    "manifest"
                } else {
                    "damaged"
                },
                checked,
                differ,
                extra,
                list_bad,
                layout: m.layout,
            })
        }
        // A list that cannot be read: nothing in the folder can be confirmed.
        Err(_) => Some(Listed {
            origin: "damaged",
            checked: 0,
            differ: Vec::new(),
            extra: Vec::new(),
            list_bad: true,
            layout: if dir.join("saves").is_dir() && !dir.join(USER).exists() {
                "export".to_owned()
            } else {
                "backup".to_owned()
            },
        }),
    })
}

/// The saves of a folder in a manifest's layout, copied to `out`, and the storage it holds. An export holds its
/// saves in `saves` and nothing else (anything else would not be put in place, so it refuses it).
fn laid_out(dir: &Path, layout: &str, out: &Path) -> R<Option<PathBuf>> {
    if layout == "export" {
        for e in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !(n.eq_ignore_ascii_case("saves") || n.eq_ignore_ascii_case(MANIFEST)) {
                return Err(tr!("saves.not_installed", path = n));
            }
        }
        fetch::copy_tree(&dir.join("saves"), out, Existing::Replace, &[])
    } else {
        fs::create_dir_all(out).and_then(|()| {
            for e in fs::read_dir(dir)?.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.eq_ignore_ascii_case("storage")
                    || BESIDE.iter().any(|b| b.eq_ignore_ascii_case(&n))
                {
                    continue;
                }
                if e.file_type()?.is_dir() {
                    fetch::copy_tree(&e.path(), &out.join(&n), Existing::Replace, &[])?;
                } else {
                    fs::copy(e.path(), out.join(&n))?;
                }
            }
            Ok(())
        })
    }
    .map_err(|e| e.to_string())?;
    let st = dir.join("storage");
    Ok((layout != "export" && st.is_dir()).then_some(st))
}

fn stage(root: &Path, title_id: &str, src: &Source, local: Option<&Path>) -> R<Staged> {
    let tmp = TempDir::new("stage")?;
    let mut saves = tmp.join("saves");
    let raw = tmp.join("in");
    let mut origin = "found";
    let (mut checked, mut differ, mut extra, mut list_bad) = (0, Vec::new(), Vec::new(), false);
    let mut from = String::new();
    let mut take = |l: Listed, saves: &Path| -> R<Option<PathBuf>> {
        (origin, checked, differ, extra, list_bad) =
            (l.origin, l.checked, l.differ, l.extra, l.list_bad);
        laid_out(&raw, &l.layout, saves)
    };
    let (storage, note) = match src {
        Source::Backup { kind, id } => {
            let dir = backup_dir(root, title_id, kind, id)?;
            // Copied out first (nothing is read from it again); a link in it refuses it.
            copy_capped(&dir, &raw, u64::MAX, usize::MAX)
                .map_err(|e| tr!("saves.backup_unreadable", error = e))?;
            let storage = match listed(&raw)? {
                Some(l) => take(l, &saves)?,
                None => {
                    origin = "legacy";
                    laid_out(&raw, "backup", &saves)
                        .map_err(|e| tr!("saves.backup_unreadable", error = e))?
                }
            };
            (storage, NOTE_RESTORE)
        }
        Source::Path { path } => {
            let path = Path::new(path);
            if path.is_dir() {
                copy_capped(path, &raw, IMPORT_UNPACKED, IMPORT_ENTRIES)?;
            } else {
                fetch::unzip_capped(path, &raw, IMPORT_UNPACKED, IMPORT_ENTRIES)?;
            }
            let storage = match listed(&raw)? {
                Some(l) => {
                    // Its list says only that its files are as listed, not that they are one clear set of saves.
                    let st = take(l, &saves)?;
                    let mut dirs = Vec::new();
                    container_dirs(&saves, 6, &mut dirs);
                    if dirs.is_empty() {
                        return Err(tr!("saves.no_slots"));
                    }
                    one_set(&dirs, &saves)?;
                    st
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
            // Its saves half changed (that launcher closed in a change): not taken until that one finishes it.
            let whole = || {
                if incomplete(&data) || !leftovers(&data).is_empty() {
                    Err(tr!("saves.other_interrupted", from = o.from))
                } else {
                    Ok(())
                }
            };
            whole()?;
            for n in ["saves", "storage"] {
                if let Ok(Some(p)) | Err(p) = link_under(&data.join(n)).map_err(|_| data.join(n)) {
                    return Err(tr!("saves.linked", path = p.display()));
                }
            }
            saves = raw.join("saves");
            copy_capped(&data.join("saves"), &saves, IMPORT_UNPACKED, IMPORT_ENTRIES)?;
            if o.storage {
                copy_capped(
                    &data.join("storage"),
                    &raw.join("storage"),
                    IMPORT_UNPACKED,
                    IMPORT_ENTRIES,
                )?;
            }
            whole()?;
            let mut dirs = Vec::new();
            container_dirs(&saves, 6, &mut dirs);
            if dirs.is_empty() {
                return Err(tr!("saves.no_slots"));
            }
            one_set(&dirs, &saves)?;
            let storage = o.storage.then(|| raw.join("storage"));
            (storage, NOTE_IMPORT)
        }
    };
    fs::create_dir_all(&saves).map_err(|e| e.to_string())?;
    // (Nothing is left out unsaid: a name a backup keeps beside the saves refuses it.)
    if let Some(n) = reserved_in(&saves) {
        return Err(tr!("saves.reserved_name", name = n));
    }
    Ok(Staged {
        _tmp: tmp,
        saves,
        storage,
        origin,
        checked,
        differ,
        extra,
        list_bad,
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
        if let Some(p) = part_of(&name_of(&d)) {
            out.entry(p.to_owned()).or_default().push(d);
        }
    }
    out
}

/// The save folders directly in the title's own container (where the engine reads them), by folder name.
fn read_here(std: &Path) -> BTreeMap<String, PathBuf> {
    let Ok(rd) = fs::read_dir(std) else {
        return BTreeMap::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            part_of(&n).is_some().then(|| (n, e.path()))
        })
        .collect()
}

/// The files of a saves folder outside the save folders in `conts` (folder names in `std`).
fn other_files(saves: &Path, std: &Path, conts: &BTreeMap<String, PathBuf>) -> R<Files> {
    let base = rel_of(saves, std);
    Ok(files_of(saves, &[])
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(k, _)| !conts.keys().any(|c| k.starts_with(&format!("{base}/{c}/"))))
        .collect())
}

fn sum(f: &Files) -> (usize, u64) {
    (f.len(), f.values().map(|v| v.0).sum())
}

/// A part of loose files: what is there, and what the source would put there (None: not part of this mode). Its
/// row and the files that change.
fn files_part(name: &str, before: &Files, src: Option<&Files>) -> (Part, Vec<String>) {
    let (files_before, size_before) = sum(before);
    let Some(src) = src else {
        let p = Part {
            name: name.to_owned(),
            action: if before.is_empty() { "none" } else { "keep" }.to_owned(),
            files_before,
            files_after: files_before,
            size_before,
            size_after: size_before,
            stays: 0,
        };
        return (p, Vec::new());
    };
    let changed: Vec<String> = src
        .iter()
        .filter(|(k, v)| before.get(*k) != Some(v))
        .map(|(k, _)| k.clone())
        .collect();
    let stays = before.keys().filter(|k| !src.contains_key(*k)).count();
    let mut after = before.clone();
    after.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
    let (files_after, size_after) = sum(&after);
    let action = if !changed.is_empty() {
        if before.is_empty() { "add" } else { "replace" }
    } else if stays > 0 {
        "stays"
    } else if before.is_empty() {
        "none"
    } else {
        "same"
    };
    let p = Part {
        name: name.to_owned(),
        action: action.to_owned(),
        files_before,
        files_after,
        size_before,
        size_after,
        stays,
    };
    (p, changed)
}

const PROFILES: [&str; 2] = ["Player", "SettingsProfileSettings"];

/// `SARC` and 4 digits.
fn is_slot_name(s: &str) -> bool {
    s.len() == 8 && s.starts_with("SARC") && s[4..].bytes().all(|b| b.is_ascii_digit())
}

/// A source staged and worked out into what goes in, with the plan that says so.
struct Prepared {
    plan: Plan,
    wants: Vec<Want>,
    note: &'static str,
    _staged: Staged,
}

/// One save folder before and after: "add", "replace", "same", "stays" (not in the source), "keep" (not in this
/// mode), and its files after.
struct ContRow {
    action: &'static str,
    before: Option<Files>,
    after: Option<Files>,
    live: Option<PathBuf>,
    theirs: Option<PathBuf>,
}

fn prepare(
    root: &Path,
    title_id: &str,
    src: &Source,
    mode: Mode,
    slot: Option<&str>,
    local: Option<&Path>,
) -> R<Prepared> {
    let t = title_dir(root, title_id);
    if incomplete(&t) {
        return Err(tr!("saves.interrupted"));
    }
    // Saves kept through a link (a junction to another drive, a cloud folder): never changed here.
    title_unlinked(root, title_id)?;
    let staged = stage(root, title_id, src, local)?;
    let theirs_all = containers(&staged.saves);
    // A preset has the story's slots only: its own profile is taken when it has one, else the player's stays.
    let mode = match src {
        Source::Preset { .. } if PROFILES.iter().any(|p| theirs_all.contains_key(*p)) => Mode::Full,
        Source::Preset { .. } => Mode::Story,
        _ => mode,
    };
    let backup_src = matches!(src, Source::Backup { .. });
    let cur = t.join("saves");
    let std_src = standard_container(&staged.saves, title_id);
    let std_live = standard_container(&cur, title_id);
    // Only the saves where the engine reads them are put in place: a source with a save anywhere else would leave
    // it out unsaid. (A backup made here holds what was there: its other folders are files like any other.)
    if !backup_src
        && let Some(d) = theirs_all
            .values()
            .flatten()
            .find(|d| d.parent() != Some(std_src.as_path()))
    {
        return Err(tr!("saves.not_read_there", path = shown(d, &staged.saves)));
    }
    let theirs = read_here(&std_src);
    let mine = read_here(&std_live);
    let in_scope = |f: &str| match mode {
        Mode::Full => true,
        Mode::Story => part_of(f).is_some_and(is_slot_name),
        Mode::Slot => part_of(f) == slot,
    };
    match mode {
        Mode::Full if theirs.is_empty() && !backup_src => return Err(tr!("saves.no_slots")),
        Mode::Story if !theirs.keys().any(|f| in_scope(f)) => return Err(tr!("saves.no_slots")),
        Mode::Slot => {
            let name = slot
                .filter(|s| is_slot_name(s))
                .ok_or_else(|| tr!("saves.slot_pick"))?;
            match theirs.keys().filter(|f| in_scope(f)).count() {
                0 => return Err(tr!("saves.slot_missing", slot = name)),
                1 => {}
                _ => return Err(tr!("saves.slot_twice", slot = name)),
            }
        }
        _ => {}
    }
    let mut wants = Vec::new();
    let mut rows: BTreeMap<String, ContRow> = BTreeMap::new();
    let live_version = |d: &Path| -> R<Option<Files>> {
        match top_version(d).map_err(|e| e.to_string())? {
            (_, Some(v)) => Ok(Some(files_of(&d.join(v), &[]).map_err(|e| e.to_string())?)),
            _ => Ok(None),
        }
    };
    for (f, d) in &theirs {
        if !in_scope(f) {
            continue;
        }
        let (ver, files) = source_version(d, &staged.saves)?;
        let live = mine.get(f);
        let before = live.map(|l| live_version(l)).transpose()?.flatten();
        let action = match &before {
            None => "add",
            Some(b) if *b == files => "same",
            Some(_) => "replace",
        };
        if action != "same" {
            wants.push(Want::Version {
                container: std_live.join(f),
                from: ver,
                files: files.clone(),
            });
        }
        rows.insert(
            f.clone(),
            ContRow {
                action,
                before,
                after: Some(files),
                live: live.cloned(),
                theirs: Some(d.clone()),
            },
        );
    }
    for (f, l) in &mine {
        if rows.contains_key(f) {
            continue;
        }
        let before = live_version(l)?;
        rows.insert(
            f.clone(),
            ContRow {
                action: if in_scope(f) { "stays" } else { "keep" },
                after: before.clone(),
                before,
                live: Some(l.clone()),
                theirs: None,
            },
        );
    }
    let full = mode == Mode::Full;
    // Loose files beside the save folders, and the storage: file by file.
    let mine_other = other_files(&cur, &std_live, &mine)?;
    let theirs_other = other_files(&staged.saves, &std_src, &theirs)?;
    let (other, other_changed) = files_part("other", &mine_other, full.then_some(&theirs_other));
    for rel in other_changed {
        let (size, sha) = theirs_other[&rel].clone();
        wants.push(Want::File {
            target: cur.join(plain_rel(&rel).ok_or_else(|| tr!("saves.journal_format"))?),
            from: staged.saves.join(plain_rel(&rel).unwrap_or_default()),
            size,
            sha,
        });
    }
    let mine_st = files_of(&t.join("storage"), &[]).map_err(|e| e.to_string())?;
    let theirs_st = match (&staged.storage, full) {
        (Some(s), true) => Some(files_of(s, &[]).map_err(|e| e.to_string())?),
        _ => None,
    };
    let (storage_part, st_changed) = files_part("storage", &mine_st, theirs_st.as_ref());
    if let (Some(s), Some(ts)) = (&staged.storage, &theirs_st) {
        for rel in st_changed {
            let (size, sha) = ts[&rel].clone();
            let r = plain_rel(&rel).ok_or_else(|| tr!("saves.journal_format"))?;
            wants.push(Want::File {
                target: t.join("storage").join(&r),
                from: s.join(&r),
                size,
                sha,
            });
        }
    }
    let changing = |a: &str| matches!(a, "add" | "replace");
    let mut slots = Vec::new();
    let mut profiles = Vec::new();
    for p in PROFILES {
        let found = rows.iter().find(|(f, _)| part_of(f) == Some(p));
        let (before, after, action) = match found {
            Some((_, r)) => (
                r.before.clone().unwrap_or_default(),
                r.after.clone().unwrap_or_default(),
                r.action,
            ),
            None => (Files::new(), Files::new(), "none"),
        };
        let ((files_before, size_before), (files_after, size_after)) = (sum(&before), sum(&after));
        profiles.push(Part {
            name: p.to_owned(),
            action: action.to_owned(),
            files_before,
            files_after,
            size_before,
            size_after,
            stays: if action == "stays" { files_before } else { 0 },
        });
    }
    for (f, r) in &rows {
        let Some(part) = part_of(f).filter(|p| is_slot_name(p)) else {
            continue;
        };
        let before = r.live.as_deref().and_then(read_slot);
        let after = match (r.action, &r.theirs) {
            ("add" | "replace" | "same", Some(d)) => read_slot(d),
            _ => before.clone(),
        };
        slots.push(SlotChange {
            slot: part.to_owned(),
            action: r.action.to_owned(),
            before,
            after,
            size_before: r.before.as_ref().map_or(0, |b| sum(b).1),
            size_after: r.after.as_ref().map_or(0, |a| sum(a).1),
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
    let changes = slots.iter().filter(|s| changing(&s.action)).count()
        + profiles.iter().filter(|p| changing(&p.action)).count()
        + usize::from(changing(&other.action))
        + usize::from(changing(&storage_part.action));
    let stays = slots.iter().filter(|s| s.action == "stays").count()
        + profiles.iter().filter(|p| p.action == "stays").count()
        + usize::from(other.stays > 0)
        + usize::from(storage_part.stays > 0);
    let mut warnings = Vec::new();
    if !profiles
        .iter()
        .any(|p| p.name == "Player" && p.files_after > 0)
    {
        warnings.push("no_profile".to_owned());
    }
    // The token: the source and what its list says, the install, everything there now, and what goes in.
    let token: String = {
        // (Not resolved on disk: a fresh install's folder is made by the change itself.)
        let place = std::path::absolute(root)
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string();
        let goes_in: Vec<(String, Files)> = wants
            .iter()
            .map(|w| match w {
                Want::Version {
                    container, files, ..
                } => (rel_of(&t, container), files.clone()),
                Want::File {
                    target, size, sha, ..
                } => (
                    rel_of(&t, target),
                    [(String::new(), (*size, sha.clone()))]
                        .into_iter()
                        .collect(),
                ),
            })
            .collect();
        let body = serde_json::to_vec(&(
            (&mode, slot, src, place, title_id),
            (
                staged.origin,
                staged.checked,
                &staged.differ,
                &staged.extra,
                staged.list_bad,
            ),
            goes_in,
            live_files(&t).map_err(|e| e.to_string())?,
        ))
        .unwrap_or_default();
        let mut h = Sha256::new();
        h.update(&body);
        hex(h)
    };
    let problems = staged
        .list_bad
        .then(|| MANIFEST.to_owned())
        .into_iter()
        .chain(staged.differ.iter().cloned())
        .chain(staged.extra.iter().cloned())
        .collect();
    blocked(&t, &wants)?;
    let plan = Plan {
        token,
        mode,
        origin: staged.origin.to_owned(),
        checked: staged.checked,
        differ: staged.differ.len(),
        extra: staged.extra.len(),
        problems,
        list_bad: staged.list_bad,
        ack: matches!(staged.origin, "damaged" | "legacy"),
        from: staged.from.clone(),
        slots,
        profiles,
        other,
        storage: storage_part,
        choices: slots_in(&staged.saves),
        changes,
        stays,
        backup: changes > 0,
        warnings,
    };
    Ok(Prepared {
        plan,
        wants,
        note: staged.note,
        _staged: staged,
    })
}

/// A plan in lines, in the launcher's language (the classic launcher's question before it is applied).
pub fn summary(p: &Plan) -> Vec<String> {
    let act = |a: &str| match a {
        "add" => tr!("saves.cli.add"),
        "replace" => tr!("saves.cli.replace"),
        "same" => tr!("saves.cli.same"),
        "stays" => tr!("saves.cli.stays"),
        "keep" => tr!("saves.cli.keep"),
        _ => tr!("saves.cli.none"),
    };
    let name = |n: &str| match n {
        "Player" => tr!("saves.cli.part_player"),
        "SettingsProfileSettings" => tr!("saves.cli.part_settings"),
        "storage" => tr!("saves.cli.part_storage"),
        _ => tr!("saves.cli.part_other"),
    };
    let mut out = Vec::new();
    for s in &p.slots {
        let title = s
            .after
            .as_ref()
            .or(s.before.as_ref())
            .map(|x| x.title.clone())
            .unwrap_or_default();
        out.push(tr!(
            "saves.cli.slot",
            slot = s.slot,
            title = title,
            action = act(&s.action)
        ));
    }
    for part in p.profiles.iter().chain([&p.other, &p.storage]) {
        if part.action != "none" {
            out.push(tr!(
                "saves.cli.part",
                part = name(&part.name),
                action = act(&part.action)
            ));
        }
    }
    if p.ack {
        out.push(trn!("saves.cli.damaged", p.problems.len()));
        out.extend(p.problems.iter().take(20).cloned());
    }
    out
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

/// Applies the plan `token` names, under the [`lock`] for all of it: a change cut short finished first, the plan
/// worked out again and refused when anything changed since the preview, or when it cannot be confirmed complete
/// and `ack` (the second confirmation) is not given. `busy` says why the saves may not be changed now (the game, a
/// benchmark); it is asked again right before the switch. The saves there now are backed up (copied) first.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    root: &Path,
    title_id: &str,
    src: &Source,
    mode: Mode,
    slot: Option<&str>,
    token: &str,
    ack: bool,
    local: Option<&Path>,
    busy: &dyn Fn() -> R<()>,
) -> R<Applied> {
    let lock = lock(root, title_id)?;
    finish_changes(root, title_id)?;
    busy()?;
    let p = prepare(root, title_id, src, mode, slot, local)?;
    if p.plan.token != token {
        return Err(tr!("saves.plan_stale"));
    }
    if p.plan.ack && !ack {
        return Err(tr!("saves.ack_needed"));
    }
    if p.plan.changes == 0 {
        return Ok(Applied {
            backup: None,
            changes: 0,
        });
    }
    let id = change(&lock, root, title_id, &p.wants, p.note, busy)?;
    Ok(Applied {
        backup: Some(id),
        changes: p.plan.changes,
    })
}

/// Play's bundled save (the first `*.zip` in the install's `saves`), put in place when the saves hold no story
/// slot: only added (a file there stays as it is), as a change with its backup. Under the `lock` Play holds. One
/// that cannot be unpacked safely is not used (the game starts as it would without it). The backup's id, when it
/// was put in place.
pub(crate) fn bundled_for_play(lock: &Lock, root: &Path, title_id: &str) -> R<Option<String>> {
    let t = title_dir(root, title_id);
    // The saves or the storage linked to another place: left as they are.
    if linked(root, title_id).is_some() {
        return Ok(None);
    }
    let cur = t.join("saves");
    // (A story slot or a player profile there: the game has been played; nothing is added.)
    let played = |k: &str| is_slot_name(k) || k == "Player";
    if containers(&cur).keys().any(|k| played(k)) {
        return Ok(None);
    }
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
    let tmp = TempDir::new("save")?;
    let x = tmp.join("x");
    if fetch::unzip_capped(zip, &x, fetch::SAVE_UNPACKED, fetch::SAVE_ENTRIES).is_err() {
        return Ok(None);
    }
    let mut dirs = Vec::new();
    container_dirs(&x, 6, &mut dirs);
    let std_live = standard_container(&cur, title_id);
    let mut wants = Vec::new();
    let mut add = |from_dir: &Path, to_dir: &Path| -> R<()> {
        for (rel, (size, sha)) in files_of(from_dir, &[]).map_err(|e| e.to_string())? {
            let r = plain_rel(&rel).ok_or_else(|| tr!("saves.journal_format"))?;
            if !there(&to_dir.join(&r)) {
                wants.push(Want::File {
                    target: to_dir.join(&r),
                    from: from_dir.join(&r),
                    size,
                    sha,
                });
            }
        }
        Ok(())
    };
    let slot_dirs: Vec<&PathBuf> = dirs
        .iter()
        .filter(|d| part_of(&name_of(d)).is_some_and(played))
        .collect();
    if slot_dirs.is_empty() {
        return Ok(None);
    }
    for d in slot_dirs {
        add(d, &std_live.join(name_of(d)))?;
    }
    let mut st = Vec::new();
    find_named(&x, "storage", 6, &mut st);
    if let Some(s) = st.first() {
        add(s, &t.join("storage"))?;
    }
    if wants.is_empty() {
        return Ok(None);
    }
    change(lock, root, title_id, &wants, NOTE_BUNDLED, &|| Ok(())).map(Some)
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
    /// It has the game's storage, too.
    pub storage: bool,
}

/// The data folder of this title in the install `picked` names (its folder, or a file in it such as its
/// `bin\vicity-engine.exe`): `<folder>\data\<id>` or the one above it; else `%LOCALAPPDATA%\vicity\data\<id>`
/// (`local`, or its name before the rename to ViCity). One with saves that is not this install's own. Two that
/// both qualify (the folder and the one above it): which one is meant is not clear, and none is taken.
fn other_data(
    root: &Path,
    title_id: &str,
    picked: &Path,
    local: Option<&Path>,
) -> R<Option<PathBuf>> {
    let Some(base) = (if picked.is_file() {
        picked.parent()
    } else {
        Some(picked)
    }) else {
        return Ok(None);
    };
    let mine = fs::canonicalize(title_dir(root, title_id)).ok();
    let ok = |c: &PathBuf| {
        (c.join("saves").is_dir() || incomplete(c) || !leftovers(c).is_empty())
            && fs::canonicalize(c).is_ok_and(|c| mine.as_ref() != Some(&c))
    };
    let pick = |cands: Vec<PathBuf>| -> R<Option<PathBuf>> {
        let mut found: Vec<PathBuf> = Vec::new();
        for c in cands.into_iter().filter(|c| ok(c)) {
            let canon = fs::canonicalize(&c).ok();
            if !found.iter().any(|f| fs::canonicalize(f).ok() == canon) {
                found.push(c);
            }
        }
        match &found[..] {
            [] => Ok(None),
            [one] => Ok(Some(one.clone())),
            [a, b, ..] => Err(tr!(
                "saves.other_ambiguous",
                a = a.display(),
                b = b.display()
            )),
        }
    };
    let mut near = vec![base.join("data").join(title_id)];
    if let Some(up) = base.parent() {
        near.push(up.join("data").join(title_id));
    }
    if let Some(found) = pick(near)? {
        return Ok(Some(found));
    }
    match local {
        Some(l) => pick(vec![
            l.join("vicity").join("data").join(title_id),
            l.join("jaxe").join("data").join(title_id),
        ]),
        None => Ok(None),
    }
}

pub fn local_appdata() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

/// What another install holds (for the question before its saves are taken).
pub fn other_install(root: &Path, title_id: &str, picked: &Path) -> R<Other> {
    other_in(root, title_id, picked, local_appdata().as_deref())
}

fn other_in(root: &Path, title_id: &str, picked: &Path, local: Option<&Path>) -> R<Other> {
    let from = other_data(root, title_id, picked, local)?.ok_or_else(|| tr!("saves.other_none"))?;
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

/// Every save in one zip on the desktop (`saves\...` as the title keeps them, with the manifest that lists them),
/// which the import here and the classic launcher's take. Its path.
pub fn export(root: &Path, title_id: &str) -> R<PathBuf> {
    let dest =
        crate::reports::desktop().join(format!("ViCity-saves-{}.zip", crate::start::stamp()));
    export_to(root, title_id, &dest)?;
    Ok(dest)
}

/// The export, written beside `dest` and renamed to it when whole: the saves read, written, then read again; when
/// the game wrote meanwhile, done again (three times at most), so that the zip holds every save as it is.
fn export_to(root: &Path, title_id: &str, dest: &Path) -> R<()> {
    let t = title_dir(root, title_id);
    if incomplete(&t) {
        return Err(tr!("saves.interrupted"));
    }
    // (A save kept through a link would be left out, or read from another place: no export.)
    title_unlinked(root, title_id)?;
    let saves = t.join("saves");
    let part = dest.with_extension("zip.part");
    for _ in 0..3 {
        let before =
            files_of(&saves, &[]).map_err(|e| tr!("saves.export_unreadable", error = e))?;
        if before.is_empty() {
            return Err(tr!("saves.nothing_to_export"));
        }
        let write = || -> R<bool> {
            let f = fs::File::create(&part).map_err(|e| format!("{}: {e}", dest.display()))?;
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let mut listed = Files::new();
            for (rel, want) in &before {
                let p = saves.join(plain_rel(rel).unwrap_or_default());
                let bytes = fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                let got = (bytes.len() as u64, hex(Sha256::new_with_prefix(&bytes)));
                if &got != want {
                    return Ok(false);
                }
                let name = format!("saves/{rel}");
                listed.insert(name.clone(), got);
                z.start_file(name, opts).map_err(|e| e.to_string())?;
                z.write_all(&bytes).map_err(|e| e.to_string())?;
            }
            if files_of(&saves, &[]).map_err(|e| e.to_string())? != before {
                return Ok(false);
            }
            let m = manifest_of(&listed, "export", vec!["saves".to_owned()], "");
            z.start_file(MANIFEST, opts).map_err(|e| e.to_string())?;
            z.write_all(&serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            z.finish().map(drop).map_err(|e| e.to_string())?;
            fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))?;
            Ok(true)
        };
        let r = write();
        if !matches!(r, Ok(true)) {
            // (The unfinished zip on the desktop, the launcher's own; never a save.)
            let _ = fs::remove_file(&part);
        }
        if r? {
            return Ok(());
        }
    }
    Err(tr!("saves.changed_meanwhile"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const TID: &str = "7952987A";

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

    /// The engine's list of a container version: its name, no display name, then each blob's name.
    fn eman_n(name: &str, blobs: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for s in [name, ""].iter().chain(blobs) {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    fn std_dir(saves: &Path) -> PathBuf {
        standard_container(saves, TID)
    }

    /// Version `v` of the container `name` where the engine reads it, with one blob.
    fn put(saves: &Path, name: &str, v: u64, raw: &[u8]) {
        let d = std_dir(saves)
            .join(engine_folder(name))
            .join(format!("v{v}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("0"), raw).unwrap();
        fs::write(d.join(ENGINE_MANIFEST), eman_n(name, &["data"])).unwrap();
    }

    fn slot_save(slot: &str, tag: &str) -> Vec<u8> {
        let n: u32 = slot[4..].parse().unwrap();
        header(
            slot,
            n,
            &format!("{tag} {slot}"),
            n as f32,
            100 + u64::from(n),
        )
    }

    /// Three story slots and both profile families, each with its own sentinel.
    fn fixture(saves: &Path, tag: &str) {
        put(saves, "SARC0015", 1, &slot_save("SARC0015", tag));
        put(saves, "SARC0001", 1, &slot_save("SARC0001", tag));
        put(saves, "SARC0002", 2, &slot_save("SARC0002", tag));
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

    fn saves_of(root: &Path) -> PathBuf {
        title(root).join("saves")
    }

    /// The blob 0 of the newest version of a save where the engine reads it.
    fn newest(root: &Path, name: &str) -> Vec<u8> {
        let c = std_dir(&saves_of(root)).join(engine_folder(name));
        let (_, v) = top_version(&c).unwrap();
        fs::read(c.join(v.unwrap()).join("0")).unwrap()
    }

    /// What the engine and the game see: each save's newest version, the loose files, the storage.
    fn view(root: &Path) -> BTreeMap<String, Files> {
        let cur = saves_of(root);
        let std = std_dir(&cur);
        let here = read_here(&std);
        let mut out = BTreeMap::new();
        for (f, d) in &here {
            if let (_, Some(v)) = top_version(d).unwrap() {
                out.insert(f.clone(), files_of(&d.join(v), &[]).unwrap());
            }
        }
        out.insert("other".into(), other_files(&cur, &std, &here).unwrap());
        out.insert(
            "storage".into(),
            files_of(&title(root).join("storage"), &[]).unwrap(),
        );
        out
    }

    /// The SHA-256 of every file under `dir` (no link followed).
    fn hashes(dir: &Path) -> BTreeSet<String> {
        fn go(d: &Path, out: &mut BTreeSet<String>) {
            let Ok(rd) = fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let m = fs::symlink_metadata(e.path()).unwrap();
                if is_reparse(&m) {
                    continue;
                }
                if m.is_dir() {
                    go(&e.path(), out);
                } else if let Ok((_, h)) = sha_of(&e.path()) {
                    out.insert(h);
                }
            }
        }
        let mut out = BTreeSet::new();
        go(dir, &mut out);
        out
    }

    /// What each hash a test waits for was (for the message when one is lost).
    static NAMES: std::sync::Mutex<BTreeMap<String, String>> =
        std::sync::Mutex::new(BTreeMap::new());

    fn named(h: &str, what: impl Into<String>) {
        NAMES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(h.to_owned())
            .or_insert_with(|| what.into());
    }

    /// Every file of the saves and storage now: each must stay somewhere under the title's folder.
    fn originals(root: &Path) -> BTreeSet<String> {
        live_files(&title(root))
            .unwrap()
            .into_iter()
            .map(|(k, v)| {
                named(&v.1, format!("{k} (in the saves)"));
                v.1
            })
            .collect()
    }

    fn kept_all(root: &Path, want: &BTreeSet<String>) {
        let have = hashes(&title(root));
        let lost: Vec<&String> = want.iter().filter(|h| !have.contains(*h)).collect();
        let what: Vec<String> = {
            let names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            lost.iter()
                .map(|h| names.get(*h).cloned().unwrap_or_default())
                .collect()
        };
        assert!(lost.is_empty(), "lost {} file(s): {what:?}", lost.len());
    }

    fn sha_bytes(b: &[u8]) -> String {
        hex(Sha256::new_with_prefix(b))
    }

    fn path_src(p: &Path) -> Source {
        Source::Path {
            path: p.display().to_string(),
        }
    }

    fn backup_src(id: &str) -> Source {
        Source::Backup {
            kind: "own".into(),
            id: id.into(),
        }
    }

    fn apply_t(
        root: &Path,
        src: &Source,
        mode: Mode,
        slot: Option<&str>,
        token: &str,
        ack: bool,
    ) -> R<Applied> {
        apply(root, TID, src, mode, slot, token, ack, None, &|| Ok(()))
    }

    fn run(root: &Path, src: &Source, mode: Mode, slot: Option<&str>) -> R<(Plan, Applied)> {
        let p = plan(root, TID, src, mode, slot, None)?;
        let a = apply_t(root, src, mode, slot, &p.token, false)?;
        Ok((p, a))
    }

    fn act<'a>(p: &'a Plan, slot: &str) -> &'a str {
        &p.slots.iter().find(|s| s.slot == slot).unwrap().action
    }

    fn zip_entries(to: &Path, entries: &[(&str, &[u8])]) {
        let f = fs::File::create(to).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (n, b) in entries {
            z.start_file(*n, o).unwrap();
            z.write_all(b).unwrap();
        }
        z.finish().unwrap();
    }

    /// A zip of every file under `dir`, `prefix/`-named.
    fn zip_dir(dir: &Path, prefix: &str, to: &Path) {
        let files = files_of(dir, &[]).unwrap();
        let bytes: Vec<(String, Vec<u8>)> = files
            .keys()
            .map(|k| {
                (
                    format!("{prefix}{k}"),
                    fs::read(dir.join(plain_rel(k).unwrap())).unwrap(),
                )
            })
            .collect();
        let refs: Vec<(&str, &[u8])> = bytes
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        zip_entries(to, &refs);
    }

    fn cut(at: Option<usize>, crash: bool) {
        CUT.with(|c| c.set((0, at, crash, false)));
    }

    fn taken() -> usize {
        CUT.with(|c| c.get().0)
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "mklink /J {}", link.display());
    }

    /// An install with my saves (tag "A"), a loose file beside them and the storage.
    fn mine(root: &Path) {
        let s = saves_of(root);
        fixture(&s, "A");
        fs::write(s.join("notes.bin"), b"my notes").unwrap();
        fs::create_dir_all(title(root).join("storage")).unwrap();
        fs::write(title(root).join("storage/s.bin"), b"my storage").unwrap();
    }

    /// A zip of another set of saves (tag "B") with storage, as another PC's install holds them.
    fn theirs(dir: &Path, zip: &Path) {
        let s = dir.join("saves");
        fixture(&s, "B");
        fs::create_dir_all(dir.join("storage")).unwrap();
        fs::write(dir.join("storage/s.bin"), b"their storage").unwrap();
        zip_dir(dir, "pack/", zip);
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

    /// An export taken in on a fresh install gives every save, loose file included, as the engine reads it.
    #[test]
    fn r4_an_export_gives_every_file_on_a_fresh_install() {
        let t = TempDir::new("r4-export").unwrap();
        let (a, b) = (t.join("a"), t.join("b"));
        mine(&a);
        fs::write(std_dir(&saves_of(&a)).join("extra.dat"), b"x").unwrap();
        let zip = t.join("e.zip");
        export_to(&a, TID, &zip).unwrap();
        let (p, applied) = run(&b, &path_src(&zip), Mode::Full, None).unwrap();
        assert_eq!(p.origin, "manifest");
        assert!(applied.backup.is_some());
        let (va, vb) = (view(&a), view(&b));
        for k in va.keys().filter(|k| *k != "storage") {
            assert_eq!(va[k], vb[k], "{k}");
        }
        // (An export holds the saves only: the storage stays as it is.)
        assert!(vb["storage"].is_empty());
    }

    /// A list naming a file outside `saves` (that would not be put in place) is not trusted, and the zip refused.
    #[test]
    fn r4_an_export_with_a_file_outside_its_saves_is_refused() {
        let t = TempDir::new("r4-export-extra").unwrap();
        let (a, b) = (t.join("a"), t.join("b"));
        mine(&a);
        let zip = t.join("e.zip");
        export_to(&a, TID, &zip).unwrap();
        let x = t.join("x");
        fetch::unzip_capped(&zip, &x, 1 << 30, 4096).unwrap();
        fs::write(x.join("ignored.bin"), b"left out").unwrap();
        let mut m = read_manifest(&x).unwrap().unwrap();
        m.files.push(Entry {
            path: "ignored.bin".into(),
            size: 8,
            sha256: sha_bytes(b"left out"),
        });
        fs::write(x.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(contradicts(&m));
        let zip2 = t.join("e2.zip");
        zip_dir(&x, "", &zip2);
        let e = plan(&b, TID, &path_src(&zip2), Mode::Full, None, None).unwrap_err();
        assert!(e.contains("ignored.bin"), "{e}");
    }

    #[test]
    fn r4_story_takes_the_slots_in_it_and_every_other_save_stays() {
        let t = TempDir::new("r4-story").unwrap();
        let root = t.join("root");
        mine(&root);
        let before = originals(&root);
        let src = t.join("src");
        put(
            &src.join("saves"),
            "SARC0001",
            4,
            &slot_save("SARC0001", "B"),
        );
        let zip = t.join("b.zip");
        zip_dir(&src, "pack/", &zip);
        let (p, a) = run(&root, &path_src(&zip), Mode::Story, None).unwrap();
        assert_eq!(act(&p, "SARC0001"), "replace");
        assert_eq!(act(&p, "SARC0002"), "stays");
        assert_eq!(act(&p, "SARC0015"), "stays");
        assert_eq!(p.stays, 2);
        assert!(p.profiles.iter().all(|x| x.action == "keep"));
        assert_eq!(p.other.action, "keep");
        assert_eq!(p.storage.action, "keep");
        assert_eq!(a.changes, 1);
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "B"));
        assert_eq!(newest(&root, "SARC0002"), slot_save("SARC0002", "A"));
        assert_eq!(newest(&root, "Player"), b"player A");
        assert_eq!(
            fs::read(title(&root).join("storage/s.bin")).unwrap(),
            b"my storage"
        );
        kept_all(&root, &before);
    }

    /// A restore or an import moves and deletes nothing: every file there before is still there (or kept in the
    /// change's backup), and restoring that backup gives each save back.
    #[test]
    fn r4_nothing_is_moved_or_deleted_and_undo_gives_each_save_back() {
        let t = TempDir::new("r4-undo").unwrap();
        let root = t.join("root");
        mine(&root);
        let mine_view = view(&root);
        let before = originals(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let (p, a) = run(&root, &path_src(&zip), Mode::Full, None).unwrap();
        assert_eq!(p.storage.action, "replace");
        assert_eq!(p.other.action, "stays");
        assert_eq!(newest(&root, "SARC0002"), slot_save("SARC0002", "B"));
        assert_eq!(
            fs::read(title(&root).join("storage/s.bin")).unwrap(),
            b"their storage"
        );
        assert_eq!(
            fs::read(saves_of(&root).join("notes.bin")).unwrap(),
            b"my notes"
        );
        kept_all(&root, &before);
        // The storage file it replaced, kept as it was.
        let b = title(&root)
            .join("backups")
            .join(a.backup.as_ref().unwrap());
        assert_eq!(
            fs::read(b.join(REPLACED).join("storage/s.bin")).unwrap(),
            b"my storage"
        );
        let after = originals(&root);
        let (_, u) = run(
            &root,
            &backup_src(a.backup.as_ref().unwrap()),
            Mode::Full,
            None,
        )
        .unwrap();
        assert!(u.backup.is_some());
        assert_eq!(view(&root), mine_view);
        kept_all(&root, &after);
        kept_all(&root, &before);
    }

    fn sealed_backup(root: &Path, id: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let b = title(root).join("backups").join(id);
        fs::create_dir_all(&b).unwrap();
        for (n, c) in files {
            let p = b.join(plain_rel(n).unwrap());
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, c).unwrap();
        }
        seal(&b).unwrap();
        b
    }

    #[test]
    fn r4_an_empty_backup_changes_nothing_and_a_file_only_one_restores() {
        let t = TempDir::new("r4-empty").unwrap();
        let root = t.join("root");
        mine(&root);
        let v = view(&root);
        sealed_backup(&root, "20260101-000000", &[]);
        let (p, a) = run(&root, &backup_src("20260101-000000"), Mode::Full, None).unwrap();
        assert_eq!(p.changes, 0);
        assert!(p.slots.iter().all(|s| s.action == "stays"), "{:?}", p.slots);
        assert!(a.backup.is_none());
        assert_eq!(view(&root), v);
        sealed_backup(
            &root,
            "20260101-000001",
            &[
                ("notes.bin", b"old notes"),
                ("storage/s.bin", b"old storage"),
            ],
        );
        let (p, _) = run(&root, &backup_src("20260101-000001"), Mode::Full, None).unwrap();
        assert_eq!(p.changes, 2);
        assert_eq!(
            fs::read(saves_of(&root).join("notes.bin")).unwrap(),
            b"old notes"
        );
        assert_eq!(
            fs::read(title(&root).join("storage/s.bin")).unwrap(),
            b"old storage"
        );
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "A"));
    }

    #[test]
    fn r4_a_preview_writes_nothing_and_a_stale_one_is_refused() {
        let t = TempDir::new("r4-preview").unwrap();
        let root = t.join("root");
        mine(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let all = || files_of(&title(&root), &[]).unwrap();
        let before = all();
        let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        assert_eq!(all(), before);
        put(
            &saves_of(&root),
            "SARC0001",
            7,
            &slot_save("SARC0001", "late"),
        );
        let e = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false).unwrap_err();
        assert_eq!(e, tr!("saves.plan_stale"));
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "late"));
    }

    /// Lists that contradict what they hold, or that this launcher never writes: nothing in them is confirmed, so
    /// the second confirmation is asked; and a restore never takes storage away.
    #[test]
    fn r4_lists_that_contradict_themselves_need_the_second_confirmation() {
        let t = TempDir::new("r4-lists").unwrap();
        let root = t.join("root");
        mine(&root);
        type Change = Box<dyn Fn(&mut serde_json::Value)>;
        let cases: Vec<(&str, Change)> = vec![
            (
                "case",
                Box::new(|m| {
                    m["scope"] = serde_json::json!(["saves"]);
                    m["storage"] = serde_json::json!("");
                    for f in m["files"].as_array_mut().unwrap() {
                        if f["path"] == "storage/s.bin" {
                            f["path"] = "Storage/s.bin".into();
                        }
                    }
                }),
            ),
            (
                "twice",
                Box::new(|m| {
                    let f = m["files"][0].clone();
                    m["files"].as_array_mut().unwrap().push(f);
                }),
            ),
            ("scope", Box::new(|m| m["scope"] = serde_json::json!([]))),
            ("broken", Box::new(|m| *m = serde_json::json!("{"))),
        ];
        for (i, (what, f)) in cases.iter().enumerate() {
            let id = format!("20260101-00000{i}");
            let b = sealed_backup(&root, &id, &[("storage/s.bin", b"st"), ("notes.bin", b"n")]);
            let mut m: serde_json::Value =
                serde_json::from_slice(&fs::read(b.join(MANIFEST)).unwrap()).unwrap();
            f(&mut m);
            let raw = if *what == "broken" {
                b"{".to_vec()
            } else {
                serde_json::to_vec(&m).unwrap()
            };
            fs::write(b.join(MANIFEST), raw).unwrap();
            let p = plan(&root, TID, &backup_src(&id), Mode::Full, None, None).unwrap();
            assert!(p.ack && p.list_bad, "{what}");
            assert_eq!(
                apply_t(&root, &backup_src(&id), Mode::Full, None, &p.token, false).unwrap_err(),
                tr!("saves.ack_needed"),
                "{what}"
            );
        }
        // An empty storage folder in a backup takes nothing away.
        let b = sealed_backup(&root, "20260101-000009", &[("notes.bin", b"x")]);
        fs::create_dir_all(b.join("storage")).unwrap();
        let (p, _) =
            run(&root, &backup_src("20260101-000009"), Mode::Full, None).unwrap_or_else(|e| {
                // (Sealed before the empty folder: its list says absent, which an empty folder agrees with.)
                panic!("{e}")
            });
        assert_eq!(p.storage.action, "stays");
        assert_eq!(
            fs::read(title(&root).join("storage/s.bin")).unwrap(),
            b"my storage"
        );
    }

    /// A source with a save the engine would not read as it is (or would read another way) is refused.
    #[test]
    fn r4_sources_the_engine_cannot_read_are_refused() {
        let t = TempDir::new("r4-sources").unwrap();
        let root = t.join("root");
        mine(&root);
        let v = view(&root);
        fn good() -> Vec<u8> {
            slot_save("SARC0001", "B")
        }
        fn cont(s: &Path) -> PathBuf {
            std_dir(s).join(engine_folder("SARC0001"))
        }
        type Case = Box<dyn Fn(&Path)>;
        let cases: Vec<(&str, Case)> = vec![
            (
                "v02",
                Box::new(|s| {
                    put(s, "SARC0001", 2, &good());
                    fs::rename(cont(s).join("v2"), cont(s).join("v02")).unwrap();
                }),
            ),
            (
                "v2 and v02",
                Box::new(|s| {
                    put(s, "SARC0001", 2, &good());
                    put(s, "SARC0001", 3, &good());
                    fs::rename(cont(s).join("v3"), cont(s).join("v02")).unwrap();
                }),
            ),
            (
                "no blob",
                Box::new(|s| {
                    put(s, "SARC0001", 1, &good());
                    fs::write(
                        cont(s).join("v1").join(ENGINE_MANIFEST),
                        eman_n("SARC0001", &[]),
                    )
                    .unwrap();
                }),
            ),
            (
                "second blob missing",
                Box::new(|s| {
                    put(s, "SARC0001", 1, &good());
                    fs::write(
                        cont(s).join("v1").join(ENGINE_MANIFEST),
                        eman_n("SARC0001", &["data", "more"]),
                    )
                    .unwrap();
                }),
            ),
            (
                "profile without blob 0",
                Box::new(|s| {
                    put(s, "SARC0001", 1, &good());
                    put(s, "Player", 1, b"p");
                    fs::remove_file(std_dir(s).join(engine_folder("Player")).join("v1/0")).unwrap();
                }),
            ),
            (
                "stray file",
                Box::new(|s| {
                    put(s, "SARC0001", 1, &good());
                    fs::write(cont(s).join("stray"), b"?").unwrap();
                }),
            ),
        ];
        for (what, make) in &cases {
            let dir = t.join(what.replace(' ', "-"));
            make(&dir.join("saves"));
            let zip = dir.with_extension("zip");
            zip_dir(&dir, "pack/", &zip);
            assert!(
                plan(&root, TID, &path_src(&zip), Mode::Full, None, None).is_err(),
                "{what}"
            );
        }
        // An export (with its list) whose saves are not where the engine reads them.
        let a = t.join("wrong-user");
        put(&a.join("saves"), "SARC0001", 1, &good());
        let (from, to) = (
            a.join("saves").join(USER),
            a.join("saves").join("0009000000000002"),
        );
        fs::rename(from, to).unwrap();
        let mut files = Files::new();
        for (k, v) in files_of(&a.join("saves"), &[]).unwrap() {
            files.insert(format!("saves/{k}"), v);
        }
        let m = manifest_of(&files, "export", vec!["saves".into()], "");
        fs::write(a.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
        let zip = t.join("wrong-user.zip");
        zip_dir(&a, "", &zip);
        let e = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap_err();
        assert!(e.contains("0009000000000002"), "{e}");
        assert_eq!(view(&root), v);
    }

    #[test]
    fn r4_another_install_two_candidates_or_a_wrong_user_folder_is_refused() {
        let t = TempDir::new("r4-other").unwrap();
        let root = t.join("root");
        mine(&root);
        let other = t.join("x").join("inst");
        fixture(&saves_of(&other), "O");
        fixture(&saves_of(&t.join("x")), "P");
        let e = other_in(&root, TID, &other, None).unwrap_err();
        assert!(e.contains(&t.join("x").display().to_string()), "{e}");
        // One install, its saves under another user's folder: nothing the engine reads there.
        let one = t.join("y");
        put(&saves_of(&one), "SARC0001", 1, &slot_save("SARC0001", "Y"));
        fs::rename(
            saves_of(&one).join(USER),
            saves_of(&one).join("0009000000000002"),
        )
        .unwrap();
        let o = other_in(&root, TID, &one, None).unwrap();
        let src = Source::Other {
            path: one.display().to_string(),
            expect: o.from.clone(),
        };
        assert!(plan(&root, TID, &src, Mode::Full, None, None).is_err());
    }

    #[test]
    fn r4_backups_are_deleted_only_as_their_list_proves() {
        let t = TempDir::new("r4-delete").unwrap();
        let root = t.join("root");
        mine(&root);
        // No list (an earlier launcher's): never deleted.
        let legacy = title(&root).join("backups").join("20250101-000000");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("x"), b"x").unwrap();
        let e = delete_backup(&root, TID, "20250101-000000").unwrap_err();
        assert!(e.contains("20250101-000000"), "{e}");
        assert!(legacy.join("x").is_file());
        // A file changed since, and one not on its list: kept, the rest deleted.
        let id = make_backup(&root, TID).unwrap();
        let b = title(&root).join("backups").join(&id);
        fs::write(b.join("notes.bin"), b"changed").unwrap();
        fs::write(b.join("new.bin"), b"new").unwrap();
        let e = delete_backup(&root, TID, &id).unwrap_err();
        assert!(e.contains(&id), "{e}");
        let left: Vec<String> = files_of(&b, &[]).unwrap().into_keys().collect();
        assert_eq!(left, ["new.bin", "notes.bin", MANIFEST]);
        let id2 = make_backup(&root, TID).unwrap();
        delete_backup(&root, TID, &id2).unwrap();
        assert!(!title(&root).join("backups").join(&id2).exists());
    }

    #[test]
    fn r4_rolling_backups_keep_three_proven_and_never_one_without_a_list() {
        let t = TempDir::new("r4-roll").unwrap();
        let root = t.join("root");
        mine(&root);
        let bk = title(&root).join("auto-backups");
        let legacy = bk.join("save-20240101-000000");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("x"), b"x").unwrap();
        let held = lock(&root, TID).unwrap();
        for _ in 0..5 {
            assert!(auto_backup(&held, &root, TID).is_empty());
        }
        let names: Vec<String> = fs::read_dir(&bk)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 4, "{names:?}");
        assert!(legacy.join("x").is_file());
    }

    /// A junction anywhere on the way to, or in, what would be deleted: nothing is deleted through it, and the
    /// player is told.
    #[cfg(windows)]
    #[test]
    fn r4_nothing_is_deleted_or_written_through_a_junction() {
        let t = TempDir::new("r4-junctions").unwrap();
        let outside = t.join("outside");
        // Outside files a launcher following a link would delete: listed exactly as they are.
        let fake = |d: &Path| {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("precious"), b"outside").unwrap();
            seal(d).unwrap();
        };
        let snap = |d: &Path| files_of(d, &[]).unwrap();
        // The backups folder, one backup, a folder in it, the data and the title folder.
        for at in ["backups", "backup", "inside", "data", "title"] {
            let root = t.join(format!("root-{at}"));
            let o = outside.join(at);
            mine(&root);
            match at {
                "backups" => {
                    fake(&o.join("20260101-000000"));
                    junction(&title(&root).join("backups"), &o);
                }
                "backup" => {
                    fake(&o);
                    fs::create_dir_all(title(&root).join("backups")).unwrap();
                    junction(&title(&root).join("backups").join("20260101-000000"), &o);
                }
                "inside" => {
                    fs::create_dir_all(&o).unwrap();
                    fs::write(o.join("precious"), b"outside").unwrap();
                    let b = title(&root).join("backups").join("20260101-000000");
                    fs::create_dir_all(&b).unwrap();
                    junction(&b.join("sub"), &o);
                    // Its list names the outside file, as a crafted list would.
                    let mut files = Files::new();
                    files.insert("sub/precious".into(), sha_of(&o.join("precious")).unwrap());
                    let m = manifest_of(&files, "backup", vec!["saves".into()], "");
                    fs::write(b.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
                }
                "data" | "title" => {
                    let real = t.join(format!("real-{at}"));
                    let from = if at == "data" {
                        root.join("data")
                    } else {
                        title(&root)
                    };
                    fs::rename(&from, &real).unwrap();
                    junction(&from, &real);
                    let b = if at == "data" {
                        real.join(TID).join("backups").join("20260101-000000")
                    } else {
                        real.join("backups").join("20260101-000000")
                    };
                    fake(&b);
                }
                _ => unreachable!(),
            }
            let watch = if matches!(at, "data" | "title") {
                t.join(format!("real-{at}"))
            } else {
                o.clone()
            };
            let before = snap(&watch);
            assert!(
                delete_backup(&root, TID, "20260101-000000").is_err(),
                "{at}"
            );
            assert_eq!(snap(&watch), before, "{at}");
            // On the way to the saves or their backups: no backup, rolling backup, import or export either.
            if matches!(at, "backups" | "data" | "title") {
                assert!(make_backup(&root, TID).is_err(), "{at}");
                let held = lock(&root, TID);
                if let Ok(h) = &held {
                    assert!(!auto_backup(h, &root, TID).is_empty(), "{at}");
                }
                drop(held);
                assert!(
                    export_to(&root, TID, &t.join(format!("{at}.zip"))).is_err(),
                    "{at}"
                );
                let zip = t.join(format!("{at}-in.zip"));
                theirs(&t.join(format!("{at}-in")), &zip);
                assert!(
                    plan(&root, TID, &path_src(&zip), Mode::Full, None, None).is_err(),
                    "{at}"
                );
            }
            assert_eq!(snap(&watch), before, "{at}");
        }
        // An old rolling backup with a junction in it: kept, the others pruned, the outside untouched.
        let root = t.join("root-roll");
        mine(&root);
        let o = outside.join("roll");
        fs::create_dir_all(&o).unwrap();
        fs::write(o.join("precious"), b"outside").unwrap();
        let old = title(&root)
            .join("auto-backups")
            .join("save-20240101-000000");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("a"), b"a").unwrap();
        seal(&old).unwrap();
        junction(&old.join("sub"), &o);
        let held = lock(&root, TID).unwrap();
        let mut said = Vec::new();
        for _ in 0..4 {
            said.extend(auto_backup(&held, &root, TID));
        }
        assert!(!said.is_empty());
        assert!(old.join("a").is_file());
        let n = fs::read_dir(title(&root).join("auto-backups"))
            .unwrap()
            .count();
        assert_eq!(n, 4);
        assert_eq!(fs::read(o.join("precious")).unwrap(), b"outside");
        // A junction at the next backup's part name: never written through.
        let root = t.join("root-part");
        mine(&root);
        let o = outside.join("part");
        fs::create_dir_all(&o).unwrap();
        let bk = title(&root).join("backups");
        fs::create_dir_all(&bk).unwrap();
        let id = crate::start::stamp();
        junction(&bk.join(format!("{id}.vicity-part")), &o);
        junction(&bk.join(format!("{}.vicity-part", next_second(&id))), &o);
        let _ = make_backup(&root, TID);
        assert_eq!(fs::read_dir(&o).unwrap().count(), 0);
    }

    /// The game writing at every step of every operation (a new loose file, a new version of a save, its storage
    /// file again): every save it wrote is in the saves or kept in a backup at the end.
    #[test]
    fn r4_a_save_written_at_any_step_is_never_lost() {
        let t = TempDir::new("r4-writer").unwrap();
        let root = t.join("root");
        mine(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let written: Rc<RefCell<Vec<String>>> = Rc::default();
        let last_storage: Rc<RefCell<String>> = Rc::default();
        let tt = title(&root);
        {
            let (written, last_storage, tt) = (written.clone(), last_storage.clone(), tt.clone());
            AT_STEP.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |n| {
                    // At every step its storage file again; a new file or a new version of a save at about one
                    // step in six or eight, at no fixed rhythm. (One in lockstep with a retry would win every
                    // time, which no game does; a new file at every step makes each copy write more than it
                    // copies, without end.)
                    let mix = (n as u64 ^ 0x9e37_79b9).wrapping_mul(0x2545_f491_4f6c_dd1d) >> 58;
                    if mix % 6 == 1 {
                        let w = std_dir(&tt.join("saves")).join("w");
                        let _ = fs::create_dir_all(&w);
                        let body = format!("game wrote {n} {:?}", std::time::Instant::now());
                        if fs::write(w.join(format!("{n}-{}.bin", written.borrow().len())), &body)
                            .is_ok()
                        {
                            named(
                                &sha_bytes(body.as_bytes()),
                                format!("loose file at step {n}"),
                            );
                            written.borrow_mut().push(sha_bytes(body.as_bytes()));
                        }
                    }
                    if mix.is_multiple_of(8) {
                        let c = std_dir(&tt.join("saves")).join(engine_folder("SARC0001"));
                        let top = top_version(&c).map(|v| v.0).unwrap_or(0) + 1;
                        let tmp = c.join(format!("v{top}.new"));
                        let save = slot_save("SARC0001", &format!("game {n}"));
                        let made = fs::create_dir_all(&tmp)
                            .and_then(|()| fs::write(tmp.join("0"), &save))
                            .and_then(|()| {
                                fs::write(tmp.join(ENGINE_MANIFEST), eman_n("SARC0001", &["data"]))
                            })
                            .and_then(|()| fs::rename(&tmp, c.join(format!("v{top}"))));
                        if made.is_ok() {
                            named(&sha_bytes(&save), format!("v{top} at step {n}"));
                            written.borrow_mut().push(sha_bytes(&save));
                        }
                    }
                    {
                        let s = format!("storage at {n}");
                        if fs::write(tt.join("storage/s.bin"), &s).is_ok() {
                            *last_storage.borrow_mut() = sha_bytes(s.as_bytes());
                        }
                    }
                }));
            });
        }
        // (Its storage file the game writes over at every step: the last it wrote is what must stay.)
        let but_storage = |root: &Path| {
            let s = sha_of(&title(root).join("storage/s.bin")).map(|v| v.1).ok();
            let mut o = originals(root);
            o.retain(|h| Some(h) != s.as_ref());
            o
        };
        let mut before = but_storage(&root);
        let first = make_backup(&root, TID).unwrap();
        before.extend(but_storage(&root));
        // (Each time: planned and applied with nothing between, as the window does.)
        let (_, a) = run(&root, &path_src(&zip), Mode::Full, None).unwrap();
        before.extend(but_storage(&root));
        let (_, _) = run(
            &root,
            &backup_src(a.backup.as_ref().unwrap()),
            Mode::Full,
            None,
        )
        .unwrap();
        before.extend(but_storage(&root));
        let _ = delete_backup(&root, TID, &first);
        let held = lock(&root, TID).unwrap();
        for _ in 0..5 {
            auto_backup(&held, &root, TID);
        }
        drop(held);
        before.extend(but_storage(&root));
        // Cut short in the middle, and finished.
        let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        cut(Some(40), true);
        let _ = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false);
        cut(None, false);
        recover_title(&root, TID).unwrap();
        AT_STEP.with(|h| *h.borrow_mut() = None);
        assert!(written.borrow().len() > 50, "{}", written.borrow().len());
        let mut want: BTreeSet<String> = written.borrow().iter().cloned().collect();
        want.insert(last_storage.borrow().clone());
        want.extend(before);
        kept_all(&root, &want);
        assert!(!incomplete(&tt));
    }

    /// The same with the game a thread of its own, writing as the engine does all along.
    #[test]
    fn r4_a_game_writing_all_along_loses_nothing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        let t = TempDir::new("r4-thread").unwrap();
        let root = t.join("root");
        mine(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let stop = Arc::new(AtomicBool::new(false));
        // (Held while the test looks at the saves: the game writes nothing meanwhile, so no file half written is
        // counted as a save.)
        let gate = Arc::new(Mutex::new(()));
        let written = Arc::new(Mutex::new(Vec::<String>::new()));
        let tt = title(&root);
        let game = {
            let (stop, written, tt, gate) =
                (stop.clone(), written.clone(), tt.clone(), gate.clone());
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let held = gate.lock().unwrap();
                    n += 1;
                    let w = std_dir(&tt.join("saves")).join("w");
                    let _ = fs::create_dir_all(&w);
                    let body = format!("thread wrote {n}");
                    if fs::write(w.join(format!("{n}.bin")), &body).is_ok() {
                        named(&sha_bytes(body.as_bytes()), format!("thread file {n}"));
                        written.lock().unwrap().push(sha_bytes(body.as_bytes()));
                    }
                    let c = std_dir(&tt.join("saves")).join(engine_folder("SARC0002"));
                    let top = top_version(&c).map(|v| v.0).unwrap_or(0) + 1;
                    let tmp = c.join(format!("v{top}.new"));
                    let save = slot_save("SARC0002", &format!("thread {n}"));
                    let made = fs::create_dir_all(&tmp)
                        .and_then(|()| fs::write(tmp.join("0"), &save))
                        .and_then(|()| {
                            fs::write(tmp.join(ENGINE_MANIFEST), eman_n("SARC0002", &["data"]))
                        })
                        .and_then(|()| fs::rename(&tmp, c.join(format!("v{top}"))));
                    if made.is_ok() {
                        named(&sha_bytes(&save), format!("thread v{top} ({n})"));
                        written.lock().unwrap().push(sha_bytes(&save));
                    }
                    // (A save every few milliseconds: far more often than the game, which saves at checkpoints.)
                    drop(held);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            })
        };
        let snap = || {
            let _g = gate.lock().unwrap();
            originals(&root)
        };
        let mut before = snap();
        // (Worked out and put in place at once: the preview's token would never match while the game writes.)
        let now = |src: &Source| {
            let held = lock(&root, TID).unwrap();
            let p = prepare(&root, TID, src, Mode::Full, None, None).unwrap();
            change(&held, &root, TID, &p.wants, p.note, &|| Ok(())).unwrap()
        };
        // A backup, an import, its Undo, the backup deleted, rolling backups pruned, and an import cut short then
        // finished by the next start: all while the game writes.
        let first = make_backup(&root, TID).unwrap();
        let id = now(&path_src(&zip));
        before.extend(snap());
        now(&backup_src(&id));
        before.extend(snap());
        let _ = delete_backup(&root, TID, &first);
        let held = lock(&root, TID).unwrap();
        for _ in 0..4 {
            auto_backup(&held, &root, TID);
        }
        drop(held);
        before.extend(snap());
        {
            let held = lock(&root, TID).unwrap();
            let p = prepare(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
            cut(Some(40), true);
            let _ = change(&held, &root, TID, &p.wants, p.note, &|| Ok(()));
            cut(None, false);
        }
        recover_title(&root, TID).unwrap();
        stop.store(true, Ordering::Relaxed);
        game.join().unwrap();
        assert!(!incomplete(&tt));
        let mut want: BTreeSet<String> = written.lock().unwrap().iter().cloned().collect();
        assert!(want.len() > 10);
        want.extend(before);
        kept_all(&root, &want);
    }

    /// The saves the game wrote right before the switch: kept in the change's backup, listed, and deleted with it
    /// only as proven.
    #[test]
    fn r4_a_save_written_right_before_the_switch_is_kept_and_listed() {
        let t = TempDir::new("r4-late").unwrap();
        let root = t.join("root");
        mine(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        let s = saves_of(&root);
        BEFORE_SWITCH.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                put(&s, "SARC0001", 9, &slot_save("SARC0001", "late"));
                fs::write(s.join("../storage/s.bin"), b"late storage").unwrap();
            }))
        });
        let a = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false).unwrap();
        BEFORE_SWITCH.with(|h| *h.borrow_mut() = None);
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "B"));
        let b = title(&root).join("backups").join(a.backup.unwrap());
        let have = hashes(&b);
        assert!(have.contains(&sha_bytes(&slot_save("SARC0001", "late"))));
        assert!(have.contains(&sha_bytes(b"late storage")));
        let m = read_manifest(&b).unwrap().unwrap();
        assert!(m.kept.iter().any(|k| k.path.starts_with(LATE)));
        assert!(m.kept.iter().any(|k| k.path.starts_with(REPLACED)));
        assert!(m.kept.iter().any(|k| k.path == CHANGE));
        // All of it the launcher's own, as listed: the backup goes whole.
        let id = b.file_name().unwrap().to_string_lossy().into_owned();
        delete_backup(&root, TID, &id).unwrap();
        assert!(!b.exists());
    }

    /// A change cut short (the launcher gone, or one step failing) at every step: after it, and after the next
    /// start finishes it, the saves are either as before or as after, every file there before is still somewhere,
    /// nothing is left unfinished, and Play goes on.
    #[test]
    fn r4_a_change_cut_at_any_step_ends_whole() {
        for crash in [true, false] {
            let mut k = 0;
            loop {
                let t = TempDir::new("r4-cut").unwrap();
                let root = t.join("root");
                mine(&root);
                let zip = t.join("b.zip");
                theirs(&t.join("b"), &zip);
                let before_view = view(&root);
                let before = originals(&root);
                let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
                cut(Some(k), crash);
                let r = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false);
                let reached = taken() > k;
                cut(None, false);
                if !reached {
                    assert!(r.is_ok(), "{r:?}");
                    assert!(k > 30, "only {k} steps");
                    break;
                }
                let held = lock(&root, TID).unwrap();
                ready_for_play(&held, &root, TID)
                    .unwrap_or_else(|e| panic!("step {k} crash {crash}: {e}"));
                drop(held);
                assert!(!incomplete(&title(&root)), "step {k}");
                let v = view(&root);
                let after_view = {
                    let o = t.join("o");
                    mine(&o);
                    run(&o, &path_src(&zip), Mode::Full, None).unwrap();
                    view(&o)
                };
                assert!(
                    v == before_view || v == after_view,
                    "step {k} crash {crash}"
                );
                kept_all(&root, &before);
                k += 1;
            }
        }
    }

    /// Deleting a backup or pruning rolling ones, cut at every step: nothing but the backup's own listed files goes,
    /// and doing it again finishes it.
    #[test]
    fn r4_a_deletion_cut_at_any_step_takes_nothing_else() {
        let mut k = 0;
        loop {
            let t = TempDir::new("r4-cut-del").unwrap();
            let root = t.join("root");
            mine(&root);
            let id = make_backup(&root, TID).unwrap();
            let live = live_files(&title(&root)).unwrap();
            cut(Some(k), true);
            let r = delete_backup(&root, TID, &id);
            let reached = taken() > k;
            cut(None, false);
            assert_eq!(live_files(&title(&root)).unwrap(), live);
            if !reached {
                r.unwrap();
                break;
            }
            if title(&root).join("backups").join(&id).exists() {
                delete_backup(&root, TID, &id).unwrap_or_else(|e| panic!("step {k}: {e}"));
            }
            assert!(!title(&root).join("backups").join(&id).exists());
            k += 1;
        }
    }

    /// An import cut short in its switch, then Play: finished first. A journal that cannot be read, or what an
    /// earlier launcher left: Play is refused, saying what to do, and a copy is kept.
    #[test]
    fn r4_an_interrupted_import_then_play() {
        let t = TempDir::new("r4-play").unwrap();
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let mut k = 0;
        let root = loop {
            let root = t.join(format!("root{k}"));
            mine(&root);
            let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
            cut(Some(k), true);
            let _ = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false);
            cut(None, false);
            let switching = changes_in(&title(&root))
                .unwrap()
                .iter()
                .any(|(_, j)| j.phase == "switching" && j.ops.len() > 3);
            if switching {
                break root;
            }
            k += 1;
            assert!(k < 400);
        };
        assert!(list(&root, TID).interrupted);
        assert!(interrupted(&root, TID));
        let lock_held = crate::start::saves_for_play(&root, TID).unwrap();
        drop(lock_held);
        assert!(!interrupted(&root, TID));
        assert_eq!(newest(&root, "SARC0002"), slot_save("SARC0002", "B"));
        // A journal that cannot be read: refused, nothing changed.
        let (b, _) = changes_in(&title(&root)).unwrap().pop().unwrap();
        fs::write(b.join(CHANGE), b"{").unwrap();
        let v = view(&root);
        let e = crate::start::saves_for_play(&root, TID).err().unwrap();
        assert!(e.contains(CHANGE), "{e}");
        assert_eq!(view(&root), v);
        assert!(list(&root, TID).interrupted);
        // What an earlier launcher left: refused, and a copy of it is in the backups.
        let root2 = t.join("left");
        mine(&root2);
        let old = title(&root2).join("saves.vicity-old");
        fixture(&old, "OLD");
        let e = crate::start::saves_for_play(&root2, TID).err().unwrap();
        assert!(e.contains("saves.vicity-old"), "{e}");
        let l = list(&root2, TID);
        assert_eq!(l.leftovers.len(), 1);
        let copy = &l.leftovers[0].backup;
        assert!(!copy.is_empty());
        assert!(hashes(&title(&root2).join("backups").join(copy)).is_superset(&hashes(&old)));
        assert!(old.is_dir());
        // Only one copy, however often Play is tried.
        let _ = crate::start::saves_for_play(&root2, TID);
        assert_eq!(
            fs::read_dir(title(&root2).join("backups")).unwrap().count(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn r4_the_classic_launchers_lock_and_this_ones_exclude_each_other() {
        let t = TempDir::new("r4-two-launchers").unwrap();
        let b = t.join("b");
        mine(&b);
        let lockp = title(&b).join(LOCK);
        let (ready, release) = (t.join("ready"), t.join("release"));
        let ps = format!(
            "$f = [IO.File]::Open('{}', 'OpenOrCreate', 'ReadWrite', 'None'); [IO.File]::WriteAllText('{}', 'x'); \
             $t = 0; while (-not (Test-Path -LiteralPath '{}') -and $t -lt 600) {{ Start-Sleep -Milliseconds 100; $t++ }}; \
             $f.Dispose()",
            lockp.display(),
            ready.display(),
            release.display()
        );
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .spawn()
            .unwrap();
        for _ in 0..300 {
            if ready.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(ready.exists(), "the classic launcher's side did not start");
        let zip = t.join("a.zip");
        theirs(&t.join("a"), &zip);
        let p = plan(&b, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        let held_there = lock(&b, TID).err();
        let applied = apply_t(&b, &path_src(&zip), Mode::Full, None, &p.token, false);
        fs::write(&release, b"x").unwrap();
        child.wait().unwrap();
        assert_eq!(held_there, Some(tr!("saves.busy")));
        assert_eq!(applied.unwrap_err(), tr!("saves.busy"));
        assert_eq!(newest(&b, "SARC0001"), slot_save("SARC0001", "A"));
        let held = lock(&b, TID).unwrap();
        let probe = format!(
            "try {{ [IO.File]::Open('{}', 'OpenOrCreate', 'ReadWrite', 'None').Dispose(); 'free' }} catch {{ 'held' }}",
            lockp.display()
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &probe])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "held");
        drop(held);
        // The lock file stays (nothing beside the saves is deleted); it is free again.
        assert!(lockp.is_file());
        drop(lock(&b, TID).unwrap());
    }

    #[test]
    fn r4_one_slot_and_presets() {
        let t = TempDir::new("r4-slot").unwrap();
        let root = t.join("root");
        mine(&root);
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let (p, _) = run(&root, &path_src(&zip), Mode::Slot, Some("SARC0002")).unwrap();
        assert_eq!(act(&p, "SARC0002"), "replace");
        assert_eq!(act(&p, "SARC0001"), "keep");
        assert_eq!(newest(&root, "SARC0002"), slot_save("SARC0002", "B"));
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "A"));
        assert!(run(&root, &path_src(&zip), Mode::Slot, Some("SARC0009")).is_err());
        // A preset with slots only: the profile stays.
        fs::create_dir_all(root.join("saves/presets")).unwrap();
        let pz = root.join("saves/presets/Mission.zip");
        let src = t.join("p");
        put(
            &src.join("saves"),
            "SARC0003",
            1,
            &slot_save("SARC0003", "P"),
        );
        zip_dir(&src, "", &pz);
        let (p, _) = run(
            &root,
            &Source::Preset {
                file: "Mission.zip".into(),
            },
            Mode::Full,
            None,
        )
        .unwrap();
        assert_eq!(p.mode, Mode::Story);
        assert_eq!(act(&p, "SARC0003"), "add");
        assert_eq!(newest(&root, "Player"), b"player A");
        assert!(
            run(
                &root,
                &Source::Preset {
                    file: "../x.zip".into()
                },
                Mode::Full,
                None
            )
            .is_err()
        );
    }

    fn read_only(p: &Path, on: bool) {
        let mut perm = fs::metadata(p).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(on);
        fs::set_permissions(p, perm).unwrap();
    }

    /// Something in the way of a change (a folder where it puts a file, a read-only file): refused before anything
    /// is switched. One that comes in the way during the switch strands the change: Play waits, saying why and the
    /// way out, and putting the saves back as before it ends it.
    #[test]
    fn r4_something_in_the_way_refuses_and_a_stranded_change_is_put_back() {
        let t = TempDir::new("r4-way").unwrap();
        let zip = t.join("b.zip");
        theirs(&t.join("b"), &zip);
        let root = t.join("folder");
        mine(&root);
        let st = title(&root).join("storage").join("s.bin");
        fs::remove_file(&st).unwrap();
        fs::create_dir_all(st.join("x")).unwrap();
        let before = view(&root);
        let e = plan(&root, TID, &path_src(&zip), Mode::Full, None, None)
            .err()
            .unwrap();
        assert!(e.contains("s.bin"), "{e}");
        assert_eq!(view(&root), before);
        let root = t.join("ro");
        mine(&root);
        let st = title(&root).join("storage").join("s.bin");
        read_only(&st, true);
        assert!(plan(&root, TID, &path_src(&zip), Mode::Full, None, None).is_err());
        read_only(&st, false);
        // The same coming in the way during the switch (after the slots went in, before the storage).
        let p = plan(&root, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        let st2 = st.clone();
        BEFORE_SWITCH.with(|h| *h.borrow_mut() = Some(Box::new(move || read_only(&st2, true))));
        let r = apply_t(&root, &path_src(&zip), Mode::Full, None, &p.token, false);
        BEFORE_SWITCH.with(|h| *h.borrow_mut() = None);
        let e = r.err().unwrap();
        assert!(e.contains(&tr!("saves.put_back_hint")), "{e}");
        assert!(interrupted(&root, TID));
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "B"));
        let e = crate::start::saves_for_play(&root, TID).err().unwrap();
        assert!(e.contains(&tr!("saves.put_back_hint")), "{e}");
        let before = originals(&root);
        let id = put_back_unfinished(&root, TID, &|| Ok(())).unwrap();
        assert!(id.is_some());
        assert!(!interrupted(&root, TID));
        assert_eq!(newest(&root, "SARC0001"), slot_save("SARC0001", "A"));
        assert_eq!(fs::read(&st).unwrap(), b"my storage");
        kept_all(&root, &before);
        drop(crate::start::saves_for_play(&root, TID).unwrap());
        read_only(&st, false);
    }

    /// A journal reached through a junction among the backups is never followed (nothing moves out of the saves).
    #[cfg(windows)]
    #[test]
    fn r4_a_journal_behind_a_junction_is_never_followed() {
        let t = TempDir::new("r4-jlink").unwrap();
        let root = t.join("root");
        mine(&root);
        let o = t.join("outside");
        fs::create_dir_all(o.join("s")).unwrap();
        fs::write(o.join("s").join("0"), b"crafted").unwrap();
        let j = serde_json::json!({"version": 3, "phase": "switching", "kept": [], "ops": [
            {"kind": "file", "path": "saves/notes.bin", "stage": "s/0", "size": 7, "sha256": sha_bytes(b"crafted")}
        ]});
        fs::write(o.join(CHANGE), serde_json::to_vec(&j).unwrap()).unwrap();
        fs::create_dir_all(title(&root).join("backups")).unwrap();
        junction(&title(&root).join("backups").join("20260101-000000"), &o);
        let v = view(&root);
        drop(crate::start::saves_for_play(&root, TID).unwrap());
        assert_eq!(view(&root), v);
        assert_eq!(fs::read(o.join("s").join("0")).unwrap(), b"crafted");
        assert!(!o.join(REPLACED).exists());
    }

    /// The game's data folder reached through a junction (moved to another drive): Play goes on, writing nothing
    /// there, and still waits while a change is unfinished there.
    #[cfg(windows)]
    #[test]
    fn r4_play_goes_on_through_a_linked_data_folder_but_not_past_an_unfinished_change() {
        let t = TempDir::new("r4-linkplay").unwrap();
        let root = t.join("root");
        mine(&root);
        let real = t.join("real");
        fs::rename(root.join("data"), &real).unwrap();
        junction(&root.join("data"), &real);
        let v = view(&root);
        assert!(crate::start::saves_for_play(&root, TID).unwrap().is_none());
        assert_eq!(view(&root), v);
        assert!(!real.join(TID).join("auto-backups").exists());
        let b = real.join(TID).join("backups").join("20260101-000000");
        fs::create_dir_all(&b).unwrap();
        fs::write(
            b.join(CHANGE),
            br#"{"version":3,"phase":"switching","ops":[],"kept":[]}"#,
        )
        .unwrap();
        assert!(crate::start::saves_for_play(&root, TID).is_err());
    }

    /// Rolling backups dated ahead (a clock once set wrong): the one just made is never the one pruned.
    #[test]
    fn r4_backups_dated_ahead_never_prune_the_new_one() {
        let t = TempDir::new("r4-ahead").unwrap();
        let root = t.join("root");
        mine(&root);
        for d in ["20990101-000000", "20990102-000000", "20990103-000000"] {
            let p = title(&root).join("auto-backups").join(format!("save-{d}"));
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("a"), b"a").unwrap();
            seal(&p).unwrap();
        }
        let held = lock(&root, TID).unwrap();
        assert!(auto_backup(&held, &root, TID).is_empty());
        let mut names: Vec<String> = fs::read_dir(title(&root).join("auto-backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(!names[0].starts_with("save-2099"), "{names:?}");
        assert!(!names.contains(&"save-20990101-000000".to_owned()));
    }

    /// A hard link at the part name of the launcher's own file (to a save) is never written through.
    #[test]
    fn r4_a_hard_link_at_a_part_name_is_never_written_through() {
        let t = TempDir::new("r4-hard").unwrap();
        let live = t.join("live.bin");
        fs::write(&live, b"save").unwrap();
        let dir = t.join("b");
        fs::create_dir_all(&dir).unwrap();
        fs::hard_link(&live, dir.join("vicity-change.vicity-part")).unwrap();
        write_synced(&dir.join(CHANGE), b"journal").unwrap();
        assert_eq!(fs::read(&live).unwrap(), b"save");
        assert_eq!(fs::read(dir.join(CHANGE)).unwrap(), b"journal");
    }

    /// The copy kept of a storage folder an earlier launcher left lists itself as storage: restoring it needs no
    /// second confirmation.
    #[test]
    fn r4_the_copy_of_left_storage_lists_itself_whole() {
        let t = TempDir::new("r4-leftst").unwrap();
        let root = t.join("root");
        mine(&root);
        let old = title(&root).join("storage.vicity-old");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("s.bin"), b"old storage").unwrap();
        assert!(crate::start::saves_for_play(&root, TID).is_err());
        let l = list(&root, TID);
        let id = &l.leftovers[0].backup;
        assert!(!id.is_empty());
        let m = read_manifest(&title(&root).join("backups").join(id))
            .unwrap()
            .unwrap();
        assert!(!contradicts(&m), "{:?}", m.scope);
        assert!(m.files.iter().any(|f| f.path == "storage/s.bin"));
    }
}
