//! Play holds the install lock through spawn. The observer reacquires it
//! to commit, so a later Play can supersede an earlier trial.
use super::{Journal, Lock, clean_committed, engine, read_journal, write_journal};
use std::path::{Path, PathBuf};
use std::process::Child;

pub struct Trial {
    root: PathBuf,
    journal: Journal,
}

impl Trial {
    pub fn begin(root: &Path, _lock: &Lock) -> Option<Self> {
        if !super::work(root).is_dir() {
            return None;
        }
        let mut journal = read_journal(root)?;
        // A shortcut can be the first launch, before a GUI boot.
        if !matches!(journal.state.as_str(), "started" | "waiting")
            || journal.generation == 0
            || !super::is_sha256(&journal.engine_sha)
        {
            return None;
        }
        journal.attempt = journal.attempt.checked_add(1)?;
        write_journal(root, &journal).ok()?;
        Some(Self {
            root: root.into(),
            journal,
        })
    }

    fn matches_build(&self) -> bool {
        read_journal(&self.root).as_ref() == Some(&self.journal)
            && crate::game::version(&self.root) == self.journal.to
            && crate::fetch::sha256(&engine(&self.root)) == self.journal.engine_sha
    }

    fn commit(mut self) {
        let Some(_lock) = Lock::take(&self.root) else {
            return;
        };
        if !self.matches_build() {
            return;
        }
        self.journal.state = "committed".into();
        if write_journal(&self.root, &self.journal).is_ok() {
            let _ = clean_committed(&self.root, &self.journal);
        }
    }

    fn failure_notice(&self) -> Option<String> {
        let _lock = Lock::take(&self.root)?;
        self.matches_build().then(|| format!(
            "The new engine closed before showing a picture, so you can restore {} with Tools > Go Back.",
            self.journal.from
        ))
    }

    #[cfg(windows)]
    pub fn watch(self, child: &Child, background: bool) {
        use std::os::windows::io::AsHandle;
        // Duplicate the actual Child handle. Never reopen by PID or trust a
        // marker left in the install by an earlier run.
        let Ok(handle) = child.as_handle().try_clone_to_owned() else {
            return;
        };
        let pid = child.id();
        let observe = move || {
            if let Some(message) = self.observe(handle, pid, showing_frames, timeout(background)) {
                if background {
                    crate::game::message("ViCity", &message);
                } else {
                    eprintln!("{message}");
                }
            }
        };
        if background {
            let _ = std::thread::Builder::new().spawn(observe);
        } else {
            // --play has no event loop to keep a watcher alive.
            observe();
        }
    }

    #[cfg(not(windows))]
    pub fn watch(self, _: &Child, _: bool) {}

    #[cfg(windows)]
    fn observe(
        self,
        handle: std::os::windows::io::OwnedHandle,
        pid: u32,
        frames: impl Fn(u32) -> bool,
        timeout: std::time::Duration,
    ) -> Option<String> {
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, GetProcessId, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
            WaitForSingleObject,
        };
        use windows::core::PWSTR;

        let h = HANDLE(handle.as_raw_handle());
        // SAFETY: the duplicated Child handle lives throughout the wait.
        if unsafe { GetProcessId(h) } != pid || !self.matches_build() {
            return None;
        }
        // Windows can no longer report an image path once a child exits.
        // The Play-owned handle still proves its exit. Require a live image
        // match in addition to that handle before accepting any frames.
        let matching_image = || {
            let mut path = vec![0u16; 32767];
            let mut len = path.len() as u32;
            // SAFETY: the buffer has len writable UTF-16 elements.
            unsafe {
                QueryFullProcessImageNameW(
                    h,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut len,
                )
                .ok()?;
            }
            let exe = PathBuf::from(std::ffi::OsString::from_wide(&path[..len as usize]));
            Some(exe.canonicalize().ok()? == engine(&self.root).canonicalize().ok()?)
        };
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            // SAFETY: h is still owned and code is writable.
            match unsafe { WaitForSingleObject(h, 250) } {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if unsafe { GetExitCodeProcess(h, &mut code) }.is_ok() && code != 0 {
                        return self.failure_notice();
                    }
                    return None;
                }
                WAIT_TIMEOUT => {
                    // Check liveness on both sides of window enumeration.
                    if frames(pid)
                        && matching_image() == Some(true)
                        && unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT
                    {
                        self.commit();
                        return None;
                    }
                }
                _ => return None,
            }
        }
        None
    }
}

#[cfg(windows)]
fn timeout(background: bool) -> std::time::Duration {
    std::time::Duration::from_secs(if background { 180 } else { 15 })
}

/// Both caption forms in vicity-gpu publish the measured title frame rate.
/// Caption off, zero frames, clean exit or timeout leave Go Back available.
#[cfg(windows)]
fn measured_frames(text: &str) -> bool {
    // Notes precede the measured field. Never accept a rate embedded
    // in the note, or fall back to it when the real rate is zero.
    let Some((prefix, suffix)) = text.rsplit_once(" fps") else {
        return false;
    };
    let number = if prefix.starts_with("ViCity | ") {
        prefix.rsplit_once(" | ").map(|(_, rate)| rate)
    } else {
        prefix.rsplit_once(" | ViCity ").map(|(_, rate)| rate)
    };
    (suffix.is_empty() || suffix.starts_with(' '))
        && number.is_some_and(|s| {
            !s.is_empty()
                && s.bytes().all(|c| c.is_ascii_digit())
                && s.parse::<u32>().is_ok_and(|n| n > 0)
        })
}

#[cfg(windows)]
fn showing_frames(pid: u32) -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    struct Search {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: EnumWindows runs synchronously with a pointer to our search.
        unsafe {
            let search = &mut *(lp.0 as *mut Search);
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == search.pid && IsWindowVisible(hwnd).as_bool() {
                let mut buf = [0; 1024];
                let n = GetWindowTextW(hwnd, &mut buf);
                if n > 0 && measured_frames(&String::from_utf16_lossy(&buf[..n as usize])) {
                    search.found = true;
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: false };
    // SAFETY: search lives until enumeration returns.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM((&raw mut search) as isize));
    }
    search.found
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::fetch::TempDir;
    use crate::update::{apply, mark_started, plan, tidy, work};
    use std::fs;
    use std::os::windows::io::AsHandle;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    fn package(dir: &Path, version: &str, bytes: &[u8]) {
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(engine(dir), bytes).unwrap();
        fs::write(dir.join("version.txt"), version).unwrap();
    }

    fn install_fixture(t: &TempDir, bytes: &[u8]) -> PathBuf {
        let root = t.join("root");
        let pkg = t.join("pkg");
        package(&root, "1", b"good");
        package(&pkg, "2", bytes);
        let mut j = plan(&pkg, &root, "1", "2").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        mark_started(&root);
        root
    }

    #[test]
    fn owned_child_requires_frames_and_failed_start_keeps_go_back() {
        // A temporary copy of the command interpreter, never the game.
        let stub = fs::read(std::env::var_os("ComSpec").unwrap()).unwrap();
        let t = TempDir::new("trial").unwrap();
        let root = install_fixture(&t, &stub);
        let backup = engine(&work(&root).join("previous"));
        let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
        let mut child = Command::new(engine(&root))
            .args(["/d", "/c", "exit", "7"])
            .current_dir(&root)
            .spawn()
            .unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(7));
        assert!(trial.matches_build());
        assert!(!crate::game::running());
        let notice = trial.observe(
            child.as_handle().try_clone_to_owned().unwrap(),
            child.id(),
            |_| false,
            timeout(false),
        );
        assert!(notice.unwrap().contains("Go Back"));
        assert!(fs::read(engine(&root)).unwrap() == stub);
        assert!(read_journal(&root).is_some());
        assert_eq!(timeout(false), Duration::from_secs(15));

        let mut killed = Command::new(engine(&root))
            .args(["/d", "/q", "/k"])
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let killed_trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
        killed.kill().unwrap();
        killed.wait().unwrap();
        let lock = Lock::take(&root).unwrap();
        assert!(Lock::take(&root).is_none());
        let next = Trial::begin(&root, &lock).unwrap();
        drop(lock);
        assert!(
            killed_trial
                .observe(
                    killed.as_handle().try_clone_to_owned().unwrap(),
                    killed.id(),
                    |_| false,
                    timeout(false)
                )
                .is_none()
        );
        assert!(next.matches_build());
        assert!(fs::read(engine(&root)).unwrap() == stub);
        assert_eq!(fs::read(&backup).unwrap(), b"good");

        let mut child = Command::new(engine(&root))
            .args(["/d", "/q", "/k"])
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let run = |who, timeout| {
            let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
            let handle = child.as_handle().try_clone_to_owned().unwrap();
            let _ = trial.observe(
                handle,
                who,
                |p| p == pid && measured_frames("ViCity | Series X | 30 fps | 1920x1080"),
                timeout,
            );
        };
        run(pid + 1, Duration::from_secs(2));
        run(pid, Duration::ZERO);
        assert_eq!(fs::read(&backup).unwrap(), b"good");
        run(pid, Duration::from_secs(2));
        let _ = child.kill();
        child.wait().unwrap();
        assert!(!backup.exists());
        assert!(read_journal(&root).is_none());
        assert!(fs::read(engine(&root)).unwrap() == stub);
        assert!(!measured_frames("ViCity | Series X | 0 fps"));
        assert!(!measured_frames("30 fps"));
        assert!(!measured_frames(
            "ViCity | Series X | Cap 60 fps | 0 fps | 1920x1080"
        ));
        assert!(!measured_frames("ViCity | Series X | Cap 60 fps"));
        assert!(measured_frames(
            "ViCity | Series X | Cap 60 fps | 2 fps (frame generation on)"
        ));
        assert!(measured_frames("Game | ViCity 55 fps 18.2 ms/frame"));
    }

    #[test]
    fn stale_trial_or_changed_build_cannot_commit() {
        let t = TempDir::new("trial-stale").unwrap();
        let root = install_fixture(&t, b"new");
        let backup = engine(&work(&root).join("previous"));
        drop(Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap());
        tidy(&root);
        for change in 0..4 {
            let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
            let mut j = read_journal(&root).unwrap();
            match change {
                0 => j.attempt += 1,
                1 => j.generation += 1,
                2 => fs::write(root.join("version.txt"), "3").unwrap(),
                _ => package(&root, "2", b"other"),
            }
            write_journal(&root, &j).unwrap();
            trial.commit();
            assert_eq!(fs::read(&backup).unwrap(), b"good");
            assert_eq!(read_journal(&root).unwrap(), j);
        }
    }

    #[test]
    fn second_install_preserves_prior_recovery_until_commit() {
        let t = TempDir::new("trial-second").unwrap();
        let root = install_fixture(&t, b"new");
        let prior = read_journal(&root).unwrap();
        let old = engine(&prior.previous(&root));
        let lock = Lock::take(&root).unwrap();
        let mut release = crate::update::Release {
            version: "3".into(),
            name: String::new(),
            notes: String::new(),
            page: String::new(),
            published: String::new(),
            package: String::new(),
            package_url: String::new(),
            size: 0,
            sums_url: None,
            digest: None,
        };
        for size in [0, 100] {
            release.size = size;
            assert!(crate::update::install(&root, "2", &release, &|_| {}, &lock).is_err());
            assert_eq!(read_journal(&root).unwrap(), prior);
            assert_eq!(fs::read(&old).unwrap(), b"good");
        }
        let zip = t.join("bad.zip");
        for mut bytes in [b"cut".as_slice(), b"wrong"] {
            assert!(
                crate::update::save_checked(&mut bytes, &zip, 5, &"0".repeat(64), &|_| {}).is_err()
            );
            assert_eq!(read_journal(&root).unwrap(), prior);
        }
        fs::write(&zip, b"not a zip").unwrap();
        assert!(crate::update::unpack(&zip, &t.join("invalid")).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"good");
        drop(lock);
        let pkg = t.join("next");
        package(&pkg, "3", b"latest");
        let mut j = plan(&pkg, &root, "2", "3").unwrap();
        fs::remove_file(pkg.join("version.txt")).unwrap();
        assert!(apply(&root, &pkg, &mut j).is_err());
        assert_eq!(read_journal(&root).unwrap(), prior);
        assert_eq!(fs::read(engine(&root)).unwrap(), b"new");
        assert_eq!(fs::read(&old).unwrap(), b"good");
        package(&pkg, "3", b"latest");
        apply(&root, &pkg, &mut j).unwrap();
        mark_started(&root);
        assert!(!old.exists());
        assert_eq!(fs::read(engine(&j.previous(&root))).unwrap(), b"new");
        package(&pkg, "4", b"fourth");
        let mut fourth = plan(&pkg, &root, "3", "4").unwrap();
        apply(&root, &pkg, &mut fourth).unwrap();
        mark_started(&root);
        assert!(!j.previous(&root).exists());
        assert!(read_journal(&root).unwrap().prior.is_none());
        assert_eq!(
            fs::read(engine(&fourth.previous(&root))).unwrap(),
            b"latest"
        );
        let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
        trial.commit();
        assert!(!old.exists());
        assert!(!j.previous(&root).exists());
        assert_eq!(fs::read(engine(&root)).unwrap(), b"fourth");
    }

    #[test]
    fn missing_engine_on_cleanup_restart_keeps_backup() {
        let t = TempDir::new("trial-missing").unwrap();
        let root = install_fixture(&t, b"new");
        let mut j = read_journal(&root).unwrap();
        j.state = "committed".into();
        write_journal(&root, &j).unwrap();
        fs::remove_file(engine(&root)).unwrap();
        tidy(&root);
        assert_quarantined(&root);
    }

    fn assert_quarantined(root: &Path) {
        assert!(read_journal(root).is_none());
        let dir = fs::read_dir(work(root))
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("quarantine-"))
            .unwrap()
            .path();
        assert_eq!(fs::read(engine(&dir.join("previous"))).unwrap(), b"good");
    }

    #[test]
    fn changed_committed_or_corrupt_journal_allows_another_update() {
        for corrupt in [false, true] {
            let t = TempDir::new("trial-stale-cleanup").unwrap();
            let root = install_fixture(&t, b"new");
            if corrupt {
                fs::write(work(&root).join("journal.json"), b"{").unwrap();
            } else {
                let mut j = read_journal(&root).unwrap();
                j.state = "committed".into();
                write_journal(&root, &j).unwrap();
            }
            fs::write(engine(&root), b"changed").unwrap();
            tidy(&root);
            assert_quarantined(&root);
            assert_eq!(fs::read(engine(&root)).unwrap(), b"changed");
            let pkg = t.join("next");
            package(&pkg, "3", b"next");
            assert!(crate::update::validate_release(&pkg, &pkg, "wrong").is_err());
            assert!(!pkg.exists());
            package(&pkg, "3", b"next");
            let mut j = plan(&pkg, &root, "2", "3").unwrap();
            apply(&root, &pkg, &mut j).unwrap();
        }
    }

    #[test]
    fn restart_at_each_promotion_restore_and_cleanup_boundary() {
        for cut in 0..=8 {
            let t = TempDir::new("trial-cut").unwrap();
            let root = t.join("root");
            let pkg = t.join("pkg");
            package(&root, "1", b"good");
            package(&pkg, "2", b"new");
            let mut j = plan(&pkg, &root, "1", "2").unwrap();
            let prev = j.previous(&root);
            let old = engine(&prev);
            fs::create_dir_all(prev.join("bin")).unwrap();
            j.generation = 1;
            j.engine_sha = crate::fetch::sha256(&engine(&pkg));
            write_journal(&root, &j).unwrap();
            if cut >= 1 {
                fs::rename(engine(&root), &old).unwrap();
            }
            if cut >= 2 {
                fs::rename(engine(&pkg), engine(&root)).unwrap();
            }
            if cut >= 3 {
                fs::rename(root.join("version.txt"), prev.join("version.txt")).unwrap();
                fs::rename(pkg.join("version.txt"), root.join("version.txt")).unwrap();
                j.state = "rolling-back".into();
                write_journal(&root, &j).unwrap();
            }
            if cut == 4 {
                fs::remove_file(engine(&root)).unwrap();
            }
            if cut == 5 {
                fs::rename(&old, engine(&root)).unwrap();
            }
            if cut >= 6 {
                j.state = "committed".into();
                write_journal(&root, &j).unwrap();
                if cut == 7 {
                    fs::remove_file(&old).unwrap();
                }
                if cut == 8 {
                    fs::remove_dir_all(&prev).unwrap();
                }
            }
            tidy(&root);
            tidy(&root);
            assert_eq!(
                fs::read(engine(&root)).unwrap(),
                if cut < 6 { b"good".as_slice() } else { b"new" }
            );
            assert!(read_journal(&root).is_none());
            assert!(!prev.exists());
        }
    }
}
