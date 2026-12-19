//! Tests of `savesafe` and `safefs` on synthetic saves under %TEMP% (never a real install).

use super::*;
use std::fs;
use std::process::Command;

const TITLE: &str = "11223344";
const OTHER_TITLE: &str = "AABBCCDD";
const U: &str = "0009000000000001";
const CFG: &str = "00000000-0000-0000-0000-000011223344";

/// Zip entries: name and bytes.
type Entries = Vec<(String, Vec<u8>)>;
/// A folder of a test's tree, from the test's folder.
type Level = Box<dyn Fn(&Path) -> PathBuf>;

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "vicity-savesafe-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        // (Read-only files left by a test would stop the clean-up.)
        clear_readonly(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn clear_readonly(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        if m.file_type().is_dir() {
            clear_readonly(&e.path());
        } else if m.permissions().readonly() {
            let mut p = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = fs::set_permissions(e.path(), p);
        }
    }
}

fn header(slot: &str, index: u32, title: &str, pct: f32, saved: u64) -> Vec<u8> {
    let mut raw = vec![0u8; 0x200];
    raw[..4].copy_from_slice(b"ASAV");
    raw[8..12].copy_from_slice(&1u32.to_le_bytes());
    raw[0x20..0x28].copy_from_slice(&saved.to_le_bytes());
    for (i, u) in title.encode_utf16().enumerate() {
        raw[0x28 + i * 2..0x2A + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    raw[0x128..0x128 + slot.len()].copy_from_slice(slot.as_bytes());
    raw[0x158..0x15C].copy_from_slice(&pct.to_le_bytes());
    raw[0x15C..0x160].copy_from_slice(&index.to_le_bytes());
    raw
}

fn engine_manifest(name: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, name].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn cont(name: &str) -> String {
    engine_container_dir(name)
}

/// Version `n` of container `name` in the provider folder `prov`, holding `data` as blob 0.
fn put(prov: &Path, name: &str, n: u64, data: &[u8]) {
    let d = prov.join(cont(name)).join(format!("v{n}"));
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("0"), data).unwrap();
    fs::write(d.join("manifest"), engine_manifest(name, &["data"])).unwrap();
}

fn tdir(root: &Path) -> PathBuf {
    root.join("data").join(TITLE)
}

fn prov(root: &Path) -> PathBuf {
    tdir(root).join("saves").join(U).join(CFG)
}

/// An install with this title's saves (two story slots, two profiles, storage) and another title's.
fn install(root: &Path) {
    let p = prov(root);
    put(
        &p,
        "SARC0001",
        3,
        &header("SARC0001", 0, "Mission A", 10.0, 1000),
    );
    put(
        &p,
        "SARC0015",
        7,
        &header("SARC0015", 15, "(Autosave) Bridge", 12.0, 2000),
    );
    put(&p, "Player", 2, b"player-here");
    put(&p, "SettingsProfileSettings", 1, b"settings-here");
    fs::create_dir_all(tdir(root).join("storage")).unwrap();
    fs::write(tdir(root).join("storage").join("s.bin"), b"storage-here").unwrap();
    fs::write(tdir(root).join("settings.ini"), b"[x]").unwrap();
    let other = root.join("data").join(OTHER_TITLE).join("saves");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("keep.bin"), b"other title").unwrap();
    fs::write(root.join("vicity.ini"), "Language=English\r\n").unwrap();
}

/// A source folder (as another install's data folder holds it): slot 1 further on, a new slot 2, the same
/// Autosave, another profile and storage, and a file that is no save.
fn source(dir: &Path) {
    let p = dir.join("saves").join(U).join(CFG);
    put(
        &p,
        "SARC0001",
        5,
        &header("SARC0001", 0, "Mission B", 30.0, 3000),
    );
    put(
        &p,
        "SARC0002",
        1,
        &header("SARC0002", 1, "Mission C", 40.0, 4000),
    );
    put(
        &p,
        "SARC0015",
        2,
        &header("SARC0015", 15, "(Autosave) Bridge", 12.0, 2000),
    );
    put(&p, "Player", 9, b"player-there");
    fs::create_dir_all(dir.join("storage")).unwrap();
    fs::write(dir.join("storage").join("s.bin"), b"storage-there").unwrap();
    fs::write(dir.join("readme.txt"), b"hello").unwrap();
}

/// Every folder and file under `dir` (not following links: a link is recorded as one), with the files' bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, String> {
    fn go(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let m = fs::symlink_metadata(&p).unwrap();
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                out.insert(rel, "LINK".into());
            } else if m.is_dir() {
                out.insert(rel.clone(), "DIR".into());
                go(base, &p, out);
            } else {
                let data = fs::read(&p).unwrap();
                out.insert(rel, format!("{} {}", data.len(), sha(&data)));
            }
        }
    }
    let mut out = BTreeMap::new();
    go(dir, dir, &mut out);
    out
}

/// The entries of `after` that differ from `before` (added, changed or gone).
fn changes(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in after {
        if before.get(k) != Some(v) {
            out.push(format!("+ {k}"));
        }
    }
    for k in before.keys() {
        if !after.contains_key(k) {
            out.push(format!("- {k}"));
        }
    }
    out
}

fn junction(link: &Path, target: &Path) {
    let ok = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "mklink /J {}", link.display());
}

/// Moves `p` aside and puts a junction to it in its place.
fn link_in_place(p: &Path) {
    let real = p.with_extension("real");
    fs::rename(p, &real).unwrap();
    junction(p, &real);
}

fn s(x: &str) -> String {
    x.to_owned()
}

fn slot<'a>(p: &'a Preview, name: &str) -> &'a SlotDiff {
    p.slots.iter().find(|x| x.container == cont(name)).unwrap()
}

/// The whole flow as the window runs it: compare, back up, add the chosen slots.
fn flow(root: &Path, src: &Path, names: &[&str]) -> R<(Preview, SafeBackup, AddResult)> {
    let from = src.to_string_lossy().into_owned();
    let p = compare(root, TITLE, "folder", &from)?;
    let b = backup(root, TITLE)?;
    let chosen: Vec<String> = names.iter().map(|n| cont(n)).collect();
    let r = add(root, TITLE, "folder", &from, &chosen, &p.token, &b.id)?;
    Ok((p, b, r))
}

// ---- Compare ----

#[test]
fn compare_says_what_differs_and_writes_nothing() {
    let t = Tmp::new("compare");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let before = snapshot(&t.0);
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    assert_eq!(snapshot(&t.0), before, "compare wrote something");
    assert_eq!(p.title, TITLE);
    assert_eq!(p.dest, tdir(&root).display().to_string());
    assert!(p.problems.is_empty(), "{:?}", p.problems);
    let s1 = slot(&p, "SARC0001");
    assert_eq!(s1.state, State::Different);
    assert!(s1.add);
    assert_eq!(s1.new_version.as_deref(), Some("v4"));
    assert_eq!(s1.drops_here, ["v3"]);
    assert_eq!(
        s1.here.as_ref().unwrap().slot.as_ref().unwrap().title,
        "Mission A"
    );
    assert_eq!(
        s1.there.as_ref().unwrap().slot.as_ref().unwrap().title,
        "Mission B"
    );
    let s2 = slot(&p, "SARC0002");
    assert_eq!(
        (s2.state, s2.add, s2.new_version.as_deref()),
        (State::OnlyThere, true, Some("v1"))
    );
    assert!(s2.drops_here.is_empty());
    let s15 = slot(&p, "SARC0015");
    assert_eq!((s15.state, s15.add), (State::Same, false));
    // Profiles and storage are compared, never added.
    let pl = p
        .profiles
        .iter()
        .find(|x| x.name == cont("Player"))
        .unwrap();
    assert_eq!(pl.state, State::Different);
    let st = p
        .profiles
        .iter()
        .find(|x| x.name == cont("SettingsProfileSettings"))
        .unwrap();
    assert_eq!(st.state, State::OnlyHere);
    assert_eq!(p.storage.len(), 1);
    assert_eq!(p.storage[0].state, State::Different);
    assert!(!p.storage_note.is_empty());
    assert_eq!(p.ignored, ["readme.txt"]);

    // The same source as a zip, as another install and as a backup made here: the same answer, nothing written
    // (the backup's own folder aside).
    let zip = t.0.join("src.zip");
    zip_dir(&src, &zip);
    let before = snapshot(&t.0);
    let pz = compare(&root, TITLE, "zip", &zip.to_string_lossy()).unwrap();
    assert_eq!(snapshot(&t.0), before);
    assert_eq!(pz.slots.len(), p.slots.len());
    assert_eq!(slot(&pz, "SARC0001").new_version.as_deref(), Some("v4"));
    let other = t.0.join("other");
    fs::create_dir_all(other.join("data")).unwrap();
    source(&other.join("data").join(TITLE));
    let before = snapshot(&t.0);
    let pi = compare(&root, TITLE, "install", &other.to_string_lossy()).unwrap();
    assert_eq!(snapshot(&t.0), before);
    assert!(slot(&pi, "SARC0002").add);
    let b = backup(&root, TITLE).unwrap();
    let before = snapshot(&t.0);
    let pb = compare(&root, TITLE, "backup", &b.id).unwrap();
    assert_eq!(snapshot(&t.0), before);
    assert!(pb.slots.iter().all(|x| x.state == State::Same && !x.add));
}

/// A zip of `dir` (stored, names with `/`).
fn zip_dir(dir: &Path, to: &Path) {
    let snap = snapshot(dir);
    let mut entries = Vec::new();
    for (k, v) in &snap {
        if v != "DIR" {
            entries.push((k.clone(), fs::read(join(dir, k)).unwrap()));
        }
    }
    fs::write(to, raw_zip(&entries)).unwrap();
}

/// A stored zip of `entries` as given (the same name twice included), written by hand.
fn raw_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    fn crc32(d: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in d {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let off = out.len() as u32;
        let crc = crc32(data);
        let n = name.as_bytes();
        let mut local = Vec::new();
        local.extend_from_slice(b"PK\x03\x04");
        local.extend_from_slice(&[20, 0, 0, 8, 0, 0, 0, 0, 0, 0]); // version, flags (UTF-8), stored, time, date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(n.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(n);
        out.extend_from_slice(&local);
        out.extend_from_slice(data);
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&[20, 0, 20, 0, 0, 8, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(n.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]); // extra, comment, disk, internal attrs, external attrs (4)
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(n);
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn a_zip_with_an_unsafe_name_is_refused_whole() {
    let t = Tmp::new("zipnames");
    let root = t.0.join("install");
    install(&root);
    let good = header("SARC0002", 1, "C", 1.0, 1);
    let man = engine_manifest("SARC0002", &["data"]);
    let c = cont("SARC0002");
    let ok = vec![
        (format!("{c}/v1/0"), good.clone()),
        (format!("{c}/v1/manifest"), man.clone()),
    ];
    let cases: Vec<(&str, Entries)> = vec![
        ("traversal", vec![(s("../evil.bin"), b"x".to_vec())]),
        (
            "deeper traversal",
            vec![(format!("{c}/../../evil"), b"x".to_vec())],
        ),
        ("absolute", vec![(s("/evil.bin"), b"x".to_vec())]),
        ("drive", vec![(s("C:/evil.bin"), b"x".to_vec())]),
        ("backslash absolute", vec![(s("\\evil.bin"), b"x".to_vec())]),
        ("stream", vec![(s("a.bin:stream"), b"x".to_vec())]),
        ("device", vec![(s("NUL"), b"x".to_vec())]),
        (
            "device with extension",
            vec![(s("dir/COM1.txt"), b"x".to_vec())],
        ),
        ("trailing dot", vec![(s("dir./x"), b"x".to_vec())]),
        ("trailing space", vec![(s("x "), b"x".to_vec())]),
        (
            "duplicate",
            vec![
                (format!("{c}/v1/0"), good.clone()),
                (format!("{c}/v1/0"), b"other".to_vec()),
            ],
        ),
        (
            "case-only duplicate",
            vec![
                (format!("{c}/v1/0"), good.clone()),
                (format!("{}/v1/0", c.to_uppercase()), b"o".to_vec()),
            ],
        ),
        (
            "file and folder",
            vec![(s("a"), b"x".to_vec()), (s("a/b"), b"y".to_vec())],
        ),
    ];
    for (what, mut entries) in cases {
        entries.extend(ok.iter().cloned());
        let zip = t.0.join(format!("{}.zip", what.replace(' ', "-")));
        fs::write(&zip, raw_zip(&entries)).unwrap();
        let before = snapshot(&t.0);
        let r = compare(&root, TITLE, "zip", &zip.to_string_lossy());
        assert!(r.is_err(), "{what}: not refused");
        assert_eq!(snapshot(&t.0), before, "{what}: wrote something");
    }
    // The same entries without the bad one are fine.
    let zip = t.0.join("fine.zip");
    fs::write(&zip, raw_zip(&ok)).unwrap();
    assert!(
        slot(
            &compare(&root, TITLE, "zip", &zip.to_string_lossy()).unwrap(),
            "SARC0002"
        )
        .add
    );
}

/// A look (Compare, the list) holds what it reads open for deleting too: the game may tidy its saves meanwhile.
/// Anything that changes the saves holds them shut to that.
#[test]
fn a_look_never_stops_the_game_tidying() {
    let t = Tmp::new("look");
    let a = t.0.join("a");
    fs::create_dir_all(a.join("v1")).unwrap();
    fs::write(a.join("v1").join("0"), b"x").unwrap();
    let held = safefs::looking(|| safefs::pin(&a.join("v1"))).unwrap();
    fs::rename(a.join("v1"), a.join("v2")).unwrap();
    drop(held);
    let held = safefs::pin(&a.join("v2")).unwrap();
    assert!(fs::rename(a.join("v2"), a.join("v3")).is_err());
    drop(held);
    assert!(a.join("v2").is_dir());
}

// ---- Back up, Add, Undo ----

#[test]
fn back_up_add_and_undo() {
    let t = Tmp::new("flow");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let start = snapshot(&t.0);
    let (_, b, r) = flow(&root, &src, &["SARC0001", "SARC0002"]).unwrap();
    assert!(r.refused.is_empty(), "{:?}", r.refused);
    assert_eq!(r.added.len(), 2);
    // The backup holds the saves and storage as they were, byte for byte.
    let bdir = tdir(&root).join(AREA).join(&b.id);
    let orig = snapshot(&tdir(&root));
    for (k, v) in snapshot(&bdir.join("saves")) {
        assert_eq!(orig.get(&format!("saves/{k}")), Some(&v), "{k}");
    }
    assert_eq!(b.files, 9);
    assert_eq!(b.slots.len(), 2);
    // Every original file is as it was; what is new is the two versions and the backups' folder.
    let after = snapshot(&t.0);
    for (k, v) in &start {
        assert_eq!(after.get(k), Some(v), "{k} changed");
    }
    let rel_prov = format!("install/data/{TITLE}/saves/{U}/{CFG}");
    for k in changes(&start, &after) {
        let k = &k[2..];
        assert!(
            k.starts_with(&format!("install/data/{TITLE}/{AREA}"))
                || k.starts_with(&format!("{rel_prov}/{}/v4", cont("SARC0001")))
                || k.starts_with(&format!("{rel_prov}/{}", cont("SARC0002"))),
            "unexpected {k}"
        );
    }
    let v4 = prov(&root).join(cont("SARC0001")).join("v4");
    assert_eq!(
        fs::read(v4.join("0")).unwrap(),
        header("SARC0001", 0, "Mission B", 30.0, 3000)
    );
    assert!(
        prov(&root)
            .join(cont("SARC0001"))
            .join("v3")
            .join("0")
            .is_file()
    );
    // The window's list: both active, both can be undone, no leftovers.
    let l = list(&root, TITLE).unwrap();
    assert_eq!(l.backups.len(), 1);
    assert!(l.leftovers.is_empty(), "{:?}", l.leftovers);
    assert_eq!(l.added.len(), 2);
    assert!(
        l.added.iter().all(|a| a.status == "active" && a.can_undo),
        "{:?}",
        l.added
    );
    // Undo both: the saves are as they were; the versions are kept beside the backups.
    for a in &l.added {
        undo(&root, TITLE, &a.id).unwrap();
    }
    let undone = snapshot(&t.0);
    for k in changes(&start, &undone) {
        assert!(
            k[2..].starts_with(&format!("install/data/{TITLE}/{AREA}")),
            "unexpected {k}"
        );
    }
    let l = list(&root, TITLE).unwrap();
    assert!(l.added.iter().all(|a| a.status == "gone" && !a.can_undo));
    assert_eq!(l.leftovers.len(), 2);
    // A second Undo of the same record is refused and changes nothing.
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &l.added[0].id).is_err());
    assert_eq!(snapshot(&t.0), before);
}

#[test]
fn a_second_backup_gets_its_own_folder_and_taken_names_are_skipped() {
    let t = Tmp::new("ids");
    let root = t.0.join("install");
    install(&root);
    let area = tdir(&root).join(AREA);
    fs::create_dir_all(&area).unwrap();
    // Names a backup could take in the next few seconds, already there (one of each kind).
    let stamp = crate::start::stamp();
    fs::create_dir_all(area.join(&stamp)).unwrap();
    fs::write(area.join(&stamp).join("mine.txt"), b"not a backup").unwrap();
    fs::create_dir_all(area.join(format!("{stamp}-2{PART}"))).unwrap();
    let before = snapshot(&area);
    let a = backup(&root, TITLE).unwrap();
    let b = backup(&root, TITLE).unwrap();
    assert_ne!(a.id, b.id);
    assert_ne!(a.id, stamp);
    let after = snapshot(&area);
    for (k, v) in &before {
        assert_eq!(after.get(k), Some(v), "{k}");
    }
}

#[test]
fn a_stale_backup_or_a_changed_source_is_refused() {
    let t = Tmp::new("stale");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let b = backup(&root, TITLE).unwrap();
    // The game saved after the backup (and before the compare: what the window shows is now).
    put(
        &prov(&root),
        "SARC0015",
        8,
        &header("SARC0015", 15, "(Autosave) Later", 13.0, 2500),
    );
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let before = snapshot(&t.0);
    let e = add(
        &root,
        TITLE,
        "folder",
        &from,
        &[cont("SARC0001")],
        &p.token,
        &b.id,
    )
    .unwrap_err();
    assert!(e.contains(&b.id), "{e}");
    assert_eq!(snapshot(&t.0), before);
    // A fresh compare and backup; then the source changes before Add.
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let b = backup(&root, TITLE).unwrap();
    put(
        &src.join("saves").join(U).join(CFG),
        "SARC0001",
        6,
        &header("SARC0001", 0, "Mission D", 50.0, 5000),
    );
    let before = snapshot(&t.0);
    assert!(
        add(
            &root,
            TITLE,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id
        )
        .is_err()
    );
    assert_eq!(snapshot(&t.0), before);
    // A token of another compare, a backup id that is not one, a slot that cannot be added.
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    for (token, id, name) in [
        ("0".repeat(64), b.id.clone(), cont("SARC0001")),
        (p.token.clone(), s("20200101-000000"), cont("SARC0001")),
        (p.token.clone(), s("..\\..\\x"), cont("SARC0001")),
        (p.token.clone(), b.id.clone(), cont("SARC0009")),
        (p.token.clone(), b.id.clone(), cont("Player")),
    ] {
        assert!(
            add(
                &root,
                TITLE,
                "folder",
                &from,
                std::slice::from_ref(&name),
                &token,
                &id
            )
            .is_err(),
            "{id} {name}"
        );
        assert_eq!(snapshot(&t.0), before);
    }
}

#[test]
fn links_are_refused_at_every_level() {
    // Each level of the install's path, of the source's and of the backups' folder, a junction in turn.
    let levels: Vec<(&str, Level)> = vec![
        ("install", Box::new(|t: &Path| t.join("install"))),
        ("data", Box::new(|t: &Path| t.join("install").join("data"))),
        ("title", Box::new(|t: &Path| tdir(&t.join("install")))),
        (
            "saves",
            Box::new(|t: &Path| tdir(&t.join("install")).join("saves")),
        ),
        (
            "user",
            Box::new(|t: &Path| tdir(&t.join("install")).join("saves").join(U)),
        ),
        ("config", Box::new(|t: &Path| prov(&t.join("install")))),
        (
            "container",
            Box::new(|t: &Path| prov(&t.join("install")).join(cont("SARC0001"))),
        ),
        (
            "version",
            Box::new(|t: &Path| prov(&t.join("install")).join(cont("SARC0001")).join("v3")),
        ),
        (
            "storage",
            Box::new(|t: &Path| tdir(&t.join("install")).join("storage")),
        ),
        (
            "backups",
            Box::new(|t: &Path| tdir(&t.join("install")).join(AREA)),
        ),
        (
            "records",
            Box::new(|t: &Path| tdir(&t.join("install")).join(AREA).join(ADDED)),
        ),
        ("source", Box::new(|t: &Path| t.join("src"))),
        (
            "source saves",
            Box::new(|t: &Path| t.join("src").join("saves")),
        ),
        (
            "source container",
            Box::new(|t: &Path| {
                t.join("src")
                    .join("saves")
                    .join(U)
                    .join(CFG)
                    .join(cont("SARC0001"))
            }),
        ),
        (
            "source version",
            Box::new(|t: &Path| {
                t.join("src")
                    .join("saves")
                    .join(U)
                    .join(CFG)
                    .join(cont("SARC0001"))
                    .join("v5")
            }),
        ),
    ];
    for (what, at) in levels {
        let t = Tmp::new("links");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        fs::create_dir_all(tdir(&root).join(AREA).join(ADDED)).unwrap();
        link_in_place(&at(&t.0));
        let before = snapshot(&t.0);
        let r = flow(&root, &src, &["SARC0001"]);
        assert!(
            r.is_err(),
            "{what}: a link was followed: {:?}",
            r.map(|x| x.2)
        );
        assert_eq!(snapshot(&t.0), before, "{what}: something was written");
    }
    // A file symbolic link (needs the right to make one; skipped without it).
    let t = Tmp::new("filelink");
    let root = t.0.join("install");
    install(&root);
    let outside = t.0.join("outside.bin");
    fs::write(&outside, b"outside").unwrap();
    let f = tdir(&root).join("storage").join("link.bin");
    if std::os::windows::fs::symlink_file(&outside, &f).is_ok() {
        let before = snapshot(&t.0);
        assert!(backup(&root, TITLE).is_err());
        assert_eq!(snapshot(&t.0), before);
    } else {
        eprintln!("file symbolic links cannot be made here: that case was skipped");
    }
}

#[test]
fn hard_links_are_refused_where_they_matter() {
    // A source file with a second name elsewhere: refused.
    let t = Tmp::new("hard");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let blob = src
        .join("saves")
        .join(U)
        .join(CFG)
        .join(cont("SARC0001"))
        .join("v5")
        .join("0");
    fs::hard_link(&blob, t.0.join("alias.bin")).unwrap();
    let before = snapshot(&t.0);
    assert!(compare(&root, TITLE, "folder", &src.to_string_lossy()).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_file(t.0.join("alias.bin")).unwrap();
    // The game's own: an unchanged blob shared by two versions of one container. Fine.
    let c = src.join("saves").join(U).join(CFG).join(cont("SARC0002"));
    fs::create_dir_all(c.join("v2")).unwrap();
    fs::hard_link(c.join("v1").join("0"), c.join("v2").join("0")).unwrap();
    fs::write(
        c.join("v2").join("manifest"),
        engine_manifest("SARC0002", &["data"]),
    )
    .unwrap();
    assert!(
        slot(
            &compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap(),
            "SARC0002"
        )
        .add
    );
    // A file of the saves with a second name outside them: no backup.
    let mine = prov(&root).join(cont("Player")).join("v2").join("0");
    fs::hard_link(&mine, t.0.join("outside-alias.bin")).unwrap();
    let before = snapshot(&t.0);
    assert!(backup(&root, TITLE).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_file(t.0.join("outside-alias.bin")).unwrap();
    // A version Add put in, given a second name later: Undo refuses.
    let (_, _, r) = flow(&root, &src, &["SARC0001"]).unwrap();
    let v = prov(&root).join(cont("SARC0001")).join("v4").join("0");
    fs::hard_link(&v, t.0.join("later.bin")).unwrap();
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &r.added[0].id).is_err());
    assert_eq!(snapshot(&t.0), before);
}

#[test]
fn undo_refuses_what_is_not_as_add_left_it() {
    let t = Tmp::new("undo");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let (_, _, r) = flow(&root, &src, &["SARC0001"]).unwrap();
    let id = r.added[0].id.clone();
    let c = prov(&root).join(cont("SARC0001"));
    // Read-only.
    let f = c.join("v4").join("0");
    let mut perm = fs::metadata(&f).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&f, perm.clone()).unwrap();
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &id).is_err());
    assert_eq!(snapshot(&t.0), before);
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&f, perm).unwrap();
    // A file more.
    fs::write(c.join("v4").join("extra"), b"x").unwrap();
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &id).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_file(c.join("v4").join("extra")).unwrap();
    // Changed bytes.
    let orig = fs::read(&f).unwrap();
    fs::write(&f, b"changed").unwrap();
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &id).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::write(&f, &orig).unwrap();
    // The same bytes in another folder of that name: not the folder Add made.
    let moved = t.0.join("v4-moved");
    fs::rename(c.join("v4"), &moved).unwrap();
    copy_tree(&moved, &c.join("v4"));
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &id).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_dir_all(c.join("v4")).unwrap();
    fs::rename(&moved, c.join("v4")).unwrap();
    // Not the newest any more (the game saved after it).
    put(
        &prov(&root),
        "SARC0001",
        9,
        &header("SARC0001", 0, "Mission E", 60.0, 6000),
    );
    let before = snapshot(&t.0);
    assert!(undo(&root, TITLE, &id).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_dir_all(c.join("v9")).unwrap();
    // The only version left (the game removed v3 when it read v4): Undo would empty the slot.
    fs::remove_dir_all(c.join("v3")).unwrap();
    let before = snapshot(&t.0);
    let e = undo(&root, TITLE, &id).unwrap_err();
    assert!(e.contains(&r.backup), "{e}");
    assert_eq!(snapshot(&t.0), before);
    let l = list(&root, TITLE).unwrap();
    assert!(!l.added[0].can_undo);
}

#[test]
fn a_record_naming_something_add_did_not_make_is_refused() {
    let t = Tmp::new("record");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let (_, _, r) = flow(&root, &src, &["SARC0001"]).unwrap();
    let id = &r.added[0].id;
    let rec_path = tdir(&root)
        .join(AREA)
        .join(ADDED)
        .join(format!("{id}.json"));
    let rec: Record = serde_json::from_slice(&fs::read(&rec_path).unwrap()).unwrap();
    let c = format!("saves/{U}/{CFG}/{}", cont("SARC0001"));
    // Point it at the player's own version (with its real bytes), outside the saves, at a profile, above the saves.
    let v3 = |f: &str| format!("{c}/v3/{f}");
    let real = |f: &str| {
        let d = fs::read(join(&tdir(&root), &v3(f))).unwrap();
        Rec {
            path: v3(f),
            size: d.len() as u64,
            sha256: sha(&d),
        }
    };
    let forged = [
        Record {
            at: format!("{c}/v3"),
            top: format!("{c}/v3"),
            version: s("v3"),
            files: vec![real("0"), real("manifest")],
            ..rec.clone()
        },
        Record {
            at: s("storage/v1"),
            top: s("storage"),
            ..rec.clone()
        },
        Record {
            container: cont("Player"),
            at: format!("saves/{U}/{CFG}/{}/v2", cont("Player")),
            ..rec.clone()
        },
        Record {
            top: s("saves"),
            ..rec.clone()
        },
        Record {
            at: format!("{c}/../v4"),
            ..rec.clone()
        },
    ];
    for (i, f) in forged.iter().enumerate() {
        fs::write(&rec_path, serde_json::to_vec(f).unwrap()).unwrap();
        let before = snapshot(&t.0);
        assert!(
            undo(&root, TITLE, id).is_err(),
            "forged record {i} was followed"
        );
        assert_eq!(snapshot(&t.0), before, "forged record {i}");
    }
}

#[test]
fn what_cannot_be_added_says_why() {
    let t = Tmp::new("why");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let c = prov(&root).join(cont("SARC0001"));
    // The highest version number there is: no next one.
    fs::rename(c.join("v3"), c.join(format!("v{}", u64::MAX))).unwrap();
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    let s1 = slot(&p, "SARC0001");
    assert!(!s1.add, "{s1:?}");
    // One below: the version Add would put in fits, the game's next one would not.
    fs::rename(
        c.join(format!("v{}", u64::MAX)),
        c.join(format!("v{}", u64::MAX - 1)),
    )
    .unwrap();
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    assert!(!slot(&p, "SARC0001").add);
    fs::rename(
        c.join(format!("v{}", u64::MAX - 1)),
        c.join(format!("v{}", u64::MAX)),
    )
    .unwrap();
    // A version folder the game reads by another spelling (`v03` is version 3 too).
    fs::rename(c.join(format!("v{}", u64::MAX)), c.join("v03")).unwrap();
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    assert!(!slot(&p, "SARC0001").add);
    fs::rename(c.join("v03"), c.join("v3")).unwrap();
    // A container that differs only in letter case (its hash part).
    let sc = src.join("saves").join(U).join(CFG);
    let upper = {
        let n = cont("SARC0001");
        let (a, b) = n.split_once('~').unwrap();
        format!("{a}~{}", b.to_uppercase())
    };
    fs::rename(sc.join(cont("SARC0001")), sc.join(&upper)).unwrap();
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    let s1 = p
        .slots
        .iter()
        .find(|x| x.container.eq_ignore_ascii_case(&cont("SARC0001")))
        .unwrap();
    assert!(!s1.add, "{s1:?}");
    fs::rename(sc.join(&upper), sc.join(cont("SARC0001"))).unwrap();
    // A source version that is not as the game writes it: a missing manifest, a file more, a wrong name.
    let v5 = sc.join(cont("SARC0001")).join("v5");
    fs::write(v5.join("extra"), b"x").unwrap();
    assert!(
        !slot(
            &compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap(),
            "SARC0001"
        )
        .add
    );
    fs::remove_file(v5.join("extra")).unwrap();
    fs::write(v5.join("manifest"), engine_manifest("SARC0009", &["data"])).unwrap();
    assert!(
        !slot(
            &compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap(),
            "SARC0001"
        )
        .add
    );
    fs::remove_file(v5.join("manifest")).unwrap();
    assert!(
        !slot(
            &compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap(),
            "SARC0001"
        )
        .add
    );
    // Two copies of one slot in the source: neither is taken.
    put(
        &src.join("elsewhere"),
        "SARC0002",
        1,
        &header("SARC0002", 1, "C2", 1.0, 1),
    );
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    assert!(p.slots.iter().all(|x| x.container != cont("SARC0002")));
    assert!(!p.problems.is_empty());
}

#[test]
fn a_version_that_appears_before_the_move_is_never_touched() {
    for case in ["same number", "higher number"] {
        let t = Tmp::new("race");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE).unwrap();
        let n = if case == "same number" { 4 } else { 9 };
        set_before_move(Some(Box::new(move |c: &Path| {
            let d = c.join(format!("v{n}"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("0"), header("SARC0001", 0, "The game's", 70.0, 7000)).unwrap();
            fs::write(d.join("manifest"), engine_manifest("SARC0001", &["data"])).unwrap();
        })));
        let r = add(
            &root,
            TITLE,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
        );
        set_before_move(None);
        let r = r.unwrap();
        assert!(r.added.is_empty(), "{case}");
        assert_eq!(r.refused.len(), 1, "{case}");
        let c = prov(&root).join(cont("SARC0001"));
        // Theirs as they wrote it; the player's v3 as it was; ours not in the container.
        assert_eq!(
            fs::read(c.join(format!("v{n}")).join("0")).unwrap(),
            header("SARC0001", 0, "The game's", 70.0, 7000)
        );
        assert_eq!(
            fs::read(c.join("v3").join("0")).unwrap(),
            header("SARC0001", 0, "Mission A", 10.0, 1000)
        );
        let names: Vec<String> = fs::read_dir(&c)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let mut want = vec![s("v3"), format!("v{n}")];
        want.sort();
        let mut names = names;
        names.sort();
        assert_eq!(names, want, "{case}");
    }
}

/// Cuts every change of Back up and Add in turn (before it, and with the file half written): the original files
/// stay byte for byte, and the slot has either no new version or a complete one; anything else new is in the
/// backups' folder.
#[test]
fn an_interruption_at_any_change_leaves_the_old_saves_or_a_complete_new_version() {
    let t = Tmp::new("cuts");
    let template = t.0.join("template");
    install(&template.join("install"));
    source(&template.join("src"));
    let start = snapshot(&template);
    let want_v4 = header("SARC0001", 0, "Mission B", 30.0, 3000);
    let mut runs = 0;
    for torn in [false, true] {
        for k in 1.. {
            let run = t.0.join(format!("run-{torn}-{k}"));
            copy_tree(&template, &run);
            let root = run.join("install");
            safefs::cut_at(Some(k), torn);
            let r = flow(&root, &run.join("src"), &["SARC0001", "SARC0002"]);
            let seen = safefs::changes_seen();
            safefs::cut_at(None, false);
            runs += 1;
            let after = snapshot(&run);
            for (path, v) in &start {
                assert_eq!(
                    after.get(path),
                    Some(v),
                    "cut {k} (torn {torn}): {path} changed"
                );
            }
            let pv = format!("install/data/{TITLE}/saves/{U}/{CFG}");
            for ch in changes(&start, &after) {
                let p = &ch[2..];
                let ok = p.starts_with(&format!("install/data/{TITLE}/{AREA}"))
                    || p.starts_with(&format!("{pv}/{}/v4", cont("SARC0001")))
                    || p.starts_with(&format!("{pv}/{}", cont("SARC0002")));
                assert!(ok, "cut {k} (torn {torn}): {ch}");
            }
            // A new version is there whole or not at all.
            let v4 = prov(&root).join(cont("SARC0001")).join("v4");
            if v4.exists() {
                assert_eq!(fs::read(v4.join("0")).unwrap(), want_v4, "cut {k}");
                assert_eq!(
                    fs::read(v4.join("manifest")).unwrap(),
                    engine_manifest("SARC0001", &["data"])
                );
                assert_eq!(fs::read_dir(&v4).unwrap().count(), 2);
            }
            let c2 = prov(&root).join(cont("SARC0002"));
            if c2.exists() {
                assert_eq!(fs::read_dir(&c2).unwrap().count(), 1, "cut {k}");
                assert_eq!(fs::read_dir(c2.join("v1")).unwrap().count(), 2, "cut {k}");
            }
            // The list reads whatever was left, and says what is a leftover.
            let l = list(&root, TITLE).unwrap();
            for a in &l.added {
                assert!(
                    a.status == "active" || a.status == "notPlaced",
                    "cut {k}: {a:?}"
                );
            }
            let _ = fs::remove_dir_all(&run);
            if seen < k {
                assert!(r.is_ok(), "the whole flow without a cut: {r:?}");
                break;
            }
            assert!(k < 500);
        }
    }
    assert!(runs > 40, "only {runs} runs");
    // Undo cut at its one change: the version stays.
    let run = t.0.join("undo");
    copy_tree(&template, &run);
    let root = run.join("install");
    let (_, _, r) = flow(&root, &run.join("src"), &["SARC0001"]).unwrap();
    let before = snapshot(&run);
    safefs::cut_at(Some(1), false);
    let u = undo(&root, TITLE, &r.added[0].id);
    safefs::cut_at(None, false);
    assert!(u.is_err());
    assert_eq!(snapshot(&run), before);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &t);
        } else {
            fs::copy(e.path(), &t).unwrap();
        }
    }
}

/// Another writer (as the game writes: a finished `v<n>.new` renamed to `v<n>`) adds versions while Back up and Add
/// run, a fixed number of times. Whatever happens, none of its versions is lost or changed, and when one of Add's is
/// the newest, every version below it is in the backup made for it.
#[test]
fn a_writer_at_the_same_time_loses_nothing() {
    let t = Tmp::new("writer");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let c = prov(&root).join(cont("SARC0001"));
    let writer = {
        let c = c.clone();
        std::thread::spawn(move || {
            let mut made = Vec::new();
            for i in 0..60u64 {
                let n = fs::read_dir(&c)
                    .unwrap()
                    .flatten()
                    .filter_map(|e| engine_version(&e.file_name().to_string_lossy()))
                    .max()
                    .unwrap_or(0)
                    + 1;
                let stage = c.join(format!("v{n}.new"));
                let _ = fs::create_dir_all(&stage);
                let data = header("SARC0001", 0, &format!("Writer {i}"), 1.0, 100 + i);
                if fs::write(stage.join("0"), &data).is_err()
                    || fs::write(
                        stage.join("manifest"),
                        engine_manifest("SARC0001", &["data"]),
                    )
                    .is_err()
                {
                    continue;
                }
                // Not over a version there now (a directory is never replaced by this rename).
                if fs::rename(&stage, c.join(format!("v{n}"))).is_ok() {
                    made.push((n, data));
                }
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            made
        })
    };
    let mut results = Vec::new();
    for _ in 0..8 {
        if let Ok(r) = flow(&root, &src, &["SARC0001"]) {
            results.push(r);
        }
    }
    let made = writer.join().unwrap();
    assert!(!made.is_empty(), "the writer wrote nothing");
    // (While it wrote, every flow may have been refused.) After it, whatever it left: the slot is the source's
    // already (an Add went through and is the newest), or one more goes through now.
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    let now = slot(&p, "SARC0001");
    if now.add {
        let last = flow(&root, &src, &["SARC0001"]).unwrap();
        assert_eq!(last.2.added.len(), 1, "{:?}", last.2.refused);
        results.push(last);
    } else {
        assert_eq!(now.state, State::Same, "{now:?}");
    }
    for (n, data) in &made {
        assert_eq!(
            &fs::read(c.join(format!("v{n}")).join("0")).unwrap(),
            data,
            "the writer's v{n}"
        );
    }
    let top = fs::read_dir(&c)
        .unwrap()
        .flatten()
        .filter_map(|e| engine_version(&e.file_name().to_string_lossy()))
        .max()
        .unwrap();
    for (_, b, r) in &results {
        for a in &r.added {
            if a.version == format!("v{top}") {
                let manifest: BackupManifest = serde_json::from_slice(
                    &fs::read(tdir(&root).join(AREA).join(&b.id).join(MANIFEST)).unwrap(),
                )
                .unwrap();
                for (n, _) in made.iter().filter(|(n, _)| *n < top) {
                    let p = format!("saves/{U}/{CFG}/{}/v{n}/0", cont("SARC0001"));
                    assert!(
                        manifest.files.iter().any(|f| f.path == p),
                        "v{n} is in no backup"
                    );
                }
            }
        }
    }
}

// ---- both launchers on one fixture ----

/// The window's path (the title the launcher has selected, read as `with_saves` reads it) and the classic
/// launcher's (`vicity.ps1`'s functions calling a built `vicity.exe --saves-*`, with the title selected in its form
/// while another is saved) on identical installs: the same trees after, nothing new outside the title's folder.
#[test]
fn both_launchers_leave_the_same_tree() {
    let exe = std::env::var_os("VICITY_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("vicity.exe")
        });
    assert!(
        exe.is_file(),
        "build vicity.exe first (cargo build): {} is missing",
        exe.display()
    );
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let t = Tmp::new("e2e");
    // One game folder per title, shared by both installs (outside them).
    let game = |id: &str| {
        let g = t.0.join(format!("game-{id}"));
        fs::create_dir_all(&g).unwrap();
        fs::write(
            g.join("MicrosoftGame.Config"),
            format!("<Game><ExecutableList><Executable Name=\"game.exe\" /></ExecutableList><TitleId>{id}</TitleId></Game>"),
        )
        .unwrap();
        g
    };
    let (gx, gy) = (game(TITLE), game(OTHER_TITLE));
    let src = t.0.join("src");
    source(&src);
    let template = t.0.join("template");
    install(&template);
    fs::write(
        template.join("vicity.ini"),
        format!("Language=English\r\nGameDir={}\r\n", gx.display()),
    )
    .unwrap();
    fs::copy(&exe, template.join("vicity.exe")).unwrap();
    let (a, b) = (t.0.join("a"), t.0.join("b"));
    copy_tree(&template, &a);
    copy_tree(&template, &b);
    // The classic launcher's own install has the other title saved; its form has this one selected.
    fs::write(
        b.join("vicity.ini"),
        format!("Language=English\r\nGameDir={}\r\n", gy.display()),
    )
    .unwrap();
    let chosen = [cont("SARC0001"), cont("SARC0002")];

    // The window's path.
    let tid = crate::saved(&a).1.unwrap();
    assert_eq!(tid, TITLE);
    let from = src.to_string_lossy().into_owned();
    let p = compare(&a, &tid, "folder", &from).unwrap();
    let bk = backup(&a, &tid).unwrap();
    let ra = add(&a, &tid, "folder", &from, &chosen, &p.token, &bk.id).unwrap();
    assert_eq!(ra.added.len(), 2);

    // The classic launcher's.
    let out = t.0.join("classic.json");
    let ps = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(
            repo.join("launcher")
                .join("tools")
                .join("savesmin-classic.ps1"),
        )
        .arg("-Root")
        .arg(&b)
        .arg("-GameDir")
        .arg(&gx)
        .args(["-Kind", "folder", "-From"])
        .arg(&src)
        .arg("-Slots")
        .arg(chosen.join(","))
        .arg("-Out")
        .arg(&out)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&ps.stdout).into_owned() + &String::from_utf8_lossy(&ps.stderr);
    assert!(ps.status.success(), "classic driver failed: {said}");
    let classic: serde_json::Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    assert_eq!(classic["title"], TITLE, "{classic}");
    let dest_b = tdir(&b).display().to_string();
    let prompts = classic["prompts"].to_string();
    assert!(
        prompts.contains(TITLE),
        "the prompt does not name the title: {prompts}"
    );
    assert!(
        prompts.contains(&dest_b.replace('\\', "\\\\")),
        "the prompt does not name {dest_b}: {prompts}"
    );
    assert_eq!(
        classic["add"]["added"].as_array().map(Vec::len),
        Some(2),
        "{classic}"
    );

    // The same trees (ids from the time aside), the settings file aside (it names another title in b).
    let norm = |m: BTreeMap<String, String>, root: &Path| -> BTreeMap<String, String> {
        m.into_iter()
            .filter(|(k, _)| k != "vicity.ini")
            .map(|(k, v)| {
                let v = if v.starts_with(|c: char| c.is_ascii_digit()) && k.ends_with(".json") {
                    // Records and manifests name ids, and records the folder's place on the volume: compared
                    // with those taken out.
                    let text = fs::read_to_string(join(root, &k)).unwrap();
                    let mut j: serde_json::Value = serde_json::from_str(&unstamp(&text)).unwrap();
                    if let Some(o) = j.as_object_mut() {
                        o.remove("volume");
                        o.remove("index");
                    }
                    format!("json {}", sha(j.to_string().as_bytes()))
                } else {
                    v
                };
                (unstamp(&k), v)
            })
            .collect()
    };
    let (sa, sb) = (norm(snapshot(&a), &a), norm(snapshot(&b), &b));
    assert_eq!(
        changes(&sa, &sb),
        Vec::<String>::new(),
        "the two launchers left different trees"
    );
    // Nothing new outside the title's folder in either.
    let st = snapshot(&template);
    for (name, root) in [("window", &a), ("classic", &b)] {
        for ch in changes(&st, &snapshot(root)) {
            if ch == "+ vicity.ini" && name == "classic" {
                continue;
            }
            assert!(
                ch[2..].starts_with(&format!("data/{TITLE}/")),
                "{name}: {ch}"
            );
        }
    }
}

/// `s` with every id from the time (`yyyyMMdd-HHmmss`, `-<n>`) replaced by `ID`.
fn unstamp(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let is =
            |j: usize, n: usize| b.len() >= j + n && b[j..j + n].iter().all(u8::is_ascii_digit);
        if is(i, 8) && b.get(i + 8) == Some(&b'-') && is(i + 9, 6) {
            i += 15;
            if b.get(i) == Some(&b'-') && is(i + 1, 1) {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push_str("ID");
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}
