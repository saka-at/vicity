//! Static call sites of a vtable slot in a PE32+ image: every `call qword ptr [reg+disp]` (no RIP
//! base) in an executable section whose displacement is one of those asked for, with the
//! instructions before it (a linear sweep; what comes before a site may belong to another path).
//! Read-only on the image.
//!
//!     cargo run --release -p vicity-loader --example vcall_sites -- <image> <before> <disp hex>...

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use std::collections::VecDeque;
use std::fmt::Write as _;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: vcall_sites <image> <instructions before> <displacement hex>...");
        std::process::exit(2);
    }
    let image = std::fs::read(&args[1]).expect("the image");
    let before: usize = args[2].parse().expect("a count");
    let wanted: Vec<u64> = args[3..]
        .iter()
        .map(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).expect("hex"))
        .collect();
    let u16_at = |o: usize| u16::from_le_bytes(image[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(image[o..o + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3c);
    assert_eq!(&image[pe..pe + 4], b"PE\0\0", "a PE image");
    let sections = u16_at(pe + 6);
    let optional = pe + 24;
    let base = u64::from_le_bytes(image[optional + 24..optional + 32].try_into().unwrap());
    let table = optional + u16_at(pe + 20);
    let mut counts = vec![0usize; wanted.len()];
    for s in 0..sections {
        let h = table + 40 * s;
        let name = String::from_utf8_lossy(&image[h..h + 8]).trim_end_matches('\0').to_owned();
        let (vsize, rva, raw_size, raw) = (u32_at(h + 8), u32_at(h + 12), u32_at(h + 16), u32_at(h + 20));
        let flags = u32_at(h + 36);
        if flags & 0x2000_0000 == 0 {
            continue;
        }
        let len = vsize.min(raw_size);
        let code = &image[raw..raw + len];
        eprintln!("section {name} rva {rva:#x} {len} bytes");
        let mut d = Decoder::with_ip(64, code, base + rva as u64, DecoderOptions::NONE);
        let mut recent: VecDeque<Instruction> = VecDeque::with_capacity(before + 1);
        let mut i = Instruction::default();
        while d.can_decode() {
            d.decode_out(&mut i);
            if i.mnemonic() == Mnemonic::Call
                && i.op0_kind() == OpKind::Memory
                && i.memory_base() != Register::RIP
                && i.memory_base() != Register::None
                && let Some(k) = wanted.iter().position(|&w| w == i.memory_displacement64())
            {
                counts[k] += 1;
                let mut text = String::new();
                let _ = writeln!(text, "== site {:#x} (rva {:#x}) slot {:#x}", i.ip(), i.ip() - base, wanted[k]);
                for p in recent.iter() {
                    let _ = writeln!(text, "  {:#x}: {}", p.ip(), show(p));
                }
                let _ = writeln!(text, "> {:#x}: {}", i.ip(), show(&i));
                print!("{text}");
            }
            if recent.len() == before {
                recent.pop_front();
            }
            recent.push_back(i);
        }
    }
    for (w, n) in wanted.iter().zip(counts) {
        eprintln!("slot {w:#x}: {n} call sites");
    }
}

/// An instruction as mnemonic and operands (no formatter in the workspace's iced features).
fn show(i: &Instruction) -> String {
    let mut ops = Vec::new();
    for n in 0..i.op_count() {
        let o = match i.op_kind(n) {
            OpKind::Register => format!("{:?}", i.op_register(n)).to_lowercase(),
            OpKind::Memory => {
                let mut m = String::new();
                if i.memory_base() != Register::None {
                    m += &format!("{:?}", i.memory_base()).to_lowercase();
                }
                if i.memory_index() != Register::None {
                    m += &format!("+{:?}*{}", i.memory_index(), i.memory_index_scale()).to_lowercase();
                }
                let disp = i.memory_displacement64();
                if i.memory_base() == Register::RIP {
                    m = format!("rip -> {disp:#x}");
                } else if disp != 0 {
                    let signed = disp as i64;
                    m += &if signed < 0 { format!("-{:#x}", -signed) } else { format!("+{disp:#x}") };
                }
                format!("{:?} [{m}]", i.memory_size()).to_lowercase()
            }
            OpKind::NearBranch64 | OpKind::NearBranch32 | OpKind::NearBranch16 => format!("{:#x}", i.near_branch_target()),
            OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64 => format!("{:#x}", i.immediate(n)),
            k => format!("{k:?}"),
        };
        ops.push(o);
    }
    format!("{:?} {}", i.mnemonic(), ops.join(", ")).to_lowercase()
}
