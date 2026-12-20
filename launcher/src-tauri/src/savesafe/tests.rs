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
    // The Autosave's mark (`saves.rs`: 0x10000 at 0x150 on the Autosave).
    if index == 15 {
        raw[0x150..0x154].copy_from_slice(&0x10000u32.to_le_bytes());
    }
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
        &header("SARC0001", 1, "Mission A", 10.0, 1000),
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
        &header("SARC0001", 1, "Mission B", 30.0, 3000),
    );
    put(
        &p,
        "SARC0002",
        1,
        &header("SARC0002", 2, "Mission C", 40.0, 4000),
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

/// The title's folder as the window shows it (the compare's `dest`).
fn dest(root: &Path) -> String {
    tdir(root).display().to_string()
}

/// `savesafe::add` with the game not running (the tests where the game starts meanwhile call `super::add`).
#[allow(clippy::too_many_arguments)]
fn add(
    root: &Path,
    title: &str,
    dest: &str,
    kind: &str,
    from: &str,
    chosen: &[String],
    token: &str,
    backup_id: &str,
) -> R<AddResult> {
    super::add(
        root,
        title,
        dest,
        kind,
        from,
        chosen,
        token,
        backup_id,
        &|| false,
    )
}

/// The tests that take the session's save-change lock (`SaveLock`) or start a process that does (vicity.exe's
/// `--saves-*`, the classic driver), one at a time.
fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `f` with the limits `l` (on this thread).
fn with_limits<T>(l: Limits, f: impl FnOnce() -> T) -> T {
    TEST_LIMITS.with(|c| c.set(Some(l)));
    let r = f();
    TEST_LIMITS.with(|c| c.set(None));
    r
}

/// The repository's folder.
fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// A game folder for title `id` in `dir` (what the launchers read the title from).
fn game_folder(dir: &Path, id: &str) -> PathBuf {
    let g = dir.join(format!("game-{id}"));
    fs::create_dir_all(&g).unwrap();
    fs::write(
        g.join("MicrosoftGame.Config"),
        format!("<Game><ExecutableList><Executable Name=\"game.exe\" /></ExecutableList><TitleId>{id}</TitleId></Game>"),
    )
    .unwrap();
    g
}

/// The classic driver (`launcher\tools\savesmin-classic.ps1`) run on the install `root` with the game folder
/// `game` and `args` (its -Mode and the rest): its exit code and its -Out answer.
fn classic(root: &Path, game: &Path, args: &[&str], out: &Path) -> (i32, serde_json::Value) {
    let ps = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(
            repo()
                .join("launcher")
                .join("tools")
                .join("savesmin-classic.ps1"),
        )
        .arg("-Root")
        .arg(root)
        .arg("-GameDir")
        .arg(game)
        .args(args)
        .arg("-Out")
        .arg(out)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&ps.stdout).into_owned() + &String::from_utf8_lossy(&ps.stderr);
    let v = fs::read(out)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| panic!("the classic driver gave no answer ({args:?}): {said}"));
    (ps.status.code().unwrap_or(-1), v)
}

/// The whole flow as the window runs it: compare, back up, add the chosen slots (with the title and folder the
/// compare showed).
fn flow(root: &Path, src: &Path, names: &[&str]) -> R<(Preview, SafeBackup, AddResult)> {
    let from = src.to_string_lossy().into_owned();
    let p = compare(root, TITLE, "folder", &from)?;
    let b = backup(root, &p.title, &p.dest)?;
    let chosen: Vec<String> = names.iter().map(|n| cont(n)).collect();
    let r = add(
        root, &p.title, &p.dest, "folder", &from, &chosen, &p.token, &b.id,
    )?;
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
    let b = backup(&root, TITLE, &dest(&root)).unwrap();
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
    let good = header("SARC0002", 2, "C", 1.0, 1);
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
        (
            "file and a folder entry below it",
            vec![(s("d"), b"x".to_vec()), (s("d/u/"), Vec::new())],
        ),
        (
            "deeper than a save",
            vec![(format!("{}/x", ["d"; MAX_DEPTH].join("/")), b"x".to_vec())],
        ),
        (
            "a folder entry deeper than a save",
            vec![(format!("{}/", ["d"; MAX_DEPTH + 1].join("/")), Vec::new())],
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

// ---- Back up and Add ----

#[test]
fn back_up_and_add() {
    let t = Tmp::new("flow");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let start = snapshot(&t.0);
    let (_, b, r) = flow(&root, &src, &["SARC0001", "SARC0002"]).unwrap();
    assert!(r.refused.is_empty(), "{:?}", r.refused);
    assert_eq!((r.title.as_str(), r.dest.clone()), (TITLE, dest(&root)));
    assert_eq!(r.added.len(), 2);
    assert!(b.id.starts_with(&format!("{TITLE}-")), "{}", b.id);
    for a in &r.added {
        // Final, and it says where the earlier versions are and that going back is by hand.
        assert_eq!(a.status, "added", "{a:?}");
        assert!(
            a.message.contains(&b.id) && a.message.contains(&a.version),
            "{a:?}"
        );
        assert!(a.message.contains("Open folder"), "{a:?}");
    }
    // The backup holds the saves and storage as they were, byte for byte.
    let bdir = tdir(&root).join(AREA).join(&b.id);
    let orig = snapshot(&tdir(&root));
    for (k, v) in snapshot(&bdir.join("saves")) {
        assert_eq!(orig.get(&format!("saves/{k}")), Some(&v), "{k}");
    }
    assert_eq!(b.files, 9);
    assert_eq!(b.slots.len(), 2);
    // Every original file is as it was; what is new is the two versions and the backup.
    let after = snapshot(&t.0);
    for (k, v) in &start {
        assert_eq!(after.get(k), Some(v), "{k} changed");
    }
    let rel_prov = format!("install/data/{TITLE}/saves/{U}/{CFG}");
    for k in changes(&start, &after) {
        let k = &k[2..];
        assert!(
            k.starts_with(&format!("install/data/{TITLE}/{AREA}/{}", b.id))
                || k == format!("install/data/{TITLE}/{AREA}")
                || k.starts_with(&format!("{rel_prov}/{}/v4", cont("SARC0001")))
                || k.starts_with(&format!("{rel_prov}/{}", cont("SARC0002"))),
            "unexpected {k}"
        );
    }
    let v4 = prov(&root).join(cont("SARC0001")).join("v4");
    assert_eq!(
        fs::read(v4.join("0")).unwrap(),
        header("SARC0001", 1, "Mission B", 30.0, 3000)
    );
    assert!(
        prov(&root)
            .join(cont("SARC0001"))
            .join("v3")
            .join("0")
            .is_file()
    );
    // The window's list: the backup, nothing else (no record of the add: there is nothing to act on).
    let l = list(&root, TITLE).unwrap();
    assert_eq!((l.title.as_str(), l.dest.clone()), (TITLE, dest(&root)));
    assert_eq!(l.backups.len(), 1);
    assert!(l.unknown.is_empty() && l.unfinished.is_empty(), "{l:?}");
}

#[test]
fn a_second_backup_gets_its_own_folder_and_taken_names_are_skipped() {
    let t = Tmp::new("ids");
    let root = t.0.join("install");
    install(&root);
    let area = tdir(&root).join(AREA);
    fs::create_dir_all(&area).unwrap();
    // Names a backup could take in the next few seconds, already there (one of each kind).
    let stamp = format!("{TITLE}-{}", crate::start::stamp());
    fs::create_dir_all(area.join(&stamp)).unwrap();
    fs::write(area.join(&stamp).join("mine.txt"), b"not a backup").unwrap();
    fs::create_dir_all(area.join(format!("{stamp}-2{PART}"))).unwrap();
    let before = snapshot(&area);
    let a = backup(&root, TITLE, &dest(&root)).unwrap();
    let b = backup(&root, TITLE, &dest(&root)).unwrap();
    assert_ne!(a.id, b.id);
    assert_ne!(a.id, stamp);
    let after = snapshot(&area);
    for (k, v) in &before {
        assert_eq!(after.get(k), Some(v), "{k}");
    }
    // The folder that is no backup is unknown (never called disposable); the `.part` one unfinished.
    let l = list(&root, TITLE).unwrap();
    assert_eq!(l.backups.len(), 2);
    assert_eq!(l.unknown, std::slice::from_ref(&stamp));
    assert_eq!(l.unfinished, [format!("{stamp}-2{PART}")]);
}

#[test]
fn a_stale_backup_or_a_changed_source_is_refused() {
    let t = Tmp::new("stale");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let b = backup(&root, TITLE, &d).unwrap();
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
        &d,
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
    let b = backup(&root, TITLE, &d).unwrap();
    put(
        &src.join("saves").join(U).join(CFG),
        "SARC0001",
        6,
        &header("SARC0001", 1, "Mission D", 50.0, 5000),
    );
    let before = snapshot(&t.0);
    assert!(
        add(
            &root,
            TITLE,
            &d,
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
        (
            p.token.clone(),
            format!("{TITLE}-20200101-000000"),
            cont("SARC0001"),
        ),
        (p.token.clone(), s("20200101-000000"), cont("SARC0001")),
        (p.token.clone(), s("..\\..\\x"), cont("SARC0001")),
        (p.token.clone(), b.id.clone(), cont("SARC0009")),
        (p.token.clone(), b.id.clone(), cont("Player")),
    ] {
        let r = add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            std::slice::from_ref(&name),
            &token,
            &id,
        );
        assert!(r.is_err(), "{id} {name}");
        assert_eq!(snapshot(&t.0), before);
    }
}

/// Review High 2: every change names the title and its folder as the player was shown them; another title's backup
/// id, another title's folder, or a title not selected is refused, and nothing changes.
#[test]
fn every_change_is_bound_to_its_title() {
    let t = Tmp::new("bound");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let other_dest = root.join("data").join(OTHER_TITLE).display().to_string();
    // Another title's backup in the same install (its saves hold a file: it backs up fine).
    let ob = backup(&root, OTHER_TITLE, &other_dest).unwrap();
    assert!(ob.id.starts_with(OTHER_TITLE));
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let before = snapshot(&t.0);
    // Back up or Add with the other title's folder, or this title's folder under the other title.
    assert!(backup(&root, TITLE, &other_dest).is_err());
    assert!(backup(&root, OTHER_TITLE, &d).is_err());
    assert!(
        add(
            &root,
            TITLE,
            &other_dest,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &ob.id
        )
        .is_err()
    );
    // The other title's backup id with this title.
    assert!(
        add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &ob.id
        )
        .is_err()
    );
    assert_eq!(snapshot(&t.0), before);
    // The other title's backup copied in under a name of this title: its manifest names the other title.
    let area = tdir(&root).join(AREA);
    let forged = format!("{TITLE}-20200101-000000");
    copy_tree(
        &root.join("data").join(OTHER_TITLE).join(AREA).join(&ob.id),
        &area.join(&forged),
    );
    let before = snapshot(&t.0);
    assert!(
        add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &forged
        )
        .is_err()
    );
    assert!(compare(&root, TITLE, "backup", &forged).is_err());
    assert_eq!(snapshot(&t.0), before);
    assert_eq!(list(&root, TITLE).unwrap().unknown, [forged]);
    // The window's check of the selected title (`backend::selected`).
    assert!(crate::selected(TITLE, OTHER_TITLE).is_err());
    assert!(crate::selected(TITLE, &TITLE.to_lowercase()).is_ok());
    // The folder as shown with other separators, letter case or a trailing one is the same folder.
    let same = format!("{}\\", d.to_uppercase().replace('\\', "/"));
    let b = backup(&root, TITLE, &same).unwrap();
    let r = add(
        &root,
        TITLE,
        &same,
        "folder",
        &from,
        &[cont("SARC0001")],
        &p.token,
        &b.id,
    )
    .unwrap();
    assert_eq!(r.added.len(), 1, "{:?}", r.refused);
}

/// Review Critical 3: the gate before Compare, Back up and Add only refuses. A Tune's copy waiting to be put back,
/// a Tune running, an install cut short: refused, and nothing anywhere changes (nothing is recovered from here).
#[test]
fn the_gate_only_refuses() {
    let t = Tmp::new("gate");
    let root = t.0.join("install");
    install(&root);
    assert!(gate(&root, false).is_ok());
    assert!(gate(&root, true).is_err(), "the game runs");
    // A Tune's journal and its copy of a save.
    let work = crate::tune::work_dir(&root);
    fs::create_dir_all(work.join("copy")).unwrap();
    fs::write(work.join("journal.json"), b"{\"files\":[]}").unwrap();
    fs::write(work.join("copy").join("0"), b"old save").unwrap();
    let before = snapshot(&t.0);
    assert!(gate(&root, false).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_file(work.join("journal.json")).unwrap();
    // A Tune running in another launcher (its lock held unshared).
    let lock = {
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(false);
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
        o.open(work.join("lock")).unwrap()
    };
    // (The lock itself cannot be read while held: the title's folder and the Tune's folder's names are compared.)
    let names = |d: &Path| -> Vec<String> {
        fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let (before, work_before) = (snapshot(&tdir(&root)), names(&work));
    assert!(gate(&root, false).is_err());
    assert_eq!(
        (snapshot(&tdir(&root)), names(&work)),
        (before, work_before)
    );
    drop(lock);
    assert!(gate(&root, false).is_ok(), "a lock no one holds");
    // An install cut short.
    fs::write(root.join(".vicity-pending"), b"x").unwrap();
    let before = snapshot(&t.0);
    assert!(gate(&root, false).is_err());
    assert_eq!(snapshot(&t.0), before);
    // The window's own check runs the gate and nothing else: no Tune recovery, no other check that recovers.
    let backend = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("backend.rs"),
    )
    .unwrap();
    let body = fn_body(&backend, "async fn with_safe");
    assert!(body.contains("savesafe::gate("), "{body}");
    for bad in ["tune_free", "saves_free", "recover", "transaction::"] {
        assert!(!body.contains(bad), "with_safe calls {bad}");
    }
    for cmd in ["fn saves_compare", "fn saves_safe_backup", "fn saves_add"] {
        assert!(fn_body(&backend, cmd).contains("with_safe("), "{cmd}");
    }
}

/// The text of the function that starts with `head` in `src`, up to its closing brace at the start of a line.
fn fn_body(src: &str, head: &str) -> String {
    let src = src.replace("\r\n", "\n");
    let i = src
        .find(head)
        .unwrap_or_else(|| panic!("{head} is missing"));
    let j = src[i..].find("\n}\n").unwrap();
    src[i..i + j].to_owned()
}

/// Undo is gone from every launcher: the command, its IPC command, its window button, the classic launcher's tool
/// and handlers, and the classic test driver's switch.
#[test]
fn undo_is_gone_from_every_route() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |p: &Path| fs::read_to_string(p).unwrap();
    let backend = read(&base.join("src").join("backend.rs"));
    let savesafe = read(&base.join("src").join("savesafe.rs"));
    let main_ts = read(&base.parent().unwrap().join("src").join("main.ts"));
    let repo = base.parent().unwrap().parent().unwrap();
    let classic = read(&repo.join("release").join("vicity.ps1"));
    let driver = read(
        &repo
            .join("launcher")
            .join("tools")
            .join("savesmin-classic.ps1"),
    );
    for (file, text, gone) in [
        (
            "backend.rs",
            &backend,
            &["saves_undo_add", "\"--saves-undo\"", "savesafe::undo"][..],
        ),
        (
            "savesafe.rs",
            &savesafe,
            &[
                "pub fn undo",
                "fn move_out",
                "REMOVED",
                "ADDED",
                "struct Record",
            ][..],
        ),
        (
            "main.ts",
            &main_ts,
            &["saves_undo_add", "data-safe-undo", "safeUndo", "canUndo"][..],
        ),
        (
            "vicity.ps1",
            &classic,
            &[
                "Undo-SavesAdd",
                "Invoke-SavesUndo",
                "--saves-undo",
                "Undo Added Save",
                "msg.safeLeftovers",
            ][..],
        ),
        (
            "savesmin-classic.ps1",
            &driver,
            &["Invoke-SavesUndo", "$Undo"][..],
        ),
    ] {
        for g in gone {
            assert!(!text.contains(g), "{file} still has {g}");
        }
    }
    // The IPC commands the window can call (tauri::generate_handler!): the four left, no undo.
    let handler = {
        let i = backend
            .find("tauri::generate_handler![")
            .expect("the handler list");
        let j = backend[i..].find("])").unwrap();
        backend[i..i + j].to_owned()
    };
    for c in [
        "saves_compare",
        "saves_safe_list",
        "saves_safe_backup",
        "saves_add",
    ] {
        assert!(handler.contains(c), "{c} is not registered");
    }
    assert!(!handler.contains("undo"));
    // Nothing reads anything back to act on it: no "safe to delete" either.
    assert!(!main_ts.contains("leftovers"));
}

/// Review Critical 2: after the move the version is in for good. Whatever the game does then (it reads the slot and
/// tidies: removes the older versions, stages its next save), nothing is moved or removed by Add, and what looks
/// different is reported, not acted on.
#[test]
fn an_added_version_is_final() {
    let t = Tmp::new("final");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let b = backup(&root, TITLE, &d).unwrap();
    let removed_while_held = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = removed_while_held.clone();
    set_hook(Some(Box::new(move |when: &str, c: &Path, _: &Path| {
        if when != "after" {
            return;
        }
        // The game, as `xgamesave::current` reads the slot: the older version goes, its next save is staged.
        seen.set(Some(fs::remove_dir_all(c.join("v3")).is_ok()));
        fs::create_dir_all(c.join("v5.new")).unwrap();
        fs::write(c.join("v5.new").join("0"), b"next").unwrap();
    })));
    let r = add(
        &root,
        TITLE,
        &d,
        "folder",
        &from,
        &[cont("SARC0001")],
        &p.token,
        &b.id,
    );
    set_hook(None);
    let r = r.unwrap();
    assert_eq!(
        removed_while_held.get(),
        Some(false),
        "the saves Add checked were not held"
    );
    assert_eq!(r.added.len(), 1, "{:?}", r.refused);
    let a = &r.added[0];
    assert_eq!(a.status, "check", "{a:?}");
    assert!(
        a.message.contains("v5.new") && a.message.contains(&b.id),
        "{}",
        a.message
    );
    // In, as compared; the player's v3 and the game's staging untouched; nothing moved anywhere.
    let c = prov(&root).join(cont("SARC0001"));
    assert_eq!(
        fs::read(c.join("v4").join("0")).unwrap(),
        header("SARC0001", 1, "Mission B", 30.0, 3000)
    );
    assert!(c.join("v3").join("0").is_file());
    assert!(c.join("v5.new").join("0").is_file());
    // The game removes v3 now (Add holds nothing any more): the slot keeps v4, and v3 is in the backup.
    fs::remove_dir_all(c.join("v3")).unwrap();
    let names: Vec<String> = fs::read_dir(&c)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&s("v4")), "{names:?}");
    let backed = tdir(&root)
        .join(AREA)
        .join(&b.id)
        .join(format!("saves/{U}/{CFG}/{}/v3/0", cont("SARC0001")));
    assert_eq!(
        fs::read(backed).unwrap(),
        header("SARC0001", 1, "Mission A", 10.0, 1000)
    );
    let area: Vec<String> = fs::read_dir(tdir(&root).join(AREA))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        area,
        std::slice::from_ref(&b.id),
        "something was put beside the backups"
    );
}

/// Review High 1: what Add checked is what goes in. From the checks to the move, the backup, the saves and the
/// sealed version are held: nobody renames or edits them; a sealed version changed anyway is never moved in.
#[test]
fn what_add_checked_is_what_goes_in() {
    let t = Tmp::new("held");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let b = backup(&root, TITLE, &d).unwrap();
    let bdir = tdir(&root).join(AREA).join(&b.id);
    let tries = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = tries.clone();
    let (bd, td) = (bdir.clone(), tdir(&root));
    set_hook(Some(Box::new(move |when: &str, c: &Path, _: &Path| {
        if when != "before" {
            return;
        }
        let mut l = log.borrow_mut();
        l.push((
            "rename the backup",
            fs::rename(&bd, bd.with_extension("moved")).is_ok(),
        ));
        let blob = bd.join(format!("saves/{U}/{CFG}/{}/v3/0", cont("SARC0001")));
        l.push(("edit the backup", fs::write(&blob, b"edited").is_ok()));
        l.push((
            "edit the manifest",
            fs::write(bd.join(MANIFEST), b"{}").is_ok(),
        ));
        l.push((
            "edit storage",
            fs::write(td.join("storage").join("s.bin"), b"edited").is_ok(),
        ));
        l.push((
            "edit v3",
            fs::write(c.join("v3").join("0"), b"edited").is_ok(),
        ));
        l.push((
            "rename the container",
            fs::rename(c, c.with_extension("moved")).is_ok(),
        ));
    })));
    let r = add(
        &root,
        TITLE,
        &d,
        "folder",
        &from,
        &[cont("SARC0001")],
        &p.token,
        &b.id,
    );
    set_hook(None);
    for (what, done) in tries.borrow().iter() {
        assert!(!done, "{what} was possible while Add held it");
    }
    assert_eq!(r.unwrap().added.len(), 1);
    // A sealed version changed before the move (a file gone, bytes changed): refused, nothing in the slot.
    for case in [
        "a file gone",
        "the manifest cut to seven bytes",
        "bytes changed",
        "a file more",
    ] {
        let t = Tmp::new("seal");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE, &d).unwrap();
        set_hook(Some(Box::new(move |when: &str, _: &Path, stage: &Path| {
            if when != "before" {
                return;
            }
            match case {
                "a file gone" => fs::remove_file(stage.join("manifest")).unwrap(),
                "the manifest cut to seven bytes" => {
                    fs::write(stage.join("manifest"), b"1234567").unwrap()
                }
                "bytes changed" => fs::write(stage.join("0"), b"not what was compared").unwrap(),
                _ => fs::write(stage.join("extra"), b"x").unwrap(),
            }
        })));
        let r = add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
        );
        set_hook(None);
        let r = r.unwrap();
        assert!(r.added.is_empty(), "{case}: {:?}", r.added);
        assert_eq!(r.refused.len(), 1, "{case}");
        assert!(
            !prov(&root).join(cont("SARC0001")).join("v4").exists(),
            "{case}"
        );
        // What was left is unfinished, not a version and not a backup.
        let l = list(&root, TITLE).unwrap();
        assert_eq!(l.unfinished.len(), 1, "{case}: {l:?}");
        assert!(l.unfinished[0].ends_with(ADD_PART));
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
        fs::create_dir_all(tdir(&root).join(AREA)).unwrap();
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
        assert!(backup(&root, TITLE, &dest(&root)).is_err());
        assert_eq!(snapshot(&t.0), before);
    } else {
        eprintln!("file symbolic links cannot be made here: that case was skipped");
    }
    // Open folder: only a backups' folder that is there, never one made, never through a link.
    let t = Tmp::new("open");
    let root = t.0.join("install");
    install(&root);
    let before = snapshot(&t.0);
    assert!(backups_folder(&root, TITLE).is_err());
    assert_eq!(snapshot(&t.0), before, "Open folder made something");
    let elsewhere = t.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    junction(&tdir(&root).join(AREA), &elsewhere);
    assert!(backups_folder(&root, TITLE).is_err());
    fs::remove_dir(tdir(&root).join(AREA)).unwrap();
    fs::create_dir_all(tdir(&root).join(AREA)).unwrap();
    assert_eq!(
        backups_folder(&root, TITLE).unwrap(),
        tdir(&root).join(AREA)
    );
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
    // The same blob also under a folder of that container that is no version: refused.
    fs::create_dir_all(c.join("notes")).unwrap();
    fs::hard_link(c.join("v1").join("0"), c.join("notes").join("0")).unwrap();
    assert!(compare(&root, TITLE, "folder", &src.to_string_lossy()).is_err());
    fs::remove_dir_all(c.join("notes")).unwrap();
    // A file of the saves with a second name outside them: no backup.
    let mine = prov(&root).join(cont("Player")).join("v2").join("0");
    fs::hard_link(&mine, t.0.join("outside-alias.bin")).unwrap();
    let before = snapshot(&t.0);
    assert!(backup(&root, TITLE, &dest(&root)).is_err());
    assert_eq!(snapshot(&t.0), before);
    fs::remove_file(t.0.join("outside-alias.bin")).unwrap();
}

/// Medium: named streams are data a copy would leave behind: refused in the saves, in storage, on a folder.
#[test]
fn named_streams_are_refused() {
    let blob = format!("saves/{U}/{CFG}/{}/v3/0", cont("SARC0001"));
    for (what, at) in [
        ("storage file", "storage/s.bin"),
        ("save blob", blob.as_str()),
        ("folder", "saves"),
    ] {
        let t = Tmp::new("streams");
        let root = t.0.join("install");
        install(&root);
        let p = join(&tdir(&root), at);
        fs::write(format!("{}:hidden", p.display()), b"more").unwrap();
        assert_eq!(
            safefs::named_streams(&p).unwrap(),
            [s(":hidden:$DATA")],
            "{what}"
        );
        let before = snapshot(&t.0);
        assert!(backup(&root, TITLE, &dest(&root)).is_err(), "{what}");
        assert_eq!(snapshot(&t.0), before, "{what}");
    }
}

/// Review High 5 and Medium: a backup is read and its manifest checked before anything in it is used. What cannot
/// be read so is unknown in the list (never "safe to delete") and refused as a source or a backup for Add.
#[test]
fn a_backup_is_checked_before_use_and_unreadable_is_unknown() {
    let t = Tmp::new("manifest");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let b = backup(&root, TITLE, &d).unwrap();
    let mf = tdir(&root).join(AREA).join(&b.id).join(MANIFEST);
    let good = fs::read(&mf).unwrap();
    // Locked by another program: unknown, not safe to delete.
    {
        let mut o = fs::OpenOptions::new();
        o.read(true);
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
        let _locked = o.open(&mf).unwrap();
        let l = list(&root, TITLE).unwrap();
        assert!(l.backups.is_empty(), "{l:?}");
        assert_eq!(l.unknown, std::slice::from_ref(&b.id));
    }
    let m: serde_json::Value = serde_json::from_slice(&good).unwrap();
    let with = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut v = m.clone();
        f(&mut v);
        serde_json::to_vec(&v).unwrap()
    };
    let first = m["files"][0].clone();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("another title", with(&|v| v["title"] = OTHER_TITLE.into())),
        ("another format", with(&|v| v["format"] = 7.into())),
        ("no files", with(&|v| v["files"] = serde_json::json!([]))),
        (
            "a size past every limit",
            with(&|v| v["files"][0]["size"] = u64::MAX.into()),
        ),
        (
            "a file twice",
            with(&|v| v["files"].as_array_mut().unwrap().push(first.clone())),
        ),
        (
            "a path out of the backup",
            with(&|v| v["files"][0]["path"] = "../x".into()),
        ),
        (
            "a file left out",
            with(&|v| {
                v["files"].as_array_mut().unwrap().pop();
            }),
        ),
        ("not JSON", b"{".to_vec()),
    ];
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    for (what, bytes) in cases {
        fs::write(&mf, &bytes).unwrap();
        let before = snapshot(&t.0);
        assert!(
            compare(&root, TITLE, "backup", &b.id).is_err(),
            "{what}: compared"
        );
        let r = add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
        );
        assert!(r.is_err(), "{what}: added");
        let l = list(&root, TITLE).unwrap();
        assert_eq!(l.unknown, std::slice::from_ref(&b.id), "{what}");
        assert_eq!(snapshot(&t.0), before, "{what}");
    }
    fs::write(&mf, &good).unwrap();
    assert_eq!(list(&root, TITLE).unwrap().backups.len(), 1);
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
    // A version folder the game reads by another spelling (`v03` is version 3 too).
    fs::rename(c.join(format!("v{}", u64::MAX - 1)), c.join("v03")).unwrap();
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
    // A source version that is not as the game writes it: a file more, a wrong name, a missing manifest.
    let v5 = sc.join(cont("SARC0001")).join("v5");
    let not_added = || {
        !slot(
            &compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap(),
            "SARC0001",
        )
        .add
    };
    fs::write(v5.join("extra"), b"x").unwrap();
    assert!(not_added());
    fs::remove_file(v5.join("extra")).unwrap();
    fs::write(v5.join("manifest"), engine_manifest("SARC0009", &["data"])).unwrap();
    assert!(not_added());
    fs::remove_file(v5.join("manifest")).unwrap();
    assert!(not_added());
    // Two copies of one slot in the source: neither is taken.
    put(
        &src.join("elsewhere"),
        "SARC0002",
        1,
        &header("SARC0002", 2, "C2", 1.0, 1),
    );
    let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
    assert!(p.slots.iter().all(|x| x.container != cont("SARC0002")));
    assert!(!p.problems.is_empty());
}

/// Review High 4: only a save the game would read as that slot, of its one user, in the layout it reads without
/// converting, is added; anything else is shown as not added, with why.
#[test]
fn a_save_of_another_slot_user_or_layout_is_not_added() {
    // (what, how the source or the saves are changed, a word the reason has)
    type Change = Box<dyn Fn(&Path, &Path)>;
    let cases: Vec<(&str, Change, &str, &str)> = vec![
        (
            "the autosave's header in slot 1's folder",
            Box::new(|src: &Path, _: &Path| {
                put(
                    &src.join("saves").join(U).join(CFG),
                    "SARC0001",
                    5,
                    &header("SARC0015", 15, "(Autosave) X", 1.0, 1),
                )
            }),
            "SARC0001",
            "not slot",
        ),
        (
            "slot 1's header saying autosave",
            Box::new(|src: &Path, _: &Path| {
                put(
                    &src.join("saves").join(U).join(CFG),
                    "SARC0001",
                    5,
                    &header("SARC0001", 15, "X", 1.0, 1),
                )
            }),
            "SARC0001",
            "not slot",
        ),
        (
            "slot 1's header naming SARC-0001",
            Box::new(|src: &Path, _: &Path| {
                put(
                    &src.join("saves").join(U).join(CFG),
                    "SARC0001",
                    5,
                    &header("SARC-0001", 1, "X", 1.0, 1),
                )
            }),
            "SARC0001",
            "not slot",
        ),
        (
            "slot 1's header with number 14",
            Box::new(|src: &Path, _: &Path| {
                put(
                    &src.join("saves").join(U).join(CFG),
                    "SARC0001",
                    5,
                    &header("SARC0001", 14, "X", 1.0, 1),
                )
            }),
            "SARC0001",
            "not slot",
        ),
        (
            "slot 1's header with the Autosave's mark",
            Box::new(|src: &Path, _: &Path| {
                let mut h = header("SARC0001", 1, "X", 1.0, 1);
                h[0x150..0x154].copy_from_slice(&0x10000u32.to_le_bytes());
                put(&src.join("saves").join(U).join(CFG), "SARC0001", 5, &h)
            }),
            "SARC0001",
            "not slot",
        ),
        (
            "a slot the game does not write (SARC9999, number 9999)",
            Box::new(|src: &Path, _: &Path| {
                put(
                    &src.join("saves").join(U).join(CFG),
                    "SARC9999",
                    1,
                    &header("SARC9999", 9999, "X", 1.0, 1),
                )
            }),
            "SARC9999",
            "SARC9999",
        ),
        (
            "a source version spelled v05",
            Box::new(|src: &Path, _: &Path| {
                let c = src.join("saves").join(U).join(CFG).join(cont("SARC0001"));
                fs::rename(c.join("v5"), c.join("v05")).unwrap();
            }),
            "SARC0001",
            "v05",
        ),
        (
            "another user's save",
            Box::new(|src: &Path, _: &Path| {
                let s = src.join("saves");
                fs::rename(s.join(U), s.join("0009000000000002")).unwrap();
            }),
            "SARC0002",
            "0009000000000002",
        ),
        (
            "the slot in the game's old layout beside",
            Box::new(|_: &Path, root: &Path| {
                fs::create_dir_all(prov(root).join("SARC0002")).unwrap();
                fs::write(prov(root).join("SARC0002").join("data"), b"old").unwrap();
            }),
            "SARC0002",
            "SARC0002",
        ),
        (
            "the player's slot outside the game's place",
            Box::new(|_: &Path, root: &Path| {
                let s = tdir(root).join("saves");
                fs::rename(s.join(U), s.join("0009000000000003")).unwrap();
            }),
            "SARC0001",
            "0009000000000003",
        ),
    ];
    for (what, change, name, word) in cases {
        let t = Tmp::new("identity");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        change(&src, &root);
        let p = compare(&root, TITLE, "folder", &src.to_string_lossy()).unwrap();
        let sd = p
            .slots
            .iter()
            .find(|x| x.container == cont(name))
            .unwrap_or_else(|| panic!("{what}: {:?}", p.slots));
        assert!(!sd.add, "{what}: offered: {sd:?}");
        assert!(sd.reason.contains(word), "{what}: {}", sd.reason);
        // And Add refuses it too, writing nothing in the saves.
        let d = dest(&root);
        let b = backup(&root, TITLE, &d).unwrap();
        let before = snapshot(&tdir(&root).join("saves"));
        let r = add(
            &root,
            TITLE,
            &d,
            "folder",
            &src.to_string_lossy(),
            &[cont(name)],
            &p.token,
            &b.id,
        );
        assert!(r.is_err(), "{what}: {r:?}");
        assert_eq!(snapshot(&tdir(&root).join("saves")), before, "{what}");
    }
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
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE, &d).unwrap();
        let n = if case == "same number" { 4 } else { 9 };
        set_hook(Some(Box::new(move |when: &str, c: &Path, _: &Path| {
            if when != "before" {
                return;
            }
            let d = c.join(format!("v{n}"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("0"), header("SARC0001", 1, "The game's", 70.0, 7000)).unwrap();
            fs::write(d.join("manifest"), engine_manifest("SARC0001", &["data"])).unwrap();
        })));
        let r = add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
        );
        set_hook(None);
        let r = r.unwrap();
        assert!(r.added.is_empty(), "{case}");
        assert_eq!(r.refused.len(), 1, "{case}");
        let c = prov(&root).join(cont("SARC0001"));
        // Theirs as they wrote it; the player's v3 as it was; ours not in the container.
        assert_eq!(
            fs::read(c.join(format!("v{n}")).join("0")).unwrap(),
            header("SARC0001", 1, "The game's", 70.0, 7000)
        );
        assert_eq!(
            fs::read(c.join("v3").join("0")).unwrap(),
            header("SARC0001", 1, "Mission A", 10.0, 1000)
        );
        let mut names: Vec<String> = fs::read_dir(&c)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut want = vec![s("v3"), format!("v{n}")];
        want.sort();
        assert_eq!(names, want, "{case}");
    }
}

/// Cuts every change of Back up and Add in turn (before it, and with the file half written): the original files
/// stay byte for byte, and the slot has either no new version or a complete one; anything else new is in the
/// backups' folder, listed as a backup or as unfinished (never unknown).
#[test]
fn an_interruption_at_any_change_leaves_the_old_saves_or_a_complete_new_version() {
    let t = Tmp::new("cuts");
    let template = t.0.join("template");
    install(&template.join("install"));
    source(&template.join("src"));
    let start = snapshot(&template);
    let want_v4 = header("SARC0001", 1, "Mission B", 30.0, 3000);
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
            // The list reads whatever was left: a backup or unfinished, nothing unknown.
            let l = list(&root, TITLE).unwrap();
            assert!(l.unknown.is_empty(), "cut {k} (torn {torn}): {l:?}");
            let _ = fs::remove_dir_all(&run);
            if seen < k {
                assert!(r.is_ok(), "the whole flow without a cut: {r:?}");
                break;
            }
            assert!(k < 500);
        }
    }
    assert!(runs > 40, "only {runs} runs");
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
                let data = header("SARC0001", 1, &format!("Writer {i}"), 1.0, 100 + i);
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

// ---- both launchers on one fixture, and the command line ----

/// The built `vicity.exe` (beside the test binary's folder, or `VICITY_EXE`).
fn built_exe() -> PathBuf {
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
    exe
}

/// `vicity.exe <args>` on the install `root` as the classic launcher runs it: exit code and its JSON answer.
fn cli(root: &Path, args: &[&str]) -> (i32, serde_json::Value) {
    let o = Command::new(root.join("vicity.exe"))
        .args(args)
        .env("VICITY_ROOT", root)
        .current_dir(root)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let json = text
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str(l).ok())
        .unwrap_or(serde_json::Value::Null);
    (o.status.code().unwrap_or(-1), json)
}

/// The window's path (the title the launcher has selected, read as `with_safe` reads it) and the classic
/// launcher's (`vicity.ps1`'s functions calling a built `vicity.exe --saves-*`, with the title selected in its form
/// while another is saved) on identical installs: the same trees after, nothing new outside the title's folder.
/// Then the command line's routes: no Undo, the gate refusing without touching anything, the folder bound.
#[test]
fn both_launchers_leave_the_same_tree() {
    let _serial = lock_tests();
    let exe = built_exe();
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

    // The window's path: the title and folder the confirmation showed (the compare's).
    let tid = crate::saved(&a).1.unwrap();
    assert_eq!(tid, TITLE);
    let from = src.to_string_lossy().into_owned();
    let p = compare(&a, &tid, "folder", &from).unwrap();
    let bk = backup(&a, &p.title, &p.dest).unwrap();
    let ra = add(
        &a, &p.title, &p.dest, "folder", &from, &chosen, &p.token, &bk.id,
    )
    .unwrap();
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
    assert!(prompts.contains("An added version is final"), "{prompts}");
    let added = classic["add"]["added"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(added.len(), 2, "{classic}");
    assert!(added.iter().all(|x| x["status"] == "added"), "{classic}");
    // Both of its changing calls named the folder it showed.
    for c in classic["calls"].as_array().unwrap() {
        let args: Vec<String> = c["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_owned())
            .collect();
        if args[0] == "--saves-backup" || args[0] == "--saves-add" {
            let i = args.iter().position(|x| x == "--dest").expect("--dest");
            assert_eq!(args[i + 1], dest_b);
        }
    }

    // The same trees (ids from the time aside), the settings file aside (it names another title in b).
    let norm = |m: BTreeMap<String, String>, root: &Path| -> BTreeMap<String, String> {
        m.into_iter()
            .filter(|(k, _)| k != "vicity.ini")
            .map(|(k, v)| {
                let v = if v.starts_with(|c: char| c.is_ascii_digit()) && k.ends_with(".json") {
                    let text = fs::read_to_string(join(root, &k)).unwrap();
                    let j: serde_json::Value = serde_json::from_str(&unstamp(&text)).unwrap();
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

    // The command line has no Undo (nor any other `--saves-...` it does not know): wrong arguments, nothing runs,
    // nothing changes (the window does not open either: the process ends).
    let d = tdir(&b).display().to_string();
    let before = snapshot(&b);
    for args in [
        &["--saves-undo", "--title", TITLE, "--id", bk.id.as_str()][..],
        &["--saves-undo-add", "--title", TITLE][..],
        &["--saves-restore", "--title", TITLE][..],
    ] {
        let (code, j) = cli(&b, args);
        assert_eq!(code, 2, "{args:?}: {j}");
        assert!(j["error"].is_string(), "{args:?}: {j}");
        assert_eq!(snapshot(&b), before, "{args:?}");
    }
    // Back up and Add name the folder: without it, or with another title's, refused.
    let da = tdir(&a).display().to_string();
    for args in [
        &["--saves-backup", "--title", TITLE][..],
        &["--saves-backup", "--title", TITLE, "--dest", da.as_str()][..],
    ] {
        let (code, j) = cli(&b, args);
        assert_eq!(code, 1, "{args:?}: {j}");
        assert_eq!(snapshot(&b), before, "{args:?}");
    }
    let (code, j) = cli(&b, &["--saves-list", "--title", TITLE]);
    assert_eq!(code, 0, "{j}");
    assert_eq!(j["backups"].as_array().map(Vec::len), Some(1), "{j}");
    // The gate: a Tune's copy waiting and an install cut short are refused, and left exactly as they are.
    let work = crate::tune::work_dir(&b);
    fs::create_dir_all(work.join("copy")).unwrap();
    fs::write(work.join("journal.json"), b"{\"files\":[]}").unwrap();
    fs::write(work.join("copy").join("0"), b"old save").unwrap();
    let before = snapshot(&b);
    for op in ["--saves-backup", "--saves-compare"] {
        let (code, j) = cli(
            &b,
            &[
                op,
                "--title",
                TITLE,
                "--dest",
                d.as_str(),
                "--kind",
                "folder",
                "--from",
                from.as_str(),
            ],
        );
        assert_eq!(code, 1, "{op}: {j}");
        assert_eq!(snapshot(&b), before, "{op}: the pending Tune was touched");
    }
    fs::remove_dir_all(&work).unwrap();
    fs::write(b.join(".vicity-pending"), b"x").unwrap();
    let before = snapshot(&b);
    let (code, j) = cli(
        &b,
        &["--saves-backup", "--title", TITLE, "--dest", d.as_str()],
    );
    assert_eq!(code, 1, "{j}");
    assert_eq!(snapshot(&b), before);
    fs::remove_file(b.join(".vicity-pending")).unwrap();
    let (code, j) = cli(
        &b,
        &["--saves-backup", "--title", TITLE, "--dest", d.as_str()],
    );
    assert_eq!(code, 0, "{j}");
}

/// `s` with every id from the time (`yyyyMMdd-HHmmss`, `-<n>`) replaced by `ID`.
fn unstamp(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let is =
            |j: usize, n: usize| b.len() >= j + n && b[j..j + n].iter().all(u8::is_ascii_digit);
        // (A whole stamp: no digit just before or after it, so the title's own digits in `<title>-<stamp>` stay.)
        let whole = (i == 0 || !b[i - 1].is_ascii_digit())
            && !b.get(i + 15).is_some_and(u8::is_ascii_digit);
        if whole && is(i, 8) && b.get(i + 8) == Some(&b'-') && is(i + 9, 6) {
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

// ---- round 3: the game while Add waits, the lock, limits, the losing contender, the slots, Open folder ----

/// Review High 1 and 2: whatever happens while Add waits before its move, the game's commit is never what loses.
/// The game stages its next version (`v4.new`, as `xgamesave::commit` writes it), a new storage file appears, the
/// game starts, the stage loses its manifest or holds a file open (a sharing violation: one attempt, no retry): Add
/// stands down, nothing of it goes into the saves, and the game's own rename then goes through.
#[test]
fn a_game_commit_while_add_waits_never_loses_to_add() {
    for case in [
        "the game stages v4",
        "a new storage file",
        "the game starts",
        "a file of the stage held",
        "the stage's manifest gone while a file of it is held",
    ] {
        let t = Tmp::new("commit");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = backup(&root, TITLE, &d).unwrap();
        let held: std::rc::Rc<std::cell::RefCell<Option<fs::File>>> = Default::default();
        let runs = std::rc::Rc::new(std::cell::Cell::new(false));
        let (keep, starts) = (held.clone(), runs.clone());
        let td = tdir(&root);
        set_hook(Some(Box::new(move |when: &str, c: &Path, stage: &Path| {
            if when != "before" {
                return;
            }
            let hold = || {
                let mut o = fs::OpenOptions::new();
                o.read(true);
                use std::os::windows::fs::OpenOptionsExt;
                o.share_mode(1);
                *keep.borrow_mut() = Some(o.open(stage.join("0")).unwrap());
            };
            match case {
                "the game stages v4" => {
                    let n = c.join("v4.new");
                    fs::create_dir_all(&n).unwrap();
                    fs::write(n.join("0"), header("SARC0001", 1, "The game's", 70.0, 7000))
                        .unwrap();
                    fs::write(n.join("manifest"), engine_manifest("SARC0001", &["data"])).unwrap();
                }
                "a new storage file" => {
                    fs::write(td.join("storage").join("new.bin"), b"new").unwrap()
                }
                "the game starts" => starts.set(true),
                "a file of the stage held" => hold(),
                _ => {
                    hold();
                    fs::remove_file(stage.join("manifest")).unwrap();
                }
            }
        })));
        let r = super::add(
            &root,
            TITLE,
            &d,
            "folder",
            &from,
            &[cont("SARC0001")],
            &p.token,
            &b.id,
            &|| runs.get(),
        );
        set_hook(None);
        drop(held.borrow_mut().take());
        let r = r.unwrap();
        assert!(r.added.is_empty(), "{case}: added {:?}", r.added);
        assert_eq!(r.refused.len(), 1, "{case}");
        let why = &r.refused[0].reason;
        let want = match case {
            "the game stages v4" => tr!("savesafe.container_changed", name = cont("SARC0001")),
            "a new storage file" => tr!(
                "savesafe.live_changed",
                name = cont("SARC0001"),
                what = "storage/new.bin"
            ),
            "the game starts" => tr!("main.saves.game"),
            "a file of the stage held" => {
                let head = tr!("savesafe.move_refused", name = cont("SARC0001"), error = "");
                head[..head.find('(').unwrap()].to_owned()
            }
            _ => tr!("savesafe.stage_changed", what = "manifest", path = ""),
        };
        let want = &want[..want.len().min(40)];
        assert!(why.contains(want), "{case}: {why}");
        let c = prov(&root).join(cont("SARC0001"));
        assert_eq!(
            fs::read(c.join("v3").join("0")).unwrap(),
            header("SARC0001", 1, "Mission A", 10.0, 1000),
            "{case}"
        );
        if case == "the game stages v4" {
            // The game's commit now: its rename goes through, and v4 is the game's.
            fs::rename(c.join("v4.new"), c.join("v4")).expect("the game's commit failed");
            assert_eq!(
                fs::read(c.join("v4").join("0")).unwrap(),
                header("SARC0001", 1, "The game's", 70.0, 7000)
            );
        } else {
            assert!(!c.join("v4").exists(), "{case}: something went in");
        }
        // What Add staged stays where it was made, listed as unfinished.
        let l = list(&root, TITLE).unwrap();
        assert_eq!(l.unfinished.len(), 1, "{case}: {l:?}");
    }
    // The move is tried once: no loop, no wait around it.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let safefs_src = fs::read_to_string(base.join("safefs.rs")).unwrap();
    let mv = fn_body(&safefs_src, "pub fn move_dir_no_replace(");
    assert!(
        !mv.contains("loop") && !mv.contains("sleep") && !mv.contains("tries"),
        "{mv}"
    );
}

/// Review High 1: one lock for every save change and every start of the game, in both launchers and across
/// processes (`SaveLock`, a named mutex; `Enter-SaveLock` in vicity.ps1). While this process holds it, the other
/// launcher's Compare, Back up, Add and Play are refused; while the other launcher holds it, this one's are. The list
/// only reads and is never held up.
#[test]
fn one_lock_for_every_save_change_and_every_start() {
    let _serial = lock_tests();
    let exe = built_exe();
    let t = Tmp::new("lock");
    let g = game_folder(&t.0, TITLE);
    let root = t.0.join("install");
    install(&root);
    fs::write(
        root.join("vicity.ini"),
        format!("Language=English\r\nGameDir={}\r\n", g.display()),
    )
    .unwrap();
    fs::copy(&exe, root.join("vicity.exe")).unwrap();
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let d = dest(&root);
    let busy_en = "Another save change, or a start of the game, is in progress";
    let start_en = "A save change (Compare, Back up or Add) is in progress";
    let changing: Vec<Vec<&str>> = vec![
        vec![
            "--saves-compare",
            "--title",
            TITLE,
            "--kind",
            "folder",
            "--from",
            &from,
        ],
        vec!["--saves-backup", "--title", TITLE, "--dest", &d],
        vec![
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
            "x",
            "--token",
            "x",
            "--backup",
            "x",
        ],
    ];

    // 1. This process holds it (as the window does for a Compare, Back up or Add, and Play, Tune or the Benchmark
    //    for their start), on another thread.
    let (taken_tx, taken_rx) = std::sync::mpsc::channel();
    let (free_tx, free_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let l = SaveLock::take().unwrap();
        taken_tx.send(()).unwrap();
        let _ = free_rx.recv();
        drop(l);
    });
    taken_rx.recv().unwrap();
    assert_eq!(SaveLock::take().err(), Some(tr!("savesafe.busy")));
    assert_eq!(
        SaveLock::take_for_start().err(),
        Some(tr!("savesafe.start_busy"))
    );
    let before = snapshot(&root);
    for args in &changing {
        let (code, j) = cli(&root, args);
        assert_eq!(code, 1, "{args:?}: {j}");
        assert!(
            j["error"].as_str().unwrap_or("").contains(busy_en),
            "{args:?}: {j}"
        );
    }
    // The classic launcher's Play does not start; its Compare (and so its whole Add) is refused.
    let (_, v) = classic(&root, &g, &["-Mode", "play"], &t.0.join("play1.json"));
    assert_eq!(v["started"], false, "{v}");
    assert!(v["prompts"].to_string().contains(start_en), "{v}");
    let (code, v) = classic(
        &root,
        &g,
        &[
            "-Kind",
            "folder",
            "-From",
            &from,
            "-Slots",
            &cont("SARC0001"),
        ],
        &t.0.join("add1.json"),
    );
    assert_ne!(code, 0, "{v}");
    assert!(v["add"].is_null(), "{v}");
    assert!(v["prompts"].to_string().contains(busy_en), "{v}");
    assert_eq!(
        snapshot(&root),
        before,
        "something changed while the lock was held"
    );
    let (code, j) = cli(&root, &["--saves-list", "--title", TITLE]);
    assert_eq!(code, 0, "{j}");
    free_tx.send(()).unwrap();
    holder.join().unwrap();

    // 2. The classic launcher holds it (its Start-Game between its preparing and the game's start).
    let out = t.0.join("hold.json");
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(
            repo()
                .join("launcher")
                .join("tools")
                .join("savesmin-classic.ps1"),
        )
        .arg("-Root")
        .arg(&root)
        .arg("-GameDir")
        .arg(&g)
        .args(["-Mode", "hold", "-Out"])
        .arg(&out)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let v: Option<serde_json::Value> = fs::read(&out)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(v) = v {
            assert_eq!(v["held"], true, "{v}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the classic driver took no lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(SaveLock::take().err(), Some(tr!("savesafe.busy")));
    // This launcher's Play, Tune and Benchmark start (`start::start_observed`) take it this way: refused.
    assert_eq!(
        SaveLock::take_for_start().err(),
        Some(tr!("savesafe.start_busy"))
    );
    for args in &changing {
        let (code, j) = cli(&root, args);
        assert_eq!(code, 1, "{args:?}: {j}");
    }
    assert_eq!(snapshot(&root), before);
    fs::write(format!("{}.release", out.display()), b"").unwrap();
    assert!(child.wait().unwrap().success());

    // 3. Free: the classic Play starts, a Back up goes through.
    assert!(SaveLock::take().is_ok());
    let (_, v) = classic(&root, &g, &["-Mode", "play"], &t.0.join("play2.json"));
    assert_eq!(v["started"], true, "{v}");
    let (code, j) = cli(&root, &changing[1]);
    assert_eq!(code, 0, "{j}");

    // 4. Where it is taken: before Play's first change to the saves and before the game's start; before the gate
    //    in both of this launcher's routes; around the classic launcher's start, under the same name.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let read = |f: &str| fs::read_to_string(base.join(f)).unwrap();
    let start = fn_body(&read("start.rs"), "pub fn start_observed(");
    let at = |body: &str, s: &str| body.find(s).unwrap_or_else(|| panic!("{s} is missing"));
    let lock = at(&start, "SaveLock::take_for_start()");
    // (Play brings no save in any more: `retired::play_never_brings_a_save_in`.)
    assert!(!start.contains("install_bundled_save("));
    assert!(lock < at(&start, "backup_saves("));
    assert!(lock < at(&start, ".spawn()"));
    let backend = read("backend.rs");
    for head in ["async fn with_safe<", "fn saves_cli("] {
        let body = fn_body(&backend, head);
        assert!(
            at(&body, "SaveLock::take()") < at(&body, "savesafe::gate("),
            "{head}"
        );
    }
    let ps = fs::read_to_string(repo().join("release").join("vicity.ps1")).unwrap();
    assert!(
        ps.contains(&format!("'{LOCK_NAME}'")),
        "vicity.ps1 names another lock"
    );
    let sg = fn_body(&ps, "function Start-Game(");
    assert!(at(&sg, "Enter-SaveLock") < at(&sg, "Start-GameNow"));
    assert_eq!(
        ps.matches("Start-GameNow").count(),
        2,
        "Start-GameNow is called elsewhere"
    );
}

/// Review Medium 4: every limit is checked before what it bounds is read or kept, and a backup made here is never
/// one its own check refuses.
#[test]
fn limits_are_checked_before_anything_is_read_or_made() {
    // A version's manifest of 100,000 empty names: refused while it is read, past the names its folder allows.
    let zeros = vec![0u8; 400_000];
    assert!(engine_parse_manifest(&zeros, 3).is_none());
    let good = engine_manifest("SARC0001", &["data"]);
    assert_eq!(engine_parse_manifest(&good, 3).map(|v| v.len()), Some(3));
    assert!(engine_parse_manifest(&good, 2).is_none());
    let t = Tmp::new("limits");
    let root = t.0.join("install");
    install(&root);
    let src = t.0.join("src");
    source(&src);
    let from = src.to_string_lossy().into_owned();
    let v1 = src
        .join("saves")
        .join(U)
        .join(CFG)
        .join(cont("SARC0002"))
        .join("v1");
    fs::write(v1.join("manifest"), &zeros).unwrap();
    let p = compare(&root, TITLE, "folder", &from).unwrap();
    let s2 = slot(&p, "SARC0002");
    assert!(!s2.add, "{s2:?}");
    assert!(s2.reason.contains(&tr!("savesafe.no_manifest")), "{s2:?}");
    fs::write(v1.join("manifest"), &good).unwrap();

    let live = hold_live(&tdir(&root)).unwrap();
    let names = live.names.len();
    let total: u64 = live.files.iter().map(|f| f.0.size).sum();
    drop(live);
    let d = dest(&root);
    let area = tdir(&root).join(AREA);
    let too_big = tr!("savesafe.too_big", path = "");
    let too_big = too_big.trim_start();
    for (what, l) in [
        (
            "more in all than a backup holds",
            Limits {
                total: total - 1,
                ..LIMITS
            },
        ),
        ("a file over the file limit", Limits { file: 11, ..LIMITS }),
        (
            "one entry more than the backup's own check takes",
            Limits {
                entries: names,
                ..LIMITS
            },
        ),
    ] {
        let e = with_limits(l, || backup(&root, TITLE, &d)).unwrap_err();
        assert!(!area.exists(), "{what}: something was made");
        if what != "one entry more than the backup's own check takes" {
            assert!(e.contains(too_big), "{what}: {e}");
        }
    }
    // At the limits exactly: made, and its own check takes it at the same limits.
    let exact = Limits {
        total,
        entries: names + 1,
        ..LIMITS
    };
    let b = with_limits(exact, || backup(&root, TITLE, &d)).unwrap();
    let n = with_limits(exact, || {
        verify_backup(&tdir(&root), TITLE, &b.id).map(|v| v.0.len())
    });
    assert_eq!(n.unwrap(), b.files);
    // A manifest over its limit is not read: unknown in the list, refused as a source.
    with_limits(
        Limits {
            manifest: 10,
            ..LIMITS
        },
        || {
            let l = list(&root, TITLE).unwrap();
            assert_eq!(l.unknown, std::slice::from_ref(&b.id), "{l:?}");
            assert!(compare(&root, TITLE, "backup", &b.id).is_err());
        },
    );
    // What a source's versions may hold in all: refused before more is read.
    let e = with_limits(
        Limits {
            source: 100,
            ..LIMITS
        },
        || compare(&root, TITLE, "folder", &from),
    )
    .unwrap_err();
    assert!(e.contains(too_big), "{e}");
}

/// Review Medium 5: when another operation takes the name a Back up or Add just chose (and puts its own files
/// there), the one that loses is refused without being told to delete anything, and the other's folder is left as
/// it is.
#[test]
fn a_losing_contender_is_never_told_to_delete() {
    for what in ["backup", "add"] {
        let t = Tmp::new("contender");
        let root = t.0.join("install");
        install(&root);
        let src = t.0.join("src");
        source(&src);
        let from = src.to_string_lossy().into_owned();
        let d = dest(&root);
        let p = compare(&root, TITLE, "folder", &from).unwrap();
        let b = (what == "add").then(|| backup(&root, TITLE, &d).unwrap());
        let theirs = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mark = theirs.clone();
        set_hook(Some(Box::new(move |when: &str, _: &Path, part: &Path| {
            if when == "id" {
                fs::create_dir_all(part).unwrap();
                fs::write(part.join("theirs"), b"theirs").unwrap();
                *mark.borrow_mut() = Some(part.to_path_buf());
            }
        })));
        let message = match &b {
            None => backup(&root, TITLE, &d).unwrap_err(),
            Some(b) => {
                let r = add(
                    &root,
                    TITLE,
                    &d,
                    "folder",
                    &from,
                    &[cont("SARC0001")],
                    &p.token,
                    &b.id,
                )
                .unwrap();
                assert!(r.added.is_empty(), "{what}");
                r.refused[0].reason.clone()
            }
        };
        set_hook(None);
        assert!(
            !message.to_lowercase().contains("delet"),
            "{what}: {message}"
        );
        assert!(
            message.contains(&tr!("savesafe.exists", path = "").trim().to_owned()),
            "{what}: {message}"
        );
        let part = theirs.borrow().clone().expect("no name was chosen");
        assert_eq!(fs::read(part.join("theirs")).unwrap(), b"theirs");
        assert_eq!(fs::read_dir(&part).unwrap().count(), 1, "{what}");
        assert!(!prov(&root).join(cont("SARC0001")).join("v4").exists());
    }
    // No text of Compare, Back up or Add says something can be deleted (the two that say the launcher deletes
    // nothing aside).
    let en: BTreeMap<String, String> = serde_json::from_str(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("src")
                .join("locales")
                .join("en.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for (k, v) in en.iter().filter(|(k, _)| k.starts_with("savesafe.")) {
        if k == "savesafe.added_as" || k == "savesafe.added_check" {
            continue;
        }
        assert!(!v.to_lowercase().contains("delet"), "{k}: {v}");
    }
}

/// Review Medium 3: the story slots the game writes, exactly, and nothing else: `SARC0000`-`SARC0014` with numbers
/// 0-14 and no Autosave mark, `SARC0015` with number 15 and the mark; the folder the container's own name.
#[test]
fn the_slots_the_game_writes_are_the_only_ones_added() {
    for n in 0..=15u32 {
        let name = format!("SARC{n:04}");
        assert!(
            slot_identity(&cont(&name), &header(&name, n, "x", 1.0, 1)),
            "{name}"
        );
        assert!(
            !slot_identity(&cont(&name), &header(&name, (n + 1) % 16, "x", 1.0, 1)),
            "{name} with another number"
        );
        let mut h = header(&name, n, "x", 1.0, 1);
        let mark: u32 = if n == 15 { 0 } else { 0x10000 };
        h[0x150..0x154].copy_from_slice(&mark.to_le_bytes());
        assert!(
            !slot_identity(&cont(&name), &h),
            "{name} with the mark wrong"
        );
    }
    let short = header("SARC0001", 1, "x", 1.0, 1)[..0x160].to_vec();
    for (what, folder, raw) in [
        (
            "SARC-0001",
            cont("SARC0001"),
            header("SARC-0001", 1, "x", 1.0, 1),
        ),
        (
            "number 14 in slot 1",
            cont("SARC0001"),
            header("SARC0001", 14, "x", 1.0, 1),
        ),
        (
            "SARC9999",
            cont("SARC9999"),
            header("SARC9999", 9999, "x", 1.0, 1),
        ),
        (
            "SARC0016",
            cont("SARC0016"),
            header("SARC0016", 16, "x", 1.0, 1),
        ),
        (
            "a folder that is not the container's own name",
            format!("SARC0001~{}", "0".repeat(16)),
            header("SARC0001", 1, "x", 1.0, 1),
        ),
        (
            "more after the name",
            cont("SARC0001"),
            header("SARC0001x", 1, "x", 1.0, 1),
        ),
        ("a header cut short", cont("SARC0001"), short.clone()),
    ] {
        assert!(!slot_identity(&folder, &raw), "{what}");
    }
}

/// The classic launcher's Open Safe Backups Folder: only the backups' folder that is there, reached through no
/// link (a junction above it included), as the window's.
#[test]
fn open_folder_opens_only_a_real_backups_folder_with_no_link_above() {
    let t = Tmp::new("open");
    let g = game_folder(&t.0, TITLE);
    let root = t.0.join("install");
    install(&root);
    let area = tdir(&root).join(AREA);
    let (_, v) = classic(&root, &g, &["-Mode", "open"], &t.0.join("o1.json"));
    assert!(v["opened"].is_null(), "{v}");
    assert!(!area.exists(), "Open folder made the folder");
    fs::create_dir_all(&area).unwrap();
    let (_, v) = classic(&root, &g, &["-Mode", "open"], &t.0.join("o2.json"));
    assert_eq!(v["opened"], format!("\"{}\"", area.display()), "{v}");
    assert!(backups_folder(&root, TITLE).is_ok());
    link_in_place(&root.join("data"));
    let (_, v) = classic(&root, &g, &["-Mode", "open"], &t.0.join("o3.json"));
    assert!(v["opened"].is_null(), "{v}");
    assert!(
        v["prompts"]
            .to_string()
            .contains("is reached through a link"),
        "{v}"
    );
    assert!(backups_folder(&root, TITLE).is_err());
}

// ---- the retired save actions ----

mod last_checks;
mod r5;
mod retired;
