//! Offline translation for static comparisons: every console container file in a folder
//! translated as on an RDNA 4 host on Windows (an AMD card that is not RDNA 2, waves of up to
//! 64 lanes, native 16-bit operations, a view heap of a million slots whose title slots end at
//! 606782), its DXIL container written to another folder. `VICITY_SHADER_OPT` and the other
//! translator switches are read as the engine reads them, so two runs with two values give the
//! two translations of each program for an offline compiler (AMD's RGA) to compare.
//!
//!     cargo run --release -p vicity-shader --example translate_dir -- <containers> <out> [<list>]
//!
//! Containers are `<name>.dxbc` (written `<name>.dxil`) or, as `VICITY_SHADER_SAVE` saves them,
//! `<hash>.<stage>.cdxil` (written `<hash>.<stage>.dxil`, the engine's own name for the
//! translation, so a folder of them is what `vicity-replay --base` and `--swap` take). With
//! `VICITY_TRANSLATE_QUAD=1` a pixel program's quad mask variant is written too,
//! `<hash>.pixel.quad.dxil` (`emit::translate_quad_masked`, the variant the engine makes for a
//! pipeline's quad mask). `<list>`, a file of names one a line (`<hash>.<stage>`, or
//! `<hash>.pixel.quad` for the variant alone), translates only those. Each line printed gives
//! `iface=`, a digest of the binding interface the host builds the root signature from (user
//! data, samplers, root views, view kinds): two translations of a program with the same digest
//! bind the same.

use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (input, output, list) = match &args[..] {
        [_, input, output] => (input, output, None),
        [_, input, output, list] => (input, output, Some(list)),
        _ => {
            eprintln!("usage: translate_dir <folder of containers> <folder for the DXIL> [<list of names>]");
            std::process::exit(2);
        }
    };
    let (input, output) = (Path::new(input), Path::new(output));
    vicity_shader::emit::set_host_amd(true);
    vicity_shader::emit::set_host_rdna2(false);
    vicity_shader::emit::set_host_wine(false);
    vicity_shader::emit::set_host_max_wave(64);
    vicity_shader::emit::set_host_native_16bit(true);
    vicity_shader::emit::set_view_heap_limit(999_999);
    vicity_shader::emit::set_view_title_limit(606_782);
    std::fs::create_dir_all(output).expect("the output folder");
    let quad = std::env::var_os("VICITY_TRANSLATE_QUAD").is_some_and(|v| v == "1");
    let wanted: Option<BTreeSet<String>> = list.map(|l| {
        std::fs::read_to_string(l)
            .expect("the list")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect()
    });
    // (container, name written, quad mask variant)
    let mut jobs: Vec<(PathBuf, String, bool)> = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(input)
        .expect("the input folder")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "dxbc" || x == "cdxil"))
        .collect();
    paths.sort();
    for path in paths {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let pixel = name.ends_with(".pixel");
        let quad_name = format!("{name}.quad");
        let take = |n: &str| wanted.as_ref().is_none_or(|w| w.contains(n));
        if take(&name) {
            jobs.push((path.clone(), name.clone(), false));
        }
        if pixel && (quad && wanted.is_none() || wanted.as_ref().is_some_and(|w| w.contains(&quad_name))) {
            jobs.push((path, quad_name, true));
        }
    }
    println!("VICITY_SHADER_OPT {} jobs {}", vicity_shader::emit::shader_opt(), jobs.len());
    let next = AtomicUsize::new(0);
    let lines = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((path, name, quad)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let bytes = std::fs::read(path).expect("a container");
                    let start = std::time::Instant::now();
                    let made = if *quad {
                        vicity_shader::emit::translate_quad_masked(&bytes)
                    } else {
                        vicity_shader::emit::translate(&bytes)
                    };
                    let line = match made {
                        Ok(shader) => {
                            std::fs::write(output.join(format!("{name}.dxil")), &shader.dxil).expect("the DXIL");
                            format!(
                                "{name} {:?} {} bytes {} ms iface={:016x}",
                                shader.stage,
                                shader.dxil.len(),
                                start.elapsed().as_millis(),
                                interface(&shader)
                            )
                        }
                        Err(e) => format!("{name} failed: {e}"),
                    };
                    lines.lock().unwrap_or_else(|e| e.into_inner()).push(line);
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap_or_else(|e| e.into_inner());
    lines.sort();
    for l in lines {
        println!("{l}");
    }
}

/// A digest of what the host binds a translation by (`std`'s hasher, whose keys are fixed).
fn interface(s: &vicity_shader::emit::HostShader) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        s.stage,
        s.user_data,
        s.samplers,
        s.static_samplers,
        s.root_cbvs,
        s.root_srvs,
        s.root_uavs,
        s.root_indexed_views,
        s.slot_views,
        s.constant_reads,
        s.half_views
    )
    .hash(&mut h);
    h.finish()
}
