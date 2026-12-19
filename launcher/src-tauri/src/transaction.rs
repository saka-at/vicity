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

pub fn lock(root: &Path) -> Result<File, String> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".vicity-install.lock"))
        .map_err(|e| e.to_string())?;
    f.try_lock()
        .map_err(|e| tr!("transaction.close_other_launchers_and_retry", e = e))?;
    if root.join(PENDING).try_exists().map_err(|e| e.to_string())? {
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
    let mut p = root.to_owned();
    for c in rel.components() {
        let std::path::Component::Normal(n) = c else {
            return Err(io::Error::other(tr!("transaction.unsafe_package_path")));
        };
        if n.to_string_lossy().contains(':') {
            return Err(io::Error::other(tr!("transaction.invalid_package_name")));
        }
        p.push(n);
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
}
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
pub fn apply(root: &Path, changes: Vec<Change>) -> io::Result<PathBuf> {
    run(root, changes, || Ok(()))
}
pub(crate) fn run(
    root: &Path,
    changes: Vec<Change>,
    mut step: impl FnMut() -> io::Result<()>,
) -> io::Result<PathBuf> {
    let tmp = unique(root);
    fs::create_dir(&tmp)?;
    let mut entries = vec![];
    for (i, (path, old, data)) in changes.into_iter().enumerate() {
        let new = if let Some(b) = data {
            let slot = tmp.join(format!("new{i}"));
            write(&slot, &b)?;
            hash(&slot)?
        } else {
            String::new()
        };
        entries.push(Entry { path, old, new });
    }
    write(&tmp.join("undo.json"), &serde_json::to_vec(&entries)?)?;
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
                rename_new(&dir.join(format!("new{i}")), &p).map_err(|err| {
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
        rename_new(&dir, &tmp)?;
        Ok(tmp)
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
    let dir = checked(root, Path::new(PENDING))?;
    if !dir.try_exists()? {
        return Ok(());
    }
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(dir.join("undo.json"))?)?;
    let mut error = None;
    for (i, e) in entries.iter().enumerate().rev() {
        let undo = || -> io::Result<()> {
            let p = checked(root, &e.path)?;
            let backup = dir.join(format!("old{i}"));
            let slot = dir.join(format!("new{i}"));
            if !e.new.is_empty() && !slot.try_exists()? && p.try_exists()? {
                verify(&p, &e.new)?;
                rename_new(&p, &slot)?;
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
    rename_new(&dir, &unique(root))
}

#[cfg(test)]
mod tests {
    use super::*;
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
