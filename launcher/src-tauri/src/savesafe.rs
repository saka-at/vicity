//! Saves: Compare, Back up and Add (#142, kept small on purpose).
//!
//! - **Compare** reads a source (a folder, a zip, another install's saves, one of the backups made here, or one of
//!   the older backups the launcher made before: `backups\<time>`, `auto-backups\save-<time>`) and the title's saves
//!   and says, per story slot, profile and storage file, what is the same, different or only on one side. It writes
//!   nothing (a zip is read into memory).
//! - **Back up** copies the title's `saves` and `storage` into a new folder `save-backups\<title>-<time>` beside
//!   them, with a `manifest.json` (path, size, SHA-256 of every file), read back before it gets its name.
//! - **Add** puts the chosen story slots in as a NEW version of each (`v<highest + 1>`), as the game writes one: a
//!   finished, sealed folder moved in under a free name in one step. Only with a backup that holds exactly the saves
//!   as they are now, held open (with the saves) from that check through the move: once the game reads a slot it
//!   removes that slot's older versions (`xgamesave::current`), and the backup is where they stay. The move is
//!   final: nothing Add put in is ever moved or removed by the launcher again (a doubt after it is reported, not
//!   acted on). Nothing there is replaced, moved, renamed or deleted; profiles and storage are never added.
//!
//! Every change goes through `safefs`'s three functions (new folder, new file, move without replacing). Nothing
//! here deletes anything; nothing runs on its own (at start, on Play, on opening Saves), and [`gate`] only refuses:
//! work another part of the launcher left pending (Tune, an install) is never finished from here. An interrupted Add
//! leaves either an unfinished `.add.part` folder in `save-backups` or a complete new version.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fetch::R;
use crate::i18n::tr;
use crate::safefs::{self, F, Fail};
use crate::saves::{self, Slot};

/// The folder beside `saves` (in the title's data folder) the backups and unfinished copies are kept in.
pub const AREA: &str = "save-backups";
/// A backup's list of its files.
const MANIFEST: &str = "manifest.json";
/// The game's own list in each version of a container (`xgamesave`).
const ENGINE_MANIFEST: &str = "manifest";
/// The suffix of a backup being made (unfinished when it stays).
const PART: &str = ".part";
/// The suffix of a version being made for Add (unfinished when it stays).
const ADD_PART: &str = ".add.part";
/// The only user's folder under `saves`: `{xuser::XUID:016X}` (`xgamesave::Provider::open`).
const ENGINE_USER: &str = "0009000000000001";
/// How deep a folder is walked.
const MAX_DEPTH: usize = 10;
/// What is read as saves at most. Each is checked before anything it bounds is read or kept: sizes from the handles
/// before the bytes, counts while parsing.
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// A file larger than this is not a save's.
    file: u64,
    /// What a backup may hold in all (its files; its manifest aside). Back up refuses more, so no backup made here
    /// is one its own check refuses.
    total: u64,
    /// Entries a folder walked may have in all, and files a backup's manifest may list.
    entries: usize,
    /// A backup's manifest.
    manifest: u64,
    /// What the versions a source offers may hold in all (they are kept in memory until they are put in).
    source: u64,
}
const LIMITS: Limits = Limits {
    file: 256 << 20,
    total: 4 << 30,
    entries: 20_000,
    manifest: 32 << 20,
    source: 1 << 30,
};
thread_local! {
    #[cfg(test)]
    static TEST_LIMITS: std::cell::Cell<Option<Limits>> = const { std::cell::Cell::new(None) };
}
fn lim() -> Limits {
    #[cfg(test)]
    if let Some(l) = TEST_LIMITS.with(|c| c.get()) {
        return l;
    }
    LIMITS
}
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

/// A version Add put in. `status`: "added", or "check" when something looked different after the move (it is in
/// all the same, and stays: `message` says what to look at).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Added {
    pub container: String,
    pub version: String,
    pub slot: Option<Slot>,
    pub backup: String,
    pub status: String,
    pub message: String,
}

/// The backups' folder as the window lists it. `unknown`: folders there that could not be read as a backup made
/// here (never to be taken for disposable); `unfinished`: copies a Back up or Add did not finish (`.part`).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SafeList {
    pub title: String,
    pub dest: String,
    pub area: String,
    pub backups: Vec<SafeBackup>,
    pub unknown: Vec<String>,
    pub unfinished: Vec<String>,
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
    pub title: String,
    pub dest: String,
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

// ---- messages ----

fn why(f: Fail) -> String {
    match f {
        Fail::Linked(p) => tr!("savesafe.linked", path = p.display()),
        Fail::HardLinked(p) => tr!("savesafe.hard_linked", path = p.display()),
        Fail::Exists(p) => tr!("savesafe.exists", path = p.display()),
        Fail::TooBig(p) => tr!("savesafe.too_big", path = p.display()),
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

/// An id of a backup made here for `title` (`<title>-yyyyMMdd-HHmmss`, then `-<n>`): another title's never passes.
fn valid_id(id: &str, title: &str) -> bool {
    let Some(stamp) = id.strip_prefix(title).and_then(|r| r.strip_prefix('-')) else {
        return false;
    };
    (15..=18).contains(&stamp.len())
        && stamp.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && stamp.as_bytes().get(8) == Some(&b'-')
        && !stamp.ends_with('-')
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

/// `xgamesave::parse_manifest`, stopped (None) once it names more than `max` names: the version folder's own
/// files bound what its manifest may list, so a manifest of many empty names is refused while it is read.
fn engine_parse_manifest(bytes: &[u8], max: usize) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        if out.len() >= max {
            return None;
        }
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

/// `xgamesave::decode`: the container name an old-layout folder (no `~`) stands for; None for other folders.
fn engine_decode(file: &str) -> Option<String> {
    if file.contains('.') || file.contains('~') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// The slot a story container's folder is for (`SARC0001` of `SARC0001~<hash>`).
fn base_name(container: &str) -> &str {
    container.split_once('~').map_or(container, |(n, _)| n)
}

/// The story slots the game writes, and the only ones added: `SARC0000` to `SARC0014` (the manual saves; header
/// number 0 to 14, no Autosave mark) and `SARC0015` (the Autosave; number 15, mark 0x10000), as `saves.rs` reads
/// the header. The slot's number, from the container's exact name.
fn game_slot(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("SARC")?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|n| *n <= 15)
}

/// Whether the folder `container` and the raw header of its blob `0` are one slot exactly as the game writes it:
/// the folder is the container's own name (`xgamesave::container_dir`, hash included), the header names exactly
/// that container at 0x128 (then only zeros), carries its number at 0x15C and the Autosave mark at 0x150 only for
/// the Autosave. Nothing is read the way the load menu shows it (no punctuation dropped, no number guessed).
fn slot_identity(container: &str, raw: &[u8]) -> bool {
    let name = base_name(container);
    let Some(n) = game_slot(name) else {
        return false;
    };
    let u32_at = |o: usize| u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
    let mut field = [0u8; 0x28];
    field[..name.len()].copy_from_slice(name.as_bytes());
    container == engine_container_dir(name)
        && raw.len() >= 0x170
        && &raw[..4] == b"ASAV"
        && u32_at(0x8) == 1
        && raw[0x128..0x150] == field
        && u32_at(0x15C) == n
        && u32_at(0x150) == if n == 15 { 0x10000 } else { 0 }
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

/// Folders beside the saves that hold other copies of them: never looked into. (`save-backup-<time>`: what an older
/// import moved aside in the install's `data`; `vicity-tune`: Tune's copy of the saves, in `data` too.) A backup is
/// compared only when picked as one; what is being made (`.part`, `.add.part`, inside `AREA`) never.
fn beside(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "backups"
        || n == "auto-backups"
        || n == AREA
        || n == "vicity-tune"
        || n.starts_with("save-backup-")
        || n.ends_with(PART)
        || n.contains(".vicity-")
        || n.contains(".jaxe-")
}

/// The first folder on the path `p` that is one of the launcher's own copies of the saves or work folders: a
/// title's older backups and safe backups (`backups`, `auto-backups`, `save-backups` in `data\<title>`), Tune's
/// copy, what an older import set aside, a copy being made ([`beside`]). Picked as a folder to compare (it or
/// anything in it), it is refused: an older backup is compared only as one (`own`, `play`), a safe backup only as
/// a backup.
fn managed_at(p: &Path) -> Option<String> {
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    names
        .iter()
        .enumerate()
        .find(|(i, n)| {
            let l = n.to_ascii_lowercase();
            if l == "backups" || l == "auto-backups" || l == AREA {
                // (Only beside a title's saves, `data\<title>\<name>`: elsewhere a folder of that name is the
                // player's own.)
                *i >= 2 && valid_title(&names[i - 1]) && names[i - 2].eq_ignore_ascii_case("data")
            } else {
                beside(n)
            }
        })
        .map(|(_, n)| n.clone())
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
    /// `max`: larger is refused before it is read.
    fn read(&self, rel: &str, siblings: bool, max: u64) -> R<Vec<u8>> {
        match self {
            Tree::Zip(files) => match files.get(rel) {
                Some(d) if d.len() as u64 > max => Err(why(Fail::TooBig(PathBuf::from(rel)))),
                Some(d) => Ok(d.clone()),
                None => Err(why(Fail::Changed(PathBuf::from(rel)))),
            },
            Tree::Dir(base) => {
                let dirs: Vec<&str> = parent_rel(rel)
                    .split('/')
                    .filter(|c| !c.is_empty())
                    .collect();
                let _held = safefs::pin_under(base, &dirs).map_err(why)?;
                let p = join(base, rel);
                let (data, info) = safefs::read_file(&p, max.min(lim().file)).map_err(why)?;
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
        if out.len() > lim().entries {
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
    // The container folder a name lies in, when it lies in one of its versions (`v<n>`) and nowhere else.
    let grand = |s: &str| -> Option<String> {
        let mut it = s.rsplitn(3, '\\');
        it.next()?;
        engine_version(it.next()?)?;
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
                    let data = tree.read(&e.rel, false, lim().file)?;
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

/// The newest version of `c` (what the game reads), checked to be what the game writes. `left`: what the versions
/// kept (`with_data`) may still hold; each file is refused before it is read when it would not fit.
fn newest(tree: &Tree, c: &Cont, with_data: bool, left: &mut u64) -> R<Option<Ver>> {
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
            let max = if with_data { *left } else { lim().file };
            let data = tree.read(&format!("{}/{}/{}", c.at, entry, n), true, max)?;
            if with_data {
                *left -= data.len() as u64;
            }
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
            Some((_, m)) => match engine_parse_manifest(m, files.len() + 1) {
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
    _backup: Option<Held>,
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
            // (Whole, with `.` and `..` worked out as Windows works them out, so no relative path slips by.)
            if kind == "folder"
                && let Some(name) =
                    managed_at(&std::path::absolute(&p).unwrap_or_else(|_| p.clone()))
            {
                return Err(tr!(
                    "savesafe.managed_folder",
                    path = p.display(),
                    name = name
                ));
            }
            let held = safefs::pin(&p).map_err(why)?;
            Ok(Source {
                shown: p.display().to_string(),
                tree: Tree::Dir(p),
                _held: Some(held),
                _backup: None,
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
                _backup: None,
            })
        }
        "backup" => {
            // Read whole and checked as Add checks it, and held while it is compared.
            let (_, held) = verify_backup(tdir, title, from)?;
            let dir = tdir.join(AREA).join(from);
            Ok(Source {
                shown: dir.display().to_string(),
                tree: Tree::Dir(dir),
                _held: None,
                _backup: Some(held),
            })
        }
        "own" | "play" => {
            // An older backup, read only: held with every folder above it (none a link) while it is compared.
            let (dir, held) = older(root, title, kind, from)?;
            Ok(Source {
                shown: dir.display().to_string(),
                tree: Tree::Dir(dir),
                _held: Some(held),
                _backup: None,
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
    let mut files = BTreeSet::new();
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
        // Bounded as a folder walked is: so deep at most, and names no longer than Windows keeps.
        let deep = key.split('/').count() > MAX_DEPTH || key.len() > 1024;
        if link || deep || bad_zip_name(e.name()) || !seen.insert(key.clone()) {
            return Err(bad(e.name()));
        }
        if !e.is_dir() {
            files.insert(key);
        }
    }
    if declared > ZIP_MAX {
        return Err(tr!("savesafe.zip_too_big", path = p.display()));
    }
    // Every folder the names imply, with them: bounded too, and no file's name is also a folder on another entry's
    // path (folders named on their own included).
    let mut implied = BTreeSet::new();
    let mut path_bytes = 0usize;
    for k in &seen {
        let mut acc = String::new();
        for c in k.split('/') {
            if !acc.is_empty() && files.contains(&acc) {
                return Err(bad(k));
            }
            acc = sub(&acc, c);
            if implied.insert(acc.clone()) {
                path_bytes += acc.len();
            }
        }
        if implied.len() > lim().entries || path_bytes > (1 << 20) {
            return Err(tr!("savesafe.zip_too_big", path = p.display()));
        }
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
    Ok(out)
}

fn fetch_entries() -> usize {
    crate::fetch::SAVE_ENTRIES
}

// ---- the lock, the gate and the title ----

/// The name of the one lock of save changes, the same in both launchers (`release\vicity.ps1` takes it by this
/// name): a named mutex for the Windows session.
pub const LOCK_NAME: &str = r"Local\ViCity.SaveChange";

/// Held by Compare, Back up and Add for their whole run (both launchers run them here: the window and vicity.exe's
/// command line), and by every start of the game (Play, Tune, the Benchmark: `start::start_observed`; the classic
/// launcher's Start-Game) from its own preparing up to the game's start. A Tune and the Benchmark hold it from before
/// their copy of the saves (or the put-back of an earlier one) until everything is put back (`tune::admit`), and the
/// put-back of a Tune cut short takes it too (`tune::recover`): what they put back never undoes an Add. So no game
/// starts while saves change, and what checks that the game does not run checks it under this lock. Dropped on the
/// thread that took it; that thread may take it again (a Tune's own starts of the game).
pub struct SaveLock(#[allow(dead_code)] safefs::NamedLock);

impl SaveLock {
    /// For Compare, Back up and Add: taken, or refused (another of them, or a start of the game, holds it).
    pub fn take() -> R<SaveLock> {
        safefs::named_lock(LOCK_NAME)
            .map(SaveLock)
            .ok_or_else(|| tr!("savesafe.busy"))
    }

    /// For a start of the game: taken, or the game is not started (a save change holds it).
    pub fn take_for_start() -> R<SaveLock> {
        safefs::named_lock(LOCK_NAME)
            .map(SaveLock)
            .ok_or_else(|| tr!("savesafe.start_busy"))
    }
}

/// Whether Compare, Back up or Add may run now. It only refuses, and touches nothing: while an install waits to be
/// completed or rolled back, while a Tune runs or its copy waits to be put back, or (`game_runs`, for what changes
/// the saves) while the game runs. What is pending is left for the part of the launcher it belongs to.
pub fn gate(root: &Path, game_runs: bool) -> R<()> {
    if taken(&root.join(".vicity-pending")) {
        return Err(tr!("savesafe.install_pending"));
    }
    if crate::tune::pending(root) {
        return Err(tr!("main.tune_pending"));
    }
    if held_elsewhere(&crate::tune::work_dir(root).join("lock")) {
        return Err(tr!("main.tune_running"));
    }
    if game_runs {
        return Err(tr!("main.saves.game"));
    }
    Ok(())
}

/// Whether another handle holds `lock` without sharing (opened here for reading only: nothing is written).
fn held_elsewhere(lock: &Path) -> bool {
    if !taken(lock) {
        return false;
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(lock).is_err()
}

/// The title's data folder, when it is `dest`, the folder the confirmation showed (Windows ignores letter case);
/// else refused: what the player agreed to is what is changed, or nothing is.
fn bound(root: &Path, title: &str, dest: &str) -> R<PathBuf> {
    let tdir = title_dir(root, title)?;
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    if norm(dest) != norm(&tdir.display().to_string()) {
        return Err(tr!(
            "savesafe.not_this_title",
            title = title,
            dest = dest,
            here = tdir.display()
        ));
    }
    Ok(tdir)
}

// ---- holding what was checked ----

/// Folders and files held open (no delete sharing; files shared for reading only): until dropped nothing of them
/// is written, renamed or removed. `files`: each file held, with what was read of it (by path); `names`: every
/// folder and file held, as it was listed (path, whether a folder).
#[derive(Default)]
struct Held {
    _pins: Vec<safefs::Pin>,
    _dirs: Vec<safefs::Handle>,
    files: Vec<(Rec, safefs::Handle)>,
    names: BTreeSet<(String, bool)>,
}

impl Held {
    fn recs(&self) -> Vec<Rec> {
        self.files.iter().map(|f| f.0.clone()).collect()
    }
}

fn no_streams(p: &Path) -> R<()> {
    let s = safefs::named_streams(p).map_err(why)?;
    if s.is_empty() {
        Ok(())
    } else {
        Err(tr!(
            "savesafe.streams",
            path = p.display(),
            names = s.join(", ")
        ))
    }
}

/// The top folders of a title's data folder that are its saves (what Back up copies and Add changes).
const LIVE: [&str; 2] = ["saves", "storage"];

/// Every folder and file under `base`, only below the top folders `tops` (empty: all).
fn walk_under(base: &Path, tops: &[&str]) -> R<Vec<Ent>> {
    let top_ok = |name: &str| tops.is_empty() || tops.iter().any(|t| t.eq_ignore_ascii_case(name));
    let skip = |parent: &str, name: &str| parent.is_empty() && !top_ok(name);
    Ok(Tree::Dir(base.to_path_buf())
        .walk(&skip)?
        .into_iter()
        .filter(|e| top_ok(e.rel.split('/').next().unwrap_or("")))
        .collect())
}

/// Every file under `base` (only below the top folders `tops`; empty: all) held open with every folder they lie in,
/// then each held folder listed again (what is held is what was listed, or it fails), then each file read once, a
/// piece at a time, for its hash: nothing is kept in memory. Each file's size comes from its handle before it is
/// read: a file over the limit, or more than `max_total` in all, is refused before a byte is read. `siblings(rel)`:
/// that file may share its data with other versions of its container (see [`Tree::read`]); any other second name
/// is refused, as are named streams. The caller holds `base`.
fn hold_tree(
    base: &Path,
    tops: &[&str],
    siblings: &dyn Fn(&str) -> bool,
    max_total: u64,
) -> R<Held> {
    let ents = walk_under(base, tops)?;
    hold_listed(base, ents, tops, siblings, max_total)
}

/// [`hold_tree`] of the entries `ents` already listed under `base`.
fn hold_listed(
    base: &Path,
    ents: Vec<Ent>,
    tops: &[&str],
    siblings: &dyn Fn(&str) -> bool,
    max_total: u64,
) -> R<Held> {
    let top_ok = |name: &str| tops.is_empty() || tops.iter().any(|t| t.eq_ignore_ascii_case(name));
    let mut held = Held::default();
    for e in ents.iter().filter(|e| e.dir) {
        let p = join(base, &e.rel);
        held._dirs.push(safefs::open_dir(&p, false).map_err(why)?);
        no_streams(&p)?;
    }
    let mut total = 0u64;
    let mut handles = Vec::new();
    for e in ents.iter().filter(|e| !e.dir) {
        let p = join(base, &e.rel);
        let h = safefs::hold_open(&p).map_err(why)?;
        if h.info.links > 1 && !(siblings(&e.rel) && links_are_siblings(&p).map_err(why)?) {
            return Err(why(Fail::HardLinked(p)));
        }
        no_streams(&p)?;
        total = total.saturating_add(h.info.size);
        if h.info.size > lim().file {
            return Err(why(Fail::TooBig(p)));
        }
        if total > max_total {
            return Err(why(Fail::TooBig(base.to_path_buf())));
        }
        handles.push((e.rel.clone(), h));
    }
    // Listed again now that all is held: nothing came or went between the walk and the holding.
    let folders =
        std::iter::once(String::new()).chain(ents.iter().filter(|e| e.dir).map(|e| e.rel.clone()));
    for f in folders {
        let mut was: Vec<(String, bool)> = ents
            .iter()
            .filter(|e| parent_rel(&e.rel) == f && e.rel.len() > f.len())
            .map(|e| (leaf(&e.rel).to_owned(), e.dir))
            .collect();
        let mut now: Vec<(String, bool)> = safefs::list(&join(base, &f))
            .map_err(why)?
            .into_iter()
            .filter(|(n, _)| !f.is_empty() || top_ok(n))
            .collect();
        was.sort();
        now.sort();
        if was != now {
            return Err(tr!("savesafe.changed", path = join(base, &f).display()));
        }
    }
    for (rel, h) in handles {
        let mut d = Sha256::new();
        safefs::stream(&h, &mut |b| d.update(b)).map_err(why)?;
        let size = h.info.size;
        held.files.push((
            Rec {
                path: rel,
                size,
                sha256: hex(&d.finalize()),
            },
            h,
        ));
    }
    held.files.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    held.names = ents.into_iter().map(|e| (e.rel, e.dir)).collect();
    Ok(held)
}

/// Every entry under an Add's stage `part`, listed without opening `part` itself: its own handle (`staged`) holds it
/// with the right to move it, and a second handle that does not share that right would be refused.
fn stage_listing(part: &Path) -> R<Vec<Ent>> {
    fn walk(base: &Path, rel: &str, depth: usize, out: &mut Vec<Ent>) -> R<()> {
        let dir = join(base, rel);
        for (name, is_dir) in safefs::list(&dir).map_err(why)? {
            let r = sub(rel, &name);
            out.push(Ent {
                rel: r.clone(),
                dir: is_dir,
            });
            if out.len() > lim().entries {
                return Err(tr!("savesafe.too_many", path = base.display()));
            }
            if is_dir {
                if depth + 1 > MAX_DEPTH {
                    return Err(tr!("savesafe.too_deep", path = dir.join(&name).display()));
                }
                walk(base, &r, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(part, "", 0, &mut out)?;
    Ok(out)
}

/// The title's saves and storage, read and held (see [`hold_tree`]).
fn hold_live(tdir: &Path) -> R<Held> {
    hold_tree(
        tdir,
        &LIVE,
        &|rel| {
            rel.split('/')
                .next()
                .is_some_and(|t| t.eq_ignore_ascii_case("saves"))
        },
        lim().total,
    )
}

/// Every folder and file of the title's saves and storage as listed now (nothing read).
fn live_names(tdir: &Path) -> R<BTreeSet<(String, bool)>> {
    Ok(walk_under(tdir, &LIVE)?
        .into_iter()
        .map(|e| (e.rel, e.dir))
        .collect())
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

/// Whether a configuration folder's name is one the game makes (`xgamesave::file_name` of the id).
fn engine_config(name: &str) -> bool {
    !name.is_empty() && engine_file_name(name) == name
}

/// Whether a container's folder (relative to the title's data folder) is where the game keeps containers: under
/// the only user's folder, in a configuration's (`saves\<user>\<configuration>\<container>`).
fn engine_place(at: &str) -> bool {
    let parts: Vec<&str> = at.split('/').collect();
    parts.len() == 4 && parts[0] == "saves" && parts[1] == ENGINE_USER && engine_config(parts[2])
}

/// A user's folder name other than the game's one user on the source's path to a container (another account's
/// saves).
fn other_user(there_at: &str) -> Option<&str> {
    there_at.split('/').find(|c| {
        c.len() == 16
            && c.bytes().all(|b| b.is_ascii_hexdigit())
            && !c.eq_ignore_ascii_case(ENGINE_USER)
    })
}

/// Where a container the saves do not have yet goes: beside the containers there (one configuration folder of the
/// one user), else the configuration the source keeps it in (under that user), else the one configuration folder
/// the user's folder holds. None: not known.
fn new_parent(tdir: &Path, here: &Scan, there_at: &str) -> R<Option<String>> {
    let parents: BTreeSet<String> = here
        .conts
        .values()
        .map(|c| parent_rel(&c.at).to_owned())
        .collect();
    let fits = |p: &str| engine_place(&sub(p, "x"));
    match parents.len() {
        1 => Ok(parents.into_iter().next().filter(|p| fits(p))),
        0 => {
            let parts: Vec<&str> = there_at.split('/').collect();
            if parts.len() >= 3 && parts[parts.len() - 3].eq_ignore_ascii_case(ENGINE_USER) {
                let p = format!("saves/{ENGINE_USER}/{}", parts[parts.len() - 2]);
                return Ok(fits(&p).then_some(p));
            }
            let configs: Vec<String> = listing(tdir, &format!("saves/{ENGINE_USER}"))?
                .unwrap_or_default()
                .into_iter()
                .filter(|(n, d)| *d && engine_config(n))
                .map(|(n, _)| format!("saves/{ENGINE_USER}/{n}"))
                .collect();
            Ok((configs.len() == 1).then(|| configs[0].clone()))
        }
        _ => Ok(None),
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
    let mut source_left = lim().source;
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
            Some(c) => newest(&here_tree, c, false, &mut 0)?,
            None => None,
        };
        let tv = match t {
            Some(c) => newest(&src.tree, c, true, &mut source_left)?,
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
        let reason = (|| -> R<String> {
            let Some(t) = t else {
                return Ok(tr!("savesafe.slot_only_here"));
            };
            let Some(tv) = &tv else {
                return Ok(tr!("savesafe.slot_no_version"));
            };
            if let Some(b) = &tv.bad {
                return Ok(tr!("savesafe.slot_source_bad", why = b));
            }
            if state == State::Same {
                return Ok(tr!("savesafe.slot_same"));
            }
            if case_clash {
                return Ok(tr!(
                    "savesafe.case_clash",
                    here = h.map(|c| c.name.as_str()).unwrap_or(""),
                    there = t.name
                ));
            }
            // The source as the game writes it: its own user, its versions named one way each, and a header that
            // is the slot its folder is for.
            if let Some(u) = other_user(&t.at) {
                return Ok(tr!("savesafe.other_user", user = u));
            }
            let tvs = versions(t);
            if let Some((n, _)) = tvs.iter().find(|(n, x)| *n != format!("v{x}")) {
                return Ok(tr!("savesafe.source_odd_version", version = n));
            }
            if game_slot(base_name(&t.name)).is_none() {
                return Ok(tr!("savesafe.not_a_game_slot", name = base_name(&t.name)));
            }
            let head = tv.files.iter().find(|(r, _)| r.path == "0");
            if !head.is_some_and(|(_, raw)| slot_identity(&t.name, raw)) {
                return Ok(tr!("savesafe.slot_mismatch", name = base_name(&t.name)));
            }
            let (at, exists, number, before) = match h {
                Some(h) => {
                    if !engine_place(&h.at) {
                        return Ok(tr!("savesafe.not_engine_place", path = h.at));
                    }
                    let vs = versions(h);
                    if let Some((n, _)) = vs.iter().find(|(n, x)| *n != format!("v{x}")) {
                        return Ok(tr!("savesafe.odd_version", version = n));
                    }
                    let nums: BTreeSet<u64> = vs.iter().map(|v| v.1).collect();
                    if nums.len() != vs.len() {
                        return Ok(tr!(
                            "savesafe.version_twice",
                            version = vs.last().map_or(0, |v| v.1)
                        ));
                    }
                    // (The game numbers its next save one above: that one must fit too.)
                    let next = vs.last().map_or(Some(1), |v| v.1.checked_add(1));
                    let Some(next) = next.filter(|n| *n < u64::MAX) else {
                        return Ok(tr!("savesafe.version_full"));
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
                    let Some(parent) = new_parent(&tdir, &here, &t.at)? else {
                        return Ok(tr!("savesafe.no_place"));
                    };
                    (sub(&parent, &t.name), false, 1, Vec::new())
                }
            };
            // A folder of this slot in the game's old layout beside it: the game would convert it, or remove it
            // once a version in the new one is there.
            let old: Vec<String> = listing(&tdir, parent_rel(&at))?
                .unwrap_or_default()
                .into_iter()
                .filter(|(n, d)| *d && engine_decode(n).as_deref() == Some(base_name(&t.name)))
                .map(|(n, _)| n)
                .collect();
            if let Some(o) = old.first() {
                return Ok(tr!("savesafe.old_layout", path = sub(parent_rel(&at), o)));
            }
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
            Ok(if drops.is_empty() {
                tr!("savesafe.slot_add_new", version = format!("v{number}"))
            } else {
                tr!(
                    "savesafe.slot_add",
                    version = format!("v{number}"),
                    old = drops.join(", ")
                )
            })
        })()?;
        token.update(format!("S {name} {} {reason}\n", add_plan.is_some()));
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

/// Whether anything (a link included) has the name `p`.
fn taken(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// An id `<title>-<time now>` for which none of the names `<dir>\<id><suffix>` is taken.
fn free_id(title: &str, names: &[(&Path, &str)]) -> R<String> {
    let stamp = format!("{title}-{}", crate::start::stamp());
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

/// A new backup of the title's saves and storage. `dest`: the title's folder as the player was shown it.
pub fn backup(root: &Path, title: &str, dest: &str) -> R<SafeBackup> {
    let tdir = bound(root, title, dest)?;
    let _held = safefs::pin(&tdir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_title_dir", path = tdir.display())
        } else {
            why(e)
        }
    })?;
    // Held while they are copied: what the backup holds is what the saves held.
    let live = hold_live(&tdir)?;
    if live.files.is_empty() {
        return Err(tr!("savesafe.nothing_to_back_up", path = tdir.display()));
    }
    // The backup as its own check (`verify_backup`) will read it, checked before anything is made: no backup made
    // here is one that check refuses (its files, their sizes and number, its manifest, its folders and itself).
    let manifest = BackupManifest {
        format: 1,
        title: title.to_owned(),
        files: live.recs(),
    };
    let text = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    if text.len() as u64 > lim().manifest
        || live.names.len() + 1 > lim().entries
        || read_manifest(&text, title).is_err()
    {
        return Err(why(Fail::TooBig(tdir.join("saves"))));
    }
    let area = tdir.join(AREA);
    let _area_held = ensure_dir(&area)?;
    let id = free_id(title, &[(&area, ""), (&area, PART), (&area, ADD_PART)])?;
    let part = area.join(format!("{id}{PART}"));
    #[cfg(test)]
    hook("id", &area, &part);
    let made_err = |e: Fail| tr!("savesafe.backup_failed", error = why(e));
    let top = safefs::create_dir_new(&part).map_err(made_err)?;
    let mut heads = Vec::new();
    {
        let mut made = BTreeMap::new();
        // One file in memory at a time, read from its held handle.
        for (r, h) in &live.files {
            make_dirs(&part, &r.path, &mut made).map_err(made_err)?;
            let data = safefs::read_held(h, lim().file).map_err(made_err)?;
            if sha(&data) != r.sha256 {
                return Err(made_err(Fail::Changed(h.path.clone())));
            }
            safefs::create_file_new(&join(&part, &r.path), &data).map_err(made_err)?;
            if r.path.ends_with("/0") {
                heads.push((r.clone(), data[..data.len().min(0x400)].to_vec()));
            }
        }
        safefs::create_file_new(&part.join(MANIFEST), &text).map_err(made_err)?;
        // (Its folders let go: a folder with anything in it open cannot move.)
    }
    // Read back whole, as the backup will be read: what is there is exactly what was copied.
    check_files(&part, &want(&manifest.files, ""), false, &[MANIFEST]).map_err(|what| {
        tr!(
            "savesafe.backup_damaged",
            path = part.display(),
            what = what
        )
    })?;
    safefs::move_dir_no_replace(&top, &area.join(&id)).map_err(made_err)?;
    drop(top);
    let (recs, _) = verify_backup(&tdir, title, &id)?;
    Ok(SafeBackup {
        path: area.join(&id).display().to_string(),
        files: recs.len(),
        bytes: recs.iter().map(|r| r.size).sum(),
        slots: slots_of(&heads),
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
/// name, not read-only, no named streams, and no folder that holds none of them. `pinned`: each folder is held
/// while read (a finished folder); else the caller holds `dir` with delete access (one being made, or just moved
/// in). Err: the first path that differs.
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
            if out.len() > lim().entries {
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
        let streams = safefs::named_streams(&join(dir, &e.rel)).map_err(|_| e.rel.clone())?;
        if !streams.is_empty() {
            return Err(e.rel);
        }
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
            safefs::read_file(&join(dir, &e.rel), lim().file).map_err(|_| e.rel.clone())?;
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
    (top.eq_ignore_ascii_case("saves") || top.eq_ignore_ascii_case("storage"))
        && path.split('/').count() <= MAX_DEPTH + 1
        && path.split('/').all(|c| !c.is_empty() && !bad_zip_name(c))
}

/// A backup manifest read and checked before anything in it is used: this title's, the one format, files listed
/// (each a backup's path, once, within the sizes a save has).
fn read_manifest(raw: &[u8], title: &str) -> Result<BackupManifest, String> {
    let m: BackupManifest = serde_json::from_slice(raw).map_err(|_| MANIFEST.to_owned())?;
    if m.format != 1 || m.title != title || m.files.is_empty() || m.files.len() > lim().entries {
        return Err(MANIFEST.to_owned());
    }
    let mut keys = BTreeSet::new();
    let mut total = 0u64;
    for r in &m.files {
        total = total.checked_add(r.size).ok_or_else(|| r.path.clone())?;
        if r.size > lim().file
            || total > lim().total
            || r.sha256.len() != 64
            || !backed_path(&r.path)
            || !keys.insert(r.path.to_lowercase())
        {
            return Err(r.path.clone());
        }
    }
    Ok(m)
}

/// A backup made here for `title`, read whole and checked against its manifest; its files, and the backup held
/// (see [`Held`]) for as long as the caller keeps it.
fn verify_backup(tdir: &Path, title: &str, id: &str) -> R<(Vec<Rec>, Held)> {
    if !valid_id(id, title) {
        return Err(tr!("savesafe.no_backup", id = id));
    }
    let dir = tdir.join(AREA).join(id);
    let pin = safefs::pin(&dir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_backup", id = id)
        } else {
            why(e)
        }
    })?;
    let damaged = |what: &str| tr!("savesafe.backup_damaged", path = dir.display(), what = what);
    let mut held =
        hold_tree(&dir, &[], &|_| false, lim().total + lim().manifest).map_err(|e| damaged(&e))?;
    let Some((_, mh)) = held.files.iter().find(|(r, _)| r.path == MANIFEST) else {
        return Err(damaged(MANIFEST));
    };
    let raw = safefs::read_held(mh, lim().manifest).map_err(|_| damaged(MANIFEST))?;
    let m = read_manifest(&raw, title).map_err(|what| damaged(&what))?;
    let mut listed = m.files.clone();
    listed.sort_by(|a, b| a.path.cmp(&b.path));
    let found: Vec<Rec> = held
        .recs()
        .into_iter()
        .filter(|r| r.path != MANIFEST)
        .collect();
    if found != listed {
        let first = found
            .iter()
            .zip(listed.iter())
            .find(|(a, b)| a != b)
            .map_or_else(|| MANIFEST.to_owned(), |(a, _)| a.path.clone());
        return Err(damaged(&first));
    }
    held._pins.push(pin);
    Ok((listed, held))
}

// ---- Add ----

/// Test only: called once a new folder's name is chosen, before it is made ("id", with the backups' folder and the
/// name), just before a version's last checks and its move ("before", with the container's and the staged
/// folder's paths) and just after it went in ("after"): another writer at that moment.
#[cfg(test)]
type Hook = Option<Box<dyn Fn(&str, &Path, &Path)>>;

thread_local! {
    #[cfg(test)]
    static HOOK: std::cell::RefCell<Hook> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_hook(f: Hook) {
    HOOK.with(|b| *b.borrow_mut() = f);
}

#[cfg(test)]
fn hook(when: &str, container: &Path, staged: &Path) {
    HOOK.with(|b| {
        if let Some(f) = b.borrow().as_ref() {
            f(when, container, staged);
        }
    });
}

/// Adds the chosen story slots as new versions. `title` and `dest` as the confirmation showed them; `token` from
/// the compare it showed; `backup_id` the backup made for it (it must hold the saves exactly as they are).
/// `game_runs`: whether the game runs now, asked again just before each move. The caller holds [`SaveLock`].
#[allow(clippy::too_many_arguments)]
pub fn add(
    root: &Path,
    title: &str,
    dest: &str,
    kind: &str,
    from: &str,
    chosen: &[String],
    token: &str,
    backup_id: &str,
    game_runs: &dyn Fn() -> bool,
) -> R<AddResult> {
    if chosen.is_empty() {
        return Err(tr!("savesafe.none_chosen"));
    }
    let tdir = bound(root, title, dest)?;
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
    // The backup and the saves held from here through the last move: the backup holds exactly the saves as they
    // are, and neither changes before the new versions are in.
    let (backed, _backup_held) = verify_backup(&tdir, title, backup_id)?;
    let live = hold_live(&tdir)?;
    if live.recs() != backed {
        return Err(tr!("savesafe.backup_stale", id = backup_id));
    }
    // Every folder and file of the saves now: until the last move the only change allowed is what this Add puts in.
    let mut names = live.names.clone();
    let mut result = AddResult {
        title: title.to_owned(),
        dest: tdir.display().to_string(),
        added: Vec::new(),
        refused: Vec::new(),
        backup: backup_id.to_owned(),
    };
    for p in plans.iter().filter(|p| chosen.contains(&p.container)) {
        match place(&tdir, title, p, backup_id, &mut names, game_runs) {
            Ok(a) => result.added.push(a),
            Err(reason) => result.refused.push(Refused {
                container: p.container.clone(),
                reason,
            }),
        }
    }
    Ok(result)
}

/// The entries of the folder `rel` under the title's data folder, with whether each is a folder (none when it is
/// not there).
fn listing(tdir: &Path, rel: &str) -> R<Option<Vec<(String, bool)>>> {
    let dirs: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    let _held = match safefs::pin_under(tdir, &dirs) {
        Ok(h) => h,
        Err(e) if e.not_found() => return Ok(None),
        Err(e) => return Err(why(e)),
    };
    Ok(Some(safefs::list(&join(tdir, rel)).map_err(why)?))
}

/// The names in the folder `rel` under the title's data folder (none when it is not there).
fn entries(tdir: &Path, rel: &str) -> R<Option<Vec<String>>> {
    Ok(listing(tdir, rel)?.map(|l| l.into_iter().map(|e| e.0).collect()))
}

/// One slot put in: staged in `AREA`, then, in this order and with nothing in between, the stage sealed (every file
/// of it held and read whole against what was compared; held from here up to the move), the container and all the
/// saves listed again against `names` (what they held when the backup was checked, with what this Add put in
/// since), the game asked whether it runs, the stage listed once more, its handles let go and one move under a name
/// nothing has. Any difference, or a move that fails (something holds a file), and nothing goes in. After the move
/// nothing is undone: what looks different then is reported with the version ("check").
fn place(
    tdir: &Path,
    title: &str,
    p: &SlotPlan,
    backup_id: &str,
    names: &mut BTreeSet<(String, bool)>,
    game_runs: &dyn Fn() -> bool,
) -> R<Added> {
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
    let area = tdir.join(AREA);
    let id = free_id(title, &[(&area, ADD_PART), (&area, ""), (&area, PART)])?;
    let part = area.join(format!("{id}{ADD_PART}"));
    #[cfg(test)]
    hook("id", &area, &part);
    let fail = |e: Fail| tr!("savesafe.add_failed", error = why(e));
    // The files as the source held them at the compare checked again (they were read into memory then).
    let inner = at[top.len()..].trim_start_matches('/').to_owned();
    let mut files = Vec::new();
    for (r, data) in &p.files {
        if sha(data) != r.sha256 {
            return Err(tr!("savesafe.compare_again"));
        }
        files.push((sub(&inner, &r.path), data));
    }
    let sealed: BTreeMap<String, Rec> = files
        .iter()
        .map(|(rel, data)| {
            (
                rel.clone(),
                Rec {
                    path: rel.clone(),
                    size: data.len() as u64,
                    sha256: sha(data),
                },
            )
        })
        .collect();
    let staged = safefs::create_dir_new(&part).map_err(fail)?;
    {
        let mut made = BTreeMap::new();
        for (rel, data) in &files {
            make_dirs(&part, rel, &mut made).map_err(fail)?;
            safefs::create_file_new(&join(&part, rel), data).map_err(fail)?;
        }
        // (Its folders let go: a folder with anything in it open cannot move.)
    }
    #[cfg(test)]
    hook("before", &join(tdir, &p.at), &part);
    // The checks, then the move, with no wait and no second try. `staged` keeps anyone from renaming the stage.
    // 1. The stage sealed: every file and folder of it held (files shared for reading only: nobody writes, renames
    //    or removes them while held), then each file read whole against what was compared (size and SHA-256, the
    //    game's manifest among them), and nothing else in it. Held from here through the checks below.
    let stage_changed =
        |what: &str| tr!("savesafe.stage_changed", what = what, path = part.display());
    let stage = stage_listing(&part)
        .and_then(|ents| hold_listed(&part, ents, &[], &|_| false, lim().total))
        .map_err(|e| stage_changed(&e))?;
    let held_recs = stage.recs();
    let want: Vec<Rec> = sealed.values().cloned().collect();
    if held_recs != want {
        let what = want
            .iter()
            .find(|r| !held_recs.contains(r))
            .or_else(|| held_recs.iter().find(|r| !want.contains(r)))
            .map(|r| r.path.clone())
            .unwrap_or_default();
        return Err(stage_changed(&what));
    }
    // 2. Nothing came into the container since the number was chosen (no new version, no `.new` folder the game is
    //    committing), and nothing came or went anywhere in the saves and storage since the backup was checked.
    let parent = parent_rel(&top).to_owned();
    let parent_dirs: Vec<&str> = parent.split('/').filter(|c| !c.is_empty()).collect();
    let target_held = safefs::pin_under(tdir, &parent_dirs).map_err(why)?;
    let mut now = entries(tdir, &p.at)?.unwrap_or_default();
    let mut before = p.before.clone();
    now.sort();
    before.sort();
    if now != before {
        return Err(tr!("savesafe.container_changed", name = p.container));
    }
    let live = live_names(tdir)?;
    if live != *names {
        let what = live
            .symmetric_difference(names)
            .next()
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        return Err(tr!(
            "savesafe.live_changed",
            name = p.container,
            what = what
        ));
    }
    // 3. The game does not run (no game can start meanwhile: every start takes the lock the caller holds).
    if game_runs() {
        return Err(tr!("main.saves.game"));
    }
    // 4. The stage listed once more (nothing can be added beside its held files unseen): what is there is what was
    //    sealed.
    let now: BTreeSet<(String, bool)> = stage_listing(&part)?
        .into_iter()
        .map(|e| (e.rel, e.dir))
        .collect();
    if now != stage.names {
        let what = now
            .symmetric_difference(&stage.names)
            .next()
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        return Err(stage_changed(&what));
    }
    // 5. The one move. Windows does not rename a folder while anything inside it is open, so the stage's files and
    //    folders are let go right before it, with nothing else in between. In that interval (the handles closing,
    //    then the rename) another program can still remove or change a file of the stage: it is not closed. What
    //    went in is read again after the move and reported ("check") if it differs; nothing is undone.
    drop(stage);
    safefs::move_dir_no_replace(&staged, &join(tdir, &top)).map_err(|e| match e {
        Fail::Exists(_) => tr!("savesafe.container_changed", name = p.container),
        e => tr!("savesafe.move_refused", name = p.container, error = why(e)),
    })?;
    // In: what the saves hold from now on, for the next slot's check.
    names.insert((top.clone(), true));
    for rel in sealed.keys() {
        let parts: Vec<&str> = rel.split('/').collect();
        let mut acc = top.clone();
        for (i, c) in parts.iter().enumerate() {
            acc = sub(&acc, c);
            names.insert((acc.clone(), i + 1 < parts.len()));
        }
    }
    // In, and final. Looked at once more (the folder moved in still held by `staged`), only to tell.
    #[cfg(test)]
    hook("after", &join(tdir, &p.at), &join(tdir, &top));
    let mut facts = Vec::new();
    if let Err(what) = check_files(&join(tdir, &top), &sealed, false, &[]) {
        facts.push(tr!("savesafe.fact_files", what = sub(&top, &what)));
    }
    let mut expected = p.before.clone();
    expected.push(version.clone());
    expected.sort();
    let now: Result<Vec<String>, String> = if p.exists {
        entries(tdir, &p.at).map(Option::unwrap_or_default)
    } else {
        // (Inside the folder moved in: listed, not pinned.)
        safefs::list(&join(tdir, &p.at))
            .map(|l| l.into_iter().map(|e| e.0).collect())
            .map_err(why)
    };
    match now.map(|mut n| {
        n.sort();
        n
    }) {
        Ok(now) if now == expected => {}
        Ok(now) => facts.push(tr!("savesafe.fact_entries", entries = now.join(", "))),
        Err(e) => facts.push(e),
    }
    drop(target_held);
    drop(staged);
    let check = !facts.is_empty();
    Ok(Added {
        container: p.container.clone(),
        version: version.clone(),
        slot: p.slot.clone(),
        backup: backup_id.to_owned(),
        status: if check { "check" } else { "added" }.into(),
        message: if check {
            tr!(
                "savesafe.added_check",
                version = version,
                backup = backup_id,
                facts = facts.join("; ")
            )
        } else {
            tr!("savesafe.added_as", version = version, backup = backup_id)
        },
    })
}

// ---- the list and the folder ----

/// The backups' folder as it is (read only, sharing everything it opens: it may run while the game does).
pub fn list(root: &Path, title: &str) -> R<SafeList> {
    safefs::looking(|| list_now(root, title))
}

fn list_now(root: &Path, title: &str) -> R<SafeList> {
    let tdir = title_dir(root, title)?;
    let area = tdir.join(AREA);
    let mut out = SafeList {
        title: title.to_owned(),
        dest: tdir.display().to_string(),
        area: area.display().to_string(),
        backups: Vec::new(),
        unknown: Vec::new(),
        unfinished: Vec::new(),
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
        if name.ends_with(PART) {
            out.unfinished.push(name);
            continue;
        }
        // What cannot be read as a backup made here for this title is unknown: never called disposable.
        match backup_info(&area, title, &name) {
            Ok(b) => out.backups.push(b),
            Err(_) => out.unknown.push(name),
        }
    }
    out.backups.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(out)
}

/// A backup as the list shows it, from its manifest (checked as Add checks it), the names of its files and its
/// slots' first blobs. Add and Compare read it whole again.
fn backup_info(area: &Path, title: &str, name: &str) -> R<SafeBackup> {
    if !valid_id(name, title) {
        return Err(tr!("savesafe.no_backup", id = name));
    }
    let dir = area.join(name);
    let _h = safefs::open_dir(&dir, false).map_err(why)?;
    let (raw, _) = safefs::read_file(&dir.join(MANIFEST), lim().manifest).map_err(why)?;
    let m = read_manifest(&raw, title)?;
    let tree = Tree::Dir(dir.clone());
    // The files there are the files listed (names only here: Add and Compare read every byte).
    let mut there: Vec<String> = tree
        .walk(&|_, _| false)?
        .into_iter()
        .filter(|e| !e.dir && e.rel != MANIFEST)
        .map(|e| e.rel.to_lowercase())
        .collect();
    let mut listed: Vec<String> = m.files.iter().map(|r| r.path.to_lowercase()).collect();
    there.sort();
    listed.sort();
    if there != listed {
        return Err(tr!(
            "savesafe.backup_damaged",
            path = dir.display(),
            what = MANIFEST
        ));
    }
    let mut heads = Vec::new();
    for r in m.files.iter().filter(|r| r.path.ends_with("/0")) {
        heads.push((r.clone(), tree.read(&r.path, false, lim().file)?));
    }
    Ok(SafeBackup {
        id: name.to_owned(),
        path: dir.display().to_string(),
        files: m.files.len(),
        bytes: m.files.iter().map(|r| r.size).sum(),
        slots: slots_of(&heads),
    })
}

/// The backups' folder to show the player, when it is there (it is never made for that).
pub fn backups_folder(root: &Path, title: &str) -> R<PathBuf> {
    let area = title_dir(root, title)?.join(AREA);
    safefs::pin(&area).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_backups_yet")
        } else {
            why(e)
        }
    })?;
    Ok(area)
}

/// An older backup (`saves::older_area`: the older Back up now's `backups\<time>`, "own", or Play's
/// `auto-backups\save-<time>`, "play") of `title`, when it is there: its folder, held with every folder above it,
/// each a real folder and no link. Nothing is made.
fn older(root: &Path, title: &str, kind: &str, id: &str) -> R<(PathBuf, safefs::Pin)> {
    let area = saves::older_area(kind, id).ok_or_else(|| tr!("savesafe.no_older", id = id))?;
    let dir = title_dir(root, title)?.join(area).join(id);
    let held = safefs::pin(&dir).map_err(|e| {
        if e.not_found() {
            tr!("savesafe.no_older", id = id)
        } else {
            why(e)
        }
    })?;
    Ok((dir, held))
}

/// The older backups of `title` (`saves::list`), newest first: read only, to compare or show in their folder.
pub fn older_list(root: &Path, title: &str) -> R<Vec<saves::Backup>> {
    title_dir(root, title)?;
    Ok(saves::list(root, title).backups)
}

/// An older backup's folder to show the player (Open folder), when it is there (it is never made for that).
pub fn older_folder(root: &Path, title: &str, kind: &str, id: &str) -> R<PathBuf> {
    Ok(older(root, title, kind, id)?.0)
}

#[cfg(test)]
mod tests;
