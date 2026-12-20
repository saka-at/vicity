//! Round 5 of #142: the older backups are listed as Compare and Open folder reach them (no link anywhere), the
//! launcher's own backup and work folders are never compared as a saves folder, and the command line takes one
//! saves command at a time. Fixtures under %TEMP% only; no game.

use super::*;
use crate::i18n::tr;
use crate::saves;
use crate::savesafe::{AREA, compare, older_folder, older_list};

/// An older backup of each kind beside the saves of `root`, as they were made (the same as `retired.rs` makes):
/// `backups\20260101-000000` with a note and storage, and `auto-backups\save-20260102-000000`.
fn older_backups(root: &Path) {
    let own = tdir(root).join("backups").join("20260101-000000");
    let p = own.join(U).join(CFG);
    put(
        &p,
        "SARC0003",
        2,
        &header("SARC0003", 3, "Mission D", 50.0, 5000),
    );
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

/// What the listing shows of each older backup: (kind, id, note, the titles of its slots).
type Shown = Vec<(String, String, String, Vec<String>)>;

fn shown(root: &Path) -> Shown {
    saves::list(root, TITLE)
        .backups
        .into_iter()
        .map(|b| {
            let titles = b.slots.into_iter().map(|s| s.title).collect();
            (b.kind, b.id, b.note, titles)
        })
        .collect()
}

/// Every older backup the listing shows can be opened by its id (Open folder), and, with no link in the title's
/// folder (Compare refuses a link anywhere there), compared: the listing reaches no more than they do.
fn listed_is_reachable(root: &Path, compared: bool) {
    for b in older_list(root, TITLE).unwrap() {
        older_folder(root, TITLE, &b.kind, &b.id)
            .unwrap_or_else(|e| panic!("{} {}: {e}", b.kind, b.id));
        if compared {
            compare(root, TITLE, &b.kind, &b.id)
                .unwrap_or_else(|e| panic!("{} {}: {e}", b.kind, b.id));
        }
    }
}

/// Moves the folder `p` to `away` (outside every folder the listing reads) and puts a junction to it in its place.
fn link_away(p: &Path, away: &Path) {
    fs::rename(p, away).unwrap();
    junction(p, away);
}

/// Puts the folder moved by [`link_away`] back.
fn unlink_away(p: &Path, away: &Path) {
    fs::remove_dir(p).unwrap();
    fs::rename(away, p).unwrap();
}

/// Review of the retire change, Medium 1: the listing of the older backups (window and `--saves-older`) holds every
/// folder from the volume's root down while it reads, and reads through no link: a backup, a folder in it or above
/// it reached through a junction is not listed (or shows no slot), a note or a slot header that is a link or a hard
/// link is not read, nor a note too long. Compare and Open folder refuse what the listing leaves out.
#[test]
fn the_older_listing_reads_through_no_link() {
    let t = Tmp::new("r5-list");
    let root = t.0.join("install");
    install(&root);
    older_backups(&root);
    let before = snapshot(&t.0);
    let base = shown(&root);
    assert_eq!(base.len(), 2, "{base:?}");
    let own = |v: &Shown| v.iter().find(|b| b.1 == "20260101-000000").cloned();
    let play = |v: &Shown| v.iter().find(|b| b.1 == "save-20260102-000000").cloned();
    let o = own(&base).unwrap();
    assert!(!o.2.is_empty(), "{o:?}");
    assert_eq!(o.3, ["Mission D"]);
    assert_eq!(play(&base).unwrap().3, ["Mission A0"]);
    listed_is_reachable(&root, true);

    let own_dir = tdir(&root).join("backups").join("20260101-000000");
    let c3 = own_dir.join(U).join(CFG).join(cont("SARC0003"));

    // A folder reached through a junction: above the backups, the backups' folder, the backup, in the backup.
    for (p, gone, no_slots) in [
        (tdir(&root), true, false),
        (tdir(&root).join("backups"), true, false),
        (own_dir.clone(), true, false),
        (own_dir.join(U), false, true),
        (c3.clone(), false, true),
        (c3.join("v2"), false, true),
    ] {
        let gone_to = t.0.join("linked");
        link_away(&p, &gone_to);
        let now = shown(&root);
        if gone {
            assert!(own(&now).is_none(), "{}: {now:?}", p.display());
            assert!(compare(&root, TITLE, "own", "20260101-000000").is_err());
            assert!(older_folder(&root, TITLE, "own", "20260101-000000").is_err());
        }
        if no_slots {
            // (Listed with its note, no slot read through the link; Compare refuses the backup whole, as it refuses
            // a link anywhere in what it reads, and says so.)
            let o = own(&now).unwrap();
            assert!(o.3.is_empty(), "{}: {o:?}", p.display());
            assert!(!o.2.is_empty(), "{}: the note went too", p.display());
            assert!(older_folder(&root, TITLE, "own", "20260101-000000").is_ok());
            assert!(compare(&root, TITLE, "own", "20260101-000000").is_err());
        }
        if p != tdir(&root) {
            if gone {
                listed_is_reachable(&root, false);
            }
            // (Play's backup, not on that path, is still there as it was.)
            assert_eq!(play(&now), play(&base), "{}", p.display());
        } else {
            assert!(now.is_empty(), "{now:?}");
        }
        unlink_away(&p, &gone_to);
        assert_eq!(shown(&root), base, "{}", p.display());
    }

    // A note or a slot header that is a hard link (one name of a file kept elsewhere too): not read.
    let note = own_dir.join("vicity-backup.txt");
    let head = c3.join("v2").join("0");
    let away = t.0.join("away");
    for (f, what) in [(&note, "note"), (&head, "header")] {
        fs::rename(f, &away).unwrap();
        fs::hard_link(&away, f).unwrap();
        let o = own(&shown(&root)).unwrap();
        match what {
            "note" => assert!(o.2.is_empty() && o.3 == ["Mission D"], "{o:?}"),
            _ => assert!(o.3.is_empty() && !o.2.is_empty(), "{o:?}"),
        }
        fs::remove_file(f).unwrap();
        fs::rename(&away, f).unwrap();
        assert_eq!(shown(&root), base, "{what}");
    }
    // The same as a symbolic link, where this account may make one (Developer Mode or an administrator).
    for (f, what) in [(&note, "note"), (&head, "header")] {
        fs::rename(f, &away).unwrap();
        if std::os::windows::fs::symlink_file(&away, f).is_ok() {
            let o = own(&shown(&root)).unwrap();
            match what {
                "note" => assert!(o.2.is_empty() && o.3 == ["Mission D"], "{o:?}"),
                _ => assert!(o.3.is_empty() && !o.2.is_empty(), "{o:?}"),
            }
            fs::remove_file(f).unwrap();
        }
        fs::rename(&away, f).unwrap();
        assert_eq!(shown(&root), base, "{what}");
    }
    // A note longer than a note is: not read (the slots still are).
    let kept = fs::read(&note).unwrap();
    fs::write(&note, vec![b'x'; 4097]).unwrap();
    let o = own(&shown(&root)).unwrap();
    assert!(o.2.is_empty() && o.3 == ["Mission D"], "{o:?}");
    fs::write(&note, vec![b'x'; 4096]).unwrap();
    assert_eq!(own(&shown(&root)).unwrap().2.len(), 4096);
    fs::write(&note, &kept).unwrap();

    assert_eq!(shown(&root), base);
    assert_eq!(snapshot(&t.0), before, "the listing changed something");
}

/// Review of the retire change, Medium 2: a folder of the launcher's own (an older backup or the folder of them, a
/// safe backup or their folder, Tune's copy, what an older import set aside, a copy being made), or anything in
/// one, picked as a folder to compare is refused, in the window and on the command line. Older backups are compared
/// only as picked as one; the folders above them still compare without finding them; a player's own folder of the
/// same name elsewhere still compares.
#[test]
fn a_managed_folder_is_never_compared_as_a_saves_folder() {
    let _serial = lock_tests();
    let exe = built_exe();
    let t = Tmp::new("r5-managed");
    let root = t.0.join("install");
    install(&root);
    fs::copy(&exe, root.join("vicity.exe")).unwrap();
    older_backups(&root);
    let d = root.join("data");
    let td = tdir(&root);
    let copy_at = |at: PathBuf, n: &str| {
        put(&at.join(U).join(CFG), n, 1, &header(n, 9, "Copy", 1.0, 1));
    };
    copy_at(
        td.join(AREA).join(format!("{TITLE}-20260105-000000-1")),
        "SARC0005",
    );
    copy_at(d.join("save-backup-20260106-000000"), "SARC0006");
    copy_at(d.join("vicity-tune"), "SARC0007");
    copy_at(td.join("SARC0008.add.part"), "SARC0008");
    copy_at(td.join("saves.vicity-old"), "SARC0009");
    let before = snapshot(&t.0);

    let own = td.join("backups").join("20260101-000000");
    for (p, name) in [
        (td.join("backups"), "backups"),
        (own.clone(), "backups"),
        (own.join(U).join(CFG), "backups"),
        (td.join("Auto-Backups"), "Auto-Backups"),
        (
            td.join("auto-backups").join("save-20260102-000000"),
            "auto-backups",
        ),
        (td.join(AREA), AREA),
        (
            td.join(AREA).join(format!("{TITLE}-20260105-000000-1")),
            AREA,
        ),
        (d.join("vicity-tune"), "vicity-tune"),
        (
            d.join("save-backup-20260106-000000"),
            "save-backup-20260106-000000",
        ),
        (td.join("SARC0008.add.part"), "SARC0008.add.part"),
        (td.join("saves.vicity-old"), "saves.vicity-old"),
        // (Reached with `..`: where it ends up counts.)
        (own.join(".."), "backups"),
        (td.join("saves").join("..").join("backups"), "backups"),
    ] {
        let from = p.to_string_lossy().into_owned();
        let e = compare(&root, TITLE, "folder", &from)
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            e,
            tr!("savesafe.managed_folder", path = p.display(), name = name),
            "{from}"
        );
        let (code, j) = cli(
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
        assert_eq!(code, 1, "{from}: {j}");
        assert!(
            j["error"]
                .as_str()
                .unwrap_or("")
                .contains("launcher's own backup or work folders"),
            "{from}: {j}"
        );
    }
    // A relative path is worked out from where the command runs (the install), the same as Windows does.
    let (code, j) = cli(
        &root,
        &[
            "--saves-compare",
            "--title",
            TITLE,
            "--kind",
            "folder",
            "--from",
            &format!("data\\{TITLE}\\backups\\20260101-000000"),
        ],
    );
    assert_eq!(code, 1, "{j}");
    assert!(
        j["error"]
            .as_str()
            .unwrap_or("")
            .contains("launcher's own backup or work folders"),
        "{j}"
    );

    // The folders above still compare, and find none of the launcher's copies.
    for from in [d.clone(), td.clone(), root.clone()] {
        let p = compare(&root, TITLE, "folder", &from.to_string_lossy()).unwrap();
        let names: Vec<&str> = p.slots.iter().map(|x| x.container.as_str()).collect();
        for n in [
            "SARC0003", "SARC0005", "SARC0006", "SARC0007", "SARC0008", "SARC0009",
        ] {
            assert!(
                !names.contains(&cont(n).as_str()),
                "{} found {n}",
                from.display()
            );
        }
    }
    // Picked as what they are, the older backups compare.
    assert!(compare(&root, TITLE, "own", "20260101-000000").is_ok());
    assert!(compare(&root, TITLE, "play", "save-20260102-000000").is_ok());
    // A player's own folders of those names, not beside a title's saves, are saves folders like any other.
    for mine in [
        t.0.join("mine").join("backups"),
        t.0.join("cafe").join("backups"),
        t.0.join("data").join("auto-backups"),
    ] {
        source(&mine);
        let p = compare(&root, TITLE, "folder", &mine.to_string_lossy())
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!p.slots.is_empty(), "{}", mine.display());
    }
    for mine in ["mine", "cafe", "data"] {
        fs::remove_dir_all(t.0.join(mine)).unwrap();
    }
    assert_eq!(
        snapshot(&t.0),
        before,
        "a refused compare changed something"
    );
}

/// Review of the retire change, Low 4: the command line takes one saves command. Two (the same twice included), or
/// a retired one anywhere on the line, in either order, are refused (exit 2) before anything is read or made.
#[test]
fn one_saves_command_at_a_time() {
    let _serial = lock_tests();
    let exe = built_exe();
    let t = Tmp::new("r5-cli");
    let root = t.0.join("install");
    install(&root);
    fs::copy(&exe, root.join("vicity.exe")).unwrap();
    older_backups(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let to = dest(&root);
    let before = snapshot(&t.0);
    let unknown = |op: &str| format!("Unknown saves command {op}");
    let one = "Give one saves command at a time".to_owned();
    let backup: &[&str] = &["--saves-backup", "--title", TITLE, "--dest", &to];
    let compare_args: &[&str] = &[
        "--saves-compare",
        "--title",
        TITLE,
        "--kind",
        "folder",
        "--from",
        &from,
    ];
    let add: &[&str] = &[
        "--saves-add",
        "--title",
        TITLE,
        "--dest",
        &to,
        "--kind",
        "folder",
        "--from",
        &from,
        "--slots",
        "SARC0002",
        "--token",
        "x",
        "--backup",
        "x",
    ];
    let cat = |a: &[&str], b: &[&str]| -> Vec<String> {
        a.iter().chain(b).map(|s| s.to_string()).collect()
    };
    let cases: Vec<(Vec<String>, String)> = vec![
        (
            cat(backup, &["--saves-restore"]),
            unknown("--saves-restore"),
        ),
        (
            cat(&["--saves-restore"], backup),
            unknown("--saves-restore"),
        ),
        (
            cat(backup, &["--saves-export", "--to", &from]),
            unknown("--saves-export"),
        ),
        (
            cat(
                &["--title", TITLE, "--saves-import", "--from", &from],
                &["--saves-list"],
            ),
            unknown("--saves-import"),
        ),
        (cat(backup, &["--saves-list"]), one.clone()),
        (cat(&["--saves-list"], backup), one.clone()),
        (cat(compare_args, &["--saves-add"]), one.clone()),
        (cat(add, &["--saves-compare"]), one.clone()),
        (cat(compare_args, add), one.clone()),
        (cat(add, compare_args), one.clone()),
        (cat(backup, &["--saves-backup"]), one.clone()),
        (
            cat(&["--saves-older"], &["--saves-list", "--title", TITLE]),
            one.clone(),
        ),
    ];
    for (args, says) in &cases {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, j) = cli(&root, &a);
        assert_eq!(code, 2, "{a:?}: {j}");
        let e = j["error"].as_str().unwrap_or("");
        assert!(e.starts_with(says.as_str()), "{a:?}: {j}");
        assert_eq!(snapshot(&t.0), before, "{a:?} changed something");
    }
    // One command alone still runs.
    let (code, j) = cli(&root, backup);
    assert_eq!(code, 0, "{j}");
    assert_ne!(snapshot(&t.0), before);
}
