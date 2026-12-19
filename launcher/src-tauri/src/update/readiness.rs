//! Play holds the install lock through spawn. The observer reacquires it
//! to commit, so a later Play can supersede an earlier trial.
use super::{Journal, Lock, clean_committed, engine, read_journal, write_journal};
use crate::i18n::tr;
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
        self.matches_build().then(|| {
            tr!(
                "update.closed_before_frames",
                version = self.journal.proven_version(),
                tools = tr!("ui.tools.title"),
                updates = tr!("ui.upd.title"),
                back = tr!("ui.upd.go_back")
            )
        })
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
        mark_started(&root).unwrap();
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
        assert!(notice.unwrap().contains(&tr!("ui.upd.go_back")));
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
        let lock = Lock::for_play(&root).unwrap();
        killed.kill().unwrap();
        killed.wait().unwrap();
        assert!(killed_trial.failure_notice().is_none());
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
    fn play_waits_for_observer_and_supersedes_trial() {
        let t = TempDir::new("trial-lock").unwrap();
        let root = install_fixture(&t, b"new");
        let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
        let observer = Lock::take(&root).unwrap();
        let other = root.clone();
        let play = std::thread::spawn(move || {
            let lock = Lock::for_play(&other).unwrap();
            Trial::begin(&other, &lock).unwrap()
        });
        std::thread::sleep(Duration::from_millis(120));
        drop(observer);
        assert!(play.join().unwrap().matches_build());
        assert!(trial.failure_notice().is_none());
    }

    #[test]
    fn sharing_violation_does_not_quarantine_recovery() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("trial-sharing").unwrap();
        let root = install_fixture(&t, b"new");
        let mut j = read_journal(&root).unwrap();
        j.state = "rolling-back".into();
        write_journal(&root, &j).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(work(&root).join("journal.json"))
            .unwrap();
        tidy(&root);
        assert!(engine(&j.previous(&root)).is_file());
        assert_eq!(fs::read(engine(&root)).unwrap(), b"new");
        drop(lock);
        tidy(&root);
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
        assert!(read_journal(&root).is_none());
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

    fn waiting_update(t: &TempDir) -> (PathBuf, Journal) {
        let root = install_fixture(t, b"second");
        let pkg = t.join("third");
        package(&pkg, "3", b"third");
        let mut j = plan(&pkg, &root, "2", "3").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        (root, j)
    }

    fn lock_image(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[test]
    fn handoff_locked_parent_allows_child_ack_and_later_cleanup() {
        use crate::update::{LAUNCHER, finish_handoff, go_back};
        let t = TempDir::new("parent-image").unwrap();
        let root = t.join("root");
        let pkg = t.join("package");
        package(&root, "1", b"good");
        fs::write(root.join(LAUNCHER), b"first").unwrap();
        package(&pkg, "2", b"second");
        fs::write(pkg.join(LAUNCHER), b"parent").unwrap();
        let mut j = plan(&pkg, &root, "1", "2").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        mark_started(&root).unwrap();

        let lock = Lock::take(&root).unwrap();
        package(&pkg, "3", b"third");
        fs::write(pkg.join(LAUNCHER), b"child").unwrap();
        let mut j = plan(&pkg, &root, "2", "3").unwrap();
        apply(&root, &pkg, &mut j).unwrap();
        let temporary = j.previous(&root);
        let image = lock_image(&temporary.join(LAUNCHER));
        finish_handoff(&root, j, false).unwrap();
        let parent = lock.handoff();
        assert_eq!(read_journal(&root).unwrap().state, "waiting");
        mark_started(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "started");
        assert!(temporary.exists());
        drop(image);
        drop(parent);
        tidy(&root);
        assert!(!temporary.exists());
        go_back(&root, &Lock::take(&root).unwrap()).unwrap();
        assert_eq!(fs::read(root.join(LAUNCHER)).unwrap(), b"first");
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
    }

    #[test]
    fn handoff_locked_obsolete_does_not_fail_completed_go_back() {
        let t = TempDir::new("old-image").unwrap();
        let (root, j) = waiting_update(&t);
        let stale = j.previous(&root);
        mark_started(&root).unwrap();
        fs::create_dir(&stale).unwrap();
        let image = stale.join(crate::update::LAUNCHER);
        fs::write(&image, b"busy").unwrap();
        let _hold = lock_image(&image);
        crate::update::go_back(&root, &Lock::take(&root).unwrap()).unwrap();
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
        assert!(read_journal(&root).is_none());
    }

    #[test]
    fn handoff_failure_notice_names_proven_version() {
        let t = TempDir::new("notice").unwrap();
        let (root, _) = waiting_update(&t);
        let trial = Trial::begin(&root, &Lock::take(&root).unwrap()).unwrap();
        let notice = trial.failure_notice().unwrap();
        assert!(notice.contains('1') && !notice.contains('2'), "{notice}");
    }

    #[test]
    fn handoff_copy_failure_identifies_the_file() {
        let t = TempDir::new("copy").unwrap();
        let (root, mut j) = waiting_update(&t);
        j.replaced.push("missing.dll".into());
        write_journal(&root, &j).unwrap();
        let message = mark_started(&root).unwrap_err();
        assert!(message.contains("missing.dll"), "{message}");
        assert_eq!(read_journal(&root).unwrap(), j);
    }

    #[test]
    fn handoff_readonly_original_is_recoverable() {
        let t = TempDir::new("readonly").unwrap();
        let (root, mut j) = waiting_update(&t);
        let source = j.previous(&root).join("readme.txt");
        fs::write(&source, b"original").unwrap();
        let mut permissions = source.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&source, permissions).unwrap();
        fs::write(root.join("readme.txt"), b"replacement").unwrap();
        j.replaced.push("readme.txt".into());
        write_journal(&root, &j).unwrap();
        mark_started(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "started");
        crate::update::go_back(&root, &Lock::take(&root).unwrap()).unwrap();
        assert_eq!(fs::read(root.join("readme.txt")).unwrap(), b"original");
        assert!(
            root.join("readme.txt")
                .metadata()
                .unwrap()
                .permissions()
                .readonly()
        );
    }

    #[test]
    fn handoff_waiting_go_back_reaches_proven_build() {
        let t = TempDir::new("waiting").unwrap();
        let (root, _) = waiting_update(&t);
        assert_eq!(crate::update::kept_version(&root).unwrap().from, "1");
        crate::update::go_back(&root, &Lock::take(&root).unwrap()).unwrap();
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
        assert!(read_journal(&root).is_none());
    }

    #[test]
    fn handoff_respects_shortcut_lock() {
        let t = TempDir::new("shortcut").unwrap();
        let (root, _) = waiting_update(&t);
        let lock = Lock::take(&root).unwrap();
        let trial = Trial::begin(&root, &lock).unwrap();
        assert!(mark_started(&root).is_err());
        assert!(trial.matches_build());
        drop(lock);
        trial.commit();
        mark_started(&root).unwrap();
        assert!(read_journal(&root).is_none());
    }

    #[test]
    fn handoff_child_can_acknowledge_while_parent_blocks_play() {
        let t = TempDir::new("ack").unwrap();
        let (root, j) = waiting_update(&t);
        let lock = Lock::take(&root).unwrap();
        crate::update::finish_handoff(&root, j, false).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "waiting");
        let parent = lock.handoff();
        assert!(Lock::take(&root).is_none());
        mark_started(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap().state, "started");
        drop(parent);
        assert!(Lock::take(&root).is_some());
    }

    #[test]
    fn handoff_merge_error_is_visible_and_go_back_survives_a_cut() {
        let t = TempDir::new("blocked").unwrap();
        let (root, j) = waiting_update(&t);
        let blocker = work(&root).join("journal.tmp");
        fs::create_dir(&blocker).unwrap();
        assert!(mark_started(&root).is_err());
        assert_eq!(read_journal(&root).unwrap(), j);
        fs::remove_dir(blocker).unwrap();
        // Force a retry at the boundary between the two undo plans.
        use std::os::windows::fs::OpenOptionsExt;
        let old = engine(&j.prior.as_ref().unwrap().previous(&root));
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(old)
            .unwrap();
        assert!(crate::update::go_back(&root, &Lock::take(&root).unwrap()).is_err());
        assert_eq!(read_journal(&root).unwrap().state, "rolling-back");
        drop(hold);
        tidy(&root);
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
        assert!(read_journal(&root).is_none());
    }

    #[test]
    fn handoff_retries_older_cleanup() {
        let t = TempDir::new("obsolete").unwrap();
        let (root, mut j) = waiting_update(&t);
        let stale = work(&root).join("previous-42");
        fs::create_dir(&stale).unwrap();
        j.prior.as_mut().unwrap().obsolete.push(Some(42));
        write_journal(&root, &j).unwrap();
        mark_started(&root).unwrap();
        assert!(!stale.exists());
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
        mark_started(&root).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"good");
        assert!(!j.previous(&root).exists());
        fs::write(root.join("extra.dll"), b"original").unwrap();
        fs::write(pkg.join("extra.dll"), b"changed").unwrap();
        fs::write(pkg.join("added.dll"), b"added").unwrap();
        package(&pkg, "4", b"fourth");
        let mut fourth = plan(&pkg, &root, "3", "4").unwrap();
        apply(&root, &pkg, &mut fourth).unwrap();
        mark_started(&root).unwrap();
        assert!(!j.previous(&root).exists());
        assert!(read_journal(&root).unwrap().prior.is_none());
        assert!(!fourth.previous(&root).exists());
        let kept = read_journal(&root).unwrap();
        assert_eq!(kept.from, "1");
        assert_eq!(kept.to, "4");
        assert_eq!(fs::read(&old).unwrap(), b"good");
        crate::update::go_back(&root, &Lock::take(&root).unwrap()).unwrap();
        assert_eq!(fs::read(engine(&root)).unwrap(), b"good");
        assert_eq!(fs::read(root.join("extra.dll")).unwrap(), b"original");
        assert!(!root.join("added.dll").exists());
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
