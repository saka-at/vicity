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
const NOTE_BUNDLED: &str = "Before the bundled save was put in place"; // i18n-ignore
const NOTE_UNDONE: &str = "Set aside when an interrupted change was undone"; // i18n-ignore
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

/// A container's newest version (`v<N>`, the highest N), the one the engine reads; it removes the older ones.
fn newest_version(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n: u64 = e.file_name().to_str()?.strip_prefix('v')?.parse().ok()?;
            Some((n, e.path()))
        })
        .max_by_key(|v| v.0)
        .map(|v| v.1)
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

/// A link (a symbolic link or a junction): never followed here, to read, copy or remove.
fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// `p` is a link or holds one (none is followed to tell).
fn holds_link(p: &Path) -> bool {
    let Ok(m) = fs::symlink_metadata(p) else {
        return false;
    };
    m.file_type().is_symlink()
        || (m.is_dir()
            && fs::read_dir(p).is_ok_and(|rd| rd.flatten().any(|e| holds_link(&e.path()))))
}

/// The title's saves or storage folder is a link to another place: the change of the saves is refused (it would
/// put a folder in place of the link), and Play leaves its bundled save out.
pub(crate) fn linked(dir: &Path) -> Option<PathBuf> {
    ["saves", "storage"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| is_link(p))
}

/// Names at the top of a saves folder that a backup of it keeps beside the saves (its note, its list, the storage):
/// such a folder cannot be backed up whole, and is not changed or taken.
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

/// What a backup holds of the game's storage: all of it, or that there was none (restoring the backup whole takes
/// any away). Not kept (`""`): restoring it leaves the storage as it is.
const STORAGE_PRESENT: &str = "present";
const STORAGE_ABSENT: &str = "absent";

/// A backup of the saves as they are now (and of the game's storage, with `storage`), kept until deleted, with the
/// manifest that lists every file in it. Written beside the backups and renamed into them when whole. Its id; None
/// when there is nothing to keep.
fn backup_now(root: &Path, title_id: &str, note: &str, storage: bool) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let saves = dir.join("saves");
    let st = dir.join("storage");
    let full = |p: &Path| fs::read_dir(p).is_ok_and(|mut rd| rd.next().is_some());
    // The storage alone is kept, too (saves deleted to start afresh): an import replaces it.
    if !full(&saves) && !(storage && full(&st)) {
        return Ok(None);
    }
    if let Some(p) = linked(&dir) {
        return Err(tr!("saves.linked", path = p.display()));
    }
    if let Some(n) = reserved_in(&saves) {
        return Err(tr!("saves.reserved_name", name = n));
    }
    let backups = dir.join("backups");
    let id = free_id(&backups, &[]);
    let part = backups.join(format!("{id}.vicity-part"));
    let made = (|| -> io::Result<()> {
        rm_tree(&part)?;
        copy_synced(&saves, &part)?;
        if storage && st.is_dir() {
            copy_synced(&st, &part.join("storage"))?;
        }
        if !note.is_empty() {
            write_synced(&part.join(NOTE), note.as_bytes())?;
        }
        let kept = match (storage, st.is_dir()) {
            (false, _) => "",
            (true, true) => STORAGE_PRESENT,
            (true, false) => STORAGE_ABSENT,
        };
        write_manifest(&part, kept)?;
        mv(&part, &backups.join(&id))
    })();
    if let Err(e) = made {
        let _ = rm_tree(&part);
        return Err(tr!("saves.backup_not_made", error = e));
    }
    Ok(Some(id))
}

/// A name for a new backup (`yyyyMMdd-HHmmss`: now, or the next free second) not taken in `backups` nor in `taken`.
fn free_id(backups: &Path, taken: &[&str]) -> String {
    let mut id = crate::start::stamp();
    while backups.join(&id).exists()
        || backups.join(format!("{id}.vicity-part")).exists()
        || taken.contains(&id.as_str())
    {
        id = next_second(&id);
    }
    id
}

/// `yyyyMMdd-HHmmss` one second on (a name, not a date: 59 goes to 60).
fn next_second(id: &str) -> String {
    let n: u64 = id[9..].parse().unwrap_or(0) + 1;
    format!("{}-{n:06}", &id[..8])
}

pub fn make_backup(root: &Path, title_id: &str) -> R<String> {
    let _lock = lock(root, title_id)?;
    recover(&title_dir(root, title_id))?;
    backup_now(root, title_id, "", false)?.ok_or_else(|| tr!("saves.nothing_to_back_up"))
}

pub fn delete_backup(root: &Path, title_id: &str, id: &str) -> R<()> {
    let _lock = lock(root, title_id)?;
    // An interrupted change may need the backup it made: none is deleted until it is finished (the Saves page
    // finishes it when it opens, with the game closed; nothing is finished here, where the game may run).
    if interrupted(root, title_id) {
        return Err(tr!("saves.interrupted"));
    }
    let p = backup_dir(root, title_id, "own", id)?;
    rm_tree(&p).map_err(|e| tr!("saves.backup_not_deleted", error = e))
}

// ---------- a backup's list of files (its manifest) ----------

/// The list a backup or an export made here keeps beside the saves: every file it holds, with its size and
/// SHA-256, so that a restore can say whether the copy is whole. Older backups have none (shown as such).
const MANIFEST: &str = "vicity-manifest.json";
const MANIFEST_VERSION: u32 = 1;
/// What a backup keeps beside the saves that is not one of them (its note, its manifest, either cut short).
const BESIDE: [&str; 4] = [
    NOTE,
    MANIFEST,
    "vicity-backup.vicity-part",
    "vicity-manifest.vicity-part",
];
/// Left in the title's folder while a change swaps folders: what to finish or undo after a crash.
const JOURNAL: &str = "vicity-swap.json";
const JOURNAL_VERSION: u32 = 2;
/// Held open while the saves are changed (see [`lock`]).
const LOCK: &str = "vicity-saves.lock";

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
    /// What it says of the game's storage ([`STORAGE_PRESENT`], [`STORAGE_ABSENT`]; `""`: not kept).
    #[serde(default)]
    storage: String,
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

/// Every file under `dir` (`rel` -> size, SHA-256), the top-level names in `skip` left out (nothing below the top
/// is left out). A missing `dir` has none; a link in it is an error (nothing is read through one).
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
            } else {
                return Err(io::Error::other(tr!(
                    "saves.link",
                    path = e.path().display()
                )));
            }
        }
        Ok(())
    }
    if is_link(dir) {
        return Err(io::Error::other(tr!("saves.link", path = dir.display())));
    }
    let mut out = Files::new();
    go(dir, dir, skip, true, &mut out)?;
    Ok(out)
}

fn manifest_of(files: &Files, layout: &str, scope: Vec<String>, storage: &str) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        layout: layout.to_owned(),
        scope,
        storage: storage.to_owned(),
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

/// The manifest of a backup folder (the saves at its top, the storage in `storage`).
fn write_manifest(backup: &Path, storage: &str) -> io::Result<()> {
    let files = files_of(backup, &BESIDE)?;
    let mut scope = vec!["saves".to_owned()];
    if backup.join("storage").is_dir() {
        scope.push("storage".to_owned());
    }
    let m = manifest_of(&files, "backup", scope, storage);
    write_synced(
        &backup.join(MANIFEST),
        &serde_json::to_vec_pretty(&m).map_err(io::Error::other)?,
    )
}

/// A backup Play made (the saves only), given its manifest.
pub(crate) fn seal(backup: &Path) -> io::Result<()> {
    write_manifest(backup, "")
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

/// What a manifest says against what is there: the files it lists, those of them missing or different, and the
/// files there it does not list.
fn verify(dir: &Path, m: &Manifest) -> R<(usize, Vec<String>, Vec<String>)> {
    let have = files_of(dir, &BESIDE).map_err(|e| e.to_string())?;
    let mut differ = Vec::new();
    let mut listed = BTreeSet::new();
    for e in &m.files {
        listed.insert(e.path.as_str());
        if have.get(&e.path) != Some(&(e.size, e.sha256.clone())) {
            differ.push(e.path.clone());
        }
    }
    let extra = have
        .keys()
        .filter(|k| !listed.contains(k.as_str()))
        .cloned()
        .collect();
    Ok((m.files.len(), differ, extra))
}

// ---------- changes on disk, a step at a time ----------

#[cfg(test)]
thread_local! {
    /// Tests: (steps taken, the step that fails, whether that is a crash: then every later step fails, gone).
    static CUT: std::cell::Cell<(usize, Option<usize>, bool, bool)> =
        const { std::cell::Cell::new((0, None, false, false)) };
}

/// Before each change on disk a change of the saves makes (tests fail one of them, or crash there).
fn step() -> io::Result<()> {
    #[cfg(test)]
    {
        let (n, at, crash, gone) = CUT.with(|c| c.get());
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

fn mv(from: &Path, to: &Path) -> io::Result<()> {
    step()?;
    fs::rename(from, to)
}

fn mkdir(p: &Path) -> io::Result<()> {
    step()?;
    fs::create_dir_all(p)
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

/// Removes a file; a missing one is fine.
fn rm_file(p: &Path) -> io::Result<()> {
    if fs::symlink_metadata(p).is_err() {
        return Ok(());
    }
    step()?;
    match remove_one(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Removes a folder and everything in it, a file at a time; a missing one is fine. A link (a symbolic link, a
/// junction), at `p` or in it, is removed itself: what it leads to is never touched.
fn rm_tree(p: &Path) -> io::Result<()> {
    let m = match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    if m.file_type().is_symlink() {
        step()?;
        return fs::remove_dir(p).or_else(|_| fs::remove_file(p));
    }
    if !m.is_dir() {
        step()?;
        return remove_one(p);
    }
    for e in fs::read_dir(p)? {
        rm_tree(&e?.path())?;
    }
    step()?;
    fs::remove_dir(p)
}

/// Copies a folder a file at a time, each on disk before the next; a missing folder gives an empty one. A link is
/// refused (nothing is read through one).
fn copy_synced(from: &Path, to: &Path) -> io::Result<()> {
    if is_link(from) {
        return Err(io::Error::other(tr!("saves.link", path = from.display())));
    }
    mkdir(to)?;
    let rd = match fs::read_dir(from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    for e in rd {
        let e = e?;
        let t = e.file_type()?;
        let dst = to.join(e.file_name());
        if t.is_dir() {
            copy_synced(&e.path(), &dst)?;
        } else if t.is_file() {
            step()?;
            fs::copy(e.path(), &dst)?;
            // (A read-only copy cannot be opened to flush it; it was written all the same.)
            if let Ok(f) = fs::OpenOptions::new().write(true).open(&dst) {
                f.sync_all()?;
            }
        } else {
            return Err(io::Error::other(tr!(
                "saves.link",
                path = e.path().display()
            )));
        }
    }
    Ok(())
}

/// Writes a file whole or not at all: beside it first, on disk, then renamed over it.
fn write_synced(p: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = p.with_extension("vicity-part");
    step()?;
    let mut f = fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    mv(&tmp, p)
}

// ---------- one change at a time: the lock ----------

/// Held while the saves are changed (a restore, an import, a backup, Play getting them ready): the file [`LOCK`]
/// in the title's folder, open for this process alone. Another launcher, or Play in this one, cannot take it
/// meanwhile. Let go when dropped, and by Windows when the process ends (a crash leaves no lock behind).
pub struct Lock {
    file: Option<fs::File>,
    path: PathBuf,
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.file.take();
        let _ = fs::remove_file(&self.path);
    }
}

pub fn lock(root: &Path, title_id: &str) -> R<Lock> {
    let dir = title_dir(root, title_id);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(LOCK);
    let mut o = fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    match o.open(&path) {
        Ok(f) => Ok(Lock {
            file: Some(f),
            path,
        }),
        // ERROR_SHARING_VIOLATION: someone holds it.
        Err(e) if e.raw_os_error() == Some(32) => Err(tr!("saves.busy")),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

// ---------- putting saves in place, crash-safe ----------

fn aside_name(n: &str, what: &str) -> String {
    format!("{n}.vicity-{what}")
}

/// The journal of a change ([`JOURNAL`]), written whole before its first rename and again once every folder is in
/// place. Recovery goes by this alone; a journal it cannot read stops it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Journal {
    version: u32,
    /// "prepared": the new folders are written, the swap may have started (a crash undoes it); "committed": every
    /// folder is in place (a crash finishes it).
    phase: String,
    parts: Vec<JPart>,
    /// The backup of the folders as they were (`""`: there was nothing to keep).
    backup: String,
    /// A free backup name: an undo keeps what the change had put in place there.
    aside: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct JPart {
    /// "saves" or "storage".
    name: String,
    /// It was there before the change.
    had: bool,
    /// A new one goes in its place (else it is taken away).
    put: bool,
}

fn write_journal(dir: &Path, j: &Journal) -> io::Result<()> {
    write_synced(
        &dir.join(JOURNAL),
        &serde_json::to_vec_pretty(j).map_err(io::Error::other)?,
    )
}

/// The journal: None when there is none; an error when there is one that cannot be read (held open by another
/// program, damaged, of another version): then nothing may be guessed.
fn read_journal(dir: &Path) -> Result<Option<Journal>, String> {
    let raw = match fs::read(dir.join(JOURNAL)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(r) => r,
    };
    let j: Journal = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let names: BTreeSet<&str> = j.parts.iter().map(|p| p.name.as_str()).collect();
    let ok = j.version == JOURNAL_VERSION
        && (j.phase == "prepared" || j.phase == "committed")
        && !j.parts.is_empty()
        && names.len() == j.parts.len()
        && names.iter().all(|n| *n == "saves" || *n == "storage")
        && is_stamp(&j.aside)
        && (j.backup.is_empty() || is_stamp(&j.backup));
    if ok {
        Ok(Some(j))
    } else {
        Err(tr!("saves.journal_format"))
    }
}

/// Tests: the journal a change leaves when it is cut short in its swap (each part: whether it was there; a new
/// folder goes in its place).
#[cfg(test)]
pub(crate) fn test_journal_prepared(dir: &Path, parts: &[(&str, bool)]) {
    test_journal(dir, "prepared", parts, "");
}

#[cfg(test)]
fn test_journal(dir: &Path, phase: &str, parts: &[(&str, bool)], backup: &str) {
    let j = Journal {
        version: JOURNAL_VERSION,
        phase: phase.to_owned(),
        parts: parts
            .iter()
            .map(|(n, h)| JPart {
                name: (*n).to_owned(),
                had: *h,
                put: true,
            })
            .collect(),
        backup: backup.to_owned(),
        aside: "20000101-000000".to_owned(),
    };
    fs::write(dir.join(JOURNAL), serde_json::to_vec(&j).unwrap()).unwrap();
}

/// What a change does with the game's storage.
#[derive(Clone, Debug, PartialEq)]
enum StorageTo {
    Keep,
    Put(PathBuf),
    /// Taken away (a backup made when there was none, restored whole).
    Remove,
}

/// The saves and the storage as they are (None: the folder is not there).
type Live = (Option<Files>, Option<Files>);

fn live(dir: &Path) -> R<Live> {
    let one = |p: &Path| -> R<Option<Files>> {
        if there(p) {
            files_of(p, &[]).map(Some).map_err(|e| e.to_string())
        } else {
            Ok(None)
        }
    };
    Ok((one(&dir.join("saves"))?, one(&dir.join("storage"))?))
}

#[cfg(test)]
thread_local! {
    /// Tests: run right after the backup of a change is made (the game saving meanwhile).
    pub(crate) static AFTER_BACKUP: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

fn after_backup() {
    #[cfg(test)]
    AFTER_BACKUP.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f()
        }
    });
}

#[cfg(test)]
thread_local! {
    /// Tests: run right after the journal of a change is written, before its first rename (the game saving then).
    pub(crate) static BEFORE_RENAMES: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

fn before_renames() {
    #[cfg(test)]
    BEFORE_RENAMES.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f()
        }
    });
}

/// Puts `saves` in place of the title's (and the storage as `storage` says), the ones there now kept as a backup
/// first. `expect` is what the preview read: the saves must still be exactly that when the backup is made and again
/// right before the first rename, and `busy` must still let it run (the game, a benchmark), else nothing is done.
/// The id of the backup made (restoring it undoes the change).
#[allow(clippy::too_many_arguments)]
fn put_in_place(
    _lock: &Lock,
    root: &Path,
    title_id: &str,
    saves: &Path,
    storage: &StorageTo,
    note: &str,
    expect: &Live,
    busy: &dyn Fn() -> R<()>,
) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let unchanged = || -> R<()> {
        busy()?;
        if live(&dir)? != *expect {
            return Err(tr!("saves.changed_meanwhile"));
        }
        Ok(())
    };
    unchanged()?;
    let with_storage = *storage != StorageTo::Keep;
    let kept = backup_now(root, title_id, note, with_storage)?;
    after_backup();
    // (Renamed out of the list first: cut short, what is left is a part [`tidy`] removes, never a backup that
    // reads as damaged.)
    let drop_backup = || {
        if let Some(id) = &kept {
            let b = dir.join("backups");
            let part = b.join(format!("{id}.vicity-part"));
            let _ = mv(&b.join(id), &part).and_then(|()| rm_tree(&part));
        }
    };
    // The backup holds exactly what the preview read.
    if let Some(id) = &kept {
        let b = dir.join("backups").join(id);
        let mut skip = BESIDE.to_vec();
        skip.push("storage");
        let got = files_of(&b, &skip).and_then(|s| Ok((s, files_of(&b.join("storage"), &[])?)));
        let want = (
            expect.0.clone().unwrap_or_default(),
            expect.1.clone().unwrap_or_default(),
        );
        let same = got.is_ok_and(|(s, st)| s == want.0 && (!with_storage || st == want.1));
        if !same {
            drop_backup();
            return Err(tr!("saves.changed_meanwhile"));
        }
    }
    let aside = free_id(&dir.join("backups"), &[kept.as_deref().unwrap_or("")]);
    let mut parts: Vec<(&str, Option<&Path>)> = vec![("saves", Some(saves))];
    match storage {
        StorageTo::Keep => {}
        StorageTo::Put(p) => parts.push(("storage", Some(p))),
        StorageTo::Remove => parts.push(("storage", None)),
    }
    match swap(
        &dir,
        &parts,
        kept.as_deref().unwrap_or(""),
        &aside,
        &unchanged,
        expect,
    ) {
        Ok(()) => Ok(kept),
        Err((e, Cut::Undone)) => {
            drop_backup();
            let what = tr!("saves.not_put_in_place", error = e);
            Err(tr!("saves.undo.as_they_were", what = what))
        }
        Err((e, Cut::Pending)) => {
            let what = tr!("saves.not_put_in_place", error = e);
            Err(tr!("saves.undo.pending", what = what))
        }
    }
}

/// How a change that failed left the folders.
enum Cut {
    /// As they were.
    Undone,
    /// Cut short: [`recover`] finishes undoing it before the saves are used again.
    Pending,
}

/// Puts each part's new folder in place (`None`: takes the part away) with a journal [`recover`] finishes or undoes
/// after a crash. `check` runs once the new folders are written, right before the journal and the first rename;
/// after the renames, what was set aside must still be `expect` (a save written meanwhile, through a file the game
/// held open, is in it), else the change is undone.
fn swap(
    dir: &Path,
    parts: &[(&str, Option<&Path>)],
    backup: &str,
    aside: &str,
    check: &dyn Fn() -> R<()>,
    expect: &Live,
) -> Result<(), (String, Cut)> {
    let undone = |e: String| {
        for (n, _) in parts {
            let _ = rm_tree(&dir.join(aside_name(n, "new")));
        }
        let _ = rm_file(&dir.join(JOURNAL).with_extension("vicity-part"));
        (e, Cut::Undone)
    };
    // 1. The new folders, beside the ones in use under names nothing reads.
    for (n, from) in parts {
        if ["old", "undone"]
            .iter()
            .any(|w| there(&dir.join(aside_name(n, w))))
        {
            return Err((tr!("saves.interrupted"), Cut::Undone));
        }
        if let Some(from) = from {
            let new = dir.join(aside_name(n, "new"));
            rm_tree(&new)
                .and_then(|()| copy_synced(from, &new))
                .map_err(|e| undone(e.to_string()))?;
        }
    }
    // 2. Nothing changed meanwhile (the game, another program), else nothing is done.
    check().map_err(&undone)?;
    // 3. The journal, then the renames, then the journal again.
    let mut j = Journal {
        version: JOURNAL_VERSION,
        phase: "prepared".to_owned(),
        parts: parts
            .iter()
            .map(|(n, from)| JPart {
                name: (*n).to_owned(),
                had: there(&dir.join(n)),
                put: from.is_some(),
            })
            .collect(),
        backup: backup.to_owned(),
        aside: aside.to_owned(),
    };
    write_journal(dir, &j).map_err(|e| undone(e.to_string()))?;
    before_renames();
    let renamed = (|| -> io::Result<bool> {
        for (n, from) in parts {
            let cur = dir.join(n);
            if there(&cur) {
                mv(&cur, &dir.join(aside_name(n, "old")))?;
            }
            if from.is_some() {
                mv(&dir.join(aside_name(n, "new")), &cur)?;
            }
        }
        // What was set aside is exactly what the preview read: else (written to after the last check) it is put
        // back, as it is now.
        let same = parts.iter().all(|(n, _)| {
            let want = if *n == "saves" { &expect.0 } else { &expect.1 };
            let old = dir.join(aside_name(n, "old"));
            match want {
                None => !there(&old),
                Some(w) => files_of(&old, &[]).is_ok_and(|got| got == *w),
            }
        });
        if !same {
            return Ok(false);
        }
        j.phase = "committed".to_owned();
        write_journal(dir, &j)?;
        Ok(true)
    })();
    if let Ok(false) = renamed {
        let e = tr!("saves.changed_meanwhile");
        return match recover_how(dir) {
            Ok(Recovered::RolledBack) => Err((e, Cut::Undone)),
            _ => Err((e, Cut::Pending)),
        };
    }
    if let Err(e) = renamed {
        // Undone now when it can be (an error); else (the launcher is closing) by the next recover. (A journal that
        // reached "committed" all the same is finished: the change is done.)
        return match recover_how(dir) {
            Ok(Recovered::Finished) => Ok(()),
            Ok(_) => Err((e.to_string(), Cut::Undone)),
            Err(_) => Err((e.to_string(), Cut::Pending)),
        };
    }
    // 4. Done: what was set aside is removed (it is in the backup), then the journal. Cut short, the next recover
    // finishes it.
    let _ = recover(dir);
    Ok(())
}

/// Whether a change of the saves was cut short (the launcher closed or crashed in it): [`recover`] finishes it.
pub fn interrupted(root: &Path, title_id: &str) -> bool {
    pending_in(&title_dir(root, title_id))
}

/// A title's data folder with signs of a change cut short.
fn pending_in(dir: &Path) -> bool {
    there(&dir.join(JOURNAL))
        || there(&dir.join(JOURNAL).with_extension("vicity-part"))
        || ["saves", "storage"].iter().any(|n| {
            ["new", "old", "undone"]
                .iter()
                .any(|w| there(&dir.join(aside_name(n, w))))
        })
}

/// [`recover`] for an install's title, under the [`lock`] the caller holds (Tune, the Benchmark).
pub fn recover_under(_lock: &Lock, root: &Path, title_id: &str) -> R<()> {
    recover(&title_dir(root, title_id))
}

/// [`recover`] for an install's title, under the [`lock`].
pub fn recover_title(root: &Path, title_id: &str) -> R<()> {
    if !interrupted(root, title_id) {
        return Ok(());
    }
    let _lock = lock(root, title_id)?;
    recover(&title_dir(root, title_id))
}

/// Finishes or undoes a change of the saves that was cut short, from its journal: "committed" is finished (what was
/// set aside is removed, being in the change's backup), "prepared" is undone (the folders as they were put back;
/// what the change had put in place is kept as a backup). With no journal: new folders never swapped in are
/// dropped, and a folder set aside is put back, or kept as a backup when another is in its place. A journal that
/// cannot be read stops it, touching nothing. Each step can be cut short and the whole run again.
pub fn recover(dir: &Path) -> R<()> {
    recover_how(dir).map(drop)
}

/// Which way [`recover`] went.
enum Recovered {
    /// No journal: leftovers tidied.
    Tidied,
    /// A committed change finished.
    Finished,
    /// A prepared change undone.
    RolledBack,
}

fn recover_how(dir: &Path) -> R<Recovered> {
    let j = read_journal(dir).map_err(|e| tr!("saves.journal_bad", error = e))?;
    let how = match &j {
        Some(j) if j.phase == "committed" => finish(dir, j).map(|()| Recovered::Finished),
        Some(j) => roll_back(dir, j).map(|()| Recovered::RolledBack),
        None => tidy(dir).map(|()| Recovered::Tidied),
    };
    how.and_then(|h| {
        rm_file(&dir.join(JOURNAL))?;
        rm_file(&dir.join(JOURNAL).with_extension("vicity-part"))?;
        Ok(h)
    })
    .map_err(|e| tr!("saves.recover_failed", error = e))
}

fn unclear(n: &str) -> io::Error {
    io::Error::other(tr!("saves.unclear", name = n))
}

/// A committed change: every new folder is in place; what was set aside goes only when the change's backup holds
/// exactly it (a save written after the last check, or a backup changed since, keeps it, as a backup).
fn finish(dir: &Path, j: &Journal) -> io::Result<()> {
    let b = dir.join("backups").join(&j.backup);
    // The backup still holds every file its list names, and nothing else.
    let intact =
        j.backup.is_empty() || listed(&b).is_ok_and(|l| l.is_some_and(|l| l.origin == "manifest"));
    for p in &j.parts {
        let n = p.name.as_str();
        let (cur, old, new) = (
            dir.join(n),
            dir.join(aside_name(n, "old")),
            dir.join(aside_name(n, "new")),
        );
        if p.put && !there(&cur) {
            return Err(unclear(n));
        }
        rm_tree(&new)?;
        if !there(&old) {
            continue;
        }
        let want = if j.backup.is_empty() {
            Some(Files::new())
        } else if !intact {
            None
        } else if n == "saves" {
            let mut skip = BESIDE.to_vec();
            skip.push("storage");
            files_of(&b, &skip).ok()
        } else {
            files_of(&b.join("storage"), &[]).ok()
        };
        if want.is_some_and(|w| files_of(&old, &[]).is_ok_and(|got| got == w)) {
            rm_tree(&old)?;
        } else {
            let undone = dir.join(aside_name(n, "undone"));
            if there(&undone) {
                return Err(unclear(n));
            }
            mv(&old, &undone)?;
        }
    }
    keep_aside(dir, &j.aside, NOTE_UNDONE)
}

/// A prepared change: each part as it was. A folder the change had put in place is kept aside (then as a backup),
/// never removed.
fn roll_back(dir: &Path, j: &Journal) -> io::Result<()> {
    for p in &j.parts {
        let n = p.name.as_str();
        let (cur, old, new, undone) = (
            dir.join(n),
            dir.join(aside_name(n, "old")),
            dir.join(aside_name(n, "new")),
            dir.join(aside_name(n, "undone")),
        );
        match (p.had, there(&cur), there(&old)) {
            // As it was: never moved, or put back already.
            (true, true, false) | (false, false, false) => {}
            // Set aside, nothing in its place: put back.
            (true, false, true) => mv(&old, &cur)?,
            // The new one in place, the old one aside: the new one kept aside, the old one put back.
            (true, true, true) if p.put && !there(&undone) => {
                mv(&cur, &undone)?;
                mv(&old, &cur)?;
            }
            // Put in place where there was none: kept aside.
            (false, true, false) if p.put && !there(&new) && !there(&undone) => mv(&cur, &undone)?,
            _ => return Err(unclear(n)),
        }
        rm_tree(&new)?;
    }
    keep_aside(dir, &j.aside, NOTE_UNDONE)
}

/// The newest of the backups here (`backups\yyyyMMdd-HHmmss`).
fn newest_backup(dir: &Path) -> Option<PathBuf> {
    let mut ids: Vec<String> = fs::read_dir(dir.join("backups"))
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_stamp(n))
        .collect();
    ids.sort();
    ids.pop().map(|id| dir.join("backups").join(id))
}

/// No journal: a crash before it was written (new folders only), or a change of the launcher released before this
/// one, which set the saves (then the storage) aside as `.vicity-old`, copied the new ones in, then removed the
/// saves set aside, then the storage (a failed removal was ignored). Taken as a pair, never one without the other:
/// - the saves set aside are there, every folder set aside is exactly what that change backed up (the newest backup,
///   with its note) and nothing in the saves or storage in use was written since that backup was made (the files the
///   change copied in keep their older times): the change was cut short, or done and never played on; what was set
///   aside goes back, and what is in its place is kept as a backup;
/// - that put back, cut short after the saves: the storage goes back too;
/// - only the storage is set aside (cut short after the saves set aside were removed): the change was whole, so the
///   saves and storage in place stay together, and the storage set aside is kept as a backup;
/// - anything else (a change done and played on since, whose clean-up failed, among others) is not clear: nothing is
///   touched, and why is said.
fn tidy(dir: &Path) -> io::Result<()> {
    for n in ["saves", "storage"] {
        rm_tree(&dir.join(aside_name(n, "new")))?;
    }
    let old = |n: &str| dir.join(aside_name(n, "old"));
    let olds: Vec<&str> = ["saves", "storage"]
        .into_iter()
        .filter(|n| there(&old(n)))
        .collect();
    if !olds.is_empty() {
        let backed_up = |n: &str| {
            let Some(b) = newest_backup(dir) else {
                return false;
            };
            let want = if n == "saves" {
                let mut skip = BESIDE.to_vec();
                skip.push("storage");
                files_of(&b, &skip)
            } else {
                files_of(&b.join("storage"), &[])
            };
            want.is_ok_and(|w| files_of(&old(n), &[]).is_ok_and(|got| got == w))
        };
        let undone = |n: &str| dir.join(aside_name(n, "undone"));
        // The released launcher set the saves aside first and, its change done, removed them first: with its saves
        // set aside still there the change may not be whole, and is undone (if all it set aside is in its backup).
        // Its storage alone set aside: the change was whole, and its saves and storage stay together.
        let legacy_unclear =
            || io::Error::other(tr!("saves.legacy_unclear", folder = dir.display()));
        // Nothing written to the saves or storage in use since that change's backup was made.
        let untouched = || {
            let Some(b) = newest_backup(dir) else {
                return false;
            };
            let Ok(began) = fs::metadata(b.join(NOTE)).and_then(|m| m.modified()) else {
                return false;
            };
            ["saves", "storage"]
                .iter()
                .all(|n| newest_write(&dir.join(n)).is_ok_and(|t| t.is_none_or(|t| t <= began)))
        };
        let in_use_backed_up = || {
            let Some(b) = newest_backup(dir) else {
                return false;
            };
            let mut skip = BESIDE.to_vec();
            skip.push("storage");
            files_of(&b, &skip)
                .is_ok_and(|w| files_of(&dir.join("saves"), &[]).is_ok_and(|got| got == w))
        };
        if olds.contains(&"saves") {
            if !olds.iter().all(|n| backed_up(n)) || !untouched() {
                return Err(legacy_unclear());
            }
            for n in &olds {
                let cur = dir.join(n);
                if there(&cur) {
                    if there(&undone(n)) {
                        return Err(unclear(n));
                    }
                    mv(&cur, &undone(n))?;
                }
                mv(&old(n), &cur)?;
            }
        } else if there(&undone("saves")) {
            // The saves put back, then cut short: the storage goes back with them.
            if there(&undone("storage")) || !backed_up("storage") || !in_use_backed_up() {
                return Err(legacy_unclear());
            }
            if there(&dir.join("storage")) {
                mv(&dir.join("storage"), &undone("storage"))?;
            }
            mv(&old("storage"), &dir.join("storage"))?;
        } else if !there(&undone("storage")) {
            mv(&old("storage"), &undone("storage"))?;
        } else {
            return Err(legacy_unclear());
        }
    }
    // Backups never finished.
    if let Ok(rd) = fs::read_dir(dir.join("backups")) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".vicity-part") {
                rm_tree(&e.path())?;
            }
        }
    }
    if ["saves", "storage"]
        .iter()
        .any(|n| there(&dir.join(aside_name(n, "undone"))))
    {
        keep_aside(dir, &free_id(&dir.join("backups"), &[]), NOTE_UNDONE)?;
    }
    Ok(())
}

/// The time of the newest write under `p` (`None`: nothing there); an error at a link.
fn newest_write(p: &Path) -> io::Result<Option<std::time::SystemTime>> {
    if !there(p) {
        return Ok(None);
    }
    let m = fs::symlink_metadata(p)?;
    if m.file_type().is_symlink() {
        return Err(io::Error::other(tr!("saves.link", path = p.display())));
    }
    if m.is_file() {
        return m.modified().map(Some);
    }
    let mut newest = None;
    for e in fs::read_dir(p)? {
        newest = newest.max(newest_write(&e?.path())?);
    }
    Ok(newest)
}

/// What was kept aside (`saves.vicity-undone`, `storage.vicity-undone`) made the backup `id`, with its note and
/// manifest. Run again after a cut, it goes on where it stopped.
fn keep_aside(dir: &Path, id: &str, note: &str) -> io::Result<()> {
    let to = dir.join("backups").join(id);
    let saves = dir.join(aside_name("saves", "undone"));
    let storage = dir.join(aside_name("storage", "undone"));
    let started = there(&to) && !there(&to.join(MANIFEST));
    if !there(&saves) && !there(&storage) && !started {
        return Ok(());
    }
    if there(&saves) {
        if there(&to) {
            return Err(unclear("saves"));
        }
        mkdir(&dir.join("backups"))?;
        mv(&saves, &to)?;
    }
    if there(&storage) {
        if there(&to.join("storage")) {
            return Err(unclear("storage"));
        }
        mkdir(&to)?;
        mv(&storage, &to.join("storage"))?;
    }
    // (A link kept aside is kept as it is, the link itself: nothing is read through it, so it has no list, and
    // restoring it needs the second confirmation.)
    if holds_link(&to) {
        return Ok(());
    }
    write_synced(&to.join(NOTE), note.as_bytes())?;
    let kept = if to.join("storage").is_dir() {
        STORAGE_PRESENT
    } else {
        ""
    };
    write_manifest(&to, kept)
}

/// Every file under `dir` (`/`-separated, with its size and SHA-256), as a backup's manifest lists them. A missing
/// folder has none; a link in it is an error.
pub(crate) fn listing(dir: &Path) -> io::Result<BTreeMap<String, (u64, String)>> {
    files_of(dir, &[])
}

/// A folder of the launcher's own holding saves and the game's storage (Tune's runs, an earlier Tune's copy) made a
/// backup of the title's folder `dir`, by renames: `saves` at its top, `storage` in `storage`, the note, and the
/// manifest. `folder` is "auto-backups" (the id `save-<stamp>`) or "backups" (`<stamp>`). Nothing is copied or
/// deleted, and nothing of the title's own saves is touched. Its id; None when neither folder is there.
pub(crate) fn keep_moved(
    dir: &Path,
    folder: &str,
    saves: &Path,
    storage: &Path,
    note: &str,
) -> io::Result<Option<String>> {
    let is_dir =
        |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    let (s, st) = (is_dir(saves), is_dir(storage));
    if !s && !st {
        return Ok(None);
    }
    if s && let Some(n) = reserved_in(saves) {
        return Err(io::Error::other(tr!("saves.reserved_name", name = n)));
    }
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
    mkdir(&base)?;
    if s {
        mv(saves, &to)?;
    } else {
        step()?;
        fs::create_dir(&to)?;
    }
    if st {
        mv(storage, &to.join("storage"))?;
    }
    if !note.is_empty() {
        write_synced(&to.join(NOTE), note.as_bytes())?;
    }
    // (A link in it is kept as it is, the link itself: nothing is read through it, so it has no list.)
    if !holds_link(&to) {
        write_manifest(&to, if st { STORAGE_PRESENT } else { "" })?;
    }
    Ok(Some(name))
}

// ---------- restore and import: a preview first, then the same plan applied ----------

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

/// What a restore or an import would change, read only. `token` names exactly this (the source, its list, the
/// install, the saves now and after): applying it with another is refused.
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
    /// Every one of those files (missing or different first; its list first when that cannot be trusted): the
    /// window shows them all before the second confirmation.
    pub problems: Vec<String>,
    /// Its list of files cannot be read, or says what its files contradict (the storage it names): nothing in it
    /// can be confirmed.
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

/// The most a zip or a folder of saves picked for an import may hold (saves are 0.5 to 2 MB a slot).
const IMPORT_UNPACKED: u64 = 1 << 30;
const IMPORT_ENTRIES: usize = 4096;

/// A source copied out (nothing is read from it again), as saves to put in place.
struct Staged {
    _tmp: TempDir,
    saves: PathBuf,
    storage: StorageTo,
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

fn standard_container(saves: &Path, title_id: &str) -> PathBuf {
    saves.join(USER).join(format!(
        "00000000-0000-0000-0000-0000{}",
        title_id.to_ascii_lowercase()
    ))
}

/// A save folder the game reads as it is: its newest version (the one the engine reads; it removes the older ones)
/// has the engine's list naming the container this very folder is for (the engine opens a container at that path
/// only), and a story slot's save there is a save of that slot.
fn slot_reads(d: &Path) -> R<()> {
    let folder = d
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let part = part_of(&folder).unwrap_or_default();
    let unreadable = || tr!("saves.slot_unreadable", folder = folder);
    let v = newest_version(d)
        .filter(|v| v.is_dir() && !is_link(v))
        .ok_or_else(unreadable)?;
    let names = fs::read(v.join(ENGINE_MANIFEST))
        .ok()
        .and_then(|b| engine_names(&b))
        .ok_or_else(unreadable)?;
    if engine_folder(&names[0]) != folder {
        return Err(tr!("saves.slot_identity", folder = folder, name = names[0]));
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
    Ok(())
}

/// `p` under `base`, as the window shows it.
fn shown(p: &Path, base: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

/// The save folders in an unpacked zip or a copied folder that was not made here, put where the title keeps them
/// (`saves\<user>\<container>\`), with the storage beside them. Refused unless it is one clear set of saves: every
/// save folder in one folder and holding what the game reads, at most one storage folder, and that one beside them.
/// A save the game deleted (`...~<hash>.gone`) is not one of the saves.
fn found_saves(inp: &Path, title_id: &str, out: &Path) -> R<StorageTo> {
    let mut dirs = Vec::new();
    container_dirs(inp, 6, &mut dirs);
    if dirs.is_empty() {
        return Err(tr!("saves.no_slots"));
    }
    one_set(&dirs, inp)?;
    let places: BTreeSet<&Path> = dirs.iter().filter_map(|d| d.parent()).collect();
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
    found_storage(inp, places.into_iter().next().unwrap_or(inp))
}

/// Save folders that are one clear set: each slot or profile once, all in one folder, each holding what the game
/// reads.
fn one_set(dirs: &[PathBuf], inp: &Path) -> R<()> {
    // A slot twice (two copies of the saves in it, or two folders of one slot): which one is meant is not clear.
    let mut seen = std::collections::HashSet::new();
    if let Some(d) = dirs.iter().find(|d| {
        let name = d.file_name().unwrap_or_default().to_string_lossy();
        !seen.insert(part_of(&name).unwrap_or_default().to_ascii_lowercase())
    }) {
        return Err(tr!(
            "saves.twice",
            name = d.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    let places: BTreeSet<&Path> = dirs.iter().filter_map(|d| d.parent()).collect();
    if let [a, b, ..] = places.iter().collect::<Vec<_>>()[..] {
        return Err(tr!(
            "saves.two_places",
            a = shown(a, inp),
            b = shown(b, inp)
        ));
    }
    dirs.iter().try_for_each(|d| slot_reads(d))
}

/// The storage folder that goes with saves found in `place`: none, or exactly one beside them.
fn found_storage(inp: &Path, place: &Path) -> R<StorageTo> {
    let mut storage = Vec::new();
    find_named(inp, "storage", 6, &mut storage);
    match &storage[..] {
        [] => Ok(StorageTo::Keep),
        [one] if one.parent().is_some_and(|p| place.starts_with(p)) => {
            Ok(StorageTo::Put(one.clone()))
        }
        [one] => Err(tr!("saves.storage_where", path = shown(one, inp))),
        [a, b, ..] => Err(tr!(
            "saves.storage_twice",
            a = shown(a, inp),
            b = shown(b, inp)
        )),
    }
}

/// Copies `from` to `to` but the top-level names in `skip` (everything below the top is copied).
fn copy_top_except(from: &Path, to: &Path, skip: &[&str]) -> io::Result<()> {
    fs::create_dir_all(to)?;
    let rd = match fs::read_dir(from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    for e in rd {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if skip.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let t = e.file_type()?;
        if t.is_dir() {
            fetch::copy_tree(&e.path(), &to.join(&name), Existing::Replace, &[])?;
        } else if t.is_file() {
            fs::copy(e.path(), to.join(&name))?;
        }
    }
    Ok(())
}

/// A picked folder copied out, at most `max_bytes` in `max_entries` files, links refused, the copies of the saves
/// kept beside them (backups) left out.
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
            let t = e.file_type().map_err(|e| e.to_string())?;
            let name = e.file_name();
            if t.is_symlink() || !(t.is_dir() || t.is_file()) {
                return Err(tr!("saves.link", path = e.path().display()));
            }
            if t.is_dir() && beside_saves(&name.to_string_lossy()) {
                continue;
            }
            left.1 = left.1.checked_sub(1).ok_or_else(&too_big)?;
            if t.is_dir() {
                go(&e.path(), &to.join(&name), left, top)?;
                continue;
            }
            let len = e.metadata().map_err(|e| e.to_string())?.len();
            left.0 = left.0.checked_sub(len).ok_or_else(&too_big)?;
            fs::copy(e.path(), to.join(&name)).map_err(|e| format!("{}: {e}", from.display()))?;
        }
        Ok(())
    }
    go(from, to, &mut (max_bytes, max_entries), from)
}

/// A folder made here (a backup, an export) checked against its manifest: how it is laid out, what it says of the
/// storage, origin, files listed, those missing or different, files not listed. None when it has no manifest.
struct Listed {
    layout: String,
    storage: String,
    origin: &'static str,
    checked: usize,
    differ: Vec<String>,
    extra: Vec<String>,
    /// The list cannot be read, or contradicts itself.
    list_bad: bool,
}

/// A list that says what its own files contradict: a backup with storage in it that says there was none, or the
/// other way round (written here, the two always agree), or an export with storage in it (an export never has).
fn contradicts(m: &Manifest) -> bool {
    let has = m.files.iter().any(|e| e.path.starts_with("storage/"));
    let scoped = m.scope.iter().any(|s| s == "storage");
    if m.layout == "export" {
        return has || scoped || !m.storage.is_empty();
    }
    scoped != (m.storage == STORAGE_PRESENT) || (has && !scoped)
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
                storage: m.storage,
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
            storage: String::new(),
        }),
    })
}

/// The saves of a folder in a manifest's layout, copied to `out` (everything but the storage beside them, which is
/// returned). The storage is taken away only as a list confirmed whole says (`verified`): never on a list that cannot
/// be trusted.
fn laid_out(dir: &Path, layout: &str, storage: &str, verified: bool, out: &Path) -> R<StorageTo> {
    let copied = if layout == "export" {
        copy_top_except(&dir.join("saves"), out, &[])
    } else {
        let mut skip = BESIDE.to_vec();
        skip.push("storage");
        copy_top_except(dir, out, &skip)
    };
    copied.map_err(|e| e.to_string())?;
    let st = dir.join("storage");
    Ok(match storage {
        STORAGE_ABSENT if verified => StorageTo::Remove,
        _ if st.is_dir() => StorageTo::Put(st),
        _ => StorageTo::Keep,
    })
}

fn stage(root: &Path, title_id: &str, src: &Source, local: Option<&Path>) -> R<Staged> {
    let tmp = TempDir::new("stage")?;
    let saves = tmp.join("saves");
    let raw = tmp.join("in");
    let mut origin = "found";
    let (mut checked, mut differ, mut extra, mut list_bad) = (0, Vec::new(), Vec::new(), false);
    let mut from = String::new();
    let mut take = |l: Listed, saves: &Path| -> R<StorageTo> {
        (origin, checked, differ, extra, list_bad) =
            (l.origin, l.checked, l.differ, l.extra, l.list_bad);
        laid_out(&raw, &l.layout, &l.storage, l.origin == "manifest", saves)
    };
    let (storage, note) = match src {
        Source::Backup { kind, id } => {
            let dir = backup_dir(root, title_id, kind, id)?;
            // Copied out first: the backup made of the saves now could otherwise replace it (Play's keep only 3).
            fetch::copy_tree(&dir, &raw, Existing::Replace, &[])
                .map_err(|e| tr!("saves.backup_unreadable", error = e))?;
            let storage = match listed(&raw)? {
                Some(l) => take(l, &saves)?,
                None => {
                    origin = "legacy";
                    laid_out(&raw, "backup", "", false, &saves)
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
                    one_set(&dirs, &saves)?;
                    // (Taking the storage away is an Undo's, of a backup made here.)
                    if st == StorageTo::Remove {
                        StorageTo::Keep
                    } else {
                        st
                    }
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
                if pending_in(&data) {
                    Err(tr!("saves.other_interrupted", from = o.from))
                } else {
                    Ok(())
                }
            };
            whole()?;
            if let Some(p) = linked(&data) {
                return Err(tr!("saves.linked", path = p.display()));
            }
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
            // As any other source: one clear set of saves, each as the game reads it.
            let mut dirs = Vec::new();
            container_dirs(&saves, 6, &mut dirs);
            if dirs.is_empty() {
                return Err(tr!("saves.no_slots"));
            }
            one_set(&dirs, &saves)?;
            let storage = if o.storage {
                StorageTo::Put(raw.join("storage"))
            } else {
                StorageTo::Keep
            };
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
    storage: StorageTo,
    /// The saves and storage the plan was worked out from.
    live: Live,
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
    if interrupted(root, title_id) {
        return Err(tr!("saves.interrupted"));
    }
    let staged = stage(root, title_id, src, local)?;
    let theirs = containers(&staged.saves);
    // A preset has the story's slots only: its own profile is taken when it has one, else the player's stays.
    let mode = match src {
        Source::Preset { .. } if PROFILES.iter().any(|p| theirs.contains_key(*p)) => Mode::Full,
        Source::Preset { .. } => Mode::Story,
        _ => mode,
    };
    let dir = title_dir(root, title_id);
    // Saves kept through a link (a junction to another drive, a cloud folder): never changed here.
    if let Some(p) = linked(&dir) {
        return Err(tr!("saves.linked", path = p.display()));
    }
    let cur = dir.join("saves");
    let live_now = live(&dir)?;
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
            // (A backup restored whole is exactly what was there, saves or none: the storage alone, too. One with
            // neither, nothing at all, is refused: it would take every save away.)
            let storage_only = matches!(src, Source::Backup { .. })
                && matches!(&staged.storage, StorageTo::Put(s) if files_of(s, &[]).is_ok_and(|f| !f.is_empty()));
            if theirs.is_empty() && !storage_only {
                return Err(tr!("saves.no_slots"));
            }
            (staged.saves.clone(), staged.storage.clone())
        }
        Mode::Story => {
            let new = slot_parts(&theirs);
            if new.is_empty() {
                return Err(tr!("saves.no_slots"));
            }
            for d in &new {
                slot_reads(d)?;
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
            (r, StorageTo::Keep)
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
            slot_reads(&pick)?;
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
            (r, StorageTo::Keep)
        }
    };
    let before = parts(&cur)?;
    let after = parts(&saves)?;
    let st_before = live_now.1.clone().unwrap_or_default();
    let st_after = match &storage {
        StorageTo::Keep => None,
        StorageTo::Put(s) => Some(files_of(s, &[]).map_err(|e| e.to_string())?),
        StorageTo::Remove => Some(Files::new()),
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
    let storage = if changing(&storage_part.action) {
        storage
    } else {
        StorageTo::Keep
    };
    // The token: the source and what its list says, the install, the saves and storage now, what they become, and
    // how.
    let token: String = {
        // (Not resolved on disk: a fresh install's folder is made by the change itself.)
        let place = std::path::absolute(root)
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string();
        let body = serde_json::to_vec(&(
            (&mode, slot, src, place, title_id),
            (
                staged.origin,
                staged.checked,
                &staged.differ,
                &staged.extra,
                staged.list_bad,
            ),
            (&before, &after, &st_before, &st_after),
            (live_now.0.is_some(), live_now.1.is_some()),
        ))
        .unwrap_or_default();
        let mut h = Sha256::new();
        h.update(&body);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    };
    let problems = staged
        .list_bad
        .then(|| MANIFEST.to_owned())
        .into_iter()
        .chain(staged.differ.iter().cloned())
        .chain(staged.extra.iter().cloned())
        .collect();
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
        backup: !before.is_empty() || (storage != StorageTo::Keep && !st_before.is_empty()),
        warnings,
    };
    Ok(Prepared {
        plan,
        saves,
        storage,
        live: live_now,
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

/// Applies the plan `token` names, under the [`lock`] for all of it: an interrupted change finished first, the plan
/// worked out again and refused when anything changed since the preview, or when it cannot be confirmed complete
/// and `ack` (the second confirmation) is not given. `busy` says why the saves may not be changed now (the game, a
/// benchmark); it is asked again right before the swap. The saves there now are kept as a backup first.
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
    recover(&title_dir(root, title_id))?;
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
    let backup = put_in_place(
        &lock, root, title_id, &p.saves, &p.storage, p.note, &p.live, busy,
    )?;
    Ok(Applied {
        backup,
        changes: p.plan.changes,
    })
}

/// Play: `saves` (composed from the saves there and the bundled save) put in place of the title's, with the
/// storage when given, the ones there now kept as a backup (listed under the backups: restoring it undoes this).
/// Under the `lock` Play holds.
pub(crate) fn put_for_play(
    lock: &Lock,
    root: &Path,
    title_id: &str,
    saves: &Path,
    storage: Option<&Path>,
) -> R<Option<String>> {
    let dir = title_dir(root, title_id);
    let expect = live(&dir)?;
    let storage = storage.map_or(StorageTo::Keep, |s| StorageTo::Put(s.to_path_buf()));
    put_in_place(
        lock,
        root,
        title_id,
        saves,
        &storage,
        NOTE_BUNDLED,
        &expect,
        &|| Ok(()),
    )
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
    // (One whose saves are set aside in a change cut short is that install's, too: the import says so.)
    cands.into_iter().find(|c| {
        (c.join("saves").is_dir() || pending_in(c))
            && fs::canonicalize(c).is_ok_and(|c| mine.as_ref() != Some(&c))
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
    if interrupted(root, title_id) {
        return Err(tr!("saves.interrupted"));
    }
    let saves = title_dir(root, title_id).join("saves");
    let mut files = Vec::new();
    walk(&saves, &mut files).map_err(|e| tr!("saves.export_unreadable", error = e))?;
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
        let m = manifest_of(&listed, "export", vec!["saves".to_owned()], "");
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

/// Every file under `dir`; a folder that cannot be read, or a link, is an error (an export never leaves one out).
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let rd = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    for e in rd {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            walk(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        } else {
            return Err(io::Error::other(tr!(
                "saves.link",
                path = e.path().display()
            )));
        }
    }
    Ok(())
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
            .join(engine_folder(slot))
            .join(format!("v{v}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("0"), raw).unwrap();
        fs::write(d.join(ENGINE_MANIFEST), eman(slot)).unwrap();
    }

    /// The engine's list of a container version: its name, no display name, one blob.
    fn eman(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for s in [name, "", "data"] {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    /// The hash part of the folder the engine keeps the container `name` in.
    fn hash_of(name: &str) -> String {
        engine_folder(name).split_once('~').unwrap().1.to_owned()
    }

    /// The engine's list beside a save at `.../<name>~<hash>/v<N>/0`, as the engine writes it (named for `<name>`).
    fn manifest_for(path: &str) -> Option<(String, Vec<u8>)> {
        let (dir, file) = path.rsplit_once('/')?;
        let (folder_path, v) = dir.rsplit_once('/')?;
        let folder = folder_path.rsplit('/').next()?;
        let ok = file == "0"
            && v.strip_prefix('v')
                .is_some_and(|n| n.parse::<u32>().is_ok());
        let (name, _) = folder.split_once('~')?;
        ok.then(|| (format!("{dir}/{ENGINE_MANIFEST}"), eman(name)))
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
        let a = apply_t(root, tid, src, mode, slot, &p.token, local)?;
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
        // (Five saves, each with the engine's list beside it.)
        assert_eq!(
            (p.origin.as_str(), p.checked, p.differ),
            ("manifest", 10, 0)
        );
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
        let done = apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap();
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
        apply_t(&c, TID, &path_src(&plain), Mode::Full, None, &p.token, None).unwrap();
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
        let done = apply_t(&b, TID, &src, Mode::Story, None, &p.token, None).unwrap();
        assert_eq!(titles(&b), ["(Autosave) A", "A one", "A two"]);
        let c = standard_container(&saves, TID);
        let read = |n: &str| fs::read(c.join(engine_folder(n)).join("v1").join("0")).unwrap();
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
        apply_t(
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
        apply_t(&b, TID, &src, Mode::Slot, Some("SARC0002"), &p.token, None).unwrap();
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
        let e = apply_t(&b, TID, &src, Mode::Story, None, &p.token, None).unwrap_err();
        assert_eq!(e, tr!("saves.plan_stale"));
        assert_eq!(snap(&b), now);
        assert!(list(&b, TID).backups.is_empty());
        // Another mode than the one previewed is refused too.
        let p = plan(&b, TID, &src, Mode::Story, None, None).unwrap();
        assert!(apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).is_err());
        assert_eq!(snap(&b), now);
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
            ("manifest", 10, 0, 0)
        );
        // A file changed in the backup: it is not called whole.
        let f = standard_container(&bk, TID)
            .join(engine_folder("Player"))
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
        walk(dir, &mut files).unwrap();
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
        let read = |d: &Path, n: &str| fs::read(d.join(engine_folder(n)).join("v1").join("0"));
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

    // ---------- revision 2: the review's replay cases ----------

    fn rec(dir: &Path) -> bool {
        recover(dir).is_ok()
    }

    fn with_storage(root: &Path, tag: &str) {
        let s = title(root).join("storage");
        fs::create_dir_all(&s).unwrap();
        fs::write(s.join("s.bin"), format!("storage {tag}")).unwrap();
    }

    fn state(root: &Path) -> (Files, Files) {
        (
            snap(&title(root).join("saves")),
            snap(&title(root).join("storage")),
        )
    }

    /// A zip of `entries`, each save in it with the engine's list beside it (as the engine writes saves).
    fn zip_entries(to: &Path, entries: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(fs::File::create(to).unwrap());
        let mut all: Vec<(String, Vec<u8>)> = entries
            .iter()
            .map(|(n, b)| ((*n).to_owned(), b.to_vec()))
            .collect();
        for (n, _) in entries {
            if let Some(m) = manifest_for(n).filter(|m| !all.iter().any(|a| a.0 == m.0)) {
                all.push(m);
            }
        }
        for (n, b) in all {
            z.start_file(n, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&b).unwrap();
        }
        z.finish().unwrap();
    }

    fn slot_file(slot: &str, hash: &str) -> String {
        format!("saves/{USER}/00000000-0000-0000-0000-00007952987a/{slot}~{hash}/v1/0")
    }

    #[test]
    fn r2_an_interrupted_rollback_never_loses_the_original() {
        let t = TempDir::new("r2-rollback").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        // Two rollbacks cut short, as the review replayed them: the storage put back and the new saves still in
        // place, and the new saves taken away with the old ones not back yet.
        for saves_in_place in [true, false] {
            let b = t.join(format!("b{saves_in_place}"));
            fixture(&title(&b).join("saves"), "B");
            with_storage(&b, "B");
            let original = state(&b);
            let dir = title(&b);
            fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
            if saves_in_place {
                fetch::copy_tree(
                    &title(&a).join("saves"),
                    &dir.join("saves"),
                    Existing::Replace,
                    &[],
                )
                .unwrap();
            }
            test_journal_prepared(&dir, &[("saves", true), ("storage", true)]);
            assert!(interrupted(&b, TID));
            rec(&dir);
            assert_eq!(state(&b), original, "new saves in place: {saves_in_place}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn r2_a_journal_that_cannot_be_read_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("r2-journal").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let original = snap(&title(&b).join("saves"));
        let dir = title(&b);
        // Cut short with the new saves in place and the old ones set aside.
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
        fetch::copy_tree(
            &title(&a).join("saves"),
            &dir.join("saves"),
            Existing::Replace,
            &[],
        )
        .unwrap();
        test_journal_prepared(&dir, &[("saves", true)]);
        let look = |dir: &Path| {
            (
                snap(&dir.join("saves")),
                snap(&dir.join(aside_name("saves", "old"))),
            )
        };
        let before = look(&dir);
        {
            // Held open by another program (a scanner): it cannot be read, so nothing may be guessed.
            let _held = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(dir.join(JOURNAL))
                .unwrap();
            assert!(!rec(&dir));
            assert_eq!(look(&dir), before);
        }
        let good = fs::read(dir.join(JOURNAL)).unwrap();
        fs::write(dir.join(JOURNAL), b"{").unwrap();
        assert!(!rec(&dir));
        assert_eq!(look(&dir), before);
        assert!(interrupted(&b, TID));
        fs::write(dir.join(JOURNAL), good).unwrap();
        assert!(rec(&dir));
        assert_eq!(snap(&dir.join("saves")), original);
    }

    #[test]
    fn r2_a_save_written_after_the_backup_stops_the_change() {
        let t = TempDir::new("r2-late").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let src = path_src(&zip);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        let late = standard_container(&title(&b).join("saves"), TID)
            .join(engine_folder("SARC0001"))
            .join("v9");
        let l2 = late.clone();
        AFTER_BACKUP.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::create_dir_all(&l2).unwrap();
                fs::write(l2.join("0"), header("SARC0001", 1, "B late", 12.0, 120)).unwrap();
            }))
        });
        let r = apply_t(&b, TID, &src, Mode::Full, None, &p.token, None);
        AFTER_BACKUP.with(|h| *h.borrow_mut() = None);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(
            fs::read(late.join("0")).unwrap(),
            header("SARC0001", 1, "B late", 12.0, 120)
        );
        assert!(titles(&b).contains(&"B late".to_owned()));
    }

    #[test]
    fn r2_a_source_must_be_one_clear_set_of_saves() {
        let t = TempDir::new("r2-roots").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let before = snap(&b);
        let mk = |name: &str, files: &[(String, Vec<u8>)]| {
            let d = t.join(name);
            for (rel, bytes) in files {
                let p = d.join(rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, bytes).unwrap();
                if let Some((m, b)) = manifest_for(rel) {
                    fs::write(d.join(m), b).unwrap();
                }
            }
            d
        };
        let ok = |s: &str, i: u32| (slot_file(s, &hash_of(s)), header(s, i, s, 1.0, 1));
        let cases: Vec<(&str, PathBuf, Mode)> = vec![
            // Two sets of saves in different folders: they would be merged into one.
            (
                "two roots",
                mk(
                    "roots",
                    &[
                        (format!("x/{}", ok("SARC0001", 1).0), ok("SARC0001", 1).1),
                        (
                            format!("y/{}", slot_file("Player", &hash_of("Player"))),
                            b"p".to_vec(),
                        ),
                    ],
                ),
                Mode::Full,
            ),
            // Two storage folders: which one goes with the saves is not clear.
            (
                "two storages",
                mk(
                    "storages",
                    &[
                        ok("SARC0001", 1),
                        ("storage/s".to_owned(), b"1".to_vec()),
                        ("other/storage/s".to_owned(), b"2".to_vec()),
                    ],
                ),
                Mode::Full,
            ),
            // One slot in two folders side by side: which one is meant is not clear.
            (
                "one slot twice",
                mk(
                    "slottwice",
                    &[
                        ok("SARC0001", 1),
                        (
                            slot_file("SARC0001", "fedcba9876543210"),
                            header("SARC0001", 1, "copy", 1.0, 1),
                        ),
                    ],
                ),
                Mode::Full,
            ),
            // A slot folder with nothing in it: it would clear every story slot here.
            (
                "empty slot",
                mk(
                    "emptyslot",
                    &[(
                        slot_file("SARC0003", &hash_of("SARC0003")).replace("/v1/0", "/readme"),
                        b"".to_vec(),
                    )],
                ),
                Mode::Story,
            ),
            // A slot folder that holds no save the game reads.
            (
                "not a save",
                mk(
                    "notasave",
                    &[(
                        slot_file("SARC0003", &hash_of("SARC0003")),
                        b"junk".to_vec(),
                    )],
                ),
                Mode::Story,
            ),
            // A slot folder holding another slot's save.
            (
                "swapped header",
                mk(
                    "swapped",
                    &[(
                        slot_file("SARC0001", &hash_of("SARC0001")),
                        header("SARC0002", 2, "two", 1.0, 1),
                    )],
                ),
                Mode::Full,
            ),
        ];
        for (what, dir, mode) in cases {
            let r = plan(&b, TID, &path_src(&dir), mode, None, None);
            assert!(r.is_err(), "{what}: {:?}", r.map(|p| p.changes));
        }
        assert_eq!(snap(&b), before);
        // A save the game deleted (`.gone`) is not one of the saves.
        let gone = mk(
            "gone",
            &[
                (
                    slot_file("SARC0001", &format!("{}.gone", hash_of("SARC0001"))),
                    header("SARC0001", 1, "deleted", 1.0, 1),
                ),
                ok("SARC0002", 2),
            ],
        );
        let p = plan(&b, TID, &path_src(&gone), Mode::Full, None, None).unwrap();
        assert_eq!(act(&p, "SARC0001"), "remove");
        assert_eq!(act(&p, "SARC0002"), "replace");
    }

    #[test]
    fn r2_undo_gives_back_exactly_what_was_there() {
        let t = TempDir::new("r2-undo").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let src = path_src(&title(&a));
        // Saves deleted to start afresh, the storage kept: the backup holds only the storage.
        let b = t.join("b");
        fs::create_dir_all(title(&b).join("saves")).unwrap();
        with_storage(&b, "B");
        // No storage at all: the change adds one.
        let c = t.join("c");
        fixture(&title(&c).join("saves"), "C");
        for root in [&b, &c] {
            let before = state(root);
            let had_storage = title(root).join("storage").exists();
            let (_, done) = run(root, TID, &src, Mode::Full, None, None).unwrap();
            assert_eq!(state(root), state(&a));
            let id = done.backup.expect("a backup to undo with");
            restore(root, TID, "own", &id).unwrap();
            assert_eq!(state(root), before, "{}", root.display());
            assert_eq!(title(root).join("storage").exists(), had_storage);
        }
    }

    #[test]
    fn r2_a_verified_backup_restores_every_file() {
        let t = TempDir::new("r2-nested").unwrap();
        let b = t.join("b");
        let saves = title(&b).join("saves");
        fixture(&saves, "B");
        let nested = saves.join(USER).join("extras").join("storage");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("file"), b"nested").unwrap();
        let id = make_backup(&b, TID).unwrap();
        put(
            &saves,
            "SARC0001",
            4,
            &header("SARC0001", 1, "later", 1.0, 1),
        );
        let p = plan(&b, TID, &backup_src("own", &id), Mode::Full, None, None).unwrap();
        assert_eq!(p.origin, "manifest");
        restore(&b, TID, "own", &id).unwrap();
        assert_eq!(fs::read(nested.join("file")).unwrap(), b"nested");
    }

    #[test]
    fn r2_a_preview_is_bound_to_its_source_list_and_place() {
        let t = TempDir::new("r2-token").unwrap();
        let b = t.join("b");
        let saves = title(&b).join("saves");
        fixture(&saves, "B");
        let id = make_backup(&b, TID).unwrap();
        put(
            &saves,
            "SARC0001",
            4,
            &header("SARC0001", 1, "later", 1.0, 1),
        );
        let src = backup_src("own", &id);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!(p.origin, "manifest");
        // The backup's list damaged after the preview (the files as they were): not what was confirmed.
        let m = title(&b).join("backups").join(&id).join(MANIFEST);
        let text = fs::read_to_string(&m).unwrap();
        let first = text.find("\"sha256\": \"").unwrap() + 11;
        let mut damaged = text.clone();
        damaged.replace_range(first..first + 64, &"0".repeat(64));
        fs::write(&m, damaged).unwrap();
        assert!(apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).is_err());
        fs::write(&m, text).unwrap();
        // The same preview applied to another install with the same saves: not what was confirmed.
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let (c, d) = (t.join("c"), t.join("d"));
        fixture(&title(&c).join("saves"), "C");
        fixture(&title(&d).join("saves"), "C");
        let pc = plan(&c, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        assert!(apply_t(&d, TID, &path_src(&zip), Mode::Full, None, &pc.token, None).is_err());
        assert_eq!(
            snap(&title(&d).join("saves")),
            snap(&title(&c).join("saves"))
        );
    }

    #[test]
    fn r2_an_import_zip_is_unpacked_strictly() {
        let t = TempDir::new("r2-zip").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let before = snap(&b);
        let good = slot_file("SARC0001", &hash_of("SARC0001"));
        let save = header("SARC0001", 1, "in", 1.0, 1);
        // (The same zip with nothing bad in it is taken: each refusal below is its bad entry's.)
        let fine = t.join("fine.zip");
        zip_entries(&fine, &[(&good, &save)]);
        plan(&b, TID, &path_src(&fine), Mode::Full, None, None).unwrap();
        for (i, bad) in [
            "saves/../../evil.txt",
            "/abs.txt",
            "C:/drive.txt",
            "saves/a.txt:stream",
            "saves/nul",
            "saves/NUL.txt",
            "saves/trailing. ",
        ]
        .iter()
        .enumerate()
        {
            let zip = t.join(format!("bad{i}.zip"));
            zip_entries(&zip, &[(&good, &save), (bad, b"x")]);
            let r = plan(&b, TID, &path_src(&zip), Mode::Full, None, None);
            assert!(r.is_err(), "{bad}");
        }
        // A link in the zip.
        let zip = t.join("link.zip");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            z.start_file(good.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&save).unwrap();
            z.add_symlink(
                "saves/link",
                "../../outside",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.finish().unwrap();
        }
        assert!(plan(&b, TID, &path_src(&zip), Mode::Full, None, None).is_err());
        // More entries than saves have.
        let zip = t.join("many.zip");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            z.start_file(good.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&save).unwrap();
            for i in 0..4096 {
                z.start_file(
                    format!("saves/junk/{i}"),
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            }
            z.finish().unwrap();
        }
        assert!(plan(&b, TID, &path_src(&zip), Mode::Full, None, None).is_err());
        assert_eq!(snap(&b), before);
    }

    fn apply_t(
        root: &Path,
        tid: &str,
        src: &Source,
        mode: Mode,
        slot: Option<&str>,
        token: &str,
        local: Option<&Path>,
    ) -> R<Applied> {
        apply(root, tid, src, mode, slot, token, false, local, &|| Ok(()))
    }

    fn cut(at: Option<usize>, crash: bool) {
        CUT.with(|c| c.set((0, at, crash, false)));
    }

    fn taken() -> usize {
        CUT.with(|c| c.get().0)
    }

    /// The content of every file under `dir` (any folder, the backups too).
    fn contents(dir: &Path) -> BTreeSet<String> {
        files_of(dir, &[])
            .unwrap()
            .into_values()
            .map(|(_, sha)| sha)
            .collect()
    }

    /// One story slot and a profile.
    fn small(saves: &Path, tag: &str) {
        put(
            saves,
            "SARC0001",
            1,
            &header("SARC0001", 1, &format!("{tag} one"), 10.0, 100),
        );
        put(saves, "Player", 1, format!("player {tag}").as_bytes());
    }

    /// A change cut short at every step of it, by an error (undone at once) and by a crash (the launcher gone), and
    /// the recovery after the crash cut short at every step of its own, then run whole: no file's content is ever
    /// lost, and the saves and storage end as they were before or as the change makes them, nothing in between.
    #[test]
    fn r2_a_change_cut_short_at_any_step_keeps_every_byte_and_ends_whole() {
        let t = TempDir::new("r2-cut").unwrap();
        let a = t.join("a");
        small(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let from_a = path_src(&title(&a));
        // Both replaced; the storage taken away (Undo of a change that added it); added where there was nothing.
        type Setup<'a> = &'a dyn Fn(&Path) -> (Source, Mode);
        let setups: [(&str, Setup); 3] = [
            ("both", &|r: &Path| {
                small(&title(r).join("saves"), "B");
                with_storage(r, "B");
                (from_a.clone(), Mode::Full)
            }),
            ("remove", &|r: &Path| {
                small(&title(r).join("saves"), "C");
                let (_, done) = run(r, TID, &from_a, Mode::Full, None, None).unwrap();
                (backup_src("own", &done.backup.unwrap()), Mode::Full)
            }),
            ("fresh", &|_: &Path| (from_a.clone(), Mode::Full)),
        ];
        let mut runs = 0;
        for (name, setup) in setups {
            let whole = t.join(format!("{name}-whole"));
            let (src, mode) = setup(&whole);
            let old = live(&title(&whole)).unwrap();
            let p = plan(&whole, TID, &src, mode, None, None).unwrap();
            cut(None, false);
            apply_t(&whole, TID, &src, mode, None, &p.token, None).unwrap();
            let steps = taken();
            let new = live(&title(&whole)).unwrap();
            assert_ne!(old, new, "{name}");
            assert!(steps > 10, "{name}: {steps}");
            eprintln!("cut short: {name}: {steps} steps");
            for k in 0..steps {
                for crash in [false, true] {
                    let label = format!("{name}-{k}-{crash}");
                    let r = t.join(&label);
                    let (src, mode) = setup(&r);
                    let dir = title(&r);
                    let bytes = contents(&dir);
                    let p = plan(&r, TID, &src, mode, None, None).unwrap();
                    cut(Some(k), crash);
                    let res = apply_t(&r, TID, &src, mode, None, &p.token, None);
                    cut(None, false);
                    runs += 1;
                    assert!(bytes.is_subset(&contents(&dir)), "{label}: a file lost");
                    if !crash {
                        // An error: undone at once (or, after every folder was in place, done).
                        let now = live(&dir).unwrap();
                        match res {
                            Ok(_) => assert_eq!(now, new, "{label}"),
                            Err(_) => {
                                assert_eq!(now, old, "{label}");
                                assert!(!interrupted(&r, TID), "{label}");
                            }
                        }
                        recover(&dir).unwrap();
                        assert!([&old, &new].contains(&&live(&dir).unwrap()), "{label}");
                        continue;
                    }
                    // The recovery cut short at each of its steps, then run whole.
                    for j in 0.. {
                        let r2 = t.join(format!("{label}-r{j}"));
                        fetch::copy_tree(&r, &r2, Existing::Replace, &[]).unwrap();
                        let d2 = title(&r2);
                        cut(Some(j), true);
                        let _ = recover(&d2);
                        let reached = taken() > j;
                        cut(None, false);
                        runs += 1;
                        assert!(bytes.is_subset(&contents(&d2)), "{label} r{j}: a file lost");
                        recover(&d2).unwrap_or_else(|e| panic!("{label} r{j}: {e}"));
                        let now = live(&d2).unwrap();
                        assert!(now == old || now == new, "{label} r{j}: neither whole");
                        assert!(!interrupted(&r2, TID), "{label} r{j}");
                        assert!(bytes.is_subset(&contents(&d2)), "{label} r{j}: a file lost");
                        fs::remove_dir_all(&r2).unwrap();
                        if !reached {
                            break;
                        }
                    }
                    recover(&dir).unwrap();
                    let now = live(&dir).unwrap();
                    assert!(now == old || now == new, "{label}: neither whole");
                }
                fs::remove_dir_all(t.join(format!("{name}-{k}-false"))).unwrap();
                fs::remove_dir_all(t.join(format!("{name}-{k}-true"))).unwrap();
            }
        }
        eprintln!("cut short: {runs} runs");
        assert!(runs > 200, "{runs}");
    }

    #[test]
    fn r2_nothing_changes_the_saves_while_another_holds_them_or_the_game_starts() {
        let t = TempDir::new("r2-busy").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let src = path_src(&zip);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        let before = snap(&title(&b));
        {
            // Another launcher, or Play getting the saves ready.
            let _held = lock(&b, TID).unwrap();
            let e = apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap_err();
            assert_eq!(e, tr!("saves.busy"));
        }
        // The game started after the backup was made: the look right before the swap stops it.
        let asked = std::cell::Cell::new(0);
        let busy = || {
            asked.set(asked.get() + 1);
            if asked.get() > 2 {
                Err("the game runs".to_owned())
            } else {
                Ok(())
            }
        };
        let e = apply(
            &b,
            TID,
            &src,
            Mode::Full,
            None,
            &p.token,
            false,
            None,
            &busy,
        )
        .unwrap_err();
        assert!(e.contains("the game runs"), "{e}");
        assert_eq!(asked.get(), 3);
        assert_eq!(snap(&title(&b)), before);
        assert!(!interrupted(&b, TID));
        apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap();
        assert_eq!(titles(&b), ["(Autosave) A", "A one", "A two"]);
    }

    #[test]
    fn r2_a_backup_not_confirmed_whole_needs_its_own_confirmation() {
        let t = TempDir::new("r2-ack").unwrap();
        let b = t.join("b");
        let saves = title(&b).join("saves");
        fixture(&saves, "B");
        let id = make_backup(&b, TID).unwrap();
        put(
            &saves,
            "SARC0001",
            4,
            &header("SARC0001", 1, "later", 1.0, 1),
        );
        let src = backup_src("own", &id);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert!(!p.ack && p.problems.is_empty());
        let bk = title(&b).join("backups").join(&id);
        // A file not on its list: counted apart from the listed ones (not "2 of 1").
        fs::write(bk.join("stray.txt"), b"x").unwrap();
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!(
            (p.origin.as_str(), p.checked, p.differ, p.extra),
            ("damaged", 10, 0, 1)
        );
        assert_eq!(p.problems, ["stray.txt"]);
        fs::remove_file(bk.join("stray.txt")).unwrap();
        // A listed file changed: the normal confirmation is not enough.
        let player = standard_container(&bk, TID)
            .join(engine_folder("Player"))
            .join("v1")
            .join("0");
        fs::write(&player, b"changed").unwrap();
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert!(p.ack);
        assert_eq!((p.checked, p.differ, p.extra), (10, 1, 0));
        assert_eq!(
            p.problems,
            [format!(
                "{USER}/00000000-0000-0000-0000-00007952987a/{}/v1/0",
                engine_folder("Player")
            )]
        );
        let now = snap(&title(&b));
        let e = apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap_err();
        assert_eq!(e, tr!("saves.ack_needed"));
        assert_eq!(snap(&title(&b)), now);
        apply(
            &b,
            TID,
            &src,
            Mode::Full,
            None,
            &p.token,
            true,
            None,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            fs::read(
                standard_container(&saves, TID)
                    .join(engine_folder("Player"))
                    .join("v1")
                    .join("0")
            )
            .unwrap(),
            b"changed"
        );
        // A list that cannot be read, and none at all: the same.
        let id = make_backup(&b, TID).unwrap();
        put(
            &saves,
            "SARC0001",
            6,
            &header("SARC0001", 1, "later", 1.0, 1),
        );
        let src = backup_src("own", &id);
        let m = title(&b).join("backups").join(&id).join(MANIFEST);
        fs::write(&m, b"{").unwrap();
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert!(p.ack && p.origin == "damaged" && p.problems == [MANIFEST]);
        fs::remove_file(&m).unwrap();
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert!(p.ack && p.origin == "legacy");
    }

    #[test]
    fn r2_an_interrupted_change_stops_previews_and_exports_until_finished() {
        let t = TempDir::new("r2-blocked").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let id = make_backup(&b, TID).unwrap();
        fs::create_dir_all(title(&b).join(aside_name("saves", "new"))).unwrap();
        let src = backup_src("own", &id);
        assert_eq!(
            plan(&b, TID, &src, Mode::Full, None, None).unwrap_err(),
            tr!("saves.interrupted")
        );
        assert_eq!(
            export_to(&b, TID, &t.join("x.zip")).unwrap_err(),
            tr!("saves.interrupted")
        );
        recover_title(&b, TID).unwrap();
        plan(&b, TID, &src, Mode::Full, None, None).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn r2_links_are_never_followed() {
        let t = TempDir::new("r2-links").unwrap();
        let outside = t.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"not a save").unwrap();
        let junction = |link: &Path| {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(&outside)
                .output()
                .unwrap();
            assert!(out.status.success(), "mklink /J: {out:?}");
        };
        // In the saves: no export (it never leaves a folder out without a word).
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        junction(&title(&b).join("saves").join(USER).join("linked"));
        assert!(export_to(&b, TID, &t.join("x.zip")).is_err());
        assert!(!t.join("x.zip").exists());
        // In a folder picked for an import: refused, nothing read through it.
        let src = t.join("src");
        small(&src.join("saves"), "S");
        junction(&src.join("linked"));
        let c = t.join("c");
        assert!(plan(&c, TID, &path_src(&src), Mode::Full, None, None).is_err());
        assert!(outside.join("secret.txt").is_file());
    }

    #[test]
    fn r2_a_list_in_a_picked_folder_vouches_for_its_files_only() {
        let t = TempDir::new("r2-listed").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        // A folder laid out as a backup, with a list that says there was no storage: an import never takes the
        // player's storage away (only an Undo of a backup made here does).
        let x = t.join("x");
        fixture(&x, "X");
        write_manifest(&x, STORAGE_ABSENT).unwrap();
        let p = plan(&b, TID, &path_src(&x), Mode::Full, None, None).unwrap();
        assert_eq!(
            (p.origin.as_str(), p.storage.action.as_str()),
            ("manifest", "keep")
        );
        // Its saves in two folders: refused, list or not.
        let y = t.join("y");
        fixture(&y, "Y");
        put(
            &y.join("elsewhere"),
            "SARC0007",
            1,
            &header("SARC0007", 7, "Y", 1.0, 1),
        );
        write_manifest(&y, "").unwrap();
        assert!(plan(&b, TID, &path_src(&y), Mode::Full, None, None).is_err());
    }

    #[test]
    fn r2_an_older_launchers_cut_short_copy_gives_back_the_whole_saves() {
        let t = TempDir::new("r2-older").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let original = snap(&title(&b).join("saves"));
        let dir = title(&b);
        // The released launcher backed the saves up, renamed them aside, then copied the new ones in, and was cut
        // short in the copy.
        backup_now(&b, TID, "Before an import", false)
            .unwrap()
            .unwrap();
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
        put(&dir.join("saves"), "SARC0001", 1, b"half");
        // (Copied, so with the time of the file it was copied from.)
        written_before(&dir.join("saves"));
        recover(&dir).unwrap();
        assert_eq!(snap(&dir.join("saves")), original);
        assert!(!interrupted(&b, TID));
        // What was in their place is kept, as a backup.
        assert!(contents(&dir.join("backups")).contains(&sha_of_bytes(b"half")));
    }

    /// Every file under `p` dated 2001, as a copy keeps the time of an older file.
    fn written_before(p: &Path) {
        for f in snap(p).keys() {
            fs::File::options()
                .write(true)
                .open(p.join(f))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
                .unwrap();
        }
    }

    fn sha_of_bytes(b: &[u8]) -> String {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    }

    #[test]
    fn r2_a_finished_change_keeps_what_it_set_aside_when_its_backup_is_damaged() {
        let t = TempDir::new("r2-finish").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let dir = title(&b);
        let bytes = contents(&dir.join("saves"));
        let id = make_backup(&b, TID).unwrap();
        // The backup changed by hand after the change was committed, before its clean-up ran.
        fs::write(
            standard_container(&dir.join("backups").join(&id), TID)
                .join(engine_folder("Player"))
                .join("v1")
                .join("0"),
            b"edited",
        )
        .unwrap();
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
        fetch::copy_tree(
            &title(&a).join("saves"),
            &dir.join("saves"),
            Existing::Replace,
            &[],
        )
        .unwrap();
        test_journal(&dir, "committed", &[("saves", true)], &id);
        recover(&dir).unwrap();
        assert_eq!(snap(&dir.join("saves")), snap(&title(&a).join("saves")));
        assert!(bytes.is_subset(&contents(&dir.join("backups"))));
        assert!(!interrupted(&b, TID));
    }

    #[test]
    fn r2_another_install_in_the_middle_of_a_change_is_not_read() {
        let t = TempDir::new("r2-other").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let o = t.join("o");
        fixture(&title(&o).join("saves"), "O");
        fs::create_dir_all(title(&o).join(aside_name("saves", "new"))).unwrap();
        let from = title(&o).display().to_string();
        let e = import_other_in(&b, TID, &o, &from, None).unwrap_err();
        assert_eq!(e, tr!("saves.other_interrupted", from = from));
        // Its saves set aside with none in their place: the same, not another folder.
        fs::remove_dir_all(title(&o).join(aside_name("saves", "new"))).unwrap();
        fs::rename(
            title(&o).join("saves"),
            title(&o).join(aside_name("saves", "old")),
        )
        .unwrap();
        assert!(import_other_in(&b, TID, &o, &from, None).is_err());
        assert_eq!(titles(&b), ["(Autosave) B", "B one", "B two"]);
    }

    #[test]
    fn r2_two_zip_names_a_file_system_may_take_for_one_are_refused() {
        let t = TempDir::new("r2-names").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let zip = t.join("sigma.zip");
        let good = slot_file("SARC0001", &hash_of("SARC0001"));
        let save = header("SARC0001", 1, "in", 1.0, 1);
        zip_entries(
            &zip,
            &[
                (&good, &save),
                ("saves/\u{3c3}.txt", b"1"),
                ("saves/\u{3c2}.txt", b"2"),
            ],
        );
        assert!(plan(&b, TID, &path_src(&zip), Mode::Full, None, None).is_err());
    }

    // ---------- revision 3: the second review's cases ----------

    /// A junction at `link` to `target` (no administrator needed, unlike a symbolic link).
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

    #[cfg(windows)]
    #[test]
    fn r3_saves_kept_through_a_junction_are_never_changed_or_emptied() {
        let t = TempDir::new("r3-junction").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        let outside = t.join("outside");
        fixture(&outside, "B");
        let before = snap(&outside);
        fs::create_dir_all(title(&b)).unwrap();
        junction(&title(&b).join("saves"), &outside);
        let src = path_src(&zip);
        for mode in [Mode::Story, Mode::Full] {
            let r = plan(&b, TID, &src, mode, None, None);
            if let Ok(p) = &r {
                let _ = apply_t(&b, TID, &src, mode, None, &p.token, None);
            }
            assert!(r.is_err(), "{mode:?}");
            assert_eq!(snap(&outside), before, "{mode:?}");
            assert!(is_link(&title(&b).join("saves")), "{mode:?}");
        }
        assert_eq!(
            make_backup(&b, TID).unwrap_err(),
            tr!("saves.linked", path = title(&b).join("saves").display())
        );
    }

    #[cfg(windows)]
    #[test]
    fn r3_recovery_removes_a_link_never_what_it_leads_to() {
        let t = TempDir::new("r3-junction-rec").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let dir = title(&b);
        let outside = t.join("outside");
        fixture(&outside, "X");
        let before = snap(&outside);
        let mine = snap(&dir.join("saves"));
        // A folder of a change cut short that is a link: Play finishes the change first.
        junction(&dir.join(aside_name("saves", "new")), &outside);
        crate::start::saves_for_play(&b, TID).unwrap();
        assert_eq!(snap(&outside), before);
        assert_eq!(snap(&dir.join("saves")), mine);
        assert!(!interrupted(&b, TID));
        // A committed change whose saves set aside are a link: finishing it never empties what the link leads to.
        let id = make_backup(&b, TID).unwrap();
        junction(&dir.join(aside_name("saves", "old")), &outside);
        test_journal(&dir, "committed", &[("saves", true)], &id);
        recover(&dir).unwrap();
        assert_eq!(snap(&outside), before);
        assert_eq!(snap(&dir.join("saves")), mine);
        assert!(!interrupted(&b, TID));
    }

    #[test]
    fn r3_a_save_written_after_the_last_check_is_never_lost() {
        let t = TempDir::new("r3-late").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let src = path_src(&zip);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        let late = standard_container(&title(&b).join("saves"), TID)
            .join(engine_folder("SARC0001"))
            .join("v9");
        let l2 = late.clone();
        // The game saves after the journal is written, before the first rename.
        BEFORE_RENAMES.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                fs::create_dir_all(&l2).unwrap();
                fs::write(l2.join("0"), header("SARC0001", 1, "B late", 12.0, 120)).unwrap();
            }))
        });
        let r = apply_t(&b, TID, &src, Mode::Full, None, &p.token, None);
        BEFORE_RENAMES.with(|h| *h.borrow_mut() = None);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(
            fs::read(late.join("0")).unwrap(),
            header("SARC0001", 1, "B late", 12.0, 120)
        );
        assert!(titles(&b).contains(&"B late".to_owned()));
        assert!(!interrupted(&b, TID));
    }

    #[test]
    fn r3_finishing_a_change_keeps_what_was_written_to_the_saves_set_aside() {
        let t = TempDir::new("r3-late-finish").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let dir = title(&b);
        let id = make_backup(&b, TID).unwrap();
        // Renamed, the new saves in place, committed; the game had written a newer version into the old ones.
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
        let late = standard_container(&dir.join(aside_name("saves", "old")), TID)
            .join(engine_folder("SARC0001"))
            .join("v9");
        fs::create_dir_all(&late).unwrap();
        fs::write(late.join("0"), b"late progress").unwrap();
        fetch::copy_tree(
            &title(&a).join("saves"),
            &dir.join("saves"),
            Existing::Replace,
            &[],
        )
        .unwrap();
        test_journal(&dir, "committed", &[("saves", true)], &id);
        recover(&dir).unwrap();
        assert_eq!(snap(&dir.join("saves")), snap(&title(&a).join("saves")));
        assert!(contents(&dir.join("backups")).contains(&sha_of_bytes(b"late progress")));
        assert!(!interrupted(&b, TID));
    }

    /// The released launcher's change (`9bd870a`), up to its clean-up: backed up (saves and storage), both set aside,
    /// the new ones copied in.
    fn released_change(a: &Path, b: &Path) {
        let dir = title(b);
        backup_now(b, TID, "Before an import", true)
            .unwrap()
            .unwrap();
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "old"))).unwrap();
        fs::rename(dir.join("storage"), dir.join(aside_name("storage", "old"))).unwrap();
        fetch::copy_tree(
            &title(a).join("saves"),
            &dir.join("saves"),
            Existing::Replace,
            &[],
        )
        .unwrap();
        fetch::copy_tree(
            &title(a).join("storage"),
            &dir.join("storage"),
            Existing::Replace,
            &[],
        )
        .unwrap();
        written_before(&dir.join("saves"));
        written_before(&dir.join("storage"));
    }

    #[test]
    fn r3_an_older_launchers_change_done_and_played_on_is_never_undone_by_itself() {
        let t = TempDir::new("r3-legacy-played").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        let dir = title(&b);
        released_change(&a, &b);
        // Its clean-up failed (it ignored that), and the game saved since.
        let late = standard_container(&dir.join("saves"), TID)
            .join(engine_folder("SARC0001"))
            .join("v2");
        fs::create_dir_all(&late).unwrap();
        fs::write(late.join("0"), b"played on").unwrap();
        let note = newest_backup(&dir).unwrap().join(NOTE);
        let began = fs::metadata(&note).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(late.join("0"))
            .unwrap()
            .set_modified(began + std::time::Duration::from_secs(60))
            .unwrap();
        let before = snap(&dir);
        let e = recover(&dir).unwrap_err();
        assert!(
            e.contains(&tr!("saves.legacy_unclear", folder = dir.display())),
            "{e}"
        );
        assert_eq!(snap(&dir), before);
    }

    #[test]
    fn r3_an_older_launchers_change_put_back_cut_short_goes_back_whole() {
        let t = TempDir::new("r3-legacy-half-back").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        let dir = title(&b);
        let original = state(&b);
        released_change(&a, &b);
        // Put back cut short: the saves back, the storage not yet.
        fs::rename(dir.join("saves"), dir.join(aside_name("saves", "undone"))).unwrap();
        fs::rename(dir.join(aside_name("saves", "old")), dir.join("saves")).unwrap();
        recover(&dir).unwrap();
        assert_eq!(state(&b), original);
        let kept = contents(&dir.join("backups"));
        assert!(state(&a).1.values().all(|(_, sha)| kept.contains(sha)));
        assert!(state(&a).0.values().all(|(_, sha)| kept.contains(sha)));
        assert!(!interrupted(&b, TID));
    }

    #[test]
    fn r3_an_older_launchers_cleanup_cut_short_keeps_saves_and_storage_together() {
        let t = TempDir::new("r3-legacy-pair").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        let dir = title(&b);
        let old_storage = snap(&dir.join("storage"));
        released_change(&a, &b);
        // Its clean-up removed the saves set aside, then stopped before the storage.
        fs::remove_dir_all(dir.join(aside_name("saves", "old"))).unwrap();
        assert!(interrupted(&b, TID));
        crate::start::saves_for_play(&b, TID).unwrap();
        // The change was whole: its saves and its storage stay, together.
        assert_eq!(state(&b), state(&a));
        let kept = contents(&dir.join("backups"));
        assert!(old_storage.values().all(|(_, sha)| kept.contains(sha)));
        assert!(!interrupted(&b, TID));
    }

    #[test]
    fn r3_an_older_launchers_change_that_is_not_clear_is_left_as_it_is() {
        let t = TempDir::new("r3-legacy-unclear").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        with_storage(&a, "A");
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        let dir = title(&b);
        released_change(&a, &b);
        // Cut short while removing the saves set aside: part of them gone, the storage set aside still there.
        let slot = standard_container(&dir.join(aside_name("saves", "old")), TID)
            .join(engine_folder("SARC0001"));
        fs::remove_dir_all(slot).unwrap();
        let before = snap(&dir);
        let e = recover(&dir).unwrap_err();
        assert!(
            e.contains(&tr!("saves.legacy_unclear", folder = dir.display())),
            "{e}"
        );
        assert_eq!(snap(&dir), before);
        assert!(crate::start::saves_for_play(&b, TID).is_err());
        assert_eq!(snap(&dir), before);
        assert!(interrupted(&b, TID));
    }

    #[test]
    fn r3_a_source_is_taken_only_as_the_engine_reads_it() {
        let t = TempDir::new("r3-engine").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let before = snap(&b);
        let mk = |name: &str, files: &[(String, Vec<u8>)]| {
            let d = t.join(name);
            for (rel, bytes) in files {
                let p = d.join(rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, bytes).unwrap();
                if let Some((m, b)) = manifest_for(rel) {
                    fs::write(d.join(m), b).unwrap();
                }
            }
            d
        };
        let good = slot_file("SARC0001", &hash_of("SARC0001"));
        // (The same slot, whole, is taken.)
        let whole = mk(
            "whole",
            &[(good.clone(), header("SARC0001", 1, "v1", 1.0, 1))],
        );
        plan(&b, TID, &path_src(&whole), Mode::Story, None, None).unwrap();
        // A torn newest version behind a readable one: the engine reads the newest (and removes the older one).
        let torn = mk(
            "torn",
            &[
                (good.clone(), header("SARC0001", 1, "v1", 1.0, 1)),
                (good.replace("/v1/0", "/v2/0"), b"torn".to_vec()),
            ],
        );
        assert!(plan(&b, TID, &path_src(&torn), Mode::Story, None, None).is_err());
        // The newest version without the engine's list.
        let unlisted = mk(
            "unlisted",
            &[(good.clone(), header("SARC0001", 1, "v1", 1.0, 1))],
        );
        let v2 = unlisted.join(good.replace("/v1/0", "/v2"));
        fs::create_dir_all(&v2).unwrap();
        fs::write(v2.join("0"), header("SARC0001", 1, "v2", 1.0, 1)).unwrap();
        assert!(plan(&b, TID, &path_src(&unlisted), Mode::Story, None, None).is_err());
        // A slot folder that is not where the engine keeps that slot: never read by the game.
        let bad = mk(
            "bad",
            &[(
                slot_file("SARC0001", "bad"),
                header("SARC0001", 1, "bad", 1.0, 1),
            )],
        );
        assert!(plan(&b, TID, &path_src(&bad), Mode::Slot, Some("SARC0001"), None).is_err());
        // Another install: a slot holding another slot's save (all of it taken), and saves in two places (story).
        let other = |o: &Path| Source::Other {
            path: o.display().to_string(),
            expect: title(o).display().to_string(),
        };
        let swapped = t.join("swapped");
        let c = standard_container(&title(&swapped).join("saves"), TID)
            .join(engine_folder("SARC0001"))
            .join("v1");
        fs::create_dir_all(&c).unwrap();
        fs::write(c.join("0"), header("SARC0002", 2, "two", 1.0, 1)).unwrap();
        fs::write(c.join(ENGINE_MANIFEST), eman("SARC0001")).unwrap();
        put(&title(&swapped).join("saves"), "Player", 1, b"p");
        assert!(plan(&b, TID, &other(&swapped), Mode::Full, None, None).is_err());
        let two = t.join("two");
        fixture(&title(&two).join("saves"), "T");
        let elsewhere = title(&two)
            .join("saves")
            .join("0009000000000002")
            .join("x")
            .join(engine_folder("SARC0007"))
            .join("v1");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("0"), header("SARC0007", 7, "seven", 1.0, 1)).unwrap();
        fs::write(elsewhere.join(ENGINE_MANIFEST), eman("SARC0007")).unwrap();
        assert!(plan(&b, TID, &other(&two), Mode::Story, None, None).is_err());
        // A backup with nothing in it, no saves and no storage: it would take every save away.
        fs::create_dir_all(title(&b).join("backups").join("20000101-000000")).unwrap();
        assert!(
            plan(
                &b,
                TID,
                &backup_src("own", "20000101-000000"),
                Mode::Full,
                None,
                None
            )
            .is_err()
        );
        assert_eq!(snap(&b), before);
    }

    #[test]
    fn r3_a_list_that_contradicts_itself_needs_the_second_confirmation_and_keeps_the_storage() {
        let t = TempDir::new("r3-contra").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        with_storage(&b, "B");
        let dir = title(&b);
        let id = backup_now(&b, TID, "", true).unwrap().unwrap();
        // Only what it says of the storage changed: "none", with the storage still listed and there.
        let bk = dir.join("backups").join(&id);
        let mut m: Manifest =
            serde_json::from_slice(&fs::read(bk.join(MANIFEST)).unwrap()).unwrap();
        m.storage = STORAGE_ABSENT.to_owned();
        fs::write(bk.join(MANIFEST), serde_json::to_vec(&m).unwrap()).unwrap();
        let storage = snap(&dir.join("storage"));
        let src = backup_src("own", &id);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!(p.origin, "damaged");
        assert!(p.ack && p.list_bad);
        assert_eq!(p.problems.first().map(String::as_str), Some(MANIFEST));
        assert_ne!(p.storage.action, "remove");
        // The normal confirmation is refused; the storage is there as it was.
        assert_eq!(
            apply_t(&b, TID, &src, Mode::Full, None, &p.token, None).unwrap_err(),
            tr!("saves.ack_needed")
        );
        assert_eq!(snap(&dir.join("storage")), storage);
        // Confirmed apart: still never taken away on a list that cannot be trusted.
        apply(
            &b,
            TID,
            &src,
            Mode::Full,
            None,
            &p.token,
            true,
            None,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(snap(&dir.join("storage")), storage);
    }

    #[test]
    fn r3_a_file_a_backup_keeps_beside_the_saves_is_never_left_out_unsaid() {
        let t = TempDir::new("r3-reserved").unwrap();
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        fs::write(title(&a).join("saves").join(NOTE), b"mine").unwrap();
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        // Its export lists it; taking that export in would leave it out: refused, and why is said.
        let b = t.join("b");
        assert_eq!(
            plan(&b, TID, &path_src(&zip), Mode::Full, None, None).unwrap_err(),
            tr!("saves.reserved_name", name = NOTE)
        );
        // Such saves are not backed up (the copy would leave it out), so they are not changed either.
        assert_eq!(
            make_backup(&a, TID).unwrap_err(),
            tr!("saves.reserved_name", name = NOTE)
        );
    }

    #[test]
    fn r3_the_second_confirmation_gets_every_path() {
        let t = TempDir::new("r3-every").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let id = make_backup(&b, TID).unwrap();
        let bk = title(&b).join("backups").join(&id);
        for i in 0..21 {
            fs::write(bk.join(format!("stray{i:02}.txt")), b"x").unwrap();
        }
        let src = backup_src("own", &id);
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert_eq!((p.extra, p.problems.len()), (21, 21));
        // A list that cannot be read: named, and nothing counted as missing out of nothing.
        fs::write(bk.join(MANIFEST), b"{").unwrap();
        let p = plan(&b, TID, &src, Mode::Full, None, None).unwrap();
        assert!(p.list_bad && p.ack);
        assert_eq!((p.checked, p.differ), (0, 0));
        assert_eq!(p.problems.first().map(String::as_str), Some(MANIFEST));
    }

    #[test]
    fn r3_no_backup_is_deleted_while_a_change_waits_to_be_finished() {
        let t = TempDir::new("r3-delete").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
        let dir = title(&b);
        let id = make_backup(&b, TID).unwrap();
        fs::create_dir_all(dir.join(aside_name("saves", "new"))).unwrap();
        assert_eq!(
            delete_backup(&b, TID, &id).unwrap_err(),
            tr!("saves.interrupted")
        );
        assert!(dir.join("backups").join(&id).is_dir());
        // Nothing was finished here (the game may run meanwhile): the Saves page or Play finishes it.
        assert!(interrupted(&b, TID));
        recover(&dir).unwrap();
        delete_backup(&b, TID, &id).unwrap();
        assert!(!dir.join("backups").join(&id).exists());
    }

    /// The classic launcher (`vicity.ps1` `Enter-SavesLock`) and this one, in two processes: neither gets the lock
    /// while the other holds it.
    #[cfg(windows)]
    #[test]
    fn r3_the_classic_launchers_lock_and_this_ones_exclude_each_other() {
        let t = TempDir::new("r3-two-launchers").unwrap();
        let b = t.join("b");
        fixture(&title(&b).join("saves"), "B");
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
        let a = t.join("a");
        fixture(&title(&a).join("saves"), "A");
        let zip = t.join("a.zip");
        export_to(&a, TID, &zip).unwrap();
        let p = plan(&b, TID, &path_src(&zip), Mode::Full, None, None).unwrap();
        let held_there = lock(&b, TID).err();
        let applied = apply_t(&b, TID, &path_src(&zip), Mode::Full, None, &p.token, None);
        fs::write(&release, b"x").unwrap();
        child.wait().unwrap();
        assert_eq!(held_there, Some(tr!("saves.busy")));
        assert_eq!(applied.unwrap_err(), tr!("saves.busy"));
        assert_eq!(titles(&b), ["(Autosave) B", "B one", "B two"]);
        // Held here: the classic launcher's open fails, as its Enter-Saves sees it.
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
    }
}
