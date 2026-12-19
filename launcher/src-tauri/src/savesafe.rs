//! Saves: Compare, Back up, Add and Undo (#142, kept small on purpose).
//!
//! - **Compare** reads a source (a folder, a zip, another install's saves or one of the backups made here) and the
//!   title's saves and says, per story slot, profile and storage file, what is the same, different or only on one
//!   side. It writes nothing (a zip is read into memory).
//! - **Back up** copies the title's `saves` and `storage` into a new folder `save-backups\<id>` beside them, with a
//!   `manifest.json` (path, size, SHA-256 of every file), read back before it gets its name.
//! - **Add** puts the chosen story slots in as a NEW version of each (`v<highest + 1>`), as the game writes one: a
//!   finished folder moved in under a free name in one step. Only with a backup that holds exactly the saves as they
//!   are now: once the game reads a slot it removes that slot's older versions (`xgamesave::current`), and the
//!   backup is where they stay. Nothing there is replaced, moved, renamed or deleted; profiles and storage are never
//!   added (they would replace the player's own).
//! - **Undo** moves the version an Add made out of the saves again (into `save-backups`, kept there), only while it
//!   is the newest version, exactly as Add made it, and not the slot's only one.
//!
//! Every change goes through `safefs`'s three functions (new folder, new file, move without replacing). Nothing
//! here deletes anything; nothing runs on its own (at start, on Play, on opening Saves); an interrupted Add leaves
//! either a `.part` folder in `save-backups` (a leftover, safe to delete by hand) or a complete new version.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fetch::R;
use crate::i18n::tr;
use crate::safefs::{self, F, Fail};
use crate::saves::{self, Slot};

/// The folder beside `saves` (in the title's data folder) the backups, records and leftovers are kept in.
pub const AREA: &str = "save-backups";
/// The records of what Add put in, in `AREA`.
const ADDED: &str = "added";
/// A backup's list of its files.
const MANIFEST: &str = "manifest.json";
/// The game's own list in each version of a container (`xgamesave`).
const ENGINE_MANIFEST: &str = "manifest";
/// The suffix of a folder being made (a leftover when it stays).
const PART: &str = ".part";
/// The suffix of a version Undo (or a refused Add) moved out of the saves.
const REMOVED: &str = ".removed";
/// A file larger than this is not a save's.
const MAX_FILE: u64 = 256 << 20;
/// Entries a folder walked may have in all, and how deep it is walked.
const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 10;
/// A save zip, as `fetch` caps one: its own size, what it unpacks to, and its entries.
const ZIP_MAX: u64 = 64 << 20;

// ---- what the window and the classic launcher get ----

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Same,
    Different,
    OnlyHere,
    OnlyThere,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub state: State,
    pub here: Option<u64>,
    pub there: Option<u64>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SlotSide {
    pub slot: Option<Slot>,
    pub version: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SlotDiff {
    pub container: String,
    pub state: State,
    pub here: Option<SlotSide>,
    pub there: Option<SlotSide>,
    pub files: Vec<FileDiff>,
    pub add: bool,
    pub reason: String,
    pub new_version: Option<String>,
    pub drops_here: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ItemDiff {
    pub name: String,
    pub state: State,
    pub files: Vec<FileDiff>,
    pub reason: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub title: String,
    pub dest: String,
    pub source: String,
    pub kind: String,
    pub token: String,
    pub slots: Vec<SlotDiff>,
    pub profiles: Vec<ItemDiff>,
    pub storage: Vec<FileDiff>,
    pub storage_note: String,
    pub ignored: Vec<String>,
    pub problems: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SafeBackup {
    pub id: String,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
    pub slots: Vec<Slot>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Added {
    pub id: String,
    pub container: String,
    pub version: String,
    pub slot: Option<Slot>,
    pub backup: String,
    pub status: String,
    pub can_undo: bool,
    pub reason: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SafeList {
    pub area: String,
    pub backups: Vec<SafeBackup>,
    pub added: Vec<Added>,
    pub leftovers: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Refused {
    pub container: String,
    pub reason: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AddResult {
    pub added: Vec<Added>,
    pub refused: Vec<Refused>,
    pub backup: String,
}

/// A file as read: its path (relative, `/`), size and SHA-256 (hex).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rec {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// A backup's `manifest.json`.
#[derive(Serialize, Deserialize, Debug)]
struct BackupManifest {
    format: u32,
    title: String,
    files: Vec<Rec>,
}

/// What Add put in, written before it is put in (`AREA\added\<id>.json`): what Undo may move out again.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Record {
    format: u32,
    title: String,
    container: String,
    version: String,
    /// The new version's folder, relative to the title's data folder.
    at: String,
    /// The folder the one move put in: the version's, or the first of the folders above it Add made too.
    top: String,
    /// Every file under `top`, relative to the title's data folder.
    files: Vec<Rec>,
    /// The backup made before it.
    backup: String,
    /// The container's entries when the number was chosen (empty: a new container).
    before: Vec<String>,
    slot: Option<Slot>,
    /// The folder Add made and moved in (`top`), as its volume knows it: Undo moves that folder or none.
    volume: u32,
    index: u64,
}

// ---- messages ----

fn why(f: Fail) -> String {
    match f {
        Fail::Linked(p) => tr!("savesafe.linked", path = p.display()),
        Fail::HardLinked(p) => tr!("savesafe.hard_linked", path = p.display()),
        Fail::Exists(p) => tr!("savesafe.exists", path = p.display()),
        Fail::Changed(p) => tr!("savesafe.changed", path = p.display()),
        Fail::BadPath(p) => tr!("savesafe.bad_path", path = p.display()),
        Fail::Io(p, e) if e.kind() == std::io::ErrorKind::NotFound => {
            tr!("savesafe.missing", path = p.display())
        }
        Fail::Io(p, e) => tr!("savesafe.io", path = p.display(), error = e),
        #[cfg(test)]
        Fail::Cut => "cut".to_owned(), // i18n-ignore: test interruptions only
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// `rel` (`/`-separated) under `base`.
fn join(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for c in rel.split('/').filter(|c| !c.is_empty()) {
        p.push(c);
    }
    p
}

fn parent_rel(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(p, _)| p)
}

fn leaf(rel: &str) -> &str {
    rel.rsplit_once('/').map_or(rel, |(_, l)| l)
}

fn sub(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_owned()
    } else {
        format!("{rel}/{name}")
    }
}

/// A title id as the game's config holds it (hex).
fn valid_title(t: &str) -> bool {
    (1..=16).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An id of a backup or record made here (`yyyyMMdd-HHmmss`, then `-<n>`).
fn valid_id(id: &str) -> bool {
    (15..=24).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && id.as_bytes().get(8) == Some(&b'-')
}

fn title_dir(root: &Path, title: &str) -> R<PathBuf> {
    if !valid_title(title) {
        return Err(tr!("savesafe.bad_title", title = title));
    }
    Ok(root.join("data").join(title))
}

// ---- the game's rules (crates/vicity-hle/src/modules/xgamesave.rs), read only ----

/// `xgamesave::file_name`.
fn engine_file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The folder name `xgamesave::container_dir` gives a container.
fn engine_container_dir(name: &str) -> String {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = engine_file_name(name);
    readable.truncate(100);
    format!("{readable}~{hash:016x}")
}

/// `xgamesave::valid_container`.
fn engine_valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// `xgamesave::parse_manifest`.
fn engine_parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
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

/// The version number the game reads an entry of a container as (`xgamesave::current`): `v<u64>`, not `.new`.
fn engine_version(entry: &str) -> Option<u64> {
    if entry.ends_with(".new") {
        return None;
    }
    entry.strip_prefix('v')?.parse::<u64>().ok()
}

fn is_story(name: &str) -> bool {
    saves::is_slot_dir(name)
}

fn is_profile(name: &str) -> bool {
    name.starts_with("Player~") || name.starts_with("SettingsProfileSettings~")
}

fn is_container(name: &str) -> bool {
    is_story(name) || is_profile(name)
}

/// Folders beside the saves that hold other copies of them: never looked into.
fn beside(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "backups"
        || n == "auto-backups"
        || n == AREA
        || n.contains(".vicity-")
        || n.contains(".jaxe-")
}

// ---- trees: a folder (walked without following links, every folder held while walked) or a zip in memory ----

enum Tree {
    Dir(PathBuf),
    Zip(BTreeMap<String, Vec<u8>>),
}

struct Ent {
    rel: String,
    dir: bool,
}

impl Tree {
    /// Every folder and file (not under a folder `skip` names: those are listed, not entered).
    fn walk(&self, skip: &dyn Fn(&str, &str) -> bool) -> R<Vec<Ent>> {
        let mut out = Vec::new();
        match self {
            Tree::Dir(base) => walk_dir(base, "", 0, skip, &mut out)?,
            Tree::Zip(files) => {
                let mut dirs = BTreeSet::new();
                for rel in files.keys() {
                    let mut acc = String::new();
                    let parts: Vec<&str> = rel.split('/').collect();
                    let mut skipped = false;
                    for (i, c) in parts.iter().enumerate() {
                        let parent = acc.clone();
                        acc = sub(&acc, c);
                        if i + 1 == parts.len() {
                            if !skipped {
                                out.push(Ent {
                                    rel: acc.clone(),
                                    dir: false,
                                });
                            }
                        } else if !skipped {
                            if dirs.insert(acc.clone()) {
                                out.push(Ent {
                                    rel: acc.clone(),
                                    dir: true,
                                });
                            }
                            if skip(&parent, c) {
                                skipped = true;
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// The bytes of the file `rel`. `siblings`: the file may share its data with files in other versions of its own
    /// container (the game links unchanged blobs from one version to the next); any other second name is refused.
    fn read(&self, rel: &str, siblings: bool) -> R<Vec<u8>> {
        match self {
            Tree::Zip(files) => files
                .get(rel)
                .cloned()
                .ok_or_else(|| why(Fail::Changed(PathBuf::from(rel)))),
            Tree::Dir(base) => {
                let dirs: Vec<&str> = parent_rel(rel)
                    .split('/')
                    .filter(|c| !c.is_empty())
                    .collect();
                let _held = safefs::pin_under(base, &dirs).map_err(why)?;
                let p = join(base, rel);
                let (data, info) = safefs::read_file(&p, MAX_FILE).map_err(why)?;
                if info.links > 1 && !(siblings && links_are_siblings(&p).map_err(why)?) {
                    return Err(why(Fail::HardLinked(p)));
                }
                Ok(data)
            }
        }
    }
}

fn walk_dir(
    base: &Path,
    rel: &str,
    depth: usize,
    skip: &dyn Fn(&str, &str) -> bool,
    out: &mut Vec<Ent>,
) -> R<()> {
    let dir = join(base, rel);
    // Held while its entries are read and walked: it cannot be swapped for a link meanwhile.
    let _held = safefs::open_dir(&dir, false).map_err(why)?;
    for (name, is_dir) in safefs::list(&dir).map_err(why)? {
        let r = sub(rel, &name);
        out.push(Ent {
            rel: r.clone(),
            dir: is_dir,
        });
        if out.len() > MAX_ENTRIES {
            return Err(tr!("savesafe.too_many", path = base.display()));
        }
        if is_dir && !skip(rel, &name) {
            if depth + 1 > MAX_DEPTH {
                return Err(tr!("savesafe.too_deep", path = dir.join(&name).display()));
            }
            walk_dir(base, &r, depth + 1, skip, out)?;
        }
    }
    Ok(())
}

/// Whether every name of the file `p` is in a version folder of the same container as `p` itself.
fn links_are_siblings(p: &Path) -> F<bool> {
    let grand = |s: &str| -> Option<String> {
        let mut it = s.rsplitn(3, '\\');
        it.next()?;
        it.next()?;
        Some(it.next()?.to_lowercase())
    };
    // Both as the volume names them (no drive, long names): the same container folder, exactly.
    let (own, names) = safefs::link_names(p)?;
    let Some(own_grand) = grand(&own) else {
        return Ok(false);
    };
    Ok(names.len() >= 2 && names.iter().all(|n| grand(n).as_ref() == Some(&own_grand)))
}

// ---- reading a tree as saves ----

/// A container (a story slot or a profile) found in a tree.
struct Cont {
    name: String,
    at: String,
    /// Its entries: name, folder.
    entries: Vec<(String, bool)>,
}

/// A container's newest version as the game would read it.
struct Ver {
    entry: String,
    files: Vec<(Rec, Vec<u8>)>,
    /// Why the game would not take it as it is; None: it would.
    bad: Option<String>,
    slot: Option<Slot>,
}

struct Scan {
    conts: BTreeMap<String, Cont>,
    /// The storage folder's files, relative to it.
    storage: Option<Vec<(Rec, String)>>,
    ignored: Vec<String>,
    problems: Vec<String>,
}

/// The containers, storage and other things in `tree`. `under`: containers and storage only below these top
/// folders (the title's own data folder); empty: anywhere.
fn scan(tree: &Tree, under: &[&str], hash_storage: bool) -> R<Scan> {
    let skip = |parent: &str, name: &str| {
        beside(name)
            || is_container(leaf(parent))
            || (parent.is_empty()
                && !under.is_empty()
                && !under.iter().any(|u| u.eq_ignore_ascii_case(name)))
    };
    let ents = tree.walk(&skip)?;
    let mut found: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut storages: Vec<String> = Vec::new();
    let mut ignored = Vec::new();
    // Each entry: what it lies in (the first container or storage folder on its path).
    for e in &ents {
        let parts: Vec<&str> = e.rel.split('/').collect();
        let top_ok = under.is_empty() || under.iter().any(|u| u.eq_ignore_ascii_case(parts[0]));
        let mut placed = false;
        for (i, c) in parts.iter().enumerate() {
            if beside(c) {
                break;
            }
            let is_last = i + 1 == parts.len();
            if is_container(c) && (!is_last || e.dir) {
                if is_last && top_ok && (under.is_empty() || parts[0].eq_ignore_ascii_case("saves"))
                {
                    found
                        .entry(c.to_lowercase())
                        .or_default()
                        .push((c.to_string(), e.rel.clone()));
                }
                placed = true;
                break;
            }
            if c.eq_ignore_ascii_case("storage") && (!is_last || e.dir) {
                if is_last && top_ok && (under.is_empty() || i == 0) && !storages.contains(&e.rel) {
                    storages.push(e.rel.clone());
                }
                placed = true;
                break;
            }
        }
        if !placed && !e.dir {
            ignored.push(e.rel.clone());
        }
    }
    let mut problems = Vec::new();
    let mut conts = BTreeMap::new();
    for (key, list) in found {
        if list.len() > 1 {
            let places: Vec<String> = list.iter().map(|(_, at)| at.clone()).collect();
            problems.push(tr!(
                "savesafe.ambiguous",
                name = list[0].0,
                places = places.join(", ")
            ));
            continue;
        }
        let (name, at) = list.into_iter().next().unwrap_or_default();
        let prefix = format!("{at}/");
        let entries = ents
            .iter()
            .filter(|e| e.rel.starts_with(&prefix) && !e.rel[prefix.len()..].contains('/'))
            .map(|e| (e.rel[prefix.len()..].to_owned(), e.dir))
            .collect();
        conts.insert(key, Cont { name, at, entries });
    }
    let storage = match storages.len() {
        0 => None,
        1 => {
            let prefix = format!("{}/", storages[0]);
            let mut files = Vec::new();
            for e in ents.iter().filter(|e| !e.dir && e.rel.starts_with(&prefix)) {
                let (size, sha256) = if hash_storage {
                    let data = tree.read(&e.rel, false)?;
                    (data.len() as u64, sha(&data))
                } else {
                    (0, String::new())
                };
                files.push((
                    Rec {
                        path: e.rel[prefix.len()..].to_owned(),
                        size,
                        sha256,
                    },
                    e.rel.clone(),
                ));
            }
            Some(files)
        }
        _ => {
            problems.push(tr!(
                "savesafe.storage_ambiguous",
                places = storages.join(", ")
            ));
            None
        }
    };
    ignored.truncate(50);
    Ok(Scan {
        conts,
        storage,
        ignored,
        problems,
    })
}

/// The committed versions of a container as the game counts them: entry, number.
fn versions(c: &Cont) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = c
        .entries
        .iter()
        .filter_map(|(n, _)| engine_version(n).map(|x| (n.clone(), x)))
        .collect();
    v.sort_by_key(|x| x.1);
    v
}

/// The newest version of `c` (what the game reads), checked to be what the game writes.
fn newest(tree: &Tree, c: &Cont, with_data: bool) -> R<Option<Ver>> {
    let vs = versions(c);
    let Some((entry, number)) = vs.last().cloned() else {
        return Ok(None);
    };
    let mut bad = None;
    if vs.iter().filter(|v| v.1 == number).count() > 1 {
        bad = Some(tr!("savesafe.version_twice", version = number));
    }
    let is_dir = c.entries.iter().any(|(n, d)| *n == entry && *d);
    let mut files = Vec::new();
    let mut slot = None;
    if is_dir {
        let names: Vec<(String, bool)> = match tree {
            Tree::Dir(base) => {
                let vdir = join(base, &sub(&c.at, &entry));
                let dirs: Vec<&str> = c.at.split('/').filter(|x| !x.is_empty()).collect();
                let _held = safefs::pin_under(base, &dirs).map_err(why)?;
                safefs::list(&vdir).map_err(why)?
            }
            Tree::Zip(_) => {
                let prefix = format!("{}/{}/", c.at, entry);
                tree.walk(&|_, _| false)?
                    .into_iter()
                    .filter(|e| e.rel.starts_with(&prefix) && !e.rel[prefix.len()..].contains('/'))
                    .map(|e| (e.rel[prefix.len()..].to_owned(), e.dir))
                    .collect()
            }
        };
        for (n, d) in &names {
            if *d {
                bad.get_or_insert_with(|| tr!("savesafe.not_as_game", what = n));
                continue;
            }
            let data = tree.read(&format!("{}/{}/{}", c.at, entry, n), true)?;
            files.push((
                Rec {
                    path: n.clone(),
                    size: data.len() as u64,
                    sha256: sha(&data),
                },
                if with_data || n == "0" || n == ENGINE_MANIFEST {
                    data
                } else {
                    Vec::new()
                },
            ));
        }
        match files.iter().find(|(r, _)| r.path == ENGINE_MANIFEST) {
            None => {
                bad.get_or_insert_with(|| tr!("savesafe.no_manifest"));
            }
            Some((_, m)) => match engine_parse_manifest(m) {
                None => {
                    bad.get_or_insert_with(|| tr!("savesafe.no_manifest"));
                }
                Some(names) => {
                    let expected: BTreeSet<String> = (0..names.len() - 2)
                        .map(|i| i.to_string())
                        .chain([ENGINE_MANIFEST.to_owned()])
                        .collect();
                    let have: BTreeSet<String> =
                        files.iter().map(|(r, _)| r.path.clone()).collect();
                    if engine_container_dir(&names[0]) != c.name
                        || !engine_valid_container(&names[0])
                    {
                        bad.get_or_insert_with(|| tr!("savesafe.wrong_name", name = c.name));
                    } else if have != expected {
                        bad.get_or_insert_with(|| tr!("savesafe.not_as_game", what = entry));
                    }
                }
            },
        }
        if is_story(&c.name) {
            slot = files
                .iter()
                .find(|(r, _)| r.path == "0")
                .and_then(|(_, d)| saves::parse(d));
            if slot.is_none() {
                bad.get_or_insert_with(|| tr!("savesafe.not_a_story_save"));
            }
        }
        if !with_data {
            for f in &mut files {
                f.1 = Vec::new();
            }
        }
    } else {
        bad = Some(tr!("savesafe.not_as_game", what = entry));
    }
    files.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    Ok(Some(Ver {
        entry,
        files,
        bad,
        slot,
    }))
}

fn diff_files(here: &[Rec], there: &[Rec]) -> (State, Vec<FileDiff>) {
    let mut names: BTreeSet<&str> = here.iter().map(|r| r.path.as_str()).collect();
    names.extend(there.iter().map(|r| r.path.as_str()));
    let mut out = Vec::new();
    for n in names {
        let h = here.iter().find(|r| r.path == n);
        let t = there.iter().find(|r| r.path == n);
        let state = match (h, t) {
            (Some(h), Some(t)) if h.sha256 == t.sha256 && h.size == t.size => State::Same,
            (Some(_), Some(_)) => State::Different,
            (Some(_), None) => State::OnlyHere,
            _ => State::OnlyThere,
        };
        out.push(FileDiff {
            path: n.to_owned(),
            state,
            here: h.map(|r| r.size),
            there: t.map(|r| r.size),
        });
    }
    let state = if here.is_empty() && !there.is_empty() {
        State::OnlyThere
    } else if there.is_empty() && !here.is_empty() {
        State::OnlyHere
    } else if out.iter().all(|f| f.state == State::Same) {
        State::Same
    } else {
        State::Different
    };
    (state, out)
}

// ---- the source ----

/// A source the player picked, opened: the tree, what to show for it, and its folders held.
struct Source {
    tree: Tree,
    shown: String,
    _held: Option<safefs::Pin>,
}

fn open_source(root: &Path, title: &str, tdir: &Path, kind: &str, from: &str) -> R<Source> {
    match kind {
        "folder" | "install" => {
            let p = if kind == "install" {
                saves::other_data(
                    root,
                    title,
                    Path::new(from),
                    saves::local_appdata().as_deref(),
                )
                .ok_or_else(|| tr!("saves.other_none"))?
            } else {
                PathBuf::from(from)
            };
            let held = safefs::pin(&p).map_err(why)?;
            Ok(Source {
                shown: p.display().to_string(),
                tree: Tree::Dir(p),
                _held: Some(held),
            })
        }
        "zip" => {
            let p = PathBuf::from(from);
            let parent = p.parent().ok_or_else(|| why(Fail::BadPath(p.clone())))?;
            let held = safefs::pin(parent).map_err(why)?;
            let (raw, info) = safefs::read_file(&p, ZIP_MAX).map_err(|e| match e {
                Fail::Changed(p) => tr!("savesafe.zip_too_big", path = p.display()),
                e => why(e),
            })?;
            if info.links > 1 {
                return Err(why(Fail::HardLinked(p)));
            }
            Ok(Source {
                shown: p.display().to_string(),
                tree: Tree::Zip(read_zip(&raw, &p)?),
                _held: Some(held),
            })
        }
        "backup" => {
            if !valid_id(from) {
                return Err(tr!("savesafe.no_backup", id = from));
            }
            let dir = tdir.join(AREA).join(from);
            let held = safefs::pin(&dir).map_err(|e| {
                if e.not_found() {
                    tr!("savesafe.no_backup", id = from)
                } else {
                    why(e)
                }
            })?;
            verify_backup(tdir, from)?;
            Ok(Source {
                shown: dir.display().to_string(),
                tree: Tree::Dir(dir),
                _held: Some(held),
            })
        }
        _ => Err(tr!("savesafe.bad_kind", kind = kind)),
    }
}

/// Whether a name in a zip cannot be a file's name as it is on Windows: absolute or with a drive, climbing out
/// (`..`), a stream (`:`), a character or ending Windows does not keep, or a device name (`NUL`, `COM1.txt`).
fn bad_zip_name(name: &str) -> bool {
    let n = name.replace('\\', "/");
    if n.starts_with('/') || n.trim_end_matches('/').is_empty() {
        return true;
    }
    n.trim_end_matches('/').split('/').any(|c| {
        let stem = c
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let numbered = |p: &str| {
            stem.strip_prefix(p).is_some_and(|d| {
                d.chars().count() == 1
                    && d.chars()
                        .all(|x| x.is_ascii_digit() || "\u{b9}\u{b2}\u{b3}".contains(x))
            })
        };
        c.is_empty()
            || c == "."
            || c == ".."
            || c.ends_with('.')
            || c.ends_with(' ')
            || c.chars().any(|x| x < ' ' || "<>:\"|?*".contains(x))
            || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
            || numbered("COM")
            || numbered("LPT")
    })
}

/// The names of a zip's central directory as recorded, one per record (the zip library keeps one entry per name,
/// so a name twice is only seen here). None: not a zip this reads (spanned, Zip64, damaged).
fn central_names(raw: &[u8]) -> Option<Vec<Vec<u8>>> {
    let u16_at = |o: usize| -> Option<usize> {
        Some(u16::from_le_bytes(raw.get(o..o + 2)?.try_into().ok()?) as usize)
    };
    let u32_at = |o: usize| -> Option<usize> {
        Some(u32::from_le_bytes(raw.get(o..o + 4)?.try_into().ok()?) as usize)
    };
    let low = raw.len().saturating_sub(22 + 0xFFFF);
    let eocd = (low..=raw.len().checked_sub(22)?)
        .rev()
        .find(|&i| raw[i..i + 4] == *b"PK\x05\x06")?;
    if u16_at(eocd + 4)? != 0 || u16_at(eocd + 6)? != 0 {
        return None;
    }
    let total = u16_at(eocd + 10)?;
    if total != u16_at(eocd + 8)? || total == 0xFFFF || u32_at(eocd + 16)? == 0xFFFF_FFFF {
        return None;
    }
    let mut at = u32_at(eocd + 16)?;
    let mut names = Vec::new();
    for _ in 0..total {
        if raw.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (n, x, c) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?);
        names.push(raw.get(at + 46..at + 46 + n)?.to_vec());
        at += 46 + n + x + c;
    }
    Some(names)
}

/// A save zip read into memory: refused whole when a name is unsafe, twice (Windows ignores case), both a file and
/// a folder, a link, or when it holds more than a save does.
fn read_zip(raw: &[u8], p: &Path) -> R<BTreeMap<String, Vec<u8>>> {
    let bad = |name: &str| tr!("savesafe.zip_name", path = p.display(), name = name);
    let broken = || tr!("savesafe.zip_broken", path = p.display());
    let names = central_names(raw).ok_or_else(broken)?;
    let mut a = zip::ZipArchive::new(std::io::Cursor::new(raw)).map_err(|_| broken())?;
    if names.len() > fetch_entries() {
        return Err(tr!("savesafe.zip_too_big", path = p.display()));
    }
    if a.len() != names.len() {
        // The same name twice: the library kept one of them.
        return Err(bad(&String::from_utf8_lossy(
            names
                .iter()
                .enumerate()
                .find(|(i, n)| names[..*i].contains(n))
                .map_or(&[][..], |(_, n)| n),
        )));
    }
    let mut seen = BTreeSet::new();
    let mut declared = 0u64;
    for i in 0..a.len() {
        let e = a.by_index_raw(i).map_err(|_| broken())?;
        declared = declared.saturating_add(e.size());
        let link = e.is_symlink() || e.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000);
        let key = e
            .name()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_uppercase()
            .to_lowercase();
        if link || bad_zip_name(e.name()) || !seen.insert(key) {
            return Err(bad(e.name()));
        }
    }
    if declared > ZIP_MAX {
        return Err(tr!("savesafe.zip_too_big", path = p.display()));
    }
    let mut out = BTreeMap::new();
    let mut left = ZIP_MAX;
    for i in 0..a.len() {
        let mut e = a.by_index(i).map_err(|_| broken())?;
        if e.is_dir() {
            continue;
        }
        let name = e.name().replace('\\', "/");
        let mut data = Vec::new();
        (&mut e)
            .take(left + 1)
            .read_to_end(&mut data)
            .map_err(|_| broken())?;
        if data.len() as u64 > left {
            return Err(tr!("savesafe.zip_too_big", path = p.display()));
        }
        left -= data.len() as u64;
        out.insert(name, data);
    }
    // A file's name is not also a folder on another entry's path.
    let keys: BTreeSet<String> = out.keys().map(|k| k.to_lowercase()).collect();
    for k in out.keys() {
        let mut acc = String::new();
        for c in parent_rel(k).split('/').filter(|c| !c.is_empty()) {
            acc = sub(&acc, &c.to_lowercase());
            if keys.contains(&acc) {
                return Err(bad(k));
            }
        }
    }
    Ok(out)
}

fn fetch_entries() -> usize {
    crate::fetch::SAVE_ENTRIES
}

// ---- Compare ----

/// The title's data folder held, and its saves and storage read.
fn read_here(tdir: &Path) -> R<(safefs::Pin, Tree, Scan)> {
    let held = safefs::pin(tdir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_title_dir", path = tdir.display())
        } else {
            why(e)
        }
    })?;
    let tree = Tree::Dir(tdir.to_path_buf());
    let sc = scan(&tree, &["saves", "storage"], true)?;
    Ok((held, tree, sc))
}

/// Where a container `name` the saves do not have yet would go: beside the containers there (one folder), else
/// where the source keeps it if that is the game's layout (`<user>\<configuration>`). None: not known.
fn new_parent(here: &Scan, there_at: &str) -> Option<String> {
    let parents: BTreeSet<String> = here
        .conts
        .values()
        .map(|c| parent_rel(&c.at).to_owned())
        .collect();
    match parents.len() {
        1 => parents.into_iter().next(),
        0 => {
            let parts: Vec<&str> = there_at.split('/').collect();
            if parts.len() < 3 {
                return None;
            }
            let (user, config) = (parts[parts.len() - 3], parts[parts.len() - 2]);
            let ok_user = user.len() == 16 && user.bytes().all(|b| b.is_ascii_hexdigit());
            let ok_config = !config.is_empty() && engine_file_name(config) == config;
            (ok_user && ok_config).then(|| format!("saves/{}/{config}", user.to_ascii_uppercase()))
        }
        _ => None,
    }
}

/// What the source holds against the saves. Only reads, sharing everything it opens (`safefs::looking`): it may
/// run while the game does. Add reads it all again without that.
pub fn compare(root: &Path, title: &str, kind: &str, from: &str) -> R<Preview> {
    safefs::looking(|| Ok(plan(root, title, kind, from)?.0))
}

/// What Add needs of one slot, beside what the window shows.
struct SlotPlan {
    container: String,
    /// The source's version: files with their bytes.
    files: Vec<(Rec, Vec<u8>)>,
    slot: Option<Slot>,
    /// The container's folder in the saves (relative to the title's data folder), and whether it is there yet.
    at: String,
    exists: bool,
    number: u64,
    before: Vec<String>,
}

fn plan(root: &Path, title: &str, kind: &str, from: &str) -> R<(Preview, Vec<SlotPlan>)> {
    let tdir = title_dir(root, title)?;
    let (_held, here_tree, here) = read_here(&tdir)?;
    let src = open_source(root, title, &tdir, kind, from)?;
    let there = scan(&src.tree, &[], true)?;
    let mut problems = there.problems.clone();
    problems.extend(here.problems.iter().cloned());
    let mut keys: BTreeSet<&String> = here.conts.keys().collect();
    keys.extend(there.conts.keys());
    let mut slots = Vec::new();
    let mut profiles = Vec::new();
    let mut plans = Vec::new();
    let mut token = Sha256::new();
    token.update(format!(
        "{title}\n{}\n{kind}\n{}\n",
        tdir.display(),
        src.shown
    ));
    for key in keys {
        let h = here.conts.get(key);
        let t = there.conts.get(key);
        let name = t.or(h).map(|c| c.name.clone()).unwrap_or_default();
        let hv = match h {
            Some(c) => newest(&here_tree, c, false)?,
            None => None,
        };
        let tv = match t {
            Some(c) => newest(&src.tree, c, true)?,
            None => None,
        };
        let hrecs: Vec<Rec> = hv
            .iter()
            .flat_map(|v| v.files.iter().map(|f| f.0.clone()))
            .collect();
        let trecs: Vec<Rec> = tv
            .iter()
            .flat_map(|v| v.files.iter().map(|f| f.0.clone()))
            .collect();
        let (mut state, files) = diff_files(&hrecs, &trecs);
        if h.is_some() && t.is_none() {
            state = State::OnlyHere;
        } else if h.is_none() && t.is_some() {
            state = State::OnlyThere;
        }
        let case_clash = matches!((h, t), (Some(h), Some(t)) if h.name != t.name);
        for c in [h, t].into_iter().flatten() {
            token.update(format!("C {} {}\n", c.name, c.at));
            for (n, d) in &c.entries {
                token.update(format!("E {n} {d}\n"));
            }
        }
        for r in hrecs.iter().chain(trecs.iter()) {
            token.update(format!("F {} {} {}\n", r.path, r.size, r.sha256));
        }
        if !is_story(&name) {
            profiles.push(ItemDiff {
                name,
                state,
                files,
                reason: match state {
                    State::Same => tr!("savesafe.profile_same"),
                    State::OnlyThere => tr!("savesafe.profile_only_there"),
                    _ => tr!("savesafe.profile_not_added"),
                },
            });
            continue;
        }
        // Whether it can be added, and as which version.
        let mut add_plan: Option<SlotPlan> = None;
        let mut new_version = None;
        let mut drops = Vec::new();
        let reason = (|| -> String {
            let Some(t) = t else {
                return tr!("savesafe.slot_only_here");
            };
            let Some(tv) = &tv else {
                return tr!("savesafe.slot_no_version");
            };
            if let Some(b) = &tv.bad {
                return tr!("savesafe.slot_source_bad", why = b);
            }
            if state == State::Same {
                return tr!("savesafe.slot_same");
            }
            if case_clash {
                return tr!(
                    "savesafe.case_clash",
                    here = h.map(|c| c.name.as_str()).unwrap_or(""),
                    there = t.name
                );
            }
            let (at, exists, number, before) = match h {
                Some(h) => {
                    let vs = versions(h);
                    if let Some((n, _)) = vs.iter().find(|(n, x)| *n != format!("v{x}")) {
                        return tr!("savesafe.odd_version", version = n);
                    }
                    let nums: BTreeSet<u64> = vs.iter().map(|v| v.1).collect();
                    if nums.len() != vs.len() {
                        return tr!(
                            "savesafe.version_twice",
                            version = vs.last().map_or(0, |v| v.1)
                        );
                    }
                    // (The game numbers its next save one above: that one must fit too.)
                    let next = vs.last().map_or(Some(1), |v| v.1.checked_add(1));
                    let Some(next) = next.filter(|n| *n < u64::MAX) else {
                        return tr!("savesafe.version_full");
                    };
                    drops = vs.iter().map(|v| v.0.clone()).collect();
                    (
                        h.at.clone(),
                        true,
                        next,
                        h.entries.iter().map(|e| e.0.clone()).collect(),
                    )
                }
                None => {
                    let Some(parent) = new_parent(&here, &t.at) else {
                        return tr!("savesafe.no_place");
                    };
                    (sub(&parent, &t.name), false, 1, Vec::new())
                }
            };
            new_version = Some(format!("v{number}"));
            add_plan = Some(SlotPlan {
                container: t.name.clone(),
                files: tv.files.clone(),
                slot: tv.slot.clone(),
                at,
                exists,
                number,
                before,
            });
            if drops.is_empty() {
                tr!("savesafe.slot_add_new", version = format!("v{number}"))
            } else {
                tr!(
                    "savesafe.slot_add",
                    version = format!("v{number}"),
                    old = drops.join(", ")
                )
            }
        })();
        token.update(format!("S {name} {}\n", add_plan.is_some()));
        slots.push(SlotDiff {
            container: name,
            state,
            here: hv.as_ref().map(|v| SlotSide {
                slot: v.slot.clone(),
                version: v.entry.clone(),
            }),
            there: tv.as_ref().map(|v| SlotSide {
                slot: v.slot.clone(),
                version: v.entry.clone(),
            }),
            files,
            add: add_plan.is_some(),
            reason,
            new_version,
            drops_here: drops,
        });
        plans.extend(add_plan);
    }
    let srecs =
        |s: &Scan| -> Vec<Rec> { s.storage.iter().flatten().map(|(r, _)| r.clone()).collect() };
    let (_, storage) = diff_files(&srecs(&here), &srecs(&there));
    for r in srecs(&here).iter().chain(srecs(&there).iter()) {
        token.update(format!("T {} {} {}\n", r.path, r.size, r.sha256));
    }
    let storage_note = if storage
        .iter()
        .all(|f| f.state == State::Same || f.state == State::OnlyHere)
    {
        String::new()
    } else {
        tr!("savesafe.storage_not_added")
    };
    Ok((
        Preview {
            title: title.to_owned(),
            dest: tdir.display().to_string(),
            source: src.shown.clone(),
            kind: kind.to_owned(),
            token: hex(&token.finalize()),
            slots,
            profiles,
            storage,
            storage_note,
            ignored: there.ignored,
            problems,
        },
        plans,
    ))
}

// ---- Back up ----

/// The title's saves and storage, every file read (`siblings` links allowed only inside a container).
fn current_files(tdir: &Path) -> R<Vec<(Rec, Vec<u8>)>> {
    let tree = Tree::Dir(tdir.to_path_buf());
    let skip = |parent: &str, name: &str| {
        parent.is_empty()
            && !(name.eq_ignore_ascii_case("saves") || name.eq_ignore_ascii_case("storage"))
    };
    let mut out = Vec::new();
    for e in tree.walk(&skip)? {
        let top = e.rel.split('/').next().unwrap_or("");
        if e.dir
            || !e.rel.contains('/')
            || !(top.eq_ignore_ascii_case("saves") || top.eq_ignore_ascii_case("storage"))
        {
            continue;
        }
        let data = tree.read(&e.rel, top.eq_ignore_ascii_case("saves"))?;
        out.push((
            Rec {
                path: e.rel.clone(),
                size: data.len() as u64,
                sha256: sha(&data),
            },
            data,
        ));
    }
    out.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    Ok(out)
}

/// The folder `p`: there, or made (then opened again without delete access, as every other folder held here).
fn ensure_dir(p: &Path) -> R<safefs::Handle> {
    match safefs::open_dir(p, false) {
        Err(e) if e.not_found() => {
            // The handle with delete access closed first: it would shut out the one opened next.
            let made = safefs::create_dir_new(p).map(drop);
            match made {
                Ok(()) | Err(Fail::Exists(_)) => safefs::open_dir(p, false).map_err(why),
                Err(e) => Err(why(e)),
            }
        }
        r => r.map_err(why),
    }
}

/// `AREA\ADDED` (the records of Add) in the title's data folder, there or made, held with `AREA`.
fn area(tdir: &Path) -> R<(PathBuf, Vec<safefs::Handle>)> {
    let p = tdir.join(AREA);
    let mut held = vec![ensure_dir(&p)?];
    held.push(ensure_dir(&p.join(ADDED))?);
    Ok((p.join(ADDED), held))
}

/// Whether anything (a link included) has the name `p`.
fn taken(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// An id from the time now for which none of the names `<dir>\<id><suffix>` is taken.
fn free_id(names: &[(&Path, &str)]) -> R<String> {
    let stamp = crate::start::stamp();
    for n in 1..=99 {
        let id = if n == 1 {
            stamp.clone()
        } else {
            format!("{stamp}-{n}")
        };
        if names
            .iter()
            .all(|(d, s)| !taken(&d.join(format!("{id}{s}"))))
        {
            return Ok(id);
        }
    }
    Err(tr!(
        "savesafe.no_free_name",
        path = names
            .first()
            .map(|n| n.0.display().to_string())
            .unwrap_or_default()
    ))
}

/// The folders of `rel` (a file's path) under `base` made as needed (each new one held in `made`).
fn make_dirs(base: &Path, rel: &str, made: &mut BTreeMap<String, safefs::Handle>) -> F<()> {
    let mut acc = String::new();
    for c in parent_rel(rel).split('/').filter(|c| !c.is_empty()) {
        acc = sub(&acc, c);
        if !made.contains_key(&acc) {
            let h = safefs::create_dir_new(&join(base, &acc))?;
            made.insert(acc.clone(), h);
        }
    }
    Ok(())
}

pub fn backup(root: &Path, title: &str) -> R<SafeBackup> {
    let tdir = title_dir(root, title)?;
    let _held = safefs::pin(&tdir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_title_dir", path = tdir.display())
        } else {
            why(e)
        }
    })?;
    let files = current_files(&tdir)?;
    // (The records' folder too: one Add will need, refused now when it is a link, before anything is written.)
    let (_, _area_held) = area(&tdir)?;
    let area = tdir.join(AREA);
    let id = free_id(&[(&area, ""), (&area, PART)])?;
    let part = area.join(format!("{id}{PART}"));
    let made_err = |e: Fail| {
        tr!(
            "savesafe.backup_failed",
            error = why(e),
            path = part.display()
        )
    };
    let top = safefs::create_dir_new(&part).map_err(made_err)?;
    {
        let mut made = BTreeMap::new();
        for (r, data) in &files {
            make_dirs(&part, &r.path, &mut made).map_err(made_err)?;
            safefs::create_file_new(&join(&part, &r.path), data).map_err(made_err)?;
        }
        let manifest = BackupManifest {
            format: 1,
            title: title.to_owned(),
            files: files.iter().map(|f| f.0.clone()).collect(),
        };
        let text = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        safefs::create_file_new(&part.join(MANIFEST), &text).map_err(made_err)?;
        // Read back whole, as the backup will be read: what is there is exactly what was copied.
        check_files(&part, &want(&manifest.files, ""), false, &[MANIFEST]).map_err(|what| {
            tr!(
                "savesafe.backup_damaged",
                path = part.display(),
                what = what
            )
        })?;
    }
    safefs::move_dir_no_replace(&top, &area.join(&id)).map_err(made_err)?;
    drop(top);
    let recs = verify_backup(&tdir, &id)?;
    Ok(SafeBackup {
        path: area.join(&id).display().to_string(),
        files: recs.len(),
        bytes: recs.iter().map(|r| r.size).sum(),
        slots: slots_of(&files),
        id,
    })
}

/// The story slots of files read (paths relative to a title's data folder), newest version of each.
fn slots_of(files: &[(Rec, Vec<u8>)]) -> Vec<Slot> {
    let mut best: BTreeMap<String, (u64, Slot)> = BTreeMap::new();
    for (r, data) in files {
        let parts: Vec<&str> = r.path.split('/').collect();
        if parts.len() < 3 || parts[parts.len() - 1] != "0" {
            continue;
        }
        let cont = parts[parts.len() - 3];
        let Some(n) = engine_version(parts[parts.len() - 2]) else {
            continue;
        };
        if !is_story(cont) {
            continue;
        }
        if best.get(cont).is_some_and(|b| b.0 >= n) {
            continue;
        }
        if let Some(s) = saves::parse(data) {
            best.insert(cont.to_owned(), (n, s));
        }
    }
    let mut v: Vec<Slot> = best.into_values().map(|b| b.1).collect();
    v.sort_by_key(|s| (!s.autosave, s.index));
    v
}

/// `files` keyed by their path below `top` ("": as they are).
fn want(files: &[Rec], top: &str) -> BTreeMap<String, Rec> {
    files
        .iter()
        .filter_map(|r| {
            let rel = if top.is_empty() {
                Some(r.path.as_str())
            } else {
                r.path.strip_prefix(&format!("{top}/"))
            };
            rel.map(|rel| (rel.to_owned(), r.clone()))
        })
        .collect()
}

/// The folder `dir` holds exactly the files `want` (relative to it; `extra` besides), each with those bytes, one
/// name, not read-only, and no folder that holds none of them. `pinned`: each folder is held while read (a folder of
/// the saves or a finished backup); else the caller holds every folder of it with delete access (one being made).
/// Err: the first path that differs.
fn check_files(
    dir: &Path,
    want: &BTreeMap<String, Rec>,
    pinned: bool,
    extra: &[&str],
) -> Result<(), String> {
    fn plain(base: &Path, rel: &str, out: &mut Vec<Ent>) -> Result<(), String> {
        for (name, is_dir) in safefs::list(&join(base, rel)).map_err(|_| rel.to_owned())? {
            let r = sub(rel, &name);
            out.push(Ent {
                rel: r.clone(),
                dir: is_dir,
            });
            if out.len() > MAX_ENTRIES {
                return Err(r);
            }
            if is_dir {
                plain(base, &r, out)?;
            }
        }
        Ok(())
    }
    let ents = if pinned {
        Tree::Dir(dir.to_path_buf()).walk(&|_, _| false)?
    } else {
        let mut v = Vec::new();
        plain(dir, "", &mut v)?;
        v
    };
    let mut seen = 0;
    for e in ents {
        if e.dir {
            if !want.keys().any(|k| k.starts_with(&format!("{}/", e.rel))) {
                return Err(e.rel);
            }
            continue;
        }
        if extra.contains(&e.rel.as_str()) {
            continue;
        }
        let Some(w) = want.get(&e.rel) else {
            return Err(e.rel);
        };
        let dirs: Vec<&str> = parent_rel(&e.rel).split('/').collect();
        let _held = if pinned {
            Some(safefs::pin_under(dir, &dirs).map_err(|_| e.rel.clone())?)
        } else {
            None
        };
        let (data, info) =
            safefs::read_file(&join(dir, &e.rel), MAX_FILE).map_err(|_| e.rel.clone())?;
        if info.links != 1
            || info.readonly()
            || data.len() as u64 != w.size
            || sha(&data) != w.sha256
        {
            return Err(e.rel);
        }
        seen += 1;
    }
    if seen != want.len() {
        return Err(want.keys().next().cloned().unwrap_or_default());
    }
    Ok(())
}

/// Whether a backup manifest's path is one a backup holds: plain names under `saves` or `storage`.
fn backed_path(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or("");
    (top == "saves" || top == "storage")
        && path.split('/').all(|c| !c.is_empty() && !bad_zip_name(c))
}

/// A backup made here, read whole and checked against its manifest; its files.
fn verify_backup(tdir: &Path, id: &str) -> R<Vec<Rec>> {
    if !valid_id(id) {
        return Err(tr!("savesafe.no_backup", id = id));
    }
    let dir = tdir.join(AREA).join(id);
    let _held = safefs::pin(&dir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_backup", id = id)
        } else {
            why(e)
        }
    })?;
    let damaged = |what: &str| tr!("savesafe.backup_damaged", path = dir.display(), what = what);
    let (raw, info) =
        safefs::read_file(&dir.join(MANIFEST), MAX_FILE).map_err(|_| damaged(MANIFEST))?;
    if info.links != 1 {
        return Err(damaged(MANIFEST));
    }
    let m: BackupManifest = serde_json::from_slice(&raw).map_err(|_| damaged(MANIFEST))?;
    let mut keys = BTreeSet::new();
    for r in &m.files {
        if m.format != 1 || !backed_path(&r.path) || !keys.insert(r.path.to_lowercase()) {
            return Err(damaged(&r.path));
        }
    }
    check_files(&dir, &want(&m.files, ""), true, &[MANIFEST]).map_err(|what| damaged(&what))?;
    Ok(m.files)
}

// ---- Add ----

/// Test only: called just before a version is moved in (another writer at that moment).
#[cfg(test)]
type Hook = Option<Box<dyn Fn(&Path)>>;

thread_local! {
    #[cfg(test)]
    static BEFORE_MOVE: std::cell::RefCell<Hook> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_before_move(f: Hook) {
    BEFORE_MOVE.with(|b| *b.borrow_mut() = f);
}

pub fn add(
    root: &Path,
    title: &str,
    kind: &str,
    from: &str,
    chosen: &[String],
    token: &str,
    backup_id: &str,
) -> R<AddResult> {
    if chosen.is_empty() {
        return Err(tr!("savesafe.none_chosen"));
    }
    let tdir = title_dir(root, title)?;
    let _held = safefs::pin(&tdir).map_err(why)?;
    let (preview, plans) = plan(root, title, kind, from)?;
    if preview.token != token {
        return Err(tr!("savesafe.compare_again"));
    }
    for c in chosen {
        if !plans.iter().any(|p| &p.container == c) {
            return Err(tr!("savesafe.cannot_add", name = c));
        }
    }
    // The backup holds exactly the saves and storage as they are now.
    let backed = verify_backup(&tdir, backup_id)?;
    let now: Vec<Rec> = current_files(&tdir)?.into_iter().map(|f| f.0).collect();
    if now != backed {
        return Err(tr!("savesafe.backup_stale", id = backup_id));
    }
    let mut result = AddResult {
        added: Vec::new(),
        refused: Vec::new(),
        backup: backup_id.to_owned(),
    };
    for p in plans.iter().filter(|p| chosen.contains(&p.container)) {
        match place(&tdir, title, p, backup_id, &backed) {
            Ok(a) => result.added.push(a),
            Err(reason) => result.refused.push(Refused {
                container: p.container.clone(),
                reason,
            }),
        }
    }
    Ok(result)
}

/// The entries of the folder `rel` under the title's data folder (none when it is not there).
fn entries(tdir: &Path, rel: &str) -> R<Option<Vec<String>>> {
    let dirs: Vec<&str> = rel.split('/').collect();
    let _held = match safefs::pin_under(tdir, &dirs) {
        Ok(h) => h,
        Err(e) if e.not_found() => return Ok(None),
        Err(e) => return Err(why(e)),
    };
    Ok(Some(
        safefs::list(&join(tdir, rel))
            .map_err(why)?
            .into_iter()
            .map(|e| e.0)
            .collect(),
    ))
}

fn place(tdir: &Path, title: &str, p: &SlotPlan, backup_id: &str, backed: &[Rec]) -> R<Added> {
    let version = format!("v{}", p.number);
    let at = sub(&p.at, &version);
    // The first folder of the new version's path that is not there yet: the one moved in.
    let mut top = at.clone();
    if !p.exists {
        let mut acc = String::new();
        for c in p.at.split('/') {
            acc = sub(&acc, c);
            if entries(tdir, &acc)?.is_none() {
                top = acc;
                break;
            }
        }
    }
    let (records, _area_held) = area(tdir)?;
    let base = tdir.join(AREA);
    let id = free_id(&[(&base, ".add.part"), (&base, REMOVED), (&records, ".json")])?;
    let part = base.join(format!("{id}.add.part"));
    let fail = |e: Fail| tr!("savesafe.add_failed", error = why(e), path = part.display());
    // The files as the source holds them now: the ones compared.
    let mut files = Vec::new();
    let inner = at[top.len()..].trim_start_matches('/').to_owned();
    for (r, data) in &p.files {
        if sha(data) != r.sha256 {
            return Err(tr!("savesafe.compare_again"));
        }
        files.push((sub(&inner, &r.path), data));
    }
    let staged = safefs::create_dir_new(&part).map_err(fail)?;
    let mut made = BTreeMap::new();
    for (rel, data) in &files {
        make_dirs(&part, rel, &mut made).map_err(fail)?;
        safefs::create_file_new(&join(&part, rel), data).map_err(fail)?;
    }
    let record = Record {
        format: 1,
        title: title.to_owned(),
        container: p.container.clone(),
        version: version.clone(),
        at: at.clone(),
        top: top.clone(),
        files: files
            .iter()
            .map(|(rel, data)| Rec {
                path: sub(&top, rel),
                size: data.len() as u64,
                sha256: sha(data),
            })
            .collect(),
        backup: backup_id.to_owned(),
        before: p.before.clone(),
        slot: p.slot.clone(),
        volume: staged.info.volume,
        index: staged.info.index,
    };
    let text = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    safefs::create_file_new(&records.join(format!("{id}.json")), &text).map_err(fail)?;
    // Read back before it goes in (every folder of it held since it was made).
    check_files(&part, &want(&record.files, &top), false, &[])
        .map_err(|what| changed(&record, &what))?;
    drop(made);
    // Nothing came into the container since the number was chosen.
    let parent = parent_rel(&top).to_owned();
    let target_held =
        safefs::pin_under(tdir, &parent.split('/').collect::<Vec<_>>()).map_err(why)?;
    let now = entries(tdir, &p.at)?.unwrap_or_default();
    if now != p.before {
        return Err(tr!("savesafe.container_changed", name = p.container));
    }
    #[cfg(test)]
    BEFORE_MOVE.with(|b| {
        if let Some(f) = b.borrow().as_ref() {
            f(&join(tdir, &p.at));
        }
    });
    safefs::move_dir_no_replace(&staged, &join(tdir, &top)).map_err(|e| match e {
        Fail::Exists(_) => tr!("savesafe.container_changed", name = p.container),
        e => fail(e),
    })?;
    // In: the container holds what it held plus this version, and what it held is what the backup holds. The folder
    // moved in stays held by `staged` (nobody renames it meanwhile), so it is read without pins of its own.
    let ok = (|| -> R<()> {
        check_files(&join(tdir, &top), &want(&record.files, &top), false, &[])
            .map_err(|what| changed(&record, &what))?;
        let mut want = p.before.clone();
        want.push(version.clone());
        want.sort();
        let now: Vec<String> = if p.exists {
            entries(tdir, &p.at)?.unwrap_or_default()
        } else {
            // (Inside the folder moved in: listed, not pinned.)
            safefs::list(&join(tdir, &p.at))
                .map_err(why)?
                .into_iter()
                .map(|e| e.0)
                .collect()
        };
        if now != want {
            return Err(tr!("savesafe.container_changed", name = p.container));
        }
        if p.exists {
            // The container's other versions, ours left out, against the backup.
            let tree = Tree::Dir(join(tdir, &p.at));
            let mut held = Vec::new();
            for e in tree.walk(&|parent, name| parent.is_empty() && name == version)? {
                if !e.dir {
                    let data = tree.read(&e.rel, true)?;
                    held.push(Rec {
                        path: sub(&p.at, &e.rel),
                        size: data.len() as u64,
                        sha256: sha(&data),
                    });
                }
            }
            held.sort_by(|a, b| a.path.cmp(&b.path));
            let prefix = format!("{}/", p.at);
            let kept: Vec<Rec> = backed
                .iter()
                .filter(|r| r.path.starts_with(&prefix))
                .cloned()
                .collect();
            if held != kept {
                return Err(tr!("savesafe.container_changed", name = p.container));
            }
        }
        Ok(())
    })();
    drop(target_held);
    if let Err(reason) = ok {
        // Out again through the handle it went in by (kept in the backups' folder), the rest left as it is.
        let to = tdir.join(AREA).join(format!("{id}{REMOVED}"));
        return Err(match safefs::move_dir_no_replace(&staged, &to) {
            Ok(()) => tr!("savesafe.add_taken_back", why = reason, path = to.display()),
            Err(e) => tr!("savesafe.add_not_taken_back", why = reason, error = why(e)),
        });
    }
    drop(staged);
    Ok(added_of(
        &id,
        &record,
        "active",
        true,
        tr!("savesafe.status_active"),
    ))
}

fn changed(rec: &Record, what: &str) -> String {
    tr!(
        "savesafe.version_changed",
        version = rec.version,
        what = what
    )
}

/// Moves what the record put in (`top`) out of the saves into `AREA\<id>.removed`, as one move of that folder:
/// only the very folder Add made (the same volume and index), holding exactly the record's files.
fn move_out(tdir: &Path, rec: &Record, id: &str) -> R<PathBuf> {
    let to = tdir.join(AREA).join(format!("{id}{REMOVED}"));
    let top = join(tdir, &rec.top);
    let parent: Vec<&str> = parent_rel(&rec.top).split('/').collect();
    let _held = safefs::pin_under(tdir, &parent).map_err(why)?;
    let h = safefs::open_dir(&top, true).map_err(why)?;
    if h.info.volume != rec.volume || h.info.index != rec.index {
        return Err(changed(rec, &rec.top));
    }
    // Read again while held (nobody renames it now): what moves is what the record names.
    check_files(&top, &want(&rec.files, &rec.top), false, &[])
        .map_err(|what| changed(rec, &what))?;
    safefs::move_dir_no_replace(&h, &to).map_err(why)?;
    Ok(to)
}

fn added_of(id: &str, rec: &Record, status: &str, can_undo: bool, reason: String) -> Added {
    Added {
        id: id.to_owned(),
        container: rec.container.clone(),
        version: rec.version.clone(),
        slot: rec.slot.clone(),
        backup: rec.backup.clone(),
        status: status.to_owned(),
        can_undo,
        reason,
    }
}

// ---- Undo and the list ----

/// A record of Add, read and checked to name only what Add could have made: a version folder `v<n>` of the
/// container it names, under `saves`, and `top` that folder or one above it within the saves.
fn read_record(tdir: &Path, title: &str, id: &str) -> R<Record> {
    if !valid_id(id) {
        return Err(tr!("savesafe.no_record", id = id));
    }
    let dir = tdir.join(AREA).join(ADDED);
    let _held = safefs::pin(&dir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_record", id = id)
        } else {
            why(e)
        }
    })?;
    let bad = || tr!("savesafe.bad_record", id = id);
    let (raw, info) =
        safefs::read_file(&dir.join(format!("{id}.json")), MAX_FILE).map_err(|e| {
            if e.not_found() {
                tr!("savesafe.no_record", id = id)
            } else {
                why(e)
            }
        })?;
    if info.links != 1 {
        return Err(bad());
    }
    let r: Record = serde_json::from_slice(&raw).map_err(|_| bad())?;
    let parts: Vec<&str> = r.at.split('/').collect();
    let n = parts.len();
    let ok = r.format == 1
        && r.title.eq_ignore_ascii_case(title)
        && n >= 3
        && parts[0] == "saves"
        && parts.iter().all(|c| !c.is_empty() && !bad_zip_name(c))
        && parts[n - 2] == r.container
        && is_story(&r.container)
        && parts[n - 1] == r.version
        && engine_version(&r.version).is_some_and(|x| format!("v{x}") == r.version)
        && (r.top == r.at || r.at.starts_with(&format!("{}/", r.top)))
        && (r.top == "saves" || r.top.starts_with("saves/"))
        && !r.files.is_empty()
        && r.files
            .iter()
            .all(|f| f.path.starts_with(&format!("{}/", r.at)));
    if !ok {
        return Err(bad());
    }
    Ok(r)
}

/// Where a record's version stands now (read only): status, whether Undo may take it out, why.
fn status(tdir: &Path, id: &str, rec: &Record) -> (String, bool, String) {
    let cont = parent_rel(&rec.at);
    let present = match entries(tdir, cont) {
        Ok(Some(e)) => e,
        Ok(None) => Vec::new(),
        Err(e) => return ("changed".into(), false, e),
    };
    if !present.contains(&rec.version) {
        return if taken(&tdir.join(AREA).join(format!("{id}{REMOVED}"))) {
            ("gone".into(), false, tr!("savesafe.status_gone"))
        } else if taken(&tdir.join(AREA).join(format!("{id}.add.part"))) {
            ("notPlaced".into(), false, tr!("savesafe.status_not_placed"))
        } else {
            (
                "gone".into(),
                false,
                tr!("savesafe.status_removed_elsewhere"),
            )
        };
    }
    let mine = engine_version(&rec.version).unwrap_or(0);
    let others: Vec<u64> = present
        .iter()
        .filter(|e| **e != rec.version)
        .filter_map(|e| engine_version(e))
        .collect();
    if others.iter().any(|&x| x >= mine) {
        return ("notNewest".into(), false, tr!("savesafe.status_not_newest"));
    }
    if let Err(what) = check_files(
        &join(tdir, &rec.top),
        &want(&rec.files, &rec.top),
        true,
        &[],
    ) {
        return ("changed".into(), false, changed(rec, &what));
    }
    // A container Add made itself goes as a whole; else an older version must stay, or the slot would be empty.
    let made_container = rec.top != rec.at;
    if made_container {
        let only = present.len() == 1;
        if !only {
            return (
                "changed".into(),
                false,
                tr!("savesafe.status_container_used"),
            );
        }
        return ("active".into(), true, tr!("savesafe.status_active"));
    }
    if others.is_empty() {
        return (
            "active".into(),
            false,
            tr!("savesafe.status_only_version", backup = rec.backup),
        );
    }
    ("active".into(), true, tr!("savesafe.status_active"))
}

pub fn undo(root: &Path, title: &str, id: &str) -> R<String> {
    let tdir = title_dir(root, title)?;
    let _held = safefs::pin(&tdir).map_err(why)?;
    let rec = read_record(&tdir, title, id)?;
    let (_, can, why_not) = status(&tdir, id, &rec);
    if !can {
        return Err(tr!("savesafe.undo_refused", why = why_not));
    }
    let to = move_out(&tdir, &rec, id)?;
    Ok(tr!(
        "savesafe.undone",
        version = rec.version,
        name = rec.container,
        path = to.display()
    ))
}

/// The backups, the leftovers and what Add put in, with where each stands. Only reads, sharing everything it
/// opens (`safefs::looking`): it may run while the game does. Undo checks again without that.
pub fn list(root: &Path, title: &str) -> R<SafeList> {
    safefs::looking(|| list_now(root, title))
}

fn list_now(root: &Path, title: &str) -> R<SafeList> {
    let tdir = title_dir(root, title)?;
    let area = tdir.join(AREA);
    let mut out = SafeList {
        area: area.display().to_string(),
        backups: Vec::new(),
        added: Vec::new(),
        leftovers: Vec::new(),
    };
    let _held = match safefs::pin(&area) {
        Ok(h) => h,
        Err(e) if e.not_found() => return Ok(out),
        Err(e) => return Err(why(e)),
    };
    for (name, dir) in safefs::list(&area).map_err(why)? {
        if !dir {
            continue;
        }
        if name.ends_with(PART) || name.ends_with(REMOVED) {
            out.leftovers.push(name);
            continue;
        }
        if !valid_id(&name) {
            continue;
        }
        // The list is read from the manifest (the slots from the files it names); Compare and Add check it whole.
        let dir = area.join(&name);
        let read = (|| -> R<SafeBackup> {
            let _h = safefs::open_dir(&dir, false).map_err(why)?;
            let (raw, _) = safefs::read_file(&dir.join(MANIFEST), MAX_FILE).map_err(why)?;
            let m: BackupManifest = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            let tree = Tree::Dir(dir.clone());
            let mut heads = Vec::new();
            if m.files.iter().any(|r| !backed_path(&r.path)) {
                return Err(name.clone());
            }
            for r in m.files.iter().filter(|r| r.path.ends_with("/0")) {
                if let Ok(d) = tree.read(&r.path, false) {
                    heads.push((r.clone(), d));
                }
            }
            Ok(SafeBackup {
                id: name.clone(),
                path: dir.display().to_string(),
                files: m.files.len(),
                bytes: m.files.iter().map(|r| r.size).sum(),
                slots: slots_of(&heads),
            })
        })();
        match read {
            Ok(b) => out.backups.push(b),
            Err(_) => out.leftovers.push(name),
        }
    }
    out.backups.sort_by(|a, b| b.id.cmp(&a.id));
    if let Ok(recs) = safefs::list(&area.join(ADDED)) {
        for (name, dir) in recs {
            let Some(id) = name.strip_suffix(".json").filter(|_| !dir) else {
                continue;
            };
            match read_record(&tdir, title, id) {
                Ok(rec) => {
                    let (st, can, reason) = status(&tdir, id, &rec);
                    out.added.push(added_of(id, &rec, &st, can, reason));
                }
                Err(e) => {
                    // A record cut short as it was written: that Add stopped before anything went in.
                    let unplaced = taken(&area.join(format!("{id}.add.part")));
                    out.added.push(Added {
                        id: id.to_owned(),
                        container: String::new(),
                        version: String::new(),
                        slot: None,
                        backup: String::new(),
                        status: if unplaced { "notPlaced" } else { "changed" }.into(),
                        can_undo: false,
                        reason: if unplaced {
                            tr!("savesafe.status_not_placed")
                        } else {
                            e
                        },
                    })
                }
            }
        }
    }
    out.added.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(out)
}

#[cfg(test)]
mod tests;
