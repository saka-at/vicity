//! Compile Shaders: `bin\vicity-engine.exe precompile` with the environment Play
//! gives the engine, as the classic launcher's Compile Shaders, its progress
//! read from the engine's output for the window. A rebuild first sets the
//! compiled shaders aside (the classic Fix Shaders) and keeps the game's own
//! lists of what to build, so everything is compiled again at once.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use crate::addons::Dirs;
use crate::fetch::R;
use crate::game;
use crate::i18n::tr;
use crate::launch;
use crate::start::{self, Input};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// What the window is told while it runs.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// What happens before the compile itself ("" once it runs).
    pub say: String,
    pub done: u64,
    pub total: u64,
    pub secs: u64,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Compiled {
    pub total: u64,
    /// The last few the driver was too slow on: the game makes them.
    pub left: u64,
    pub secs: u64,
    /// Ended by Stop: what was made is kept.
    pub stopped: bool,
    pub log: String,
}

/// The engine's "nothing to compile yet" exit.
const NOTHING: i32 = 3;

/// The game's lists of what to build and when (in `pipelines\`): what runs
/// met, not what was built of it. A rebuild keeps them, and the pipelines
/// the driver's compiler faulted or hung on (`compile-quarantine.txt`, kept
/// by translator and driver): built again, they would again.
const LISTS: [&str; 5] = [
    "created-pipelines.bin",
    "created-shaders.bin",
    "quad-pipelines.txt",
    "slow-compute-keys.txt",
    "compile-quarantine.txt",
];
/// The compute pipelines the opening scene used (`.keys` files), kept too.
const OPENING: &str = "opening-compute-v1";

/// Whether a folder holds only what the engine keeps in its cache: a rebuild
/// moves the whole folder, which must not take a user's other files along (a
/// cache folder picked by hand can be any folder).
fn only_cache(dir: &Path) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        let ours = if is_dir {
            matches!(
                name.as_str(),
                "shaders" | "pipelines" | "images" | "dstorage"
            )
        } else {
            name == "minmax-equal-programs.txt"
                || (name.starts_with("pack-merged-") && name.ends_with(".txt"))
        };
        if !ours {
            return Err(tr!(
                "shaders.not_only_cache",
                path = dir.display(),
                name = e.file_name().to_string_lossy()
            ));
        }
    }
    Ok(())
}

/// A folder a rebuild set aside: `cache-old-yyyyMMdd-HHmmss`, nothing else.
fn is_old(name: &str) -> bool {
    let Some(t) = name.strip_prefix("cache-old-") else {
        return false;
    };
    let b = t.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
}

/// The game's lists copied from a set-aside cache into a new one.
fn bring_lists(old: &Path, cache: &Path) -> Result<(), String> {
    let to = cache.join("pipelines");
    fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    for f in LISTS {
        let from = old.join("pipelines").join(f);
        if from.is_file() {
            fs::copy(&from, to.join(f)).map_err(|e| format!("{}: {e}", from.display()))?;
        }
    }
    let from = old.join("pipelines").join(OPENING);
    if from.is_dir() {
        let to = to.join(OPENING);
        fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        for e in fs::read_dir(&from)
            .map_err(|e| format!("{}: {e}", from.display()))?
            .flatten()
        {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                fs::copy(e.path(), to.join(e.file_name()))
                    .map_err(|err| format!("{}: {err}", e.path().display()))?;
            }
        }
    }
    Ok(())
}

/// Sets the cache aside as `cache-old-<time>` beside it and brings back the
/// game's lists; then only this newest set-aside folder is kept. The folder
/// set aside. Lists that cannot be brought back put the old cache back.
fn set_aside(cache: &Path) -> R<Option<PathBuf>> {
    if !cache.is_dir() {
        return Ok(None);
    }
    let parent = cache
        .parent()
        .ok_or_else(|| tr!("shaders.whole_drive", path = cache.display()))?;
    only_cache(cache)?;
    let old = parent.join(format!("cache-old-{}", start::stamp()));
    if old.exists() {
        return Err(tr!("shaders.just_started"));
    }
    fs::rename(cache, &old).map_err(|e| tr!("shaders.set_aside_failed", error = e))?;
    if let Err(e) = bring_lists(&old, cache) {
        let _ = fs::remove_dir_all(cache);
        let _ = fs::rename(&old, cache);
        return Err(tr!("shaders.lists_failed", error = e));
    }
    // Older set-aside caches go: only folders of that exact name, never the one just made.
    for e in fs::read_dir(parent).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if is_old(&name) && e.file_type().is_ok_and(|t| t.is_dir()) && e.path() != old {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    Ok(Some(old))
}

/// `compiling shaders: 120 / 4500 (3%), 12 s` as (done, total, secs).
fn progress_of(line: &str) -> Option<(u64, u64, u64)> {
    let rest = line.trim().strip_prefix("compiling shaders: ")?;
    let (done, rest) = rest.split_once(" / ")?;
    let (total, rest) = rest.split_once(" (")?;
    let secs = rest.split_once("), ")?.1.strip_suffix(" s")?;
    Some((done.parse().ok()?, total.parse().ok()?, secs.parse().ok()?))
}

/// `compiling shaders: 7 left to the game (...)`: the count left.
fn left_of(line: &str) -> Option<u64> {
    let rest = line.trim().strip_prefix("compiling shaders: ")?;
    rest.split_once(" left to the game")?.0.parse().ok() // i18n-ignore: the engine's output, read
}

/// Compiles every shader the game has met (`fresh`: sets the compiled ones
/// aside first). `step` tells the window; the running engine is kept in
/// `hold` for Stop (`stop` set), which ends it.
pub fn compile(
    inp: &Input,
    fresh: bool,
    step: &dyn Fn(Step),
    hold: &Mutex<Option<Child>>,
    stop: &AtomicBool,
) -> R<Compiled> {
    let root = inp.root;
    let d = Dirs::new(root);
    let say = |m: &str| {
        step(Step {
            say: m.to_owned(),
            ..Step::default()
        })
    };
    let mut warnings = Vec::new();
    let exe = start::engine_exe(&d, &mut warnings)?;
    let mut s = start::saved_settings(inp)?;
    if fresh {
        say(&tr!("shaders.setting_aside"));
        set_aside(&game::cache_dir(s.get("CacheDir")))?;
    }
    say(&tr!("start.preparing_cache"));
    let cache = start::initialize_cache(inp, &mut s, &say);
    // The game's own switches change the translated shaders (the AMD crash fix): compiled without them, every
    // pipeline would be made again at the next start.
    let plan = launch::plan(inp.hw, &s, &start::ctx(root, inp.hw));
    let env = start::engine_env(&root.join("data"), &d, &s, &cache, &plan.env);

    let _ = fs::create_dir_all(root.join("logs"));
    let log = root
        .join("logs")
        .join(format!("compile-{}.log", start::stamp()));
    let mut out_log = fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err_log = PathBuf::from(format!("{}.err", log.display()));
    let err = fs::File::create(&err_log).map_err(|e| format!("{}: {e}", err_log.display()))?;
    say(&tr!("shaders.reading_list"));
    let mut cmd = Command::new(&exe);
    cmd.current_dir(root).arg("precompile");
    start::clear_vicity_env(&mut cmd);
    cmd.envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(err);
    #[cfg(windows)]
    cmd.creation_flags(game::CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .map_err(|e| tr!("shaders.spawn_failed", error = e))?;
    let out = child.stdout.take();
    {
        let mut g = hold.lock().map_err(|e| e.to_string())?;
        // Stop pressed while it was being prepared.
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
        }
        *g = Some(child);
    }
    let (mut total, mut left, mut secs) = (0, 0, 0);
    if let Some(out) = out {
        let mut r = BufReader::new(out);
        let mut buf = Vec::new();
        while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            let line = String::from_utf8_lossy(&buf).into_owned();
            let _ = out_log.write_all(line.as_bytes());
            if let Some((dn, tt, sc)) = progress_of(&line) {
                (total, secs) = (tt, sc);
                step(Step {
                    say: String::new(),
                    done: dn,
                    total: tt,
                    secs: sc,
                });
            } else if let Some(l) = left_of(&line) {
                left = l;
            }
            buf.clear();
        }
    }
    let status = hold
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .map(|mut c| c.wait());
    let code = match status {
        Some(Ok(st)) => st.code(),
        _ => None,
    };
    let name = log
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if code != Some(0) && stop.load(Ordering::SeqCst) {
        return Ok(Compiled {
            total,
            left,
            secs,
            stopped: true,
            log: log.display().to_string(),
        });
    }
    match code {
        Some(0) => Ok(Compiled {
            total,
            left,
            secs,
            stopped: false,
            log: log.display().to_string(),
        }),
        // The lists are there: the engine found every shader in them built already (its queue drained before it
        // looked).
        Some(NOTHING) if cache.join("pipelines").join(LISTS[0]).is_file() => Ok(Compiled {
            total: 0,
            left: 0,
            secs,
            stopped: false,
            log: log.display().to_string(),
        }),
        Some(NOTHING) => Err(tr!("shaders.nothing")),
        Some(c) => Err(tr!("shaders.error_code", code = c, name = name)),
        None => Err(tr!("shaders.no_code", name = name)),
    }
}

/// Ends a compile that runs (Stop, or the window closing).
pub fn stop(hold: &Mutex<Option<Child>>, stop: &AtomicBool) {
    stop.store(true, Ordering::SeqCst);
    if let Ok(mut g) = hold.lock()
        && let Some(c) = g.as_mut()
    {
        let _ = c.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_progress() {
        assert_eq!(
            progress_of("compiling shaders: 120 / 4500 (3%), 12 s\r\n"),
            Some((120, 4500, 12))
        );
        assert_eq!(
            progress_of("compiling shaders: 4500 / 4500 (100%), 610 s"),
            Some((4500, 4500, 610))
        );
        assert_eq!(
            progress_of("compiling shaders: 7 left to the game (the driver is slow on them)"),
            None
        );
        assert_eq!(
            left_of("compiling shaders: 7 left to the game (the driver is slow on them)"),
            Some(7)
        );
        assert_eq!(progress_of("done: 4500 pipelines ready"), None);
    }

    #[test]
    fn rebuild_keeps_the_lists_and_one_old_cache() {
        let base = std::env::temp_dir().join(format!("vicity-shaders-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cache = base.join("cache");
        fs::create_dir_all(cache.join("pipelines").join("blobs")).unwrap();
        fs::create_dir_all(cache.join("shaders")).unwrap();
        fs::write(
            cache.join("pipelines").join("created-pipelines.bin"),
            b"list",
        )
        .unwrap();
        fs::write(
            cache.join("pipelines").join("compile-quarantine.txt"),
            b"bad",
        )
        .unwrap();
        fs::write(cache.join("pipelines").join("blobs").join("a"), b"blob").unwrap();
        fs::write(cache.join("minmax-equal-programs.txt"), b"x").unwrap();
        fs::create_dir_all(cache.join("pipelines").join("opening-compute-v1")).unwrap();
        fs::write(
            cache
                .join("pipelines")
                .join("opening-compute-v1")
                .join("k.keys"),
            b"k",
        )
        .unwrap();
        fs::create_dir_all(base.join("cache-old-20000101-000000")).unwrap();
        // Sorts after any date: must neither be kept as the newest nor be deleted.
        fs::create_dir_all(base.join("cache-old-zz-mine")).unwrap();
        let old = set_aside(&cache).unwrap().unwrap();
        assert!(old.join("pipelines").join("blobs").join("a").is_file());
        assert_eq!(
            fs::read(cache.join("pipelines").join("created-pipelines.bin")).unwrap(),
            b"list"
        );
        assert_eq!(
            fs::read(cache.join("pipelines").join("compile-quarantine.txt")).unwrap(),
            b"bad"
        );
        assert!(!cache.join("pipelines").join("blobs").exists());
        assert!(!cache.join("shaders").exists());
        assert!(
            cache
                .join("pipelines")
                .join("opening-compute-v1")
                .join("k.keys")
                .is_file()
        );
        assert!(!base.join("cache-old-20000101-000000").exists());
        assert!(base.join("cache-old-zz-mine").is_dir());
        assert!(old.is_dir());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_folder_with_other_things_is_not_moved() {
        let base =
            std::env::temp_dir().join(format!("vicity-shaders-other-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cache = base.join("Games");
        fs::create_dir_all(cache.join("shaders")).unwrap();
        fs::write(cache.join("notes.txt"), b"mine").unwrap();
        assert!(set_aside(&cache).is_err());
        assert!(cache.join("notes.txt").is_file());
        fs::remove_dir_all(&base).unwrap();
    }
}
