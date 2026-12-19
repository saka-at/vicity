//! Downloads and files: HTTPS through Windows' own TLS and certificate store,
//! SHA-256 checks, zips, folder copies, and temporary folders that clean up
//! after themselves.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::i18n::tr;

pub type R<T> = Result<T, String>;

fn agent(timeout_s: u64) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        // As PowerShell's Invoke-WebRequest -TimeoutSec: a limit on getting the answer, and on each read of
        // the body (a stalled download), not on the whole download: a 100 MB file on a slow line still arrives.
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(timeout_s)))
        .timeout_per_read(Some(Duration::from_secs(120)))
        .user_agent("vicity-launcher")
        .build()
        .new_agent()
}

/// Per-file progress. A missing Content-Length is normal for chunked HTTP.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Progress {
    pub addon: &'static str,
    pub file: String,
    pub phase: &'static str,
    pub done: u64,
    pub total: Option<u64>,
}

pub struct Transfer<'a> {
    pub addon: &'static str,
    pub report: Option<&'a dyn Fn(Progress)>,
}

fn copy_body(
    mut input: impl io::Read,
    mut output: impl io::Write,
    total: Option<u64>,
    mut show: impl FnMut(u64),
) -> io::Result<u64> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0;
    let mut last = std::time::Instant::now();
    show(0);
    loop {
        let n = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        output.write_all(&buffer[..n])?;
        done += n as u64;
        if last.elapsed() >= Duration::from_millis(120) {
            show(done);
            last = std::time::Instant::now();
        }
    }
    if total.is_some_and(|expected| expected != done) {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    show(done);
    Ok(done)
}

impl Transfer<'_> {
    fn show(&self, to: &Path, phase: &'static str, done: u64, total: Option<u64>) {
        if let Some(report) = self.report {
            report(Progress {
                addon: self.addon,
                file: to
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                phase,
                done,
                total,
            });
        }
    }

    /// The first notification is sent only on an actual request, never on a cache hit.
    pub fn download(&self, url: &str, to: &Path, timeout_s: u64) -> R<()> {
        self.show(to, "connecting", 0, None);
        let mut resp = agent(timeout_s)
            .get(url)
            .call()
            .map_err(|e| format!("{url}: {e}"))?;
        let total = resp.body().content_length().filter(|n| *n > 0);
        let part = to.with_extension("part");
        let r = (|| -> io::Result<()> {
            let mut f = fs::File::create(&part)?;
            let body = resp.body_mut().with_config().limit(u64::MAX).reader();
            let done = copy_body(body, &mut f, total, |n| {
                self.show(to, "downloading", n, total)
            })?;
            f.sync_all()?;
            drop(f);
            fs::rename(&part, to)?;
            self.show(to, "verifying", done, total);
            Ok(())
        })();
        if r.is_err() {
            let _ = fs::remove_file(&part);
        }
        r.map_err(|e| format!("{url}: {e}"))
    }

    pub fn checked(&self, url: &str, to: &Path, sha: &str, timeout_s: u64) -> R<()> {
        self.download(url, to, timeout_s)?;
        let have = sha256(to);
        if !have.eq_ignore_ascii_case(sha) {
            let _ = fs::remove_file(to);
            return Err(tr!("fetch.not_expected", url = url, sha = have));
        }
        self.installing(to);
        Ok(())
    }

    pub fn installing(&self, to: &Path) {
        self.show(to, "installing", 0, None);
    }
}

/// Public release metadata only. The site cannot redirect a request to
/// another origin or supply either a download path or a browser link.
pub fn portwatch_mods() -> Option<Vec<u8>> {
    let mut response = agent(8)
        .get("https://portwatch-vi.xyz/data/mods.json")
        .header("Accept", "application/json")
        .config()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .ok()?;
    // With redirects disabled, ureq returns the 3xx response itself.
    if response.status().as_u16() != 200 {
        return None;
    }
    response
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_vec()
        .ok()
}

/// A GitHub API answer as JSON.
pub fn json(url: &str, timeout_s: u64) -> R<serde_json::Value> {
    let mut resp = agent(timeout_s)
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let text = resp
        .body_mut()
        .with_config()
        .limit(16 << 20)
        .read_to_string()
        .map_err(|e| format!("{url}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))
}

/// The file's SHA-256 in upper-case hex (as `Get-FileHash` writes it), or ""
/// where there is no such file.
pub fn sha256(path: &Path) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match io::Read::read(&mut f, &mut buf) {
            Ok(0) => break,
            Ok(n) => h.update(&buf[..n]),
            Err(_) => return String::new(),
        }
    }
    h.finalize().iter().map(|b| format!("{b:02X}")).collect()
}

/// Unpacks a zip into `to` (entries that would land outside it are refused).
pub fn unzip(zip: &Path, to: &Path) -> R<()> {
    let f = fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut a = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", zip.display()))?;
    for i in 0..a.len() {
        let entry = a.by_index_raw(i).map_err(|e| e.to_string())?;
        crate::update::entry_path(entry.name())?;
    }
    a.extract(to).map_err(|e| format!("{}: {e}", zip.display()))
}

/// The most a save's zip may unpack to (saves are 0.5 to 2 MB), and the most entries it may have.
pub const SAVE_UNPACKED: u64 = 64 << 20;
pub const SAVE_ENTRIES: usize = 512;

/// Whether a name in a zip cannot be unpacked as it is on Windows: an absolute or drive path, a part that climbs
/// out (`..`), an alternate data stream or drive (`:`), a character or ending Windows does not keep in a name, or a
/// device name (`NUL`, `COM1.txt`).
pub fn bad_zip_name(name: &str) -> bool {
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

/// Unpacks a save's zip into `to`, strictly: refused whole, before anything is written, when it would unpack to more
/// than `max_bytes` or has more than `max_entries` entries (as declared; what is written is counted too, a zip may
/// declare less than it holds), when a name in it is not safe to unpack ([`bad_zip_name`]), when it holds a link,
/// or when two entries would land on one file (Windows names ignore case).
pub fn unzip_capped(zip: &Path, to: &Path, max_bytes: u64, max_entries: usize) -> R<()> {
    let too_big = || {
        tr!(
            "fetch.zip_too_big",
            path = zip.display(),
            mb = max_bytes >> 20,
            entries = max_entries
        )
    };
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", zip.display());
    let f = fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut a = zip::ZipArchive::new(f).map_err(|e| bad(&e))?;
    if a.len() > max_entries {
        return Err(too_big());
    }
    let mut declared = 0u64;
    let mut names = std::collections::HashSet::new();
    for i in 0..a.len() {
        let e = a.by_index_raw(i).map_err(|e| bad(&e))?;
        declared = declared.saturating_add(e.size());
        let link = e.is_symlink() || e.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000);
        let key = e
            .name()
            .replace('\\', "/")
            .trim_end_matches('/')
            // Folded both ways: some file systems take σ and ς (or ß and SS) for one name.
            .to_uppercase()
            .to_lowercase();
        if link || bad_zip_name(e.name()) || !names.insert(key) {
            return Err(tr!("fetch.zip_name", path = zip.display(), name = e.name()));
        }
    }
    if declared > max_bytes {
        return Err(too_big());
    }
    let mut left = max_bytes;
    for i in 0..a.len() {
        let mut e = a.by_index(i).map_err(|e| bad(&e))?;
        // Checked again as the updater checks a name (devices, traversal), then split on both separators.
        let out = to.join(crate::update::entry_path(e.name())?);
        if e.is_dir() {
            fs::create_dir_all(&out).map_err(|e| bad(&e))?;
            continue;
        }
        if let Some(p) = out.parent() {
            fs::create_dir_all(p).map_err(|e| bad(&e))?;
        }
        // (A file there already: two names Windows takes for one, such as a short 8.3 name. Refused.)
        let mut w = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out)
            .map_err(|_| tr!("fetch.zip_name", path = zip.display(), name = e.name()))?;
        let n = io::copy(&mut io::Read::take(&mut e, left + 1), &mut w).map_err(|e| bad(&e))?;
        if n > left {
            return Err(too_big());
        }
        left -= n;
    }
    Ok(())
}

/// A folder under %TEMP%, removed with everything in it when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> R<Self> {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let p = std::env::temp_dir().join(format!("vicity-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        Ok(TempDir(p))
    }
    pub fn join(&self, p: impl AsRef<Path>) -> PathBuf {
        self.0.join(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// How `copy_tree` treats a file the target already has.
#[derive(Clone, Copy, PartialEq)]
pub enum Existing {
    Replace,
    /// Kept (the player's own edits).
    Keep,
}

/// Copies the tree `from` into `to` (merged with what is there). Folders
/// named in `skip_dirs` are left out. A missing `from` copies nothing.
pub fn copy_tree(from: &Path, to: &Path, existing: Existing, skip_dirs: &[&str]) -> io::Result<()> {
    let rd = match fs::read_dir(from) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    fs::create_dir_all(to)?;
    for e in rd {
        let e = e?;
        let ft = e.file_type()?;
        let dest = to.join(e.file_name());
        if ft.is_dir() {
            let name = e.file_name();
            if skip_dirs.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                continue;
            }
            copy_tree(&e.path(), &dest, existing, skip_dirs)?;
        } else if ft.is_file() {
            if existing == Existing::Keep && dest.exists() {
                continue;
            }
            fs::copy(e.path(), &dest)?;
        }
    }
    Ok(())
}

/// The first folder under `dir` (itself included) that has `file`.
pub fn find_dir_with(dir: &Path, file: &str) -> Option<PathBuf> {
    if dir.join(file).is_file() {
        return Some(dir.to_path_buf());
    }
    let mut subs: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    subs.sort();
    subs.iter().find_map(|d| find_dir_with(d, file))
}

/// Takes Windows' "from the internet" mark off every file under `dir`
/// (`Unblock-File`): a marked vicity-engine.exe asks before it starts.
pub fn unblock(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            unblock(&e.path());
        } else if ft.is_file() {
            let mut ads = e.path().into_os_string();
            ads.push(":Zone.Identifier");
            let _ = fs::remove_file(PathBuf::from(ads));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_devices_before_extraction() {
        let t = TempDir::new("device-names").unwrap();
        for name in ["dir/CON.txt", "COM1", "NUL", "folder./x", "file "] {
            let p = t.join("unsafe.zip");
            let mut z = zip::ZipWriter::new(fs::File::create(&p).unwrap());
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.finish().unwrap();
            assert!(unzip(&p, &t.join("out")).is_err());
            assert!(!t.join("out").exists());
        }
    }
    #[test]
    fn byte_progress_and_length_checks() {
        let payload = vec![42; 256 * 1024 + 19];
        let len = payload.len() as u64;
        for total in [Some(len), None] {
            let mut file = Vec::new();
            let mut shown = vec![];
            let done = copy_body(payload.as_slice(), &mut file, total, |n| shown.push(n)).unwrap();
            assert_eq!(file, payload);
            assert_eq!(done, len);
            assert_eq!(shown.first(), Some(&0));
            assert_eq!(shown.last(), Some(&len));
            assert!(shown.windows(2).all(|p| p[0] <= p[1]));
        }
        assert!(copy_body(payload.as_slice(), io::sink(), Some(len + 1), |_| {}).is_err());
    }

    #[test]
    fn copies_keeping_or_replacing() {
        let t = TempDir::new("copytest").unwrap();
        let (a, b) = (t.join("a"), t.join("b"));
        fs::create_dir_all(a.join("sub")).unwrap();
        fs::create_dir_all(a.join("examples")).unwrap();
        fs::write(a.join("x.txt"), "new").unwrap();
        fs::write(a.join("sub").join("y.txt"), "y").unwrap();
        fs::write(a.join("examples").join("z.txt"), "z").unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("x.txt"), "mine").unwrap();
        copy_tree(&a, &b, Existing::Keep, &["examples"]).unwrap();
        assert_eq!(fs::read_to_string(b.join("x.txt")).unwrap(), "mine");
        assert!(b.join("sub").join("y.txt").is_file());
        assert!(!b.join("examples").exists());
        copy_tree(&a, &b, Existing::Replace, &[]).unwrap();
        assert_eq!(fs::read_to_string(b.join("x.txt")).unwrap(), "new");
        assert!(b.join("examples").join("z.txt").is_file());
        assert_eq!(
            sha256(&b.join("sub").join("y.txt")),
            "A1FCE4363854FF888CFF4B8E7875D600C2682390412A8CF79B37D0B11148B0FA"
        );
        assert_eq!(find_dir_with(&b, "y.txt"), Some(b.join("sub")));
    }
}
