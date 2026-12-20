//! Round 4 of #142: a Tune's or the Benchmark's put-back never undoes an Add, and the stage stays sealed through
//! Add's last checks. Fixtures under %TEMP% only; no game.

use super::*;
use crate::i18n::tr;
use crate::savesafe::{SaveLock, backup, compare, engine_parse_manifest, set_hook};
use crate::tune;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A Tune or the Benchmark starting in another launcher (another owner of the save-change lock): whether it got in.
fn tune_elsewhere(root: PathBuf) -> bool {
    std::thread::spawn(move || tune::admit(&root, || "elsewhere".to_owned()).is_ok())
        .join()
        .unwrap()
}

/// The version of the container folder `c` the game reads (`xgamesave::current`: the highest `v<n>`, not `.new`),
/// if its manifest and every blob it names are there.
fn readable(c: &Path) -> Option<u64> {
    let n = fs::read_dir(c)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_prefix('v')?.parse::<u64>().ok()
        })
        .max()?;
    let v = c.join(format!("v{n}"));
    let names = engine_parse_manifest(&fs::read(v.join("manifest")).ok()?, 64)?;
    (0..names.len() - 2)
        .all(|i| v.join(i.to_string()).is_file())
        .then_some(n)
}

/// Review r3 High 1: Tune and the Benchmark take the save-change lock before they put an earlier copy back or copy
/// the saves (`tune::admit`, then `Guard::take`) and keep it until everything is put back (`Guard::restore`). An Add
/// first keeps a Tune out until it is done (the Tune's copy then holds the new version, and the put-back keeps it);
/// a Tune first keeps every Add out (this launcher's, on another thread, and the classic launcher's through
/// vicity.exe) until everything is put back. The put-back of a Tune cut short waits for an Add too.
#[test]
fn a_tune_or_benchmark_never_puts_back_over_an_add() {
    let _serial = lock_tests();
    let exe = built_exe();
    let busy_en = "Another save change, or a start of the game, is in progress";

    // 1. Add first.
    {
        let t = Tmp::new("tune-after-add");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE, &d).unwrap();
        let got_in: Rc<Cell<Option<bool>>> = Rc::default();
        let seen = got_in.clone();
        let r2 = root.clone();
        set_hook(Some(Box::new(move |when: &str, _: &Path, _: &Path| {
            if when == "before" {
                seen.set(Some(tune_elsewhere(r2.clone())));
            }
        })));
        // As `with_safe` and `--saves-add` run it: under the lock, to its end.
        let lock = SaveLock::take().unwrap();
        let r = crate::savesafe::add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
            &|| false,
        );
        drop(lock);
        set_hook(None);
        let r = r.unwrap();
        assert_eq!(got_in.get(), Some(false), "a Tune got in while Add ran");
        assert!(
            !tune::work_dir(&root).exists(),
            "a Tune locked or copied while Add ran"
        );
        assert_eq!(r.added.len(), 1, "{r:?}");
        let c = prov(&root).join(cont("SARC0001"));
        assert_eq!(readable(&c), Some(4));
        // The Tune now: its copy holds v4; what its runs changed goes, v4 stays.
        let added = snapshot(&tdir(&root));
        let (saves, held) = tune::admit(&root, || "elsewhere".to_owned()).unwrap();
        let g = tune::Guard::take(&root, &tune::guarded(TITLE)).unwrap();
        fs::create_dir_all(c.join("v5")).unwrap();
        fs::write(c.join("v5").join("0"), b"a run's save").unwrap();
        assert_eq!(g.restore(), Vec::<String>::new());
        drop(held);
        let _ = tune::let_go(&root);
        drop(saves);
        assert_eq!(
            snapshot(&tdir(&root)),
            added,
            "the put-back lost the added version"
        );
        assert_eq!(readable(&c), Some(4));
        assert!(!tune::pending(&root));
    }

    // 2. Tune (or the Benchmark: the same `admit`, `Guard::take`, `restore`) first.
    {
        let t = Tmp::new("add-after-tune");
        let g_dir = game_folder(&t.0, TITLE);
        let root = t.0.join("install");
        install(&root);
        fs::write(
            root.join("vicity.ini"),
            format!("Language=English\r\nGameDir={}\r\n", g_dir.display()),
        )
        .unwrap();
        fs::copy(&exe, root.join("vicity.exe")).unwrap();
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let (code, p) = cli(
            &root,
            &[
                "--saves-compare",
                "--title",
                TITLE,
                "--kind",
                "folder",
                "--from",
                &from,
            ],
        );
        assert_eq!(code, 0, "{p}");
        let (code, b) = cli(&root, &["--saves-backup", "--title", TITLE, "--dest", &d]);
        assert_eq!(code, 0, "{b}");
        let slot = cont("SARC0001");
        let add_args: [&str; 15] = [
            "--saves-add",
            "--title",
            TITLE,
            "--dest",
            &d,
            "--kind",
            "folder",
            "--from",
            &from,
            "--slots",
            &slot,
            "--token",
            p["token"].as_str().unwrap(),
            "--backup",
            b["id"].as_str().unwrap(),
        ];
        let (saves, held) = tune::admit(&root, || "elsewhere".to_owned()).unwrap();
        let g = tune::Guard::take(&root, &tune::guarded(TITLE)).unwrap();
        let before = snapshot(&tdir(&root));
        // This launcher's Add (`with_safe` takes the lock on another thread) and the classic launcher's: refused.
        assert!(
            std::thread::spawn(|| SaveLock::take().is_err())
                .join()
                .unwrap()
        );
        let (code, j) = cli(&root, &add_args);
        assert_eq!(code, 1, "{j}");
        assert!(j["error"].as_str().unwrap_or("").contains(busy_en), "{j}");
        // The run's own starts of the game (on its thread) go; any other start does not.
        drop(SaveLock::take_for_start().unwrap());
        assert!(
            std::thread::spawn(|| SaveLock::take_for_start().is_err())
                .join()
                .unwrap()
        );
        assert_eq!(snapshot(&tdir(&root)), before);
        assert_eq!(g.restore(), Vec::<String>::new());
        drop(held);
        let _ = tune::let_go(&root);
        drop(saves);
        // Everything put back: now the Add goes in, and nothing puts anything back over it.
        let (code, j) = cli(&root, &add_args);
        assert_eq!(code, 0, "{j}");
        assert_eq!(readable(&prov(&root).join(&slot)), Some(4), "{j}");
        assert!(!tune::pending(&root));
    }

    // 3. A Tune cut short (its copy waits): its put-back waits while an Add holds the lock.
    {
        let t = Tmp::new("recover-waits");
        let root = t.0.join("install");
        install(&root);
        let (saves, held) = tune::admit(&root, || "elsewhere".to_owned()).unwrap();
        let g = tune::Guard::take(&root, &tune::guarded(TITLE)).unwrap();
        let ran = prov(&root).join("a-run.bin");
        fs::write(&ran, b"x").unwrap();
        // The launcher closed mid-run: nothing put back.
        drop(g);
        drop(held);
        drop(saves);
        assert!(tune::pending(&root));
        let (taken_tx, taken_rx) = std::sync::mpsc::channel();
        let (free_tx, free_rx) = std::sync::mpsc::channel::<()>();
        let add = std::thread::spawn(move || {
            let l = SaveLock::take().unwrap();
            taken_tx.send(()).unwrap();
            let _ = free_rx.recv();
            drop(l);
        });
        taken_rx.recv().unwrap();
        assert_eq!(tune::recover(&root), None);
        assert!(tune::pending(&root) && ran.exists());
        free_tx.send(()).unwrap();
        add.join().unwrap();
        assert_eq!(tune::recover(&root), Some(Vec::new()));
        assert!(!tune::pending(&root) && !ran.exists());
    }

    // 4. Both runs take it before anything is put back or copied, and keep it until all is put back.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for file in ["tune.rs", "bench.rs"] {
        let body = fn_body(&fs::read_to_string(base.join(file)).unwrap(), "pub fn run(");
        let at = |s: &str| body.find(s).unwrap_or_else(|| panic!("{file}: no {s}"));
        assert!(at("admit(root") < at("recover_held("), "{file}");
        assert!(at("recover_held(") < at("Guard::take("), "{file}");
        assert!(at("guard.restore()") < at("drop(saves)"), "{file}");
        assert!(
            !body.contains("lock(root)"),
            "{file}: Tune's lock taken on its own"
        );
    }
    let tune_src = fs::read_to_string(base.join("tune.rs")).unwrap();
    let recover = fn_body(&tune_src, "pub fn recover(");
    assert!(
        recover.find("SaveLock::take").unwrap() < recover.find("recover_if(").unwrap(),
        "{recover}"
    );
    let admit = fn_body(&tune_src, "pub(crate) fn admit(");
    assert!(admit.find("SaveLock::take").unwrap() < admit.find("lock(root)").unwrap());
}

/// Review r3 High 2: every file of the stage stays held (shared for reading only) from its last reading through
/// Add's last checks, the game asked last. A file removed or rewritten then (the reviewer removed the manifest in
/// the game check) is not: the version goes in whole and the slot stays readable. A file added beside the held ones
/// is seen by the stage's last listing: nothing goes in and the previous version stays as it was.
#[test]
fn the_stage_stays_sealed_through_the_last_checks() {
    for case in ["manifest removed", "blob rewritten", "file added"] {
        let t = Tmp::new("sealed");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE, &d).unwrap();
        let stage: Rc<RefCell<Option<PathBuf>>> = Rc::default();
        let keep = stage.clone();
        set_hook(Some(Box::new(move |when: &str, _: &Path, s: &Path| {
            if when == "before" {
                *keep.borrow_mut() = Some(s.to_path_buf());
            }
        })));
        let done: Cell<Option<bool>> = Cell::new(None);
        // The game check, the last of them: the change made from inside it.
        let game_runs = || {
            let s = stage.borrow().clone().unwrap();
            done.set(Some(match case {
                "manifest removed" => fs::remove_file(s.join("manifest")).is_ok(),
                "blob rewritten" => fs::write(s.join("0"), b"other").is_ok(),
                _ => fs::write(s.join("extra"), b"x").is_ok(),
            }));
            false
        };
        let r = crate::savesafe::add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
            &game_runs,
        );
        set_hook(None);
        let r = r.unwrap();
        let c = prov(&root).join(cont("SARC0001"));
        if case == "file added" {
            assert_eq!(done.get(), Some(true), "{case}");
            assert!(r.added.is_empty(), "{case}: {r:?}");
            let head = tr!("savesafe.stage_changed", what = "extra", path = "");
            let head = &head[..head.find('(').unwrap()];
            assert!(r.refused[0].reason.contains(head), "{case}: {r:?}");
            assert!(!c.join("v4").exists(), "{case}");
            assert_eq!(readable(&c), Some(3), "{case}");
            assert_eq!(
                fs::read(c.join("v3").join("0")).unwrap(),
                header("SARC0001", 1, "Mission A", 10.0, 1000)
            );
        } else {
            assert_eq!(
                done.get(),
                Some(false),
                "{case}: a held file of the stage was changed"
            );
            assert_eq!(r.added.len(), 1, "{case}: {r:?}");
            assert_eq!(r.added[0].status, "added", "{case}: {r:?}");
            assert_eq!(readable(&c), Some(4), "{case}");
            assert_eq!(
                fs::read(c.join("v4").join("0")).unwrap(),
                header("SARC0001", 1, "Mission B", 30.0, 3000),
                "{case}"
            );
            assert_eq!(
                fs::read(c.join("v4").join("manifest")).unwrap(),
                engine_manifest("SARC0001", &["data"]),
                "{case}"
            );
        }
    }
    // The stage is let go only right before the move, after the game check and its last listing.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let place = fn_body(
        &fs::read_to_string(base.join("savesafe.rs")).unwrap(),
        "fn place(",
    );
    let at = |s: &str| place.find(s).unwrap_or_else(|| panic!("no {s}"));
    assert!(at("hold_listed(&part") < at("live_names(tdir)"));
    assert!(at("live_names(tdir)") < at("game_runs()"));
    assert!(at("game_runs()") < at("stage_listing(&part)?"));
    assert!(at("stage_listing(&part)?") < at("drop(stage)"));
    assert!(at("drop(stage)") < at("move_dir_no_replace("));
    assert!(!place.contains("check_files(&part"));
}
