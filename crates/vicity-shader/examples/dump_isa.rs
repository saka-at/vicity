//! Offline listing of a console container for study: its GFX10 program in SP3 syntax (one
//! instruction a line, byte offset first), and the LLVM bitcode of its DXIL part, if the
//! container keeps it, written beside the listing as `<name>.bc` for `llvm-dis`/`dxc -dumpbin`.
//!
//!     cargo run --release -p vicity-shader --example dump_isa -- <container> <out folder>

use std::path::Path;

use vicity_shader::{Container, DxilProgram, FourCC, gfx10, native_programs};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, input, output] = &args[..] else {
        eprintln!("usage: dump_isa <container> <out folder>");
        std::process::exit(2);
    };
    let (input, output) = (Path::new(input), Path::new(output));
    std::fs::create_dir_all(output).expect("the output folder");
    let name = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let bytes = std::fs::read(input).expect("a container");
    let c = Container::parse(&bytes).expect("a DXBC container");
    let part = c.part(FourCC::DXIL).expect("a DXIL part");
    if let Ok(p) = DxilProgram::parse(part.data) {
        std::fs::write(output.join(format!("{name}.bc")), p.bitcode).expect("the bitcode");
        println!("bitcode {} bytes, kind {:?}, sm {:?}", p.bitcode.len(), p.kind, p.shader_model);
    }
    let mut text = String::new();
    for (k, n) in native_programs(part.data).expect("native programs").iter().enumerate() {
        text += &format!(
            "; program {k} {:?} wave64 {} vgprs {} code {} B\n; layout {:?}\n; used {:?}\n",
            n.stage,
            n.wave64,
            n.vgprs,
            n.code.len(),
            n.layout,
            n.used
        );
        match gfx10::decode(&n.code) {
            Ok(list) => {
                for i in &list {
                    let t = match i.name() {
                        Some(_) => i.text(n.wave64),
                        None => format!("<{:?} {:#x}>", i.encoding, i.opcode),
                    };
                    text += &format!("{:06x}: {t}\n", i.offset);
                }
                println!("program {k} {:?}: {} instructions", n.stage, list.len());
            }
            Err(e) => println!("program {k}: decode failed: {e}"),
        }
    }
    std::fs::write(output.join(format!("{name}.isa")), text).expect("the listing");
}
