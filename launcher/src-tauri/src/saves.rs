//! Saves: what each story slot holds, read from the game's own save files, and the older backups (read only).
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
//! Nothing here writes anything. The older backups (`backups\<time>`, made by the Back up now the launcher had
//! before Compare, Back up and Add, and `auto-backups\save-<time>`, made by Play) are listed here and compared or
//! shown in their folder through `savesafe`; restoring, importing, exporting and deleting were retired with them.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::i18n::tr;
use crate::safefs;

const HEADER: usize = 0x170;
const STORY: u32 = 1;
/// The note an older own backup keeps beside the saves (what it was made for).
const NOTE: &str = "vicity-backup.txt";
/// A note longer than this is not one the launcher wrote: not read.
const NOTE_MAX: u64 = 4096;
/// The notes the launcher wrote there (English in the file; the window gets them in the player's language).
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

/// An older copy of the saves (read only: compared, or shown in its folder).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// The folder's name, what Compare and Open folder name it by.
    pub id: String,
    /// "play": made before a Play (the newest 3 are kept); "own": made by the older Back up now, Restore or Import.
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

/// Folders kept beside the saves that hold other copies of them: the backups (older and safe ones, and what is
/// being made in `save-backups`), and what an older restore or import set aside. A folder of a title's data (what
/// Open folder shows) holds them; only its `saves` are the saves.
fn beside_saves(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // (`.jaxe-`: set aside by a launcher from before the rename to ViCity.)
    n == "backups"
        || n == "auto-backups"
        || n == crate::savesafe::AREA
        || n == "vicity-tune"
        || n.starts_with("save-backup-")
        || n.contains(".vicity-")
        || n.contains(".jaxe-")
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
    newest_slots(
        dirs.iter()
            .filter(|d| is_slot_dir(&leaf_name(d)))
            .filter_map(|d| read_slot(d)),
    )
}

fn leaf_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// [`slots_in`] of an older backup's folder `dir` (held by the caller with every folder above it): every folder
/// below it held while it is walked and read, none followed through a link. A linked folder, or a header that is a
/// link or has another name (a hard link), is left out.
fn slots_held(dir: &Path) -> Vec<Slot> {
    let mut held = Vec::new();
    let mut dirs = Vec::new();
    container_dirs_held(dir, 4, &mut dirs, &mut held);
    let found: Vec<Slot> = dirs
        .iter()
        .filter(|d| is_slot_dir(&leaf_name(d)))
        .filter_map(|d| read_slot_held(d, &mut held))
        .collect();
    newest_slots(found)
}

/// [`container_dirs`], each folder opened (and kept in `held`) before it is looked into: a link is not a folder.
fn container_dirs_held(
    dir: &Path,
    depth: u32,
    out: &mut Vec<PathBuf>,
    held: &mut Vec<safefs::Handle>,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if beside_saves(&name) {
            continue;
        }
        let p = e.path();
        let Ok(h) = safefs::open_dir(&p, false) else {
            continue;
        };
        held.push(h);
        if is_slot_dir(&name) || name.starts_with("Player~") {
            out.push(p);
        } else if depth > 0 {
            container_dirs_held(&p, depth - 1, out, held);
        }
    }
}

/// [`read_slot`] of a container folder held by the caller: each version folder held, its header read through no
/// link.
fn read_slot_held(dir: &Path, held: &mut Vec<safefs::Handle>) -> Option<Slot> {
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
    versions.into_iter().find_map(|(_, v)| {
        held.push(safefs::open_dir(&v, false).ok()?);
        let (raw, info) = safefs::read_head(&v.join("0"), HEADER as u64).ok()?;
        if info.links > 1 || raw.len() < HEADER {
            return None;
        }
        parse(&raw)
    })
}

/// One slot each (the newest), the Autosave first, then by number.
fn newest_slots(found: impl IntoIterator<Item = Slot>) -> Vec<Slot> {
    let mut slots: Vec<Slot> = Vec::new();
    for s in found {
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

/// `yyyyMMdd-HHmmss`: an older backup's name (with `save-` before it for Play's).
pub(crate) fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
}

/// The folder (beside `saves`) an older backup of `kind` named `id` is kept in, when `id` is such a name: `backups`
/// for "own", `auto-backups` for "play". Nothing else can be named.
pub(crate) fn older_area(kind: &str, id: &str) -> Option<&'static str> {
    match kind {
        "own" if is_stamp(id) => Some("backups"),
        "play" if id.strip_prefix("save-").is_some_and(is_stamp) => Some("auto-backups"),
        _ => None,
    }
}

/// The saves and every older backup, newest backup first. Reads only.
pub fn list(root: &Path, title_id: &str) -> Saves {
    let dir = title_dir(root, title_id);
    let mut backups = Vec::new();
    for (folder, kind) in [("auto-backups", "play"), ("backups", "own")] {
        older_in(&dir.join(folder), folder, kind, &mut backups);
    }
    backups.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    Saves {
        slots: slots_in(&dir.join("saves")),
        backups,
    }
}

/// The older backups in `area` (the title's `auto-backups` or `backups`), read as Compare and Open folder reach
/// them (`savesafe::older`): every folder from the volume's root down to each backup held while it is read, none a
/// link. A backup reached through a link is left out, so are a linked or hard-linked note or header in one; a note
/// longer than `NOTE_MAX` is not read.
fn older_in(area: &Path, folder: &str, kind: &str, out: &mut Vec<Backup>) {
    let Ok(_area) = safefs::pin(area) else {
        return;
    };
    let Ok(rd) = fs::read_dir(area) else {
        return;
    };
    for e in rd.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        if older_area(kind, &id) != Some(folder) {
            continue;
        }
        let p = e.path();
        let Ok(_held) = safefs::open_dir(&p, false) else {
            continue;
        };
        let note = match safefs::read_file(&p.join(NOTE), NOTE_MAX) {
            Ok((data, info)) if info.links <= 1 => String::from_utf8_lossy(&data).trim().to_owned(),
            _ => String::new(),
        };
        out.push(Backup {
            note: note_shown(&note),
            slots: slots_held(&p),
            kind: kind.to_owned(),
            stamp: id.strip_prefix("save-").unwrap_or(&id).to_owned(),
            id,
        });
    }
}

/// A save preset in the install's `saves\presets` (what Tune and the Benchmark can play on).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    /// The zip's file name.
    pub file: String,
    /// Its name without `.zip`.
    pub name: String,
    pub size: u64,
}

fn presets_dir(root: &Path) -> PathBuf {
    root.join("saves").join("presets")
}

/// The save presets in the install's `saves\presets\*.zip`, by name: downloaded from the saves catalogue
/// ([`crate::savecat`]; never in the release zip) or put there by the player. Tune offers them to play on; they are
/// never put in place of the player's saves.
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

/// The data folder of this title in the install `picked` names (its folder, or a file in it such as its
/// `bin\vicity-engine.exe`): `<folder>\data\<id>`, the one above it, or `%LOCALAPPDATA%\vicity\data\<id>` (`local`), the first
/// with saves that is not this install's own (Compare's source "another install").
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::{self, TempDir};
    use std::io::Write;

    /// The one player of the title's saves (as the engine keeps them).
    const USER: &str = "0009000000000001";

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

    /// The slots and the older backups as the Saves page lists them, read only: their names are the only ones that
    /// can be named, and the copies kept beside the saves (older, safe, set aside) are never read as the saves.
    #[test]
    fn the_saves_and_the_older_backups_are_listed() {
        let t = TempDir::new("saves-list").unwrap();
        let root = t.join("install");
        let tid = "7952987A";
        let title = root.join("data").join(tid);
        let saves = title.join("saves");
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
        let own = title.join("backups").join("20260101-000000");
        put(&own, "SARC0003", 9, &header("SARC0003", 3, "Old", 5.0, 50));
        fs::write(own.join(NOTE), NOTE_IMPORT).unwrap();
        let play = title.join("auto-backups").join("save-20260102-000000");
        put(&play, "SARC0004", 1, &header("SARC0004", 4, "Older", 6.0, 60));
        // Not an older backup: other names, a file, the safe backups' folder.
        fs::create_dir_all(title.join("backups").join("save-20260103-000000")).unwrap();
        fs::create_dir_all(title.join("auto-backups").join("20260103-000000")).unwrap();
        fs::write(title.join("backups").join("20260104-000000"), b"x").unwrap();
        put(
            &title.join(crate::savesafe::AREA).join("x").join("saves"),
            "SARC0009",
            1,
            &header("SARC0009", 9, "Safe", 9.0, 9),
        );
        let l = list(&root, tid);
        let names: Vec<&str> = l.slots.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(names, ["(Autosave) A", "B"]);
        let older: Vec<(&str, &str, &str)> = l
            .backups
            .iter()
            .map(|b| (b.kind.as_str(), b.id.as_str(), b.stamp.as_str()))
            .collect();
        assert_eq!(
            older,
            [
                ("play", "save-20260102-000000", "20260102-000000"),
                ("own", "20260101-000000", "20260101-000000")
            ]
        );
        assert_eq!(l.backups[1].note, "Before an import");
        assert_eq!(l.backups[1].slots[0].title, "Old");
        assert_eq!(l.backups[0].slots[0].title, "Older");
        for (kind, id, ok) in [
            ("own", "20260101-000000", Some("backups")),
            ("play", "save-20260102-000000", Some("auto-backups")),
            ("own", "save-20260102-000000", None),
            ("play", "20260101-000000", None),
            ("own", "..\\..\\x", None),
            ("own", "20260101-000000\\..", None),
            ("safe", "20260101-000000", None),
        ] {
            assert_eq!(older_area(kind, id), ok, "{kind} {id}");
        }
        // A title's whole data folder: its saves, not the copies kept beside them.
        let found = slots_in(&title);
        let names: Vec<&str> = found.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(names, ["(Autosave) A", "B"]);
        for n in [
            "backups",
            "auto-backups",
            "save-backups",
            "Save-Backups",
            "save-backup-20260101-000000",
            "saves.vicity-old",
            "storage.jaxe-old",
        ] {
            assert!(beside_saves(n), "{n}");
        }
        assert!(!beside_saves("saves") && !beside_saves("storage"));
    }

    #[test]
    fn presets_are_the_zips_in_their_folder() {
        let t = TempDir::new("saves-presets").unwrap();
        let root = t.join("install");
        assert!(presets(&root).is_empty());
        let dir = root.join("saves").join("presets");
        fs::create_dir_all(dir.join("folder.zip")).unwrap();
        fs::write(dir.join("70 percent.zip"), b"PK").unwrap();
        fs::write(dir.join("Early.ZIP"), b"PK..").unwrap();
        fs::write(dir.join("notes.txt"), "x").unwrap();
        fs::write(dir.join(".zip"), "x").unwrap();
        // Elsewhere, not a preset.
        fs::write(root.join("saves").join("outside.zip"), b"PK").unwrap();
        let p = presets(&root);
        let got: Vec<(&str, &str, u64)> = p
            .iter()
            .map(|p| (p.file.as_str(), p.name.as_str(), p.size))
            .collect();
        assert_eq!(
            got,
            [("70 percent.zip", "70 percent", 2), ("Early.ZIP", "Early", 4)]
        );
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

    /// Compare's source "another install": the data folder of this title the picked folder or file names.
    #[test]
    fn another_install_is_found() {
        let t = TempDir::new("saves-other").unwrap();
        let tid = "7952987A";
        let root = t.join("mine");
        put(
            &root.join("data").join(tid).join("saves"),
            "SARC0001",
            1,
            &header("SARC0001", 1, "Mine", 1.0, 1),
        );
        let other = t.join("old install");
        let data = other.join("data").join(tid);
        put(
            &data.join("saves"),
            "SARC0004",
            2,
            &header("SARC0004", 4, "Theirs", 44.0, 4),
        );
        fs::create_dir_all(other.join("bin")).unwrap();
        fs::write(other.join("bin").join("vicity-engine.exe"), b"MZ").unwrap();
        let local = t.join("local");
        // The install's folder, its vicity-engine.exe in bin\ and its bin\ folder all name it.
        for picked in [
            other.clone(),
            other.join("bin").join("vicity-engine.exe"),
            other.join("bin"),
        ] {
            assert_eq!(
                other_data(&root, tid, &picked, Some(&local)),
                Some(data.clone())
            );
        }
        // This install itself is not another one; a folder with nothing is none.
        assert_eq!(other_data(&root, tid, &root, Some(&local)), None);
        assert_eq!(other_data(&root, tid, &t.join("empty"), Some(&local)), None);
        // The fallback under %LOCALAPPDATA%\vicity when the picked folder has none.
        let shared = local.join("vicity").join("data").join(tid);
        put(
            &shared.join("saves"),
            "SARC0009",
            1,
            &header("SARC0009", 9, "Shared", 9.0, 9),
        );
        assert_eq!(
            other_data(&root, tid, &t.join("empty"), Some(&local)),
            Some(shared)
        );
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
