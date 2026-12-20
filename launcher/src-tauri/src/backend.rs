mod addons;
mod bench;
mod fetch;
mod game;
mod hardware;
mod i18n;
mod launch;
mod mods;
mod names;
mod pcsetup;
mod remove_addon;
/// The player's folder under its old name (`%LOCALAPPDATA%\jaxe`) taken over: the engine's own rule.
#[allow(dead_code)]
#[path = "../../../crates/vicity-core/src/renamed.rs"]
mod renamed;
mod reports;
/// The file-system calls of Saves' Compare, Back up and Add (`savesafe`): the only ones that change anything.
mod safefs;
mod savecat;
mod saves;
/// Saves' Compare, Back up and Add (#142).
mod savesafe;
mod settings;
mod shaders;
mod start;
/// `JAXE_<NAME>` (a switch's name before the rename to ViCity) as `VICITY_<NAME>`: the engine's own rule.
#[allow(dead_code)]
#[path = "../../../crates/vicity-core/src/switches.rs"]
mod switches;
mod tools;
mod transaction;
mod tune;
mod update;
mod verify;
mod winfit;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::i18n::tr;

struct App {
    root: Option<PathBuf>,
    hardware: hardware::Hardware,
    /// One settings write at a time.
    io: Mutex<()>,
    /// Play is preparing the game (downloads, files) and has not started it yet.
    preparing: AtomicBool,
    /// The game Play started (kept so its handle stays open while it runs).
    game: Mutex<Option<std::process::Child>>,
    /// Shaders are being compiled (`compile_shaders`).
    compiling: AtomicBool,
    /// The engine compiling them, for Stop.
    compile: Mutex<Option<std::process::Child>>,
    /// Stop was pressed for the compile that runs.
    stop: AtomicBool,
    /// One change of the saves at a time.
    saves_io: Mutex<()>,
    /// An update is being downloaded or put in place (`update_install`).
    updating: AtomicBool,
    /// The release the window was shown (`update_check`): the one an install takes.
    release: Mutex<Option<update::Release>>,
    /// One change of the mods folders at a time.
    mods_io: Mutex<()>,
    /// The mod picked to add, copied aside until it is confirmed (`mods_inspect`, `mods_add`).
    mod_stage: Mutex<Option<mods::Staged>>,
    /// Guards the game-file check's results file (`verify`).
    verify_io: Mutex<()>,
    /// The full game-file check runs (`verify_full`).
    verifying: AtomicBool,
    /// Stop was pressed for the full check (or Play started).
    verify_stop: AtomicBool,
    /// The shader cache is being moved (`cache_move`).
    moving_cache: AtomicBool,
    /// XeSS, Apex ANR or multiplayer is being downloaded from Tools (`get_download`).
    fetching: AtomicBool,
    /// Tune runs (`tune_start`; it holds `preparing` too, so everything that waits for Play waits for it).
    tuning: AtomicBool,
    /// Stop was pressed for Tune (or the window is closing).
    tune_stop: AtomicBool,
    /// The game a Tune run started.
    tune_game: Mutex<Option<std::process::Child>>,
    /// How far Tune is, for a window that comes back (`tune_state`).
    tune_progress: Mutex<Option<tune::Progress>>,
    /// The last Tune's answer, until it is dismissed.
    tune_last: Mutex<Option<tune::Report>>,
    /// A Tune cut short (the launcher closed mid-run) put back at this start: what could not be.
    tune_recovered: Mutex<Option<Vec<String>>>,
    /// The Benchmark runs (`bench_start`). It holds `tuning` too (and so `preparing`): it takes Tune's copy of the
    /// files, its lock and its Stop, and everything that waits for Tune waits for it.
    benching: AtomicBool,
    /// How far the Benchmark is, for a window that comes back (`bench_state`).
    bench_progress: Mutex<Option<bench::Progress>>,
    /// The last Benchmark's answer, until it is dismissed.
    bench_last: Mutex<Option<bench::Report>>,
    /// The saves catalogue as last read (`saves_catalogue`); a read that failed is not kept.
    catalogue: Mutex<Option<savecat::Fetched>>,
    /// A save is being downloaded (`saves_download`): one at a time, and Tune and the Benchmark wait for it.
    downloading: AtomicBool,
}

/// Clears `preparing` (or `compiling`) however Play (or the compile) ends.
struct Preparing<'a>(&'a AtomicBool);

impl Drop for Preparing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

type Reply<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl App {
    /// The install, if `vicity.ps1` is there (else every action that needs it
    /// says so: `names::not_an_install`).
    fn install(&self) -> Reply<&Path> {
        match &self.root {
            Some(r) => names::not_an_install(r).map_or(Ok(r), Err),
            None => Err(tr!("main.no_install")),
        }
    }
    fn ini(&self) -> Reply<PathBuf> {
        Ok(self.install()?.join("vicity.ini"))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Boot {
    backup_budget: u64,
    recovery_pending: bool,
    restored: bool,
    last_addons: String,
    root: String,
    root_ok: bool,
    root_problem: Option<String>,
    version: String,
    launcher_version: &'static str,
    settings: BTreeMap<String, String>,
    title: Option<game::Title>,
    hardware: hardware::Hardware,
    auto: hardware::Auto,
    /// The launch plan's own detail tables. The UI previews overrides and resets only Ultra's keys.
    detail_presets: BTreeMap<&'static str, BTreeMap<String, &'static str>>,
    /// Settings recommended for this PC, for the player to take or leave.
    recommend: hardware::Recommendation,
    /// The Support button has a page to open (`pcsetup::SUPPORT_PAYPAL` is filled in).
    support: bool,
}

#[tauri::command]
fn boot(app: State<'_, App>) -> Boot {
    // An older install's settings: the one-time changes vicity.ps1 makes at its first start, made and saved now.
    // Best effort: a file that cannot be written (read-only, a protected folder) still opens; vicity.ps1 then
    // makes the changes itself, and saving a pick shows the write error.
    if tune_quiet(&app)
        && let (Ok(ini), Ok(_lock)) = (app.ini(), app.io.lock())
        && let Ok(entries) = settings::load(&ini)
    {
        let up = settings::migrate(&entries);
        if !entries.is_empty() && !up.is_empty() {
            let _ = settings::save(&ini, &up);
        }
    }
    // The window of a launcher an update started has come up: the update stays (see `update`).
    if let Ok(root) = app.install()
        && let Err(error) = update::mark_started(root)
    {
        game::message("ViCity", &handoff_error(error));
    }
    boot_of(&app)
}

fn boot_of(app: &App) -> Boot {
    let root = app.root.clone().unwrap_or_default();
    let mut restored = false;
    let (root_ok, root_problem) = match app.install() {
        Ok(dir) if dir.join(".vicity-pending").exists() => match transaction::lock(dir) {
            Ok(_) => {
                restored = true;
                (true, None)
            }
            Err(e) => (false, Some(e)),
        },
        Ok(_) => (true, None),
        Err(e) => (false, Some(e)),
    };
    let mut settings: BTreeMap<String, String> = BTreeMap::new();
    if root_ok {
        if let Ok(entries) = settings::load(&root.join("vicity.ini")) {
            settings.extend(entries);
        }
        // No game folder saved: the one the classic launcher finds by itself.
        if settings.get("GameDir").is_none_or(|d| d.trim().is_empty())
            && let Some(d) = game::guess_game_dir(&root)
        {
            settings.insert("GameDir".into(), d.display().to_string());
        }
    }
    let title = settings
        .get("GameDir")
        .and_then(|d| game::read_title(Path::new(d)));
    Boot {
        backup_budget: transaction::budget(),
        recovery_pending: !root_ok
            && app
                .install()
                .is_ok_and(|dir| dir.join(".vicity-pending").exists()),
        restored,
        last_addons: if root_ok {
            addons::last(&root)
        } else {
            String::new()
        },
        version: game::version(&root),
        root: root.display().to_string(),
        root_ok,
        root_problem,
        launcher_version: env!("CARGO_PKG_VERSION"),
        settings,
        title,
        auto: hardware::auto(&app.hardware),
        recommend: hardware::recommend(&app.hardware),
        detail_presets: launch::DETAIL_PRESETS
            .iter()
            .map(|&(name, settings)| {
                let rows = settings.iter().map(|(k, v)| (format!("D_{k}"), *v));
                (name, rows.collect())
            })
            .collect(),
        hardware: app.hardware.clone(),
        support: pcsetup::has_support(),
    }
}

/// Saves `values` over the settings file. A file `vicity.ps1` has never
/// written gets `SmoothOnce=4`, else its first start would treat the picks as
/// an old install's and put several back to defaults.
#[tauri::command]
fn save_settings(app: State<'_, App>, values: BTreeMap<String, String>) -> Reply<()> {
    tune_free(&app, app.install()?, false)?;
    let ini = app.ini()?;
    let _lock = app.io.lock().map_err(err)?;
    let mut values = values;
    let have = settings::load(&ini).map_err(err)?;
    if !have.iter().any(|(k, _)| k == "SmoothOnce") && !values.contains_key("SmoothOnce") {
        values.insert("SmoothOnce".into(), "4".into());
    }
    settings::save(&ini, &values).map(drop).map_err(err)
}

/// The window's language changed (the `Language` setting, saved by `save_settings`): the backend's texts follow.
#[tauri::command]
fn set_language(name: String) {
    i18n::set_language(&name);
}

/// Checks a picked game folder: the title in it, or why it is not one.
#[tauri::command]
fn check_game_dir(dir: String) -> Reply<game::Title> {
    let d = Path::new(&dir);
    let t = game::read_title(d).ok_or_else(|| tr!("main.not_game_dir"))?;
    if !d.join(&t.exe).is_file() {
        return Err(tr!("main.exe_missing", exe = t.exe));
    }
    Ok(t)
}

/// Tune runs (in this window or another), or an earlier Tune's copy of the files still waits to be put back: what
/// Tune puts back would undo a change made now, so nothing that it guards is changed meanwhile. With `retry` the
/// put-back is tried again here (the commands that run off the window's thread; the others only refuse).
fn tune_free(app: &App, root: &Path, retry: bool) -> Reply<()> {
    if app.benching.load(Ordering::SeqCst) {
        return Err(tr!("main.bench_running"));
    }
    if app.tuning.load(Ordering::SeqCst) || tune::running_elsewhere(root) {
        return Err(tr!("main.tune_running"));
    }
    if tune::pending(root) {
        let problems = if retry {
            tune::recover(root).unwrap_or_default()
        } else {
            Vec::new()
        };
        if tune::pending(root) {
            return Err(if problems.is_empty() {
                tr!("main.tune_pending")
            } else {
                tr!("main.tune_pending_problems", problems = problems.join("\n"))
            });
        }
    }
    Ok(())
}

/// Nothing Tune guards is written by the launcher by itself (a migration, the crash mark) while Tune runs or its copy
/// waits to be put back.
fn tune_quiet(app: &App) -> bool {
    app.install().is_ok_and(|r| {
        !app.tuning.load(Ordering::SeqCst) && !tune::running_elsewhere(r) && !tune::pending(r)
    })
}

#[tauri::command]
fn last_addons(app: State<'_, App>) -> Reply<String> {
    Ok(addons::last(app.install()?))
}

/// Play: prepares and starts the game (see `start`), telling the window each
/// step (`play-progress`). The game already running: the answer is the error
/// "running" unless `force`, which ends it first (as the classic launcher's
/// "End it and start again?").
#[tauri::command]
async fn play(
    handle: AppHandle,
    selections: BTreeMap<String, String>,
    force: bool,
    detail_choices: BTreeMap<String, Vec<String>>,
) -> Reply<start::Started> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    tune_free(&app, &root, true)?;
    if app
        .preparing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.play.starting"));
    }
    if app.updating.load(Ordering::SeqCst) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.updating"));
    }
    // The shader cache being moved, or Tools downloading what Play would put in place: checked after `preparing`
    // is set, which those set first and then look at, so one of two clicks at once always sees the other.
    if app.moving_cache.load(Ordering::SeqCst) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.moving_cache"));
    }
    if app.fetching.load(Ordering::SeqCst) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.fetching"));
    }
    // Shaders being compiled: vicity-engine.exe already runs (and Restart would end the compile).
    if app.compiling.load(Ordering::SeqCst) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.compiling"));
    }
    // A save action copying the saves (Back up, Export, Restore...): the game would write them meanwhile. Checked
    // after `preparing` is set, which a save action checks after it takes the lock: one of the two waits.
    if matches!(
        app.saves_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.saves"));
    }
    // The same for a mod being turned on or off, added or removed (see `mods_free`).
    if matches!(
        app.mods_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        app.preparing.store(false, Ordering::SeqCst);
        return Err(tr!("main.play.mods"));
    }
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _preparing = Preparing(&app.preparing);
        // The game files: a full check that runs stops (the game reads them now), and missing or differing files
        // start the game only once the player has acknowledged exactly them ("game-files": the window asks).
        app.verify_stop.store(true, Ordering::SeqCst);
        if let Some(r) = quick_check(&app, &root)
            && r.needs_ack()
        {
            return Err("game-files".to_owned());
        }
        let play_lock =
            update::Lock::for_play(&root).ok_or_else(|| tr!("main.update.other_window"))?;
        if game::running() {
            if !force {
                return Err("running".to_owned());
            }
            let _ = h.emit("play-progress", tr!("main.play.ending"));
            game::end_game();
        }
        let say = |m: &str| {
            let _ = h.emit("play-progress", m);
        };
        let inp = start::Input {
            root: &root,
            hw: &app.hardware,
            detail_choices: &detail_choices,
            io: &app.io,
            selections: None,
        };
        let report = |event: fetch::Progress| {
            let _ = h.emit("addon-progress", event);
        };
        let trial = update::Trial::begin(&root, &play_lock);
        let (started, child) = start::start_observed(
            &inp,
            &say,
            &start::Opts::default(),
            Some(&report),
            Some(&selections),
        )?;
        drop(play_lock);
        if let Some(trial) = trial {
            trial.watch(&child, true);
        }
        if let Ok(mut g) = app.game.lock() {
            *g = Some(child);
        }
        Ok(started)
    })
    .await
    .map_err(err)?
}

/// "benching" (the Benchmark runs), "tuning" (Tune runs), "compiling" (the shader compile runs), "running" (vicity-engine.exe is there), "preparing" (Play still prepares) or
/// "idle".
#[tauri::command]
fn status(app: State<'_, App>) -> &'static str {
    if app.benching.load(Ordering::SeqCst) {
        "benching"
    } else if app.tuning.load(Ordering::SeqCst) {
        "tuning"
    } else if app.compiling.load(Ordering::SeqCst) {
        "compiling"
    } else if app.preparing.load(Ordering::SeqCst) {
        "preparing"
    } else if game::running() {
        "running"
    } else {
        "idle"
    }
}

/// Compiles every shader the game has met, ahead of play (`fresh`: all of them again, the compiled ones set
/// aside first), telling the window (`compile-progress`). Not while the game runs or starts.
#[tauri::command]
async fn compile_shaders(handle: AppHandle, fresh: bool) -> Reply<shaders::Compiled> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    tune_free(&app, &root, true)?;
    if app
        .compiling
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.compile.running"));
    }
    let busy = if app.updating.load(Ordering::SeqCst) {
        Some(tr!("main.compile.updating"))
    } else if app.moving_cache.load(Ordering::SeqCst) {
        Some(tr!("main.compile.moving_cache"))
    } else if app.fetching.load(Ordering::SeqCst) {
        Some(tr!("main.compile.fetching"))
    } else if app.preparing.load(Ordering::SeqCst) {
        Some(tr!("main.compile.starting"))
    } else if game::running() {
        Some(tr!("main.compile.game"))
    } else {
        None
    };
    if let Some(why) = busy {
        app.stop.store(false, Ordering::SeqCst);
        app.compiling.store(false, Ordering::SeqCst);
        return Err(why);
    }
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _compiling = Preparing(&app.compiling);
        let choices = BTreeMap::new();
        let inp = start::Input {
            root: &root,
            hw: &app.hardware,
            detail_choices: &choices,
            io: &app.io,
            selections: None,
        };
        let step = |s: shaders::Step| {
            let _ = h.emit("compile-progress", s);
        };
        // A Stop pressed before this call came counts (the window shows Stop at once); it is spent here.
        let done = shaders::compile(&inp, fresh, &step, &app.compile, &app.stop);
        app.stop.store(false, Ordering::SeqCst);
        done
    })
    .await
    .map_err(err)?
}

/// Stops the shader compile that runs; what it made is kept.
#[tauri::command]
fn stop_compile(app: State<'_, App>) {
    shaders::stop(&app.compile, &app.stop);
}

#[tauri::command]
async fn cache_info(dir: String) -> game::CacheInfo {
    let path = game::cache_dir(&dir);
    tauri::async_runtime::spawn_blocking(move || game::cache_info(&path))
        .await
        .unwrap_or(game::CacheInfo {
            path: String::new(),
            bytes: 0,
            files: 0,
            has_pipelines: false,
        })
}

/// The saved settings with their defaults, and the game's title id (from the saved or found game folder).
fn saved(root: &Path) -> (launch::Settings, Option<String>) {
    let s = launch::Settings::from_entries(
        &settings::load(&root.join("vicity.ini")).unwrap_or_default(),
    );
    let dir = if s.get("GameDir").trim().is_empty() {
        game::guess_game_dir(root)
    } else {
        Some(PathBuf::from(s.get("GameDir")))
    };
    let tid = dir.and_then(|d| game::read_title(&d)).map(|t| t.title_id);
    (s, tid)
}

/// A crash of the game the launcher has not asked about yet (see `reports::check`); remembered as asked about.
#[tauri::command]
async fn crash_check(handle: AppHandle) -> Option<reports::Crash> {
    // Off the window's thread: the newest error log is read whole.
    tauri::async_runtime::spawn_blocking(move || crash_check_now(&handle.state::<App>()))
        .await
        .ok()
        .flatten()
}

fn crash_check_now(app: &App) -> Option<reports::Crash> {
    // A Tune run's crash is in its report; the mark it would save would be put back.
    if !tune_quiet(app) {
        return None;
    }
    let root = app.install().ok()?;
    let (s, tid) = saved(root);
    let ini = root.join("vicity.ini");
    reports::check(root, &tid?, s.get("CrashSeen"), &|stamp| {
        if let Ok(_lock) = app.io.lock() {
            let _ = settings::save(
                &ini,
                &BTreeMap::from([("CrashSeen".to_owned(), stamp.to_owned())]),
            );
        }
    })
}

/// Sends a crash report or feedback to the developers (`reports::send`). The answer is the text to show: Ok when
/// it was sent, Err when not.
#[tauri::command]
async fn send_report(
    handle: AppHandle,
    kind: String,
    message: String,
    with_logs: bool,
) -> Reply<String> {
    if kind != "crash" && kind != "feedback" {
        return Err(format!("unknown report {kind}"));
    }
    let root = handle.state::<App>().install()?.to_path_buf();
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let (s, title_id) = saved(&root);
        let ctx = reports::Ctx {
            root: &root,
            title_id,
            // The version vicity.ps1 reports (its fallbacks included), so both launchers name an install alike.
            version: game::release_version(&root),
            hw: &app.hardware,
            profile: s.get("Profile").to_owned(),
            lang: s.get("Language").to_owned(),
            tester_key: s.get("TesterKey").to_owned(),
        };
        let r = reports::send(&ctx, &kind, &message, with_logs);
        let text = reports::result_text(&r);
        if r.ok { Ok(text) } else { Err(text) }
    })
    .await
    .map_err(err)?
}

/// Puts the logs zip on the desktop; its path.
#[tauri::command]
async fn save_logs(app: State<'_, App>) -> Reply<String> {
    let root = app.install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let (_, tid) = saved(&root);
        reports::save_logs(&root, tid.as_deref()).map(|p| p.display().to_string())
    })
    .await
    .map_err(err)?
}

/// The install and the title its saves are kept under.
fn save_place(app: &App) -> Reply<(PathBuf, String)> {
    let root = app.install()?.to_path_buf();
    let tid = saved(&root).1.ok_or_else(|| tr!("start.pick_game_dir"))?;
    Ok((root, tid))
}

/// Saves change only with the game closed (it writes them while it runs) and not while Play prepares (it backs
/// them up).
fn saves_free(app: &App) -> Reply<()> {
    tune_free(app, app.install()?, true)?;
    if app.preparing.load(Ordering::SeqCst) {
        return Err(tr!("main.saves.starting"));
    }
    if game::running() && !app.compiling.load(Ordering::SeqCst) {
        return Err(tr!("main.saves.game"));
    }
    Ok(())
}

/// How a save action may run.
#[derive(Clone, Copy, PartialEq)]
enum SaveUse {
    /// Reads only what is there (the list): any time.
    Look,
    /// Changes the backups, not the saves (delete one): one at a time.
    Backups,
    /// Copies the saves or puts others in place: one at a time, and only with the game closed (it writes
    /// them while it runs; a copy made meanwhile can hold a half-written save).
    Saves,
}

/// Runs a save action off the window's thread.
async fn with_saves<T: Send + 'static>(
    handle: AppHandle,
    to: SaveUse,
    f: impl FnOnce(&Path, &str) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        // One at a time (two windows, a double click, a delete during a restore). Taken before the check of
        // the game: Play sets `preparing` first and then looks at this lock, so one of the two waits.
        let _lock = (to != SaveUse::Look).then(|| app.saves_io.lock());
        if to == SaveUse::Saves {
            saves_free(&app)?;
        }
        let (root, tid) = save_place(&app)?;
        f(&root, &tid)
    })
    .await
    .map_err(err)?
}

/// The story slots and every backup.
#[tauri::command]
async fn list_saves(handle: AppHandle) -> Reply<saves::Saves> {
    with_saves(handle, SaveUse::Look, |r, t| Ok(saves::list(r, t))).await
}

#[tauri::command]
async fn backup_saves(handle: AppHandle) -> Reply<String> {
    with_saves(handle, SaveUse::Saves, saves::make_backup).await
}

#[tauri::command]
async fn restore_backup(handle: AppHandle, kind: String, id: String) -> Reply<Option<String>> {
    with_saves(handle, SaveUse::Saves, move |r, t| {
        saves::restore(r, t, &kind, &id)
    })
    .await
}

#[tauri::command]
async fn delete_backup(handle: AppHandle, id: String) -> Reply<()> {
    with_saves(handle, SaveUse::Backups, move |r, t| {
        saves::delete_backup(r, t, &id)
    })
    .await
}

/// Imports a save zip or folder; the number of save folders taken.
#[tauri::command]
async fn import_saves(handle: AppHandle, path: String) -> Reply<usize> {
    with_saves(handle, SaveUse::Saves, move |r, t| {
        saves::import(r, t, Path::new(&path)).map(|(n, _)| n)
    })
    .await
}

/// Every save in a zip on the desktop; its path.
#[tauri::command]
async fn export_saves(handle: AppHandle) -> Reply<String> {
    with_saves(handle, SaveUse::Saves, |r, t| {
        saves::export(r, t).map(|p| p.display().to_string())
    })
    .await
}

// ---- Compare, Back up and Add (see `savesafe`) ----

/// Runs a Compare, Back up or Add off the window's thread, for the title the launcher has selected, holding the
/// save-change lock (`savesafe::SaveLock`, the same in both launchers and every start of the game) for its whole
/// run. It only refuses (`savesafe::gate`, asked under the lock): while the Benchmark, a Tune or Play's preparing
/// runs, while another save change or a start of the game holds the lock, while work another part of the launcher
/// left (a Tune's copy, an install) waits, or, for `changes`, while the game runs. Nothing is recovered or finished
/// from here. `f` gets whether the game runs, to ask again just before a move.
async fn with_safe<T: Send + 'static>(
    handle: AppHandle,
    changes: bool,
    f: impl FnOnce(&Path, &str, &dyn Fn() -> bool) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let _lock = changes.then(|| app.saves_io.lock());
        if app.benching.load(Ordering::SeqCst) {
            return Err(tr!("main.bench.running"));
        }
        if app.tuning.load(Ordering::SeqCst) {
            return Err(tr!("main.tune_running"));
        }
        if app.preparing.load(Ordering::SeqCst) {
            return Err(tr!("main.saves.starting"));
        }
        let _saves = savesafe::SaveLock::take()?;
        let (root, tid) = save_place(&app)?;
        let game_runs = || game::running() && !app.compiling.load(Ordering::SeqCst);
        savesafe::gate(&root, changes && game_runs())?;
        f(&root, &tid, &game_runs)
    })
    .await
    .map_err(err)?
}

/// `title` when it is the one the launcher has selected (the confirmation named it); else refused.
fn selected(tid: &str, title: &str) -> Reply<()> {
    if tid.eq_ignore_ascii_case(title) {
        Ok(())
    } else {
        Err(tr!("savesafe.not_selected", title = title, selected = tid))
    }
}

/// A source compared with the saves; nothing is written.
#[tauri::command]
async fn saves_compare(handle: AppHandle, kind: String, path: String) -> Reply<savesafe::Preview> {
    with_safe(handle, false, move |r, t, _| {
        savesafe::compare(r, t, &kind, &path)
    })
    .await
}

/// The backups made for Add, and what is there besides; nothing is written.
#[tauri::command]
async fn saves_safe_list(handle: AppHandle) -> Reply<savesafe::SafeList> {
    tauri::async_runtime::spawn_blocking(move || {
        let (root, tid) = save_place(&handle.state::<App>())?;
        savesafe::list(&root, &tid)
    })
    .await
    .map_err(err)?
}

/// A new backup of the saves and storage of `title`, whose folder the window showed as `dest`.
#[tauri::command]
async fn saves_safe_backup(
    handle: AppHandle,
    title: String,
    dest: String,
) -> Reply<savesafe::SafeBackup> {
    with_safe(handle, true, move |r, t, _| {
        selected(t, &title)?;
        savesafe::backup(r, &title, &dest)
    })
    .await
}

/// The chosen story slots put in as new versions, as the confirmation showed them: `title` and its folder `dest`,
/// the compare `token`, the backup `backup`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn saves_add(
    handle: AppHandle,
    title: String,
    dest: String,
    kind: String,
    path: String,
    slots: Vec<String>,
    token: String,
    backup: String,
) -> Reply<savesafe::AddResult> {
    with_safe(handle, true, move |r, t, game_runs| {
        selected(t, &title)?;
        savesafe::add(
            r, &title, &dest, &kind, &path, &slots, &token, &backup, game_runs,
        )
    })
    .await
}

/// Opens one of the install's folders: logs, mods, data, saves (the title's), install, game, cache.
#[tauri::command]
fn open_folder(app: State<'_, App>, which: String, extra: Option<String>) -> Reply<()> {
    let root = app.install()?;
    let dir = match which.as_str() {
        "install" => root.to_path_buf(),
        "logs" => root.join("logs"),
        "mods" => root.join("mods"),
        // VISE's Luau mods (Open VISE Scripts Folder).
        "scripts" => root.join("bin").join("scripts"),
        "plugins" => root.join("bin").join("plugins"),
        "data" => root.join("data"),
        // The title's saves with their backups beside them.
        "saves" => {
            let (root, tid) = save_place(&app)?;
            root.join("data").join(tid)
        }
        // The backups Add needs, when there are any (the folder is never made for this).
        "save-backups" => {
            let (root, tid) = save_place(&app)?;
            let area = savesafe::backups_folder(&root, &tid)?;
            return game::show_folder(&area).map_err(err);
        }
        "game" => PathBuf::from(
            extra
                .filter(|d| !d.is_empty())
                .ok_or_else(|| tr!("main.no_game_dir"))?,
        ),
        "cache" => game::cache_dir(extra.as_deref().unwrap_or_default()),
        // The last Benchmark's report (else the folder they are all in).
        "benchmark" => {
            let last = app
                .bench_last
                .lock()
                .ok()
                .and_then(|l| l.as_ref().map(|r| PathBuf::from(&r.dir)))
                .filter(|d| d.is_dir());
            match last {
                Some(d) => d,
                None => {
                    let d = bench::report_dir(root, "x");
                    d.parent().map(Path::to_path_buf).unwrap_or(d)
                }
            }
        }
        _ => return Err(format!("unknown folder {which}")),
    };
    game::open_folder(&dir).map_err(err)
}

// ---- updates (see `update`) ----

/// The newest release and its notes, against the install's version. Nothing is downloaded.
#[tauri::command]
async fn update_check(handle: AppHandle) -> Reply<update::Info> {
    let root = handle.state::<App>().install()?.to_path_buf();
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let r = update::check()?;
        let info = update::info(&game::version(&root), &r);
        if let Ok(mut slot) = h.state::<App>().release.lock() {
            *slot = Some(r);
        }
        Ok(info)
    })
    .await
    .map_err(err)?
}

/// The previous version an update keeps, if any.
#[tauri::command]
fn update_kept(app: State<'_, App>) -> Option<update::Kept> {
    update::kept_version(app.install().ok()?)
}

/// Opens the release's page (or the releases page) in the browser.
#[tauri::command]
fn update_page(app: State<'_, App>) -> Reply<()> {
    let page = app
        .release
        .lock()
        .ok()
        .and_then(|r| r.as_ref().map(|r| r.page.clone()))
        .filter(|p| p.starts_with(&format!("https://github.com/{}/", update::REPO)))
        .unwrap_or_else(|| format!("https://github.com/{}/releases", update::REPO));
    std::process::Command::new("explorer.exe")
        .arg(page)
        .spawn()
        .map(drop)
        .map_err(err)
}

/// Not while the game runs or starts, shaders compile or another update runs: takes `updating`.
fn update_free(app: &App) -> Reply<()> {
    tune_free(app, app.install()?, true)?;
    // Taken first, then the others looked at: Play and Compile take theirs first and then look at this one, so
    // one of two clicks at once always sees the other.
    if app
        .updating
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.update.running"));
    }
    let busy = if app.preparing.load(Ordering::SeqCst) || app.compiling.load(Ordering::SeqCst) {
        Some(tr!("main.update.busy"))
    } else if app.fetching.load(Ordering::SeqCst) {
        Some(tr!("main.update.fetching"))
    } else if game::running() {
        Some(tr!("main.update.game"))
    } else {
        None
    };
    if let Some(why) = busy {
        app.updating.store(false, Ordering::SeqCst);
        return Err(why);
    }
    Ok(())
}

/// The launcher to start after an update or going back: the install's own, else this one.
fn launcher_after(root: &Path, own: Option<PathBuf>) -> Option<PathBuf> {
    let installed = root.join(update::LAUNCHER);
    if installed.is_file() {
        Some(installed)
    } else {
        own.filter(|p| p.is_file())
    }
}

fn handoff_error(error: String) -> String {
    format!("{error}\n{} > {} > {}", tr!("ui.tools.title"), tr!("ui.upd.title"), tr!("ui.upd.go_back"))
}

/// Downloads the release the window showed, checks its SHA-256, puts it in place (`update-progress` says how
/// far), starts the new launcher and closes this one once the new one's window has come up. When it does not
/// come up within a minute and a half, this window stays open with Go Back available.
#[tauri::command]
async fn update_install(handle: AppHandle) -> Reply<String> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    let release = app
        .release
        .lock()
        .map_err(err)?
        .clone()
        .ok_or_else(|| tr!("main.update.check_first"))?;
    let current = game::version(&root);
    if !update::newer(&current, &release.version) {
        return Err(tr!("main.update.newest", current = current));
    }
    update_free(&app)?;
    let own = std::env::current_exe().ok();
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _updating = Preparing(&app.updating);
        let step = |s: update::Step| {
            let _ = h.emit("update-progress", s);
        };
        // Held until the new launcher is up or the handoff fails: no other launcher touches the
        // update meanwhile.
        let lock = update::Lock::take(&root).ok_or_else(|| tr!("main.update.another"))?;
        let j = update::install(&root, &current, &release, &step, &lock).map_err(|why| {
            if update::read_journal(&root).is_some_and(|j| j.state == "waiting") {
                handoff_error(why)
            } else {
                why
            }
        })?;
        let lock = lock.handoff();
        step(update::Step {
            say: tr!("main.update.starting_new"),
            done: 1,
            total: 1,
        });
        // A complete install with a failed launcher handoff still belongs
        // to the player. Expose Go Back in the existing window.
        let failed = |why: String| {
            match update::mark_started(&root) {
                Ok(()) => handoff_error(why),
                Err(error) => handoff_error(format!("{why}\n{error}")),
            }
        };
        let own = if update::replaced_launcher(&j) {
            None
        } else {
            own
        };
        let Some(exe) = launcher_after(&root, own) else {
            return Err(failed(tr!("main.update.no_launcher")));
        };
        let mut child = match std::process::Command::new(&exe).current_dir(&root).spawn() {
            Ok(c) => c,
            Err(e) => return Err(failed(tr!("main.update.launcher_failed", error = e))),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            if update::read_journal(&root).is_some_and(|j| j.state == "started") {
                drop(lock);
                h.exit(0);
                return Ok(tr!("main.update.done", version = release.version));
            }
            let ended = child.try_wait().ok().flatten().is_some();
            if ended || std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(tr!(
                    "main.update.not_started",
                    version = release.version
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    })
    .await
    .map_err(err)?
}

/// Puts the previous version an update kept back, then starts its launcher and closes this one.
#[tauri::command]
async fn update_go_back(handle: AppHandle) -> Reply<()> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    update_free(&app)?;
    let own = std::env::current_exe().ok();
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _updating = Preparing(&app.updating);
        let _lock = update::Lock::take(&root).ok_or_else(|| tr!("main.update.other_window"))?;
        if game::running() {
            return Err(tr!("main.update.game"));
        }
        update::go_back(&root, &_lock)?;
        if let Some(exe) = launcher_after(&root, own) {
            let _ = std::process::Command::new(exe).current_dir(&root).spawn();
        }
        h.exit(0);
        Ok(())
    })
    .await
    .map_err(err)?
}

// ---- mods (see `mods`) ----

/// The mods folders change only with the game closed (it loads the mods as it starts, and holds them while it
/// runs), and not while Play prepares (it puts multiplayer's files into mods\), shaders compile or an update runs.
/// Called with `mods_io` held: Play sets `preparing` first and then looks at that lock, so one of the two waits. A
/// compile (`vicity-engine.exe precompile` loads no mods) and an update (it keeps mods\) do not look at the lock.
fn mods_free(app: &App) -> Reply<()> {
    tune_free(app, app.install()?, true)?;
    if app.preparing.load(Ordering::SeqCst) {
        return Err(tr!("main.mods.starting"));
    }
    if app.compiling.load(Ordering::SeqCst) {
        return Err(tr!("main.mods.compiling"));
    }
    if app.updating.load(Ordering::SeqCst) {
        return Err(tr!("main.mods.updating"));
    }
    if game::running() {
        return Err(tr!("main.mods.game"));
    }
    Ok(())
}

/// Runs a change of the mods folders off the window's thread, one at a time and only with the game closed.
async fn with_mods<T: Send + 'static>(
    handle: AppHandle,
    f: impl FnOnce(&App, &mods::Dirs) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let root = app.install()?.to_path_buf();
        let _lock = app.mods_io.lock().map_err(err)?;
        mods_free(&app)?;
        f(&app, &mods::Dirs::new(&root))
    })
    .await
    .map_err(err)?
}

/// Refresh the bundled catalogue's version badges on request. The window
/// keeps its bundled versions and shows a localized notice on failure.
#[tauri::command]
async fn mods_versions() -> Reply<HashMap<String, String>> {
    tauri::async_runtime::spawn_blocking(mods::versions)
        .await
        .map_err(|_| tr!("ui.discover.unavailable"))
}

#[tauri::command]
fn recovery_pending(app: State<'_, App>) -> bool {
    app.install()
        .is_ok_and(|dir| dir.join(".vicity-pending").exists())
}
#[tauri::command]
async fn pending_files(handle: AppHandle) -> Reply<transaction::Review> {
    with_mods(handle, |_, d| transaction::review(&d.root).map_err(err)).await
}
#[tauri::command]
async fn resolve_files(handle: AppHandle, shown: transaction::Review, restore: bool) -> Reply<()> {
    with_mods(handle, move |_, d| {
        transaction::resolve(&d.root, shown, restore)
    })
    .await
}
#[tauri::command]
async fn clean_backups(handle: AppHandle) -> Reply<()> {
    with_mods(handle, |_, d| {
        let _guard = transaction::lock(&d.root)?;
        transaction::backups(&d.root, true).map(drop).map_err(err)
    })
    .await
}

/// Every mod in the folders the engine loads from, on and off.
#[tauri::command]
async fn mods_list(handle: AppHandle) -> Reply<mods::Listing> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let d = mods::Dirs::new(&root);
        if app.preparing.load(Ordering::SeqCst) {
            return Err(tr!("main.mods.starting"));
        }
        let _lock = transaction::lock(&root)?;
        if mods_free(&app).is_ok() {
            mods::adopt(&d).map_err(err)?;
        }
        let bytes = transaction::backups(&root, false).map_err(err)?;
        let mut list = mods::list(&d);
        list.bytes = bytes;
        Ok(list)
    })
    .await
    .map_err(err)?
}

/// Turns a mod on or off: moves it with its companion files (the ones the window showed) out of or into
/// `disabled\`.
#[tauri::command]
async fn mods_set(
    handle: AppHandle,
    place: String,
    name: String,
    enable: bool,
    companions: Vec<String>,
) -> Reply<()> {
    let place = mods::Place::parse(&place)?;
    with_mods(handle, move |_, d| {
        mods::set_enabled(d, place, &name, enable, &companions)
    })
    .await
}

/// Moves a mod and its companion files (the ones the window showed and asked about) to the recycle bin. The names
/// that went.
#[tauri::command]
async fn mods_remove(
    handle: AppHandle,
    place: String,
    name: String,
    enabled: bool,
    companions: Vec<String>,
) -> Reply<Vec<String>> {
    let place = mods::Place::parse(&place)?;
    with_mods(handle, move |_, d| {
        mods::remove(d, place, &name, enabled, &companions, &mods::to_recycle_bin)
    })
    .await
}

/// Copies (or unpacks) a picked .dll, .asi or .zip aside and says what adding it would do; nothing is added yet.
#[tauri::command]
async fn mods_inspect(handle: AppHandle, path: String) -> Reply<mods::AddPlan> {
    let root = handle.state::<App>().install()?.to_path_buf();
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let token = format!(
            "{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let st = mods::stage(Path::new(&path), &mods::Dirs::new(&root), &token)?;
        let plan = st.plan.clone();
        // One picked mod at a time: an older one's copy goes.
        *h.state::<App>().mod_stage.lock().map_err(err)? = Some(st);
        Ok(plan)
    })
    .await
    .map_err(err)?
}

/// Adds the mod `mods_inspect` showed (`token`), turned on or off, replacing the names it showed when `replace`.
#[tauri::command]
async fn mods_add(
    handle: AppHandle,
    token: String,
    enable: bool,
    replace: bool,
) -> Reply<Vec<String>> {
    with_mods(handle, move |app, d| {
        let mut slot = app.mod_stage.lock().map_err(err)?;
        let st = slot
            .take_if(|s| s.plan.token == token)
            .ok_or_else(|| tr!("main.mods.pick_again"))?;
        let r = mods::commit(&st, d, enable, replace);
        // A refusal that may be answered (tick Replace) keeps the copy for a second try.
        if r.is_err() {
            *slot = Some(st);
        }
        r
    })
    .await
}

/// Drops the copy of a mod that was not added.
#[tauri::command]
fn mods_forget(app: State<'_, App>) {
    if let Ok(mut s) = app.mod_stage.lock() {
        *s = None;
    }
}

// ---- the game files (see `verify`) ----

/// The game folder the settings name (or the one found by itself).
fn game_dir_of(root: &Path) -> Option<PathBuf> {
    let (s, _) = saved(root);
    if s.get("GameDir").trim().is_empty() {
        game::guess_game_dir(root)
    } else {
        Some(PathBuf::from(s.get("GameDir").trim()))
    }
}

/// The quick check of the game folder (None with no game folder yet).
fn quick_check(app: &App, root: &Path) -> Option<verify::Report> {
    let dir = game_dir_of(root)?;
    let cx = verify::Ctx {
        root,
        game_dir: &dir,
        lock: &app.verify_io,
    };
    Some(verify::check(&cx, false, &AtomicBool::new(false), &|_| {}))
}

/// The quick check: every listed file there with the right size, the executable and the small files hashed.
#[tauri::command]
async fn verify_quick(handle: AppHandle) -> Reply<Option<verify::Report>> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || quick_check(&handle.state::<App>(), &root))
        .await
        .map_err(err)
}

/// The full check: every listed file hashed that has not been since it last changed, telling the window how far it
/// is (`verify-progress`). Stop (or Play) ends it; what was hashed is kept.
#[tauri::command]
async fn verify_full(handle: AppHandle) -> Reply<Option<verify::Report>> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    if app
        .verifying
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.verify.running"));
    }
    app.verify_stop.store(false, Ordering::SeqCst);
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _verifying = Preparing(&app.verifying);
        let dir = game_dir_of(&root).ok_or_else(|| tr!("main.verify.pick_game_dir"))?;
        let cx = verify::Ctx {
            root: &root,
            game_dir: &dir,
            lock: &app.verify_io,
        };
        let step = |p: verify::Progress| {
            let _ = h.emit("verify-progress", p);
        };
        Ok(Some(verify::check(&cx, true, &app.verify_stop, &step)))
    })
    .await
    .map_err(err)?
}

/// Stops the full check; what it hashed is kept.
#[tauri::command]
fn verify_stop(app: State<'_, App>) {
    app.verify_stop.store(true, Ordering::SeqCst);
}

/// The player ticked "I understand the risk" for the differing files of `signature` (a report's). Play starts
/// only while the files are still exactly those.
#[tauri::command]
async fn verify_ack(handle: AppHandle, signature: String) -> Reply<()> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let dir = game_dir_of(&root).ok_or_else(|| tr!("main.verify.pick_game_dir"))?;
        let cx = verify::Ctx {
            root: &root,
            game_dir: &dir,
            lock: &app.verify_io,
        };
        verify::acknowledge(&cx, &signature)
    })
    .await
    .map_err(err)?
}

// ---- the classic launcher's tools (see `tools`, and `saves` for presets and another install) ----

/// The save presets the install ships (`saves\presets`).
#[tauri::command]
async fn list_presets(handle: AppHandle) -> Reply<Vec<saves::Preset>> {
    with_saves(handle, SaveUse::Look, |r, _| Ok(saves::presets(r))).await
}

/// Load Save Preset: the preset `file` in place of the saves (kept as a backup first); the number of save folders.
#[tauri::command]
async fn load_preset(handle: AppHandle, file: String) -> Reply<usize> {
    with_saves(handle, SaveUse::Saves, move |r, t| {
        saves::load_preset(r, t, &file).map(|(n, _)| n)
    })
    .await
}

/// What another install (its folder, or its vicity-engine.exe) holds for this game.
#[tauri::command]
async fn other_install(handle: AppHandle, path: String) -> Reply<saves::Other> {
    with_saves(handle, SaveUse::Look, move |r, t| {
        saves::other_install(r, t, Path::new(&path))
    })
    .await
}

/// Import Save from another install: its saves in place of these (kept as a backup first). `from` is the folder
/// the window showed.
#[tauri::command]
async fn import_other(handle: AppHandle, path: String, from: String) -> Reply<String> {
    with_saves(handle, SaveUse::Saves, move |r, t| {
        saves::import_other(r, t, Path::new(&path), &from)
    })
    .await
}

/// Reset Game Settings: the game's settings file (its F10 menu's choices) set aside as settings.ini.old. Not while
/// the game runs or starts (it writes that file). Whether there was one.
#[tauri::command]
async fn reset_game_settings(handle: AppHandle) -> Reply<bool> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let (root, tid) = save_place(&app)?;
        // The saves' lock, as a save action: Play sets `preparing` first and then looks at this lock (it writes
        // this file), so one of two clicks at once waits.
        let _lock = app.saves_io.lock().map_err(err)?;
        tune_free(&app, &root, true)?;
        if app.preparing.load(Ordering::SeqCst) {
            return Err(tr!("main.reset.starting"));
        }
        if game::running() {
            return Err(tr!("main.close_game"));
        }
        tools::reset_game_settings(&root, &tid)
    })
    .await
    .map_err(err)?
}

/// Reset All Settings: every launcher setting back to its default (the game and cache folders, the classic
/// launcher's theme and language and the one-time marks stay).
#[tauri::command]
fn reset_all_settings(app: State<'_, App>) -> Reply<()> {
    tune_free(&app, app.install()?, false)?;
    let ini = app.ini()?;
    let _lock = app.io.lock().map_err(err)?;
    tools::reset_all(&ini).map_err(err)
}

/// Export Settings to `path` (the settings with a list of choices, `keys`); the number written.
#[tauri::command]
fn export_settings(app: State<'_, App>, path: String, keys: Vec<String>) -> Reply<usize> {
    let root = app.install()?;
    let _lock = app.io.lock().map_err(err)?;
    tools::export_settings(root, Path::new(&path), &keys)
}

/// Import Settings, the reading: the file's settings that are one of their choices. Nothing is saved here (the
/// window shows them and saves what the player takes).
#[tauri::command]
fn read_settings_file(path: String, choices: tools::Choices) -> Reply<BTreeMap<String, String>> {
    tools::read_settings_file(Path::new(&path), &choices)
}

/// The four profile slots (`profiles.json`).
#[tauri::command]
fn slots_list(app: State<'_, App>) -> Reply<Vec<Option<tools::SlotInfo>>> {
    tools::slots(app.install()?)
}

#[tauri::command]
fn slot_save(app: State<'_, App>, num: u8, keys: Vec<String>) -> Reply<()> {
    let root = app.install()?;
    tune_free(&app, root, false)?;
    let _lock = app.io.lock().map_err(err)?;
    tools::slot_save(root, num, &keys)
}

/// What loading a slot sets (the window saves it).
#[tauri::command]
fn slot_load(app: State<'_, App>, num: u8, choices: tools::Choices) -> Reply<tools::Loaded> {
    tools::slot_load(app.install()?, num, &choices)
}

/// Copy Launch Info: the text for the clipboard.
#[tauri::command]
fn launch_info(app: State<'_, App>) -> Reply<String> {
    Ok(tools::launch_info(app.install()?, &app.hardware))
}

/// The Switches guide's values: every switch with the settings at their defaults and with the saved ones.
#[tauri::command]
fn switch_values(app: State<'_, App>) -> Reply<tools::SwitchValues> {
    Ok(tools::switch_values(app.install()?, &app.hardware))
}

/// The shader cache in use now.
fn cache_now(root: &Path) -> PathBuf {
    let (s, _) = saved(root);
    game::cache_dir(s.get("CacheDir"))
}

/// What moving the shader cache into `picked` would do.
#[tauri::command]
async fn cache_move_plan(handle: AppHandle, picked: String) -> Reply<tools::CachePlan> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        tools::cache_plan(
            &cache_now(&root),
            Path::new(&picked),
            game_dir_of(&root).as_deref(),
        )
    })
    .await
    .map_err(err)?
}

/// Shader Cache Folder: moves the cache into `vicity-cache` in `picked` (`cache-move-progress` says how far) and
/// saves it as the cache folder; its new path. Not while the game runs or starts, or shaders compile.
#[tauri::command]
async fn cache_move(handle: AppHandle, picked: String) -> Reply<String> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    tune_free(&app, &root, true)?;
    if app
        .moving_cache
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.cache.running"));
    }
    let busy = if app.preparing.load(Ordering::SeqCst) {
        Some(tr!("main.cache.starting"))
    } else if app.compiling.load(Ordering::SeqCst) {
        Some(tr!("main.cache.compiling"))
    } else if game::running() {
        Some(tr!("main.close_game"))
    } else {
        None
    };
    if let Some(why) = busy {
        app.moving_cache.store(false, Ordering::SeqCst);
        return Err(why);
    }
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _moving = Preparing(&app.moving_cache);
        let from = cache_now(&root);
        let plan = tools::cache_plan(&from, Path::new(&picked), game_dir_of(&root).as_deref())?;
        if plan.same {
            return Ok(plan.to);
        }
        let to = PathBuf::from(&plan.to);
        let step = |done: u64, total: u64| {
            let _ = h.emit("cache-move-progress", (done, total));
        };
        tools::move_cache(&from, &to, &step)?;
        let _lock = app.io.lock().map_err(err)?;
        settings::save(
            &root.join("vicity.ini"),
            &BTreeMap::from([("CacheDir".to_owned(), plan.to.clone())]),
        )
        .map_err(|e| tr!("main.cache.not_saved", path = plan.to, error = e))?;
        Ok(plan.to)
    })
    .await
    .map_err(err)?
}

/// The installed components and multiplayer version for Tools.
#[tauri::command]
async fn downloads_state(handle: AppHandle) -> Reply<tools::Downloads> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || tools::downloads(&root))
        .await
        .map_err(err)
}

/// Both actions use the same exclusion as Play, tuning, updates and compilation.
#[tauri::command]
async fn get_download(handle: AppHandle, what: String, remove: Option<bool>) -> Reply<String> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    tune_free(&app, &root, true)?;
    if !["xess", "dlss", "anr", "sixm"].contains(&what.as_str()) {
        return Err(format!("unknown download {what}"));
    }
    if app
        .fetching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(tr!("main.download.running"));
    }
    let busy = if let Err(why) = tune_free(&app, &root, false) {
        Some(why)
    } else if app.preparing.load(Ordering::SeqCst) {
        Some(tr!("main.download.starting"))
    } else if app.compiling.load(Ordering::SeqCst) {
        Some(tr!("main.download.compiling"))
    } else if app.updating.load(Ordering::SeqCst) {
        Some(tr!("main.download.updating"))
    } else if game::running() {
        Some(if what == "sixm" {
            tr!("main.download.game_sixm")
        } else {
            tr!("main.download.game")
        })
    } else {
        None
    };
    if let Some(why) = busy {
        app.fetching.store(false, Ordering::SeqCst);
        return Err(why);
    }
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _fetching = Preparing(&app.fetching);
        let report = |event: fetch::Progress| {
            let _ = h.emit("addon-progress", event);
        };
        let mut d = addons::Dirs::new(&root);
        d.report = Some(&report);
        // Multiplayer also touches mods/. Take its lock before checking for
        // another game process and keep it through the complete operation.
        let _mods = if what == "sixm" {
            Some(app.mods_io.lock().map_err(err)?)
        } else {
            None
        };
        if game::running() {
            return Err(tr!("main.download.game"));
        }
        if remove.unwrap_or(false) {
            remove_addon::uninstall(&d, &what)?;
            return Ok(String::new());
        }
        match what.as_str() {
            "dlss" => {
                if addons::get_dlss(&d) {
                    Ok(String::new())
                } else {
                    Err(tr!("main.download.dlss_failed"))
                }
            }
            "xess" => {
                if addons::get_xess(&d) {
                    Ok(tr!("main.download.xess_done"))
                } else {
                    Err(tr!("main.download.xess_failed"))
                }
            }
            "anr" => {
                if addons::get_anr(&d) {
                    Ok(tr!("main.download.anr_done"))
                } else {
                    Err(tr!("main.download.anr_failed"))
                }
            }
            _ => {
                let on = saved(&root).0.get("Multiplayer").eq_ignore_ascii_case("On");
                addons::update_sixm(&d, on).map(|v| tr!("main.download.sixm_done", version = v))
            }
        }
    })
    .await
    .map_err(err)?
}

/// AMD Fluid Motion Frames: opens AMD Software, which alone turns it on.
#[tauri::command]
fn open_amd_software() -> Reply<()> {
    tools::open_amd_software()
}

/// The Controls guide's Open bindings.ini.
#[tauri::command]
fn open_bindings(app: State<'_, App>) -> Reply<()> {
    tools::open_bindings(app.install()?)
}

// ---- PC setup (see `pcsetup`) ----

#[tauri::command]
async fn setup_checks(handle: AppHandle) -> Vec<pcsetup::Check> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let root = app.root.clone().unwrap_or_default();
        let (s, _) = saved(&root);
        let game_dir = if s.get("GameDir").trim().is_empty() {
            game::guess_game_dir(&root)
        } else {
            Some(PathBuf::from(s.get("GameDir").trim()))
        };
        pcsetup::run(&pcsetup::Input {
            hw: &app.hardware,
            root: &root,
            game_dir,
            cache_dir: game::cache_dir(s.get("CacheDir")),
        })
    })
    .await
    .unwrap_or_default()
}

/// Opens a fixed link by its id: a PC setup check's, or a community button's (`pcsetup::link_target`).
#[tauri::command]
fn setup_open(id: String) -> Reply<()> {
    pcsetup::open_link(&id)
}

/// Applies a check's fix (the window has shown what it changes and asked).
#[tauri::command]
async fn setup_fix(handle: AppHandle, id: String) -> Reply<String> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || pcsetup::fix(&id, &root))
        .await
        .map_err(err)?
}

// ---- Tune (see `tune`) ----

/// Where Tune is: running (and how far), the last answer, and a Tune cut short put back at this start.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TuneState {
    running: bool,
    progress: Option<tune::Progress>,
    last: Option<tune::Report>,
    /// Some: a Tune cut short was put back at this start; the list is what could not be.
    recovered: Option<Vec<String>>,
}

#[tauri::command]
fn tune_state(app: State<'_, App>) -> TuneState {
    TuneState {
        running: app.tuning.load(Ordering::SeqCst) && !app.benching.load(Ordering::SeqCst),
        progress: app.tune_progress.lock().ok().and_then(|p| p.clone()),
        last: app.tune_last.lock().ok().and_then(|l| l.clone()),
        recovered: app.tune_recovered.lock().ok().and_then(|mut r| r.take()),
    }
}

/// Tune for `target` fps: runs the game up to six times (`tune::run`), telling the window how far it is
/// (`tune-progress`). Its answer names the settings to take; nothing is saved here.
#[tauri::command]
async fn tune_start(
    handle: AppHandle,
    selections: BTreeMap<String, String>,
    target: u32,
    save: Option<String>,
) -> Reply<tune::Report> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    if app
        .tuning
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(if app.benching.load(Ordering::SeqCst) {
            tr!("main.bench_running")
        } else {
            tr!("main.tune.running")
        });
    }
    // Held for the whole run: Play, the compile, the saves', mods' and Tools' actions wait as they do for Play.
    if app
        .preparing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        app.tuning.store(false, Ordering::SeqCst);
        return Err(tr!("main.tune.starting"));
    }
    let busy = if app.updating.load(Ordering::SeqCst) {
        Some(tr!("main.tune.updating"))
    } else if app.moving_cache.load(Ordering::SeqCst) {
        Some(tr!("main.tune.moving_cache"))
    } else if app.fetching.load(Ordering::SeqCst) {
        Some(tr!("main.tune.fetching"))
    } else if app.compiling.load(Ordering::SeqCst) {
        Some(tr!("main.tune.compiling"))
    } else if app.verifying.load(Ordering::SeqCst) {
        Some(tr!("main.tune.verifying"))
    } else if matches!(
        app.saves_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        Some(tr!("main.tune.saves"))
    } else if app.downloading.load(Ordering::SeqCst) {
        Some(tr!("main.saves_dl.wait"))
    } else if matches!(
        app.mods_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        Some(tr!("main.tune.mods"))
    } else {
        None
    };
    if let Some(why) = busy {
        app.preparing.store(false, Ordering::SeqCst);
        app.tuning.store(false, Ordering::SeqCst);
        return Err(why);
    }
    if let Ok(mut l) = app.tune_last.lock() {
        *l = None;
    }
    // Cleared here, not in the run: a Stop pressed while it still prepares counts.
    app.tune_stop.store(false, Ordering::SeqCst);
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _preparing = Preparing(&app.preparing);
        let _tuning = Preparing(&app.tuning);
        let cx = tune::Ctx {
            selections: Some(&selections),
            root: &root,
            hw: &app.hardware,
            io: &app.io,
            stop: &app.tune_stop,
            game: &app.tune_game,
        };
        let on = |p: &tune::Progress| {
            if let Ok(mut l) = app.tune_progress.lock() {
                *l = Some(p.clone());
            }
            let _ = h.emit("tune-progress", p);
        };
        let r = tune::run(&cx, target, save.as_deref(), &on);
        if let Ok(mut l) = app.tune_progress.lock() {
            *l = None;
        }
        if let (Ok(rep), Ok(mut l)) = (&r, app.tune_last.lock()) {
            *l = Some(rep.clone());
        }
        app.tune_stop.store(false, Ordering::SeqCst);
        r
    })
    .await
    .map_err(err)?
}

/// Stops Tune: the game of the run closes, everything is put back, and the answer has the runs so far.
#[tauri::command]
fn tune_stop(app: State<'_, App>) {
    if app.tuning.load(Ordering::SeqCst) {
        app.tune_stop.store(true, Ordering::SeqCst);
    }
}

/// The last Tune's answer is dismissed.
#[tauri::command]
fn tune_forget(app: State<'_, App>) {
    if let Ok(mut l) = app.tune_last.lock() {
        *l = None;
    }
}

/// `vicity.exe --tune <fps>`: Tune with no window (the classic launcher's `-Tune <fps>`); the report on the
/// output, how far it is on the error output. `--apply` saves the recommended settings (without it nothing is
/// saved); `--save <name>` plays on the save preset `saves\presets\<name>.zip` in place of the player's own. Ctrl+C
/// stops it (in a console build); what it changed is put back either way.
fn tune_cli(app: &App, root: &Path, args: &[String]) -> i32 {
    static STOP: AtomicBool = AtomicBool::new(false);
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn ctrl(_kind: u32) -> windows::core::BOOL {
            STOP.store(true, Ordering::SeqCst);
            windows::core::BOOL(1)
        }
        // SAFETY: a handler that only sets a flag.
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ctrl), true);
        }
    }
    let Some(target) = args
        .iter()
        .position(|a| a == "--tune")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse::<u32>().ok())
    else {
        eprintln!("{}", tr!("main.tune_cli.no_target"));
        return 2;
    };
    let game = Mutex::new(None);
    let cx = tune::Ctx {
        selections: None,
        root,
        hw: &app.hardware,
        io: &app.io,
        stop: &STOP,
        game: &game,
    };
    let last = Mutex::new((usize::MAX, ""));
    let on = |p: &tune::Progress| {
        if let Ok(mut l) = last.lock()
            && *l != (p.step, p.phase)
        {
            *l = (p.step, p.phase);
            // The phase's code in the player's words (English: the code itself).
            let phase = match p.phase {
                "copying" => tr!("main.tune_cli.copying"),
                "preparing" => tr!("main.tune_cli.preparing"),
                "loading" => tr!("main.tune_cli.loading"),
                "measuring" => tr!("main.tune_cli.measuring"),
                "closing" => tr!("main.tune_cli.closing"),
                "restoring" => tr!("main.tune_cli.restoring"),
                "stopping" => tr!("main.tune_cli.stopping"),
                other => other.to_owned(),
            };
            eprintln!(
                "{}",
                tr!(
                    "main.tune_cli.step",
                    step = p.step + 1,
                    steps = p.steps,
                    phase = phase
                )
            );
        }
    };
    let save = args
        .iter()
        .position(|a| a == "--save")
        .map(|i| args.get(i + 1).cloned().unwrap_or_default());
    match tune::run(&cx, target, save.as_deref(), &on) {
        Ok(r) => {
            print!(
                "{}",
                tune::report_shown(
                    r.target,
                    &r.runs,
                    &r.outcome,
                    r.stopped,
                    r.failed.as_deref(),
                    r.save.as_deref()
                )
            );
            for p in &r.restore_problems {
                eprintln!("{}", tr!("main.tune_cli.not_put_back", problem = p));
            }
            if args.iter().any(|a| a == "--apply") && !r.picks.is_empty() && tune::pending(root) {
                // Saved now, it would be undone with the rest once that is put back.
                eprintln!("{}", tr!("main.tune_cli.not_saved"));
            } else if args.iter().any(|a| a == "--apply") && !r.picks.is_empty() {
                let map: BTreeMap<String, String> = r.picks.iter().cloned().collect();
                match app
                    .io
                    .lock()
                    .map_err(err)
                    .and_then(|_l| settings::save(&root.join("vicity.ini"), &map).map_err(err))
                {
                    Ok(_) => println!("{}", tr!("main.tune_cli.saved")),
                    Err(e) => eprintln!("vicity.ini: {e}"),
                }
            }
            println!("{}", tr!("main.tune_cli.report", file = r.file));
            if !r.restore_problems.is_empty() {
                4
            } else if r.outcome.kept.is_some() {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

// ---- the saves catalogue (see `savecat`) ----

/// One save of the catalogue as the window shows it.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct CatalogueSave {
    id: String,
    /// In the player's language (English, or the id, when the manifest has none).
    name: String,
    description: String,
    size: u64,
    /// In `saves\presets` with the catalogue's size and SHA-256.
    downloaded: bool,
    /// The Benchmark's save.
    benchmark: bool,
}

/// The catalogue for the window.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct CatalogueState {
    /// "ready", "missing" (nothing published yet) or "failed" (offline, or an answer that could not be read).
    status: &'static str,
    error: Option<String>,
    saves: Vec<CatalogueSave>,
}

/// A text of the manifest in the player's language: theirs, else English, else any.
fn in_language(m: &BTreeMap<String, String>) -> Option<String> {
    m.get(i18n::code())
        .or_else(|| m.get("en"))
        .or_else(|| m.values().next())
        .cloned()
}

fn catalogue_state(root: &Path, f: &savecat::Fetched) -> CatalogueState {
    match f {
        savecat::Fetched::Ready(c) => CatalogueState {
            status: "ready",
            error: None,
            saves: c
                .saves
                .iter()
                .map(|e| CatalogueSave {
                    id: e.id.clone(),
                    name: in_language(&e.name).unwrap_or_else(|| e.id.clone()),
                    description: in_language(&e.description).unwrap_or_default(),
                    size: e.size,
                    downloaded: savecat::downloaded(root, e),
                    benchmark: c.benchmark.as_deref() == Some(e.id.as_str()),
                })
                .collect(),
        },
        savecat::Fetched::Missing => CatalogueState {
            status: "missing",
            error: None,
            saves: Vec::new(),
        },
        savecat::Fetched::Failed(e) => CatalogueState {
            status: "failed",
            error: Some(e.clone()),
            saves: Vec::new(),
        },
    }
}

/// The catalogue as last read, or read now (`refresh`, or none kept). Only a catalogue that was there is kept: one
/// published while the launcher runs is found at the next look.
fn catalogue(app: &App, refresh: bool) -> savecat::Fetched {
    if !refresh && let Ok(Some(f)) = app.catalogue.lock().map(|c| c.clone()) {
        return f;
    }
    let f = savecat::fetch();
    if let Ok(mut c) = app.catalogue.lock() {
        *c = matches!(f, savecat::Fetched::Ready(_)).then(|| f.clone());
    }
    f
}

/// The saves offered for download, each with whether it is in `saves\presets`.
#[tauri::command]
async fn saves_catalogue(handle: AppHandle, refresh: bool) -> Reply<CatalogueState> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let f = catalogue(&app, refresh);
        Ok(catalogue_state(&root, &f))
    })
    .await
    .map_err(err)?
}

/// How far a save's download is (`saves-progress`).
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SaveProgress {
    id: String,
    done: u64,
    size: u64,
}

/// Downloads the catalogue's save `id` into `saves\presets` (kept only with the manifest's SHA-256), telling the
/// window how far it is (`saves-progress`). One at a time; not while Tune or the Benchmark runs.
#[tauri::command]
async fn saves_download(handle: AppHandle, id: String) -> Reply<CatalogueState> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        // Taken before Tune and the Benchmark are looked at: they take theirs first and then look at this one, so
        // of a download and a start at the same time one waits.
        if app
            .downloading
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(tr!("main.saves_dl.running"));
        }
        let _downloading = Preparing(&app.downloading);
        if app.tuning.load(Ordering::SeqCst) {
            return Err(if app.benching.load(Ordering::SeqCst) {
                tr!("main.bench_running")
            } else {
                tr!("main.tune_running")
            });
        }
        let f = catalogue(&app, false);
        let savecat::Fetched::Ready(c) = &f else {
            return Err(match &f {
                savecat::Fetched::Failed(e) => tr!("main.saves_dl.offline", error = e),
                _ => tr!("main.saves_dl.none"),
            });
        };
        let e = c.get(&id).ok_or_else(|| tr!("main.saves_dl.none"))?;
        let step = |done: u64| {
            let _ = handle.emit(
                "saves-progress",
                SaveProgress {
                    id: e.id.clone(),
                    done,
                    size: e.size,
                },
            );
        };
        if let Err(err) = savecat::download(&root, e, &step) {
            // A zip replaced on the release (another hash) or taken off it: the next try reads the manifest again.
            let _ = catalogue(&app, true);
            return Err(err);
        }
        Ok(catalogue_state(&root, &f))
    })
    .await
    .map_err(err)?
}

/// Takes a downloaded save out of `saves\presets` (not while Tune or the Benchmark runs, which may be using it).
#[tauri::command]
async fn saves_remove(handle: AppHandle, id: String) -> Reply<CatalogueState> {
    let root = handle.state::<App>().install()?.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let app = handle.state::<App>();
        let _lock = app.saves_io.lock();
        if app.downloading.load(Ordering::SeqCst) {
            return Err(tr!("main.saves_dl.running"));
        }
        tune_free(&app, &root, false)?;
        let f = catalogue(&app, false);
        if let savecat::Fetched::Ready(c) = &f
            && let Some(e) = c.get(&id)
        {
            savecat::remove(&root, e)?;
        }
        Ok(catalogue_state(&root, &f))
    })
    .await
    .map_err(err)?
}

// ---- the Benchmark (see `bench`) ----

/// Where the Benchmark is: running (and how far), the last answer, and what it would meet now.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchState {
    running: bool,
    progress: Option<bench::Progress>,
    last: Option<bench::Report>,
    check: Option<bench::Check>,
}

#[tauri::command]
async fn bench_state(handle: AppHandle) -> BenchState {
    let app = handle.state::<App>();
    let running = app.benching.load(Ordering::SeqCst);
    let check = match (running, app.install()) {
        (false, Ok(root)) => {
            let root = root.to_path_buf();
            let h = handle.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let app = h.state::<App>();
                bench::check(&root, &app.hardware, &app.io)
            })
            .await
            .ok()
        }
        _ => None,
    };
    BenchState {
        running,
        progress: app.bench_progress.lock().ok().and_then(|p| p.clone()),
        last: app.bench_last.lock().ok().and_then(|l| l.clone()),
        check,
    }
}

/// The Benchmark: Standard, and Your settings with `yours` (`bench::run`), telling the window how far it is
/// (`bench-progress`). Nothing is changed for good; the report is written to `%LOCALAPPDATA%\vicity\benchmark`.
#[tauri::command]
async fn bench_start(
    handle: AppHandle,
    selections: BTreeMap<String, String>,
    yours: bool,
) -> Reply<bench::Report> {
    let app = handle.state::<App>();
    let root = app.install()?.to_path_buf();
    if app
        .tuning
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(if app.benching.load(Ordering::SeqCst) {
            tr!("main.bench.running")
        } else {
            tr!("main.tune_running")
        });
    }
    app.benching.store(true, Ordering::SeqCst);
    // Held for the whole run: Play, the compile, the saves', mods' and Tools' actions wait as they do for Play.
    if app
        .preparing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        app.benching.store(false, Ordering::SeqCst);
        app.tuning.store(false, Ordering::SeqCst);
        return Err(tr!("main.bench.starting"));
    }
    let busy = if app.updating.load(Ordering::SeqCst) {
        Some(tr!("main.bench.updating"))
    } else if app.moving_cache.load(Ordering::SeqCst) {
        Some(tr!("main.bench.moving_cache"))
    } else if app.fetching.load(Ordering::SeqCst) {
        Some(tr!("main.bench.fetching"))
    } else if app.compiling.load(Ordering::SeqCst) {
        Some(tr!("main.bench.compiling"))
    } else if app.verifying.load(Ordering::SeqCst) {
        Some(tr!("main.bench.verifying"))
    } else if matches!(
        app.saves_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        Some(tr!("main.bench.saves"))
    } else if app.downloading.load(Ordering::SeqCst) {
        Some(tr!("main.saves_dl.wait"))
    } else if matches!(
        app.mods_io.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        Some(tr!("main.bench.mods"))
    } else {
        None
    };
    if let Some(why) = busy {
        app.preparing.store(false, Ordering::SeqCst);
        app.benching.store(false, Ordering::SeqCst);
        app.tuning.store(false, Ordering::SeqCst);
        return Err(why);
    }
    if let Ok(mut l) = app.bench_last.lock() {
        *l = None;
    }
    // Cleared here, not in the run: a Stop pressed while it still prepares counts.
    app.tune_stop.store(false, Ordering::SeqCst);
    let h = handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = h.state::<App>();
        let _preparing = Preparing(&app.preparing);
        let _tuning = Preparing(&app.tuning);
        let _benching = Preparing(&app.benching);
        let cx = tune::Ctx {
            selections: Some(&selections),
            root: &root,
            hw: &app.hardware,
            io: &app.io,
            stop: &app.tune_stop,
            game: &app.tune_game,
        };
        let on = |p: &bench::Progress| {
            if let Ok(mut l) = app.bench_progress.lock() {
                *l = Some(p.clone());
            }
            let _ = h.emit("bench-progress", p);
        };
        let r = bench::run(&cx, yours, &on);
        if let Ok(mut l) = app.bench_progress.lock() {
            *l = None;
        }
        if let (Ok(rep), Ok(mut l)) = (&r, app.bench_last.lock()) {
            *l = Some(rep.clone());
        }
        app.tune_stop.store(false, Ordering::SeqCst);
        r
    })
    .await
    .map_err(err)?
}

/// Stops the Benchmark: the game closes, everything is put back, and the answer has the passes so far.
#[tauri::command]
fn bench_stop(app: State<'_, App>) {
    if app.benching.load(Ordering::SeqCst) {
        app.tune_stop.store(true, Ordering::SeqCst);
    }
}

/// The last Benchmark's answer is dismissed.
#[tauri::command]
fn bench_forget(app: State<'_, App>) {
    if let Ok(mut l) = app.bench_last.lock() {
        *l = None;
    }
}

/// The Benchmark's save in `saves\presets`: there already, or downloaded from the catalogue with `download`. Not
/// there and not downloaded: what to do, on the error output.
fn bench_save(root: &Path, download: bool) -> Result<(), String> {
    let Some(id) = bench::scenario().ok().and_then(|s| s.save) else {
        return Ok(());
    };
    if bench::preset_zip(root, &id).is_file() {
        return Ok(());
    }
    if !download {
        return Err(tr!("main.bench_cli.no_save", name = id));
    }
    match savecat::fetch() {
        savecat::Fetched::Ready(c) => {
            let e = c
                .get(&id)
                .ok_or_else(|| tr!("main.bench_cli.not_offered", name = id))?;
            eprintln!(
                "{}",
                tr!(
                    "main.bench_cli.downloading",
                    name = id,
                    mb = format!("{:.1}", e.size as f64 / 1_048_576.0)
                )
            );
            savecat::download(root, e, &|_| {})
        }
        savecat::Fetched::Missing => Err(tr!("main.bench_cli.not_offered", name = id)),
        savecat::Fetched::Failed(e) => Err(tr!("main.saves_dl.offline", error = e)),
    }
}

/// `vicity.exe --benchmark [--yours] [--download-save]`: the Benchmark with no window (what the window's button
/// runs); the report's text on the output, how far it is on the error output. Without its save it says how to get
/// it and ends with 3; `--download-save` downloads it first. Ctrl+C stops it in a console build; the release's
/// launcher has no console: closing the game's window (or ending the launcher) stops it, and what it changed is
/// put back either way (at the latest when the launcher next starts).
fn bench_cli(app: &App, root: &Path, args: &[String]) -> i32 {
    if let Err(e) = bench_save(root, args.iter().any(|a| a == "--download-save")) {
        eprintln!("{e}");
        return 3;
    }
    static STOP: AtomicBool = AtomicBool::new(false);
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn ctrl(_kind: u32) -> windows::core::BOOL {
            STOP.store(true, Ordering::SeqCst);
            windows::core::BOOL(1)
        }
        // SAFETY: a handler that only sets a flag.
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ctrl), true);
        }
    }
    let game = Mutex::new(None);
    let cx = tune::Ctx {
        selections: None,
        root,
        hw: &app.hardware,
        io: &app.io,
        stop: &STOP,
        game: &game,
    };
    let last = Mutex::new((usize::MAX, 0u32, ""));
    let on = |p: &bench::Progress| {
        if let Ok(mut l) = last.lock()
            && *l != (p.index, p.attempt, p.phase)
        {
            *l = (p.index, p.attempt, p.phase);
            let pass = match p.pass {
                bench::Pass::Standard => tr!("main.bench_cli.standard"),
                bench::Pass::Yours => tr!("main.bench_cli.yours"),
            };
            eprintln!(
                "{}",
                tr!(
                    "main.bench_cli.step",
                    pass = pass,
                    run = p.attempt,
                    phase = p.phase
                )
            );
        }
    };
    let yours = args.iter().any(|a| a == "--yours");
    match bench::run(&cx, yours, &on) {
        Ok(r) => {
            print!("{}", r.text);
            for p in &r.restore_problems {
                eprintln!("{}", tr!("main.tune_cli.not_put_back", problem = p));
            }
            match &r.not_written {
                Some(e) => eprintln!("{e}"),
                None => println!("{}", tr!("main.bench_cli.report", dir = r.dir)),
            }
            if !r.restore_problems.is_empty() {
                4
            } else if r.passes.iter().all(|p| p.comparable) && !r.stopped && r.not_written.is_none()
            {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// The classic launcher's Compare, Back up, Add and List (`savesafe`) as a command line. The title is always the
/// one it names (`--title`, the one selected in its window), never the saved one; Back up and Add also take the
/// title's folder the player was shown (`--dest`). One JSON line on the output; exit code 0, 1 when refused
/// (`{"error": ...}`), 2 for wrong arguments (any other `--saves-...` included) or no install. Nothing else runs,
/// and nothing is recovered or finished (`savesafe::gate` only refuses).
fn saves_cli(root: Option<&Path>) -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let ops = [
        "--saves-compare",
        "--saves-backup",
        "--saves-add",
        "--saves-list",
    ];
    let op = args.iter().find(|a| a.starts_with("--saves-"))?.clone();
    let val = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let say = |v: serde_json::Value| println!("{v}");
    let refuse = |code: i32, e: String| {
        say(serde_json::json!({ "error": e }));
        Some(code)
    };
    if !ops.contains(&op.as_str()) {
        return refuse(2, tr!("savesafe.cli_unknown", op = op));
    }
    let Some(root) = root else {
        return refuse(2, tr!("main.no_install"));
    };
    if let Ok(entries) = settings::load(&root.join("vicity.ini"))
        && let Some((_, lang)) = entries.iter().find(|(k, _)| k == "Language")
    {
        i18n::set_language(lang);
    }
    let Some(title) = val("--title") else {
        return refuse(2, tr!("savesafe.cli_title"));
    };
    // Compare, Back up and Add hold the save-change lock to the end (the gate is asked under it); the list reads only.
    let _saves = if op != "--saves-list" {
        let lock = match savesafe::SaveLock::take() {
            Ok(l) => l,
            Err(e) => return refuse(1, e),
        };
        let changes = op != "--saves-compare";
        if let Err(e) = savesafe::gate(root, changes && game::running()) {
            return refuse(1, e);
        }
        Some(lock)
    } else {
        None
    };
    let need = |name: &str| val(name).ok_or_else(|| tr!("savesafe.cli_missing", name = name));
    let out: Result<serde_json::Value, String> = (|| match op.as_str() {
        "--saves-compare" => savesafe::compare(root, &title, &need("--kind")?, &need("--from")?)
            .map(|p| serde_json::json!(p)),
        "--saves-backup" => {
            savesafe::backup(root, &title, &need("--dest")?).map(|b| serde_json::json!(b))
        }
        "--saves-list" => savesafe::list(root, &title).map(|l| serde_json::json!(l)),
        _ => {
            let slots: Vec<String> = need("--slots")?
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            savesafe::add(
                root,
                &title,
                &need("--dest")?,
                &need("--kind")?,
                &need("--from")?,
                &slots,
                &need("--token")?,
                &need("--backup")?,
                &game::running,
            )
            .map(|r| serde_json::json!(r))
        }
    })();
    match out {
        Ok(v) => {
            say(v);
            Some(0)
        }
        Err(e) => refuse(1, e),
    }
}

fn main() {
    // Before anything reads a variable: the old names of the launcher's own (`JAXE_REPORT_URL`) too.
    switches::apply();
    let app = App {
        root: game::find_root(),
        hardware: hardware::detect(),
        io: Mutex::new(()),
        preparing: AtomicBool::new(false),
        game: Mutex::new(None),
        compiling: AtomicBool::new(false),
        compile: Mutex::new(None),
        stop: AtomicBool::new(false),
        saves_io: Mutex::new(()),
        updating: AtomicBool::new(false),
        release: Mutex::new(None),
        mods_io: Mutex::new(()),
        mod_stage: Mutex::new(None),
        verify_io: Mutex::new(()),
        verifying: AtomicBool::new(false),
        verify_stop: AtomicBool::new(false),
        moving_cache: AtomicBool::new(false),
        fetching: AtomicBool::new(false),
        tuning: AtomicBool::new(false),
        tune_stop: AtomicBool::new(false),
        tune_game: Mutex::new(None),
        tune_progress: Mutex::new(None),
        tune_last: Mutex::new(None),
        tune_recovered: Mutex::new(None),
        benching: AtomicBool::new(false),
        bench_progress: Mutex::new(None),
        bench_last: Mutex::new(None),
        catalogue: Mutex::new(None),
        downloading: AtomicBool::new(false),
    };
    // `vicity.exe --info`: what the launcher sees (install, settings, PC, Auto), as JSON, for bug reports.
    if std::env::args().any(|a| a == "--info") {
        let boot = boot_of(&app);
        println!(
            "{}",
            serde_json::to_string_pretty(&boot).unwrap_or_default()
        );
        return;
    }
    // `vicity.exe --plan`: what Play would hand the engine with the saved settings (environment, command line,
    // the game's settings), as JSON. Nothing is written or started.
    if std::env::args().any(|a| a == "--plan") {
        let Some(root) = app.root.as_deref() else {
            eprintln!("{}", tr!("main.no_install"));
            return;
        };
        let plan = start::plan_for(root, &app.hardware);
        println!(
            "{}",
            serde_json::to_string_pretty(&plan).unwrap_or_default()
        );
        return;
    }
    // The classic launcher's save commands (`saves_cli`): before anything else below changes a file.
    if let Some(code) = saves_cli(app.root.as_deref()) {
        std::process::exit(code);
    }
    // An install from before the rename to ViCity: its settings, old programs and desktop shortcut under the new
    // names (`names::migrate_install`), before anything reads them.
    if let Some(root) = app.root.as_deref()
        && names::is_install(root)
    {
        let m = names::migrate_install(root);
        if m != names::Migrated::default() {
            eprintln!("renamed: {m:?}");
        }
    }
    // The language the settings name, for what the launcher says from here on (the window tells it again; `--info` and
    // `--plan` above stay English, for bug reports).
    if let Ok(root) = app.install()
        && let Ok(entries) = settings::load(&root.join("vicity.ini"))
        && let Some((_, lang)) = entries.iter().find(|(k, _)| k == "Language")
    {
        i18n::set_language(lang);
    }
    // An update cut short is undone; what one left behind goes. A Tune cut short (the launcher closed or crashed
    // mid-run) is put back.
    if let Ok(root) = app.install() {
        // Not while another window's Tune holds its copy (that copy has bin\ as it was).
        if !tune::running_elsewhere(root) {
            update::tidy(root);
        }
        if let Some(p) = tune::recover(root)
            && let Ok(mut r) = app.tune_recovered.lock()
        {
            *r = Some(p);
        }
    }
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--tune") {
        let root = match app.install() {
            Ok(r) => r.to_path_buf(),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        };
        if let Ok(Some(p)) = app.tune_recovered.lock().map(|r| r.clone())
            && !p.is_empty()
        {
            eprintln!("{}", tr!("tune.not_all_put_back", problems = p.join("\n")));
            std::process::exit(4);
        }
        std::process::exit(tune_cli(&app, &root, &args));
    }
    if args.iter().any(|a| a == "--benchmark") {
        let root = match app.install() {
            Ok(r) => r.to_path_buf(),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        };
        if let Ok(Some(p)) = app.tune_recovered.lock().map(|r| r.clone())
            && !p.is_empty()
        {
            eprintln!("{}", tr!("tune.not_all_put_back", problems = p.join("\n")));
            std::process::exit(4);
        }
        std::process::exit(bench_cli(&app, &root, &args));
    }
    // `vicity.exe --play`: starts the game with the saved settings and no window (for a shortcut), as the classic
    // launcher's -NoGui. Its warnings go to the error output.
    if std::env::args().any(|a| a == "--play") {
        let root = match app.install() {
            Ok(r) => r.to_path_buf(),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        };
        if game::running() {
            eprintln!("{}", tr!("main.play_cli.running"));
            std::process::exit(1);
        }
        if tune::running_elsewhere(&root) || tune::pending(&root) {
            eprintln!("{}", tr!("main.play_cli.tune"));
            std::process::exit(1);
        }
        // Missing or differing game files: only once the player has acknowledged exactly them in the window.
        if let Some(r) = quick_check(&app, &root)
            && r.needs_ack()
        {
            let text = tr!("main.play_cli.files", warning = verify::warning(&r));
            eprintln!("{text}");
            game::message(&tr!("main.play_cli.files_title"), &text);
            std::process::exit(3);
        }
        let choices = BTreeMap::new();
        let inp = start::Input {
            root: &root,
            hw: &app.hardware,
            detail_choices: &choices,
            io: &app.io,
            selections: None,
        };
        let Some(play_lock) = update::Lock::for_play(&root) else {
            eprintln!("{}", tr!("main.update.other_window"));
            std::process::exit(1);
        };
        let trial = update::Trial::begin(&root, &play_lock);
        match start::start(&inp, &|m| eprintln!("{m}")) {
            Ok((started, child)) => {
                drop(play_lock);
                for w in &started.warnings {
                    eprintln!("{}", tr!("main.play_cli.warning", warning = w));
                }
                println!("{}", started.summary);
                if let Some(trial) = trial {
                    trial.watch(&child, false);
                }
                return;
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(app)
        .setup(|app| {
            // A small screen at a high display scale: the window inside its work area, Play above the taskbar.
            if let Some(w) = app.get_webview_window("main") {
                winfit::apply(&w);
                #[cfg(not(test))]
                let _ = addons::DIALOG_PARENT.set(w);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            boot,
            save_settings,
            last_addons,
            set_language,
            check_game_dir,
            play,
            status,
            cache_info,
            compile_shaders,
            stop_compile,
            crash_check,
            send_report,
            save_logs,
            list_saves,
            backup_saves,
            restore_backup,
            delete_backup,
            import_saves,
            export_saves,
            saves_compare,
            saves_safe_list,
            saves_safe_backup,
            saves_add,
            open_folder,
            update_check,
            update_kept,
            update_page,
            update_install,
            update_go_back,
            setup_checks,
            setup_open,
            setup_fix,
            mods_list,
            recovery_pending,
            pending_files,
            resolve_files,
            clean_backups,
            mods_versions,
            mods_set,
            mods_remove,
            mods_inspect,
            mods_add,
            mods_forget,
            verify_quick,
            verify_full,
            verify_stop,
            verify_ack,
            list_presets,
            load_preset,
            other_install,
            import_other,
            reset_game_settings,
            reset_all_settings,
            export_settings,
            read_settings_file,
            slots_list,
            slot_save,
            slot_load,
            launch_info,
            switch_values,
            cache_move_plan,
            cache_move,
            downloads_state,
            get_download,
            open_amd_software,
            open_bindings,
            tune_state,
            tune_start,
            tune_stop,
            tune_forget,
            bench_state,
            bench_start,
            bench_stop,
            bench_forget,
            saves_catalogue,
            saves_download,
            saves_remove
        ])
        .build(tauri::generate_context!())
        .expect("the launcher window could not start") // i18n-ignore: a panic's message, no window to show it
        .run(|h, e| {
            // Closing while Tune or the Benchmark runs: it is stopped first (its game closes, everything is put back), then the
            // launcher closes.
            if let tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::CloseRequested { api, .. },
                ..
            } = &e
            {
                let app = h.state::<App>();
                if app.tuning.load(Ordering::SeqCst) {
                    api.prevent_close();
                    app.tune_stop.store(true, Ordering::SeqCst);
                    let h = h.clone();
                    std::thread::spawn(move || {
                        let app = h.state::<App>();
                        // The run's game gets up to 10 s to close; putting back takes seconds.
                        let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
                        while app.tuning.load(Ordering::SeqCst) && std::time::Instant::now() < until
                        {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        h.exit(0);
                    });
                }
            }
            // A compile left running with no window would hold vicity-engine.exe (the next launcher would see the game).
            if let tauri::RunEvent::Exit = e {
                let app = h.state::<App>();
                shaders::stop(&app.compile, &app.stop);
            }
        });
}
