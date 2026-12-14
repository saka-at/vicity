//! Offline translation for static comparisons: every console container file in a folder
//! translated as on an RDNA 4 host on Windows (an AMD card that is not RDNA 2, waves of up to
//! 64 lanes, native 16-bit operations, a view heap of a million slots whose title slots end at
//! 606782), its DXIL container written to another folder. `VICITY_SHADER_OPT` and the other
//! translator switches are read as the engine reads them, so two runs with two values give the
//! two translations of each program for an offline compiler (AMD's RGA) to compare.
//!
//!     cargo run --release -p vicity-shader --example translate_dir -- <containers> <out>

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, input, output] = &args[..] else {
        eprintln!("usage: translate_dir <folder of containers> <folder for the DXIL>");
        std::process::exit(2);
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
    let mut paths: Vec<_> = std::fs::read_dir(input)
        .expect("the input folder")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "dxbc"))
        .collect();
    paths.sort();
    println!("VICITY_SHADER_OPT {}", vicity_shader::emit::shader_opt());
    for path in paths {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = std::fs::read(&path).expect("a container");
        let start = std::time::Instant::now();
        match vicity_shader::emit::translate(&bytes) {
            Ok(shader) => {
                std::fs::write(output.join(format!("{name}.dxil")), &shader.dxil).expect("the DXIL");
                println!("{name} {:?} {} bytes {} ms", shader.stage, shader.dxil.len(), start.elapsed().as_millis());
            }
            Err(e) => println!("{name} failed: {e}"),
        }
    }
}
