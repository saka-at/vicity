//! The saves offered for download (the Benchmark's and Tune's choice): never in the release zip,
//! but on one release of the project's repository kept for saves alone ([`TAG`]): a manifest ([`MANIFEST`],
//! [`SCHEMA`]) and the save zips beside it. A save is downloaded into the install's `saves\presets` (where the
//! Benchmark and Tune read them) and kept only if its size and SHA-256 are the manifest's.
//!
//! Trust: the manifest is trusted because it is served by the project's repository over HTTPS (GitHub's hosts
//! only, each redirect checked: [`crate::update::allowed`]), the same trust the updater gives a release's
//! checksums. A zip is trusted only through the manifest's SHA-256.
//!
//! `VICITY_SAVES_DIR` (a folder holding a manifest and its zips) takes the release's place: for tests, and for
//! the owner to try a catalogue before publishing it (`tools\saves\README.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fetch::R;
use crate::i18n::tr;

/// The release of the project's repository that holds the saves (and nothing else; a prerelease, so it is never
/// taken for the newest ViCity).
pub const TAG: &str = "saves-1";
/// The manifest's file on that release.
pub const MANIFEST: &str = "saves.json";
/// The manifest's schema name and version.
pub const SCHEMA: &str = "vicity-saves/1";
/// A folder to read the catalogue from instead of the release.
pub const DIR_ENV: &str = "VICITY_SAVES_DIR";
const MAX_MANIFEST: u64 = 1 << 20;
/// The largest save taken (a story save is a few MB).
pub const MAX_SAVE: u64 = 1 << 30;

/// One save of the catalogue.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    /// What it is called by: the scenarios' `save` line, `--save`, the report's `save_id`.
    pub id: String,
    /// The zip's name on the release and in `saves\presets`: always `<id>.zip`, so that the Benchmark
    /// and Tune (`--save <id>`) find the save by its id.
    pub file: String,
    pub size: u64,
    /// Lower or upper case hex.
    pub sha256: String,
    /// The name shown, by language code (`en`, `de`, `zh-Hans`, ...; `en` when the player's is missing).
    #[serde(default)]
    pub name: BTreeMap<String, String>,
    /// A line about it, by language code.
    #[serde(default)]
    pub description: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Manifest {
    schema: String,
    #[serde(default)]
    benchmark: Option<String>,
    #[serde(default)]
    saves: Vec<Entry>,
}

/// The catalogue, checked.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Catalogue {
    /// The id of the Benchmark's save, when the manifest names one.
    pub benchmark: Option<String>,
    pub saves: Vec<Entry>,
}

impl Catalogue {
    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.saves.iter().find(|e| e.id == id)
    }
}

/// What asking for the catalogue gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Fetched {
    Ready(Catalogue),
    /// No such release or no manifest on it (nothing published yet).
    Missing,
    /// Offline, or an answer that could not be read: why.
    Failed(String),
}

fn valid_id(id: &str) -> bool {
    // Not a name Windows keeps for a device (`nul.part` would be written to nowhere).
    let device = matches!(id, "con" | "prn" | "aux" | "nul")
        || ((id.starts_with("com") || id.starts_with("lpt"))
            && id.len() == 4
            && id.as_bytes()[3].is_ascii_digit());
    (1..=64).contains(&id.len())
        && !device
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A plain zip name: no folder, no `..`, nothing Windows treats specially.
fn valid_file(f: &str) -> bool {
    let lower = f.to_ascii_lowercase();
    (5..=100).contains(&f.len())
        && lower.ends_with(".zip")
        && !f.starts_with('.')
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !f.contains("..")
}

fn valid_sha(h: &str) -> bool {
    h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())
}

/// Reads a manifest. Any entry that is not well formed refuses the whole manifest (a mistake when publishing is
/// shown, not half used).
pub fn parse(text: &str) -> R<Catalogue> {
    let m: Manifest =
        serde_json::from_str(text).map_err(|e| tr!("savecat.unreadable", error = e))?;
    if m.schema != SCHEMA {
        return Err(tr!("savecat.schema", schema = m.schema, want = SCHEMA));
    }
    let mut ids = BTreeSet::new();
    let mut files = BTreeSet::new();
    for e in &m.saves {
        let ok = valid_id(&e.id)
            && valid_file(&e.file)
            && e.file.eq_ignore_ascii_case(&format!("{}.zip", e.id))
            && valid_sha(&e.sha256)
            && (1..=MAX_SAVE).contains(&e.size)
            && ids.insert(e.id.clone())
            && files.insert(e.file.to_ascii_lowercase());
        if !ok {
            return Err(tr!("savecat.bad_entry", id = e.id));
        }
    }
    if let Some(b) = &m.benchmark
        && !ids.contains(b)
    {
        return Err(tr!("savecat.bad_entry", id = b));
    }
    Ok(Catalogue {
        benchmark: m.benchmark,
        saves: m.saves,
    })
}

/// Where the catalogue comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The project's release [`TAG`].
    Release,
    /// A folder with a manifest and its zips (`VICITY_SAVES_DIR`).
    Folder(PathBuf),
}

pub fn source() -> Source {
    match std::env::var_os(DIR_ENV) {
        Some(d) if !d.is_empty() => Source::Folder(PathBuf::from(d)),
        _ => Source::Release,
    }
}

fn release_url(file: &str) -> String {
    format!(
        "https://github.com/{}/releases/download/{TAG}/{file}",
        crate::update::REPO
    )
}

/// The catalogue from `from`.
pub fn fetch_from(from: &Source) -> Fetched {
    let text = match from {
        Source::Folder(d) => match fs::read(d.join(MANIFEST)) {
            Ok(b) if b.len() as u64 <= MAX_MANIFEST => String::from_utf8_lossy(&b).into_owned(),
            Ok(_) => return Fetched::Failed(tr!("savecat.too_large")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Fetched::Missing,
            Err(e) => return Fetched::Failed(format!("{}: {e}", d.join(MANIFEST).display())),
        },
        Source::Release => {
            let mut resp = match crate::update::get_or_status(
                &release_url(MANIFEST),
                "application/octet-stream",
            ) {
                Ok(r) => r,
                Err((404, _)) => return Fetched::Missing,
                Err((_, e)) => return Fetched::Failed(e),
            };
            match resp
                .body_mut()
                .with_config()
                .limit(MAX_MANIFEST)
                .read_to_string()
            {
                Ok(t) => t,
                Err(e) => return Fetched::Failed(tr!("savecat.unreadable", error = e)),
            }
        }
    };
    match parse(&text) {
        Ok(c) if c.saves.is_empty() => Fetched::Missing,
        Ok(c) => Fetched::Ready(c),
        Err(e) => Fetched::Failed(e),
    }
}

pub fn fetch() -> Fetched {
    fetch_from(&source())
}

/// Where downloaded saves go: `saves\presets`, where the Benchmark and Tune look.
pub fn presets_dir(root: &Path) -> PathBuf {
    root.join("saves").join("presets")
}

pub fn path_of(root: &Path, e: &Entry) -> PathBuf {
    presets_dir(root).join(&e.file)
}

/// Whether the save is in `saves\presets` as the catalogue has it (size and SHA-256).
pub fn downloaded(root: &Path, e: &Entry) -> bool {
    let p = path_of(root, e);
    fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() == e.size)
        && crate::fetch::sha256(&p).eq_ignore_ascii_case(&e.sha256)
}

/// Downloads a save into `saves\presets` from `from`: written beside it as `.part` and put in place only when its
/// size and SHA-256 are the manifest's (a different, short or long file is deleted and is an error). `step` hears
/// the bytes so far.
pub fn download_from(from: &Source, root: &Path, e: &Entry, step: &dyn Fn(u64)) -> R<()> {
    let dir = presets_dir(root);
    fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let to = path_of(root, e);
    step(0);
    match from {
        Source::Folder(d) => {
            let src = d.join(&e.file);
            let mut f = fs::File::open(&src).map_err(|err| format!("{}: {err}", src.display()))?;
            crate::update::save_checked(&mut f, &to, e.size, &e.sha256, step)?;
        }
        Source::Release => {
            let url = release_url(&e.file);
            let mut resp = crate::update::get_or_status(&url, "application/octet-stream")
                .map_err(|(_, err)| err)?;
            let mut body = resp.body_mut().with_config().limit(MAX_SAVE).reader();
            crate::update::save_checked(&mut body as &mut dyn Read, &to, e.size, &e.sha256, step)?;
        }
    }
    step(e.size);
    Ok(())
}

pub fn download(root: &Path, e: &Entry, step: &dyn Fn(u64)) -> R<()> {
    download_from(&source(), root, e, step)
}

/// Takes a downloaded save out of `saves\presets` (only the catalogue's file of that name).
pub fn remove(root: &Path, e: &Entry) -> R<()> {
    let p = path_of(root, e);
    match fs::remove_file(&p) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{}: {err}", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha_hex(b: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    }

    fn manifest(entries: &[(&str, &str, &[u8])], benchmark: Option<&str>) -> String {
        let saves: Vec<serde_json::Value> = entries
            .iter()
            .map(|(id, file, body)| {
                serde_json::json!({
                    "id": id, "file": file, "size": body.len(), "sha256": sha_hex(body),
                    "name": { "en": format!("Save {id}"), "de": format!("Spielstand {id}") },
                    "description": { "en": "A save." },
                })
            })
            .collect();
        serde_json::json!({ "schema": SCHEMA, "benchmark": benchmark, "saves": saves }).to_string()
    }

    fn tmp(name: &str) -> crate::fetch::TempDir {
        crate::fetch::TempDir::new(name).unwrap()
    }

    #[test]
    fn a_manifest_is_read_and_checked() {
        let c = parse(&manifest(
            &[(
                "chapter-3-car-service",
                "chapter-3-car-service.zip",
                b"zip one",
            )],
            Some("chapter-3-car-service"),
        ))
        .unwrap();
        assert_eq!(c.benchmark.as_deref(), Some("chapter-3-car-service"));
        let e = c.get("chapter-3-car-service").unwrap();
        assert_eq!(e.size, 7);
        assert_eq!(e.name["de"], "Spielstand chapter-3-car-service");
        // Another schema, a bad name, a path in the file name, two of one id, a Benchmark save not listed.
        assert!(parse(&manifest(&[], None).replace(SCHEMA, "vicity-saves/2")).is_err());
        assert!(parse(&manifest(&[("Progress 70", "p.zip", b"x")], None)).is_err());
        assert!(parse(&manifest(&[("p", "..\\p.zip", b"x")], None)).is_err());
        assert!(parse(&manifest(&[("p", "sub/p.zip", b"x")], None)).is_err());
        assert!(parse(&manifest(&[("p", "p.exe", b"x")], None)).is_err());
        assert!(
            parse(&manifest(
                &[("p", "p.zip", b"x"), ("p", "p.zip", b"y")],
                None
            ))
            .is_err()
        );
        assert!(parse(&manifest(&[("p", "q.zip", b"x")], None)).is_err());
        for device in ["nul", "con", "com1", "lpt9"] {
            let file = format!("{device}.zip");
            assert!(parse(&manifest(&[(device, &file, b"x")], None)).is_err());
        }
        assert!(parse(&manifest(&[("com10", "com10.zip", b"x")], None)).is_ok());
        assert!(parse(&manifest(&[("p", "p.zip", b"x")], Some("q"))).is_err());
        assert!(parse("not json").is_err());
        let bad_sha = manifest(&[("p", "p.zip", b"x")], None).replace(&sha_hex(b"x"), "abc");
        assert!(parse(&bad_sha).is_err());
    }

    #[test]
    fn a_folder_catalogue_missing_empty_or_there() {
        let t = tmp("savecat-src");
        let src = Source::Folder(t.join("cat"));
        assert_eq!(fetch_from(&src), Fetched::Missing);
        fs::create_dir_all(t.join("cat")).unwrap();
        fs::write(t.join("cat").join(MANIFEST), manifest(&[], None)).unwrap();
        assert_eq!(fetch_from(&src), Fetched::Missing);
        fs::write(t.join("cat").join(MANIFEST), "{").unwrap();
        assert!(matches!(fetch_from(&src), Fetched::Failed(_)));
        fs::write(
            t.join("cat").join(MANIFEST),
            manifest(&[("a", "a.zip", b"the zip")], Some("a")),
        )
        .unwrap();
        assert!(matches!(fetch_from(&src), Fetched::Ready(c) if c.saves.len() == 1));
    }

    #[test]
    fn a_save_is_kept_only_with_the_manifests_hash() {
        let t = tmp("savecat-dl");
        let cat = t.join("cat");
        let root = t.join("install");
        fs::create_dir_all(&cat).unwrap();
        fs::write(cat.join("a.zip"), b"the zip").unwrap();
        let src = Source::Folder(cat.clone());
        let good = parse(&manifest(&[("a", "a.zip", b"the zip")], None))
            .unwrap()
            .saves[0]
            .clone();
        let heard = std::cell::Cell::new(0u64);
        download_from(&src, &root, &good, &|n| heard.set(n)).unwrap();
        assert_eq!(heard.get(), 7);
        assert!(downloaded(&root, &good));
        assert_eq!(fs::read(path_of(&root, &good)).unwrap(), b"the zip");
        // Another file under the name: refused, nothing left behind (no zip, no .part).
        remove(&root, &good).unwrap();
        assert!(!downloaded(&root, &good));
        fs::write(cat.join("a.zip"), b"not the zip").unwrap();
        assert!(download_from(&src, &root, &good, &|_| {}).is_err());
        let mut same_size = good.clone();
        same_size.size = 11;
        assert!(download_from(&src, &root, &same_size, &|_| {}).is_err());
        let left: Vec<_> = fs::read_dir(presets_dir(&root))
            .unwrap()
            .flatten()
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // Gone from the source: an error, nothing left behind.
        fs::remove_file(cat.join("a.zip")).unwrap();
        assert!(download_from(&src, &root, &good, &|_| {}).is_err());
        assert!(fs::read_dir(presets_dir(&root)).unwrap().next().is_none());
        // Removing what is not there is fine.
        remove(&root, &good).unwrap();
    }

    #[test]
    fn a_download_cut_short_leaves_nothing() {
        struct Breaks(usize);
        impl Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(std::io::Error::other("connection reset"));
                }
                self.0 -= 1;
                buf[0] = b'x';
                Ok(1)
            }
        }
        let t = tmp("savecat-cut");
        let to = t.join("a.zip");
        let r = crate::update::save_checked(&mut Breaks(3), &to, 10, &"0".repeat(64), &|_| {});
        assert!(r.is_err());
        assert!(!to.exists());
        assert!(!to.with_extension("part").exists());
    }
}
