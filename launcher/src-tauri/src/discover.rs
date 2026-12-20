//! Discover (the Mods page's second tab): for each bundled card, what the launcher knows about it, kept apart so
//! that none stands in for another (`src/modstatus.ts` shows them):
//!
//! - the bundled reference version (`src/discover.json`, shipped with the launcher);
//! - the release PortWatch lists, when asked ([`releases`]: the one site the page already contacts), or the
//!   release noted by hand in `src/compat.json` with its date;
//! - the copy in the install ([`installed`]: the file found where its loader reads it, its version read from its
//!   version resource as data; scripts have none, so their version is unknown);
//! - whether anyone tested it with this ViCity (`src/compat.json` `tested`: empty until someone does).
//!
//! A tag, a file or a checksum says nothing about compatibility. Nothing here installs, runs or turns on a mod,
//! and nothing is sent anywhere.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::mods::{self, Dirs, Place};

/// What a refresh of the release tags got.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Releases {
    /// PortWatch answered with a list that could be read (false: offline, refused, or not a list).
    pub answered: bool,
    /// When it was asked, Unix seconds.
    pub checked: u64,
    /// The cards it named with an accepted tag (missing, stale, archived or listed twice: left out).
    pub versions: HashMap<String, String>,
}

fn releases_from(answer: Option<HashMap<String, String>>, checked: u64) -> Releases {
    Releases {
        answered: answer.is_some(),
        checked,
        versions: answer.unwrap_or_default(),
    }
}

/// Asks PortWatch (as the page always did) and says whether it answered.
pub fn releases() -> Releases {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    releases_from(mods::observed(), now)
}

/// A bundled card's copy in the install.
#[derive(Serialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub found: bool,
    /// The folder it is in, as the page names it (with `error`: the folder that could not be read).
    pub folder: String,
    /// In a folder its loader reads (not in `disabled\`).
    pub enabled: bool,
    /// From its version resource; "" when it has none (scripts never do): unknown.
    pub version: String,
    /// Set when `folder` exists but could not be read before the file was found (the error, as the system words
    /// it): whether the copy the loader takes is there is unknown, so this is never "not found". Left out when "".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Deserialize)]
struct Card {
    id: String,
    file: String,
    loader: String,
}

/// The bundled cards the Mods page accepts (`mods::guide`: only those).
fn cards() -> &'static [Card] {
    static CARDS: OnceLock<Vec<Card>> = OnceLock::new();
    CARDS.get_or_init(|| {
        serde_json::from_str::<Vec<Card>>(include_str!("../../src/discover.json"))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| mods::guide(&c.id).is_some())
            .collect()
    })
}

/// The file named `name` (any case) directly in `dir`, as the engine's loader takes it (`apps/vicity/src/mods.rs`
/// `load_mods`: `Path::is_file`, which follows a link to a file; a link that leads nowhere is no file). A folder
/// that does not exist has none; one that exists but cannot be read is an error: what is in it is unknown.
fn file_in(dir: &Path, name: &str, meta: &Meta<'_>) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // (An entry that cannot be read is an error too: it may be the file.)
    for e in entries {
        let e = e?;
        if !e.file_name().eq_ignore_ascii_case(name) {
            continue;
        }
        // Followed as `is_file` follows it, but only a link to nothing (not found) is no file: any other error
        // (access denied) leaves unknown whether this is the copy the loader takes, so it is an error, never
        // absence or a copy in a later folder.
        let path = e.path();
        match meta(&path) {
            Ok(m) if m.is_file() => return Ok(Some(path)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// How a file's metadata is read, links followed (`fs::metadata`; tests put a refusal in its place).
type Meta<'a> = dyn Fn(&Path) -> io::Result<fs::Metadata> + 'a;

/// Where a loader reads its files, in its order, with the folder's name and whether a file there is on: every folder
/// it loads from first, then the folders of files turned off (a copy turned off never hides the one in use).
fn places(d: &Dirs, loader: &str) -> Vec<(PathBuf, String, bool)> {
    match loader {
        "native" => {
            let on: Vec<(PathBuf, String)> = Place::ALL
                .iter()
                .filter_map(|&p| Some((d.dir(p)?, d.label(p))))
                .collect();
            let off = on.iter().map(|(dir, label)| {
                (
                    dir.join(mods::DISABLED),
                    format!("{label}\\{}", mods::DISABLED),
                    false,
                )
            });
            on.iter()
                .map(|(dir, label)| (dir.clone(), label.clone(), true))
                .chain(off)
                .collect()
        }
        "plugins" => vec![(
            d.root.join("bin").join("plugins"),
            "bin\\plugins".to_owned(),
            true,
        )],
        "scripts" => vec![(
            d.root.join("bin").join("scripts"),
            "bin\\scripts".to_owned(),
            true,
        )],
        _ => Vec::new(),
    }
}

/// Each bundled card's copy in the install (read only).
pub fn installed(d: &Dirs) -> HashMap<String, Installed> {
    installed_with(d, mods::version_info)
}

fn installed_with(
    d: &Dirs,
    version: impl Fn(&Path) -> (String, String, String),
) -> HashMap<String, Installed> {
    installed_by(d, version, &metadata)
}

fn metadata(p: &Path) -> io::Result<fs::Metadata> {
    fs::metadata(p)
}

fn installed_by(
    d: &Dirs,
    version: impl Fn(&Path) -> (String, String, String),
    meta: &Meta<'_>,
) -> HashMap<String, Installed> {
    cards()
        .iter()
        .map(|c| {
            // The folders in the loader's order: the first that has the file is the copy it takes, so a folder that
            // cannot be read before that leaves which copy unknown (never "not found").
            let mut got = Installed::default();
            for (dir, folder, enabled) in places(d, &c.loader) {
                match file_in(&dir, &c.file, meta) {
                    Ok(None) => continue,
                    Ok(Some(path)) => {
                        got = Installed {
                            found: true,
                            folder,
                            enabled,
                            version: if mods::is_mod_name(&c.file) {
                                version(&path).0
                            } else {
                                String::new()
                            },
                            error: String::new(),
                        };
                    }
                    Err(e) => {
                        got = Installed {
                            folder,
                            error: e.to_string(),
                            ..Installed::default()
                        };
                    }
                }
                break;
            }
            (c.id.clone(), got)
        })
        .collect()
}

/// One candidate of the compatibility queue (`src/compat.json`): a link and what to check before anyone may call it
/// tested. Nothing in it says it works.
#[derive(Deserialize)]
struct Queued {
    id: String,
    repo: String,
}

#[derive(Deserialize)]
struct Compat {
    queue: Vec<Queued>,
}

fn slug(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The queue's links, checked as the bundled cards' are (`owner/project` on GitHub, nothing else).
fn queue_links(text: &str) -> HashMap<String, String> {
    let Ok(c) = serde_json::from_str::<Compat>(text) else {
        return HashMap::new();
    };
    c.queue
        .into_iter()
        .filter_map(|q| {
            let (owner, project) = q.repo.split_once('/')?;
            let ok = slug(&q.id)
                && slug(owner)
                && !project.is_empty()
                && project.len() <= 100
                && !project.starts_with('.')
                && !project.contains("..")
                && project
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
            ok.then(|| (q.id, format!("https://github.com/{}", q.repo)))
        })
        .collect()
}

/// The page a queued candidate links to (`queue:<id>`).
pub fn queue_link(id: &str) -> Option<&'static str> {
    static LINKS: OnceLock<HashMap<String, String>> = OnceLock::new();
    LINKS
        .get_or_init(|| queue_links(include_str!("../../src/compat.json")))
        .get(id)
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::TempDir;

    #[test]
    fn a_refresh_tells_no_answer_from_an_answer_that_names_none() {
        let none = releases_from(None, 5);
        assert!(!none.answered && none.versions.is_empty());
        let empty = releases_from(Some(HashMap::new()), 5);
        assert!(empty.answered && empty.versions.is_empty());
        let one = releases_from(
            Some(HashMap::from([(
                "lightbar".to_owned(),
                "v1.3.0".to_owned(),
            )])),
            7,
        );
        assert_eq!(
            (one.answered, one.checked, one.versions.len()),
            (true, 7, 1)
        );
    }

    #[test]
    fn the_install_copy_is_found_where_its_loader_reads_it() {
        let t = TempDir::new("discover").unwrap();
        let root = t.join("install");
        let d = Dirs {
            root: root.clone(),
            user: Some(t.join("local").join("vicity").join("mods")),
        };
        let put = |p: PathBuf| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"x").unwrap();
        };
        // A native mod turned off, a VISE plugin, a script (any case), a script in the wrong folder.
        put(root.join("mods").join("disabled").join("fp_drivecam.dll"));
        put(root.join("bin").join("plugins").join("SimpleCamera.asi"));
        put(root.join("bin").join("scripts").join("LIGHTBAR.luau"));
        put(root.join("mods").join("open_access.luau"));
        let got = installed_with(&d, |p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                String::new(),
                String::new(),
            )
        });
        assert_eq!(got.len(), cards().len());
        let fp = &got["fp-drivecam"];
        assert!(fp.found && !fp.enabled);
        assert_eq!(fp.folder, "mods\\disabled");
        assert_eq!(
            fp.version, "fp_drivecam.dll",
            "read from its version resource"
        );
        let cam = &got["simple-camera"];
        assert!(cam.found && cam.enabled && cam.folder == "bin\\plugins");
        let lb = &got["lightbar"];
        assert!(
            lb.found && lb.version.is_empty(),
            "a script's version is unknown"
        );
        assert!(
            !got["open-all-interiors"].found,
            "not where the scripts loader reads"
        );
        assert_eq!(got["vimenu"], Installed::default());
    }

    #[test]
    fn queue_links_are_github_projects_only() {
        assert_eq!(
            queue_link("nofilter"),
            Some("https://github.com/keiranross/nofilter")
        );
        assert!(queue_link("missing").is_none());
        let bad = r#"{"queue":[
            {"id":"a","repo":"owner/../x"},{"id":"b","repo":"https://evil.example"},
            {"id":"c d","repo":"o/p"},{"id":"e","repo":"o/.p"},{"id":"ok","repo":"o/p"}]}"#;
        assert_eq!(
            queue_links(bad),
            HashMap::from([("ok".to_owned(), "https://github.com/o/p".to_owned())])
        );
        // The bundled queue: every entry has a link; a test record names exactly what was tested (the mod's
        // version, the ViCity build, the loader, the day) and its result.
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../src/compat.json")).unwrap();
        let queue = raw["queue"].as_array().unwrap();
        assert_eq!(
            queue_links(include_str!("../../src/compat.json")).len(),
            queue.len()
        );
        // None ship yet: a record must name the game build, the loader revision and the platform, which no test so
        // far has (src/modstatus.ts `testedWith` refuses one that does not).
        assert!(raw["tested"].as_array().unwrap().is_empty());
        for r in raw["tested"].as_array().unwrap() {
            for f in [
                "id",
                "version",
                "vicity",
                "game",
                "loader",
                "loaderRev",
                "platform",
                "date",
            ] {
                assert!(r[f].as_str().is_some_and(|s| !s.is_empty()), "{r}: {f}");
            }
            assert!(
                matches!(r["result"].as_str(), Some("works" | "fails")),
                "{r}"
            );
        }
    }

    /// A linked copy in `mods\` is the one the engine loads (it takes the first folder's), not the regular one in
    /// `bin\mods\`. (Windows lets only an administrator or Developer Mode make a file link: else this says so and
    /// checks nothing.)
    #[test]
    fn a_linked_copy_is_found_where_the_loader_finds_it() {
        let t = TempDir::new("discover-link").unwrap();
        let root = t.join("install");
        let d = Dirs {
            root: root.clone(),
            user: None,
        };
        let real = t.join("elsewhere").join("fp_drivecam.dll");
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::write(&real, b"x").unwrap();
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("bin").join("mods")).unwrap();
        fs::write(root.join("bin").join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        let link = root.join("mods").join("fp_drivecam.dll");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(&real, &link);
        if let Err(e) = made {
            // Nothing was checked: say so where the runner shows it even without --nocapture (a write to the
            // stderr handle itself is not captured), not as a quiet pass.
            use std::io::Write;
            let _ = writeln!(
                io::stderr(),
                "SKIPPED a_linked_copy_is_found_where_the_loader_finds_it: no file link could be made here ({e})"
            );
            return;
        }
        let got = installed_with(&d, |p| {
            (p.display().to_string(), String::new(), String::new())
        });
        let fp = &got["fp-drivecam"];
        assert_eq!(fp.folder, "mods", "{fp:?}");
        // One that leads nowhere is not loaded: the next folder's is.
        fs::remove_file(&real).unwrap();
        let got = installed_with(&d, |p| {
            (p.display().to_string(), String::new(), String::new())
        });
        assert_eq!(got["fp-drivecam"].folder, "bin\\mods");
    }

    /// A `mods` folder that is a directory junction is read through, as the loader's `read_dir` reads it (a junction
    /// needs no administrator).
    #[cfg(windows)]
    #[test]
    fn a_mods_folder_that_is_a_junction_is_followed() {
        let t = TempDir::new("discover-junction").unwrap();
        let root = t.join("install");
        let d = Dirs {
            root: root.clone(),
            user: None,
        };
        let real = t.join("elsewhere");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("fp_drivecam.dll"), b"x").unwrap();
        fs::create_dir_all(root.join("bin").join("mods")).unwrap();
        fs::write(root.join("bin").join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        let made = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(root.join("mods"))
            .arg(&real)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        {
            use std::os::windows::fs::MetadataExt;
            // A junction: a reparse point (FILE_ATTRIBUTE_REPARSE_POINT), not a folder of its own.
            let meta = fs::symlink_metadata(root.join("mods")).unwrap();
            assert!(meta.file_attributes() & 0x400 != 0, "{meta:?}");
        }
        let got = installed_with(&d, |p| {
            (p.display().to_string(), String::new(), String::new())
        });
        let fp = &got["fp-drivecam"];
        assert!(fp.found && fp.enabled && fp.error.is_empty(), "{fp:?}");
        assert_eq!(fp.folder, "mods", "{fp:?}");
        assert!(fp.version.ends_with("fp_drivecam.dll"), "{fp:?}");
        // Removing the junction itself leaves its target alone.
        fs::remove_dir(root.join("mods")).unwrap();
        assert!(real.join("fp_drivecam.dll").is_file());
    }

    /// Opens `dir` with no sharing, so that nothing else can list it until the handle is dropped (Windows error 32).
    #[cfg(windows)]
    fn lock_dir(dir: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS: needed to open a directory at all.
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(0x0200_0000)
            .open(dir)
            .unwrap()
    }

    /// A folder that exists but cannot be read leaves unknown which copy the loader takes: never "not found", and
    /// never a copy in a folder after it.
    #[cfg(windows)]
    #[test]
    fn an_unreadable_folder_is_reported_never_not_found() {
        let t = TempDir::new("discover-locked").unwrap();
        let root = t.join("install");
        let user = t.join("local").join("vicity").join("mods");
        let d = Dirs {
            root: root.clone(),
            user: Some(user.clone()),
        };
        let read = || {
            installed_with(&d, |p| {
                (p.display().to_string(), String::new(), String::new())
            })
        };
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::write(root.join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        assert!(read()["fp-drivecam"].found, "found while readable");

        // The file is in the locked folder itself.
        let lock = lock_dir(&root.join("mods"));
        let fp = read()["fp-drivecam"].clone();
        assert!(!fp.found && !fp.enabled && fp.version.is_empty(), "{fp:?}");
        assert_eq!(fp.folder, "mods");
        assert!(fp.error.contains("32"), "Windows error 32: {fp:?}");
        let json = serde_json::to_value(&fp).unwrap();
        assert_eq!(json["error"], fp.error.as_str(), "{json}");

        // An earlier folder locked while a later one has the file: which copy the loader takes is unknown.
        drop(lock);
        fs::remove_file(root.join("mods").join("fp_drivecam.dll")).unwrap();
        fs::create_dir_all(root.join("bin").join("mods")).unwrap();
        fs::write(root.join("bin").join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        let lock = lock_dir(&root.join("mods"));
        let fp = read()["fp-drivecam"].clone();
        assert!(
            !fp.found && fp.folder == "mods" && !fp.error.is_empty(),
            "{fp:?}"
        );
        drop(lock);
        assert_eq!(read()["fp-drivecam"].folder, "bin\\mods");

        // A later folder locked when no earlier one has the file (one that does not exist is no error).
        fs::remove_dir_all(root.join("mods")).unwrap();
        fs::remove_file(root.join("bin").join("mods").join("fp_drivecam.dll")).unwrap();
        fs::create_dir_all(&user).unwrap();
        fs::write(user.join("fp_drivecam.dll"), b"x").unwrap();
        let lock = lock_dir(&root.join("bin").join("mods"));
        let fp = read()["fp-drivecam"].clone();
        assert!(
            !fp.found && fp.folder == "bin\\mods" && !fp.error.is_empty(),
            "{fp:?}"
        );
        drop(lock);
        let fp = read()["fp-drivecam"].clone();
        assert!(fp.found && fp.error.is_empty(), "{fp:?}");
        assert_eq!(fp.folder, "%LOCALAPPDATA%\\vicity\\mods");

        // The copy in an earlier folder is the one taken: a later folder locked changes nothing.
        fs::write(root.join("bin").join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        let lock = lock_dir(&user);
        let fp = read()["fp-drivecam"].clone();
        assert!(
            fp.found && fp.folder == "bin\\mods" && fp.error.is_empty(),
            "{fp:?}"
        );
        drop(lock);
        // A card that is found does not say "error" to the page.
        assert!(serde_json::to_value(&fp).unwrap().get("error").is_none());
    }

    /// The matching name is there but its metadata cannot be read (access denied): which copy the loader takes is
    /// unknown, so the card says it cannot read that folder, never "not found" and never a copy in a later folder.
    #[test]
    fn a_denied_lookup_of_the_file_is_an_error_never_absence() {
        let t = TempDir::new("discover-denied").unwrap();
        let root = t.join("install");
        let d = Dirs {
            root: root.clone(),
            user: None,
        };
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("bin").join("mods")).unwrap();
        fs::write(root.join("mods").join("FP_DriveCam.dll"), b"x").unwrap();
        fs::write(root.join("bin").join("mods").join("fp_drivecam.dll"), b"x").unwrap();
        let denied = root.join("mods").join("FP_DriveCam.dll");
        let version = |p: &Path| (p.display().to_string(), String::new(), String::new());
        let deny = |p: &Path| {
            if p == denied {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                fs::metadata(p)
            }
        };
        let fp = installed_by(&d, version, &deny)["fp-drivecam"].clone();
        assert!(!fp.found && !fp.enabled, "{fp:?}");
        assert_eq!(fp.folder, "mods", "not the later copy in bin\\mods: {fp:?}");
        assert!(!fp.error.is_empty(), "{fp:?}");
        // Only the later copy there and its lookup denied: still an error, never "not found".
        fs::remove_file(&denied).unwrap();
        let later = root.join("bin").join("mods").join("fp_drivecam.dll");
        let deny_later = |p: &Path| {
            if p == later {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                fs::metadata(p)
            }
        };
        let fp = installed_by(&d, version, &deny_later)["fp-drivecam"].clone();
        assert!(
            !fp.found && fp.folder == "bin\\mods" && !fp.error.is_empty(),
            "{fp:?}"
        );
        // Not found (a link to nothing) stays no file: the next folder decides, as the loader does.
        let gone = |p: &Path| {
            if p == later {
                Err(io::Error::from(io::ErrorKind::NotFound))
            } else {
                fs::metadata(p)
            }
        };
        assert_eq!(
            installed_by(&d, version, &gone)["fp-drivecam"],
            Installed::default()
        );
        // A folder of that name is no file either.
        fs::remove_file(&later).unwrap();
        fs::create_dir_all(&later).unwrap();
        assert_eq!(
            installed_with(&d, version)["fp-drivecam"],
            Installed::default()
        );
    }

    /// The per-user folder still at its old name (`jaxe\mods`): the card names the folder read, not `vicity\mods`.
    #[test]
    fn a_copy_in_the_old_user_folder_names_that_folder() {
        let t = TempDir::new("discover-old-user").unwrap();
        let user = t.join("local").join("jaxe").join("mods");
        let d = Dirs {
            root: t.join("install"),
            user: Some(user.clone()),
        };
        fs::create_dir_all(user.join(mods::DISABLED)).unwrap();
        fs::write(user.join("fp_drivecam.dll"), b"x").unwrap();
        let read = || {
            installed_with(&d, |p| {
                (p.display().to_string(), String::new(), String::new())
            })
        };
        let fp = read()["fp-drivecam"].clone();
        assert!(fp.found && fp.enabled, "{fp:?}");
        assert_eq!(fp.folder, "%LOCALAPPDATA%\\jaxe\\mods");
        assert!(!t.join("local").join("vicity").exists());
        fs::rename(
            user.join("fp_drivecam.dll"),
            user.join(mods::DISABLED).join("fp_drivecam.dll"),
        )
        .unwrap();
        let fp = read()["fp-drivecam"].clone();
        assert!(fp.found && !fp.enabled, "{fp:?}");
        assert_eq!(fp.folder, "%LOCALAPPDATA%\\jaxe\\mods\\disabled");
    }

    #[test]
    fn the_copy_the_loader_loads_wins_over_a_turned_off_one() {
        let t = TempDir::new("discover-mask").unwrap();
        let root = t.join("install");
        let d = Dirs {
            root: root.clone(),
            user: Some(t.join("local").join("vicity").join("mods")),
        };
        let put = |p: PathBuf| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"x").unwrap();
        };
        // An old copy turned off in mods\disabled, the one in use in bin\mods.
        put(root.join("mods").join("disabled").join("fp_drivecam.dll"));
        put(root.join("bin").join("mods").join("fp_drivecam.dll"));
        let got = installed_with(&d, |p| {
            (p.display().to_string(), String::new(), String::new())
        });
        let fp = &got["fp-drivecam"];
        assert!(fp.found && fp.enabled, "{fp:?}");
        assert_eq!(fp.folder, "bin\\mods");
        assert!(fp.version.contains("bin"), "{}", fp.version);
    }
}
