//! The player's folder under its name from before the rename to ViCity: `%LOCALAPPDATA%\jaxe` is
//! now `%LOCALAPPDATA%\vicity`. Each item in it (the shader cache `cache`, `data`, `mods`, `mfg`,
//! `bindings.ini`) is taken over the first time a program of ours asks for it ([`user_item`]),
//! by whichever of the engine and the launcher runs first: this file is the engine's
//! (`vicity-core`) and the launcher's (`launcher/src-tauri`, by `#[path]`), and the classic
//! launcher (`release/vicity.ps1`, `Get-UserItem`) follows the same rule.
//!
//! The rule, for `<base>\vicity\<item>` (new) and `<base>\jaxe\<item>` (old):
//!
//! - Only the old one is there: it is moved to the new place with one rename on the same
//!   volume (never copied: the cache is many GB), noted in `<base>\vicity\moved-from-jaxe.txt`,
//!   and a folder gets a junction at its old place pointing to the new one, so that a program
//!   of an older install still finds it there (the shader cache is shared by every install).
//!   A file (`bindings.ini`) is not moved: a hard link (else a copy, put in place in one step)
//!   gives it its new name and leaves the old one as it was.
//! - The move cannot be made (the item is in use, `<base>\vicity` cannot be made, another
//!   volume): the old one is used where it is, and the move is tried again next time.
//! - The list names the item (it was moved, or the new one was in use with no old one there):
//!   the new one, whatever is at the old place (the junction left by the move, or a folder an
//!   older program has made again since).
//! - The old one is not there: the new one (there or not yet), and the list now names it, so
//!   that an old one made later (by an older install) never takes its place.
//! - Both are there and the list does not name the item: the old one, used where it is (also
//!   when it is a link of the player's own); the new one is not ours (another program's, or
//!   one from before) and is left alone.
//! - The old one is a link to nothing (its folder was moved or deleted since): the new one; the
//!   link is never moved (a junction moved onto its own target would point to itself).
//! - Neither is there: the new one.
//!
//! Nothing is deleted, and no item is ever half in one place and half in the other: a step
//! cut short (the PC went off) leaves either the old item or the new one whole, and the next
//! start goes on from there. Two programs at once: one rename wins, the other finds the new
//! item there.
//!
//! The list is written before the move too: `moving <item>` (flushed to disk) before the rename
//! or the link, `<item>` once it is done, `stayed <item>` when it was not made. A move cut short
//! after the rename and before `<item>` is settled at the next start by that first line: the new
//! one is ours even when an older install has made an old one again in between (without it, that
//! old one would be taken and the moved item, the whole shader cache, left as not ours). Programs
//! from before read only the `<item>` lines. Without `moving <item>` written, nothing is moved.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The player's folder under `%LOCALAPPDATA%`.
pub const DATA_DIR: &str = "vicity";
/// Its name before the rename to ViCity.
pub const OLD_DATA_DIR: &str = "jaxe";
/// The items moved from the old folder, one name a line, in the new folder (and the moves begun
/// and not made, see the module's notes).
pub const MOVED_LIST: &str = "moved-from-jaxe.txt";
/// The line written before a move: this, then the item.
const MOVING: &str = "moving ";
/// The line written after a move that was not made.
const STAYED: &str = "stayed ";

/// `%LOCALAPPDATA%\vicity\<item>` or where it still is ([`user_item`]); `None` without a
/// `LOCALAPPDATA`.
pub fn local_item(item: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(user_item(Path::new(&base), item))
}

/// [`user_item`] under `%LOCALAPPDATA%`, read only: see [`peek_item`].
pub fn peek_local_item(item: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(peek_item(Path::new(&base), item))
}

/// Where `item` of the player's folder under `base` is now, read only: the place [`user_item`]
/// would use if it made no move. Nothing is moved, noted, linked or made (a page that only
/// shows what is there, such as the launcher's Discover, asks with this).
pub fn peek_item(base: &Path, item: &str) -> PathBuf {
    let new = base.join(DATA_DIR).join(item);
    let old = base.join(OLD_DATA_DIR).join(item);
    if std::fs::symlink_metadata(&old).is_err()
        || listed(base, item)
        || std::fs::metadata(&old).is_err()
    {
        return new;
    }
    if std::fs::symlink_metadata(&new).is_ok() && begun(base, item) {
        return new;
    }
    // Only the old one there (not moved yet), or both and the new one not ours.
    old
}

/// Where `item` of the player's folder under `base` is: see the module's notes. Takes the old
/// one over when it can.
pub fn user_item(base: &Path, item: &str) -> PathBuf {
    let new = base.join(DATA_DIR).join(item);
    let old = base.join(OLD_DATA_DIR).join(item);
    if let Some(found) = settled(base, item, &new, &old, true) {
        return found;
    }
    // Only the old one is there: take it over, the move noted first (no note, no move).
    let noted = std::fs::create_dir_all(base.join(DATA_DIR)).is_ok()
        && note(base, &format!("{MOVING}{item}"), true);
    let moved = match std::fs::symlink_metadata(&old) {
        _ if !noted => false,
        Ok(m) if m.is_file() => {
            let ok = link_file(&old, &new).is_ok();
            if ok {
                note_moved(base, item);
            }
            ok
        }
        Ok(_) => {
            let ok = move_no_replace(&old, &new);
            if ok {
                note_moved(base, item);
                // For the programs of older installs (best effort: without it they make a
                // new one of their own, and this rule keeps using ours).
                let _ = junction(&old, &new);
            }
            ok
        }
        Err(_) => false,
    };
    if moved {
        return new;
    }
    // Not moved: another program may have taken it meanwhile; else the old one where it is, and
    // the move begun is noted as not made. The `moving` line just written is not taken as ours
    // here: a new one made meanwhile by another program is not what this move put there.
    // Asked a few times: a move another program is in the middle of makes ours fail before its
    // result can be seen.
    for attempt in 0..6 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if settled(base, item, &new, &old, false).is_some_and(|p| p == new) {
            return new;
        }
    }
    if noted {
        note(base, &format!("{STAYED}{item}"), false);
    }
    old
}

/// The item's place when no move is to be made: `None` when only the old one is there.
/// `begun_counts`: a move begun and not settled (a `moving` line) makes a new one there ours.
fn settled(base: &Path, item: &str, new: &Path, old: &Path, begun_counts: bool) -> Option<PathBuf> {
    let new_there = std::fs::symlink_metadata(new).is_ok();
    if std::fs::symlink_metadata(old).is_err() {
        if !listed(base, item) {
            let _ = std::fs::create_dir_all(base.join(DATA_DIR));
            note_moved(base, item);
        }
        return Some(new.to_path_buf());
    }
    if listed(base, item) || std::fs::metadata(old).is_err() {
        // Ours, or a link to nothing.
        return Some(new.to_path_buf());
    }
    if new_there {
        if begun_counts && begun(base, item) {
            // A move of ours cut short after the rename, the old place made again since: settled.
            note_moved(base, item);
            return Some(new.to_path_buf());
        }
        Some(old.to_path_buf())
    } else {
        None
    }
}

fn list_lines(base: &Path) -> Vec<String> {
    std::fs::read_to_string(base.join(DATA_DIR).join(MOVED_LIST))
        .map(|t| t.lines().map(|l| l.trim().to_string()).collect())
        .unwrap_or_default()
}

/// Whether the list of moved items names `item`.
fn listed(base: &Path, item: &str) -> bool {
    list_lines(base)
        .iter()
        .any(|l| l.eq_ignore_ascii_case(item))
}

/// Whether a move of `item` was begun and is not known as not made: the last of its `moving`
/// and `stayed` lines is `moving`.
fn begun(base: &Path, item: &str) -> bool {
    let of = |l: &str, word: &str| {
        l.get(..word.len())
            .is_some_and(|w| w.eq_ignore_ascii_case(word))
            && l[word.len()..].trim().eq_ignore_ascii_case(item)
    };
    list_lines(base)
        .iter()
        .rev()
        .find(|l| of(l, MOVING) || of(l, STAYED))
        .is_some_and(|l| of(l, MOVING))
}

fn note_moved(base: &Path, item: &str) {
    note(base, item, false);
}

/// One line added to the list; `durable`: on the disk before this returns.
fn note(base: &Path, line: &str, durable: bool) -> bool {
    let list = base.join(DATA_DIR).join(MOVED_LIST);
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(list)
    else {
        return false;
    };
    // One write for the whole line: two programs adding lines at once must not get theirs mixed.
    f.write_all(format!("{line}\n").as_bytes()).is_ok() && (!durable || f.sync_all().is_ok())
}

/// A file's new name: a hard link to it, else a copy put in place in one step. Never replaces
/// a file that is there.
fn link_file(old: &Path, new: &Path) -> std::io::Result<()> {
    if let Some(dir) = new.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::hard_link(old, new).is_ok() {
        return Ok(());
    }
    let tmp = new.with_file_name(format!(
        "{}.{}.tmp",
        new.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default(),
        std::process::id()
    ));
    let r = std::fs::copy(old, &tmp).and_then(|_| {
        if move_no_replace(&tmp, new) {
            Ok(())
        } else {
            Err(std::io::Error::other("not put in place"))
        }
    });
    let _ = std::fs::remove_file(&tmp);
    r
}

/// One rename, on the same volume only, never over something that is there.
#[cfg(windows)]
pub fn move_no_replace(from: &Path, to: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let (f, t) = (wide(from), wide(to));
    // SAFETY: two NUL-terminated paths; no flags: no copy, no replacing.
    unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) != 0 }
}

#[cfg(not(windows))]
pub fn move_no_replace(from: &Path, to: &Path) -> bool {
    std::fs::symlink_metadata(to).is_err() && std::fs::rename(from, to).is_ok()
}

/// A junction at `link` (which must not be there) to the folder `target`.
#[cfg(windows)]
pub fn junction(link: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

    let target = std::path::absolute(target)?;
    let target = target.to_string_lossy();
    let target = target
        .strip_prefix(r"\\?\")
        .unwrap_or(&target)
        .trim_end_matches('\\');
    let subst: Vec<u16> = format!(r"\??\{target}").encode_utf16().collect();
    let print: Vec<u16> = target.encode_utf16().collect();
    let (sb, pb) = (subst.len() * 2, print.len() * 2);
    let data_len = 8 + sb + 2 + pb + 2;
    if data_len > 16 * 1024 {
        return Err(std::io::Error::other("path too long for a junction"));
    }
    let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
    buf.extend_from_slice(&0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
    for v in [data_len, 0, 0, sb, sb + 2, pb] {
        buf.extend_from_slice(&(v as u16).to_le_bytes());
    }
    for c in subst.iter().chain([&0]).chain(print.iter()).chain([&0]) {
        buf.extend_from_slice(&c.to_le_bytes());
    }

    std::fs::create_dir(link)?;
    let name: Vec<u16> = link
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a NUL-terminated path; the handle is closed below.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        let e = std::io::Error::last_os_error();
        let _ = std::fs::remove_dir(link);
        return Err(e);
    }
    let mut got = 0u32;
    // SAFETY: the open folder, a reparse buffer of the length given, no output.
    let ok = unsafe {
        DeviceIoControl(
            h,
            FSCTL_SET_REPARSE_POINT,
            buf.as_ptr().cast(),
            buf.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut got,
            std::ptr::null_mut(),
        )
    } != 0;
    let e = std::io::Error::last_os_error();
    // SAFETY: the handle opened above.
    unsafe { CloseHandle(h) };
    if !ok {
        let _ = std::fs::remove_dir(link);
        return Err(e);
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn junction(link: &Path, target: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for each test, removed after it.
    struct Base(PathBuf);
    impl Base {
        fn new(name: &str) -> Base {
            let p =
                std::env::temp_dir().join(format!("vicity-renamed-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Base(p)
        }
        fn old(&self, item: &str) -> PathBuf {
            self.0.join(OLD_DATA_DIR).join(item)
        }
        fn new_(&self, item: &str) -> PathBuf {
            self.0.join(DATA_DIR).join(item)
        }
    }
    impl Drop for Base {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn is_link(p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
    }

    #[test]
    fn old_only_is_moved_and_still_found_at_its_old_place() {
        let b = Base::new("old-only");
        put(
            &b.old("cache").join("shaders").join("ab").join("entry"),
            "translated",
        );
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        // Moved whole, not copied: the entry is at the new place, the old place is a link to it.
        let entry = b.new_("cache").join("shaders").join("ab").join("entry");
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), "translated");
        assert!(!is_link(&b.new_("cache")));
        assert!(is_link(&b.old("cache")));
        let through_link = b.old("cache").join("shaders").join("ab").join("entry");
        assert_eq!(std::fs::read_to_string(through_link).unwrap(), "translated");
        assert!(listed(&b.0, "cache"));
        // Asked again (each start): the same place, nothing more done.
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), "translated");
    }

    /// The read-only look names the same place as `user_item` would without a move, and changes
    /// nothing: no move, no list, no link, no folder.
    #[test]
    fn a_look_moves_and_writes_nothing() {
        let b = Base::new("peek");
        put(&b.old("mods").join("a.asi"), "mod");
        let before = || {
            (
                std::fs::symlink_metadata(b.0.join(DATA_DIR)).is_ok(),
                is_link(&b.old("mods")),
            )
        };
        assert_eq!(
            peek_item(&b.0, "mods"),
            b.old("mods"),
            "not moved yet: the old one"
        );
        assert_eq!(before(), (false, false), "nothing made, moved or linked");
        assert!(!listed(&b.0, "mods"));
        // Neither there: the new place, and nothing noted (user_item would note it).
        assert_eq!(peek_item(&b.0, "data"), b.new_("data"));
        assert!(std::fs::symlink_metadata(b.0.join(DATA_DIR)).is_err());
        // Both there, not ours: the old one; once moved (listed): the new one.
        put(&b.new_("mods").join("b.asi"), "other");
        assert_eq!(peek_item(&b.0, "mods"), b.old("mods"));
        note_moved(&b.0, "mods");
        assert_eq!(peek_item(&b.0, "mods"), b.new_("mods"));
        // It agrees with the real rule where that makes no move.
        assert_eq!(user_item(&b.0, "mods"), b.new_("mods"));
    }

    #[test]
    fn new_only_or_neither_is_the_new_place() {
        let b = Base::new("new-only");
        put(&b.new_("mods").join("a.asi"), "mod");
        assert_eq!(user_item(&b.0, "mods"), b.new_("mods"));
        assert!(
            std::fs::symlink_metadata(b.old("mods")).is_err(),
            "nothing made at the old place"
        );
        assert_eq!(user_item(&b.0, "data"), b.new_("data"));
        assert!(
            std::fs::symlink_metadata(b.new_("data")).is_err(),
            "the caller makes it"
        );
        // Chosen before it is made: an old one made in between does not take its place.
        assert!(listed(&b.0, "data"));
        put(&b.old("data").join("x"), "old");
        assert_eq!(user_item(&b.0, "data"), b.new_("data"));
    }

    #[test]
    fn both_present_keeps_the_old_one_unless_ours_was_moved() {
        // The new place holds another program's folder (one from before): left alone, the
        // old one used where it is.
        let b = Base::new("both");
        put(&b.old("cache").join("mine"), "old");
        put(&b.new_("cache").join("theirs"), "foreign");
        assert_eq!(user_item(&b.0, "cache"), b.old("cache"));
        assert!(b.old("cache").join("mine").is_file());
        assert!(b.new_("cache").join("theirs").is_file());
        assert!(!is_link(&b.old("cache")));
        // An item moved before, whose old place an older program has made again: ours.
        note_moved(&b.0, "data");
        put(&b.old("data").join("fresh"), "x");
        put(&b.new_("data").join("moved"), "y");
        assert_eq!(user_item(&b.0, "data"), b.new_("data"));
    }

    #[test]
    fn an_interrupted_move_goes_on_from_where_it_stopped() {
        // Cut after the rename, before the list and the junction: the new place has it all.
        let b = Base::new("cut");
        put(&b.new_("cache").join("entry"), "moved");
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert_eq!(
            std::fs::read_to_string(b.new_("cache").join("entry")).unwrap(),
            "moved"
        );
        // Cut before the rename: the old place has it all, and it is moved now.
        put(&b.old("mods").join("m.asi"), "mod");
        std::fs::create_dir_all(b.0.join(DATA_DIR)).unwrap();
        assert_eq!(user_item(&b.0, "mods"), b.new_("mods"));
        assert!(b.new_("mods").join("m.asi").is_file());
    }

    #[test]
    fn a_move_cut_short_after_the_rename_stays_ours_when_the_old_place_is_made_again() {
        // The PC went off after the rename, before the list named it and before the junction;
        // an older install then made a fresh old folder. The moved cache is ours, the fresh one
        // is left alone.
        let b = Base::new("cut-remade");
        put(&b.new_("cache").join("big"), "moved");
        put(&b.0.join(DATA_DIR).join(MOVED_LIST), "moving cache\r\n");
        put(&b.old("cache").join("small"), "fresh");
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert!(listed(&b.0, "cache"));
        assert_eq!(
            std::fs::read_to_string(b.new_("cache").join("big")).unwrap(),
            "moved"
        );
        assert_eq!(
            std::fs::read_to_string(b.old("cache").join("small")).unwrap(),
            "fresh"
        );
        assert!(!is_link(&b.old("cache")));
        // Cut before the rename: the old one whole and the new one not there; moved now.
        put(&b.0.join(DATA_DIR).join(MOVED_LIST), "moving mods\n");
        put(&b.old("mods").join("m.asi"), "mod");
        assert_eq!(user_item(&b.0, "mods"), b.new_("mods"));
        assert!(b.new_("mods").join("m.asi").is_file());
        assert!(listed(&b.0, "mods"));
    }

    #[test]
    fn a_move_not_made_is_not_taken_for_one_cut_short() {
        // The move was begun and failed (in use); another program's folder at the new place
        // later: not ours, the old one stays in use.
        let b = Base::new("stayed");
        put(
            &b.0.join(DATA_DIR).join(MOVED_LIST),
            "moving cache\nstayed cache\n",
        );
        put(&b.old("cache").join("mine"), "old");
        put(&b.new_("cache").join("theirs"), "foreign");
        assert_eq!(user_item(&b.0, "cache"), b.old("cache"));
        assert!(!listed(&b.0, "cache"));
        // A move that cannot be made (the new place cannot be made) notes nothing as begun.
        let c = Base::new("stayed-file");
        put(&c.old("cache").join("entry"), "kept");
        put(&c.0.join(DATA_DIR), "not a folder");
        assert_eq!(user_item(&c.0, "cache"), c.old("cache"));
        assert!(!begun(&c.0, "cache"));
    }

    #[test]
    fn a_failed_move_is_noted_as_not_made() {
        // The old folder cannot be renamed (in use): used where it is, and the move begun is
        // noted as not made.
        let b = Base::new("not-made");
        put(&b.old("data").join("x"), "old");
        std::fs::create_dir_all(b.0.join(DATA_DIR)).unwrap();
        // Hold the old folder open without sharing delete, so the rename fails (Windows).
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _hold = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS: open the folder
                .open(b.old("data"))
                .unwrap();
            assert_eq!(user_item(&b.0, "data"), b.old("data"));
            assert!(!begun(&b.0, "data"));
            assert!(!listed(&b.0, "data"));
        }
    }

    #[test]
    fn a_new_one_made_by_another_program_while_the_move_fails_is_not_taken() {
        // The rename did not happen and, meanwhile, something else made the new place: the
        // move's own `moving` line does not make that one ours.
        let b = Base::new("failed-other-new");
        put(&b.old("cache").join("mine"), "old");
        put(&b.0.join(DATA_DIR).join(MOVED_LIST), "moving cache\n");
        put(&b.new_("cache").join("theirs"), "foreign");
        assert_eq!(
            settled(&b.0, "cache", &b.new_("cache"), &b.old("cache"), false),
            Some(b.old("cache"))
        );
        assert!(!listed(&b.0, "cache"));
    }

    #[test]
    fn a_new_place_that_cannot_be_made_leaves_the_old_one_in_use() {
        // `vicity` is a file here: nothing can go under it.
        let b = Base::new("read-only");
        put(&b.old("cache").join("entry"), "kept");
        put(&b.0.join(DATA_DIR), "not a folder");
        assert_eq!(user_item(&b.0, "cache"), b.old("cache"));
        assert_eq!(
            std::fs::read_to_string(b.old("cache").join("entry")).unwrap(),
            "kept"
        );
        assert!(!is_link(&b.old("cache")));
    }

    #[test]
    fn a_file_gets_its_new_name_and_keeps_the_old_one() {
        let b = Base::new("file");
        put(&b.old("bindings.ini"), "W=Forward");
        assert_eq!(user_item(&b.0, "bindings.ini"), b.new_("bindings.ini"));
        assert_eq!(
            std::fs::read_to_string(b.new_("bindings.ini")).unwrap(),
            "W=Forward"
        );
        assert_eq!(
            std::fs::read_to_string(b.old("bindings.ini")).unwrap(),
            "W=Forward"
        );
        assert!(listed(&b.0, "bindings.ini"));
        // Both there, not ours: the old one; neither is replaced.
        put(&b.old("x.ini"), "old");
        put(&b.new_("x.ini"), "new");
        assert_eq!(user_item(&b.0, "x.ini"), b.old("x.ini"));
        assert_eq!(std::fs::read_to_string(b.new_("x.ini")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(b.old("x.ini")).unwrap(), "old");
    }

    #[test]
    fn a_new_one_in_use_is_kept_when_an_old_one_turns_up_later() {
        // A ViCity install with no old folder fills the new one; later an older install makes
        // an old one: the new one stays in use.
        let b = Base::new("later");
        put(&b.new_("cache").join("big"), "many shaders");
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert!(listed(&b.0, "cache"));
        put(&b.old("cache").join("small"), "few");
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert!(b.old("cache").join("small").is_file(), "left alone");
    }

    #[test]
    fn a_link_to_nothing_is_never_moved() {
        // The cache moved away (or the new folder deleted) after the move: the junction left at
        // the old place points to nothing. Not moved onto its own target; the new place is used.
        let b = Base::new("dangling");
        put(&b.old("cache").join("entry"), "x");
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        std::fs::remove_dir_all(b.0.join(DATA_DIR)).unwrap();
        assert!(is_link(&b.old("cache")));
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert!(
            std::fs::symlink_metadata(b.new_("cache")).is_err(),
            "nothing moved there"
        );
        std::fs::create_dir_all(b.new_("cache")).unwrap();
        assert!(!is_link(&b.new_("cache")));
        assert!(std::fs::read_dir(b.new_("cache")).is_ok());
    }

    #[test]
    fn a_link_of_the_players_own_wins_over_a_new_one_not_ours() {
        let b = Base::new("own-link-both");
        let elsewhere = b.0.join("D").join("cache");
        put(&elsewhere.join("entry"), "far");
        std::fs::create_dir_all(b.0.join(OLD_DATA_DIR)).unwrap();
        junction(&b.old("cache"), &elsewhere).unwrap();
        put(&b.new_("cache").join("leftover"), "x");
        assert_eq!(user_item(&b.0, "cache"), b.old("cache"));
        assert!(elsewhere.join("entry").is_file());
    }

    #[test]
    fn a_link_of_the_players_own_is_moved_as_a_link() {
        // The player had pointed the old place at a folder elsewhere: the link moves, the
        // folder stays where it is.
        let b = Base::new("own-link");
        let elsewhere = b.0.join("D").join("cache");
        put(&elsewhere.join("entry"), "far");
        std::fs::create_dir_all(b.0.join(OLD_DATA_DIR)).unwrap();
        junction(&b.old("cache"), &elsewhere).unwrap();
        assert_eq!(user_item(&b.0, "cache"), b.new_("cache"));
        assert!(is_link(&b.new_("cache")));
        assert_eq!(
            std::fs::read_to_string(b.new_("cache").join("entry")).unwrap(),
            "far"
        );
        assert_eq!(
            std::fs::read_to_string(elsewhere.join("entry")).unwrap(),
            "far"
        );
    }

    #[test]
    fn two_programs_at_once_agree() {
        let b = Base::new("race");
        for i in 0..200 {
            put(&b.old("cache").join(format!("e{i}")), "x");
        }
        let base = b.0.clone();
        let runs: Vec<_> = (0..4)
            .map(|_| {
                let base = base.clone();
                std::thread::spawn(move || user_item(&base, "cache"))
            })
            .collect();
        for r in runs {
            assert_eq!(r.join().unwrap(), b.new_("cache"));
        }
        assert_eq!(std::fs::read_dir(b.new_("cache")).unwrap().count(), 200);
        assert!(is_link(&b.old("cache")));
    }
}
