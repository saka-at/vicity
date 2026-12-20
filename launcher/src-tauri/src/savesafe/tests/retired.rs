//! The old save actions are retired in both launchers: Restore, Import (folder, zip, preset, another install), Export,
//! Delete backup, the older Back up now and the save Play brought in by itself. What stays: Compare, Back up and Add,
//! and the older backups listed and compared, only read. Fixtures under %TEMP% only.

use super::*;
use crate::savesafe::{backups_folder, compare, list, older_folder, older_list};

/// The files that hold the routes, as text.
struct Sources {
    backend: String,
    saves: String,
    start: String,
    main_ts: String,
    classic: String,
    driver: String,
}

fn sources() -> Sources {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |p: PathBuf| fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    Sources {
        backend: read(base.join("src").join("backend.rs")),
        saves: read(base.join("src").join("saves.rs")),
        start: read(base.join("src").join("start.rs")),
        main_ts: read(base.parent().unwrap().join("src").join("main.ts")),
        classic: read(repo().join("release").join("vicity.ps1")),
        driver: read(
            repo()
                .join("launcher")
                .join("tools")
                .join("savesmin-classic.ps1"),
        ),
    }
}

/// The IPC commands the window can call (`tauri::generate_handler!`), by name.
fn handlers(backend: &str) -> Vec<String> {
    let i = backend
        .find("tauri::generate_handler![")
        .expect("the handler list");
    let j = backend[i..].find("])").unwrap();
    backend[i + "tauri::generate_handler![".len()..i + j]
        .split(',')
        .map(|c| c.trim().rsplit("::").next().unwrap_or("").trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect()
}

/// Every retired route is gone: its IPC command and the code behind it, its window button and handler, the classic
/// launcher's tool, function and translations, the bundled save at Play in both, and the window's texts. What
/// remains of `saves` reads only.
#[test]
fn the_retired_save_actions_are_gone_from_every_route() {
    let s = sources();
    let ipc = handlers(&s.backend);
    for gone in [
        "backup_saves",
        "restore_backup",
        "delete_backup",
        "import_saves",
        "export_saves",
        "load_preset",
        "other_install",
        "import_other",
    ] {
        assert!(!ipc.iter().any(|c| c == gone), "IPC command {gone} is still registered");
        assert!(
            !s.backend.contains(&format!("fn {gone}(")),
            "backend.rs still has fn {gone}"
        );
        assert!(
            !s.main_ts.contains(&format!("\"{gone}\"")),
            "main.ts still calls {gone}"
        );
    }
    // What the window still calls about saves: reads, Compare, Back up, Add, and the folders.
    for kept in [
        "list_saves",
        "list_presets",
        "saves_compare",
        "saves_safe_list",
        "saves_safe_backup",
        "saves_add",
        "open_folder",
    ] {
        assert!(ipc.iter().any(|c| c == kept), "{kept} is not registered");
    }
    for g in [
        "fn saves_free",
        "enum SaveUse",
        "saves::restore",
        "saves::import",
        "saves::export",
        "saves::delete_backup",
        "saves::make_backup",
        "saves::load_preset",
        "saves::import_other",
        "saves::other_install",
    ] {
        assert!(!s.backend.contains(g), "backend.rs still has {g}");
    }
    // saves.rs reads only: nothing outside its tests writes, moves, copies or removes.
    let saves_code = &s.saves[..s.saves.find("#[cfg(test)]").unwrap()];
    for g in [
        "fn put_in_place",
        "fn restore",
        "fn import",
        "fn export",
        "fn delete_backup",
        "fn backup_now",
        "fn make_backup",
        "fn load_preset",
        "fn import_other",
        "fn undo",
        "remove_dir_all",
        "remove_file",
        "fs::rename",
        "fs::write",
        "fs::copy",
        "copy_tree",
        "create_dir",
        "File::create",
        "unzip",
    ] {
        assert!(!saves_code.contains(g), "saves.rs still has {g}");
    }
    // Play: nothing brought in, nothing moved aside.
    for g in [
        "install_bundled_save",
        "save-backup-",
        "fn is_slot",
        "fetch::unzip",
    ] {
        assert!(!s.start.contains(g), "start.rs still has {g}");
    }
    for g in [
        "data-restore",
        "data-delete",
        "data-saves",
        "restoreBackup",
        "deleteBackup",
        "importSaves",
        "importOtherInstall",
        "loadPreset",
        "savesAct",
    ] {
        assert!(!s.main_ts.contains(g), "main.ts still has {g}");
    }
    // The classic launcher: no tool, function or translation of the old actions; it still takes no switch of its
    // own for saves (its command line is the two it always had).
    for g in [
        "Install-BundledSave",
        "Import-SaveFrom",
        "Load-SavePreset",
        "function Import-Save",
        "Test-SaveZipSize",
        "'Import Save'",
        "'Import Save Folder'",
        "'Load Save Preset'",
        "tool.Import Save",
        "tool.Load Save Preset",
        "save-backup-",
        ".vicity-old",
    ] {
        assert!(!s.classic.contains(g), "vicity.ps1 still has {g}");
    }
    assert!(s.classic.contains("\nparam([switch]$NoGui, [int]$Tune = 0)"));
    for g in ["--saves-restore", "--saves-import", "--saves-export", "--saves-delete"] {
        assert!(!s.classic.contains(g), "vicity.ps1 still has {g}");
        assert!(!s.driver.contains(g), "savesmin-classic.ps1 still has {g}");
    }
    // Every window language: the old texts gone, the line that says what replaced them there.
    let dir = repo().join("launcher").join("src").join("locales");
    let mut n = 0;
    for e in fs::read_dir(&dir).unwrap().flatten() {
        let text = fs::read_to_string(e.path()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
        let m = v.as_object().unwrap();
        for k in [
            "ui.saves.back_up_now",
            "ui.saves.import",
            "ui.saves.load_preset",
            "ui.saves.export",
            "ui.saves.restore",
            "ui.saves.delete",
            "ui.saves.running_restore",
            "ui.saves.running_import",
            "ui.presets.load",
            "ui.other.import",
            "saves.not_put_in_place",
            "saves.undo.restore_backup",
            "saves.nothing_to_export",
        ] {
            assert!(!m.contains_key(k), "{}: {k} is still there", e.path().display());
        }
        assert!(
            m.keys().all(|k| !k.starts_with("ui.presets.") && !k.starts_with("saves.undo.")),
            "{}",
            e.path().display()
        );
        for k in ["ui.saves.retired", "savesafe.no_older", "ui.saves.open_folder"] {
            assert!(
                m.get(k).and_then(|x| x.as_str()).is_some_and(|x| !x.trim().is_empty()),
                "{}: {k} is missing",
                e.path().display()
            );
        }
        n += 1;
    }
    assert_eq!(n, 11, "eleven window languages");
    assert!(s.main_ts.contains("ui.saves.retired"));
}

/// The command line takes only Compare, Back up, Add, List and Older: every other `--saves-...` (the retired ones
/// included) is refused as unknown (exit 2) before anything is read, and nothing changes.
#[test]
fn the_retired_command_line_switches_are_refused() {
    let _serial = lock_tests();
    let exe = built_exe();
    let t = Tmp::new("retired-cli");
    let root = t.0.join("install");
    install(&root);
    fs::copy(&exe, root.join("vicity.exe")).unwrap();
    let src = t.0.join("src");
    source(&src);
    let zip = t.0.join("src.zip");
    zip_dir(&src, &zip);
    older_backups(&root);
    let from = src.to_string_lossy().into_owned();
    let zf = zip.to_string_lossy().into_owned();
    let before = snapshot(&t.0);
    for op in [
        "--saves-restore",
        "--saves-import",
        "--saves-import-folder",
        "--saves-import-other",
        "--saves-export",
        "--saves-delete",
        "--saves-preset",
        "--saves-load-preset",
        "--saves-backup-now",
        "--saves-undo",
    ] {
        for rest in [
            &["--title", TITLE][..],
            &["--title", TITLE, "--from", &from][..],
            &["--title", TITLE, "--from", &zf, "--kind", "zip"][..],
            &["--title", TITLE, "--id", "20260101-000000", "--to", &from][..],
        ] {
            let args: Vec<&str> = std::iter::once(op).chain(rest.iter().copied()).collect();
            let (code, j) = cli(&root, &args);
            assert_eq!(code, 2, "{args:?}: {j}");
            assert!(
                j["error"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with(&format!("Unknown saves command {op}")),
                "{args:?}: {j}"
            );
        }
    }
    assert_eq!(snapshot(&t.0), before, "a refused command changed something");
    // The older backups, listed for the classic launcher: read only.
    let (code, j) = cli(&root, &["--saves-older", "--title", TITLE]);
    assert_eq!(code, 0, "{j}");
    let ids: Vec<&str> = j["backups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["save-20260102-000000", "20260101-000000"], "{j}");
    assert_eq!(snapshot(&t.0), before);
}

/// An older backup of each kind beside the saves of `root`: `backups\20260101-000000` (the older Back up now,
/// Restore or Import, with storage) and `auto-backups\save-20260102-000000` (before a Play), as they made them.
fn older_backups(root: &Path) {
    let own = tdir(root).join("backups").join("20260101-000000");
    let p = own.join(U).join(CFG);
    put(&p, "SARC0003", 2, &header("SARC0003", 3, "Mission D", 50.0, 5000));
    put(&p, "Player", 1, b"player-older");
    fs::create_dir_all(own.join("storage")).unwrap();
    fs::write(own.join("storage").join("s.bin"), b"storage-older").unwrap();
    fs::write(own.join("vicity-backup.txt"), b"Before an import").unwrap();
    let play = tdir(root).join("auto-backups").join("save-20260102-000000");
    put(
        &play.join(U).join(CFG),
        "SARC0001",
        2,
        &header("SARC0001", 1, "Mission A0", 5.0, 500),
    );
}

/// What both launchers could once change, as it is: the title's saves, its storage and the older backups.
fn guarded(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for part in ["saves", "storage", "backups", "auto-backups"] {
        let d = tdir(root).join(part);
        if d.exists() {
            out.insert(part.to_owned(), "DIR".to_owned());
            for (k, v) in snapshot(&d) {
                out.insert(format!("{part}/{k}"), v);
            }
        }
    }
    out
}

/// What Play would have found in a fresh install with a save shipped beside it: the title's storage and no saves,
/// `saves\start.zip`, an engine Windows will not run (no process is made: the game never starts), and a game folder.
fn play_fixture(t: &Tmp) -> (PathBuf, PathBuf) {
    let g = game_folder(&t.0, TITLE);
    fs::write(g.join("game.exe"), b"MZ").unwrap();
    let root = t.0.join("install");
    install(&root);
    fs::remove_dir_all(tdir(&root).join("saves")).unwrap();
    let bundled = t.0.join("bundled");
    source(&bundled);
    fs::create_dir_all(root.join("saves")).unwrap();
    zip_dir(&bundled, &root.join("saves").join("start.zip"));
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(root.join("bin").join(crate::names::ENGINE_EXE), b"MZ").unwrap();
    fs::write(
        root.join("vicity.ini"),
        format!(
            "Language=English\r\nSmoothOnce=4\r\nGameDir={}\r\nCacheDir={}\r\nMods=Off\r\nModMenu=Off\r\n\
             Multiplayer=Off\r\nUpscaler=FSR\r\nFrameGen=Off\r\nUltrawide=Off\r\nFrameRate=60\r\n",
            g.display(),
            t.0.join("cache").display()
        ),
    )
    .unwrap();
    (root, g)
}

/// This launcher's Play on `root` (`start::start`, what the window and `--play` run), to its last step: every step
/// before the engine's start runs, and the engine (an exe Windows refuses to run, so no process is ever made) is not
/// started.
fn play(root: &Path) {
    let hw = crate::hardware::Hardware::default();
    let choices = BTreeMap::new();
    let io = std::sync::Mutex::new(());
    let inp = crate::start::Input {
        selections: None,
        root,
        hw: &hw,
        detail_choices: &choices,
        io: &io,
    };
    let e = match crate::start::start(&inp, &|_| {}) {
        Ok((_, mut child)) => {
            let _ = child.kill();
            panic!("the stand-in engine started");
        }
        Err(e) => e,
    };
    let head = tr!("start.spawn_failed", error = "");
    let head = head.split('(').next().unwrap();
    assert!(e.starts_with(head), "Play stopped before the engine's start: {e}");
}

/// Play no longer brings in a save shipped beside the install: with no saves and `saves\start.zip`, this launcher's
/// start and the classic launcher's Start-GameNow both run every step up to the engine's start (never made here) and
/// leave no saves, the storage as it was, nothing moved aside, and the zip where it was.
#[test]
fn play_never_brings_a_save_in() {
    let _serial = lock_tests();
    let t = Tmp::new("bundled");
    let (root, g) = play_fixture(&t);
    let before = guarded(&root);
    let zip_before = snapshot(&root.join("saves"));
    let leftovers = |root: &Path| -> Vec<String> {
        fs::read_dir(root.join("data"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("save-backup-") || n.contains(".vicity-old"))
            .collect()
    };

    play(&root);
    assert!(!tdir(&root).join("saves").exists(), "Play made saves");
    assert_eq!(guarded(&root), before, "Play changed the saves or storage");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
    assert_eq!(snapshot(&root.join("saves")), zip_before);

    // The classic launcher's Start-GameNow, its engine start recorded instead of made.
    let (_, v) = classic(&root, &g, &["-Mode", "startnow"], &t.0.join("startnow.json"));
    assert!(v["error"].is_null(), "{v}");
    assert_eq!(v["started"], true, "{v}");
    assert!(!tdir(&root).join("saves").exists(), "the classic Play made saves");
    assert_eq!(guarded(&root), before, "the classic Play changed the saves or storage");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
    assert_eq!(snapshot(&root.join("saves")), zip_before);
}

/// Starting Play, opening the Saves page and every Saves action but Add, in both launchers, leave the saves, the
/// storage and the older backups byte for byte as they were: the lists, Compare from every kind of source (the
/// older backups included), Back up (it writes only its own new backup), and the folders (opened only when there).
#[test]
fn starting_play_opening_saves_and_every_action_but_add_leave_the_saves_as_they_are() {
    let _serial = lock_tests();
    let exe = built_exe();
    let t = Tmp::new("untouched");
    let (root, g) = play_fixture(&t);
    // This time with saves: the title's own and the older backups.
    let fresh = t.0.join("fresh");
    install(&fresh);
    fs::rename(tdir(&fresh).join("saves"), tdir(&root).join("saves")).unwrap();
    older_backups(&root);
    fs::copy(&exe, root.join("vicity.exe")).unwrap();
    let src = t.0.join("src");
    source(&src);
    let zip = t.0.join("src.zip");
    zip_dir(&src, &zip);
    let other = t.0.join("other");
    fs::create_dir_all(other.join("bin")).unwrap();
    fs::write(other.join("bin").join(crate::names::ENGINE_EXE), b"MZ").unwrap();
    source(&other.join("data").join(TITLE));
    let before = guarded(&root);
    let src_before = snapshot(&t.0.join("src"));

    // Play (both launchers): only its own copy of the saves beside them (auto-backups, pruned to 3) is new.
    play(&root);
    let (_, v) = classic(&root, &g, &["-Mode", "startnow"], &t.0.join("startnow.json"));
    assert_eq!(v["started"], true, "{v}");
    let after_play = guarded(&root);
    let mut kept = before.clone();
    kept.retain(|k, _| !k.starts_with("auto-backups"));
    let mut now = after_play.clone();
    now.retain(|k, _| !k.starts_with("auto-backups"));
    assert_eq!(now, kept, "Play changed the saves, storage or older backups");
    // Play's own copies (out of scope here, kept as they were): the older one still there among the newest 3.
    assert!(after_play.contains_key("auto-backups/save-20260102-000000"));
    let before = after_play;

    // Opening the Saves page: what the window and the classic launcher read.
    let shown = saves::list(&root, TITLE);
    assert_eq!(shown.slots.len(), 2);
    let olders: Vec<(String, String)> = older_list(&root, TITLE)
        .unwrap()
        .into_iter()
        .map(|b| (b.kind, b.id))
        .collect();
    assert!(olders.contains(&(s("own"), s("20260101-000000"))), "{olders:?}");
    assert!(olders.contains(&(s("play"), s("save-20260102-000000"))), "{olders:?}");
    list(&root, TITLE).unwrap();
    let _ = saves::presets(&root);
    for args in [
        &["--saves-list", "--title", TITLE][..],
        &["--saves-older", "--title", TITLE][..],
    ] {
        let (code, j) = cli(&root, args);
        assert_eq!(code, 0, "{args:?}: {j}");
    }
    assert_eq!(guarded(&root), before, "opening Saves changed something");

    // Compare from every kind of source, in both launchers' ways.
    let from_src = src.to_string_lossy().into_owned();
    let from_zip = zip.to_string_lossy().into_owned();
    let from_other = other
        .join("bin")
        .join(crate::names::ENGINE_EXE)
        .to_string_lossy()
        .into_owned();
    let made = crate::savesafe::backup(&root, TITLE, &dest(&root)).unwrap();
    let (code, j) = cli(&root, &["--saves-backup", "--title", TITLE, "--dest", &dest(&root)]);
    assert_eq!(code, 0, "{j}");
    let kinds: Vec<(&str, String)> = vec![
        ("folder", from_src.clone()),
        ("zip", from_zip.clone()),
        ("install", from_other.clone()),
        ("backup", made.id.clone()),
        ("own", s("20260101-000000")),
        ("play", s("save-20260102-000000")),
    ];
    for (kind, from) in &kinds {
        let p = compare(&root, TITLE, kind, from).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert!(!p.slots.is_empty(), "{kind}");
        let (code, j) = cli(
            &root,
            &["--saves-compare", "--title", TITLE, "--kind", kind, "--from", from],
        );
        assert_eq!(code, 0, "{kind}: {j}");
    }
    // An older backup's slot is offered as a new version (Add would place it beside the ones there).
    let p = compare(&root, TITLE, "own", "20260101-000000").unwrap();
    assert!(slot(&p, "SARC0003").add, "{:?}", slot(&p, "SARC0003"));

    // The folders: opened only when there, made by none.
    backups_folder(&root, TITLE).unwrap();
    assert_eq!(
        older_folder(&root, TITLE, "own", "20260101-000000").unwrap(),
        tdir(&root).join("backups").join("20260101-000000")
    );
    let (_, v) = classic(&root, &g, &["-Mode", "open"], &t.0.join("open.json"));
    assert!(v["opened"].is_string(), "{v}");
    let (_, v) = classic(
        &root,
        &g,
        &["-Mode", "older", "-From", "save-20260102-000000"],
        &t.0.join("older.json"),
    );
    assert_eq!(
        v["opened"],
        format!(
            "\"{}\"",
            tdir(&root)
                .join("auto-backups")
                .join("save-20260102-000000")
                .display()
        ),
        "{v}"
    );

    // Only the safe backups' own folder gained the two new backups; the saves, storage, older backups and the
    // sources are as they were.
    assert_eq!(guarded(&root), before, "a Saves action other than Add changed the saves");
    assert_eq!(snapshot(&t.0.join("src")), src_before);
}

/// The older backups as a Compare source: only an existing folder of the two older areas, by an id of their own
/// form, reached through no link; and no source that holds them (the install's data folder, a title folder) ever
/// shows what is inside them, the safe backups, an older import's set-aside saves, Tune's copy or a half-made copy.
#[test]
fn older_backups_are_compared_only_as_picked_and_never_rediscovered() {
    let t = Tmp::new("older");
    let root = t.0.join("install");
    install(&root);
    older_backups(&root);
    let saves_before = guarded(&root);
    // Ids that are not an older backup's, or not there.
    for (kind, id) in [
        ("own", "save-20260102-000000"),
        ("play", "20260101-000000"),
        ("own", "..\\saves"),
        ("own", "20260101-000000\\..\\..\\saves"),
        ("play", "save-20260109-000000"),
        ("older", "20260101-000000"),
    ] {
        assert!(compare(&root, TITLE, kind, id).is_err(), "{kind} {id}");
        assert!(older_folder(&root, TITLE, kind, id).is_err(), "{kind} {id}");
    }
    // A file where a backup would be is no backup.
    fs::write(tdir(&root).join("backups").join("20260103-000000"), b"x").unwrap();
    assert!(compare(&root, TITLE, "own", "20260103-000000").is_err());
    assert!(older_list(&root, TITLE)
        .unwrap()
        .iter()
        .all(|b| b.id != "20260103-000000"));
    fs::remove_file(tdir(&root).join("backups").join("20260103-000000")).unwrap();

    // Every copy of the saves beside them, in a parent folder picked as a source.
    let d = root.join("data");
    let other_copy = |at: PathBuf, n: &str| {
        put(
            &at.join(U).join(CFG),
            n,
            1,
            &header(n, 9, "Copy", 1.0, 1),
        );
    };
    other_copy(tdir(&root).join(AREA).join("20260105-000000-1"), "SARC0005");
    other_copy(d.join("save-backup-20260106-000000"), "SARC0006");
    other_copy(d.join("vicity-tune"), "SARC0007");
    other_copy(tdir(&root).join("SARC0008.add.part"), "SARC0008");
    other_copy(tdir(&root).join("saves.vicity-old"), "SARC0009");
    for from in [d.clone(), tdir(&root), root.clone()] {
        let p = compare(&root, TITLE, "folder", &from.to_string_lossy()).unwrap();
        let names: Vec<&str> = p.slots.iter().map(|x| x.container.as_str()).collect();
        for n in ["SARC0003", "SARC0005", "SARC0006", "SARC0007", "SARC0008", "SARC0009"] {
            assert!(
                !names.contains(&cont(n).as_str()),
                "{} rediscovered {n}: {names:?}",
                from.display()
            );
        }
        // (Picked whole, the older backup's own slot 1 of Play's copy is not found either.)
        assert!(p.slots.iter().all(|x| x
            .there
            .as_ref()
            .is_none_or(|s| s.slot.as_ref().is_none_or(|s| s.title != "Mission A0"))));
    }
    // Picked as an older backup, its slots are there.
    let p = compare(&root, TITLE, "own", "20260101-000000").unwrap();
    assert!(p.slots.iter().any(|x| x.container == cont("SARC0003")));
    // Through a link, refused.
    link_in_place(&tdir(&root).join("backups"));
    assert!(compare(&root, TITLE, "own", "20260101-000000").is_err());
    assert!(older_folder(&root, TITLE, "own", "20260101-000000").is_err());
    fs::remove_dir(tdir(&root).join("backups")).unwrap();
    fs::rename(
        tdir(&root).join("backups.real"),
        tdir(&root).join("backups"),
    )
    .unwrap();
    assert_eq!(guarded(&root), saves_before, "a compare changed something");
}
