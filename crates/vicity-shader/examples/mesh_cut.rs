//! Mesh programs and the translator's cut of their declared maxima (`emit/lower.rs`
//! `mesh_prologue`: outputs past D3D12's 32 KiB come down to the lane count). Reads console
//! containers from files: the engine's `created-shaders.bin` (`VICPSHD1` records), SGD5 shader
//! files (deflate records), or any file holding raw DXBC containers. Each mesh program is
//! translated as `translate_dir` does (an RDNA 4 host on Windows) and its translated maxima are
//! read back from the output's `PSV0`. One line per mesh program goes to
//! `<out>/mesh-programs.tsv` (and stdout), and the console listing of every program whose maxima
//! pass its lanes, or that the translator cut, to `<out>/<hash>.ms.txt`.
//!
//!     cargo run --release -p vicity-shader --example mesh_cut -- <out folder> <file>...

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use vicity_shader::native::StageIo;
use vicity_shader::{Container, FourCC, HwStage, native_programs};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: mesh_cut <out folder> <file>...");
        std::process::exit(2);
    }
    let out = Path::new(&args[1]);
    std::fs::create_dir_all(out).expect("the output folder");
    vicity_shader::emit::set_host_amd(true);
    vicity_shader::emit::set_host_rdna2(false);
    vicity_shader::emit::set_host_wine(false);
    vicity_shader::emit::set_host_max_wave(64);
    vicity_shader::emit::set_host_native_16bit(true);
    vicity_shader::emit::set_view_heap_limit(999_999);
    vicity_shader::emit::set_view_title_limit(606_782);
    // hash -> (container, where it was found)
    let mut found: BTreeMap<String, (Vec<u8>, String)> = BTreeMap::new();
    for path in &args[2..] {
        let data = std::fs::read(path).expect("an input file");
        let mut n = 0usize;
        let mut add = |bytes: Vec<u8>| {
            n += 1;
            let h = blake3::hash(&bytes).to_hex()[..16].to_owned();
            found.entry(h).or_insert((bytes, path.clone()));
        };
        if data.starts_with(b"VICPSHD1") {
            let mut pos = 8;
            while pos + 4 <= data.len() {
                let len = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                if len == 0 || pos + 4 + len > data.len() {
                    break;
                }
                add(data[pos + 4..pos + 4 + len].to_vec());
                pos += 4 + len;
            }
        } else {
            for c in sgd5_containers(&data) {
                add(c);
            }
            let mut at = 0;
            while let Some(k) = find(&data[at..], b"DXBC") {
                let o = at + k;
                if let Ok(c) = Container::parse(&data[o..]) {
                    add(data[o..o + c.size].to_vec());
                }
                at = o + 4;
            }
        }
        eprintln!("{path}: {n} containers");
    }
    eprintln!("distinct containers: {}", found.len());
    // The mesh programs, then their translations on every core (the translator's host settings are
    // process-wide atomics).
    let mut work = Vec::new();
    for (h, (bytes, from)) in &found {
        let Ok(c) = Container::parse(bytes) else { continue };
        let Some(dxil) = c.part(FourCC::DXIL) else { continue };
        let Ok(programs) = native_programs(dxil.data) else { continue };
        if programs.iter().any(|p| p.stage == HwStage::Ms) {
            work.push((h.clone(), bytes.clone(), from.clone()));
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(scope, || {
                    loop {
                        let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((h, bytes, from)) = work.get(k) else { break };
                        let row = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| examine(out, h, bytes, from)))
                            .unwrap_or_else(|_| Row { line: format!("{h}\tthe translation panicked"), over: false, cut: false, past: false });
                        rows.lock().unwrap().push((h.clone(), row));
                    }
                })
                .expect("a worker");
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut table = String::new();
    let _ = writeln!(
        table,
        "hash\tthreads\tpsv_threads\tmax_v\tmax_p\twave64\tlds\tvertex_scalars\tprimitive_scalars\tbytes_at_maxima\tover_32k\ttranslated\tout_v\tout_p\tcut\tpast_lanes\tfrom"
    );
    let (mut over, mut cut, mut past) = (0, 0, 0);
    for (_, r) in &rows {
        let _ = writeln!(table, "{}", r.line);
        over += usize::from(r.over);
        cut += usize::from(r.cut);
        past += usize::from(r.past);
    }
    std::fs::write(out.join("mesh-programs.tsv"), &table).expect("the table");
    eprintln!(
        "mesh programs: {}; outputs past 32 KiB at the declared maxima: {over}; maxima past the lanes: {past}; maxima cut by the translator: {cut}",
        rows.len()
    );
}

struct Row {
    line: String,
    over: bool,
    cut: bool,
    past: bool,
}

/// One mesh program: its console limits, its translation's maxima and output size, and its listing
/// when its maxima pass its lanes or the translation cut them.
fn examine(out: &Path, h: &str, bytes: &[u8], from: &str) -> Row {
    let c = Container::parse(bytes).expect("parsed before");
    let dxil = c.part(FourCC::DXIL).expect("found before");
    let programs = native_programs(dxil.data).expect("read before");
    let p = programs.iter().find(|p| p.stage == HwStage::Ms).expect("found before");
    let StageIo::Ms(ms) = &p.io else { panic!("a mesh program without mesh I/O") };
    let psv_threads = c
        .part(FourCC::PSV0)
        .map(|p| p.data)
        .filter(|d| u32_at(d, 0).is_some_and(|n| n >= 48))
        .and_then(|d| u32_at(d, 4 + 36));
    let past = ms.max_vertices > ms.threads || ms.max_primitives > ms.threads;
    // (result, translated maxima, vertex and primitive output scalars of the translation)
    let (result, maxima, scalars) = match vicity_shader::emit::translate(bytes) {
        Ok(s) => match Container::parse(&s.dxil) {
            Ok(o) => {
                let maxima = o
                    .part(FourCC::PSV0)
                    .and_then(|p| Some((u16_at(p.data, 4 + 12)?, u16_at(p.data, 4 + 14)?)));
                let count = |f: FourCC| o.part(f).map(|p| signature_scalars(p.data));
                let scalars = count(FourCC::OSG1).zip(count(FourCC::PSG1).or(Some(0)));
                ("ok".to_owned(), maxima, scalars)
            }
            Err(e) => (format!("output unreadable: {e}"), None, None),
        },
        Err(e) => (format!("failed: {e}"), None, None),
    };
    // `container::mesh_output_bytes` at the console's declared maxima.
    let align = |n: u32| u64::from(n).next_multiple_of(32);
    let bytes_at = scalars.map(|(v, p)| 4 * (v * align(ms.max_vertices) + p * align(ms.max_primitives)));
    let over = bytes_at.is_some_and(|b| b > 32 * 1024);
    let cut = maxima.is_some_and(|(v, p)| v != ms.max_vertices || p != ms.max_primitives);
    let opt = |x: Option<u64>| x.map_or("-".to_owned(), |x| x.to_string());
    let line = format!(
        "{h}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{over}\t{result}\t{}\t{}\t{cut}\t{past}\t{from}",
        ms.threads,
        opt(psv_threads.map(u64::from)),
        ms.max_vertices,
        ms.max_primitives,
        p.wave64,
        ms.lds_bytes,
        opt(scalars.map(|s| s.0)),
        opt(scalars.map(|s| s.1)),
        opt(bytes_at),
        opt(maxima.map(|m| u64::from(m.0))),
        opt(maxima.map(|m| u64::from(m.1))),
    );
    if past || cut {
        let mut text = format!("{line}\n");
        for o in &ms.outputs {
            let _ = writeln!(text, "  output {o:?}");
        }
        match vicity_shader::gfx10::decode(&p.patched_code()) {
            Ok(insts) => {
                for i in insts {
                    let _ = writeln!(text, "{:6x}: {}", i.offset, i.text(p.wave64));
                }
            }
            Err(e) => {
                let _ = writeln!(text, "decode failed: {e}");
            }
        }
        std::fs::write(out.join(format!("{h}.ms.txt")), text).expect("the listing");
    }
    Row { line, over, cut, past }
}

/// The scalars of a signature part (`OSG1`, `PSG1`: u32 count, u32 8, then 32-byte elements with
/// the component mask at byte 24): one per mask bit.
fn signature_scalars(d: &[u8]) -> u64 {
    let n = u32_at(d, 0).unwrap_or(0) as usize;
    (0..n)
        .filter_map(|i| d.get(8 + 32 * i + 24))
        .map(|m| u64::from(m.count_ones()))
        .sum()
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn u16_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?)))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Every SGD5 record's container (`vicity-game::sgd5`: u32 n, u32 0x000DDCE7, u32 n, u32
/// unpacked size, raw deflate of n - 12 bytes), found by its marker.
fn sgd5_containers(file: &[u8]) -> Vec<Vec<u8>> {
    let marker = 0x000D_DCE7_u32.to_le_bytes();
    let mut out = Vec::new();
    if find(file, b"SGD5").is_none() {
        return out;
    }
    let mut at = 0;
    while let Some(k) = find(&file[at..], &marker) {
        let m = at + k;
        at = m + 4;
        let Some(n) = m.checked_sub(4).and_then(|o| u32_at(file, o)) else { continue };
        let (n, Some(again), Some(size)) = (n as usize, u32_at(file, m + 4), u32_at(file, m + 8)) else {
            continue;
        };
        if again as usize != n || n < 12 || size as usize > 64 << 20 {
            continue;
        }
        let Some(packed) = file.get(m + 12..m + n) else { continue };
        if let Some(c) = inflate(packed, size as usize) {
            out.push(c);
        }
    }
    out
}

fn inflate(packed: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut state = zlib_rs::Inflate::new(false, 15);
    let mut out = vec![0u8; size];
    let status = state.decompress(packed, &mut out, zlib_rs::InflateFlush::Finish).ok()?;
    (status == zlib_rs::Status::StreamEnd && state.total_out() as usize == size).then_some(out)
}
