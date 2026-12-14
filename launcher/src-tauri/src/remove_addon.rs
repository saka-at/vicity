//! Deactivate optional downloads without deleting a player's files. Every
//! backup has the same relative paths as the installation it came from.

use crate::addons::Dirs;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const REMOVED: &str = ".vicity-removed";

/// Never walk the installed directories to determine what belongs to us.
/// These are the files the pinned releases install (see addons.rs).
fn payload(what: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    match what {
        "xess" => {
            for name in [
                "libxess.dll",
                "libxess_fg.dll",
                "libxell.dll",
                "LICENSE-XeSS.txt",
            ] {
                files.push(Path::new("bin/xess").join(name));
            }
        }
        "dlss" => {
            for name in ["nvngx_dlss.dll", "LICENSE-DLSS.txt"] {
                files.push(Path::new("bin/dlss").join(name));
            }
        }
        "sixm" => {
            files.push("sixm/version.txt".into());
            for dir in ["sixm/mods", "mods"] {
                for name in ["sixm_host.dll", "sixm/sixm.dll", "sixm/larp_freemode.dll"] {
                    files.push(Path::new(dir).join(name));
                }
            }
        }
        "anr" => {
            // FG-V.B20. Leave nr_fg.ini and other custom files alone.
            let dir = Path::new("bin/OptiScaler/custom/Apex Neural Rendering FG/dlssg"); // i18n-ignore: package path
            for name in [
                "nvngx_dlssg.dll",
                "adapters/pack.nrx",
                "kernels/pack.nrx",
                "kernels-portable/pack.nrx",
                "path_table.json",
                "size_table.json",
            ] {
                files.push(dir.join(name));
            }
            for variant in [
                "3840x2160-coopmat-nvidia-blackwell",
                "any-coopmat-nvidia-blackwell",
                "any-coopmat",
                "any-dp4a",
                "any-packed",
                "any-portable-linalg",
                "any-portable",
                "any-portable-xmx",
            ] {
                for format in ["pq10", "scrgb16", "srgb8"] {
                    if variant == "any-portable-xmx" && format == "scrgb16" {
                        continue;
                    }
                    files.push(dir.join(format!("programs/fg-lite-{variant}-{format}/pack.nrx")));
                }
            }
        }
        _ => return Err(ErrorKind::InvalidInput.into()),
    }
    Ok(files)
}

fn ordinary(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    if meta.is_symlink() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(meta)
}

/// Check every directory before descending. Junctions also count as links.
/// Only create directories on the backup side.
fn directory(path: &Path, create: bool) -> io::Result<()> {
    if create
        && let Err(e) = fs::create_dir(path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    if !ordinary(path)?.is_dir() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn present(root: &Path, rel: &Path, create_parents: bool) -> io::Result<bool> {
    directory(root, false)?;
    let mut dir = root.to_path_buf();
    for part in rel.parent().unwrap().iter() {
        dir.push(part);
        match directory(&dir, create_parents) {
            Err(e) if e.kind() == ErrorKind::NotFound && !create_parents => return Ok(false),
            r => r?,
        }
    }
    match ordinary(&root.join(rel)) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(ErrorKind::InvalidData.into()),
        Err(e) => Err(e),
    }
}

fn relocate(from: &Path, to: &Path, rel: &Path) -> io::Result<()> {
    if !present(from, rel, false)? {
        return Err(ErrorKind::NotFound.into());
    }
    if present(to, rel, true)? {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from.join(rel), to.join(rel))
}

fn move_batch(root: &Path, backup: &Path, files: &[PathBuf]) -> Result<(), String> {
    for (i, rel) in files.iter().enumerate() {
        if let Err(e) = relocate(root, backup, rel) {
            let mut error = format!("{}: {e}", root.join(rel).display());
            for previous in files[..i].iter().rev() {
                if let Err(e) = relocate(backup, root, previous) {
                    error.push_str(&format!("\n{}: {e}", backup.join(previous).display()));
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

pub fn uninstall(d: &Dirs, what: &str) -> Result<(), String> {
    let root = &d.root;
    let mut files = Vec::new();
    for rel in payload(what).map_err(|e| e.to_string())? {
        if present(root, &rel, false).map_err(|e| format!("{}: {e}", root.join(&rel).display()))? {
            files.push(rel);
        }
    }
    if files.is_empty() {
        return Ok(());
    }

    let removed = root.join(REMOVED);
    directory(&removed, true).map_err(|e| format!("{}: {e}", removed.display()))?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup = removed.join(format!("{what}-{time}"));
    // Exclusive creation. Never reuse or overwrite another backup.
    fs::create_dir(&backup).map_err(|e| format!("{}: {e}", backup.display()))?;
    move_batch(root, &backup, &files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::TempDir;

    fn put(path: &Path, data: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    #[test]
    fn only_known_files_move_and_every_backup_is_recoverable() {
        let t = TempDir::new("remove-download").unwrap();
        let d = Dirs::new(&t.0);
        let custom = [
            "bin/xess/personal.dll",
            "bin/dlss/notes.txt",
            "mods/other.dll",
            "mods/sixm/client.ini",
            "sixm/mods/sixm/user.txt",
            "bin/OptiScaler/custom/Apex Neural Rendering FG/dlssg/nr_fg.ini",
            "bin/OptiScaler/custom/Apex Neural Rendering FG/dlssg/programs/user/pack.nrx",
        ];
        for file in custom {
            put(&t.join(file), "mine");
        }
        for (id, count) in [("xess", 4), ("dlss", 2), ("anr", 29), ("sixm", 7)] {
            let files = payload(id).unwrap();
            assert_eq!(files.len(), count);
            for file in &files {
                put(&t.join(file), "original");
            }
            uninstall(&d, id).unwrap();
            uninstall(&d, id).unwrap();
            let backups: Vec<_> = fs::read_dir(t.join(REMOVED))
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(id))
                .collect();
            assert_eq!(backups.len(), 1);
            for file in &files {
                assert!(!t.join(file).exists());
                assert_eq!(
                    fs::read_to_string(backups[0].join(file)).unwrap(),
                    "original"
                );
            }
        }
        for file in custom {
            assert_eq!(fs::read_to_string(t.join(file)).unwrap(), "mine");
        }
    }

    #[test]
    fn invalid_requests_and_nonfiles_change_nothing() {
        let t = TempDir::new("remove-invalid").unwrap();
        let d = Dirs::new(&t.0);
        put(&t.join("bin/xess/libxess.dll"), "original");
        fs::create_dir(t.join("bin/xess/libxess_fg.dll")).unwrap();
        assert!(uninstall(&d, "../bin").is_err());
        assert!(uninstall(&d, "xess").is_err());
        assert!(t.join("bin/xess/libxess.dll").is_file());
        assert!(!t.join(REMOVED).exists());
    }

    #[test]
    fn failed_move_rolls_back_without_replacing_files() {
        let t = TempDir::new("remove-rollback").unwrap();
        let backup = t.join("backup");
        let files = payload("dlss").unwrap();
        for file in &files {
            put(&t.join(file), "original");
        }
        put(&backup.join(&files[1]), "mine");
        assert!(move_batch(&t.0, &backup, &files).is_err());
        assert!(!backup.join(&files[0]).exists());
        assert_eq!(fs::read_to_string(backup.join(&files[1])).unwrap(), "mine");
        for file in files {
            assert_eq!(fs::read_to_string(t.join(file)).unwrap(), "original");
        }
    }

    #[test]
    fn refuses_linked_source_or_backup() {
        let t = TempDir::new("remove-links").unwrap();
        let d = Dirs::new(&t.0);
        let other = TempDir::new("remove-elsewhere").unwrap();
        put(&other.join("xess/libxess.dll"), "mine");
        #[cfg(windows)]
        let link = std::os::windows::fs::symlink_dir;
        #[cfg(unix)]
        let link = std::os::unix::fs::symlink;
        if link(&other.0, t.join("bin")).is_err() {
            return; // Windows without permission to create symlinks.
        }
        assert!(uninstall(&d, "xess").is_err());
        assert_eq!(
            fs::read_to_string(other.join("xess/libxess.dll")).unwrap(),
            "mine"
        );
        put(&t.join("mods/sixm_host.dll"), "our host");
        link(&other.0, t.join(REMOVED)).unwrap();
        assert!(uninstall(&d, "sixm").is_err());
        assert!(t.join("mods/sixm_host.dll").is_file());
    }
}
