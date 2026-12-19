//! Updates of the install from the project's releases ([`REPO`] on GitHub, the
//! one release source): the newest release and its notes ([`check`]); on the
//! user's click its package, checked against the SHA-256 published with the
//! release before anything is unpacked, put in place over the install with
//! every file it replaces kept aside ([`install`]); the previous version back
//! when the user asks ([`rollback`]).
//!
//! Ported from a GPL-3.0-or-later project (its launcher's self-update with a
//! SHA-256 check), re-implemented for this install's layout.
//!
//! - Nothing is downloaded without a click, and nothing is installed without
//!   a matching checksum: the release's `SHA256SUMS.txt` names the package's
//!   SHA-256 (and GitHub's own digest of the file, when it gives one, must
//!   agree). The size must be the one the release lists, too.
//! - HTTPS only, to GitHub's hosts only, redirects included (each is checked
//!   before it is followed). The request says `vicity-launcher` and nothing
//!   about the PC or its user.
//! - Kept: `vicity.ini`, `data` (saves), `mods`, `cache`, `logs` and the
//!   ultrawide mod (as `vicity.ps1`'s Install-Update keeps them), and every file
//!   the package does not have.
//! - Every file the package replaces is moved to `.vicity-update\previous`
//!   first; a journal lists them and the files it adds. The new launcher says
//!   it started (`mark_started`). Until the owned engine reports frames
//!   (`readiness`), the previous version stays and Tools can go back to
//!   it. An install cut short (the PC went off) is undone at the next start.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fetch::R;
use crate::i18n::tr;

mod readiness;
pub use readiness::Trial;

/// Where releases are published: the project's repository on GitHub.
pub const REPO: &str = "saka-at/vicity";
/// The package of a release: `vicity-v<version>.zip` (the name `vicity.ps1`'s
/// Check Updates looks for, too).
const PACKAGE_PREFIX: &str = "vicity-v";
const PACKAGE_SUFFIX: &str = ".zip";
/// The checksums published with a release: `<sha256>  <file>` lines.
const SUMS: &str = "SHA256SUMS.txt";
/// Hosts the release's API answer, its pages and its files come from.
const HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_PACKAGE: u64 = 4 << 30;
const MAX_UNPACKED: u64 = 16 << 30;
const MAX_ENTRIES: usize = 200_000;
const MAX_SUMS: u64 = 64 << 10;
/// Top-level names kept when the install has them: the player's settings (by either name: `jaxe.ini` is theirs
/// from before the rename to ViCity), saves, mods, caches and logs.
const KEEP: &[&str] = &[
    "vicity.ini",
    "jaxe.ini",
    "data",
    "mods",
    "cache",
    "logs",
    "ultrawide",
];
/// The updater's own folder in the install: download, unpacked package, previous files, journal.
pub const WORK: &str = ".vicity-update";
const JOURNAL: &str = "journal.json";
/// The launcher's file name in an install.
pub const LAUNCHER: &str = "vicity.exe";

fn latest_url() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/latest")
}

fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases")
}

// ---------- versions ----------

/// `2026.12.09.2` (a `v` before it allowed) as numbers: two to four of them at
/// the start (as `vicity.ps1`'s ConvertTo-Version), what follows them ignored.
pub fn parse_version(s: &str) -> Option<Vec<u64>> {
    let s = s.trim();
    let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let mut parts = Vec::new();
    for p in s.split('.') {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() || digits.len() > 9 {
            break;
        }
        parts.push(digits.parse().ok()?);
        if digits.len() != p.len() || parts.len() == 4 {
            break;
        }
    }
    (parts.len() >= 2).then_some(parts)
}

/// Whether `latest` is newer than `current`. An install whose version cannot be read takes any readable release
/// (as the classic launcher does); a release whose version cannot be read is never newer.
pub fn newer(current: &str, latest: &str) -> bool {
    let Some(l) = parse_version(latest) else {
        return false;
    };
    let Some(c) = parse_version(current) else {
        return true;
    };
    let n = l.len().max(c.len());
    let pad = |v: &[u64]| {
        (0..n)
            .map(|i| v.get(i).copied().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    pad(&l) > pad(&c)
}

/// The version in a package's name, `vicity-v<version>.zip`.
fn package_version(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with(PACKAGE_PREFIX) || !lower.ends_with(PACKAGE_SUFFIX) {
        return None;
    }
    let v = &name[PACKAGE_PREFIX.len()..name.len() - PACKAGE_SUFFIX.len()];
    parse_version(v).map(|_| v)
}

// ---------- the release ----------

/// The newest release as the API gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub name: String,
    pub notes: String,
    pub page: String,
    pub published: String,
    pub package: String,
    pub package_url: String,
    pub size: u64,
    pub sums_url: Option<String>,
    /// GitHub's own SHA-256 of the package, when it gives one.
    pub digest: Option<String>,
}

/// The release in the API's answer (`/releases/latest`).
pub fn release_from_json(v: &serde_json::Value) -> R<Release> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().trim().to_owned();
    let assets = v["assets"].as_array().cloned().unwrap_or_default();
    let asset = assets
        .iter()
        .find(|a| package_version(a["name"].as_str().unwrap_or_default()).is_some())
        .ok_or_else(|| tr!("update.no_package"))?;
    let package = asset["name"].as_str().unwrap_or_default().to_owned();
    let version = package_version(&package).unwrap_or_default().to_owned();
    let sums_url = assets
        .iter()
        .find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(SUMS))
        })
        .and_then(|a| a["browser_download_url"].as_str())
        .map(str::to_owned);
    let digest = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| is_sha256(h))
        .map(str::to_ascii_lowercase);
    let page = s("html_url");
    let page = if page.starts_with(&format!("https://github.com/{REPO}/")) {
        page
    } else {
        releases_page()
    };
    let name = s("name");
    Ok(Release {
        name: if name.is_empty() { s("tag_name") } else { name },
        notes: v["body"].as_str().unwrap_or_default().to_owned(),
        published: s("published_at").chars().take(10).collect(),
        package_url: asset["browser_download_url"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        size: asset["size"].as_u64().unwrap_or(0),
        version,
        package,
        page,
        sums_url,
        digest,
    })
}

fn is_sha256(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The SHA-256 the checksums file gives `file` (lower case): `<hash>  <name>` or `<hash> *<name>` lines, the name
/// maybe with a folder before it. None when it names the file with two different hashes, or not at all.
pub fn parse_sums(text: &str, file: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((hash, name)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim().trim_start_matches('*');
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if !is_sha256(hash) || !base.eq_ignore_ascii_case(file) {
            continue;
        }
        let hash = hash.to_ascii_lowercase();
        match &found {
            Some(h) if *h != hash => return None,
            _ => found = Some(hash),
        }
    }
    found
}

/// What the window shows about updates.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub current: String,
    pub latest: String,
    pub newer: bool,
    pub name: String,
    pub notes: String,
    pub page: String,
    pub published: String,
    pub size: u64,
    /// The release publishes a checksum file (without one it is not installed from here).
    pub checksum: bool,
}

pub fn info(current: &str, r: &Release) -> Info {
    Info {
        current: current.to_owned(),
        latest: r.version.clone(),
        newer: newer(current, &r.version),
        name: r.name.clone(),
        notes: r.notes.clone(),
        page: r.page.clone(),
        published: r.published.clone(),
        size: r.size,
        checksum: r.sums_url.is_some(),
    }
}

// ---------- HTTPS ----------

/// An address the updater may ask: HTTPS on the default port, one of [`HOSTS`], no user or password in it.
pub fn allowed(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(auth) = uri.authority() else {
        return false;
    };
    uri.scheme_str() == Some("https")
        && !auth.as_str().contains('@')
        && auth.port_u16().is_none_or(|p| p == 443)
        && HOSTS.iter().any(|h| auth.host().eq_ignore_ascii_case(h))
}

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        // Redirects are followed here, each address checked first.
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(120)))
        .user_agent("vicity-launcher")
        .build()
        .new_agent()
}

/// GET `url`, following up to five redirects to allowed addresses; the answer of a 200.
fn get(url: &str, accept: &str) -> R<ureq::http::Response<ureq::Body>> {
    get_or_status(url, accept).map_err(|(_, e)| e)
}

/// [`get`], with the status of an answer other than a 200 (0 where there was none) beside the error.
pub(crate) fn get_or_status(
    url: &str,
    accept: &str,
) -> Result<ureq::http::Response<ureq::Body>, (u16, String)> {
    let agent = agent();
    let mut url = url.to_owned();
    for _ in 0..6 {
        if !allowed(&url) {
            return Err((0, tr!("update.refused", url = url)));
        }
        let resp = agent
            .get(&url)
            .header("Accept", accept)
            .call()
            .map_err(|e| (0, format!("{url}: {e}")))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            let to = resp
                .headers()
                .get("location")
                .and_then(|l| l.to_str().ok())
                .ok_or_else(|| (0, tr!("update.redirect_no_address", url = url)))?;
            url = to.to_owned();
            continue;
        }
        if status != 200 {
            return Err((
                status,
                tr!("update.server_answered", url = url, status = status),
            ));
        }
        return Ok(resp);
    }
    Err((0, tr!("update.too_many_redirects", url = url)))
}

/// The newest release.
pub fn check() -> R<Release> {
    let mut resp =
        get_or_status(&latest_url(), "application/vnd.github+json").map_err(|(status, e)| {
            if status == 404 {
                tr!("update.no_release", page = releases_page())
            } else {
                e
            }
        })?;
    let text = resp
        .body_mut()
        .with_config()
        .limit(4 << 20)
        .read_to_string()
        .map_err(|e| tr!("update.unreadable", error = e))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| tr!("update.unreadable", error = e))?;
    release_from_json(&v)
}

/// The SHA-256 the release publishes for its package, checked against GitHub's digest when it gives one.
fn expected_sha(r: &Release) -> R<String> {
    let url = r
        .sums_url
        .as_deref()
        .ok_or_else(|| tr!("update.no_checksum"))?;
    let mut resp = get(url, "application/octet-stream")?;
    let text = resp
        .body_mut()
        .with_config()
        .limit(MAX_SUMS)
        .read_to_string()
        .map_err(|e| tr!("update.sums_unreadable", file = SUMS, error = e))?;
    let sha = parse_sums(&text, &r.package)
        .ok_or_else(|| tr!("update.sums_no_sha", file = SUMS, package = r.package))?;
    if let Some(d) = &r.digest
        && *d != sha
    {
        return Err(tr!(
            "update.sums_disagree",
            package = r.package,
            file = SUMS,
            sha = sha,
            digest = d
        ));
    }
    Ok(sha)
}

/// Copies `from` into `to` (created; a `.part` beside it until it is checked) and checks it is `len` bytes with
/// SHA-256 `sha`. A short, long or different file is deleted and is an error.
pub fn save_checked(
    from: &mut dyn Read,
    to: &Path,
    len: u64,
    sha: &str,
    step: &dyn Fn(u64),
) -> R<()> {
    let part = to.with_extension("part");
    let r = (|| -> R<()> {
        let mut f = fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        let mut last = 0u64;
        loop {
            let n = from
                .read(&mut buf)
                .map_err(|e| tr!("update.download_stopped", error = e))?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > len {
                return Err(tr!("update.download_larger", len = len));
            }
            h.update(&buf[..n]);
            f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            if got - last >= 4 << 20 {
                last = got;
                step(got);
            }
        }
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        if got != len {
            return Err(tr!("update.download_short", got = got, len = len));
        }
        let have: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if !have.eq_ignore_ascii_case(sha) {
            return Err(tr!("update.download_different", have = have, sha = sha));
        }
        fs::rename(&part, to).map_err(|e| e.to_string())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r
}

// ---------- the package ----------

/// A zip entry's path inside the package, or why it is refused: relative, no `..`, no drive, no stream (`:`), no
/// names Windows treats as devices or trims (a trailing dot or space).
pub fn entry_path(name: &str) -> R<PathBuf> {
    let bad = || Err(tr!("update.entry_not_allowed", name = format!("{name:?}")));
    let trimmed = name.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.starts_with(['/', '\\']) {
        return bad();
    }
    let mut out = PathBuf::new();
    for part in trimmed.split(['/', '\\']) {
        let stem = part
            .split('.')
            .next()
            .unwrap_or(part)
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.chars().count() == 4
            && stem
                .chars()
                .nth(3)
                .is_some_and(|c| c.is_ascii_digit() || "\u{b9}\u{b2}\u{b3}".contains(c)));
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || "<>:\"|?*".contains(c))
            || device
        {
            return bad();
        }
        out.push(part);
    }
    if out.components().all(|c| matches!(c, Component::Normal(_))) {
        Ok(out)
    } else {
        bad()
    }
}

/// Unpacks the package into the empty folder `to`. Any entry that is not allowed (see [`entry_path`]), a link, a
/// name twice, or more than 16 GB refuses the whole package.
pub fn unpack(zip: &Path, to: &Path) -> R<()> {
    let f = fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut a = zip::ZipArchive::new(f).map_err(|e| tr!("update.not_zip", error = e))?;
    if a.len() > MAX_ENTRIES {
        return Err(tr!("update.too_many_files"));
    }
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let mut total = 0u64;
    for i in 0..a.len() {
        let mut e = a
            .by_index(i)
            .map_err(|e| tr!("update.damaged", error = e))?;
        let rel = entry_path(e.name())?;
        if e.enclosed_name().is_none() || e.is_symlink() {
            return Err(tr!(
                "update.entry_not_allowed",
                name = format!("{:?}", e.name())
            ));
        }
        let dest = to.join(&rel);
        if e.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(p) = dest.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|err| format!("{}: {err}", rel.display()))?;
        let left = MAX_UNPACKED - total;
        let n = io::copy(&mut (&mut e).take(left + 1), &mut out)
            .map_err(|err| tr!("update.damaged_file", file = rel.display(), error = err))?;
        total += n;
        if total > MAX_UNPACKED {
            return Err(tr!("update.too_big"));
        }
    }
    Ok(())
}

/// The unpacked package's own folder: the one with `vicity.ps1` (or `jaxe.ps1`, a package from before the rename
/// to ViCity: `names::is_install`), at its top or one folder down.
fn package_root(dir: &Path) -> R<PathBuf> {
    if crate::names::is_install(dir) {
        return Ok(dir.to_path_buf());
    }
    let subs: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|d| crate::names::is_install(d))
        .collect();
    match subs.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(tr!("update.not_release")),
    }
}

// ---------- putting it in place ----------

/// What an install changes, written before it changes anything (so it can be undone after a cut).
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Journal {
    /// `installing`, `waiting` (launcher handoff), `started`, `committed` or `rolling-back`.
    pub state: String,
    /// Older journals have no trusted build digest. Keep Go Back for those.
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    engine_sha: String,
    #[serde(default)]
    attempt: u64,
    /// A second update before readiness must preserve the older undo plan too.
    #[serde(default)]
    prior: Option<Box<Journal>>,
    /// Backup slot and pending cleanup survive an interrupted handoff.
    #[serde(default)]
    numbered: bool,
    #[serde(default)]
    backup_generation: Option<u64>,
    #[serde(default)]
    obsolete: Vec<Option<u64>>,
    /// Legacy launcher start count, retained for journal compatibility.
    #[serde(default)]
    pub starts: u32,
    pub from: String,
    pub to: String,
    /// Files the package replaced: the old ones are in `.vicity-update\previous`.
    pub replaced: Vec<String>,
    /// Files the package added.
    pub added: Vec<String>,
    /// Folders the package made, outermost first.
    pub dirs: Vec<String>,
    /// Old program files the package's put out of service (`names::OLD_PROGRAM`, from before the rename to
    /// ViCity): moved into `.vicity-update\previous` like the replaced ones.
    #[serde(default)]
    pub retired: Vec<String>,
}

impl Journal {
    fn proven_version(&self) -> &str {
        self.prior.as_deref().unwrap_or(self).from.as_str()
    }

    fn previous(&self, root: &Path) -> PathBuf {
        if !self.numbered && self.prior.is_none() {
            work(root).join("previous")
        } else {
            work(root).join(format!(
                "previous-{}",
                self.backup_generation.unwrap_or(self.generation)
            ))
        }
    }
}

fn engine(root: &Path) -> PathBuf {
    root.join("bin").join(crate::names::ENGINE_EXE)
}

fn work(root: &Path) -> PathBuf {
    root.join(WORK)
}

// A sharing violation is not evidence that the undo plan is malformed.
fn load_journal(root: &Path) -> io::Result<Option<Journal>> {
    let path = work(root).join(JOURNAL);
    for attempt in 0.. {
        match fs::read(&path) {
            Ok(bytes) => {
                return serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(io::Error::other);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if attempt < 5 && matches!(e.raw_os_error(), Some(32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub fn read_journal(root: &Path) -> Option<Journal> {
    load_journal(root).ok().flatten()
}

fn write_journal(root: &Path, j: &Journal) -> R<()> {
    let path = work(root).join(JOURNAL);
    let tmp = path.with_extension("tmp");
    let text = serde_json::to_string_pretty(j).map_err(|e| e.to_string())?;
    (|| -> io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &path)
    })()
    .map_err(|e| tr!("update.journal_not_written", error = e))
}

fn kept(first: &str, root: &Path) -> bool {
    first.eq_ignore_ascii_case(WORK)
        || (KEEP.iter().any(|k| k.eq_ignore_ascii_case(first)) && root.join(first).exists())
}

/// What putting `pkg` over `root` changes. A file where the install has a folder (or the other way round) refuses
/// the package.
pub fn plan(pkg: &Path, root: &Path, from: &str, to: &str) -> R<Journal> {
    let mut j = Journal {
        state: "installing".into(),
        from: from.into(),
        to: to.into(),
        ..Default::default()
    };
    fn walk(dir: &Path, rel: &Path, root: &Path, j: &mut Journal) -> R<()> {
        let mut items: Vec<_> = fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        items.sort_by_key(|e| e.file_name());
        for e in items {
            let name = e.file_name();
            let r = rel.join(&name);
            let key = r.to_string_lossy().into_owned();
            if rel.as_os_str().is_empty() {
                // A short (8.3) name could stand for a kept folder (DATA~1): refused.
                if key.contains('~') {
                    return Err(tr!("update.name_not_allowed", name = key));
                }
                if kept(&key, root) {
                    continue;
                }
            }
            let ft = e.file_type().map_err(|e| e.to_string())?;
            let target = root.join(&r);
            let meta = fs::symlink_metadata(&target).ok();
            if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
                return Err(tr!("update.link_in_install", path = key));
            }
            if ft.is_dir() {
                match &meta {
                    Some(m) if !m.is_dir() => {
                        return Err(tr!("update.folder_over_file", path = key));
                    }
                    Some(_) => {}
                    None => j.dirs.push(key),
                }
                walk(&e.path(), &r, root, j)?;
            } else if ft.is_file() {
                match &meta {
                    Some(m) if m.is_dir() => {
                        return Err(tr!("update.file_over_folder", path = key));
                    }
                    Some(_) => j.replaced.push(key),
                    None => j.added.push(key),
                }
            }
        }
        Ok(())
    }
    walk(pkg, Path::new(""), root, &mut j)?;
    if j.replaced.is_empty() && j.added.is_empty() {
        return Err(tr!("update.nothing"));
    }
    j.retired = retired(pkg, root);
    Ok(j)
}

/// The old program files (`names::OLD_PROGRAM`) the install has whose successor it has, or the package brings,
/// and the package does not bring itself. `jaxe.ico` stays while a desktop shortcut of this install shows it
/// (`names::shortcut`).
fn retired(pkg: &Path, root: &Path) -> Vec<String> {
    let shortcut = crate::names::shortcut::starts_old_script(&crate::reports::desktop(), root);
    crate::names::OLD_PROGRAM
        .iter()
        .filter(|(old, new)| {
            fs::symlink_metadata(root.join(old)).is_ok_and(|m| m.is_file())
                && fs::symlink_metadata(pkg.join(old)).is_err()
                && (pkg.join(new).is_file() || root.join(new).is_file())
                && !(*old == crate::names::OLD_ICON && shortcut)
        })
        .map(|(old, _)| old.replace('\\', std::path::MAIN_SEPARATOR_STR))
        .collect()
}

/// Moves `from` to `to` (its folder made); a copy where a move cannot be done.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    // Staging and backup are on the install volume. A partial copy would
    // look like a completed move to recovery.
    fs::rename(from, to)
}

/// Out of the way: deleted, or (a program that still runs) moved into `.vicity-update\rejected`.
fn discard(root: &Path, rel: &str) -> io::Result<()> {
    let p = root.join(rel);
    if !p.try_exists()? || fs::remove_file(&p).is_ok() {
        return Ok(());
    }
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let to = work(root).join("rejected").join(n.to_string()).join(rel);
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    fs::rename(&p, &to)
}

/// Puts the package's files in place as `j` plans: each replaced file moved aside first. Undone when anything
/// fails. The journal ends `waiting`.
pub fn apply(root: &Path, pkg: &Path, j: &mut Journal) -> R<()> {
    fs::create_dir_all(work(root)).map_err(|e| e.to_string())?;
    recover_metadata(root)?;
    j.prior = match read_journal(root) {
        Some(old) if old.state == "started" => Some(Box::new(old)),
        None if !work(root).join(JOURNAL).try_exists().unwrap_or(true) => None,
        _ => return Err(tr!("update.finishing")),
    };
    j.generation = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos() as u64;
    j.numbered = j.prior.is_some();
    j.attempt = 0;
    j.engine_sha = crate::fetch::sha256(&engine(pkg));
    if engine(pkg).is_file() && !is_sha256(&j.engine_sha) {
        return Err(tr!("update.not_release"));
    }
    let prev = j.previous(root);
    if prev.try_exists().unwrap_or(true) {
        return Err(tr!("update.finishing"));
    }
    j.state = "installing".into();
    write_journal(root, j)?;
    let r = (|| -> R<()> {
        for d in &j.dirs {
            fs::create_dir_all(root.join(d)).map_err(|e| format!("{d}: {e}"))?;
        }
        for rel in &j.replaced {
            move_file(&root.join(rel), &prev.join(rel))
                .map_err(|e| tr!("update.not_replaced", file = rel, error = e))?;
            move_file(&pkg.join(rel), &root.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
        }
        for rel in &j.added {
            move_file(&pkg.join(rel), &root.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
        }
        for rel in &j.retired {
            move_file(&root.join(rel), &prev.join(rel))
                .map_err(|e| tr!("update.not_replaced", file = rel, error = e))?;
        }
        Ok(())
    })();
    if let Err(e) = r {
        return Err(match rollback(root) {
            Ok(()) => tr!("update.undone", error = e),
            Err(r) => tr!("update.undo_failed", error = e, reason = r),
        });
    }
    j.state = "waiting".into();
    if let Err(e) = write_journal(root, j) {
        return Err(match rollback(root) {
            Ok(()) => tr!("update.undone", error = e),
            Err(r) => tr!("update.undo_failed", error = e, reason = r),
        });
    }
    Ok(())
}

/// Whether `rel` lies in a folder or file the player keeps (`vicity.ini`, `data`, ...).
fn players(rel: &str) -> bool {
    let first = rel.split(['/', '\\']).next().unwrap_or(rel);
    KEEP.iter().any(|k| k.eq_ignore_ascii_case(first))
}

/// Player request only. An unfinished install is handled separately by tidy.
pub fn go_back(root: &Path, _lock: &Lock) -> R<()> {
    match read_journal(root).map(|j| j.state) {
        Some(s) if matches!(s.as_str(), "waiting" | "started" | "rolling-back") => rollback(root),
        Some(_) => Err(tr!("main.update.in_place")),
        None => Err(tr!("main.update.no_previous")),
    }
}

/// Puts the previous version back from the journal: the added files go, the replaced ones come back. Safe to run
/// again after a cut (a file not moved yet is where it was). The journal and the previous files go when all came
/// back; otherwise they stay, marked `rolling-back`, for another try (at the next start, or Go back). The caller
/// holds the [`Lock`].
fn rollback(root: &Path) -> R<()> {
    let Some(mut j) = read_journal(root) else {
        return Err(tr!("update.no_previous"));
    };
    if j.state == "committed" {
        return Err(tr!("update.no_previous"));
    }
    // From here the previous files are what counts: nothing may drop them until they are back.
    // A player can request Go Back before the handoff merged both plans.
    // Persist that intent across a cut between the two undo operations.
    if j.state == "waiting"
        && let Some(base) = &mut j.prior
    {
        base.state = "rolling-back".into();
    }
    if j.state != "rolling-back" {
        j.state = "rolling-back".into();
        write_journal(root, &j)?;
    }
    let prev = j.previous(root);
    let mut failed = Vec::new();
    for rel in &j.added {
        // A file the package brought into the player's folders (a first vicity.ini, data) is theirs now.
        if players(rel) {
            continue;
        }
        if let Err(e) = discard(root, rel) {
            failed.push(format!("{rel}: {e}"));
        }
    }
    for rel in &j.replaced {
        let old = prev.join(rel);
        match old.try_exists() {
            Ok(false) if root.join(rel).is_file() => continue,
            Ok(true) => {}
            _ => {
                failed.push(rel.clone());
                continue;
            }
        }
        // Replace atomically where possible. Windows may require moving a
        // still-running launcher aside first. The backup survives both steps.
        let r = move_file(&old, &root.join(rel)).or_else(|e| {
            if !rel.eq_ignore_ascii_case(LAUNCHER) {
                return Err(e);
            }
            discard(root, rel).and_then(|()| move_file(&old, &root.join(rel)))
        });
        if let Err(e) = r {
            failed.push(format!("{rel}: {e}"));
        }
    }
    for rel in &j.retired {
        let old = prev.join(rel);
        match (old.try_exists(), root.join(rel).try_exists()) {
            (Ok(false), Ok(true)) => {}
            (Ok(true), Ok(false)) => {
                if let Err(e) = move_file(&old, &root.join(rel)) {
                    failed.push(format!("{rel}: {e}"));
                }
            }
            // Never drop a retired engine if its name was taken meanwhile.
            _ => failed.push(rel.clone()),
        }
    }
    for d in j.dirs.iter().rev() {
        let _ = fs::remove_dir(root.join(d));
    }
    if !failed.is_empty() {
        return Err(tr!("update.not_put_back", files = failed.join("; ")));
    }
    // A locked, superseded generation cannot undo a completed restore.
    let _ = clean_obsolete(root, &j);
    remove_previous(&prev)?;
    if let Some(prior) = j.prior {
        write_journal(root, &prior)?;
        if prior.state == "rolling-back" {
            return rollback(root);
        }
        Ok(())
    } else {
        fs::remove_file(work(root).join(JOURNAL)).map_err(|e| e.to_string())
    }
}

/// A malformed plan is never replayed. Keep the unnumbered backup with
/// the evidence; numbered backups already have unique names. Move the
/// journal last so an interrupted quarantine is retried.
fn quarantine(root: &Path) -> R<()> {
    let w = work(root);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let dir = w.join(format!("quarantine-{stamp}"));
    fs::create_dir(&dir).map_err(|e| e.to_string())?;
    if w.join("previous").try_exists().map_err(|e| e.to_string())? {
        move_file(&w.join("previous"), &dir.join("previous")).map_err(|e| e.to_string())?;
    }
    move_file(&w.join(JOURNAL), &dir.join(JOURNAL)).map_err(|e| e.to_string())
}

fn clean_obsolete(root: &Path, j: &Journal) -> R<()> {
    for slot in &j.obsolete {
        let name = slot.map_or_else(|| "previous".to_string(), |id| format!("previous-{id}"));
        let path = work(root).join(name);
        if path != j.previous(root) {
            remove_previous(&path)?;
        }
    }
    Ok(())
}

fn recover_metadata(root: &Path) -> R<()> {
    let journal = match load_journal(root) {
        Ok(j) => j,
        Err(e)
            if e.get_ref()
                .is_some_and(|cause| cause.is::<serde_json::Error>()) =>
        {
            return quarantine(root);
        }
        Err(e) => return Err(e.to_string()),
    };
    match journal {
        Some(j) if j.state == "committed" => clean_committed(root, &j),
        Some(j) if j.state == "started" => clean_obsolete(root, &j),
        Some(j) if matches!(j.state.as_str(), "installing" | "waiting" | "rolling-back") => Ok(()),
        None => Ok(()),
        _ => quarantine(root),
    }
}

fn copy_original(source: &Path, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut original = fs::File::open(source)?;
    let permissions = original.metadata()?.permissions();
    // A cut after setting the attribute may leave a read-only partial backup.
    #[cfg(windows)]
    if let Ok(meta) = dest.symlink_metadata()
        && meta.is_file()
        && meta.permissions().readonly()
    {
        let mut writable = meta.permissions();
        // Windows only. This clears a DOS attribute, never Unix mode bits.
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        fs::set_permissions(dest, writable)?;
    }
    let mut copy = fs::File::create(dest)?;
    io::copy(&mut original, &mut copy)?;
    // Keep the writable handle through the flush, even for read-only originals.
    copy.set_permissions(permissions)?;
    copy.sync_all()
}

/// Compose two undo plans. The earliest change to each path determines
/// its original contents. Keep the older backup intact and copy only files
/// first touched by this update. Until the journal switches atomically the
/// temporary backup can still undo just the interrupted installation.
fn retain_proven(root: &Path, mut current: Journal) -> R<Journal> {
    let temporary = current.previous(root);
    let Some(mut base) = current.prior.take() else {
        return Ok(current);
    };
    let proven = base.previous(root);
    let mut seen: std::collections::HashSet<_> = base
        .replaced
        .iter()
        .chain(&base.added)
        .chain(&base.retired)
        .map(|p| p.to_lowercase())
        .collect();
    for rel in current.replaced.iter().chain(&current.retired) {
        if seen.insert(rel.to_lowercase()) {
            copy_original(&temporary.join(rel), &proven.join(rel))
                .map_err(|e| tr!("update.backup_copy_failed", file = rel, error = e))?;
            base.replaced.push(rel.clone());
        }
    }
    for rel in current.added {
        if seen.insert(rel.to_lowercase()) {
            base.added.push(rel);
        } else if let Some(at) = base
            .retired
            .iter()
            .position(|old| old.eq_ignore_ascii_case(&rel))
        {
            base.replaced.push(base.retired.remove(at));
        }
    }
    base.dirs.extend(current.dirs);
    if base.numbered {
        base.backup_generation.get_or_insert(base.generation);
    }
    base.obsolete.push(Some(current.generation));
    base.generation = current.generation;
    base.engine_sha = current.engine_sha;
    base.to = current.to;
    base.attempt = 0;
    base.starts = 0;
    Ok(*base)
}

// Merge while the installer still owns both locks. A boot after a cut
// retries the same operation before acknowledging the launcher.
fn finish_handoff(root: &Path, j: Journal, started: bool) -> R<()> {
    let mut j = retain_proven(root, j)?;
    // The prior generation's acknowledgement does not cover this child.
    j.state = if started { "started" } else { "waiting" }.into();
    write_journal(root, &j)?;
    // The parent can still be running from the temporary backup. The
    // durable journal lists it for the next boot after the parent exits.
    let _ = clean_obsolete(root, &j);
    Ok(())
}

/// Launcher boot acknowledges the handoff only. The engine is still on trial.
pub fn mark_started(root: &Path) -> R<()> {
    if read_journal(root).is_none_or(|j| j.state != "waiting") {
        return Ok(());
    }
    let _journal =
        Lock::exclusive(root, "journal.lock").ok_or_else(|| tr!("main.update.other_window"))?;
    if let Some(j) = load_journal(root).map_err(|e| e.to_string())?
        && j.state == "waiting"
    {
        finish_handoff(root, j, true)?;
    }
    Ok(())
}

fn remove_previous(dir: &Path) -> R<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Only a durable commit permits deletion. Retry incomplete cleanup on boot.
fn clean_committed(root: &Path, j: &Journal) -> R<()> {
    if j.state != "committed" {
        return Err(tr!("update.finishing"));
    }
    if !is_sha256(&j.engine_sha)
        || crate::game::version(root) != j.to
        || crate::fetch::sha256(&engine(root)) != j.engine_sha
    {
        // The current image is no longer the one we certified. Preserve
        // remaining files for manual recovery without blocking an update.
        return quarantine(root);
    }
    clean_obsolete(root, j)?;
    let mut next = Some(j);
    while let Some(generation) = next {
        remove_previous(&generation.previous(root))?;
        next = generation.prior.as_deref();
    }
    fs::remove_file(work(root).join(JOURNAL)).map_err(|e| e.to_string())
}

/// At the launcher's start: an install cut short is undone, and what an update left behind goes (unless another
/// launcher is installing right now).
pub fn tidy(root: &Path) {
    let w = work(root);
    if !w.is_dir() {
        return;
    }
    let Some(_lock) = Lock::take(root) else {
        return;
    };
    if recover_metadata(root).is_err() {
        return;
    }
    // Resume an interrupted Go Back to finish the player's own request.
    // Undo an incomplete install, but never restore on a failed launch.
    if read_journal(root).is_some_and(|j| matches!(j.state.as_str(), "installing" | "rolling-back"))
    {
        let _ = rollback(root);
    }
    for d in ["download", "new", "rejected"] {
        let _ = fs::remove_dir_all(w.join(d));
    }
}

/// One update at a time: `.vicity-update\lock`, held open with no sharing while an update (until its new launcher
/// is up), going back or a tidy-up runs.
pub struct Lock {
    install: fs::File,
    _journal: fs::File,
}

impl Lock {
    /// A finishing observer may briefly own the lock. Acquire it before
    /// terminating a trial so the old exit cannot race the replacement.
    pub fn for_play(root: &Path) -> Option<Lock> {
        let start = std::time::Instant::now();
        loop {
            if let Some(lock) = Self::take(root) {
                return Some(lock);
            }
            if start.elapsed() >= std::time::Duration::from_secs(5) {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }

    pub fn take(root: &Path) -> Option<Lock> {
        Some(Self {
            install: Self::exclusive(root, "lock")?,
            _journal: Self::exclusive(root, "journal.lock")?,
        })
    }

    // Keep Play, tidy and other installers out until the child boots.
    // Only the journal writer lock passes to the child for mark_started.
    pub fn handoff(self) -> fs::File {
        self.install
    }

    fn exclusive(root: &Path, name: &str) -> Option<fs::File> {
        let w = work(root);
        fs::create_dir_all(&w).ok()?;
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0);
        }
        o.open(w.join(name)).ok()
    }
}

/// Free bytes for the caller on the drive of `path` (its nearest existing folder).
#[cfg(windows)]
pub fn free_bytes(path: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;
    let mut p = path;
    while !p.exists() {
        p = p.parent()?;
    }
    let mut free = 0u64;
    // SAFETY: a path string and one out value.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(p.as_os_str()), Some(&mut free), None, None) }
        .ok()?;
    Some(free)
}

#[cfg(not(windows))]
pub fn free_bytes(_path: &Path) -> Option<u64> {
    None
}

/// How far an install is (`update-progress`).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub say: String,
    pub done: u64,
    pub total: u64,
}

/// Downloads release `r`, checks it, unpacks it and puts it over `root` (see the module's notes). The journal is
/// `waiting` after it: the caller starts the new launcher, still holding `_lock`.
pub fn install(
    root: &Path,
    current: &str,
    r: &Release,
    step: &dyn Fn(Step),
    _lock: &Lock,
) -> R<Journal> {
    let say = |s: &str, done: u64, total: u64| {
        step(Step {
            say: s.to_owned(),
            done,
            total,
        })
    };
    recover_metadata(root)?;
    match read_journal(root) {
        Some(j) if j.state == "started" => {}
        Some(_) => {
            return Err(tr!("update.finishing"));
        }
        None => {}
    }
    if r.size == 0 || r.size > MAX_PACKAGE {
        return Err(tr!("update.size_implausible", size = r.size));
    }
    if let Some(free) = free_bytes(root)
        && free < r.size.saturating_mul(4) + (1 << 30)
    {
        return Err(tr!(
            "update.no_space",
            free = free >> 20,
            needed = (r.size.saturating_mul(4) + (1 << 30)) >> 20
        ));
    }
    say(&tr!("update.step.checksum"), 0, r.size);
    let sha = expected_sha(r)?;
    let w = work(root);
    for d in ["download", "new"] {
        let _ = fs::remove_dir_all(w.join(d));
    }
    let dl = w.join("download");
    fs::create_dir_all(&dl).map_err(|e| e.to_string())?;
    let zip = dl.join(&r.package);
    let downloading = tr!("update.step.downloading", file = r.package);
    say(&downloading, 0, r.size);
    let mut resp = get(&r.package_url, "application/octet-stream")?;
    let mut body = resp.body_mut().with_config().limit(MAX_PACKAGE).reader();
    save_checked(&mut body, &zip, r.size, &sha, &|n| {
        say(&downloading, n, r.size)
    })?;
    drop(body);
    say(&tr!("update.step.unpacking"), r.size, r.size);
    let new = w.join("new");
    let unpacked = unpack(&zip, &new).and_then(|()| package_root(&new));
    let _ = fs::remove_dir_all(&dl);
    let pkg = unpacked.inspect_err(|_| {
        let _ = fs::remove_dir_all(&new);
    })?;
    say(&tr!("update.step.placing"), r.size, r.size);
    // A game started meanwhile (a shortcut, the classic launcher) would have its files moved under it.
    if crate::game::running() {
        let _ = fs::remove_dir_all(&new);
        return Err(tr!("update.game_started"));
    }
    validate_release(&new, &pkg, &r.version)?;
    let plan = plan(&pkg, root, current, &r.version).inspect_err(|_| {
        let _ = fs::remove_dir_all(&new);
    });
    let mut j = plan?;
    let applied = apply(root, &pkg, &mut j);
    let _ = fs::remove_dir_all(&new);
    applied?;
    if j.prior.is_some() {
        finish_handoff(root, j.clone(), false)?;
    }
    Ok(j)
}

fn validate_release(staging: &Path, pkg: &Path, version: &str) -> R<()> {
    if !engine(pkg).is_file() || crate::game::version(pkg) != version {
        let _ = fs::remove_dir_all(staging);
        return Err(tr!("update.not_release"));
    }
    Ok(())
}

/// Whether the journal's change touched the launcher itself (then the new one starts from the install).
pub fn replaced_launcher(j: &Journal) -> bool {
    j.replaced
        .iter()
        .chain(&j.added)
        .any(|f| f.eq_ignore_ascii_case(LAUNCHER))
}

/// The previous version kept, for the window.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub from: String,
    pub to: String,
    pub state: String,
}

pub fn kept_version(root: &Path) -> Option<Kept> {
    read_journal(root)
        .filter(|j| j.state != "committed")
        .map(|j| Kept {
            from: j.proven_version().to_owned(),
            to: j.to,
            state: j.state,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::TempDir;
    use zip::write::SimpleFileOptions;

    #[test]
    fn versions() {
        assert!(newer("2026.12.09.2", "2026.12.10.1"));
        assert!(newer("2026.12.09.2", "v2026.12.09.10"));
        assert!(newer("2026.12.9", "2026.12.9.1"));
        assert!(!newer("2026.12.09.2", "2026.12.09.2"));
        assert!(!newer("2026.12.09.2", "2026.12.9.2"));
        assert!(!newer("2026.12.10.1", "2026.12.09.9"));
        assert!(!newer("2026.12.09.2", "not a version"));
        assert!(!newer("2026.12.09.2", "7"));
        // An install that cannot say its version takes the release (as the classic launcher does).
        assert!(newer("", "2026.12.10.1"));
        assert_eq!(parse_version("v1.2.3.4.5"), Some(vec![1, 2, 3, 4]));
        assert_eq!(
            parse_version("2026.12.10.1-amd"),
            Some(vec![2026, 12, 10, 1])
        );
        assert_eq!(
            package_version("vicity-v2026.12.10.1.zip"),
            Some("2026.12.10.1")
        );
        assert_eq!(
            package_version("VICITY-V2026.12.10.1.ZIP"),
            Some("2026.12.10.1")
        );
        assert_eq!(package_version("vicity-vlatest.zip"), None);
        assert_eq!(package_version("other-v1.2.zip"), None);
    }

    const HASH: &str = "6d8e088e9e26c112fccf49f4655b974637f537947412da59fe8942ec71a720ae";

    #[test]
    fn checksum_files() {
        let pkg = "vicity-v2026.12.10.1.zip";
        assert_eq!(
            parse_sums(&format!("# sums\n{HASH}  {pkg}\n"), pkg).as_deref(),
            Some(HASH)
        );
        let star = format!("{} *dist/{pkg}\r\n", HASH.to_uppercase());
        assert_eq!(parse_sums(&star, pkg).as_deref(), Some(HASH));
        assert_eq!(parse_sums(&format!("{HASH}  other.zip"), pkg), None);
        assert_eq!(parse_sums(&format!("abc  {pkg}"), pkg), None);
        // The same file with two hashes is no answer.
        let two = format!("{HASH}  {pkg}\n{}  {pkg}\n", "0".repeat(64));
        assert_eq!(parse_sums(&two, pkg), None);
        assert_eq!(
            parse_sums(&format!("{HASH}  {pkg}\n{HASH}  {pkg}\n"), pkg).as_deref(),
            Some(HASH)
        );
    }

    #[test]
    fn release_answer() {
        let v = serde_json::json!({
            "tag_name": "v2026.12.10.1", "name": "", "body": "Notes **here**",
            "html_url": "https://github.com/saka-at/vicity/releases/tag/v2026.12.10.1",
            "published_at": "2026-12-10T10:00:00Z",
            "assets": [
                { "name": "SHA256SUMS.txt", "size": 90, "browser_download_url": "https://github.com/saka-at/vicity/releases/download/v2026.12.10.1/SHA256SUMS.txt" },
                { "name": "vicity-v2026.12.10.1.zip", "size": 1234, "digest": format!("sha256:{HASH}"),
                  "browser_download_url": "https://github.com/saka-at/vicity/releases/download/v2026.12.10.1/vicity-v2026.12.10.1.zip" }
            ]
        });
        let r = release_from_json(&v).unwrap();
        assert_eq!(r.version, "2026.12.10.1");
        assert_eq!(r.name, "v2026.12.10.1");
        assert_eq!(r.size, 1234);
        assert_eq!(r.published, "2026-12-10");
        assert_eq!(r.digest.as_deref(), Some(HASH));
        assert!(r.sums_url.is_some());
        let i = info("2026.12.09.2", &r);
        assert!(i.newer && i.checksum);
        // A page elsewhere is not linked; no package is an error.
        let mut v2 = v.clone();
        v2["html_url"] = "https://evil.example/x".into();
        assert_eq!(
            release_from_json(&v2).unwrap().page,
            "https://github.com/saka-at/vicity/releases"
        );
        v2["assets"] = serde_json::json!([]);
        assert!(release_from_json(&v2).is_err());
    }

    #[test]
    fn addresses() {
        assert!(allowed(
            "https://api.github.com/repos/saka-at/vicity/releases/latest"
        ));
        assert!(allowed(
            "https://github.com/saka-at/vicity/releases/download/v1.2/vicity-v1.2.zip"
        ));
        assert!(allowed(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1?x=y"
        ));
        assert!(allowed("https://objects.githubusercontent.com:443/a"));
        assert!(!allowed("http://github.com/saka-at/vicity"));
        assert!(!allowed("https://github.com.evil.example/x.zip"));
        assert!(!allowed("https://evil.example/github.com"));
        assert!(!allowed("https://user@github.com/x"));
        assert!(!allowed("https://github.com:8443/x"));
        assert!(!allowed("/relative/path"));
        assert!(!allowed("file:///C:/x.zip"));
    }

    fn sha_of(b: &[u8]) -> String {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    }

    #[test]
    fn downloads_are_checked() {
        let t = TempDir::new("updtest-dl").unwrap();
        let data = b"the package bytes".repeat(1000);
        let sha = sha_of(&data);
        let to = t.join("p.zip");
        let n = data.len() as u64;
        save_checked(&mut &data[..], &to, n, &sha, &|_| {}).unwrap();
        assert_eq!(fs::read(&to).unwrap(), data);
        fs::remove_file(&to).unwrap();
        // Truncated: fewer bytes than the release lists.
        let e = save_checked(&mut &data[..data.len() - 10], &to, n, &sha, &|_| {}).unwrap_err();
        assert!(e.contains("stopped early"), "{e}");
        assert!(!to.exists() && !to.with_extension("part").exists());
        // The same size, other bytes.
        let mut other = data.clone();
        other[5] ^= 1;
        let e = save_checked(&mut &other[..], &to, n, &sha, &|_| {}).unwrap_err();
        assert!(e.contains("not the published file"), "{e}");
        assert!(!to.exists() && !to.with_extension("part").exists());
        // More bytes than listed.
        let e = save_checked(&mut &data[..], &to, n - 1, &sha, &|_| {}).unwrap_err();
        assert!(e.contains("larger"), "{e}");
        assert!(!to.exists());
    }

    #[test]
    fn entry_names() {
        assert_eq!(
            entry_path("bin/vicity-engine.exe").unwrap(),
            Path::new("bin").join("vicity-engine.exe")
        );
        assert_eq!(
            entry_path("ViCity\\vicity.ps1").unwrap(),
            Path::new("ViCity").join("vicity.ps1")
        );
        assert!(entry_path("bin/").is_ok());
        for bad in [
            "../x",
            "a/../../x",
            "/abs",
            "\\abs",
            "C:/x",
            "C:x",
            "a/b:stream",
            "a/./b",
            "a//b",
            "CON",
            "nul.txt",
            "com1.dll",
            "a/LPT9",
            "trail.",
            "trail ",
            "",
            "a/\u{1}b",
        ] {
            assert!(entry_path(bad).is_err(), "{bad:?} allowed");
        }
        assert!(entry_path("console.txt").is_ok());
        assert!(entry_path("com10.txt").is_ok());
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let f = fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        for (name, data) in files {
            if name.ends_with('/') {
                z.add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                z.start_file(*name, SimpleFileOptions::default()).unwrap();
                z.write_all(data).unwrap();
            }
        }
        z.finish().unwrap();
    }

    #[test]
    fn unpacking_refuses_bad_packages() {
        let t = TempDir::new("updtest-zip").unwrap();
        let ok = t.join("ok.zip");
        make_zip(
            &ok,
            &[
                ("ViCity/", b""),
                ("ViCity/vicity.ps1", b"ps"),
                ("ViCity/bin/vicity-engine.exe", b"exe"),
            ],
        );
        unpack(&ok, &t.join("ok")).unwrap();
        assert_eq!(
            package_root(&t.join("ok")).unwrap(),
            t.join("ok").join("ViCity")
        );
        let bad = t.join("bad.zip");
        make_zip(&bad, &[("vicity.ps1", b"ps"), ("../escape.txt", b"no")]);
        assert!(unpack(&bad, &t.join("bad")).is_err());
        assert!(!t.join("escape.txt").exists());
        let stream = t.join("stream.zip");
        make_zip(&stream, &[("vicity.ps1:evil", b"x")]);
        assert!(unpack(&stream, &t.join("stream")).is_err());
        let twice = t.join("twice.zip");
        make_zip(&twice, &[("A.txt", b"1"), ("a.TXT", b"2")]);
        // Windows' names ignore case: the second is the first again.
        if cfg!(windows) {
            assert!(unpack(&twice, &t.join("twice")).is_err());
        }
        let none = t.join("none.zip");
        make_zip(&none, &[("readme.txt", b"x")]);
        unpack(&none, &t.join("none")).unwrap();
        assert!(package_root(&t.join("none")).is_err());
    }

    /// An install, a package over it, the previous version back.
    #[test]
    fn install_keeps_the_players_files_and_goes_back() {
        let t = TempDir::new("updtest-apply").unwrap();
        let root = t.join("install");
        let w = |p: &str, s: &str| {
            let p = root.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        w("vicity.ps1", "old ps");
        w("bin/vicity-engine.exe", "old exe");
        w("version.txt", "2026.12.09.2");
        w("vicity.ini", "Profile=Ultra");
        w("data/1A2B3C4D/saves/slot", "save");
        w("mods/my.asi", "mod");
        w("cache/x.bin", "cache");
        w("extra.txt", "mine");
        let pkg = t.join("pkg");
        let p = |p: &str, s: &str| {
            let p = pkg.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        p("vicity.ps1", "new ps");
        p("bin/vicity-engine.exe", "new exe");
        p("bin/new.dll", "dll");
        p("version.txt", "2026.12.10.1");
        p("vicity.ini", "Profile=Auto");
        p("data/1A2B3C4D/saves/slot", "empty");
        p("mods/readme.txt", "x");
        p("shaders/pack.bin", "pack");
        p(".vicity-update/journal.json", "{}");
        let mut j = plan(&pkg, &root, "2026.12.09.2", "2026.12.10.1").unwrap();
        assert_eq!(
            j.replaced,
            vec![
                "bin\\vicity-engine.exe".replace('\\', std::path::MAIN_SEPARATOR_STR),
                "version.txt".into(),
                "vicity.ps1".into()
            ]
        );
        assert_eq!(j.dirs, vec!["shaders".to_owned()]);
        assert_eq!(j.added.len(), 2);
        apply(&root, &pkg, &mut j).unwrap();
        let r = |p: &str| fs::read_to_string(root.join(p)).unwrap();
        assert_eq!(r("vicity.ps1"), "new ps");
        assert_eq!(r("bin/vicity-engine.exe"), "new exe");
        assert_eq!(r("bin/new.dll"), "dll");
        assert_eq!(r("vicity.ini"), "Profile=Ultra");
        assert_eq!(r("data/1A2B3C4D/saves/slot"), "save");
        assert_eq!(r("mods/my.asi"), "mod");
        assert!(!root.join("mods/readme.txt").exists());
        assert_eq!(r("cache/x.bin"), "cache");
        assert_eq!(r("extra.txt"), "mine");
        assert_eq!(read_journal(&root).unwrap().state, "waiting");
        assert_eq!(kept_version(&root).unwrap().from, "2026.12.09.2");
        // The new launcher came up; then going back puts every old file back and takes the new ones away.
        mark_started(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "started");
        rollback(&root).unwrap();
        assert_eq!(r("vicity.ps1"), "old ps");
        assert_eq!(r("bin/vicity-engine.exe"), "old exe");
        assert_eq!(r("version.txt"), "2026.12.09.2");
        assert!(!root.join("bin/new.dll").exists());
        assert!(!root.join("shaders").exists());
        assert_eq!(r("vicity.ini"), "Profile=Ultra");
        assert!(read_journal(&root).is_none());
        assert!(rollback(&root).is_err());
    }

    #[test]
    fn a_cut_install_is_undone_and_a_started_one_settles() {
        let t = TempDir::new("updtest-cut").unwrap();
        let root = t.join("install");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("vicity.ps1"), "old").unwrap();
        fs::write(root.join("bin/vicity-engine.exe"), "old exe").unwrap();
        let pkg = t.join("pkg");
        fs::create_dir_all(pkg.join("bin")).unwrap();
        fs::write(pkg.join("vicity.ps1"), "new").unwrap();
        fs::write(pkg.join("bin/vicity-engine.exe"), "new exe").unwrap();
        fs::write(pkg.join("vicity.exe"), "launcher").unwrap();
        let j = plan(&pkg, &root, "1.0", "1.1").unwrap();
        assert!(replaced_launcher(&j));
        // Cut after the first file moved aside and its new one put in place.
        fs::create_dir_all(work(&root)).unwrap();
        write_journal(&root, &j).unwrap();
        let first = &j.replaced[0];
        move_file(&root.join(first), &work(&root).join("previous").join(first)).unwrap();
        move_file(&pkg.join(first), &root.join(first)).unwrap();
        tidy(&root);
        assert_eq!(
            fs::read_to_string(root.join("bin/vicity-engine.exe")).unwrap(),
            "old exe"
        );
        assert_eq!(fs::read_to_string(root.join("vicity.ps1")).unwrap(), "old");
        assert!(!root.join("vicity.exe").exists());
        assert!(read_journal(&root).is_none());
        // Launcher boot and restarts alone must keep the previous version.
        let mut j = plan(&pkg, &root, "1.0", "1.1").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        tidy(&root);
        assert!(
            read_journal(&root).is_some(),
            "kept until the new launcher has started"
        );
        mark_started(&root).unwrap();
        tidy(&root);
        assert_eq!(read_journal(&root).unwrap().state, "started");
        assert!(work(&root).join("previous").exists());
        assert_eq!(fs::read_to_string(root.join("vicity.ps1")).unwrap(), "new");
    }

    /// An install from before the rename to ViCity (its programs and settings under the old names) updated: the
    /// old programs go with the update (and come back with Go back), the settings stay.
    #[test]
    fn an_old_named_install_is_left_with_the_new_programs_only() {
        let t = TempDir::new("updtest-renamed").unwrap();
        let root = t.join("install");
        let w = |p: &str, s: &str| {
            let p = root.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        w("jaxe.ps1", "old ps");
        w("jaxe.ico", "old ico");
        w("jaxe Launcher.cmd", "old cmd");
        w("bin/jaxe.exe", "old exe");
        w("jaxe.ini", "Profile=Ultra");
        w("vicity.exe", "old launcher");
        let pkg = t.join("pkg");
        fs::create_dir_all(pkg.join("bin")).unwrap();
        for (f, s) in [
            ("vicity.ps1", "new ps"),
            ("vicity.ico", "new ico"),
            ("vicity.exe", "new launcher"),
            ("bin/vicity-engine.exe", "new exe"),
        ] {
            fs::write(pkg.join(f), s).unwrap();
        }
        // A package of either age is found by its script.
        assert_eq!(package_root(&pkg).unwrap(), pkg);
        assert_eq!(package_root(&root).unwrap(), root);
        let mut j = plan(&pkg, &root, "2026.12.09.3", "2026.12.11.1").unwrap();
        let sep = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
        // `jaxe.ps1` and `jaxe Launcher.cmd` stay (shortcuts start them; the launcher's start makes `jaxe.ps1` start
        // `vicity.ps1`, `names::migrate_install`).
        assert_eq!(j.retired, vec![sep("bin/jaxe.exe"), "jaxe.ico".into()]);
        apply(&root, &pkg, &mut j).unwrap();
        for old in ["bin/jaxe.exe", "jaxe.ico"] {
            assert!(!root.join(old).exists(), "{old}");
        }
        assert!(root.join("jaxe Launcher.cmd").is_file());
        assert!(root.join("jaxe.ps1").is_file());
        assert_eq!(
            fs::read_to_string(root.join("bin/vicity-engine.exe")).unwrap(),
            "new exe"
        );
        assert_eq!(
            fs::read_to_string(root.join("jaxe.ini")).unwrap(),
            "Profile=Ultra"
        );
        // Go back: the old programs are back where they were.
        rollback(&root).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("bin/jaxe.exe")).unwrap(),
            "old exe"
        );
        assert_eq!(fs::read_to_string(root.join("jaxe.ps1")).unwrap(), "old ps");
        assert_eq!(
            fs::read_to_string(root.join("vicity.exe")).unwrap(),
            "old launcher"
        );
        assert!(!root.join("bin/vicity-engine.exe").exists());
    }

    /// The release source answers (network; reads the newest release, downloads nothing):
    /// `cargo test release_source -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn release_source() {
        match check() {
            Ok(r) => println!("{r:#?}"),
            Err(e) => println!("no release: {e}"),
        }
    }

    #[test]
    fn going_back_keeps_the_players_new_files_and_survives_a_cut() {
        let t = TempDir::new("updtest-back").unwrap();
        let root = t.join("install");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("vicity.ps1"), "old").unwrap();
        let pkg = t.join("pkg");
        fs::create_dir_all(pkg.join("data")).unwrap();
        fs::write(pkg.join("vicity.ps1"), "new").unwrap();
        // The install had no vicity.ini and no data: the package's first ones are taken, and kept on going back.
        fs::write(pkg.join("vicity.ini"), "Profile=Auto").unwrap();
        fs::write(pkg.join("data").join("x.txt"), "x").unwrap();
        let mut j = plan(&pkg, &root, "1", "2").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        fs::write(root.join("vicity.ini"), "Profile=Ultra").unwrap();
        // Going back cut short after it began: the journal says so, and nothing drops the previous files.
        let mut j = read_journal(&root).unwrap();
        j.state = "rolling-back".into();
        write_journal(&root, &j).unwrap();
        assert!(Trial::begin(&root, &Lock::take(&root).unwrap()).is_none());
        assert!(work(&root).join("previous").join("vicity.ps1").is_file());
        tidy(&root);
        assert_eq!(fs::read_to_string(root.join("vicity.ps1")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(root.join("vicity.ini")).unwrap(),
            "Profile=Ultra"
        );
        assert!(root.join("data").join("x.txt").is_file());
        assert!(read_journal(&root).is_none());
    }

    #[test]
    fn failed_launcher_handoff_never_restores_without_go_back() {
        let t = TempDir::new("updtest-wait").unwrap();
        let root = t.join("install");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("vicity.ps1"), "old").unwrap();
        let pkg = t.join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("vicity.ps1"), "new").unwrap();
        let mut j = plan(&pkg, &root, "1", "2").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        tidy(&root);
        tidy(&root);
        assert_eq!(fs::read_to_string(root.join("vicity.ps1")).unwrap(), "new");
        tidy(&root);
        assert_eq!(fs::read_to_string(root.join("vicity.ps1")).unwrap(), "new");
        mark_started(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "started");
    }

    #[test]
    fn short_names_and_links_are_refused() {
        let t = TempDir::new("updtest-short").unwrap();
        let root = t.join("install");
        fs::create_dir_all(root.join("data")).unwrap();
        let pkg = t.join("pkg");
        fs::create_dir_all(pkg.join("DATA~1")).unwrap();
        fs::write(pkg.join("DATA~1").join("x"), "x").unwrap();
        assert!(plan(&pkg, &root, "1", "2").is_err());
        assert!(entry_path("COM\u{b9}").is_err());
        assert!(entry_path("lpt\u{b3}.txt").is_err());
    }

    #[test]
    fn a_file_in_place_of_a_folder_is_refused() {
        let t = TempDir::new("updtest-shape").unwrap();
        let root = t.join("install");
        fs::create_dir_all(root.join("bin")).unwrap();
        let pkg = t.join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("bin"), "file").unwrap();
        assert!(plan(&pkg, &root, "1", "2").is_err());
    }

    /// A real release package through this updater: `VICITY_PACKAGE=<folder>\vicity-v<version>.zip`, with the
    /// `SHA256SUMS.txt` that `tools/package/package.ps1` writes beside it (the release workflow runs this on every
    /// package it makes). Its name, its checksum line, the checked copy, unpacking, the package's root, and putting it
    /// over an older install keep the player's files and go back.
    #[test]
    fn release_package() {
        let Some(zip) = std::env::var_os("VICITY_PACKAGE").map(PathBuf::from) else {
            return;
        };
        let name = zip.file_name().unwrap().to_str().unwrap().to_owned();
        let version = package_version(&name)
            .expect("named vicity-v<version>.zip")
            .to_owned();
        let sums = fs::read_to_string(zip.with_file_name(SUMS)).expect("SHA256SUMS.txt beside it");
        let sha = parse_sums(&sums, &name).expect("one SHA-256 for the package");
        let len = fs::metadata(&zip).unwrap().len();
        assert!(len > 0 && len <= MAX_PACKAGE);
        let t = TempDir::new("updtest-release").unwrap();
        let copy = t.join(&name);
        save_checked(
            &mut fs::File::open(&zip).unwrap(),
            &copy,
            len,
            &sha,
            &|_| {},
        )
        .unwrap();
        unpack(&copy, &t.join("new")).unwrap();
        let pkg = package_root(&t.join("new")).unwrap();
        assert_eq!(
            pkg,
            t.join("new"),
            "the package's files are at the zip's top"
        );
        assert_eq!(
            fs::read_to_string(pkg.join("version.txt")).unwrap().trim(),
            version
        );
        for need in [
            LAUNCHER,
            "vicity.ps1",
            "bin/vicity-engine.exe",
            "bin/D3D12/D3D12Core.dll",
        ] {
            assert!(pkg.join(need).is_file(), "{need} is in the package");
        }
        for kept in KEEP {
            assert!(
                !pkg.join(kept).exists(),
                "{kept} (the player's) is not in the package"
            );
        }
        // Over an older install that has the player's files.
        let root = t.join("install");
        let w = |p: &str, s: &str| {
            let p = root.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        w("vicity.ps1", "old ps");
        w(LAUNCHER, "old launcher");
        w("bin/vicity-engine.exe", "old exe");
        w("version.txt", "2026.12.09.3");
        w("vicity.ini", "Profile=Ultra");
        w("data/1A2B3C4D/saves/slot", "save");
        w("mods/my.asi", "mod");
        w("bin/bindings.ini", "MoveUp = Up");
        let mut j = plan(&pkg, &root, "2026.12.09.3", &version).unwrap();
        assert!(replaced_launcher(&j));
        apply(&root, &pkg, &mut j).unwrap();
        let r = |p: &str| fs::read(root.join(p)).unwrap();
        assert_eq!(r("version.txt"), version.as_bytes());
        assert_ne!(r("bin/vicity-engine.exe"), b"old exe");
        assert_eq!(r("vicity.ini"), b"Profile=Ultra");
        assert_eq!(r("data/1A2B3C4D/saves/slot"), b"save");
        assert_eq!(r("mods/my.asi"), b"mod");
        assert_eq!(r("bin/bindings.ini"), b"MoveUp = Up");
        rollback(&root).unwrap();
        assert_eq!(r("bin/vicity-engine.exe"), b"old exe");
        assert_eq!(r(LAUNCHER), b"old launcher");
        assert!(!root.join("bin/D3D12").exists());
    }
}
