//! What a start puts beside the engine: the mod menu (VISE), multiplayer
//! (sixm), OptiScaler, the ultrawide mod, Intel XeSS, NVIDIA DLSS, Apex ANR,
//! and old mods taken out. Ports of the same functions in `vicity.ps1`: the
//! same pinned downloads and hashes, the same files in the same places, so an
//! install works the same from either launcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::fetch::{self, Existing, R, TempDir};
use crate::i18n::tr;
use crate::launch::Opti;

pub struct Dirs<'a> {
    pub report: Option<&'a dyn Fn(fetch::Progress)>,
    pub root: PathBuf,
    pub bin: PathBuf,
}

impl Dirs<'_> {
    fn transfer(&self, addon: &'static str) -> fetch::Transfer<'_> {
        fetch::Transfer {
            addon,
            report: self.report,
        }
    }

    pub fn new(root: &Path) -> Self {
        Dirs {
            report: None,
            root: root.to_path_buf(),
            bin: root.join("bin"),
        }
    }
}

fn exists(p: &Path) -> bool {
    p.exists()
}

fn read_trim(p: &Path) -> String {
    fs::read_to_string(p)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// `Set-Content` writes a line and a line break.
fn write_line(p: &Path, v: &str) -> std::io::Result<()> {
    fs::write(p, format!("{v}\r\n"))
}

// ---------- old mods ----------

/// Migrate only the marked proxy. The saved copy doubles as the one-time marker.
pub fn remove_old_mods(d: &Dirs) -> R<()> {
    let dll = d.bin.join("dxgi.dll");
    let mark = d.bin.join("menyooStuff/jaxe-copy.txt");
    let backup = d.bin.join("menyooStuff/legacy-dxgi.bak");
    let kept = d.bin.join("yours/dxgi.dll");
    let reference = read_trim(&mark);
    if reference.len() != 64 {
        return Ok(());
    }
    if !backup.exists() && fetch::sha256(&dll).eq_ignore_ascii_case(&reference) {
        crate::mods::rename_new(&dll, &backup)
            .map_err(|e| tr!("addons.cannot_archive_menyoo_proxy_e", e = e))?;
    }
    if !dll.exists() && kept.is_file() && fetch::sha256(&backup).eq_ignore_ascii_case(&reference) {
        crate::mods::rename_new(&kept, &dll)
            .map_err(|e| tr!("addons.cannot_restore_your_dxgi_dll", e = e))?;
    }
    Ok(())
}

// ---------- VISE (the mod menu) ----------

const VISE_URL: &str = "https://github.com/letilav0/VISE/releases/download/v0.3.1/VISE-Runner-Bundle-0.3.1-windows-x64.zip";
const VISE_SHA: &str = "22FF9FFBA72709A61097597B82C5112A81E2294E123D322492BD9913B0493031";
const VISE_REPO: &str = "letilav0/VISE";
static NAMED_CHECKED: AtomicBool = AtomicBool::new(false);
static LATEST_TAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static VISE_CHECKED: AtomicBool = AtomicBool::new(false);

/// Copies the folder that has `vise_core.dll` in the unpacked zip into vise\.
fn put_vise(x: &Path, d: &Dirs, tag: &str) -> R<()> {
    let src = fetch::find_dir_with(x, "vise_core.dll").ok_or_else(|| tr!("vise.missing_core"))?;
    (|| -> io::Result<()> {
        let mut files = crate::mods::tree(&src)?;
        for n in ACTIVE {
            if n != "vise-bundle.json" && !files.contains_key(n) {
                return Err(io::Error::other(tr!(
                    "addons.incomplete_vise_bundle_n",
                    n = n
                )));
            }
        }
        let index = Path::new(".vicity-vise-source.json");
        let old = tx::hash(&d.root.join(index))?;
        let previous: Installed = if old.is_empty() {
            Installed::new()
        } else {
            serde_json::from_slice(&fs::read(d.root.join(index))?)?
        };
        let mut changes = vec![];
        let folder = recovery_folder("cache");
        let mut saved = Installed::new();
        files.insert("version.txt".into(), String::new());
        for (n, h) in &mut files {
            let dest = Path::new("vise").join(n);
            let mut have = tx::hash(&tx::checked(&d.root, &dest)?)?;
            let data = if n == "version.txt" {
                *h = digest(tag.as_bytes());
                tx::Source::Bytes(tag.as_bytes().to_vec())
            } else {
                tx::Source::Copy(src.join(n), h.clone())
            };
            if !have.is_empty()
                && previous.get(n) != Some(&have)
                && !(ACTIVE.contains(&n.as_str()) && stock(n, &have))
                && have != *h
            {
                // Preserve unverified cache bytes, including incomplete classic updates.
                saved.insert(n.clone(), have.clone());
                changes.push((
                    folder.join(n),
                    String::new(),
                    Some(tx::Source::Move(dest.clone(), std::mem::take(&mut have))),
                ));
            }
            if have != *h {
                changes.push((dest, have, Some(data)))
            }
        }
        if !saved.is_empty() {
            changes.push((
                folder.join(tx::CACHE_INDEX),
                String::new(),
                Some(tx::Source::Bytes(serde_json::to_vec(&saved)?)),
            ));
        }
        changes.push((
            index.into(),
            old,
            Some(tx::Source::Bytes(serde_json::to_vec(&files)?)),
        ));
        tx::execute(&d.root, changes, "vise", || Ok(()))?;
        Ok(())
    })()
    .map_err(|e| e.to_string())
}

use crate::transaction::digest;

fn recovery_folder(prefix: &str) -> PathBuf {
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Path::new(".vicity-recovered").join(format!("{prefix}-{id}"))
}

fn complete_cache(d: &Dirs) -> bool {
    let index = sources(d).unwrap_or_default();
    if let Some(expected) = index.get("version.txt")
        && tx::hash(&d.root.join("vise/version.txt")).as_ref().ok() != Some(expected)
    {
        return false;
    }
    ACTIVE.iter().all(|n| {
        let Ok(h) = tx::checked(&d.root, &Path::new("vise").join(n)).and_then(|p| tx::hash(&p))
        else {
            return false;
        };
        if h.is_empty() {
            return *n == "vise-bundle.json" && !index.contains_key(*n);
        }
        index
            .get(*n)
            .map_or_else(|| stock(n, &h), |expected| expected == &h)
    })
}

// A marker selects a public release only. It never authenticates local bytes.
fn legacy_tag(d: &Dirs) -> Option<String> {
    let tag = read_trim(&d.root.join("vise/version.txt"));
    let version = tag.strip_prefix('v')?;
    (version.split('.').count() == 3
        && version
            .split('.')
            .all(|s| (1..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())))
    .then_some(tag)
}

fn verify_legacy(d: &Dirs, checked: &AtomicBool, download: impl FnOnce(&str)) {
    if !complete_cache(d)
        && let Some(tag) = legacy_tag(d)
        && !checked.swap(true, Ordering::SeqCst)
    {
        download(&tag);
    }
}

/// Refresh at most once per launcher session.
fn update_vise(d: &Dirs) {
    if VISE_CHECKED.swap(true, Ordering::SeqCst) {
        return;
    }
    download_release(d, "latest");
}
fn download_release(d: &Dirs, release: &str) {
    let vise = d.root.join("vise");
    let _ = (|| -> R<()> {
        let r = fetch::json(
            &format!("https://api.github.com/repos/{VISE_REPO}/releases/{release}"),
            15,
        )?;
        let tag = r["tag_name"].as_str().unwrap_or_default();
        if tag.is_empty() {
            return Ok(());
        }
        if release == "latest" {
            let _ = LATEST_TAG.set(tag.to_owned());
        }
        if read_trim(&vise.join("version.txt")) == tag && complete_cache(d) {
            return Ok(());
        }
        let assets = r["assets"].as_array().cloned().unwrap_or_default();
        let name = |a: &serde_json::Value| a["name"].as_str().unwrap_or_default().to_owned();
        let zip_a = assets.iter().find(|a| {
            let n = name(a);
            n.starts_with("VISE-Runner-Bundle-") && n.ends_with("-windows-x64.zip")
        });
        let sum_a = assets.iter().find(|a| name(a) == "SHA256SUMS.txt");
        let (Some(zip_a), Some(sum_a)) = (zip_a, sum_a) else {
            return Ok(());
        };
        let url = |a: &serde_json::Value| {
            a["browser_download_url"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        let t = TempDir::new("vise")?;
        let (zip, sums) = (t.join("vise.zip"), t.join("sums.txt"));
        d.transfer("vise").download(&url(sum_a), &sums, 60)?;
        d.transfer("vise").download(&url(zip_a), &zip, 300)?;
        let zip_name = name(zip_a);
        let want = fs::read_to_string(&sums)
            .unwrap_or_default()
            .lines()
            .find_map(|l| {
                let (h, rest) = l.split_once(char::is_whitespace)?;
                let file = rest.trim().trim_start_matches('*');
                (h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) && file == zip_name)
                    .then(|| h.to_owned())
            })
            .ok_or("no checksum for the zip")?; // i18n-ignore: never shown, as above
        if !fetch::sha256(&zip).eq_ignore_ascii_case(&want) {
            return Err("checksum mismatch".into());
        }
        d.transfer("vise").installing(&zip);
        fetch::unzip(&zip, &t.join("x"))?;
        put_vise(&t.join("x"), d, tag)
    })();
}

/// `Get-Vise`: vise\ ready (the newest, else the pinned release).
fn get_vise(d: &Dirs) -> bool {
    update_vise(d);
    if complete_cache(d) {
        return true;
    }
    (|| -> R<()> {
        let t = TempDir::new("vise")?;
        let zip = t.join("vise.zip");
        d.transfer("vise").checked(VISE_URL, &zip, VISE_SHA, 300)?;
        fetch::unzip(&zip, &t.join("x"))?;
        put_vise(&t.join("x"), d, "v0.3.1")
    })()
    .is_ok()
}

/// Skip sample scripts on install. Preserve existing copies, which may be edited.
const VISE_NOT: [&str; 2] = ["vise_trainer.luau", "reminder.luau"];

use crate::transaction as tx;
use std::{collections::BTreeMap, io};
const ACTIVE: [&str; 6] = [
    "xinput1_4.dll",
    "vise_core.dll",
    "plugins/vise-luau.asi",
    "plugins/vise-menu.asi",
    "plugins/vise-vfs.asi",
    "vise-bundle.json",
];
const INSTALLED: &str = ".vicity-vise.json";
const LAST: &str = ".vicity-last-addons.txt";
type Installed = BTreeMap<String, String>;

// SHA-256 per relative path from letilav0/VISE Windows Runner releases
// v0.2.0 through v0.9.0, after verifying each archive against its GitHub
// asset digest. Include classic version.txt (LF/CRLF) and example scripts
// under the old top-level scripts paths as well.
// Newer bundles downloaded here also have a local, checksum-verified source index.
fn stock(name: &str, h: &str) -> bool {
    static INDEX: std::sync::OnceLock<BTreeMap<String, Vec<String>>> = std::sync::OnceLock::new();
    INDEX
        .get_or_init(|| {
            serde_json::from_str(include_str!("vise-hashes.json")).expect("vise-hashes.json")
        })
        .get(name)
        .is_some_and(|v| v.iter().any(|known| known == h))
}
fn sources(d: &Dirs) -> io::Result<Installed> {
    let path = d.root.join(".vicity-vise-source.json");
    if !path.try_exists()? {
        return Ok(Installed::new());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn snapshot(d: &Dirs) -> io::Result<Installed> {
    let mut files = Installed::new();
    for n in ACTIVE {
        let Ok(h) = tx::checked(&d.root, &Path::new("bin").join(n)).and_then(|p| tx::hash(&p))
        else {
            // An empty fingerprint is a blocked path, never eligible for ownership or moves.
            files.insert(n.to_string(), String::new());
            continue;
        };
        if !h.is_empty() {
            files.insert(n.to_string(), h);
        }
    }
    Ok(files)
}
fn installed(d: &Dirs) -> io::Result<Installed> {
    let path = d.root.join(INSTALLED);
    if !path.try_exists()? {
        return Ok(Installed::new());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
// Reconcile classic Play before each operation, including the classic Off
// shape (both loader DLLs absent, plugins left behind).
fn adopt_live(d: &Dirs) -> io::Result<(Installed, Vec<String>)> {
    let old = tx::hash(&d.root.join(INSTALLED))?;
    let prior = installed(d)?;
    // Deactivation does not require the cache or its index.
    let source = sources(d).unwrap_or_default();
    let live = snapshot(d)?;
    let mut managed = Installed::new();
    let mut unknown = vec![];
    for n in ACTIVE {
        if let Some(h) = live.get(n) {
            if !h.is_empty() && (prior.get(n) == Some(h) || source.get(n) == Some(h) || stock(n, h))
            {
                managed.insert(n.into(), h.clone());
            } else {
                unknown.push(n.to_owned());
            }
        }
    }
    if managed != prior {
        tx::apply(
            &d.root,
            vec![(INSTALLED.into(), old, Some(serde_json::to_vec(&managed)?))],
        )?;
    }
    Ok((managed, unknown))
}

fn defaults(d: &Dirs, changes: &mut Vec<tx::Operation>) -> io::Result<()> {
    let mut additions = BTreeMap::new();
    for (src, dest) in [
        ("vise/scripts", "scripts"),
        ("vise-scripts", "scripts"),
        ("vise/profiles", "profiles"),
        ("vise/licenses", "licenses"),
    ] {
        let dir = tx::checked(&d.root, Path::new(src))?;
        if !dir.try_exists()? {
            continue;
        }
        for n in crate::mods::tree(&dir)?.keys() {
            let lower = n.to_ascii_lowercase();
            if lower.starts_with("examples/") || VISE_NOT.contains(&lower.as_str()) {
                continue;
            }
            additions.insert(format!("{dest}/{n}"), dir.join(n));
        }
    }
    {
        let n = "vise.ini";
        let src = d.root.join("vise").join(n);
        if src.try_exists()? {
            additions.insert(n.to_string(), src);
        }
    }
    let source = sources(d)?;
    for sample in VISE_NOT {
        let n = format!("scripts/{sample}");
        let dest = Path::new("bin").join(&n);
        let h = tx::hash(&tx::checked(&d.root, &dest)?)?;
        if !h.is_empty() && (stock(&n, &h) || source.get(&n) == Some(&h)) {
            changes.push((dest, h, None));
        }
    }
    for (n, src) in additions {
        let dest = Path::new("bin").join(&n);
        let current = tx::hash(&tx::checked(&d.root, &dest)?)?;
        if !current.is_empty()
            && (n == "vise.ini"
                || n.starts_with("scripts/")
                || !stock(&n, &current)
                || current == fetch::sha256(&src))
        {
            continue;
        }
        let bytes = if n == "vise.ini" {
            tx::Source::Bytes(
                vise_ini(fs::read_to_string(src)?.trim_start_matches('\u{feff}')).into_bytes(),
            )
        } else {
            tx::Source::Copy(src.clone(), tx::hash(&src)?)
        };
        changes.push((dest, current, Some(bytes)));
    }
    Ok(())
}

fn configure_vise(d: &Dirs, on: bool, fetch: bool) -> io::Result<String> {
    install_vise(d, on, fetch, None)
}
fn install_vise(
    d: &Dirs,
    on: bool,
    fetch: bool,
    approved: Option<&Installed>,
) -> io::Result<String> {
    if fetch {
        verify_legacy(d, &NAMED_CHECKED, |tag| {
            download_release(d, &format!("tags/{tag}"));
        });
    }
    let (mut previous, mut unknown) = adopt_live(d)?;
    if fetch
        && unknown.iter().any(|n| n != "vise-bundle.json")
        && d.root.join("vise").is_dir()
        && !complete_cache(d)
    {
        update_vise(d);
        (previous, unknown) = adopt_live(d)?;
    }
    unknown.retain(|n| n != "vise-bundle.json");
    let old = tx::hash(&d.root.join(INSTALLED))?;
    // A mixed install may depend on the recognized components too.
    // Leave the entire live set alone when the player requested it.
    let mut changes = vec![];
    if let Some(files) = approved {
        let live = snapshot(d)?;
        if files.iter().any(|(n, h)| live.get(n) != Some(h))
            || unknown.iter().any(|n| !files.contains_key(n))
            || !complete_cache(d)
        {
            return Err(io::Error::other(tr!(
                "mods.files_changed_review_the_package_again"
            )));
        }
        let folder = recovery_folder("vise");
        for (n, h) in files {
            previous.remove(n);
            changes.push((
                folder.join(n),
                String::new(),
                Some(tx::Source::Move(Path::new("bin").join(n), h.clone())),
            ));
        }
        unknown.clear();
    }
    if on && !unknown.is_empty() {
        return Ok(tr!("vise.foreign", files = unknown.join(", ")));
    }
    let mut next = Installed::new();
    if on {
        let cache = d.root.join("vise");
        let ready = if !previous.is_empty() && !cache.try_exists()? {
            false
        } else if fetch {
            get_vise(d)
        } else {
            cache.is_dir()
        };
        if !ready && ACTIVE[..5].iter().all(|n| previous.contains_key(*n)) {
            return Ok(if cache.is_dir() {
                tr!("addons.prepared_from_verified_install_cache_incomplete")
            } else {
                tr!("addons.prepared_from_verified_install_offline")
            });
        }
        let recorded = sources(d).unwrap_or_default();
        for n in ACTIVE {
            let path = tx::checked(&d.root, &Path::new("vise").join(n))?;
            let h = tx::hash(&path)?;
            if n == "vise-bundle.json"
                && (h.is_empty() || (recorded.get(n) != Some(&h) && !stock(n, &h)))
            {
                continue;
            }
            if h.is_empty() || (recorded.get(n) != Some(&h) && !stock(n, &h)) {
                if ACTIVE[..5].iter().all(|n| previous.contains_key(*n)) {
                    return Ok(tr!(
                        "addons.prepared_from_verified_install_cache_incomplete"
                    ));
                }
                return Err(io::Error::other(tr!(
                    "addons.vise_cache_missing_or_changed",
                    n = n
                )));
            }
            next.insert(n.to_owned(), h);
        }
        defaults(d, &mut changes)?;
        let bundle = "vise-bundle.json";
        if next.contains_key(bundle)
            && !previous.contains_key(bundle)
            && let Some(h) = snapshot(d)?.remove(bundle)
        {
            if h.is_empty() {
                next.remove(bundle);
            } else {
                changes.push((
                    recovery_folder("vise").join(bundle),
                    String::new(),
                    Some(tx::Source::Move(Path::new("bin").join(bundle), h)),
                ));
            }
        }
    }
    for n in ACTIVE {
        if previous.get(n) == next.get(n) {
            continue;
        }
        let bytes = next
            .get(n)
            .map(|h| tx::Source::Copy(d.root.join("vise").join(n), h.clone()));
        changes.push((
            Path::new("bin").join(n),
            previous.get(n).cloned().unwrap_or_default(),
            bytes,
        ));
    }
    if previous != next {
        changes.push((
            INSTALLED.into(),
            old,
            Some(tx::Source::Bytes(serde_json::to_vec(&next)?)),
        ));
    }
    if !changes.is_empty() {
        tx::execute(&d.root, changes, "vise", || Ok(()))?;
    }
    let mut actual = snapshot(d)?;
    if !next.contains_key("vise-bundle.json") {
        actual.remove("vise-bundle.json");
    }
    if !unknown.is_empty() {
        return Ok(tr!("vise.foreign", files = unknown.join(", ")));
    }
    if actual != next {
        return Err(io::Error::other(tr!(
            "mods.files_changed_review_the_package_again"
        )));
    }
    Ok(if on {
        tr!("addons.prepared_verified_proxy_core_luau_menu")
    } else {
        tr!("addons.off_verified")
    })
}

pub fn last(root: &Path) -> String {
    read_trim(&root.join(LAST))
        .strip_prefix("ViCity/1:")
        .unwrap_or_default()
        .into()
}

pub struct Prepared {
    live: Installed,
    pub warnings: Vec<String>,
}

// Ask synchronously on the launch worker, including CLI, Tune and Benchmark.
#[cfg(not(test))]
pub static DIALOG_PARENT: std::sync::OnceLock<tauri::WebviewWindow> = std::sync::OnceLock::new();
fn choose_move(message: &str) -> R<bool> {
    choose_action(message, tr!("vise.move"))
}
fn choose_action(message: &str, action: String) -> R<bool> {
    #[cfg(test)]
    {
        assert!(!message.is_empty() && !action.is_empty());
        Ok(false)
    }
    #[cfg(not(test))]
    {
        use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
        let aside = action;
        let start = tr!("vise.anyway");
        let mut dialog = MessageDialog::new();
        if let Some(parent) = DIALOG_PARENT.get() {
            dialog = dialog.set_parent(parent);
        }
        match dialog
            .set_title("ViCity")
            .set_description(message)
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::YesNoCancelCustom(
                aside.clone(),
                start.clone(),
                tr!("ui.dlg.cancel"),
            ))
            .show()
        {
            MessageDialogResult::Custom(s) if s == aside => Ok(true),
            MessageDialogResult::Custom(s) if s == start => Ok(false),
            _ => Err(tr!("vise.cancelled")),
        }
    }
}

thread_local! {
    static APPROVED:std::cell::RefCell<Option<Installed>>=const{std::cell::RefCell::new(None)};
}
pub struct PromptSession;
pub fn prompt_session() -> PromptSession {
    APPROVED.with_borrow_mut(|v| *v = Some(Installed::new()));
    PromptSession
}
impl Drop for PromptSession {
    fn drop(&mut self) {
        APPROVED.with_borrow_mut(|v| *v = None);
    }
}

fn replace_unmanaged(
    d: &Dirs,
    files: &Installed,
    download: bool,
    ask: impl FnOnce(&str, String) -> R<bool>,
) -> R<Option<String>> {
    if APPROVED.with_borrow(|v| v.as_ref() == Some(files)) {
        return Ok(None);
    }
    let names = files.keys().cloned().collect::<Vec<_>>().join(", ");
    if !ask(
        &tr!("vise.replace_hint", files = names),
        tr!("vise.replace"),
    )? {
        APPROVED.with_borrow_mut(|v| {
            if v.is_some() {
                *v = Some(files.clone())
            }
        });
        return Ok(None);
    }
    // Never move a live file before a complete verified replacement is available.
    if download {
        update_vise(d);
    }
    if !complete_cache(d)
        || (download && LATEST_TAG.get() != Some(&read_trim(&d.root.join("vise/version.txt"))))
    {
        return Ok(Some(tr!("vise.replace_failed")));
    }
    install_vise(d, true, false, Some(files))
        .map(Some)
        .map_err(|e| e.to_string())
}

fn review_foreign(
    d: &Dirs,
    live: &Installed,
    ask: impl FnOnce(&str) -> R<bool>,
) -> R<Option<(String, bool)>> {
    let movable: Vec<_> = live.iter().filter(|(_, h)| !h.is_empty()).collect();
    if movable.is_empty() {
        return Ok(None);
    }
    let files = movable
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = tr!("vise.risk", files = files);
    if APPROVED.with_borrow(|v| v.as_ref() == Some(live)) {
        return Ok(Some((message, false)));
    }
    if !ask(&message)? {
        APPROVED.with_borrow_mut(|v| {
            if v.is_some() {
                *v = Some(live.clone())
            }
        });
        return Ok(Some((message, false)));
    }
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let folder = format!(".vicity-recovered/vise-{id}");
    let ops = movable
        .into_iter()
        .map(|(n, h)| {
            (
                Path::new(&folder).join(n),
                String::new(),
                Some(tx::Source::Move(Path::new("bin").join(n), h.clone())),
            )
        })
        .collect();
    tx::execute(&d.root, ops, "aside", || Ok(())).map_err(|e| e.to_string())?;
    Ok(Some((
        tr!("vise.moved", folder = folder, files = files),
        true,
    )))
}

pub fn recovered(root: &Path) -> Vec<String> {
    let mut files = vec![];
    if let Ok(path) = tx::checked(root, Path::new(".vicity-recovered"))
        && let Ok(entries) = fs::read_dir(path)
    {
        for e in entries.flatten() {
            let folder = e.file_name().to_string_lossy().into_owned();
            if folder.starts_with("cache-") || folder.starts_with("saved-cache-") {
                if let Ok(dir) = tx::checked(root, &Path::new(".vicity-recovered").join(&folder))
                    && dir.is_dir()
                {
                    files.push(format!(".vicity-recovered/{folder}/"));
                }
                continue;
            }
            if !folder.starts_with("vise-") {
                continue;
            }
            for n in ACTIVE {
                let rel = format!(".vicity-recovered/{folder}/{n}");
                if tx::checked(root, Path::new(&rel)).is_ok_and(|p| p.is_file()) {
                    files.push(rel)
                }
            }
        }
    }
    files.sort();
    files
}

pub fn prepare(d: &Dirs, mods: &str, menu: bool, multi: bool) -> R<Prepared> {
    prepare_with(d, mods, menu, multi, !cfg!(test))
}
fn prepare_with(d: &Dirs, mods: &str, menu: bool, multi: bool, download: bool) -> R<Prepared> {
    let on = menu && !multi;
    let mut warnings = vec![];
    let mut result = configure_vise(d, on, download)
        .map_err(|e| tr!("addons.vise_preparation_failed_close_the", e = e));
    if result
        .as_ref()
        .is_ok_and(|s| s == &tr!("addons.prepared_from_verified_install_cache_incomplete"))
    {
        warnings.push(tr!("vise.incomplete"));
    }
    // Missing optional menu is safe only once any recognized loader has been
    // taken out. A failed deactivation still stops a conflicting launch.
    if let Err(why) = &result
        && on
        && !d.root.join(".vicity-pending").exists()
        && let Ok(off) = configure_vise(d, false, false)
    {
        warnings.push(tr!("start.vise_failed"));
        result = Ok(format!("{off}. {why}"));
    }
    let mut live = snapshot(d).map_err(|e| e.to_string())?;
    if result.is_ok() {
        let managed = installed(d).map_err(|e| e.to_string())?;
        let foreign: Installed = live
            .iter()
            .filter(|(n, h)| n.as_str() != "vise-bundle.json" && managed.get(*n) != Some(*h))
            .map(|(n, h)| (n.clone(), h.clone()))
            .collect();
        let blocked = foreign
            .iter()
            .filter(|(_, h)| h.is_empty())
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>();
        if !blocked.is_empty() {
            warnings.push(tr!("vise.link", files = blocked.join(", ")))
        }
        if !on && let Some((status, moved)) = review_foreign(d, &foreign, choose_move)? {
            warnings.push(status.clone());
            result = Ok(status);
            for (n, h) in &foreign {
                if moved && !h.is_empty() {
                    live.remove(n);
                }
            }
        } else if on
            && blocked.is_empty()
            && !foreign.is_empty()
            && let Some(status) = replace_unmanaged(d, &foreign, download, choose_action)?
        {
            live = snapshot(d).map_err(|e| e.to_string())?;
            if status == tr!("vise.replace_failed") {
                warnings.push(status.clone());
            }
            result = Ok(status);
        } else if foreign.values().any(|h| !h.is_empty()) {
            warnings.push(tr!(
                "vise.foreign",
                files = foreign.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    receipt(d, mods, menu, multi, result, &mut warnings)?;
    Ok(Prepared { live, warnings })
}
pub fn check_prepared(d: &Dirs, prepared: &Prepared) -> R<()> {
    if snapshot(d).map_err(|e| e.to_string())? != prepared.live {
        return Err(tr!("mods.files_changed_review_the_package_again"));
    }
    Ok(())
}

fn receipt(
    d: &Dirs,
    mods: &str,
    menu: bool,
    multi: bool,
    result: R<String>,
    warnings: &mut Vec<String>,
) -> R<()> {
    let status = match &result {
        Ok(s) => s.clone(),
        Err(e) => tr!("addons.failed_e", e = e),
    };
    let reason = if multi && menu {
        tr!("vise.suppressed")
    } else {
        String::new()
    };
    let cached = read_trim(&d.root.join("vise/version.txt"));
    let text = tr!(
        "vise.receipt",
        mods = mods,
        menu = if menu { "On" } else { "Off" },
        reason = reason,
        status = status,
        tag = if cached.is_empty() {
            "unknown"
        } else {
            &cached
        }
    );
    let save = || -> io::Result<()> {
        let old = tx::hash(&d.root.join(LAST))?;
        if !old.is_empty() && last(&d.root).is_empty() {
            return Err(io::Error::other(tr!("addons.unrecognized_add_on_receipt")));
        }
        if last(&d.root) == text {
            return Ok(());
        }
        tx::apply(
            &d.root,
            vec![(
                LAST.into(),
                old,
                Some(format!("ViCity/1:{text}").into_bytes()),
            )],
        )?;
        Ok(())
    };
    if let Err(e) = save() {
        warnings.push(tr!(
            "addons.status_cannot_save_last_launch",
            status = status,
            e = e
        ));
    }
    result.map(drop)
}

/// The overlay and the Luau script watcher on, unless the player set them.
fn vise_ini(text: &str) -> String {
    let mut text = text.to_owned();
    for (k, v) in [("enable_overlay", "true"), ("enable_luau_watch", "true")] {
        let set = text.lines().any(|l| {
            // Any letter case, as PowerShell's -notmatch.
            let l = l.trim_start_matches([' ', '\t']);
            l.get(..k.len()).is_some_and(|h| h.eq_ignore_ascii_case(k))
                && l[k.len()..]
                    .trim_start_matches([' ', '\t'])
                    .starts_with('=')
        });
        if set {
            continue;
        }
        let head = text.split_inclusive('\n').position(|l| {
            l.trim_end_matches(['\r', '\n'])
                .trim_end_matches([' ', '\t'])
                == "[vise]"
        });
        if let Some(i) = head {
            let mut out = String::new();
            for (j, l) in text.split_inclusive('\n').enumerate() {
                out.push_str(l);
                if j == i {
                    if !l.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&format!("{k} = {v}\r\n"));
                }
            }
            text = out;
        } else {
            text = format!("[vise]\r\n{k} = {v}\r\n{text}");
        }
    }
    text
}

// ---------- sixm (multiplayer) ----------

const SIXM_REPO: &str = "traidy2222/sixm";
const SIXM_NEED: [&str; 2] = ["sixm_host.dll", "sixm\\sixm.dll"];
static SIXM_CHECKED: AtomicBool = AtomicBool::new(false);

pub fn sixm_have(d: &Dirs) -> bool {
    let dir = d.root.join("sixm");
    SIXM_NEED.iter().all(|f| dir.join("mods").join(f).is_file())
}

/// `Get-Sixm`: sixm\mods ready, the newest release once a launcher run.
pub fn get_sixm(d: &Dirs, fresh: bool) -> bool {
    sixm_mend(&d.root.join("sixm"));
    let have = sixm_have(d);
    if have && !fresh && SIXM_CHECKED.load(Ordering::SeqCst) {
        return true;
    }
    SIXM_CHECKED.store(true, Ordering::SeqCst);
    // Asked again after an error: a fetch that failed while putting the new tree in place may have left none.
    fetch_sixm(d, have).unwrap_or_else(|_| sixm_have(d))
}

/// One file of a sixm release: its name, its address and the SHA-256 GitHub's API gives it (`digest`), if any.
struct SixmAsset {
    name: String,
    url: String,
    sha: Option<String>,
}

fn sixm_asset(r: &serde_json::Value, f: &dyn Fn(&str) -> bool) -> Option<SixmAsset> {
    r["assets"].as_array()?.iter().find_map(|a| {
        let name = a["name"].as_str()?;
        if !f(name) {
            return None;
        }
        Some(SixmAsset {
            name: name.to_owned(),
            url: a["browser_download_url"].as_str()?.to_owned(),
            sha: a["digest"]
                .as_str()
                .and_then(|d| d.strip_prefix("sha256:"))
                .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_owned),
        })
    })
}

/// A downloaded sixm file against the SHA-256s published with it: GitHub's own digest of the asset (when the API
/// gives one) and the release's `SHA256SUMS.txt` (when it has one that names the file). sixm's author publishes no
/// pinned hash for a release, so this catches a download changed or cut short on the way, not a release replaced
/// at its source.
fn check_sixm_file(file: &Path, name: &str, digest: Option<&str>, sums: Option<&str>) -> R<()> {
    let have = fetch::sha256(file);
    let wants = digest
        .map(str::to_owned)
        .into_iter()
        .chain(sums.and_then(|t| crate::update::parse_sums(t, name)));
    for want in wants {
        if !have.eq_ignore_ascii_case(&want) {
            return Err(tr!(
                "addons.sixm_hash",
                name = name,
                have = have,
                want = want
            ));
        }
    }
    Ok(())
}

/// Downloads one file of a sixm release and checks it (`check_sixm_file`).
fn sixm_download(
    d: &Dirs,
    rel: &serde_json::Value,
    a: &SixmAsset,
    to: &Path,
    t: &TempDir,
) -> R<()> {
    let sums = match sixm_asset(rel, &|n| n.eq_ignore_ascii_case("SHA256SUMS.txt")) {
        Some(s) => {
            let p = t.join(format!("sums-{}.txt", a.name));
            d.transfer("sixm").download(&s.url, &p, 60)?;
            check_sixm_file(&p, &s.name, s.sha.as_deref(), None)?;
            Some(fs::read_to_string(&p).map_err(|e| e.to_string())?)
        }
        None => None,
    };
    d.transfer("sixm").download(&a.url, to, 300)?;
    check_sixm_file(to, &a.name, a.sha.as_deref(), sums.as_deref()).inspect_err(|_| {
        let _ = fs::remove_file(to);
    })
}

/// The last sixm release with a "standalone" zip, that zip and its SHA-256. Its mods tree is what multiplayer has
/// run on with this engine: the host DLL, and `larp_freemode.dll` for a world with no mission running. sixm's
/// later releases have another host (a file of each release, from p11.90) and no `larp_freemode.dll`; that pair
/// has not been seen working here, so it is only what an install that is not on the standalone tree gets when
/// this one cannot be had.
const SIXM_HOST_TAG: &str = "p11.34";
const SIXM_HOST_ZIP: &str = "sixm-standalone-p11.zip";
const SIXM_HOST_SHA: &str = "75c9a20d72ddf57edd34805b72463fe44e326fe577ec9b2982c3973d3d92950f";

/// Whether the tree in sixm\mods is the standalone package's: only that one has `larp_freemode.dll`.
fn sixm_standalone(d: &Dirs) -> bool {
    let mods = d.root.join("sixm").join("mods");
    mods.join("sixm").join("larp_freemode.dll").is_file()
}

/// The newest of sixm's releases (`rels`, newest first) that has `sixm.dll`, and that file.
fn sixm_client<'a>(rels: &[&'a serde_json::Value]) -> R<(&'a serde_json::Value, SixmAsset)> {
    rels.iter()
        .find_map(|r| Some((*r, sixm_asset(r, &|n| n == "sixm.dll")?)))
        .ok_or_else(|| tr!("addons.sixm_none"))
}

/// A folder renamed, tried for a second: a scanner that has a file of it open for a moment denies the rename.
fn sixm_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut r = fs::rename(from, to);
    for _ in 0..4 {
        if r.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        r = fs::rename(from, to);
    }
    r
}

/// What a swap that was cut short left (`sixm_swap`): the old tree, moved aside with no new one in its place, is
/// put back.
fn sixm_mend(dir: &Path) {
    let (to, old) = (dir.join("mods"), dir.join("mods.old"));
    if !to.exists() && old.is_dir() {
        let _ = fs::rename(&old, &to);
    }
}

/// `from` (a whole new mods tree) in place of `dir\mods`: copied beside it first (`mods.new`), then the two
/// swapped. On an error the tree that was there is still, or again, there.
fn sixm_swap(from: &Path, dir: &Path) -> R<()> {
    sixm_mend(dir);
    let (to, fresh, old) = (dir.join("mods"), dir.join("mods.new"), dir.join("mods.old"));
    let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    for p in [&fresh, &old] {
        if p.exists() {
            fs::remove_dir_all(p).map_err(|e| at(p, e))?;
        }
    }
    fetch::copy_tree(from, &fresh, Existing::Replace, &[]).map_err(|e| at(&fresh, e))?;
    if to.exists() {
        sixm_rename(&to, &old).map_err(|e| at(&to, e))?;
    }
    if let Err(e) = sixm_rename(&fresh, &to) {
        let _ = fs::rename(&old, &to);
        return Err(at(&fresh, e));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// The newest sixm into sixm\mods (nothing done when `have` and it is what is there). Its error, else true.
/// The tree is the one sixm's host reads: `sixm_host.dll`, which the engine's mods loader loads, and what it runs
/// in the `sixm` folder beside it (`sixm.dll`, the client, always the newest release's). The host is the pinned
/// standalone package's (`SIXM_HOST_TAG`): an install on its tree keeps what it has and gets only the new client,
/// any other gets the package. When that cannot be had, an install with no sixm, or on a release's own host with
/// an older client, takes the newest release's `sixm_host.dll`; it is moved to the standalone tree the next time
/// the package can be had.
fn fetch_sixm(d: &Dirs, have: bool) -> R<bool> {
    let zip =
        format!("https://github.com/{SIXM_REPO}/releases/download/{SIXM_HOST_TAG}/{SIXM_HOST_ZIP}");
    fetch_sixm_with(d, have, &zip)
}

/// `fetch_sixm`, the standalone package asked for at `zip_url`.
fn fetch_sixm_with(d: &Dirs, have: bool, zip_url: &str) -> R<bool> {
    let dir = d.root.join("sixm");
    let all = fetch::json(
        &format!("https://api.github.com/repos/{SIXM_REPO}/releases?per_page=40"),
        20,
    )?;
    let rels: Vec<&serde_json::Value> = all
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| {
                    !r["prerelease"].as_bool().unwrap_or(false)
                        && !r["draft"].as_bool().unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    let (client, dll) = sixm_client(&rels)?;
    let tag = client["tag_name"].as_str().unwrap_or_default();
    let same = have && read_trim(&dir.join("version.txt")) == tag;
    let standalone = sixm_standalone(d);
    if same && standalone {
        return Ok(true);
    }
    let t = TempDir::new("sixm")?;
    let x = t.join("x").join("mods");
    if have && standalone {
        // Its host is the standalone one already: kept, so this needs nothing but the newest release.
        fetch::copy_tree(&dir.join("mods"), &x, Existing::Replace, &[])
            .map_err(|e| e.to_string())?;
    } else {
        let zip = t.join("standalone.zip");
        let pinned = d
            .transfer("sixm")
            .checked(zip_url, &zip, SIXM_HOST_SHA, 300)
            .and_then(|()| fetch::unzip(&zip, &t.join("x")));
        if let Err(e) = pinned {
            if same {
                return Ok(true);
            }
            let Some(a) = sixm_asset(client, &|n| n == "sixm_host.dll") else {
                return Err(tr!("addons.sixm_no_host", error = e, tag = tag));
            };
            let _ = fs::remove_dir_all(t.join("x"));
            fs::create_dir_all(&x).map_err(|e| e.to_string())?;
            sixm_download(d, client, &a, &x.join("sixm_host.dll"), &t)?;
        }
    }
    fs::create_dir_all(x.join("sixm")).map_err(|e| e.to_string())?;
    sixm_download(d, client, &dll, &x.join("sixm").join("sixm.dll"), &t)?;
    d.transfer("sixm")
        .installing(&x.join("sixm").join("sixm.dll"));
    if let Some(f) = SIXM_NEED.iter().find(|f| !x.join(f).is_file()) {
        return Err(tr!("addons.sixm_missing_file", file = f));
    }
    sixm_swap(&x, &dir)?;
    write_line(&dir.join("version.txt"), tag).map_err(|e| e.to_string())?;
    fetch::unblock(&dir);
    Ok(true)
}

/// The sixm version in sixm\ (its `version.txt`), "" for none.
pub fn sixm_version(d: &Dirs) -> String {
    if sixm_have(d) {
        read_trim(&d.root.join("sixm").join("version.txt"))
    } else {
        String::new()
    }
}

/// `Update-Sixm` (Tools › Downloads, Update multiplayer): the newest sixm fetched now, its sixm.dll put over the
/// one in mods\sixm (also a newer one sixm's in-game update wrote there), and its files put in mods\ again while
/// multiplayer is `on`. The version now there. Unlike the classic launcher it says so when the download failed
/// and an older sixm stays (the classic one then reports the old version as updated).
pub fn update_sixm(d: &Dirs, on: bool) -> R<String> {
    sixm_mend(&d.root.join("sixm"));
    let have = sixm_have(d);
    SIXM_CHECKED.store(true, Ordering::SeqCst);
    if let Err(e) = fetch_sixm(d, have) {
        return Err(if sixm_have(d) {
            tr!(
                "addons.sixm_update_failed",
                error = e,
                version = sixm_version(d)
            )
        } else {
            tr!("addons.sixm_failed", error = e)
        });
    }
    refresh_live_sixm(d)?;
    if on {
        set_sixm(d, true);
    }
    Ok(sixm_version(d))
}

/// The fresh `sixm\mods\sixm\sixm.dll` over the one multiplayer uses in `mods\sixm\` (when that is there), as
/// the classic Update Multiplayer does. A copy that fails is said (the old one stays).
fn refresh_live_sixm(d: &Dirs) -> R<()> {
    let live = d.root.join("mods").join("sixm").join("sixm.dll");
    let fresh = d
        .root
        .join("sixm")
        .join("mods")
        .join("sixm")
        .join("sixm.dll");
    if !live.is_file() || !fresh.is_file() {
        return Ok(());
    }
    fs::copy(&fresh, &live).map(drop).map_err(|e| {
        tr!(
            "addons.sixm_replace_failed",
            path = live.display(),
            error = e
        )
    })
}

/// `Set-Sixm`: its mods tree in mods\ while it is on (a newer sixm.dll its own
/// in-game update wrote stays); off takes its host away. Whether it is on.
pub fn set_sixm(d: &Dirs, on: bool) -> bool {
    let mods = d.root.join("mods");
    if on && get_sixm(d, false) {
        let from = d.root.join("sixm").join("mods");
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                match e.file_type() {
                    Ok(t) if t.is_dir() => walk(&e.path(), out),
                    Ok(t) if t.is_file() => out.push(e.path()),
                    _ => {}
                }
            }
        }
        let mut files = Vec::new();
        walk(&from, &mut files);
        let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        for f in files {
            let Ok(rel) = f.strip_prefix(&from) else {
                continue;
            };
            let to = mods.join(rel);
            if rel == Path::new("sixm").join("sixm.dll") && to.is_file() && mtime(&to) > mtime(&f) {
                continue;
            }
            if let Some(p) = to.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::copy(&f, &to);
        }
        return true;
    }
    let _ = fs::remove_file(mods.join("sixm_host.dll"));
    false
}

// ---------- OptiScaler ----------

/// What `set_optiscaler` did.
#[derive(PartialEq, Debug)]
pub enum OptiState {
    /// Ours is in place for this start.
    Ours,
    /// The player's own OptiScaler is in bin\: it stays and does the frame generation.
    Theirs,
    /// None in place (not asked for, or optiscaler\ is missing from the install).
    Off,
}

/// `Set-OptiScaler`: OptiScaler (as winmm.dll) and its ini for an OptiScaler
/// pick; without one, only what the launcher itself wrote is taken away.
pub fn set_optiscaler(d: &Dirs, opti: Option<&Opti>) -> OptiState {
    configure_optiscaler(d, opti, MFG_UNLOCKER_SHA)
}

fn configure_optiscaler(d: &Dirs, opti: Option<&Opti>, mfg_sha: &str) -> OptiState {
    let src = d.root.join("optiscaler");
    let dll = d.bin.join("winmm.dll");
    let ini = d.bin.join("OptiScaler.ini");
    let mark = d.bin.join("OptiScaler.jaxe");
    if opti.is_some() && exists(&ini) && !exists(&mark) {
        return OptiState::Theirs;
    }
    remove_mfg_unlocker(d, mfg_sha);
    if let Some(o) = opti
        && src.join("OptiScaler.dll").is_file()
        && fs::copy(src.join("OptiScaler.dll"), &dll).is_ok()
        && let Ok(text) = fs::read_to_string(src.join("OptiScaler.ini"))
    {
        let n = o.count.saturating_sub(1);
        let own = d.bin.join("OptiScaler");
        let _ = fs::create_dir_all(&own);
        let mut set: Vec<(&str, &str, String)> = vec![
            (
                "Upscalers",
                "Dx12Upscaler",
                if o.upscaler.eq_ignore_ascii_case("xess") {
                    "xess"
                } else {
                    "ffx"
                }
                .into(),
            ),
            ("Spoofing", "Dxgi", "false".into()),
            ("Spoofing", "StreamlineSpoofing", "false".into()),
            (
                "Libraries",
                "FfxDx12Path",
                "fsr\\amd_fidelityfx_loader_dx12.dll".into(),
            ),
            (
                "Libraries",
                "FfxDx12SRPath",
                "fsr\\amd_fidelityfx_upscaler_dx12.dll".into(),
            ),
            (
                "Libraries",
                "FfxDx12FGPath",
                "fsr\\amd_fidelityfx_framegeneration_dx12.dll".into(),
            ),
            ("Log", "LogToFile", "false".into()),
            ("Menu", "ShortcutKey", "0x24".into()),
        ];
        if d.bin.join("xess").join("libxess.dll").is_file() {
            set.push(("Libraries", "XeSSPath", "xess\\libxess.dll".into()));
        }
        if o.fsr31 {
            set.push(("FSR", "UpscalerIndex", "1".into()));
        }
        let mut put = |s: &'static str, kvs: &[(&'static str, &str)]| {
            for (k, v) in kvs {
                set.push((s, *k, (*v).to_owned()));
            }
        };
        if o.mode == "anr" {
            put(
                "FrameGen",
                &[
                    ("Enabled", "true"),
                    ("FGInput", "nvngxfg"),
                    ("FGOutput", "auto"),
                    ("FGNvngxReplacement", "Apex Neural Rendering FG"), // i18n-ignore: a folder's name
                    ("DisableHudless", "false"),
                ],
            );
            put(
                "Inputs",
                &[
                    ("EnableDlssInputs", "true"),
                    ("EnableXeSSInputs", "true"),
                    ("EnableFsr2Inputs", "false"),
                    ("EnableFsr3Inputs", "false"),
                    ("EnableFfxInputs", "true"),
                    ("UseFfxInputs", "true"),
                ],
            );
            put(
                "fakenvapi",
                &[
                    ("UseFakenvapi", "true"),
                    ("ForceReflex", "0"),
                    ("LowLatencyInput", "auto"),
                    ("LowLatencyOutput", "auto"),
                ],
            );
            put("Plugins", &[("LoadAsiPlugins", "false")]);
        } else {
            let n = n.to_string();
            put(
                "FrameGen",
                &[
                    ("Enabled", "true"),
                    ("FGInput", "xefg"),
                    ("FGOutput", "xefg"),
                ],
            );
            put(
                "XeFG",
                &[
                    ("InterpolationCount", &n),
                    ("OverrideInterpolationCount", &n),
                    ("IgnoreInitChecks", "true"),
                ],
            );
            put(
                "Inputs",
                &[
                    ("EnableDlssInputs", "false"),
                    ("EnableXeSSInputs", "false"),
                    ("EnableFsr2Inputs", "false"),
                    ("EnableFsr3Inputs", "false"),
                    ("EnableFfxInputs", "false"),
                ],
            );
            // OptiScaler loads its own XeSS FG files from bin\OptiScaler\ (copies of ours).
            let load_mfg = o.mode == "xefg"
                && matches!(o.count, 3 | 4)
                && enable_mfg_unlocker(&src, &own, mfg_sha).unwrap_or(false);
            put(
                "Plugins",
                &[("LoadAsiPlugins", if load_mfg { "true" } else { "false" })],
            );
            for f in ["libxess_fg.dll", "libxell.dll"] {
                let from = d.bin.join("xess").join(f);
                if from.is_file() && !own.join(f).exists() {
                    let _ = fs::copy(&from, own.join(f));
                }
            }
        }
        let out = opti_ini(&text, &set);
        if fs::write(&ini, out).is_ok() {
            let _ = write_line(&mark, &fetch::sha256(&ini));
            return OptiState::Ours;
        }
    }
    // Only what the launcher wrote goes: its mark names the ini it wrote, unchanged since.
    if mark.is_file() && ini.is_file() {
        let wrote = fs::read_to_string(&mark).unwrap_or_default();
        let first = wrote.lines().next().unwrap_or_default().trim();
        if fetch::sha256(&ini).eq_ignore_ascii_case(first) {
            let _ = fs::remove_file(&dll);
            let _ = fs::remove_file(&ini);
        }
    }
    let _ = fs::remove_file(&mark);
    OptiState::Off
}

/// Optional MFG Unlocker v1.7.3 from the earlier ViCity package.
const MFG_UNLOCKER_SHA: &str = "AE31D1D40AD47C017E7A61C94B40EE828475EBC544BF4A84711C70B7FA46DB7C";

fn plugin_directory(path: &Path) -> bool {
    // Do not install or remove plugins through junctions or symlinks.
    fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        m.is_dir()
    })
}

/// OptiScaler's ASI switch loads the whole plugin directory. Leave it off
/// if any other ASI, subdirectory or unreadable entry is already present.
fn enable_mfg_unlocker(src: &Path, own: &Path, sha: &str) -> std::io::Result<bool> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let from = src.join("plugins").join("MFGUnlocker.asi");
    let dir = own.join("plugins");
    if !plugin_directory(own) || !from.is_file() {
        return Ok(false);
    }
    fs::create_dir_all(&dir)?;
    if !plugin_directory(&dir) {
        return Ok(false);
    }
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file()
            || entry
                .path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("asi"))
        {
            return Ok(false);
        }
    }
    let to = dir.join("MFGUnlocker.asi");
    let bytes = fs::read(&from)?;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    if !digest.eq_ignore_ascii_case(sha) {
        return Ok(false);
    }
    fs::File::create_new(&to)?.write_all(&bytes)?;
    Ok(fetch::sha256(&to).eq_ignore_ascii_case(sha))
}

fn remove_mfg_unlocker(d: &Dirs, sha: &str) {
    let own = d.bin.join("OptiScaler");
    let dir = own.join("plugins");
    if plugin_directory(&own) && plugin_directory(&dir) {
        remove_if_sha(&dir.join("MFGUnlocker.asi"), sha);
    }
}

/// Removes `path` only when it is a file with that SHA-256.
fn remove_if_sha(path: &Path, sha: &str) {
    if path.is_file() && fetch::sha256(path).eq_ignore_ascii_case(sha) {
        let _ = fs::remove_file(path);
    }
}

fn word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// OptiScaler's ini with the picks set (`Key=value` in its `[Section]`).
fn opti_ini(text: &str, set: &[(&str, &str, String)]) -> String {
    let mut section = String::new();
    let mut out = String::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut l = line.to_owned();
        if let Some(rest) = line.strip_prefix('[')
            && let Some(end) = rest.find(']')
            && word(&rest[..end])
        {
            section = rest[..end].to_owned();
        } else if let Some((k, _)) = line.split_once('=')
            && word(k)
            && let Some((_, _, v)) = set
                .iter()
                .find(|(s, sk, _)| s.eq_ignore_ascii_case(&section) && sk.eq_ignore_ascii_case(k))
        {
            l = format!("{k}={v}");
        }
        out.push_str(&l);
        out.push_str("\r\n");
    }
    out
}

// ---------- ultrawide, XeSS, DLSS, ANR ----------

const UW_URL: &str = "https://github.com/outcome/VI-Ultrawide/releases/download/v0.1.6/dxgi.dll";
const UW_SHA: &str = "668A2831C01467D7D9375156E5836AEFAF5FCB9A94F9C850ECAC63C3BA7E41DA";

pub fn ultrawide_dll(root: &Path) -> PathBuf {
    root.join("ultrawide").join("ultrawide-mod.dll")
}

/// `Get-UltrawideMod`: the mod in ultrawide\ and its options file told the size.
pub fn get_ultrawide(d: &Dirs, size: &str) -> bool {
    let dll = ultrawide_dll(&d.root);
    let dir = d.root.join("ultrawide");
    if !dll.is_file() {
        let _ = fs::create_dir_all(&dir);
        if d.transfer("ultrawide")
            .checked(UW_URL, &dll.with_extension("dll.download"), UW_SHA, 30)
            .and_then(|()| {
                fs::rename(dll.with_extension("dll.download"), &dll).map_err(|e| e.to_string())
            })
            .is_err()
        {
            return false;
        }
    }
    let Some((w, h)) = size.split_once('x') else {
        return false;
    };
    let ini = dir.join("uw-options.ini");
    let mut text = fs::read_to_string(&ini).unwrap_or_default();
    for (k, v) in [("auto_res", "false"), ("res_x", w), ("res_y", h)] {
        let mut found = false;
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| {
                let body = l.strip_suffix('\r').unwrap_or(l);
                let t = body.trim_start_matches([' ', '\t']);
                if t.strip_prefix(k)
                    .is_some_and(|r| r.trim_start_matches([' ', '\t']).starts_with('='))
                {
                    found = true;
                    format!("{k} = {v}{}", if l.ends_with('\r') { "\r" } else { "" })
                } else {
                    l.to_owned()
                }
            })
            .collect();
        text = lines.join("\n");
        if !found {
            text.push_str(&format!("\r\n{k} = {v}\r\n"));
        }
    }
    fs::write(&ini, text).is_ok()
}

const XESS_URL: &str = "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip";
const XESS_SHA: &str = "88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990";
const XESS_FILES: [&str; 3] = ["libxess.dll", "libxess_fg.dll", "libxell.dll"];

/// Intel's XeSS DLLs are in bin\xess.
pub fn has_xess(d: &Dirs) -> bool {
    XESS_FILES
        .iter()
        .all(|f| d.bin.join("xess").join(f).is_file())
}

/// `Get-Xess`: Intel's XeSS DLLs in bin\xess, from Intel's own SDK release.
pub fn get_xess(d: &Dirs) -> bool {
    let dir = d.bin.join("xess");
    if has_xess(d) {
        return true;
    }
    (|| -> R<()> {
        let t = TempDir::new("xess")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let zip = t.join("xess.zip");
        d.transfer("xess").checked(XESS_URL, &zip, XESS_SHA, 900)?;
        fetch::unzip(&zip, &t.join("x"))?;
        for f in XESS_FILES {
            fs::copy(t.join("x").join("bin").join(f), dir.join(f)).map_err(|e| e.to_string())?;
        }
        fs::copy(
            t.join("x").join("LICENSE.txt"),
            dir.join("LICENSE-XeSS.txt"),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })()
    .is_ok()
}

const DLSS_BASE: &str =
    "https://github.com/NVIDIA/DLSS/raw/9981c6350dc58c0ce21f024fd65e31e851c31689";
const DLSS_FILES: [(&str, &str, &str); 2] = [
    (
        "lib/Windows_x86_64/rel/nvngx_dlss.dll",
        "nvngx_dlss.dll",
        "D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E",
    ),
    (
        "LICENSE.txt",
        "LICENSE-DLSS.txt",
        "D4216E39EBEF5F9B50A6712EBB37BEEB5379862A67733A9999C651F21592AAF0",
    ),
];

pub fn has_dlss(d: &Dirs) -> bool {
    fetch::sha256(&d.bin.join("dlss").join(DLSS_FILES[0].1)).eq_ignore_ascii_case(DLSS_FILES[0].2)
}

/// `Get-Dlss`: NVIDIA's DLSS model in bin\dlss, from NVIDIA's own SDK
/// repository at a pinned commit. The pinned SHA-256 is that exact
/// NVIDIA-signed file (the classic launcher also checks the signature).
pub fn get_dlss(d: &Dirs) -> bool {
    let dir = d.bin.join("dlss");
    if has_dlss(d) {
        return true;
    }
    (|| -> R<()> {
        let t = TempDir::new("dlss")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for (src, name, sha) in DLSS_FILES {
            d.transfer("dlss")
                .checked(&format!("{DLSS_BASE}/{src}"), &t.join(name), sha, 900)?;
        }
        for (_, name, _) in DLSS_FILES {
            fs::copy(t.join(name), dir.join(name)).map_err(|e| e.to_string())?;
        }
        Ok(())
    })()
    .is_ok()
}

const ANR_URL: &str =
    "https://github.com/apex-compute/ANR/releases/download/FG-V.B20/anr-fg-V.B20-addon.zip";
const ANR_SHA: &str = "750885D982B0E58E815004DA698999F3B85F20C84A28C33CC15AE54E555F70AE";

fn anr_dir(d: &Dirs) -> PathBuf {
    d.bin
        .join("OptiScaler")
        .join("custom")
        .join("Apex Neural Rendering FG") // i18n-ignore: a folder's name
}

/// Apex ANR frame generation is in bin\OptiScaler\custom.
pub fn has_anr(d: &Dirs) -> bool {
    anr_dir(d).join("dlssg").join("nvngx_dlssg.dll").is_file()
}

/// `Get-Anr`: Apex ANR frame generation for OptiScaler.
pub fn get_anr(d: &Dirs) -> bool {
    let dir = anr_dir(d);
    let have = |dir: &Path| dir.join("dlssg").join("nvngx_dlssg.dll").is_file();
    if have(&dir) {
        return true;
    }
    (|| -> R<()> {
        let t = TempDir::new("anr")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let zip = t.join("anr.zip");
        d.transfer("anr").checked(ANR_URL, &zip, ANR_SHA, 900)?;
        fetch::unzip(&zip, &t.join("x"))?;
        let src = t.join("x").join("Apex Neural Rendering FG"); // i18n-ignore: a folder's name
        if !have(&src) {
            return Err("unexpected archive layout".into());
        }
        // A prior uninstall leaves the player's ANR configuration in place.
        if dir.join("dlssg/nr_fg.ini").is_file() && src.join("dlssg/nr_fg.ini").is_file() {
            fs::remove_file(src.join("dlssg/nr_fg.ini")).map_err(|e| e.to_string())?;
        }
        fetch::copy_tree(&src, &dir, Existing::Replace, &[]).map_err(|e| e.to_string())
    })()
    .is_ok()
        && have(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_component_hashes_and_sample_cleanup() {
        let known: BTreeMap<String, Vec<String>> =
            serde_json::from_str(include_str!("vise-hashes.json")).unwrap();
        for name in ACTIVE {
            assert!(stock(name, &known[name][0]));
            assert!(!stock(name, &digest(b"foreign")));
        }
        assert!(stock("version.txt", &digest(b"v0.9.0\r\n")));
        let t = TempDir::new("stock-samples").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(d.bin.join("scripts")).unwrap();
        let mut source = Installed::new();
        for n in VISE_NOT {
            let rel = format!("scripts/{n}");
            fs::write(d.bin.join(&rel), b"sample").unwrap();
            source.insert(rel, digest(b"sample"));
        }
        fs::write(d.bin.join("scripts/reminder.luau"), b"edited").unwrap();
        fs::write(
            d.root.join(".vicity-vise-source.json"),
            serde_json::to_vec(&source).unwrap(),
        )
        .unwrap();
        let mut changes = vec![];
        defaults(&d, &mut changes).unwrap();
        tx::execute(&d.root, changes, "vise", || Ok(())).unwrap();
        assert!(!d.bin.join("scripts/vise_trainer.luau").exists());
        assert_eq!(
            fs::read(d.bin.join("scripts/reminder.luau")).unwrap(),
            b"edited"
        );
    }
    #[test]
    fn old_on_off_and_classic_between_runs() {
        let t = TempDir::new("classic").unwrap();
        let d = Dirs::new(&t.0);
        let cache = t.join("vise");
        let classic = |version: &str| {
            for n in ACTIVE {
                for dir in [&cache, &d.bin] {
                    let p = dir.join(n);
                    fs::create_dir_all(p.parent().unwrap()).unwrap();
                    fs::write(p, format!("{version}{n}")).unwrap();
                }
            }
        };
        classic("old");
        put_vise(&cache, &d, "old").unwrap();
        let prepared = prepare_with(&d, "On", true, false, false).unwrap();
        assert!(prepared.warnings.is_empty());
        assert_eq!(installed(&d).unwrap().len(), ACTIVE.len());
        for first in [true, false] {
            if first {
                fs::remove_file(d.root.join(INSTALLED)).unwrap();
            }
            for n in &ACTIVE[..2] {
                fs::remove_file(d.bin.join(n)).unwrap();
            }
            prepare_with(&d, "Off", false, false, false).unwrap();
            assert!(snapshot(&d).unwrap().is_empty());
            classic("old");
            prepare_with(&d, "On", true, false, false).unwrap();
            assert_eq!(installed(&d).unwrap().len(), ACTIVE.len());
        }
        // Classic replaced the cache and bin together. A verified bundle can
        // refresh the index when the cache already contains its exact bytes.
        classic("classic");
        put_vise(&cache, &d, "classic").unwrap();
        prepare_with(&d, "On", true, false, false).unwrap();
        let next = t.join("next");
        for n in ACTIVE {
            let p = next.join(n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"next").unwrap();
        }
        put_vise(&next, &d, "new").unwrap();
        prepare_with(&d, "On", true, false, false).unwrap();
        assert_eq!(fs::read(d.bin.join(ACTIVE[0])).unwrap(), b"next");
    }

    #[test]
    fn r6_replace_only_on_consent() {
        let t = TempDir::new("replace").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(&d.bin).unwrap();
        let core = d.bin.join("vise_core.dll");
        fs::write(&core, "orphan").unwrap();
        let files = snapshot(&d).unwrap();
        assert_eq!(
            replace_unmanaged(&d, &files, false, |_, _| Ok(true)).unwrap(),
            Some(tr!("vise.replace_failed"))
        );
        assert_eq!(fs::read(&core).unwrap(), b"orphan");
        for name in ACTIVE {
            let p = t.join("src").join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "current").unwrap();
        }
        put_vise(&t.join("src"), &d, "v9.2.0").unwrap();
        assert!(
            replace_unmanaged(&d, &files, false, |msg, label| {
                assert!(msg.contains("vise_core.dll"));
                assert_eq!(label, tr!("vise.replace"));
                Ok(false)
            })
            .unwrap()
            .is_none()
        );
        assert_eq!(fs::read(&core).unwrap(), b"orphan");
        assert!(recovered(&t.0).is_empty());
        fs::write(&core, "changed").unwrap();
        assert!(replace_unmanaged(&d, &files, false, |_, _| Ok(true)).is_err());
        assert_eq!(fs::read(&core).unwrap(), b"changed");
        replace_unmanaged(&d, &snapshot(&d).unwrap(), false, |_, _| Ok(true)).unwrap();
        assert_eq!(fs::read(&core).unwrap(), b"current");
        assert_eq!(snapshot(&d).unwrap(), installed(&d).unwrap());
        tx::backups(&t.0, true).unwrap();
        assert_eq!(fs::read(t.join(&recovered(&t.0)[0])).unwrap(), b"changed");
    }
    #[test]
    fn r6_once_and_cache_backups() {
        let t = TempDir::new("cache").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(t.join("vise")).unwrap();
        fs::write(t.join("vise/version.txt"), "v9.1.0").unwrap();
        let guard = AtomicBool::new(false);
        let mut calls = 0;
        for _ in 0..3 {
            verify_legacy(&d, &guard, |tag| {
                assert_eq!(tag, "v9.1.0");
                calls += 1
            });
        }
        assert_eq!(calls, 1);
        for name in ACTIVE.into_iter().chain(["vise.ini", "scripts/test.luau"]) {
            let p = t.join("src").join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "current").unwrap();
        }
        for i in 0..5 {
            fs::write(t.join("vise/vise.ini"), format!("old{i}")).unwrap();
            put_vise(&t.join("src"), &d, "v9.2.0").unwrap();
        }
        let folders = recovered(&t.0);
        assert_eq!(folders.len(), 3);
        let p = t.join(&folders[0]).join("vise.ini");
        fs::write(p, "edited").unwrap();
        tx::backups(&t.0, true).unwrap();
        let kept = recovered(&t.0);
        assert_eq!(kept.len(), 1);
        assert_eq!(
            fs::read(t.join(&kept[0]).join("vise.ini")).unwrap(),
            b"edited"
        );
    }
    #[test]
    fn r5_prompt_scope() {
        let t = TempDir::new("prompt").unwrap();
        let d = Dirs::new(&t.0);
        let live = Installed::from([(ACTIVE[0].to_owned(), digest(b"custom"))]);
        let mut calls = 0;
        for _ in 0..2 {
            let _session = prompt_session();
            for _ in 0..3 {
                crate::i18n::with_english(|| {
                    review_foreign(&d, &live, |_| {
                        calls += 1;
                        Ok(false)
                    })
                    .unwrap()
                });
            }
        }
        assert_eq!(calls, 2);
    }
    #[test]
    fn r5_legacy_and_partial_cache() {
        let t = TempDir::new("repair").unwrap();
        let d = Dirs::new(&t.0);
        for n in ACTIVE {
            for dir in [t.join("vise"), d.bin.clone(), t.join("verified")] {
                let p = dir.join(n);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, "future").unwrap();
            }
        }
        fs::write(t.join("vise/version.txt"), "v9.0.0\r\n").unwrap();
        verify_legacy(&d, &AtomicBool::new(false), |tag| {
            assert_eq!(tag, "v9.0.0");
            put_vise(&t.join("verified"), &d, tag).unwrap();
        });
        assert!(complete_cache(&d));
        assert!(
            prepare_with(&d, "On", false, false, false)
                .unwrap()
                .warnings
                .is_empty()
        );
        assert!(snapshot(&d).unwrap().is_empty());
        fs::write(t.join("vise/vise_core.dll"), "interrupted").unwrap();
        fs::write(t.join("vise/version.txt"), "v9.1.0").unwrap();
        assert!(!complete_cache(&d));
        for n in ACTIVE {
            fs::write(t.join("verified").join(n), "current").unwrap();
        }
        put_vise(&t.join("verified"), &d, "v9.2.0").unwrap();
        prepare_with(&d, "On", true, false, false).unwrap();
        for n in ACTIVE {
            assert_eq!(fs::read(d.bin.join(n)).unwrap(), b"current");
        }
    }
    #[test]
    fn r5_bundle_data() {
        let t = TempDir::new("data").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(&d.bin).unwrap();
        let p = d.bin.join("vise-bundle.json");
        fs::write(&p, "edit").unwrap();
        assert!(
            prepare_with(&d, "On", true, true, false)
                .unwrap()
                .warnings
                .is_empty()
        );
        assert_eq!(fs::read(&p).unwrap(), b"edit");
        for n in ACTIVE {
            let q = t.join("src").join(n);
            fs::create_dir_all(q.parent().unwrap()).unwrap();
            fs::write(q, "new").unwrap();
        }
        put_vise(&t.join("src"), &d, "new").unwrap();
        prepare_with(&d, "On", true, false, false).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"new");
        assert_eq!(fs::read(t.join(&recovered(&t.0)[0])).unwrap(), b"edit");
    }
    #[cfg(windows)]
    #[test]
    fn r5_long_aside() {
        let t = TempDir::new("long").unwrap();
        let root = t.join("z".repeat(194 - t.0.to_string_lossy().len()));
        let d = Dirs::new(&root);
        fs::create_dir_all(&d.bin).unwrap();
        fs::write(d.bin.join(ACTIVE[0]), "custom").unwrap();
        review_foreign(&d, &snapshot(&d).unwrap(), |_| Ok(true)).unwrap();
        drop(tx::lock(&root).unwrap());
        assert_eq!(recovered(&root).len(), 1);
    }
    #[test]
    fn r4_download_repair_and_deactivate() {
        let t = TempDir::new("repair").unwrap();
        let d = Dirs::new(&t.0);
        let src = t.join("src");
        for tag in ["future", "newer"] {
            for n in ACTIVE {
                let p = src.join(n);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, tag).unwrap();
            }
            put_vise(&src, &d, tag).unwrap();
            prepare_with(&d, "On", true, false, false).unwrap();
            assert_eq!(
                fs::read(d.bin.join("vise-bundle.json")).unwrap(),
                tag.as_bytes()
            );
            assert!(installed(&d).unwrap().contains_key("vise-bundle.json"));
            let plugin = d.bin.join("plugins/vise-vfs.asi");
            fs::remove_file(&plugin).unwrap();
            assert!(
                prepare_with(&d, "On", true, false, false)
                    .unwrap()
                    .warnings
                    .is_empty()
            );
            assert_eq!(fs::read(plugin).unwrap(), tag.as_bytes());
        }
        prepare_with(&d, "On", true, true, false).unwrap();
        assert!(snapshot(&d).unwrap().is_empty());
    }
    #[cfg(windows)]
    #[test]
    fn r4_junction() {
        let t = TempDir::new("junction").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(&d.bin).unwrap();
        let outside = t.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("vise-menu.asi"), b"custom").unwrap();
        let link = d.bin.join("plugins");
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .status()
                .unwrap()
                .success()
        );
        for (on, multi) in [(true, false), (false, false), (true, true)] {
            let p = prepare_with(&d, "On", on, multi, false).unwrap();
            check_prepared(&d, &p).unwrap();
            assert!(p.warnings[0].contains("plugins"));
        }
        fs::remove_dir(link).unwrap();
        assert_eq!(fs::read(outside.join("vise-menu.asi")).unwrap(), b"custom");
    }
    #[test]
    fn r4_preflight() {
        let t = TempDir::new("choice").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(&d.bin).unwrap();
        fs::write(d.bin.join(ACTIVE[0]), b"custom").unwrap();
        let p = prepare_with(&d, "On", true, true, false).unwrap();
        assert!(
            p.warnings
                .iter()
                .any(|w| w.contains("multiplayer") && w.contains(ACTIVE[0]))
        );
        assert!(review_foreign(&d, &p.live, |_| Err("cancel".into())).is_err());
        assert!(d.bin.join(ACTIVE[0]).exists());
        review_foreign(&d, &p.live, |msg| {
            assert!(msg.contains(ACTIVE[0]));
            Ok(true)
        })
        .unwrap();
        let list = recovered(&d.root);
        assert_eq!(list.len(), 1);
        tx::backups(&d.root, true).unwrap();
        assert_eq!(fs::read(d.root.join(&list[0])).unwrap(), b"custom");
        assert!(!d.bin.join(ACTIVE[0]).exists());
    }
    #[test]
    fn r3_unknown_replacement_warns_in_every_mode() {
        for (menu, multi) in [(true, false), (false, false), (true, true)] {
            let t = TempDir::new("unknown").unwrap();
            let d = Dirs::new(&t.0);
            fs::create_dir_all(&d.bin).unwrap();
            let n = ACTIVE[0];
            fs::write(
                d.root.join(INSTALLED),
                serde_json::to_vec(&Installed::from([(n.to_owned(), digest(b"stock"))])).unwrap(),
            )
            .unwrap();
            fs::write(d.bin.join(n), b"custom").unwrap();
            for _ in 0..2 {
                let state = prepare_with(&d, "On", menu, multi, false).unwrap();
                check_prepared(&d, &state).unwrap();
                assert!(state.warnings.iter().any(|w| w.contains(n)));
                assert!(!installed(&d).unwrap().contains_key(n));
                assert_eq!(fs::read(d.bin.join(n)).unwrap(), b"custom");
            }
        }
    }
    #[test]
    fn r3_mixed_on_preserves_neighbors() {
        let t = TempDir::new("mixed").unwrap();
        let d = Dirs::new(&t.0);
        let mut prior = Installed::new();
        for n in ACTIVE {
            let p = d.bin.join(n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, n).unwrap();
            if n != ACTIVE[1] {
                prior.insert(n.into(), digest(n.as_bytes()));
            }
        }
        fs::write(d.root.join(INSTALLED), serde_json::to_vec(&prior).unwrap()).unwrap();
        let before = snapshot(&d).unwrap();
        let state = prepare_with(&d, "On", true, false, false).unwrap();
        assert_eq!(state.live, before);
        assert!(state.warnings[0].contains(ACTIVE[1]));
        assert_eq!(installed(&d).unwrap(), prior);
    }
    #[test]
    fn unavailable_and_unmanaged_do_not_gate_play() {
        let t = TempDir::new("optional").unwrap();
        let d = Dirs::new(&t.0);
        let p = prepare_with(&d, "Off", true, false, false).unwrap();
        assert_eq!(p.warnings, [tr!("start.vise_failed")]);
        assert!(last(&d.root).contains("off, verified"));
        check_prepared(&d, &p).unwrap();
        fs::create_dir_all(&d.bin).unwrap();
        fs::write(d.bin.join(ACTIVE[0]), b"foreign").unwrap();
        fs::write(d.root.join(LAST), b"foreign").unwrap();
        let p = prepare_with(&d, "Off", true, false, false).unwrap();
        assert_eq!(p.warnings.len(), 2);
        check_prepared(&d, &p).unwrap();
        assert_eq!(fs::read(d.bin.join(ACTIVE[0])).unwrap(), b"foreign");
        assert_eq!(fs::read(d.root.join(LAST)).unwrap(), b"foreign");
    }

    #[test]
    fn verify_live_even_offline_and_deactivate_without_cache() {
        let t = TempDir::new("vise-state").unwrap();
        let d = Dirs::new(&t.0);
        for n in ACTIVE {
            let p = d.root.join("vise").join(n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, n).unwrap();
        }
        put_vise(&d.root.join("vise"), &d, "test").unwrap();
        let prepared = prepare_with(&d, "On", true, false, false).unwrap();
        fs::rename(d.root.join("vise"), d.root.join("offline")).unwrap();
        configure_vise(&d, true, false).unwrap();
        let p = d.bin.join("vise_core.dll");
        fs::write(&p, "foreign").unwrap();
        assert!(check_prepared(&d, &prepared).is_err());
        let state = prepare_with(&d, "Off", true, true, false).unwrap();
        assert!(state.warnings[0].contains("vise_core.dll"));
        assert!(last(&d.root).contains("suppressed for multiplayer"));
        assert_eq!(fs::read(&p).unwrap(), b"foreign");
        fs::remove_file(&p).unwrap();
        assert!(configure_vise(&d, true, false).is_err());
        fs::rename(d.root.join("offline"), d.root.join("vise")).unwrap();
        configure_vise(&d, true, false).unwrap();
        fs::rename(d.root.join("vise"), d.root.join("offline")).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _locked = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&p)
                .unwrap();
            assert!(configure_vise(&d, false, false).is_err());
            assert!(d.bin.join("xinput1_4.dll").exists());
        }
        prepare_with(&d, "Off", true, true, false).unwrap();
        assert!(last(&d.root).contains("Runtime loaded unknown"));
        assert!(!p.exists());
        assert!(!d.bin.join("xinput1_4.dll").exists());
    }

    #[test]
    fn legacy_preserves_mixed_files() {
        let t = TempDir::new("legacy").unwrap();
        let d = Dirs::new(&t.join("install"));
        fs::create_dir_all(d.bin.join("menyooStuff")).unwrap();
        let dll = d.bin.join("dxgi.dll");
        fs::write(&dll, b"stock").unwrap();
        fs::write(d.bin.join("menyooStuff/jaxe-copy.txt"), fetch::sha256(&dll)).unwrap();
        fs::write(d.bin.join("menyooStuff/preset"), b"user").unwrap();
        remove_old_mods(&d).unwrap();
        assert!(!dll.exists());
        fs::write(&dll, b"foreign").unwrap();
        remove_old_mods(&d).unwrap();
        assert_eq!(fs::read(dll).unwrap(), b"foreign");
        assert_eq!(fs::read(d.bin.join("menyooStuff/preset")).unwrap(), b"user");
    }

    #[test]
    fn vise_sample_trainer_and_reminder_are_not_put_in_scripts() {
        let t = TempDir::new("addons-vise-scripts").unwrap();
        let (vise, bin) = (t.join("vise"), t.join("bin"));
        for f in [
            "vise_trainer.luau",
            "reminder.luau",
            "menu.luau",
            "examples/x.luau",
        ] {
            let p = vise.join("scripts").join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "vise").unwrap();
        }
        fs::create_dir_all(t.join("vise-scripts")).unwrap();
        fs::write(t.join("vise-scripts").join("mod.luau"), "bundled").unwrap();
        // What an earlier version put there, and the player's own edit of another script.
        let scripts = bin.join("scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join("vise_trainer.luau"), "old").unwrap();
        fs::write(scripts.join("menu.luau"), "mine").unwrap();
        fs::write(scripts.join("own.luau"), "mine").unwrap();
        let mut changes = vec![];
        defaults(&Dirs::new(&t.0), &mut changes).unwrap();
        tx::execute(&t.0, changes, "vise", || Ok(())).unwrap();
        let mut have: Vec<_> = fs::read_dir(&scripts)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        have.sort();
        assert_eq!(
            have,
            ["menu.luau", "mod.luau", "own.luau", "vise_trainer.luau"]
        );
        assert_eq!(
            fs::read_to_string(scripts.join("menu.luau")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn update_puts_the_fresh_sixm_dll_in_mods() {
        let t = TempDir::new("addons-sixmlive").unwrap();
        let d = Dirs::new(&t.0);
        let fresh = t.join("sixm").join("mods").join("sixm").join("sixm.dll");
        fs::create_dir_all(fresh.parent().unwrap()).unwrap();
        fs::write(&fresh, "new").unwrap();
        // Multiplayer never on: nothing is made in mods\.
        refresh_live_sixm(&d).unwrap();
        assert!(!t.join("mods").exists());
        // On before: its sixm.dll is replaced, nothing else there changes.
        let live = t.join("mods").join("sixm").join("sixm.dll");
        fs::create_dir_all(live.parent().unwrap()).unwrap();
        fs::write(&live, "old").unwrap();
        fs::write(live.with_file_name("sixm.ini"), "mine").unwrap();
        refresh_live_sixm(&d).unwrap();
        assert_eq!(fs::read_to_string(&live).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(live.with_file_name("sixm.ini")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn sixm_client_is_the_newest_release_with_sixm_dll() {
        let rel = |tag: &str, names: &[&str]| {
            let assets: Vec<_> = names
                .iter()
                .map(|n| serde_json::json!({ "name": n, "browser_download_url": format!("https://github.com/x/{tag}/{n}") }))
                .collect();
            serde_json::json!({ "tag_name": tag, "assets": assets })
        };
        let notes = rel("p11.92", &["notes.txt"]);
        let new = rel("p11.91", &["SHA256SUMS.txt", "sixm.dll", "sixm_host.dll"]);
        let old = rel("p11.34", &["sixm-standalone-p11.zip", "sixm.dll"]);
        let (client, dll) = sixm_client(&[&notes, &new, &old]).unwrap();
        assert_eq!(client["tag_name"], "p11.91");
        assert_eq!(dll.url, "https://github.com/x/p11.91/sixm.dll");
        assert!(sixm_client(&[&notes]).is_err());
        assert!(sixm_client(&[]).is_err());
    }

    #[test]
    fn sixm_swap_replaces_the_whole_tree_or_leaves_the_old_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("sixm-swap").unwrap();
        let (from, dir) = (t.join("x"), t.join("sixm"));
        fs::create_dir_all(from.join("sixm")).unwrap();
        fs::write(from.join("sixm_host.dll"), "new host").unwrap();
        fs::write(from.join("sixm").join("sixm.dll"), "new client").unwrap();
        let read = |p: &str| fs::read_to_string(dir.join("mods").join(p)).unwrap_or_default();
        let clean = || !dir.join("mods.new").exists() && !dir.join("mods.old").exists();

        // No sixm folder yet.
        sixm_swap(&from, &dir).unwrap();
        assert_eq!(
            (
                read("sixm_host.dll").as_str(),
                read("sixm/sixm.dll").as_str()
            ),
            ("new host", "new client")
        );
        assert!(clean());

        // An old tree, and what an earlier try left: all of it goes.
        fs::write(dir.join("mods").join("sixm_host.dll"), "old host").unwrap();
        fs::write(dir.join("mods").join("stale.dll"), "stale").unwrap();
        fs::create_dir_all(dir.join("mods.new")).unwrap();
        fs::write(dir.join("mods.new").join("half.dll"), "half").unwrap();
        fs::create_dir_all(dir.join("mods.old")).unwrap();
        sixm_swap(&from, &dir).unwrap();
        assert_eq!(read("sixm_host.dll"), "new host");
        assert!(!dir.join("mods").join("stale.dll").exists());
        assert!(!dir.join("mods").join("half.dll").exists());
        assert!(clean());

        // A swap cut short after the old tree was moved aside: that one is put back.
        fs::rename(dir.join("mods"), dir.join("mods.old")).unwrap();
        sixm_mend(&dir);
        assert_eq!(read("sixm_host.dll"), "new host");
        assert!(clean());
        // And never over a tree that is there.
        fs::create_dir_all(dir.join("mods.old")).unwrap();
        fs::write(dir.join("mods.old").join("sixm_host.dll"), "older").unwrap();
        sixm_mend(&dir);
        assert_eq!(read("sixm_host.dll"), "new host");

        // The old tree in use (a file of it held open, not shared): the swap fails and that tree stays whole.
        fs::write(dir.join("mods").join("sixm_host.dll"), "old host").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("mods").join("sixm_host.dll"))
            .unwrap();
        assert!(sixm_swap(&from, &dir).is_err());
        drop(held);
        assert_eq!(
            (
                read("sixm_host.dll").as_str(),
                read("sixm/sixm.dll").as_str()
            ),
            ("old host", "new client")
        );
        // And the next one goes through.
        sixm_swap(&from, &dir).unwrap();
        assert_eq!(read("sixm_host.dll"), "new host");
        assert!(clean());
    }

    #[test]
    fn sixm_files_are_checked_against_the_release() {
        let t = TempDir::new("sixm-check").unwrap();
        let f = t.join("sixm.dll");
        fs::write(&f, "abc").unwrap();
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let other = "0".repeat(64);
        // Nothing published: taken as it is (as before).
        assert!(check_sixm_file(&f, "sixm.dll", None, None).is_ok());
        assert!(check_sixm_file(&f, "sixm.dll", Some(sha), None).is_ok());
        assert!(check_sixm_file(&f, "sixm.dll", Some(&other), None).is_err());
        let sums = format!("{sha}  sixm.dll\n{other}  sixm_host.dll\n");
        assert!(check_sixm_file(&f, "sixm.dll", Some(sha), Some(&sums)).is_ok());
        assert!(check_sixm_file(&f, "sixm_host.dll", None, Some(&sums)).is_err());
        // A checksums file that does not name the file checks nothing more.
        assert!(check_sixm_file(&f, "other.zip", Some(sha), Some(&sums)).is_ok());
        // The API's digest of an asset.
        let rel = serde_json::json!({ "assets": [
            { "name": "sixm.dll", "browser_download_url": "https://github.com/x/sixm.dll", "digest": format!("sha256:{sha}") },
            { "name": "sixm_host.dll", "browser_download_url": "https://github.com/x/h.dll", "digest": "md5:00" },
        ] });
        let a = sixm_asset(&rel, &|n| n == "sixm.dll").unwrap();
        assert_eq!(a.sha.as_deref(), Some(sha));
        assert!(
            sixm_asset(&rel, &|n| n == "sixm_host.dll")
                .unwrap()
                .sha
                .is_none()
        );
        assert!(sixm_asset(&rel, &|n| n == "none").is_none());
    }

    #[test]
    fn only_a_verified_isolated_mfg_plugin_can_enable_asi_loading() {
        let t = TempDir::new("optiscaler-mfg").unwrap();
        let d = Dirs::new(&t.0);
        let src = d.root.join("optiscaler");
        let own = d.bin.join("OptiScaler");
        let dir = own.join("plugins");
        let from = src.join("plugins").join("MFGUnlocker.asi");
        let to = dir.join("MFGUnlocker.asi");
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        fs::create_dir_all(&dir).unwrap();
        assert!(!enable_mfg_unlocker(&src, &own, MFG_UNLOCKER_SHA).unwrap());
        fs::write(&from, b"fixture").unwrap();
        assert!(!enable_mfg_unlocker(&src, &own, MFG_UNLOCKER_SHA).unwrap());
        let sha = fetch::sha256(&from);
        fs::write(dir.join("user.ASI"), b"user").unwrap();
        assert!(!enable_mfg_unlocker(&src, &own, &sha).unwrap());
        assert!(!to.exists());
        fs::remove_file(dir.join("user.ASI")).unwrap();
        assert!(enable_mfg_unlocker(&src, &own, &sha).unwrap());
        assert_eq!(fs::read(&to).unwrap(), b"fixture");
        assert!(!enable_mfg_unlocker(&src, &own, &sha).unwrap());
    }

    #[test]
    fn launcher_only_stages_mfg_for_optiscaler_xefg_three_and_four() {
        let t = TempDir::new("optiscaler-modes").unwrap();
        let d = Dirs::new(&t.0);
        let src = d.root.join("optiscaler");
        let from = src.join("plugins").join("MFGUnlocker.asi");
        let to = d
            .bin
            .join("OptiScaler")
            .join("plugins")
            .join("MFGUnlocker.asi");
        fs::create_dir_all(&d.bin).unwrap();
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        fs::write(&from, b"fixture").unwrap();
        fs::write(src.join("OptiScaler.dll"), b"fixture").unwrap();
        fs::write(
            src.join("OptiScaler.ini"),
            "[Plugins]\nLoadAsiPlugins=auto\n[XeFG]\nInterpolationCount=auto\n",
        )
        .unwrap();
        let sha = fetch::sha256(&from);
        let ini = d.bin.join("OptiScaler.ini");
        for (mode, count, enabled) in [
            ("xefg", 3, true),
            ("anr", 3, false),
            ("xefg", 4, true),
            ("xefg", 2, false),
            ("xefg", 3, true),
        ] {
            let opti = Opti {
                mode: mode.into(),
                count,
                upscaler: "ffx".into(),
                fsr31: false,
            };
            assert_eq!(configure_optiscaler(&d, Some(&opti), &sha), OptiState::Ours);
            let text = fs::read_to_string(&ini).unwrap();
            assert!(text.contains(&format!("LoadAsiPlugins={enabled}")));
            assert_eq!(to.is_file(), enabled);
            if enabled {
                assert!(text.contains(&format!("InterpolationCount={}", count - 1)));
            }
        }
        assert_eq!(configure_optiscaler(&d, None, &sha), OptiState::Off);
        assert!(!to.exists() && !ini.exists());
    }

    #[test]
    fn old_mfg_unlocker_copy_goes_only_when_it_is_the_launchers() {
        let t = TempDir::new("addons-mfg").unwrap();
        let d = Dirs::new(&t.0);
        let plugins = d.bin.join("OptiScaler").join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        let asi = plugins.join("MFGUnlocker.asi");
        let mods = d.root.join("mods").join("MFGUnlocker.asi");
        fs::create_dir_all(mods.parent().unwrap()).unwrap();
        fs::write(&mods, b"x").unwrap();
        // Another file at that path (a player's own build) stays, at every start.
        fs::write(&asi, b"player's own").unwrap();
        assert_eq!(set_optiscaler(&d, None), OptiState::Off);
        assert!(asi.is_file() && mods.is_file());
        // The launcher's copy (here: a file whose hash is the one asked for) goes; mods\ is not looked at.
        fs::write(&asi, b"x").unwrap();
        let sha = fetch::sha256(&asi);
        remove_if_sha(&asi, &sha);
        assert!(!asi.exists());
        assert!(mods.is_file());
        assert!(plugins.is_dir());
    }

    #[test]
    fn opti_ini_sets_keys_in_their_section() {
        let text = "[FrameGen]\r\nEnabled=auto\r\nFGInput=auto\r\n[Menu]\r\nShortcutKey=auto\r\nEnabled=x\r\n";
        let set = vec![
            ("FrameGen", "Enabled", "true".to_owned()),
            ("Menu", "ShortcutKey", "0x24".to_owned()),
        ];
        let out = opti_ini(text, &set);
        assert_eq!(
            out,
            "[FrameGen]\r\nEnabled=true\r\nFGInput=auto\r\n[Menu]\r\nShortcutKey=0x24\r\nEnabled=x\r\n\r\n"
        );
    }

    #[test]
    fn vise_ini_keeps_a_key_in_any_case() {
        let t = "[vise]\r\nEnable_Overlay = false\r\nENABLE_LUAU_WATCH=false\r\n";
        assert_eq!(vise_ini(t), t);
    }

    #[test]
    fn vise_ini_adds_missing_keys() {
        assert_eq!(
            vise_ini("[vise]\r\nfoo = 1\r\nenable_overlay=false\r\n"),
            "[vise]\r\nenable_luau_watch = true\r\nfoo = 1\r\nenable_overlay=false\r\n"
        );
        assert_eq!(
            vise_ini("a=1"),
            "[vise]\r\nenable_luau_watch = true\r\nenable_overlay = true\r\na=1"
        );
    }
}

/// Every download for real, into a temporary install: `cargo test downloads -- --ignored`.
#[cfg(test)]
mod online {
    use super::*;

    #[test]
    #[ignore = "downloads the pinned XeSS SDK into a temporary directory"]
    fn xess_lifecycle() {
        let t = TempDir::new("xess-lifecycle").unwrap();
        let log = std::cell::RefCell::new(Vec::new());
        let report = |event| log.borrow_mut().push(event);
        let mut d = Dirs::new(&t.0);
        d.report = Some(&report);
        assert!(get_xess(&d));
        assert!(has_xess(&d));
        let events = log.take();
        assert_eq!(events[0].phase, "connecting");
        assert!(events.iter().all(|e| e.addon == "xess"));
        let check = events.iter().find(|e| e.phase == "verifying").unwrap();
        assert!(check.done > 0);
        if let Some(len) = check.total {
            assert_eq!(len, check.done);
        }
        assert_eq!(events.last().unwrap().phase, "installing");
        assert!(
            events
                .iter()
                .any(|e| e.phase == "downloading" && e.done == check.done)
        );
        eprintln!(
            "XeSS: {} events, {} bytes, total {:?}",
            events.len(),
            check.done,
            check.total
        );
        assert!(get_xess(&d));
        assert!(log.borrow().is_empty());
        crate::remove_addon::uninstall(&d, "xess").unwrap();
        assert!(!has_xess(&d));
        assert!(t.join(".vicity-removed").is_dir());
    }

    #[test]
    #[ignore = "downloads ~200 MB"]
    fn downloads() {
        let t = TempDir::new("dl").unwrap();
        let d = Dirs::new(&t.0);
        fs::create_dir_all(&d.bin).unwrap();
        assert!(get_ultrawide(&d, "3440x1440"), "ultrawide");
        let uw = fs::read_to_string(t.join("ultrawide").join("uw-options.ini")).unwrap();
        assert!(
            uw.contains("res_x = 3440") && uw.contains("auto_res = false"),
            "{uw}"
        );
        assert!(get_dlss(&d), "dlss");
        assert!(get_dlss(&d), "dlss again (present)");
        assert!(get_xess(&d), "xess");
        assert!(d.bin.join("xess").join("LICENSE-XeSS.txt").is_file());
        assert!(get_anr(&d), "anr");
        configure_vise(&d, true, true).unwrap();
        assert!(d.bin.join("xinput1_4.dll").is_file() && d.bin.join("vise_core.dll").is_file());
        assert!(
            fs::read_to_string(d.bin.join("vise.ini"))
                .unwrap()
                .contains("enable_overlay")
        );
        configure_vise(&d, false, true).unwrap();
        assert!(!d.bin.join("xinput1_4.dll").exists());
        assert!(set_sixm(&d, true), "sixm");
        assert!(t.join("mods").join("sixm_host.dll").is_file());
        assert!(!set_sixm(&d, false));
        assert!(!t.join("mods").join("sixm_host.dll").exists());
        eprintln!(
            "vise {} sixm {}",
            read_trim(&t.join("vise").join("version.txt")),
            read_trim(&t.join("sixm").join("version.txt"))
        );
    }

    /// sixm alone, for real (about 50 MB in all): `cargo test sixm_for_real -- --ignored --nocapture`. A fresh
    /// install gets the standalone package's tree (checked against its known SHA-256) and the newest client
    /// (checked against its release); on puts both where the engine and the host look for them. It takes sixm's
    /// newest release to be the same from start to end: one published in those seconds fails it.
    #[test]
    #[ignore = "downloads sixm"]
    fn sixm_for_real() {
        let t = TempDir::new("dl-sixm").unwrap();
        let d = Dirs::new(&t.0);
        assert_eq!(
            update_sixm(&d, true).as_deref().map(|v| !v.is_empty()),
            Ok(true)
        );
        let size = |p: PathBuf| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let host = size(t.join("mods").join("sixm_host.dll"));
        let client = size(t.join("mods").join("sixm").join("sixm.dll"));
        let freemode = size(t.join("mods").join("sixm").join("larp_freemode.dll"));
        assert!(
            host > 100_000 && client > 1_000_000 && freemode > 10_000,
            "host {host} client {client} freemode {freemode}"
        );
        eprintln!(
            "sixm {}: host {host} bytes, client {client} bytes",
            sixm_version(&d)
        );
        // Up to date: nothing is fetched again (a file put in the tree is still there).
        let mark = t.join("sixm").join("mods").join("mark.txt");
        fs::write(&mark, "mine").unwrap();
        assert!(fetch_sixm(&d, true).unwrap());
        assert!(mark.is_file());
        assert!(!t.join("sixm").join("mods.new").exists());
        assert!(!t.join("sixm").join("mods.old").exists());
        assert!(!set_sixm(&d, false));
        assert!(!t.join("mods").join("sixm_host.dll").exists());

        // The standalone package not to be had (an address with nothing behind it).
        let gone =
            format!("https://github.com/{SIXM_REPO}/releases/download/{SIXM_HOST_TAG}/none.zip");
        // An install on its tree does not need it: with an older client it gets the newest one, and its host
        // tree (and what else is in it) stays.
        let dll = t.join("sixm").join("mods").join("sixm").join("sixm.dll");
        fs::write(&dll, "old client").unwrap();
        fs::write(t.join("sixm").join("version.txt"), "p0").unwrap();
        assert!(fetch_sixm_with(&d, true, &gone).unwrap());
        assert_eq!(size(dll), client);
        assert!(mark.is_file() && sixm_standalone(&d));
        assert_eq!(
            size(t.join("sixm").join("mods").join("sixm_host.dll")),
            host
        );
        assert_ne!(sixm_version(&d), "p0");
        // No sixm yet: the newest release's own host, and no larp_freemode.dll.
        let t2 = TempDir::new("dl-sixm2").unwrap();
        let d2 = Dirs::new(&t2.0);
        assert!(fetch_sixm_with(&d2, false, &gone).unwrap());
        let mods2 = t2.join("sixm").join("mods");
        assert!(sixm_have(&d2) && !sixm_standalone(&d2));
        eprintln!(
            "the release's own host: {} bytes",
            size(mods2.join("sixm_host.dll"))
        );
        // Up to date it is left alone while the package is still not to be had; with an older client it takes
        // the release's own host again; and it is moved to the standalone tree once that can be had.
        fs::write(mods2.join("mark.txt"), "mine").unwrap();
        assert!(fetch_sixm_with(&d2, true, &gone).unwrap());
        assert!(mods2.join("mark.txt").is_file());
        fs::write(t2.join("sixm").join("version.txt"), "p0").unwrap();
        assert!(fetch_sixm_with(&d2, true, &gone).unwrap());
        assert!(sixm_have(&d2) && !sixm_standalone(&d2) && !mods2.join("mark.txt").exists());
        assert_ne!(sixm_version(&d2), "p0");
        fs::write(mods2.join("mark.txt"), "mine").unwrap();
        assert!(fetch_sixm(&d2, true).unwrap());
        assert!(sixm_standalone(&d2) && !mods2.join("mark.txt").exists());
        assert_eq!(size(mods2.join("sixm_host.dll")), host);
    }
}
