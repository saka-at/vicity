//! The Mods page: the native mods (.dll and .asi) the engine loads as it starts.
//!
//! apps/vicity `mods.rs` loads every `.dll` and `.asi` file at the top of `<install>\mods`, `<install>\bin\mods` and
//! `%LOCALAPPDATA%\vicity\mods`, in that order (the first file of a name wins), and looks into no subfolder. So a mod
//! is turned off by moving it, with its companion files, into the `disabled` subfolder of its folder, and on by
//! moving it back: a state the engine, this launcher and `vicity.ps1` (which counts only the files at the top of
//! `mods\`) all see alike, with no setting of its own. The `Mods` setting (`VICITY_NO_MODS`) stays the master switch.
//!
//! Files the launchers put into `mods\` themselves (multiplayer: sixm's host DLL and its tree, see
//! `addons::set_sixm` and `vicity.ps1` Set-Sixm) are shown as managed and never changed here. Nothing here runs a
//! mod: its version is read from its version resource as data.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::fetch::{self, R, TempDir};
use crate::i18n::tr;
use crate::update;

/// The subfolder a turned-off mod waits in (the engine does not look into subfolders).
pub const DISABLED: &str = "disabled";

// Discovery and native installation are independent. The built-in list
// alone determines which guides open. A network response supplies only
// short version labels and can never add a mod or change a destination.
struct Guide {
    repo: String,
    url: String,
}

fn parse_guides(text: &str) -> Option<HashMap<String, Guide>> {
    #[derive(serde::Deserialize)]
    struct Card {
        id: String,
        repo: String,
        name: String,
        file: String,
        loader: String,
    }

    let mut guides = HashMap::new();
    for card in serde_json::from_str::<Vec<Card>>(text).ok()? {
        let (owner, project) = card.repo.split_once('/')?;
        let slug = |s: &str| {
            !s.is_empty()
                && s.len() <= 100
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        let file_ok = match card.loader.as_str() {
            "native" => is_mod_name(&card.file),
            "plugins" => card.file.to_ascii_lowercase().ends_with(".asi"),
            "scripts" => card.file.to_ascii_lowercase().ends_with(".luau"),
            _ => false,
        };
        if !slug(&card.id)
            || !slug(owner)
            || project.is_empty()
            || project.len() > 100
            || project.starts_with('.')
            || project.contains("..")
            || !project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || !file_ok
            || card.file.contains(['/', '\\', ':'])
            || [&card.id, &card.repo, &card.name, &card.file]
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("launcher"))
        {
            return None;
        }
        let entry = Guide {
            url: format!("https://github.com/{}", card.repo),
            repo: card.repo,
        };
        if guides.insert(card.id, entry).is_some() {
            return None;
        }
    }
    Some(guides)
}

fn guides() -> &'static HashMap<String, Guide> {
    static GUIDES: OnceLock<HashMap<String, Guide>> = OnceLock::new();
    GUIDES.get_or_init(|| parse_guides(include_str!("../../src/discover.json")).unwrap_or_default())
}

pub fn guide(id: &str) -> Option<&'static str> {
    Some(guides().get(id)?.url.as_str())
}

fn release_tag<'a>(item: &'a serde_json::Value, expected: &Guide) -> Option<&'a str> {
    // Both the primary and secondary categories can mark a launcher.
    let allowed = |c: &serde_json::Value| {
        matches!(
            c.as_str(),
            Some("fun" | "other" | "graphics" | "fixes" | "hooks" | "menus" | "multiplayer")
        )
    };
    let gh = &item["gh"];
    if item["repo"].as_str()? != expected.repo
        || gh["fullName"].as_str()? != expected.repo
        || !allowed(&item["category"])
        || !item["also"].as_array()?.iter().all(allowed)
        || item["stale"].as_bool()?
        || gh["archived"].as_bool()?
    {
        return None;
    }
    let tag = gh["release"]["tag"].as_str()?;
    (tag.len() <= 64
        && tag.as_bytes().first()?.is_ascii_alphanumeric()
        && !tag.contains("..")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b)))
    .then_some(tag)
}

fn parse_versions(bytes: &[u8]) -> Option<HashMap<String, String>> {
    let data: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let mut found = HashMap::new();
    let mut seen = HashSet::new();
    for item in data["mods"].as_array()? {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let Some(expected) = guides().get(id) else {
            continue;
        };
        // Never pick a winner among ambiguous listings of the same mod.
        if !seen.insert(id) {
            found.remove(id);
        } else if let Some(tag) = release_tag(item, expected) {
            found.insert(id.to_owned(), tag.to_owned());
        }
    }
    Some(found)
}

/// The release tags PortWatch lists for the bundled cards; None when it did not answer or its answer could not be
/// read (an empty map is an answer that named none of them). See `discover::releases`.
pub fn observed() -> Option<HashMap<String, String>> {
    fetch::portwatch_mods().and_then(|bytes| parse_versions(&bytes))
}

/// Where the engine loads mods from, in its order.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Place {
    Install,
    Bin,
    User,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Install, Place::Bin, Place::User];

    pub fn id(self) -> &'static str {
        match self {
            Place::Install => "install",
            Place::Bin => "bin",
            Place::User => "user",
        }
    }

    pub fn parse(s: &str) -> R<Place> {
        Place::ALL
            .into_iter()
            .find(|p| p.id() == s)
            .ok_or_else(|| tr!("mods.unknown_folder", id = s))
    }

    /// How the page names the folder.
    pub fn label(self) -> &'static str {
        match self {
            Place::Install => "mods",
            Place::Bin => "bin\\mods",
            Place::User => "%LOCALAPPDATA%\\vicity\\mods",
        }
    }
}

/// The install and the per-user mods folder.
pub struct Dirs {
    pub root: PathBuf,
    /// `%LOCALAPPDATA%\vicity\mods`, when Windows names a LOCALAPPDATA.
    pub user: Option<PathBuf>,
}

impl Dirs {
    pub fn new(root: &Path) -> Dirs {
        Dirs {
            root: root.to_path_buf(),
            // Taken over from `%LOCALAPPDATA%\jaxe\mods` by the engine's rule (`renamed`).
            user: crate::renamed::local_item("mods"),
        }
    }

    /// The same folders, read only: the per-user one where it is now, the move from its old name
    /// (`renamed`) neither tried nor noted. For pages that only look (Discover).
    pub fn look(root: &Path) -> Dirs {
        Dirs {
            root: root.to_path_buf(),
            user: crate::renamed::peek_local_item("mods"),
        }
    }

    /// How the page names the folder `dir(p)` really is. The per-user folder can still be the old
    /// `%LOCALAPPDATA%\jaxe\mods` (the rename's rule keeps it when it cannot be moved, or when both are there and the
    /// new one is not ours): then that is the folder named, never one that may not exist.
    pub fn label(&self, p: Place) -> String {
        let old = p == Place::User
            && self.user.as_deref().is_some_and(|u| {
                u.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n.eq_ignore_ascii_case(crate::renamed::OLD_DATA_DIR))
            });
        if old {
            format!("%LOCALAPPDATA%\\{}\\mods", crate::renamed::OLD_DATA_DIR)
        } else {
            p.label().to_owned()
        }
    }

    /// The folder the engine loads `p`'s mods from.
    pub fn dir(&self, p: Place) -> Option<PathBuf> {
        match p {
            Place::Install => Some(self.root.join("mods")),
            Place::Bin => Some(self.root.join("bin").join("mods")),
            Place::User => self.user.clone(),
        }
    }
}

/// A `.dll` or `.asi` name, as the engine tells them (`Path::extension`).
pub fn is_mod_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dll") || e.eq_ignore_ascii_case("asi"))
}

/// The mod files at the top of `dir`, sorted as the engine sorts them.
fn mod_files(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_mod_name(n))
        .collect();
    v.sort();
    v
}

/// The names of everything at the top of `dir`.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

/// Whether `p` is there in any form (a file, a folder, a link).
fn there(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// What the files of the engine's own order would load: every mod file at the top of the three folders, the first
/// of a name (case-insensitive) only. The same walk as apps/vicity `mods.rs` `load_mods`.
#[cfg(test)]
pub fn engine_loads(d: &Dirs) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in Place::ALL {
        let Some(dir) = d.dir(p) else { continue };
        for n in mod_files(&dir) {
            if seen.insert(n.to_ascii_lowercase()) {
                out.push(dir.join(n));
            }
        }
    }
    out
}

// ---------- managed files ----------

fn sixm_why() -> String {
    tr!("mods.sixm_managed")
}

/// The lower-case names at the top of the install's `mods\` (and its `disabled\`) the launchers manage: sixm's host
/// DLL, its folder, and whatever else is at the top of its tree in `sixm\mods` (copied over by Set-Sixm).
fn managed_names(root: &Path) -> HashSet<String> {
    let mut s: HashSet<String> = ["sixm_host.dll", "sixm"].map(str::to_owned).into();
    for n in entries(&root.join("sixm").join("mods")) {
        s.insert(n.to_ascii_lowercase());
    }
    s
}

fn managed_in(d: &Dirs, p: Place) -> HashSet<String> {
    if p == Place::Install {
        managed_names(&d.root)
    } else {
        HashSet::new()
    }
}

use crate::transaction as tx;
use std::collections::BTreeMap;
type Files = BTreeMap<String, String>;
type Packages = BTreeMap<String, Files>;
const RECEIPT: &str = ".vicity-packages.json";
fn receipts(root: &Path) -> io::Result<Packages> {
    let p = root.join(RECEIPT);
    if !p.try_exists()? {
        return Ok(Packages::new());
    }
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
fn prefix(enabled: bool) -> &'static str {
    if enabled { "" } else { "disabled/" }
}
fn live(root: &Path, n: &str) -> io::Result<String> {
    tx::hash(&tx::checked(root, &Path::new("mods").join(n))?)
}
fn owned(
    root: &Path,
    packages: &Packages,
    name: &str,
    on: bool,
) -> io::Result<Option<(String, Vec<String>)>> {
    let path = format!("{}{name}", prefix(on));
    let Some((id, files)) = packages.iter().find(|(_, f)| f.contains_key(&path)) else {
        return Ok(None);
    };
    let mut names = vec![];
    for (n, h) in files {
        if h.is_empty()
            || packages.values().filter(|f| f.contains_key(n)).count() != 1
            || live(root, n)? != *h
        {
            continue;
        }
        if let Some(rel) = n.strip_prefix(prefix(on)) {
            names.push(rel.to_owned())
        }
    }
    if !names.contains(&name.to_owned()) {
        return Err(io::Error::other(tr!(
            "mods.name_changed_or_is_shared",
            name = name
        )));
    }
    Ok(Some((id.clone(), names)))
}
fn companions(d: &Dirs, p: Place, on: bool, name: &str, packages: &Packages) -> Vec<String> {
    if p != Place::Install {
        return vec![];
    }
    owned(&d.root, packages, name, on)
        .ok()
        .flatten()
        .map(|(_, mut names)| {
            names.retain(|n| n != name);
            names
        })
        .unwrap_or_default()
}

fn legacy_companions(dir: &Path, name: &str, managed: &HashSet<String>) -> Vec<String> {
    let mods = mod_files(dir);
    let stem = |m: &str| {
        Path::new(m)
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let me = name.to_ascii_lowercase();
    let mut out = Vec::new();
    for e in entries(dir) {
        let el = e.to_ascii_lowercase();
        if el == DISABLED
            || managed.contains(&el)
            || mods.iter().any(|m| m.eq_ignore_ascii_case(&e))
        {
            continue;
        }
        let fits = |s: &str| !s.is_empty() && (el == s || el.starts_with(&format!("{s}.")));
        let best = mods
            .iter()
            .map(|m| stem(m))
            .filter(|s| fits(s))
            .map(|s| s.len())
            .max();
        let Some(best) = best else { continue };
        let owners: Vec<&String> = mods
            .iter()
            .filter(|m| stem(m).len() == best && fits(&stem(m)))
            .collect();
        if owners.len() == 1 && owners[0].to_ascii_lowercase() == me {
            out.push(e);
        }
    }
    out
}

/// Prior launcher versions installed into root/mods only. Adopt once on first listing,
/// before showing the files the user will confirm. Never claim a changed receipt entry.
pub fn adopt(d: &Dirs) -> io::Result<()> {
    let path = d.root.join(RECEIPT);
    let old = tx::hash(&path)?;
    let mut packages = receipts(&d.root)?;
    let managed = managed_names(&d.root);
    let mut changed = false;
    for on in [true, false] {
        let dir = tx::checked(&d.root, &Path::new("mods").join(prefix(on)))?;
        for name in mod_files(&dir) {
            let id = format!("{}{name}", prefix(on));
            if managed.contains(&name.to_ascii_lowercase())
                || packages
                    .values()
                    .any(|f| f.keys().any(|n| n.eq_ignore_ascii_case(&id)))
                || packages.contains_key(&name)
            {
                continue;
            }
            let mut files = Files::new();
            files.insert(id.clone(), live(&d.root, &id)?);
            for n in legacy_companions(&dir, &name, &managed) {
                let p = tx::checked(&dir, Path::new(&n))?;
                let rel = format!("{}{n}", prefix(on));
                if p.is_dir() {
                    for (child, h) in tree(&p)? {
                        files.insert(format!("{rel}/{child}"), h);
                    }
                } else {
                    files.insert(rel, tx::hash(&p)?);
                }
            }
            files.retain(|n, _| !packages.values().any(|f| f.contains_key(n)));
            packages.insert(name, files);
            changed = true;
        }
    }
    if changed {
        tx::apply(
            &d.root,
            vec![(RECEIPT.into(), old, Some(serde_json::to_vec(&packages)?))],
        )?;
    }
    Ok(())
}

// ---------- the list ----------

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Mod {
    /// `install`, `bin` or `user` (see [`Place`]).
    pub place: String,
    /// The folder as the page names it.
    pub folder: String,
    pub name: String,
    /// At the top of its folder (loaded at the next start while the Mods setting is On), not in `disabled\`.
    pub enabled: bool,
    pub size: u64,
    /// Last written, in seconds since 1970.
    pub modified: u64,
    /// From the file's version resource ("" when it has none).
    pub version: String,
    pub product: String,
    pub description: String,
    pub sha256: String,
    /// The files and folders that move and go with it.
    pub companions: Vec<String>,
    /// Why the launcher manages it (then it is not changed here).
    pub managed: Option<String>,
    /// Turned on but not loaded: a mod of the same name in an earlier folder loads in its place.
    pub shadowed: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub place: String,
    pub label: String,
    pub path: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub recovered: Vec<String>,
    pub bytes: u64,
    pub mods: Vec<Mod>,
    pub folders: Vec<Folder>,
}

fn modified(m: &fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// Every mod in the three folders, on or off, in the engine's order.
pub fn list(d: &Dirs) -> Listing {
    let packages = receipts(&d.root).unwrap_or_default();
    let mut first: HashMap<String, Place> = HashMap::new();
    let mut mods = Vec::new();
    let mut folders = Vec::new();
    for p in Place::ALL {
        let Some(dir) = d.dir(p) else { continue };
        folders.push(Folder {
            place: p.id().into(),
            label: d.label(p),
            path: dir.display().to_string(),
        });
        let managed = managed_in(d, p);
        for enabled in [true, false] {
            let at = if enabled {
                dir.clone()
            } else {
                dir.join(DISABLED)
            };
            for name in mod_files(&at) {
                let path = at.join(&name);
                let meta = fs::metadata(&path).ok();
                let (version, product, description) = version_info(&path);
                let lc = name.to_ascii_lowercase();
                let shadowed = if enabled {
                    match first.get(&lc) {
                        Some(o) => Some(tr!("mods.shadowed", name = name, folder = d.label(*o))),
                        None => {
                            first.insert(lc.clone(), p);
                            None
                        }
                    }
                } else {
                    None
                };
                mods.push(Mod {
                    place: p.id().into(),
                    folder: if enabled {
                        d.label(p)
                    } else {
                        format!("{}\\{DISABLED}", d.label(p))
                    },
                    enabled,
                    size: meta.as_ref().map_or(0, |m| m.len()),
                    modified: meta.as_ref().map_or(0, modified),
                    version,
                    product,
                    description,
                    sha256: fetch::sha256(&path),
                    companions: companions(d, p, enabled, &name, &packages),
                    managed: managed.contains(&lc).then(sixm_why),
                    shadowed,
                    name,
                });
            }
        }
    }
    Listing {
        mods,
        folders,
        recovered: crate::addons::recovered(&d.root),
        bytes: 0,
    }
}

// ---------- turning on and off, removing ----------

/// Whether `name` looks like a short (8.3) alias, which Windows may resolve to another file's long name.
fn short_alias(name: &str) -> bool {
    name.split('~')
        .skip(1)
        .any(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// A mod's name as the page sends it: one plain file name (no folder, no `..`, no stream, no short alias), a
/// `.dll` or `.asi`.
fn check_name(name: &str) -> R<()> {
    let not_a_mod = || tr!("mods.not_mod_name", name = format!("{name:?}"));
    let p = update::entry_path(name).map_err(|_| not_a_mod())?;
    if p.components().count() != 1 || !is_mod_name(name) || short_alias(name) {
        return Err(not_a_mod());
    }
    Ok(())
}

/// The folder a mod is in now.
fn folder_of(d: &Dirs, p: Place, enabled: bool) -> R<PathBuf> {
    let dir = d.dir(p).ok_or_else(|| tr!("mods.no_localappdata"))?;
    Ok(if enabled { dir } else { dir.join(DISABLED) })
}

/// Renames `from` to `to`, never over something already at `to` (`fs::rename` replaces a file on Windows).
#[cfg(windows)]
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::HSTRING;
    // SAFETY: two NUL-terminated paths; no flag: the move fails when `to` exists.
    unsafe {
        MoveFileExW(
            &HSTRING::from(from.as_os_str()),
            &HSTRING::from(to.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

#[cfg(not(windows))]
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if there(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

pub type Trash<'a> = &'a dyn Fn(&[PathBuf]) -> R<()>;
pub fn set_enabled(d: &Dirs, place: Place, name: &str, enable: bool, shown: &[String]) -> R<()> {
    manage(d, place, name, !enable, shown, None).map(drop)
}
pub fn remove(
    d: &Dirs,
    place: Place,
    name: &str,
    enabled: bool,
    shown: &[String],
    trash: Trash,
) -> R<Vec<String>> {
    manage(d, place, name, enabled, shown, Some(trash))
}
fn manage(
    d: &Dirs,
    place: Place,
    name: &str,
    on: bool,
    shown: &[String],
    trash: Option<Trash>,
) -> R<Vec<String>> {
    check_name(name)?;
    if managed_in(d, place).contains(&name.to_ascii_lowercase()) {
        return Err(sixm_why());
    }
    let from = folder_of(d, place, on)?;
    let to = folder_of(d, place, !on)?;
    if !mod_files(&from).iter().any(|m| m == name) {
        return Err(tr!("mods.gone", name = name));
    }
    let root = &d.root;
    let _lock = tx::lock(root)?;
    (|| -> io::Result<Vec<String>> {
        let old = tx::hash(&root.join(RECEIPT))?;
        let mut r = receipts(root)?;
        let package = if place == Place::Install {
            owned(root, &r, name, on)?
        } else {
            None
        };
        let mut expected = shown.to_vec();
        expected.push(name.into());
        expected.sort();
        let Some((id, names)) = package else {
            #[cfg(not(test))]
            if crate::game::running() {
                return Err(io::Error::other(tr!(
                    "transaction.close_the_game_and_retry"
                )));
            }
            if trash.is_some() {
                return Err(io::Error::other(tr!("mods.manual_mod_remove_it_in_its")));
            }
            if !shown.is_empty() {
                return Err(io::Error::other(tr!("mods.package_changed_refresh_mods")));
            }
            fs::create_dir_all(&to)?;
            rename_new(&from.join(name), &to.join(name))?;
            return Ok(expected);
        };
        if names != expected {
            return Err(io::Error::other(tr!(
                "mods.companions_changed",
                name = name
            )));
        }
        let files = r.remove(&id).unwrap();
        let mut changes = vec![];
        let mut moved = Files::new();
        for n in &names {
            let src = format!("{}{n}", prefix(on));
            let h = files[&src].clone();
            if trash.is_none() {
                let dst = format!("{}{n}", prefix(!on));
                if !live(root, &dst)?.is_empty() {
                    return Err(io::Error::other(tr!(
                        "mods.destination_already_has_a_n",
                        n = n
                    )));
                }
                changes.push((
                    Path::new("mods").join(&dst),
                    String::new(),
                    Some(tx::Source::Move(Path::new("mods").join(&src), h.clone())),
                ));
                moved.insert(dst, h.clone());
            }
            if trash.is_some() {
                changes.push((Path::new("mods").join(src), h, None));
            }
        }
        if trash.is_none() {
            r.insert(id.clone(), moved);
        }
        changes.push((
            RECEIPT.into(),
            old,
            Some(tx::Source::Bytes(serde_json::to_vec(&r)?)),
        ));
        let backup = tx::execute(
            root,
            changes,
            if trash.is_some() { "remove" } else { "toggle" },
            || Ok(()),
        )?;
        if let Some(bin) = trash {
            let mut paths = vec![];
            for (i, n) in names.iter().enumerate() {
                let p = backup.join("removed").join(n);
                fs::create_dir_all(p.parent().unwrap())?;
                rename_new(&backup.join(format!("old{i}")), &p)?;
                paths.push(p);
            }
            bin(&paths).map_err(|e| {
                io::Error::other(tr!(
                    "mods.removed_check_path_and_the",
                    e = e,
                    path = backup.display()
                ))
            })?;
        }
        let _ = tx::backups(root, false);
        Ok(names)
    })()
    .map_err(|e| e.to_string())
}

// ---------- adding ----------

/// One thing an add puts at the top of the mods folder.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct AddItem {
    pub name: String,
    pub folder: bool,
    /// Bytes (a folder's: all its files).
    pub size: u64,
    /// A folder's files.
    pub files: u64,
    /// A `.dll` or `.asi` the engine would load.
    pub is_mod: bool,
    /// A mod's SHA-256 (the bytes that are put in place: the copy made here).
    pub sha256: String,
    pub version: String,
    pub product: String,
}

/// What an add would do, for the page to show and the player to confirm.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct AddPlan {
    pub token: String,
    /// The picked file's name.
    pub source: String,
    pub items: Vec<AddItem>,
    /// Items `mods\` already has (added turned on).
    pub conflicts_on: Vec<String>,
    /// Items `mods\disabled\` already has (added turned off).
    pub conflicts_off: Vec<String>,
    pub paths: Vec<String>,
}

/// A picked mod, copied (or unpacked) into a temporary folder: what is confirmed is what is put in place.
pub struct Staged {
    _tmp: TempDir,
    root: PathBuf,
    pub plan: AddPlan,
    before: Files,
    source: Files,
}

fn tree_size(p: &Path) -> (u64, u64) {
    let Ok(m) = fs::symlink_metadata(p) else {
        return (0, 0);
    };
    if m.is_file() {
        return (m.len(), 1);
    }
    let mut out = (0, 0);
    if m.is_dir() {
        for e in entries(p) {
            let (b, n) = tree_size(&p.join(e));
            out = (out.0 + b, out.1 + n);
        }
    }
    out
}

/// The folder of an unpacked zip whose top is the mods folder's: its own top when that has a mod, else (up to four
/// times) its one folder, or a `mods` folder in it.
fn content_root(top: &Path) -> Option<PathBuf> {
    let mut root = top.to_path_buf();
    for _ in 0..4 {
        if !mod_files(&root).is_empty() {
            return Some(root);
        }
        let es = entries(&root);
        if let [one] = es.as_slice()
            && root.join(one).is_dir()
        {
            root = root.join(one);
            continue;
        }
        if let Some(m) = es
            .iter()
            .find(|e| e.eq_ignore_ascii_case("mods") && root.join(e).is_dir())
        {
            root = root.join(m);
            continue;
        }
        break;
    }
    (!mod_files(&root).is_empty()).then_some(root)
}

/// Copies a picked `.dll` or `.asi`, or unpacks a picked `.zip` (with the updater's checks: no entry outside the
/// folder, no links, no name twice, a size limit), into a temporary folder, and says what an add would put where.
pub fn stage(src: &Path, d: &Dirs, token: &str) -> R<Staged> {
    let file = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| tr!("mods.not_a_file"))?
        .to_owned();
    if !src.is_file() {
        return Err(tr!("mods.file_not_a_file", file = file));
    }
    let ext = Path::new(&file)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let tmp = TempDir::new("mod-add")?;
    let top = tmp.join("x");
    fs::create_dir_all(&top).map_err(|e| e.to_string())?;
    let root = match ext.as_str() {
        "dll" | "asi" => {
            check_name(&file)?;
            fs::copy(src, top.join(&file)).map_err(|e| format!("{file}: {e}"))?;
            top
        }
        "zip" => {
            update::unpack(src, &top)?;
            content_root(&top).ok_or_else(|| tr!("mods.zip_no_mod"))?
        }
        _ => return Err(tr!("mods.wrong_type")),
    };
    let managed = managed_names(&d.root);
    let mut items = Vec::new();
    for n in entries(&root) {
        let lc = n.to_ascii_lowercase();
        if short_alias(&n) {
            return Err(tr!("mods.zip_short_name", name = n));
        }
        if lc == DISABLED {
            return Err(tr!("mods.zip_disabled_folder", folder = DISABLED));
        }
        if managed.contains(&lc) {
            return Err(tr!("mods.zip_sixm", name = n));
        }
        let p = root.join(&n);
        let folder = p.is_dir();
        let (size, files) = tree_size(&p);
        let is_mod = !folder && is_mod_name(&n);
        let (version, product, _) = if is_mod {
            version_info(&p)
        } else {
            Default::default()
        };
        items.push(AddItem {
            sha256: if is_mod {
                fetch::sha256(&p)
            } else {
                String::new()
            },
            name: n,
            folder,
            size,
            files,
            is_mod,
            version,
            product,
        });
    }

    let source = tree(&root).map_err(|e| e.to_string())?;
    let before = snapshot(d, &source).map_err(|e| e.to_string())?;
    let clash = |on| {
        source
            .keys()
            .filter(|n| !before[&format!("{}{n}", prefix(on))].is_empty())
            .cloned()
            .collect()
    };
    let plan = AddPlan {
        token: token.into(),
        source: file,
        items,
        paths: source.keys().cloned().collect(),
        conflicts_on: clash(true),
        conflicts_off: clash(false),
    };
    Ok(Staged {
        _tmp: tmp,
        root,
        plan,
        before,
        source,
    })
}

pub(crate) fn tree(root: &Path) -> io::Result<Files> {
    fn visit(root: &Path, dir: &Path, out: &mut Files) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let rel = path.strip_prefix(root).unwrap();
            tx::checked(root, rel)?;
            if path.is_dir() {
                visit(root, &path, out)?
            } else {
                let n = rel
                    .to_str()
                    .ok_or_else(|| io::Error::other(tr!("mods.invalid_filename")))?
                    .replace('\\', "/");
                out.insert(n, tx::hash(&path)?);
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    visit(root, root, &mut out)?;
    Ok(out)
}
fn snapshot(d: &Dirs, source: &Files) -> io::Result<Files> {
    let mut out = Files::new();
    out.insert(String::new(), tx::hash(&d.root.join(RECEIPT))?);
    for n in source.keys() {
        for on in [true, false] {
            let path = format!("{}{n}", prefix(on));
            out.insert(path.clone(), live(&d.root, &path)?);
        }
    }
    Ok(out)
}

pub fn commit(st: &Staged, d: &Dirs, on: bool, replace: bool) -> R<Vec<String>> {
    commit_with(st, d, on, replace, || Ok(()))
}
fn commit_with(
    st: &Staged,
    d: &Dirs,
    on: bool,
    replace: bool,
    step: impl FnMut() -> io::Result<()>,
) -> R<Vec<String>> {
    let root = &d.root;
    let _lock = tx::lock(root)?;
    (|| -> io::Result<Vec<String>> {
        if snapshot(d, &st.source)? != st.before || tree(&st.root)? != st.source {
            return Err(io::Error::other(tr!(
                "mods.files_changed_review_the_package_again"
            )));
        }
        let mut packages = receipts(root)?;
        let mut plugins = st
            .plan
            .items
            .iter()
            .filter(|i| i.is_mod)
            .map(|i| i.name.clone())
            .collect::<Vec<_>>();
        plugins.sort();
        for n in &plugins {
            if !st.before[&format!("{}{n}", prefix(!on))].is_empty() {
                return Err(io::Error::other(tr!("mods.n_exists_in_the_other", n = n)));
            }
            if managed_names(root).contains(&n.to_ascii_lowercase()) {
                return Err(io::Error::other(sixm_why()));
            }
        }
        let id = plugins
            .first()
            .ok_or_else(|| io::Error::other(tr!("mods.no_native_mod")))?
            .clone();
        let mut files = packages.remove(&id).unwrap_or_default();
        if files.keys().any(|n| n.starts_with("disabled/") == on) {
            return Err(io::Error::other(tr!("mods.n_exists_in_the_other", n = id)));
        }
        let mut changes = vec![];
        for (n, h) in &st.source {
            let path = format!("{}{n}", prefix(on));
            let old = &st.before[&path];
            if !old.is_empty() && !replace {
                return Err(io::Error::other(tr!(
                    "mods.review_the_conflict_with_n",
                    n = n
                )));
            }
            let mut shared = false;
            for f in packages.values_mut() {
                if let Some(h) = f.get_mut(&path) {
                    h.clear();
                    shared = true;
                }
            }
            let mut dest = Path::new("mods").join(&path);
            let mut expected = old.clone();
            if shared || (!old.is_empty() && files.get(&path) != Some(old)) {
                if plugins.contains(n) {
                    return Err(io::Error::other(tr!("mods.n_is_unowned_or_changed", n = n)));
                }
                files.insert(path.clone(), String::new());
                dest = Path::new(".vicity-defaults").join(&id).join(h).join(n);
                expected = tx::hash(&tx::checked(root, &dest)?)?;
                if expected == *h {
                    continue;
                }
                if !expected.is_empty() {
                    return Err(io::Error::other(tr!("mods.saved_default_changed_n", n = n)));
                }
            } else {
                files.insert(path, h.clone());
            }
            changes.push((
                dest,
                expected,
                Some(tx::Source::Copy(st.root.join(n), h.clone())),
            ));
        }
        packages.insert(id.clone(), files);
        changes.push((
            RECEIPT.into(),
            st.before[""].clone(),
            Some(tx::Source::Bytes(serde_json::to_vec(&packages)?)),
        ));
        tx::execute(root, changes, &id, step)?;
        Ok(st.plan.paths.clone())
    })()
    .map_err(|e| e.to_string())
}

// ---------- Windows: the recycle bin and version resources ----------

/// Moves `paths` to the recycle bin with the Explorer's own operation. Where a file cannot be recycled (a drive
/// with no recycle bin, a file too large for it) Windows asks before it deletes it for good.
#[cfg(windows)]
pub fn to_recycle_bin(paths: &[PathBuf]) -> R<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    use windows::core::PCWSTR;
    if paths.is_empty() {
        return Ok(());
    }
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        let abs = std::path::absolute(p).map_err(|e| e.to_string())?;
        let mut w: Vec<u16> = abs.as_os_str().encode_wide().collect();
        // The shell takes no \\?\ paths.
        let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
        let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        if w.starts_with(&unc) {
            w = r"\\"
                .encode_utf16()
                .chain(w[unc.len()..].iter().copied())
                .collect();
        } else if w.starts_with(&verbatim) {
            w.drain(..verbatim.len());
        }
        if w.is_empty() || w.contains(&0) {
            return Err(tr!("mods.cannot_remove", path = p.display()));
        }
        list.extend(w);
        list.push(0);
    }
    list.push(0);
    let flags = FOF_ALLOWUNDO.0
        | FOF_NOCONFIRMATION.0
        | FOF_NOERRORUI.0
        | FOF_SILENT.0
        | FOF_WANTNUKEWARNING.0;
    // SAFETY: a double-NUL-terminated list of NUL-terminated paths that outlives the call.
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = PCWSTR(list.as_ptr());
    op.fFlags = flags as u16;
    let r = unsafe { SHFileOperationW(&mut op) };
    let name = |p: &PathBuf| {
        p.file_name().map_or_else(
            || p.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let (left, gone): (Vec<&PathBuf>, Vec<&PathBuf>) = paths.iter().partition(|p| there(p));
    if left.is_empty() && r == 0 {
        return Ok(());
    }
    let why = if op.fAnyOperationsAborted.as_bool() {
        tr!("mods.bin.cancelled")
    } else if r != 0 {
        tr!("mods.bin.error", code = r)
    } else {
        tr!("mods.bin.still_there")
    };
    let left: Vec<String> = left.into_iter().map(name).collect();
    let gone: Vec<String> = gone.into_iter().map(name).collect();
    Err(if gone.is_empty() {
        tr!("mods.bin.not_removed", why = why)
    } else {
        tr!(
            "mods.bin.partly",
            why = why,
            gone = gone.join(", "),
            left = left.join(", ")
        )
    })
}

#[cfg(not(windows))]
pub fn to_recycle_bin(_paths: &[PathBuf]) -> R<()> {
    Err(tr!("mods.bin.not_windows"))
}

/// A file's version, product name and description from its version resource (read as data: nothing of it runs).
#[cfg(windows)]
pub fn version_info(path: &Path) -> (String, String, String) {
    use std::ffi::c_void;
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    use windows::core::{HSTRING, w};
    let name = HSTRING::from(path.as_os_str());
    // SAFETY: the buffer is as large as Windows asked for; every pointer VerQueryValueW hands back points into it
    // and is read only within the length it gives.
    unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return Default::default();
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(&name, None, size, buf.as_mut_ptr().cast()).is_err() {
            return Default::default();
        }
        let block = buf.as_ptr().cast::<c_void>();
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let mut version = String::new();
        if VerQueryValueW(block, w!("\\"), &mut p, &mut len).as_bool()
            && !p.is_null()
            && len as usize >= size_of::<VS_FIXEDFILEINFO>()
        {
            let fi = std::ptr::read_unaligned(p.cast::<VS_FIXEDFILEINFO>());
            if fi.dwSignature == 0xFEEF_04BD {
                version = format!(
                    "{}.{}.{}.{}",
                    fi.dwFileVersionMS >> 16,
                    fi.dwFileVersionMS & 0xFFFF,
                    fi.dwFileVersionLS >> 16,
                    fi.dwFileVersionLS & 0xFFFF
                );
            }
        }
        let mut langs: Vec<(u16, u16)> = Vec::new();
        if VerQueryValueW(block, w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool()
            && !p.is_null()
        {
            let n = len as usize / 4;
            for i in 0..n {
                let l = std::ptr::read_unaligned(p.cast::<u16>().add(i * 2));
                let c = std::ptr::read_unaligned(p.cast::<u16>().add(i * 2 + 1));
                langs.push((l, c));
            }
        }
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
        let text = |key: &str| -> String {
            for (l, c) in &langs {
                let q = HSTRING::from(format!("\\StringFileInfo\\{l:04x}{c:04x}\\{key}"));
                let mut p: *mut c_void = std::ptr::null_mut();
                let mut len = 0u32;
                if VerQueryValueW(block, &q, &mut p, &mut len).as_bool() && !p.is_null() && len > 0
                {
                    let s: Vec<u16> = (0..len as usize)
                        .map(|i| std::ptr::read_unaligned(p.cast::<u16>().add(i)))
                        .take_while(|&c| c != 0)
                        .collect();
                    let t = String::from_utf16_lossy(&s).trim().to_owned();
                    if !t.is_empty() {
                        return t;
                    }
                }
            }
            String::new()
        };
        if version.is_empty() {
            version = text("FileVersion");
        }
        let cap = |s: String| s.chars().take(120).collect::<String>();
        (
            cap(version),
            cap(text("ProductName")),
            cap(text("FileDescription")),
        )
    }
}

#[cfg(not(windows))]
pub fn version_info(_path: &Path) -> (String, String, String) {
    Default::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    /// The per-user folder kept at its old name (`%LOCALAPPDATA%\jaxe\mods`, by the rename's rule) is named as that
    /// folder, in the folder list, on each mod, on and off, and in "shadowed by": never `vicity\mods`, which may not
    /// exist.
    #[test]
    fn the_old_user_folder_is_named_as_it_is() {
        let t = crate::fetch::TempDir::new("mods-old-user").unwrap();
        let user = t.join("local").join("jaxe").join("mods");
        let d = Dirs {
            root: t.join("install"),
            user: Some(user.clone()),
        };
        fs::create_dir_all(user.join(DISABLED)).unwrap();
        fs::create_dir_all(d.root.join("bin").join("mods")).unwrap();
        fs::write(user.join("cam.asi"), b"x").unwrap();
        fs::write(user.join(DISABLED).join("off.asi"), b"x").unwrap();
        // The same name earlier in the engine's order: the user copy is the shadowed one.
        fs::write(d.root.join("bin").join("mods").join("cam.asi"), b"x").unwrap();
        fs::write(user.join("own.asi"), b"x").unwrap();
        assert!(!t.join("local").join("vicity").exists());
        let old = "%LOCALAPPDATA%\\jaxe\\mods";
        assert_eq!(d.label(Place::User), old);
        let got = list(&d);
        let folder = got.folders.iter().find(|f| f.place == "user").unwrap();
        assert_eq!(folder.label, old);
        let by = |n: &str| got.mods.iter().find(|m| m.name == n).unwrap();
        assert_eq!(by("own.asi").folder, old);
        assert_eq!(by("off.asi").folder, format!("{old}\\{DISABLED}"));
        // The later copy is the user one; its note names the earlier folder.
        let cams: Vec<_> = got.mods.iter().filter(|m| m.name == "cam.asi").collect();
        assert_eq!(cams.len(), 2);
        assert!(cams.iter().any(|m| m.folder == old && m.shadowed.is_some()));
        // The renamed folder, and any other install folder, keep their names.
        let new = Dirs {
            root: t.join("install"),
            user: Some(t.join("local").join("vicity").join("mods")),
        };
        assert_eq!(new.label(Place::User), "%LOCALAPPDATA%\\vicity\\mods");
        assert_eq!(d.label(Place::Bin), "bin\\mods");
        assert_eq!(d.label(Place::Install), "mods");
    }

    #[test]
    fn legacy_adoption() {
        let t = crate::fetch::TempDir::new("legacy-mod").unwrap();
        let d = Dirs {
            root: t.0.clone(),
            user: None,
        };
        let m = d.root.join("mods");
        fs::create_dir_all(m.join("Foo")).unwrap();
        for n in ["Foo.asi", "Foo.ini", "Foo/data"] {
            fs::write(m.join(n), n).unwrap();
        }
        adopt(&d).unwrap();
        let shown = list(&d).mods[0].companions.clone();
        assert_eq!(shown.len(), 2);
        set_enabled(&d, Place::Install, "Foo.asi", false, &shown).unwrap();
        assert!(m.join("disabled/Foo/data").is_file());
        remove(&d, Place::Install, "Foo.asi", false, &shown, &|_| Ok(())).unwrap();
        assert!(!m.join("disabled/Foo.ini").exists());
    }

    #[test]
    fn discovery_opens_bundled_guides_only() {
        use crate::pcsetup::link_target;
        assert_eq!(
            link_target("portwatch"),
            Some("https://portwatch-vi.xyz/mods/")
        );
        assert_eq!(
            link_target("mod:lightbar"),
            Some("https://github.com/keiranross/lightbar")
        );
        for id in [
            "mod:",
            "mod:Lightbar",
            "mod:lightbar/..",
            "mod:https://evil.example",
        ] {
            assert!(link_target(id).is_none());
        }
        let valid = json!({
            "id": "test", "repo": "owner/mod", "name": "Mod",
            "file": "mod.asi", "loader": "plugins"
        });
        assert!(parse_guides(&json!([valid]).to_string()).is_some());
        assert!(parse_guides(&json!([valid, valid]).to_string()).is_none());
        for (field, value) in [
            ("name", "Other Launcher"),
            ("repo", "owner/../target"),
            ("repo", "owner/repo?redirect"),
            ("repo", "https://evil.example"),
            ("file", "../mod.asi"),
            ("file", "mod.exe"),
            ("loader", "scripts"),
        ] {
            let mut bad = valid.clone();
            bad[field] = json!(value);
            assert!(parse_guides(&json!([bad]).to_string()).is_none(), "{value}");
        }
    }

    #[test]
    fn discovery_only_returns_unambiguous_versions_for_exact_repos() {
        let valid = json!({
            "id": "lightbar", "repo": "keiranross/lightbar", "category": "other",
            "also": ["fun"], "stale": false,
            "gh": {
                "fullName": "keiranross/lightbar", "archived": false,
                "release": {"tag": "v1.2.3-beta+4", "url": "https://evil.example"}
            }
        });
        let versions =
            |rows| parse_versions(&serde_json::to_vec(&json!({"mods": rows})).unwrap()).unwrap();
        assert_eq!(
            versions(json!([valid, null])),
            HashMap::from([("lightbar".to_owned(), "v1.2.3-beta+4".to_owned())])
        );
        assert!(versions(json!([valid, valid])).is_empty());
        for (path, value) in [
            ("/id", json!("unknown")),
            ("/repo", json!("keiranross/Lightbar")),
            ("/gh/fullName", json!("other/lightbar")),
            ("/category", json!("launchers")),
            ("/also", json!(["launchers"])),
            ("/gh/archived", json!(true)),
            ("/stale", json!(true)),
            ("/gh/release/tag", json!(null)),
            ("/gh/release/tag", json!("v1\nspoof")),
            ("/gh/release/tag", json!("v1\u{202e}tag")),
            ("/gh/release/tag", json!("v1<img>")),
            ("/gh/release/tag", json!("https://evil.example")),
            ("/gh/release/tag", json!("a".repeat(65))),
        ] {
            let mut bad = valid.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(versions(json!([bad])).is_empty(), "{path}");
        }
        assert!(parse_versions(b"{").is_none());
        assert!(parse_versions(br#"{"mods":{}}"#).is_none());
        assert!(parse_versions(b"\xff").is_none());
    }

    fn install(t: &TempDir) -> Dirs {
        let root = t.join("install");
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("bin").join("mods")).unwrap();
        Dirs {
            root,
            user: Some(t.join("local").join("vicity").join("mods")),
        }
    }

    fn put(p: &Path, body: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    /// A recycle bin of the test's own: the paths are moved into `bin`.
    fn fake_bin(bin: &Path) -> impl Fn(&[PathBuf]) -> R<()> + '_ {
        move |paths: &[PathBuf]| {
            fs::create_dir_all(bin).unwrap();
            for p in paths {
                fs::rename(p, bin.join(p.file_name().unwrap())).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
    }

    #[test]
    fn names() {
        assert!(is_mod_name("Foo.asi") && is_mod_name("bar.DLL"));
        assert!(!is_mod_name("Foo.ini") && !is_mod_name(".asi") && !is_mod_name("x.asi.bak"));
        assert!(check_name("Foo.asi").is_ok());
        for bad in [
            "FOOBAR~1.ASI",
            "..\\x.dll",
            "a/b.dll",
            "sub\\b.dll",
            "x.txt",
            "C:x.dll",
            "x.dll:s",
            "CON.dll",
            "",
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lists_what_the_engine_loads() {
        let t = TempDir::new("modtest-list").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        put(&mods.join("Foo.asi"), "foo");
        put(&mods.join("Foo.ini"), "ini");
        put(&mods.join("Foo").join("data.txt"), "data");
        put(&mods.join("Foo.Bar.asi"), "foobar");
        put(&mods.join("Foo.Bar.ini"), "ini2");
        put(&mods.join("readme.txt"), "read");
        put(&mods.join("sixm_host.dll"), "host");
        put(&mods.join("sixm").join("sixm.dll"), "client");
        put(&mods.join(DISABLED).join("Old.dll"), "old");
        put(&mods.join(DISABLED).join("Old.ini"), "oldini");
        put(&d.root.join("bin").join("mods").join("FOO.asi"), "foo2");
        put(&d.user.clone().unwrap().join("User.asi"), "user");

        let l = list(&d);
        let names: Vec<(&str, &str, bool)> = l
            .mods
            .iter()
            .map(|m| (m.place.as_str(), m.name.as_str(), m.enabled))
            .collect();
        assert_eq!(
            names,
            [
                ("install", "Foo.Bar.asi", true),
                ("install", "Foo.asi", true),
                ("install", "sixm_host.dll", true),
                ("install", "Old.dll", false),
                ("bin", "FOO.asi", true),
                ("user", "User.asi", true)
            ]
        );
        let get = |n: &str| l.mods.iter().find(|m| m.name == n).unwrap();
        assert!(get("Foo.asi").companions.is_empty());
        assert!(get("Foo.Bar.asi").companions.is_empty());
        assert!(get("Old.dll").companions.is_empty());
        assert!(
            get("sixm_host.dll").managed.is_some() && get("sixm_host.dll").companions.is_empty()
        );
        assert!(get("Foo.asi").managed.is_none());
        assert!(
            get("FOO.asi")
                .shadowed
                .as_deref()
                .unwrap()
                .contains("mods loads first")
        );
        assert_eq!(get("Foo.asi").size, 3);
        assert_eq!(
            get("Foo.asi").sha256,
            "2C26B46B68FFC68FF99B453C1D30413413422D706483BFA0F98A5E886266E7AE"
        );

        // The engine's walk: the top of each folder only, first name wins; nothing in disabled\ or in sixm\.
        let loads = engine_loads(&d);
        assert_eq!(
            loads,
            [
                mods.join("Foo.Bar.asi"),
                mods.join("Foo.asi"),
                mods.join("sixm_host.dll"),
                d.user.clone().unwrap().join("User.asi")
            ]
        );
    }

    #[test]
    fn manual_toggle_leaves_unrecorded_neighbors_alone() {
        let t = TempDir::new("modtest-shared").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        put(&mods.join("Foo.asi"), "a");
        put(&mods.join("Foo.dll"), "b");
        put(&mods.join("Foo.ini"), "shared");
        assert!(companions(&d, Place::Install, true, "Foo.asi", &Packages::new()).is_empty());
        set_enabled(&d, Place::Install, "Foo.asi", false, &[]).unwrap();
        assert!(mods.join("Foo.ini").is_file() && mods.join("Foo.dll").is_file());
        assert!(mods.join(DISABLED).join("Foo.asi").is_file());
    }

    #[test]
    fn off_and_on_move_the_mod_with_its_files() {
        let t = TempDir::new("modtest-toggle").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        let zip = t.join("foo.zip");
        make_zip(
            &zip,
            &[
                ("Foo.asi", b"foo"),
                ("Foo.ini", b"ini"),
                ("Foo/data.txt", b"data"),
            ],
        );
        commit(&stage(&zip, &d, "1").unwrap(), &d, true, false).unwrap();
        put(&mods.join("sixm_host.dll"), "host");

        let with = ["Foo.ini".to_owned(), "Foo/data.txt".to_owned()];

        // The page showed fewer files than go with it now: refused, nothing moves.

        let e = set_enabled(&d, Place::Install, "Foo.asi", false, &with[..1]).unwrap_err();

        assert!(e.contains("changed since"), "{e}");

        assert!(mods.join("Foo.asi").is_file() && mods.join("Foo").is_dir());

        set_enabled(&d, Place::Install, "Foo.asi", false, &with).unwrap();
        let off = mods.join(DISABLED);
        assert!(off.join("Foo.asi").is_file() && off.join("Foo.ini").is_file());
        assert!(off.join("Foo").join("data.txt").is_file());
        assert!(!mods.join("Foo.asi").exists() && !mods.join("Foo/data.txt").exists());
        assert!(!engine_loads(&d).iter().any(|p| p.ends_with("Foo.asi")));

        // A newer copy put back by hand meanwhile: turning the old one on is refused and nothing moves.
        put(&mods.join("Foo.ini"), "mine");
        let e = set_enabled(&d, Place::Install, "Foo.asi", true, &with).unwrap_err();
        assert!(e.contains("already has a Foo.ini"), "{e}");
        assert!(off.join("Foo.asi").is_file() && !mods.join("Foo.asi").exists());
        assert_eq!(fs::read_to_string(mods.join("Foo.ini")).unwrap(), "mine");
        fs::remove_file(mods.join("Foo.ini")).unwrap();

        set_enabled(&d, Place::Install, "Foo.asi", true, &with).unwrap();
        assert!(mods.join("Foo.asi").is_file() && mods.join("Foo.ini").is_file());
        assert!(mods.join("Foo").join("data.txt").is_file());
        assert!(engine_loads(&d).iter().any(|p| p.ends_with("Foo.asi")));

        // Managed files and names from outside are refused.
        assert!(set_enabled(&d, Place::Install, "sixm_host.dll", false, &[]).is_err());
        assert!(set_enabled(&d, Place::Install, "..\\Foo.asi", false, &with).is_err());
        assert!(set_enabled(&d, Place::Install, "Gone.asi", false, &[]).is_err());
        // Another case or a short alias is not the listed name.
        assert!(set_enabled(&d, Place::Install, "foo.asi", false, &with).is_err());
        assert!(set_enabled(&d, Place::Install, "FOO~1.ASI", false, &with).is_err());
        assert!(mods.join("Foo.asi").is_file());
        assert!(mods.join("sixm_host.dll").is_file());
    }

    #[test]
    fn a_move_never_replaces() {
        let t = TempDir::new("modtest-rename").unwrap();
        put(&t.join("a.ini"), "new");
        put(&t.join("b.ini"), "theirs");
        assert!(rename_new(&t.join("a.ini"), &t.join("b.ini")).is_err());
        assert_eq!(fs::read_to_string(t.join("b.ini")).unwrap(), "theirs");
        rename_new(&t.join("a.ini"), &t.join("c.ini")).unwrap();
        assert_eq!(fs::read_to_string(t.join("c.ini")).unwrap(), "new");
    }

    #[test]
    fn remove_goes_to_the_bin_with_its_files() {
        let t = TempDir::new("modtest-remove").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        let zip = t.join("foo.zip");
        make_zip(&zip, &[("Foo.asi", b"foo"), ("Foo.ini", b"ini")]);
        commit(&stage(&zip, &d, "1").unwrap(), &d, true, false).unwrap();
        put(&mods.join("Other.asi"), "other");
        put(&mods.join("sixm_host.dll"), "host");
        let bin = t.join("bin");
        let trash = fake_bin(&bin);
        assert!(remove(&d, Place::Install, "Foo.asi", true, &[], &trash).is_err());
        assert!(mods.join("Foo.ini").is_file());
        let gone = remove(
            &d,
            Place::Install,
            "Foo.asi",
            true,
            &["Foo.ini".into()],
            &trash,
        )
        .unwrap();
        assert_eq!(gone, ["Foo.asi", "Foo.ini"]);
        assert!(bin.join("Foo.asi").is_file() && bin.join("Foo.ini").is_file());
        assert!(mods.join("Other.asi").is_file());
        assert!(remove(&d, Place::Install, "sixm_host.dll", true, &[], &trash).is_err());
        assert!(remove(&d, Place::Install, "Other.asi", false, &[], &trash).is_err());
        let fail = |_: &[PathBuf]| -> R<()> { Err("no".into()) };
        assert!(remove(&d, Place::Install, "Other.asi", true, &[], &fail).is_err());
        assert!(mods.join("Other.asi").is_file());
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let f = fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        for (n, b) in files {
            z.start_file(*n, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn adds_a_dll_turned_off_or_on() {
        let t = TempDir::new("modtest-add").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        let src = t.join("pick").join("New.asi");
        put(&src, "new");
        let st = stage(&src, &d, "1").unwrap();
        assert_eq!(st.plan.items.len(), 1);
        assert!(st.plan.items[0].is_mod);
        assert_eq!(st.plan.items[0].sha256, fetch::sha256(&src));
        // Changed after it was picked: what was shown is what goes in.
        put(&src, "changed");

        commit(&st, &d, false, false).unwrap();
        assert_eq!(
            fs::read_to_string(mods.join(DISABLED).join("New.asi")).unwrap(),
            "new"
        );
        assert!(!mods.join("New.asi").exists());

        let st = stage(&src, &d, "2").unwrap();
        assert_eq!(st.plan.conflicts_off, ["New.asi"]);
        assert!(st.plan.conflicts_on.is_empty());
        assert!(commit(&st, &d, true, true).is_err());
        commit(&st, &d, false, true).unwrap();
        assert_eq!(
            fs::read_to_string(mods.join("disabled/New.asi")).unwrap(),
            "changed"
        );
        assert!(!mods.join("New.asi").exists());
        assert!(stage(&t.join("pick").join("none.dll"), &d, "3").is_err());
        let txt = t.join("pick").join("x.txt");
        put(&txt, "x");
        assert!(stage(&txt, &d, "4").is_err());
    }

    #[test]
    fn adds_a_zip_and_asks_before_replacing() {
        let t = TempDir::new("modtest-zip").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        put(&mods.join("Foo.ini"), "my settings");
        let zip = t.join("Foo-1.2.zip");
        make_zip(
            &zip,
            &[
                ("Foo-1.2/Foo.asi", b"foo"),
                ("Foo-1.2/Foo.ini", b"defaults"),
                ("Foo-1.2/Foo/data.txt", b"data"),
            ],
        );
        let st = stage(&zip, &d, "1").unwrap();
        let names: Vec<&str> = st.plan.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Foo", "Foo.asi", "Foo.ini"]);
        assert!(st.plan.items[0].folder && st.plan.items[0].files == 1);
        assert_eq!(st.plan.conflicts_on, ["Foo.ini"]);
        // Not ticked: refused, nothing written.
        assert!(commit(&st, &d, true, false).is_err());
        assert_eq!(
            fs::read_to_string(mods.join("Foo.ini")).unwrap(),
            "my settings"
        );
        assert!(!mods.join("Foo.asi").exists());
        // A clash that came after the player looked: refused even with Replace ticked.
        put(&mods.join("Foo.asi"), "someone else's");
        assert!(commit(&st, &d, true, true).is_err());
        fs::remove_file(mods.join("Foo.asi")).unwrap();
        commit(&st, &d, true, true).unwrap();
        assert_eq!(
            fs::read_to_string(mods.join("Foo.ini")).unwrap(),
            "my settings"
        );
        assert!(d.root.join(".vicity-defaults/Foo.asi").is_dir());
        assert!(mods.join("Foo").join("data.txt").is_file());

        // A zip of a mods folder; one that reaches outside; one with no mod; one with sixm's files.
        let z2 = t.join("tree.zip");
        make_zip(&z2, &[("mods/Bar.dll", b"bar"), ("README.md", b"r")]);
        let st = stage(&z2, &d, "2").unwrap();
        assert_eq!(st.plan.items[0].name, "Bar.dll");
        let bad = t.join("bad.zip");
        make_zip(&bad, &[("Evil.asi", b"x"), ("../escape.txt", b"no")]);
        assert!(stage(&bad, &d, "3").is_err());
        assert!(!t.join("escape.txt").exists());
        let none = t.join("none.zip");
        make_zip(&none, &[("readme.txt", b"x"), ("scripts/a.luau", b"y")]);
        assert!(
            stage(&none, &d, "4")
                .err()
                .unwrap()
                .contains("no .dll or .asi")
        );
        let sixm = t.join("sixm.zip");
        make_zip(&sixm, &[("sixm_host.dll", b"x")]);
        assert!(stage(&sixm, &d, "5").err().unwrap().contains("multiplayer"));
        let alias = t.join("alias.zip");
        make_zip(&alias, &[("FASTER~1.ASI", b"x")]);
        assert!(
            stage(&alias, &d, "7")
                .err()
                .unwrap()
                .contains("another file")
        );
        let dis = t.join("dis.zip");
        make_zip(&dis, &[("A.asi", b"x"), ("disabled/B.asi", b"y")]);
        assert!(stage(&dis, &d, "6").is_err());
    }

    #[test]
    fn refuses_replacing_a_manual_plugin() {
        let t = TempDir::new("modtest-addfail").unwrap();
        let d = install(&t);
        let mods = d.root.join("mods");
        put(&mods.join("A.asi"), "old a");
        let zip = t.join("two.zip");
        make_zip(&zip, &[("A.asi", b"a"), ("B.asi", b"b")]);
        let st = stage(&zip, &d, "1").unwrap();
        assert_eq!(st.plan.conflicts_on, ["A.asi"]);
        assert!(commit(&st, &d, true, true).is_err());
        assert_eq!(fs::read_to_string(mods.join("A.asi")).unwrap(), "old a");
        assert!(!mods.join("B.asi").exists());
    }
    #[test]
    fn restart_recovers_complete_package_and_receipt() {
        for stop in 1..=9 {
            let t = TempDir::new("pkg-restart").unwrap();
            let d = install(&t);
            let m = d.root.join("mods");
            let a = t.join("a.zip");
            let b = t.join("b.zip");
            make_zip(&a, &[("A.asi", b"old"), ("res/data", b"old data")]);
            make_zip(&b, &[("A.asi", b"new"), ("res/data", b"new data")]);
            commit(&stage(&a, &d, "a").unwrap(), &d, true, false).unwrap();
            let receipt = fs::read(d.root.join(RECEIPT)).unwrap();
            let st = stage(&b, &d, "b").unwrap();
            put(&m.join("other.txt"), "unrelated");
            assert!(
                std::panic::catch_unwind(|| {
                    let mut i = 0;
                    commit_with(&st, &d, true, true, || {
                        i += 1;
                        assert_ne!(i, stop);
                        Ok(())
                    })
                })
                .is_err()
            );
            for _ in 0..2 {
                let _guard = tx::lock(&d.root).unwrap();
                assert_eq!(fs::read(m.join("A.asi")).unwrap(), b"old");
                assert_eq!(fs::read(m.join("res/data")).unwrap(), b"old data");
                assert_eq!(fs::read(m.join("other.txt")).unwrap(), b"unrelated");
                assert_eq!(fs::read(d.root.join(RECEIPT)).unwrap(), receipt);
            }
        }
    }
    #[test]
    fn package_update_preserves_edits_and_shared_resources() {
        let t = TempDir::new("pkg").unwrap();
        let d = install(&t);
        let m = d.root.join("mods");
        let bin = t.join("trash");
        let trash = fake_bin(&bin);
        for (a, b) in [("A.dll", "old"), ("B.dll", "other"), ("A.dll", "new")] {
            let zip = t.join(format!("{b}.zip"));
            make_zip(
                &zip,
                &[
                    (a, b.as_bytes()),
                    ("data/shared", b"resource"),
                    ("settings.ini", b"default"),
                ],
            );
            commit(&stage(&zip, &d, b).unwrap(), &d, true, true).unwrap();
            if b == "old" {
                put(&m.join("settings.ini"), "edit");
            }
        }
        assert_eq!(fs::read(m.join("A.dll")).unwrap(), b"new");
        remove(&d, Place::Install, "A.dll", true, &[], &trash).unwrap();
        assert_eq!(fs::read(m.join("data/shared")).unwrap(), b"resource");
        assert_eq!(fs::read(m.join("settings.ini")).unwrap(), b"edit");
    }

    /// A version resource is read from a file that has one (a copy of Windows' kernel32.dll), and none from one without.
    #[test]
    fn reads_a_version_resource() {
        let t = TempDir::new("modtest-ver").unwrap();
        let none = t.join("plain.dll");
        put(&none, "no resource");
        assert_eq!(version_info(&none), Default::default());
        let sys = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("kernel32.dll"));
        if let Some(k) = sys.filter(|k| k.is_file()) {
            let copy = t.join("kernel32-copy.dll");
            fs::copy(&k, &copy).unwrap();
            let (v, product, _) = version_info(&copy);
            assert!(v.split('.').count() == 4, "{v}");
            assert!(product.contains("Windows"), "{product}");
        }
    }

    /// The real recycle bin: one small temporary file goes there (run by hand; it stays in the bin).
    #[test]
    #[ignore]
    fn recycle_bin() {
        let t = TempDir::new("modtest-recycle").unwrap();
        let f = t.join("vicity-recycle-test.txt");
        put(&f, "x");
        to_recycle_bin(std::slice::from_ref(&f)).unwrap();
        assert!(!f.exists());
    }

    /// The real install on this PC, read only: what the page would list.
    #[test]
    #[ignore]
    fn this_pc() {
        let Some(root) = crate::game::find_root() else {
            return;
        };
        let l = list(&Dirs::new(&root));
        println!("{}", serde_json::to_string_pretty(&l).unwrap());
    }
}
