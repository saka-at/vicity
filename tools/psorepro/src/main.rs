//! `psorepro`: makes one pipeline of the lists of earlier runs alone, in this process, as the game makes
//! it (`vicity_gpu::pipeline::probe`), without the rules that leave pipelines out. A crash of the
//! driver's compiler on it ends this process, not a game; run one pipeline per process.
//!
//! The lists (`created-pipelines.bin` and `created-shaders.bin`) are read from `--dir`, a folder of the
//! caller's: the pipeline's blob is written under it (`blobs\`), so it is never the game's cache. Remove
//! `blobs\` before a run that is to compile again. The switches that change the translation are the
//! game's (`VICITY_SHADER_OPT`, the AMD forms and so on): set them as the run under test had them.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use vicity_gpu::pipeline::probe;

#[derive(Parser, Debug)]
#[command(name = "psorepro", version)]
struct Args {
    /// The folder with copies of `created-pipelines.bin` and `created-shaders.bin`.
    #[arg(long)]
    dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Lists the keys of the pipelines that have the shader of this hash (16 hex digits).
    Keys { hash: String },
    /// Makes the pipeline of this key (32 hex digits).
    Make {
        key: String,
        /// Its quad mask variant (the pixel stage as `translate_quad_masked` makes it).
        #[arg(long)]
        quad: bool,
        /// Writes each stage's translated DXIL into this folder first.
        #[arg(long)]
        save: Option<PathBuf>,
        /// `<hash>=<file>`: the stage of that shader runs this DXIL container instead of its translation.
        #[arg(long, value_name = "HASH=FILE")]
        replace: Vec<String>,
        /// Only translate (and save): no pipeline is made.
        #[arg(long)]
        translate_only: bool,
    },
}

/// The version of the Agility SDK runtime in `D3D12\` beside the program, the game's (`apps/vicity`'s
/// `agility.rs`).
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: u32 = 620;

/// A pointer to a constant string, as the export is declared in C (`const char*`).
#[repr(transparent)]
pub struct SdkPath(*const u8);
// SAFETY: it points to a constant.
unsafe impl Sync for SdkPath {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr().cast());

fn main() -> ExitCode {
    // The switches by their names from before the rename to ViCity (`JAXE_<NAME>`) too.
    vicity_core::switches::apply();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    match run(Args::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("psorepro: {e:#}");
            ExitCode::from(4)
        }
    }
}

fn run(args: Args) -> Result<ExitCode> {
    if !args.dir.join("created-pipelines.bin").is_file() || !args.dir.join("created-shaders.bin").is_file() {
        bail!("{} has no created-pipelines.bin and created-shaders.bin", args.dir.display());
    }
    vicity_gpu::pipeline::use_pipeline_cache(args.dir.clone());
    vicity_gpu::shader_replace::open().map_err(anyhow::Error::msg)?;
    tracing::info!(
        shader_opt = std::env::var("VICITY_SHADER_OPT").unwrap_or_default(),
        "psorepro: the translation's switches as given"
    );
    match args.command {
        Command::Keys { hash } => {
            for (key, shaders) in probe::keys_with(&hash) {
                println!("{key} {}", shaders.join(" + "));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Make { key, quad, save, replace, translate_only } => {
            let mut replaced = Vec::new();
            for r in &replace {
                let (hash, file) = r.split_once('=').context("--replace takes HASH=FILE")?;
                let bytes = std::fs::read(file).with_context(|| format!("reading {file}"))?;
                replaced.push((hash.to_owned(), bytes));
            }
            if let Some(dir) = &save {
                std::fs::create_dir_all(dir)?;
            }
            let p = probe::find(&key).map_err(anyhow::Error::msg)?;
            println!("pipeline {key}{}: {}", if quad { " (quad mask variant)" } else { "" }, p.shaders().join(" + "));
            println!("state {}", p.state());
            if translate_only {
                probe::translate_stages(&p, quad, save.as_deref()).map_err(anyhow::Error::msg)?;
                println!("translated");
                return Ok(ExitCode::SUCCESS);
            }
            match probe::make(&p, quad, &replaced, save.as_deref()).map_err(anyhow::Error::msg)? {
                probe::Outcome::Made => {
                    println!("made");
                    Ok(ExitCode::SUCCESS)
                }
                probe::Outcome::NotMade => {
                    println!("not made");
                    Ok(ExitCode::from(1))
                }
            }
        }
    }
}
