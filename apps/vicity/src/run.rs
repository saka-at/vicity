use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use vicity_hle::{HleResolver, HostPolicy};
    use vicity_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    vicity_hle::modules::lifecycle::wait_for_previous();
    let cfg = vicity_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = vicity_loader::prepare(&original)?;
    let original_hash = prepared.original_hash;
    let hash = original_hash.to_hex();
    let build = vicity_game::identify(&hash);
    match build {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let images = cfg.cache_subdir("images")?;
    vicity_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // Our replacement shaders, before the title starts.
    vicity_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    vicity_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    // Co-op (VICITY_COOP, launcher Multiplayer): its settings read before the title runs; off, nothing of it runs.
    vicity_coop_shell::start();
    let image = vicity_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`vicity_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = vicity_loader::watchdog_heartbeat(image.base(), &prepared.original_hash) {
        vicity_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    drop(original);
    vicity_hle::runtime::set_main_image(image.base());
    vicity_hle::runtime::set_image_size(image.base(), image.info().size_of_image as usize);
    vicity_hle::runtime::set_image_path(image.base(), exe);
    load_ultrawide_mod();
    vicity_gpu_close_hook();
    vicity_hle::settings::reset_test_thread();
    // Game speed above 30 frames a second: the title's timers step at least 1/rate of its own frame-rate setting
    // (30), so every faster frame still moved game time 33 ms (2x speed at 60). The read of that rate returns 1000
    // ("no limit"): each step is the real time since the last frame (at most 1/15 s, the title's own cap), so game
    // time follows the clock at any frame rate. `VICITY_SIM_STEP=title` leaves the title's.
    #[cfg(windows)]
    if std::env::var("VICITY_SIM_STEP").as_deref() != Ok("title") {
        use vicity_loader::frame_rate::{Kind, SITES, apply};
        let size = image.info().size_of_image as usize;
        let sim: Vec<_> = SITES.into_iter().filter(|s| s.kind == Kind::SimRate).collect();
        // SAFETY: the image stays mapped and nothing of it has run yet.
        let done = unsafe { apply(image.base(), size, 1000, &sim) };
        println!("game speed     the timers' step follows real time at any frame rate ({:?})", done);
        timers(image.base(), size);
    }
    // With host ray tracing off, the title's ray-tracing work that finds nothing left out
    // (`VICITY_RT_PRUNE=1` with `VICITY_RT=off`; experimental).
    #[cfg(windows)]
    if vicity_loader::rt_prune::asked() {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped and nothing of it has run yet.
        let done = unsafe { vicity_loader::rt_prune::apply(image.base(), size, &original_hash, &vicity_loader::rt_prune::SITES) };
        let changed = done.iter().filter(|d| **d == vicity_loader::frame_rate::Patched::Done).count();
        println!("rt prune       {changed} of {} sites of ray-tracing work that finds nothing left out", vicity_loader::rt_prune::SITES.len());
    }
    // A size check (under 2 MB) the title asserts with int3 on bigger output sizes (crashed boot at
    // 1440p on Series X for one tester): the int3 becomes a nop, the title goes on.
    match unsafe {
        vicity_loader::callhook::patch_bytes(image.base() + 0x247_af25, &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0xcc], &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0x90])
    } {
        Ok(()) => println!("size check     its int3 is a nop"),
        Err(e) => tracing::debug!("size check not patched: {e}"),
    }
    vicity_hle::modules::kernel::set_title_args(exe, title_args);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = vicity_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    vicity_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    vicity_hle::modules::files::mount_at('T', &temp);
    vicity_hle::runtime::set_title(vicity_hle::runtime::Title { storage, ..title });
    vicity_hle::console::set(match console {
        Console::SeriesX => vicity_hle::console::Console::SeriesX,
        Console::SeriesS => vicity_hle::console::Console::SeriesS,
    });
    println!("console        {}", vicity_hle::console::current().name());
    vicity_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = vicity_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        vicity_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    // Native PlayStation button prompts (Cross / Circle / Square / Triangle / L1-R2 / Touchpad)
    // and PC Keyboard key-cap prompts:
    //   VICITY_PROMPTS=auto (default): PlayStation prompts if a DualSense/DS4 pad is connected
    //   VICITY_PROMPTS=playstation|ps|dualsense: force PlayStation prompts
    //   VICITY_PROMPTS=keys|keycaps|keyboard|kb: force PC keyboard key-cap prompts
    //   VICITY_PROMPTS=xbox: keep stock Xbox prompts
    {
        let prompts_env = std::env::var("VICITY_PROMPTS").ok();
        let env_lc = prompts_env.as_deref().map(|s| s.trim().to_ascii_lowercase());
        let style = match env_lc.as_deref() {
            Some("xbox") => None,
            Some("playstation" | "ps" | "dualsense") => Some(vicity_game::prompts::Style::PlayStation),
            Some("keys" | "keycaps" | "keyboard" | "kb") => Some(vicity_game::prompts::Style::KeyCaps),
            _ if vicity_hle::modules::gameinput::playstation_pad_present() => {
                Some(vicity_game::prompts::Style::PlayStation)
            }
            _ => None,
        };
        // Key caps name the keys `bindings.ini` binds (first choice of each control) as the
        // player's layout prints them, not the stand-in pad's fixed keys.
        if style == Some(vicity_game::prompts::Style::KeyCaps) {
            vicity_game::prompts::use_bound_keys(vicity_hle::modules::gameinput::prompt_keys());
            // The driver seat's keys, where several act otherwise: icons are swapped to them live while driving
            // (`vicity_hle::iconswap`).
            vicity_game::prompts::use_driving_keys(vicity_hle::modules::gameinput::prompt_keys_driving());
            vicity_game::prompts::use_printed_letters(vicity_hle::modules::gameinput::printed_letters());
        }
        if let Some(style) = style {
            let label = match style {
                vicity_game::prompts::Style::PlayStation => "PlayStation symbols",
                vicity_game::prompts::Style::KeyCaps => "Keyboard key caps",
            };
            if let Some(b) = build {
                match unsafe { vicity_game::prompts::hook::install(&image, b.key_prompts, style) } {
                    Ok(()) => {
                        println!("prompts        {label}: hook placed");
                        // Key caps: the driver seat's keys shown live by swapping icon numbers.
                        if style == vicity_game::prompts::Style::KeyCaps {
                            // SAFETY: the mapped, bound image; no title thread runs yet.
                            unsafe { vicity_hle::iconswap::install(image.base()) };
                        }
                    }
                    Err(refused) => println!("prompts        {label}: {refused}"),
                }
            }
        }
        vicity_hle::modules::gameinput::install_dualsense_triggers();
    }
    // Which processors title threads run on, before anything starts one.
    vicity_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    vicity_hle::settings::load(vicity_hle::runtime::title().settings_file());
    if let Some(res) = vicity_hle::settings::requested_resolution() {
        if crate::hooks::use_native_scene(
            res,
            matches!(console, Console::SeriesS),
            vicity_hle::dlss::wanted(),
            vicity_hle::settings::native_scale_requested(),
            std::env::var("VICITY_NATIVE_1080").ok().as_deref(),
        ) {
            crate::hooks::native_scene(&hash, image.base(), res)?;
        }
        crate::hooks::ui_pool_for_resolution(
            &hash,
            image.base(),
            matches!(console, Console::SeriesS),
            res,
        );
    }
    vicity_loader::report_crashes();
    vicity_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    vicity_hle::modules::kernel::report_host_aborts();
    vicity_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    vicity_hle::modules::d3d12x::stacks_at_stall(vicity_loader::dump_stacks);
    // And at a long time without a present, if VICITY_HITCH_STACKS asks (a diagnostic, off by default), or sampled
    // over the gap with VICITY_HITCH_SAMPLE_MS.
    vicity_hle::modules::d3d12x::stacks_at_hitch(
        vicity_loader::dump_stacks_at_once,
        vicity_hle::modules::d3d12x::HitchSampler {
            begin: vicity_loader::hitch_samples_begin,
            take: vicity_loader::hitch_samples_take,
            end: vicity_loader::hitch_samples_end,
        },
    );
    // Minidumps of a crash and of a stall (thread stacks and modules, no heap) in logs\dumps, kept on this PC
    // (VICITY_DUMPS=0 turns them off).
    if let Ok(exe) = std::env::current_exe() {
        vicity_loader::write_dumps_to(dumps_folder(&exe, &temp), exe);
        vicity_hle::modules::d3d12x::dump_at_stall(vicity_loader::hang_dump);
    }
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    crate::hooks::constant_uploads(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    // The title's record sets kept from passing their 16-bit capacity (VICITY_RECORD_GUARD=0 turns it off).
    crate::record_guard::install(&hash, image.base());
    // The title's audio mix without an output stream gives its lock back (VICITY_AUDIO_LOCK_FIX=0 turns it off).
    crate::audio_lock::install(&hash, image.base());
    // The tint lookup returns on a missing key: the house-repairs freeze (VICITY_TINT_LOOP_FIX=0 turns it off).
    crate::tint_lookup::install(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image)?;
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::field_of_view(&hash, image.base());
    crate::hooks::screen_effects(&hash, image.base());
    crate::hooks::camera_turn_limit(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    // Weather and season cycle fixes (VICITY_WEATHER_FIX=0 turns them off).
    crate::weather::install(&hash, image.base());
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    vicity_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Native 1:1 mouse camera aiming, map drag/zoom, and pause/shop menu cursor
    // hooks (active when `VICITY_MNK != 0` and `VICITY_NATIVE_MOUSE != 0`).
    // SAFETY: `image` is mapped and no title thread runs yet.
    unsafe { vicity_hle::mousehook::install(image.base()) };
    // Waking the title's job workers at its main thread's joins (`VICITY_JOIN_WAKE`, off by default).
    // SAFETY: as above.
    unsafe { vicity_hle::joinwake::install(&hash, image.base()) };
    // Co-op: its natives found in the title's code and its one hook, after every patch of ours (a native entry of
    // ours it meets is refused cleanly by its prologue check). Off, it returns at once.
    vicity_coop_shell::title_mapped(image.base(), &hash);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls, vicity_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `vicity_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &vicity_loader::LoadedImage, hash: &str) -> Result<()> {
    use vicity_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `VICITY_UPSCALER=off`: the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`vicity_gpu::dlss`, `vicity_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
fn dlss(hash: &str, image: &vicity_loader::LoadedImage) -> Result<()> {
    use vicity_hle::dlss;
    if !dlss::wanted() {
        return Ok(());
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
    };
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let Some(mode) = vicity_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode) else {
        not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let said = |upscaler: u32, name: &str, prepared: Result<String, String>| match prepared {
        Ok(line) => {
            println!("dlss           {name}: {line}");
            true
        }
        Err(why) => {
            println!("dlss           {name} not there: {why}");
            dlss::missing(upscaler, &why);
            false
        }
    };
    let mut ready = said(dlss::DLSS, "DLSS", dlss::prepare());
    ready |= said(dlss::FSR, "FSR", vicity_hle::fsr::prepare());
    // XeSS's library (about 100 MB mapped) only when it is asked for, or when neither of the others is there (as
    // before, the hooks are then placed for it); asked later in the settings menu, it is loaded then
    // (`dlss::ask_upscaler`).
    let xess_asked = dlss::looking_at_upscalers();
    if xess_asked || !ready {
        ready |= said(dlss::XESS, "XeSS", vicity_hle::xess::prepare());
    } else {
        println!("dlss           XeSS: not loaded, not asked for");
    }
    if !ready {
        not_used("neither DLSS nor FSR is there");
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (VICITY_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`vicity_hle::ffx::prepare`).
        for line in vicity_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    vicity_loader::dump_stacks_on_schedule();
    vicity_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &vicity_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !vicity_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: vicity_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: vicity_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, vicity_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, vicity_loader::BindReport),
    ) -> Result<Option<usize>> {
        use vicity_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = vicity_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = vicity_hle::HleResolver::new(self.host.clone());
                let old = vicity_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = vicity_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// `VICITY_ULTRAWIDE_DLL`: the community ultrawide mod (wider output sizes, field of view and HUD for them), loaded
/// here and not as a `dxgi.dll` beside the exe: its patcher takes the first large program image it finds and gives
/// up when it is not the title's; as a `dxgi.dll` it starts before the title is mapped and finds the AMD driver's
/// DLL instead. Loaded now, with the title mapped and none of its code run, it finds it; the wait gives its patcher
/// thread time to finish. The size comes from its own options file (`uw-options.ini`, the launcher writes it).
fn load_ultrawide_mod() {
    let Some(path) = std::env::var_os("VICITY_ULTRAWIDE_DLL").filter(|p| !p.is_empty()) else {
        return;
    };
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
        }
        let wide: Vec<u16> = std::path::Path::new(&path).as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path; the module stays loaded for the run.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            tracing::warn!(path = %std::path::Path::new(&path).display(), error = %std::io::Error::last_os_error(), "ultrawide mod did not load");
            return;
        }
        tracing::info!(path = %std::path::Path::new(&path).display(), "ultrawide mod loaded");
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
}

/// Closing ViCity's own presenting window (Alt+F4, its close button, a close message) ends the title cleanly.
fn vicity_gpu_close_hook() {
    vicity_hle::set_on_close(vicity_hle::modules::lifecycle::closed_by_user);
    vicity_hle::set_cursor_wanted(vicity_hle::modules::lifecycle::cursor_wanted);
}

/// Debugging aid: `VICITY_TIMER_LOG=1` logs the title's timers once a
/// second (`vicity_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(windows)]
fn timers(base: usize, size: usize) {
    use vicity_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("VICITY_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "vicity: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                0,
                timers.join(" | ")
            );
        }
    });
}

/// Where minidumps go: `logs\dumps` beside the folder of `exe` (the
/// launchers' layout, `bin\vicity-engine.exe` and `logs`), else `dumps` beside the
/// title's `temp` folder. Never a folder a log bundle reads.
fn dumps_folder(exe: &Path, temp: &Path) -> std::path::PathBuf {
    match exe.parent().and_then(Path::parent).map(|root| root.join("logs")) {
        Some(logs) if logs.is_dir() => logs.join("dumps"),
        _ => temp.with_file_name("dumps"),
    }
}
