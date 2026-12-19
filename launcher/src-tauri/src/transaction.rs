//! One published directory is the undo log. Renaming it commits the entire set.
//! Numbered slots are never reused. Recovery moves bytes back, never unlinks a live file.
use crate::i18n::tr;
use crate::{fetch::sha256, mods::rename_new};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
const PENDING: &str = ".vicity-pending";

fn exclusive(root: &Path) -> Result<File, String> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".vicity-install.lock"))
        .map_err(|e| e.to_string())?;
    f.try_lock()
        .map_err(|e| tr!("transaction.close_other_launchers_and_retry", e = e))?;
    Ok(f)
}
pub fn lock(root: &Path) -> Result<File, String> {
    let f = exclusive(root)?;
    if root.join(PENDING).try_exists().map_err(|e| e.to_string())? {
        #[cfg(not(test))]
        if crate::game::running() {
            return Err(tr!("transaction.close_the_game_to_restore_the"));
        }
        recover(root).map_err(|e| tr!("transaction.cannot_restore_vicity_pending_close", e = e))?;
    }
    Ok(f)
}

pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

pub fn hash(p: &Path) -> io::Result<String> {
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
        Ok(m) if m.is_file() && !linked(&m) => {
            let h = sha256(p);
            if !h.is_empty() {
                Ok(h)
            } else {
                Err(io::Error::other(tr!(
                    "transaction.cannot_read_path",
                    path = p.display()
                )))
            }
        }
        _ => Err(io::Error::other(tr!(
            "transaction.expected_a_regular_file_path",
            path = p.display()
        ))),
    }
}
fn linked(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 1024 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}
pub fn checked(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut p = if rel.starts_with(".vicity-recovered") {
        root.canonicalize().unwrap_or_else(|_| root.to_owned())
    } else {
        root.to_owned()
    };
    for c in rel.components() {
        let std::path::Component::Normal(n) = c else {
            return Err(io::Error::other(tr!("transaction.unsafe_package_path")));
        };
        if crate::update::entry_path(&n.to_string_lossy()).is_err() {
            return Err(io::Error::other(tr!("transaction.invalid_package_name")));
        }
        p.push(n);
        #[cfg(windows)]
        use std::os::windows::ffi::OsStrExt;
        #[cfg(windows)]
        if p.as_os_str().encode_wide().count() >= 248
            && !matches!(p.components().next(),Some(std::path::Component::Prefix(prefix)) if prefix.kind().is_verbatim())
        {
            return Err(io::Error::other(tr!("txn.long", path = p.display())));
        }
        match fs::symlink_metadata(&p) {
            Ok(m) if linked(&m) => {
                return Err(io::Error::other(tr!(
                    "transaction.linked_path_path",
                    path = p.display()
                )));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
    }
    Ok(p)
}
#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    old: String,
    new: String,
    #[serde(default)]
    moved_from: Option<PathBuf>,
    #[serde(default)]
    group: String,
}
pub enum Source {
    Bytes(Vec<u8>),
    Copy(PathBuf, String),
    Move(PathBuf, String),
}
pub type Operation = (PathBuf, String, Option<Source>);
pub type Change = (PathBuf, String, Option<Vec<u8>>);
fn write(p: &Path, b: &[u8]) -> io::Result<()> {
    let mut f = File::create_new(p)?;
    f.write_all(b)?;
    f.sync_all()
}
fn unique(root: &Path) -> PathBuf {
    root.join(format!(
        ".vicity-backup-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}
fn verify(p: &Path, h: &str) -> io::Result<()> {
    if hash(p)? != h {
        return Err(io::Error::other(tr!(
            "transaction.path_changed_check_it_before",
            path = p.display()
        )));
    }
    Ok(())
}
pub fn budget() -> u64 {
    std::env::var("VICITY_MOD_BACKUP_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(10240)
        .saturating_mul(1 << 20)
}
pub fn apply(root: &Path, changes: Vec<Change>) -> io::Result<PathBuf> {
    run(root, changes, || Ok(()))
}
pub(crate) fn run(
    root: &Path,
    changes: Vec<Change>,
    step: impl FnMut() -> io::Result<()>,
) -> io::Result<PathBuf> {
    let ops: Vec<_> = changes
        .into_iter()
        .map(|(p, h, b)| (p, h, b.map(Source::Bytes)))
        .collect();
    let group = ops_group(&ops);
    execute(root, ops, &group, step)
}
fn ops_group(ops: &[Operation]) -> String {
    ops.first()
        .map(|o| format!("receipt:{}", o.0.display()))
        .unwrap_or_default()
}
pub fn execute(
    root: &Path,
    changes: Vec<Operation>,
    group: &str,
    mut step: impl FnMut() -> io::Result<()>,
) -> io::Result<PathBuf> {
    for (path, _, data) in &changes {
        checked(root, path)?;
        if let Some(Source::Move(from, _)) = data {
            checked(root, from)?;
        }
    }
    let committed = unique(root);
    let tmp = committed.with_extension("stage");
    fs::create_dir(&tmp)?;
    // Describe every slot before streaming. A complete staged file from
    // an interrupted copy can be identified by the same retention pass.
    let entries: Vec<_> = changes
        .iter()
        .map(|(path, old, data)| {
            let (new, moved_from) = match data {
                Some(Source::Move(from, h)) => (h.clone(), Some(from.clone())),
                Some(Source::Copy(_, h)) => (h.clone(), None),
                Some(Source::Bytes(b)) => (digest(b), None),
                None => (String::new(), None),
            };
            Entry {
                path: path.clone(),
                old: old.clone(),
                new,
                moved_from,
                group: group.into(),
            }
        })
        .collect();
    write(&tmp.join("undo.json"), &serde_json::to_vec(&entries)?)?;
    for (i, (_, _, data)) in changes.into_iter().enumerate() {
        let slot = tmp.join(format!("new{i}"));
        match data {
            Some(Source::Copy(from, h)) => {
                let mut out = File::create_new(&slot)?;
                let copied =
                    io::copy(&mut File::open(from)?, &mut out).and_then(|_| out.sync_all());
                drop(out);
                if let Err(e) = copied {
                    let _ = fs::remove_file(slot);
                    return Err(e);
                }
                if let Err(e) = verify(&slot, &h) {
                    // Private, newly created staging slot, never published.
                    let _ = fs::remove_file(slot);
                    return Err(e);
                }
            }
            Some(Source::Bytes(b)) => write(&slot, &b)?,
            _ => (),
        }
    }
    step()?;
    let dir = root.join(PENDING);
    rename_new(&tmp, &dir)?;
    let result: io::Result<PathBuf> = (|| {
        step()?;
        #[cfg(not(test))]
        if crate::game::running() {
            return Err(io::Error::other(tr!(
                "transaction.close_the_game_and_retry"
            )));
        }
        for (i, e) in entries.iter().enumerate() {
            let p = checked(root, &e.path)?;
            verify(&p, &e.old)?;
            if !e.old.is_empty() {
                let backup = dir.join(format!("old{i}"));
                rename_new(&p, &backup).map_err(|err| {
                    io::Error::other(tr!(
                        "transaction.cannot_move_path_err",
                        err = err,
                        path = p.display()
                    ))
                })?;
                step()?;
                verify(&backup, &e.old)?;
            }
            if !e.new.is_empty() {
                fs::create_dir_all(p.parent().unwrap())?;
                let source = if let Some(rel) = &e.moved_from {
                    let from = checked(root, rel)?;
                    verify(&from, &e.new)?;
                    from
                } else {
                    dir.join(format!("new{i}"))
                };
                rename_new(&source, &p).map_err(|err| {
                    io::Error::other(tr!(
                        "transaction.cannot_install_path_err",
                        err = err,
                        path = p.display()
                    ))
                })?;
                step()?;
            }
        }
        for e in &entries {
            verify(&checked(root, &e.path)?, &e.new)?;
        }
        step()?;
        rename_new(&dir, &committed)?;
        if group != "remove" {
            let _ = backups(root, false);
        }
        Ok(committed)
    })();
    result.map_err(|e| match recover(root) {
        Ok(()) => io::Error::other(tr!("transaction.e_restored_previous_version", e = e)),
        Err(why) => io::Error::other(tr!(
            "transaction.e_close_programs_and_check",
            e = e,
            why = why
        )),
    })
}
fn recover(root: &Path) -> io::Result<()> {
    undo(root, || Ok(()))
}
fn undo(root: &Path, mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let dir = checked(root, Path::new(PENDING))?;
    if !dir.try_exists()? {
        return Ok(());
    }
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(dir.join("undo.json"))?)?;
    let mut error = None;
    for (i, e) in entries.iter().enumerate().rev() {
        let mut undo = || -> io::Result<()> {
            let backup = dir.join(format!("old{i}"));
            let slot = if let Some(from) = &e.moved_from {
                checked(root, from)?
            } else {
                dir.join(format!("new{i}"))
            };
            // Older launchers could publish a journal before checking the destination.
            if !backup.try_exists()? && (slot.try_exists()? || e.new.is_empty()) {
                return Ok(());
            }
            let p = checked(root, &e.path)?;
            // Forced restore moves the replacement to edited{i}, not new{i}.
            // A crash between restoring old{i} and closing the journal leaves
            // both numbered slots absent but the original bytes already live.
            if !e.old.is_empty()
                && !backup.try_exists()?
                && !slot.try_exists()?
                && hash(&p)? == e.old
            {
                return Ok(());
            }
            if !e.new.is_empty() && !slot.try_exists()? && p.try_exists()? {
                verify(&p, &e.new)?;
                rename_new(&p, &slot)?;
                step()?;
            }
            if backup.try_exists()? {
                verify(&backup, &e.old)?;
                rename_new(&backup, &p).map_err(|err| {
                    io::Error::other(tr!(
                        "transaction.cannot_restore_path_err",
                        err = err,
                        path = p.display()
                    ))
                })?;
                step()?;
            }
            Ok(())
        };
        if let Err(e) = undo() {
            error = Some(e)
        }
    }
    if let Some(e) = error {
        return Err(e);
    }
    let displaced = (0..entries.len()).any(|i| dir.join(format!("edited{i}")).exists());
    close_journal(root, &dir, displaced)
}

fn close_journal(root: &Path, dir: &Path, kept: bool) -> io::Result<()> {
    let mut target = unique(root);
    if kept {
        target.set_extension("kept");
    }
    rename_new(dir, &target)?;
    let _ = backups(root, false);
    Ok(())
}

/// Only journaled slots still matching the recorded bytes are disposable.
/// Recovery folders share the same budget. Move displaced edits out before pruning.
pub fn backups(root: &Path, clear: bool) -> io::Result<u64> {
    let mut dirs = vec![];
    for item in fs::read_dir(root)? {
        let item = item?;
        if item
            .file_name()
            .to_string_lossy()
            .strip_prefix(".vicity-backup-")
            .is_some_and(|s| {
                s.strip_suffix(".kept")
                    .or_else(|| s.strip_suffix(".stage"))
                    .unwrap_or(s)
                    .parse::<u128>()
                    .is_ok()
            })
            && !linked(&fs::symlink_metadata(item.path())?)
        {
            dirs.push(item.path());
        }
    }
    dirs.sort();
    let mut counts = std::collections::HashMap::new();
    let mut used = 0;
    let cap = budget();
    for dir in dirs.into_iter().rev() {
        let staging = dir.extension().is_some_and(|x| x == "stage");
        let journal = dir.join("undo.json");
        if staging && !journal.try_exists()? {
            if dir.is_dir() && fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
            continue;
        }
        let Some(entries) = fs::read(&journal)
            .ok()
            .and_then(|v| serde_json::from_slice::<Vec<Entry>>(&v).ok())
        else {
            continue;
        };
        let mut slots = vec![];
        let mut bytes = 0;
        for (i, e) in entries.iter().enumerate() {
            let edited = dir.join(format!("edited{i}"));
            if edited.try_exists()? {
                bytes += fs::symlink_metadata(&edited)?.len();
                slots.push((edited, None, &e.path));
            }
            for (kind, h) in [("old", &e.old), ("new", &e.new)] {
                let p = dir.join(format!("{kind}{i}"));
                if staging
                    && kind == "new"
                    && !h.is_empty()
                    && e.moved_from.is_none()
                    && fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && !linked(&m))
                {
                    // A private copy may be incomplete. No live bytes have moved yet.
                    fs::remove_file(p)?;
                    continue;
                }
                if !h.is_empty() && p.try_exists()? {
                    bytes += fs::symlink_metadata(&p)?.len();
                    slots.push((p, Some(h), &e.path));
                }
            }
        }
        let count = counts
            .entry(entries.first().map(|e| e.group.clone()).unwrap_or_default())
            .or_insert(0);
        if staging || clear || *count >= 3 || used + bytes > cap || bytes == 0 {
            for (p, h, original) in slots {
                if h.is_some() && hash(&p).as_ref().ok() == h {
                    fs::remove_file(p)?;
                } else {
                    // These are user bytes. Preserve their original path in
                    // a separate folder outside the disposable backup set.
                    let name = p.file_name().unwrap().to_string_lossy();
                    let rel = Path::new(".vicity-recovered")
                        .join(dir.file_name().unwrap())
                        .join(name.as_ref())
                        .join(original);
                    // Canonicalization supplies the extended Windows prefix for recovery paths.
                    let dest = checked(root, &rel)?;
                    fs::create_dir_all(dest.parent().unwrap())?;
                    rename_new(&p, &dest)?;
                }
            }
            if journal.is_file() && fs::read_dir(&dir)?.count() == 1 {
                fs::remove_file(journal)?;
                fs::remove_dir(dir)?;
            }
        } else {
            *count += 1;
            used += bytes;
        }
    }
    prune_cache(root, clear, used, cap)
}

pub const CACHE_INDEX: &str = ".vicity-cache.json";

// Cache backups share the global byte limit and form one retention group.
// Never discard live VISE recovery copies, unknown legacy bytes or later edits.
fn cache_files(dir: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    let mut pending = vec![dir.to_owned()];
    let mut files = vec![];
    while let Some(folder) = pending.pop() {
        for e in fs::read_dir(folder)? {
            let path = e?.path();
            let rel = path.strip_prefix(dir).unwrap();
            let meta = fs::symlink_metadata(checked(dir, rel)?)?;
            if meta.is_dir() {
                pending.push(path)
            } else if meta.is_file() && rel != Path::new(CACHE_INDEX) {
                files.push((rel.to_owned(), meta.len()))
            }
        }
    }
    Ok(files)
}

fn prune_cache(root: &Path, clear: bool, mut used: u64, cap: u64) -> io::Result<u64> {
    let Ok(parent) = checked(root, Path::new(".vicity-recovered")) else {
        return Ok(used);
    };
    if !parent.try_exists()? {
        return Ok(used);
    }
    let mut dirs = vec![];
    for e in fs::read_dir(&parent)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("cache-")
            && e.file_type()?.is_dir()
            && !linked(&fs::symlink_metadata(e.path())?)
        {
            dirs.push((e.metadata()?.modified()?, name, e.path()));
        }
    }
    dirs.sort();
    let mut count = 0;
    for (_, name, dir) in dirs.into_iter().rev() {
        let index = dir.join(CACHE_INDEX);
        let Ok(files) = cache_files(&dir) else {
            continue;
        };
        let bytes = files.iter().map(|(_, size)| size).sum::<u64>();
        if !clear && bytes > 0 && count < 3 && bytes <= cap.saturating_sub(used) {
            used += bytes;
            count += 1;
            continue;
        }
        let saved = checked(&dir, Path::new(CACHE_INDEX))
            .ok()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| {
                serde_json::from_slice::<std::collections::BTreeMap<String, String>>(&b).ok()
            });
        if let Some(saved) = saved {
            for (relative, _) in files {
                let key = relative.to_string_lossy().replace('\\', "/");
                let Some(h) = saved.get(&key) else { continue };
                let p = checked(&dir, &relative)?;
                if hash(&p)?.as_str() != h {
                    continue;
                }
                fs::remove_file(&p)?;
                for ancestor in p.ancestors().skip(1) {
                    if ancestor == dir || fs::remove_dir(ancestor).is_err() {
                        break;
                    }
                }
            }
            fs::remove_file(index)?;
        }
        if fs::read_dir(&dir)?.next().is_none() {
            fs::remove_dir(dir)?;
        } else {
            rename_new(&dir, &parent.join(format!("saved-{name}")))?;
        }
    }
    Ok(used)
}

pub type Review = std::collections::BTreeMap<PathBuf, String>;
pub fn review(root: &Path) -> io::Result<Review> {
    let dir = checked(root, Path::new(PENDING))?;
    let mut files = Review::new();
    if !dir.try_exists()? {
        return Ok(files);
    }
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(dir.join("undo.json"))?)?;
    for (i, e) in entries.into_iter().enumerate() {
        let changed = if let Some(source) = &e.moved_from {
            !checked(root, source)?.try_exists()?
        } else {
            dir.join(format!("old{i}")).try_exists()?
                || (e.old.is_empty()
                    && !e.new.is_empty()
                    && !dir.join(format!("new{i}")).try_exists()?)
        };
        if !changed {
            continue;
        }
        for rel in std::iter::once(e.path).chain(e.moved_from) {
            let h = hash(&checked(root, &rel)?)?;
            files.insert(rel, h);
        }
    }
    Ok(files)
}
pub fn resolve(root: &Path, shown: Review, restore: bool) -> Result<(), String> {
    let _guard = exclusive(root)?;
    #[cfg(not(test))]
    if crate::game::running() {
        return Err(tr!("transaction.close_the_game_and_retry"));
    }
    (|| -> io::Result<()> {
        let dir = checked(root, Path::new(PENDING))?;
        if !dir.try_exists()? {
            return Ok(());
        }
        if (restore && shown.is_empty()) || shown != review(root)? {
            return Err(io::Error::other(tr!(
                "mods.files_changed_review_the_package_again"
            )));
        }
        if restore {
            let entries: Vec<Entry> = serde_json::from_slice(&fs::read(dir.join("undo.json"))?)?;
            for (i, e) in entries.iter().enumerate().rev() {
                let dest = checked(root, &e.path)?;
                let backup = dir.join(format!("old{i}"));
                let slot = dir.join(format!("new{i}"));
                let displaced = dir.join(format!("edited{i}"));
                if let Some(from) = &e.moved_from {
                    let original = checked(root, from)?;
                    if !original.try_exists()? && dest.try_exists()? {
                        let h = shown.get(&e.path).ok_or_else(|| {
                            io::Error::other(tr!("mods.files_changed_review_the_package_again"))
                        })?;
                        verify(&dest, h)?;
                        rename_new(&dest, &original)?;
                    }
                    continue;
                }
                if backup.try_exists()?
                    || (!e.new.is_empty() && !slot.try_exists()? && e.old.is_empty())
                {
                    if dest.try_exists()? {
                        let h = shown.get(&e.path).ok_or_else(|| {
                            io::Error::other(tr!("mods.files_changed_review_the_package_again"))
                        })?;
                        verify(&dest, h)?;
                        rename_new(&dest, &displaced)?;
                    }
                    if backup.try_exists()? {
                        verify(&backup, &e.old)?;
                        rename_new(&backup, &dest)?;
                    }
                }
            }
        }
        close_journal(root, &dir, true)
    })()
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolve_edited_and_restart_during_undo() {
        for mode in 0..3 {
            let t = crate::fetch::TempDir::new("undo-choice").unwrap();
            let root = &t.0;
            let p = root.join("A.ini");
            write(&p, b"old").unwrap();
            let changes = vec![("A.ini".into(), hash(&p).unwrap(), Some(b"new".to_vec()))];
            let crash = std::panic::catch_unwind(|| {
                let mut i = 0;
                run(root, changes, || {
                    i += 1;
                    assert_ne!(i, 4);
                    Ok(())
                })
            });
            assert!(crash.is_err());
            if mode == 0 {
                assert!(std::panic::catch_unwind(|| undo(root, || panic!())).is_err());
                recover(root).unwrap();
            } else {
                fs::write(&p, b"edit").unwrap();
                assert!(recover(root).is_err());
                let shown = review(root).unwrap();
                fs::write(&p, b"later").unwrap();
                assert!(resolve(root, shown, true).is_err());
                resolve(root, review(root).unwrap(), mode == 2).unwrap();
            }
            let _lock = lock(root).unwrap();
            assert_eq!(
                fs::read(&p).unwrap(),
                if mode == 1 { &b"later"[..] } else { b"old" }
            );
        }
    }
    #[test]
    fn r3_resume_after_final_restore() {
        let t = crate::fetch::TempDir::new("resume").unwrap();
        let root = &t.0;
        let p = t.join("A.ini");
        write(&p, b"old").unwrap();
        let changes = vec![("A.ini".into(), hash(&p).unwrap(), Some(b"new".to_vec()))];
        let crash = std::panic::catch_unwind(|| {
            let mut i = 0;
            run(root, changes, || {
                i += 1;
                assert_ne!(i, 4);
                Ok(())
            })
        });
        assert!(crash.is_err());
        let dir = t.join(PENDING);
        fs::write(&p, b"edited").unwrap();
        rename_new(&p, &dir.join("edited0")).unwrap();
        rename_new(&dir.join("old0"), &p).unwrap();
        assert!(review(root).unwrap().is_empty());
        for _ in 0..2 {
            drop(lock(root).unwrap());
        }
        assert_eq!(fs::read(p).unwrap(), b"old");
        assert!(!dir.exists());
        assert_eq!(backups(root, false).unwrap(), 6);
        assert_eq!(backups(root, true).unwrap(), 0);
        let saved = fs::read_dir(t.join(".vicity-recovered"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(saved.join("edited0/A.ini")).unwrap(), b"edited");
    }
    #[test]
    fn r3_defaults_are_not_backups() {
        let t = crate::fetch::TempDir::new("defaults").unwrap();
        let n = ".vicity-defaults/mod/hash/file.ini";
        apply(
            &t.0,
            vec![(n.into(), String::new(), Some(b"default".to_vec()))],
        )
        .unwrap();
        backups(&t.0, true).unwrap();
        assert_eq!(fs::read(t.join(n)).unwrap(), b"default");
    }
    #[test]
    fn r3_kept_slots_count_and_clean() {
        let t = crate::fetch::TempDir::new("kept").unwrap();
        let p = t.join("A");
        write(&p, b"old").unwrap();
        let dir = apply(
            &t.0,
            vec![("A".into(), hash(&p).unwrap(), Some(b"new".to_vec()))],
        )
        .unwrap();
        let kept = dir.with_extension("kept");
        rename_new(&dir, &kept).unwrap();
        assert_eq!(backups(&t.0, false).unwrap(), 3);
        assert_eq!(backups(&t.0, true).unwrap(), 0);
        assert!(!kept.exists());
    }
    #[cfg(windows)]
    #[test]
    fn r3_utf16_paths() {
        let t = crate::fetch::TempDir::new("paths").unwrap();
        assert!(checked(&t.0, Path::new(&"界".repeat(90))).is_ok());
        assert!(checked(&t.0, Path::new(&"😀".repeat(124))).is_err());
    }
    #[test]
    fn recovery_with_long_original_and_failed_stage() {
        let t = crate::fetch::TempDir::new("long").unwrap();
        let root = &t.0;
        let n = "a".repeat(231 - root.to_string_lossy().len());
        let p = t.join(&n);
        write(&p, b"old").unwrap();
        let dir = apply(
            root,
            vec![(n.clone().into(), hash(&p).unwrap(), Some(b"new".to_vec()))],
        )
        .unwrap();
        write(&dir.join("edited0"), b"edited").unwrap();
        assert!(
            execute(
                root,
                vec![
                    ("B".into(), String::new(), Some(Source::Bytes(vec![1]))),
                    (
                        "C".into(),
                        String::new(),
                        Some(Source::Copy(t.join("missing"), "bad".into()))
                    )
                ],
                "group",
                || Ok(())
            )
            .is_err()
        );
        assert_eq!(backups(root, false).unwrap(), 9);
        assert_eq!(backups(root, true).unwrap(), 0);
        assert_eq!(
            fs::read(
                root.canonicalize()
                    .unwrap()
                    .join(".vicity-recovered")
                    .join(dir.file_name().unwrap())
                    .join("edited0")
                    .join(n)
            )
            .unwrap(),
            b"edited"
        );
    }
    #[test]
    fn receipts_do_not_expire_binary_backups() {
        let t = crate::fetch::TempDir::new("receipts").unwrap();
        write(&t.join("binary"), b"old").unwrap();
        let dir = execute(
            &t.0,
            vec![("binary".into(), digest(b"old"), None)],
            "vise",
            || Ok(()),
        )
        .unwrap();
        for n in 0..6 {
            apply(
                &t.0,
                vec![(
                    "receipt".into(),
                    hash(&t.join("receipt")).unwrap(),
                    Some(vec![n]),
                )],
            )
            .unwrap();
        }
        assert_eq!(fs::read(dir.join("old0")).unwrap(), b"old");
    }
    #[test]
    fn r6_cache_shares_byte_limit() {
        let t = crate::fetch::TempDir::new("budget").unwrap();
        let dir = t.join(".vicity-recovered/cache-10");
        fs::create_dir_all(&dir).unwrap();
        write(&dir.join("file"), b"1234").unwrap();
        write(
            &dir.join(CACHE_INDEX),
            serde_json::to_string(&serde_json::json!({"file":digest(b"1234")}))
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(prune_cache(&t.0, false, 3, 7).unwrap(), 7);
        assert_eq!(prune_cache(&t.0, false, 4, 7).unwrap(), 4);
        assert!(!dir.exists());
    }
    #[test]
    fn r5_stage_and_path() {
        let t = crate::fetch::TempDir::new("stage").unwrap();
        let root = &t.0;
        let empty = t.join(".vicity-backup-1.stage");
        fs::create_dir(&empty).unwrap();
        let _ = run(
            root,
            vec![("a".into(), String::new(), Some(vec![1, 2]))],
            || Err(io::Error::other("stop")),
        );
        let stage = fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.join("new0").exists())
            .unwrap();
        fs::write(stage.join("new0"), [1]).unwrap();
        backups(root, false).unwrap();
        assert!(!empty.exists());
        // Replay an old journal whose destination exceeded the Windows limit.
        let pending = root.join(PENDING);
        fs::create_dir(&pending).unwrap();
        let entry = Entry {
            path: "x".repeat(270).into(),
            old: String::new(),
            new: digest(b"x"),
            moved_from: None,
            group: "test".into(),
        };
        write(
            &pending.join("undo.json"),
            &serde_json::to_vec(&[entry]).unwrap(),
        )
        .unwrap();
        write(&pending.join("new0"), b"x").unwrap();
        drop(lock(root).unwrap());
        assert!(!pending.exists());
        assert!(!t.join(".vicity-recovered").exists());
        assert!(
            apply(
                root,
                vec![("a".repeat(270).into(), String::new(), Some(vec![1]))]
            )
            .is_err()
        );
        drop(lock(root).unwrap());
        assert!(!t.join(PENDING).exists());
    }
    #[test]
    fn retention() {
        let t = crate::fetch::TempDir::new("retention").unwrap();
        let p = t.join("A");
        for i in 0..6 {
            apply(&t.0, vec![("A".into(), hash(&p).unwrap(), Some(vec![i]))]).unwrap();
        }
        assert_eq!(backups(&t.0, false).unwrap(), 3);
        assert_eq!(backups(&t.0, true).unwrap(), 0);
        assert_eq!(fs::read(p).unwrap(), [5]);
    }
    #[test]
    fn failed_second_write_and_external_edit() {
        for edit in [false, true] {
            let t = crate::fetch::TempDir::new("fail").unwrap();
            let root = t.join("install");
            fs::create_dir(&root).unwrap();
            let mut changes = vec![];
            for n in ["A.dll", "B.ini"] {
                let p = root.join(n);
                write(&p, b"old").unwrap();
                changes.push((n.into(), hash(&p).unwrap(), Some(b"new".to_vec())));
            }
            let _guard = lock(&root).unwrap();
            assert!(lock(&root).is_err());
            let mut i = 0;
            let e = run(&root, changes, || {
                i += 1;
                if i == 5 {
                    if edit {
                        fs::write(root.join("A.dll"), b"own")?;
                    }
                    return Err(io::Error::other("write refused"));
                }
                Ok(())
            })
            .unwrap_err();
            assert_eq!(fs::read(root.join("B.ini")).unwrap(), b"old");
            assert_eq!(
                fs::read(root.join("A.dll")).unwrap(),
                if edit { b"own" } else { b"old" }
            );
            assert_eq!(e.to_string().contains("Restored previous"), !edit);
        }
    }
    #[test]
    fn restart_at_every_boundary() {
        for stop in 1..=9 {
            let t = crate::fetch::TempDir::new("undo").unwrap();
            let root = t.join("install");
            fs::create_dir(&root).unwrap();
            let mut changes = vec![];
            for n in ["A.dll", "B.ini", "receipt"] {
                let p = root.join(n);
                write(&p, b"old").unwrap();
                changes.push((n.into(), hash(&p).unwrap(), Some(b"new".to_vec())));
            }
            let crash = std::panic::catch_unwind(|| {
                let mut i = 0;
                run(&root, changes, || {
                    i += 1;
                    assert_ne!(i, stop);
                    Ok(())
                })
            });
            assert!(crash.is_err());
            recover(&root).unwrap();
            recover(&root).unwrap();
            for n in ["A.dll", "B.ini", "receipt"] {
                assert_eq!(fs::read(root.join(n)).unwrap(), b"old")
            }
        }
    }
}
