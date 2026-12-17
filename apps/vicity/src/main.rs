//! `vicity`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod advisor;
mod agility;
mod audio_lock;
mod census;
mod copyback;
mod heap_events;
mod hooks;
mod inspect;
mod mips;
mod mods;
mod weather;
#[cfg(windows)]
mod nvprofile;
mod pieces;
mod record_guard;
mod run;
mod shader;
mod subrender;
mod tint_lookup;
mod translate;
mod ziplogs;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

/// The process's allocator (feature `mimalloc`, off by default; `cargo build
/// -p vicity --release --features mimalloc` turns it on): mimalloc v3,
/// whose per-thread heaps keep the translation and pipeline workers and the
/// title's recording threads from queueing on the system heap's lock. Only
/// what goes through Rust's global allocator comes from it (ours, and the
/// blocks the runtime makes for the title with `std::alloc`, which it also
/// releases); the title's own CRT `malloc`, `XMemVirtualAlloc`, D3D12, the
/// driver and the C++ in our tree (D3D12MA) keep the system's heaps and
/// `VirtualAlloc`, and no block is released by an allocator other than its
/// own (the co-op live DLL is handed this allocator in its host table). It
/// reserves its regions (1 GiB first, larger ones later) where the OS puts
/// them, as the system's heap does with its segments, and the first is taken
/// before the low bank (logging allocates first): with the executable's
/// high-entropy ASLR that was above 4 GiB, and the low bank kept 4031 MiB
/// with either allocator (`vicity-engine inspect`, six runs each).
/// Without the feature: the system's heap. With it the process held about
/// 250 MB more working set and 970 MB more commit for no frame rate gained
/// (`city`, RX 9070 XT / 9800X3D), so it is not the default.
/// Ported from larp (`apps/larp/src/main.rs`, GPL-3.0-or-later),
/// re-implemented here.
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics")))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// In diagnostics builds every block of ours is counted on its way to the
/// allocator (`vicity_gpu` `copystat`'s memory lines). Only this binary's own
/// `diagnostics` feature selects it: a build that turns on only
/// `vicity-gpu/diagnostics` keeps the plain allocator and those counters at
/// zero.
#[cfg(all(feature = "mimalloc", feature = "diagnostics"))]
#[global_allocator]
static HEAP: vicity_gpu::Counting<mimalloc::MiMalloc> = vicity_gpu::Counting(mimalloc::MiMalloc);

#[cfg(all(not(feature = "mimalloc"), feature = "diagnostics"))]
#[global_allocator]
static HEAP: vicity_gpu::Counting<std::alloc::System> = vicity_gpu::Counting(std::alloc::System);

#[derive(Parser)]
#[command(
    name = "vicity-engine",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    /// Display language (e.g. en, de, fr, pl, tr, zh-CN, zh-TW, auto).
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`VICITY_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`VICITY_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// The title's budget for streamed memory (texture levels and
        /// geometry) in MB, in place of the one it sets for the console it
        /// sees: for a card with less memory than that console. Lower
        /// only; the title drops levels to fit.
        #[arg(long, value_name = "MB")]
        stream_budget: Option<u64>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB")]
        card_budget: Option<u64>,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show the paths the environment gives (`VICITY_GAME_DIR`,
    /// `VICITY_CACHE_DIR`, `VICITY_DATA_DIR`) and check them.
    Config,
    /// Bundle the latest logs and settings into a `.zip` with the Windows
    /// username stripped out for safe bug reports.
    ZipLogs,
    /// Write a minidump of a running ViCity (its threads' stacks and modules)
    /// to `out`: started by ViCity itself on a crash or a stall, so the dump is
    /// written from outside the process it suspends.
    #[command(hide = true)]
    WriteDump {
        pid: u32,
        /// The thread of the exception (0: none).
        thread: u32,
        /// Where the exception's pointers lie in that process, hex (0: none).
        exception: String,
        out: PathBuf,
    },
    /// Compile every shader pipeline earlier runs met, without the game (the launcher's Compile Shaders), on every
    /// core; they are kept on disk for the game's next start.
    Precompile,
    /// Inspect or set NVIDIA's shader heap (driver setting `0x001ABC0F`) to
    /// 1024 or 2048 MiB to prevent `0x887A0005` Device Lost crashes.
    #[cfg(windows)]
    NvProfile {
        /// Set the shader heap to 1024 or 2048 MiB (requires Administrator).
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        /// Remove the "ViCity (shader heap)" profile (requires Administrator).
        #[arg(long)]
        remove: bool,
        /// Extra executable names to include alongside `vicity-engine.exe`.
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn main() -> Result<()> {
    // Before anything reads a switch: JAXE_<NAME> (the name before the rename to ViCity) as
    // VICITY_<NAME> where that is not set.
    vicity_core::switches::apply();
    vicity_core::logging::init();
    // Before any library or thread of ours takes the low 4 GiB: the title's
    // 32-bit memory needs nearly all of it (`vicity_hle::reserve_low_bank`).
    vicity_hle::reserve_low_bank();
    vicity_tracy::thread_name("vicity-main");
    vicity_tracy::wait_for_profiler();
    let cli = Cli::parse();
    vicity_core::i18n::initialize(cli.lang.as_deref());
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `VICITY_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = view_limit_from_env(std::env::var("VICITY_VIEW_LIMIT").ok().as_deref()) {
                vicity_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
        } => {
            // For the overlay's profile row (`vicity_gpu::overlay::perf`).
            // SAFETY: at the start, before any other thread reads the environment.
            unsafe { std::env::set_var("VICITY_CONSOLE_SHOWN", match console { Console::SeriesX => "SERIES X", Console::SeriesS => "SERIES S" }) };
            if execute {
                advisor::check();
                mods::load_mfg();
                mods::load_mods();
            }
            let result = run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                stream_budget,
                card_budget,
                &title_args,
            );
            vicity_gpu::overlay::finish_sampling();
            vicity_gpu::finish_phone_tail();
            result
        }
        Command::Config => show_config(),
        Command::ZipLogs => ziplogs::run(),
        Command::WriteDump { pid, thread, exception, out } => {
            vicity_loader::minidump::write_from_args(pid, thread, &exception, &out).map_err(anyhow::Error::msg)
        }
        Command::Precompile => {
            let cfg = vicity_core::Config::load()?;
            vicity_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
            vicity_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
            let n = vicity_hle::modules::d3d12x::precompile().map_err(anyhow::Error::msg)?;
            if n == 0 {
                println!("nothing to compile yet: the list of the game's pipelines is made while playing. Play once, then Compile Shaders makes them all ahead.");
                std::process::exit(3);
            }
            println!("done: {n} pipelines ready");
            Ok(())
        }
        #[cfg(windows)]
        Command::NvProfile { mb, remove, exes } => {
            let own = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let names = nvprofile::exe_names(own.as_deref(), &exes);
            if remove {
                nvprofile::remove()
            } else if let Some(mb) = mb {
                nvprofile::install(mb, &names)
            } else {
                nvprofile::status(&names)
            }
        }
    }
}

fn show_config() -> Result<()> {
    let cfg = vicity_core::Config::load()?;
    let game = match &cfg.game_dir {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    let tag = vicity_core::i18n::language();
    let lang_name = vicity_core::i18n::language_name(tag).unwrap_or(tag);
    println!("language    : {tag} ({lang_name})");
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = vicity_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the game directory (`VICITY_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let game = vicity_core::Config::load()?.game_dir;
    anyhow::ensure!(game.is_some(), "no paths given and VICITY_GAME_DIR is not set");
    Ok(game.into_iter().collect())
}

/// Parses the diagnostic null-slot override. Trim shell-added whitespace, as other VICITY switches do.
fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}
