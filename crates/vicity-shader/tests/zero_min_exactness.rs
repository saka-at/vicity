//! Hardware check, on the host's own card, that three exact forms of
//! `VICITY_SHADER_OPT` give the very bits of the forms they replace: the
//! legacy multiply's zero test as one minimum of the two magnitudes (16384,
//! `OPT_LEGACY_ZERO_MIN`), the wrap guard of a raw view as an unsigned maximum
//! (8192, `OPT_WRAP_MAX`), and a minimum its operand can never exceed left out
//! (262144, `OPT_CLAMP_BOUNDS`).
//!
//! Each form is a small compute program whose DXIL has the instructions the
//! translator emits for it, checked in its disassembly: for the legacy
//! multiply `fmul`, two `fcmp oeq` with zero, their `or` and a `select`
//! (`lower.rs`'s `legacy_mul` without the bit) against two FAbs
//! (`dx.op.unary.f32` 6), one FMin (`dx.op.binary.f32` 36), one `fcmp oeq`
//! and a `select` (with it). The translator gives its programs no f32
//! denormal mode (no `fp32-denorm-mode` attribute: the driver's choice,
//! "any"); the legacy forms run in that mode and in the two a program can
//! name, `preserve` and `ftz`. The old and the new form of each run over the
//! same pairs, every pair of a list of special values and 16,777,216 random
//! pairs, and their results are compared bit for bit.
//!
//! The device is made through the Agility SDK runtime the game uses
//! (`apps/vicity/src/agility.rs`): this program exports `D3D12SDKVersion`
//! and `D3D12SDKPath`, and `D3D12\D3D12Core.dll` beside it is copied from
//! `VICITY_AGILITY_DIR` (the game's `bin\D3D12`) when that is set.
//! Run by hand, on the card under test:
//!
//!     set DXC=<dxc.exe with dxil.dll beside it>
//!     set VICITY_AGILITY_DIR=<folder with D3D12Core.dll 1.620.2>
//!     cargo test -p vicity-shader --features host --test zero_min_exactness -- --ignored --nocapture
//!
//! `VICITY_EXACT_ADAPTER` picks the adapter whose name contains it (else the
//! hardware adapter with the most memory of its own); `VICITY_EXACT_OUT`
//! names a folder for each program's DXIL, its disassembly and the driver's
//! cached blob of its pipeline.

// The linker says that it writes an import library for the two exports.
#![allow(linker_messages)]

use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// The version of the Agility SDK runtime in `D3D12\` beside the program,
/// the game's (`apps/vicity/src/agility.rs`).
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

/// The linker's directives to export the two, in this test's own object: a
/// build script's `rustc-link-arg-tests` would reach the library's unit tests
/// too, which have no such symbols (`apps/vicity` and `tools/psorepro` give
/// them to their programs with `rustc-link-arg-bins`).
#[used]
#[unsafe(link_section = ".drectve")]
static EXPORTS: [u8; 56] = *b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA ";

/// The programs: `FORM` picks what each thread writes for its pair. Floats
/// are loaded and stored as floats, with no bitcasts for DXC to fold into
/// the select; every thread has a pair (no compare of the index).
const SOURCE: &str = r#"
ByteAddressBuffer input : register(t0);
RWByteAddressBuffer output : register(u0);
cbuffer Range : register(b0) { uint base; };

[RootSignature("SRV(t0), UAV(u0), RootConstants(num32BitConstants=1, b0)")]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = base + id.x;
#if FORM <= 4
    float2 ab = input.Load<float2>(i * 8);
    float a = ab.x;
    float b = ab.y;
#if FORM == 0
    output.Store<float>(i * 4, select(or(a == 0.0f, b == 0.0f), 0.0f, a * b));
#elif FORM == 1
    output.Store<float>(i * 4, select(min(abs(a), abs(b)) == 0.0f, 0.0f, a * b));
#elif FORM == 2
    output.Store<float>(i * 4, a * b);
#elif FORM == 3
    output.Store(i * 4, (uint)(a == 0.0f));
#else
    output.Store<float>(i * 4, min(abs(a), abs(b)));
#endif
#else
    uint2 ab = input.Load2(i * 8);
#if FORM == 5
    uint s = ab.x + ab.y;
    output.Store(i * 4, select(s < ab.y, ab.x, s));
#elif FORM == 6
    output.Store(i * 4, max(ab.x, ab.x + ab.y));
#elif FORM == 7
    output.Store(i * 4, min(((ab.x + 480u) >> 5) << 2, 0x7fffffc0u));
#else
    output.Store(i * 4, ((ab.x + 480u) >> 5) << 2);
#endif
#endif
}
"#;

/// The legacy multiply as the translator emits it without bit 16384.
const LEGACY_TWO_TESTS: u32 = 0;
/// The same with bit 16384.
const LEGACY_MIN: u32 = 1;
/// The plain product, to see how the mode treats denormal results.
const PRODUCT: u32 = 2;
/// `a == 0`, to see how the mode treats denormal sources in a compare.
const A_IS_ZERO: u32 = 3;
/// FMin of the magnitudes alone, to see what it gives for NaNs.
const MIN_OF_MAGNITUDES: u32 = 4;
/// The wrap guard without bit 8192 (sum, compare, select).
const WRAP_SELECT: u32 = 5;
/// The same with it (unsigned maximum).
const WRAP_MAX: u32 = 6;
/// A table offset clamped to 2 GiB, as without bit 262144.
const CLAMPED: u32 = 7;
/// The same offset with the clamp left out, as with it.
const UNCLAMPED: u32 = 8;

/// Pairs of random values, after the pairs of special values.
const RANDOM_PAIRS: usize = 1 << 24;
/// Threads in a group, and groups in one dispatch.
const GROUP: usize = 64;
const MOST_GROUPS: usize = 65_535;

/// One compiled program: its name, its DXIL and its disassembly.
struct Program {
    name: String,
    dxil: Vec<u8>,
    text: String,
}

fn dxc() -> PathBuf {
    std::env::var_os("DXC").map_or_else(|| PathBuf::from("dxc"), PathBuf::from)
}

/// `SOURCE` with `form` and the f32 denormal mode `denorm` (none: as the
/// translator, which names none), compiled by DXC for shader model 6.6 as the
/// translator's programs declare, and strictly to IEEE (`-Gis`): the
/// translator gives its float instructions no fast-math flags.
fn compile(dir: &Path, form: u32, denorm: Option<&str>) -> Program {
    let name = format!("form{form}-{}", denorm.unwrap_or("default"));
    let src = dir.join("exact.hlsl");
    std::fs::write(&src, SOURCE).unwrap();
    let (bin, ll) = (dir.join(format!("{name}.dxil")), dir.join(format!("{name}.ll")));
    let mut c = std::process::Command::new(dxc());
    c.args(["-T", "cs_6_6", "-E", "main", "-HV", "2021", "-Gis", "-D"]).arg(format!("FORM={form}"));
    if let Some(mode) = denorm {
        c.args(["-denorm", mode]);
    }
    let out = c.arg("-Fo").arg(&bin).arg("-Fc").arg(&ll).arg(&src).output().expect("DXC runs (set DXC)");
    assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
    Program { name, dxil: std::fs::read(&bin).unwrap(), text: std::fs::read_to_string(&ll).unwrap() }
}

/// Lines of the entry function's body that contain every one of `what`.
fn count(p: &Program, what: &[&str]) -> usize {
    let body = p.text.split("define void @main()").nth(1).expect("an entry function");
    let body = body.split("\n}").next().unwrap_or(body);
    body.lines().filter(|l| what.iter().all(|w| l.contains(w))).count()
}

/// Whether the disassembly has the instructions the translator emits for the
/// form, and the denormal mode asked for; what it has, printed.
fn check_form(p: &Program, form: u32, denorm: Option<&str>) -> bool {
    let mut fits = true;
    let mode = p.text.contains("\"fp32-denorm-mode\"");
    match denorm {
        None if mode => {
            println!("  {}: a denormal mode the translator does not name", p.name);
            fits = false;
        }
        Some(m) if !p.text.contains(&format!("\"fp32-denorm-mode\"=\"{m}\"")) => {
            println!("  {}: not in mode {m}", p.name);
            fits = false;
        }
        _ => {}
    }
    let shape = [
        ("fmul", count(p, &[" = fmul "])),
        ("fast-math flags", count(p, &[" fast "])),
        ("fcmp oeq", count(p, &[" = fcmp ", "oeq"])),
        ("or i1", count(p, &[" = or i1 "])),
        ("float select", count(p, &["select i1", ", float "])),
        ("FAbs", count(p, &["@dx.op.unary.f32(i32 6,"])),
        ("FMin", count(p, &["@dx.op.binary.f32(i32 36,"])),
        ("UMax", count(p, &["@dx.op.binary.i32(i32 39,"])),
        ("UMin", count(p, &["@dx.op.binary.i32(i32 40,"])),
        ("integer select", count(p, &["select i1", ", i32 "])),
        ("icmp ult", count(p, &[" = icmp ult "])),
        ("UAddc", count(p, &["@dx.op.binaryWithCarry"])),
    ];
    let get = |k: &str| shape.iter().find(|(n, _)| *n == k).map_or(0, |s| s.1);
    let legacy_two_tests: &[(&str, usize)] =
        &[("fmul", 1), ("fcmp oeq", 2), ("or i1", 1), ("float select", 1), ("FAbs", 0), ("FMin", 0)];
    let legacy_min: &[(&str, usize)] = &[("fmul", 1), ("fcmp oeq", 1), ("or i1", 0), ("float select", 1), ("FAbs", 2), ("FMin", 1)];
    let wanted: &[(&str, usize)] = match form {
        LEGACY_TWO_TESTS => legacy_two_tests,
        LEGACY_MIN => legacy_min,
        WRAP_SELECT => &[("UMax", 0), ("integer select", 1), ("icmp ult", 1), ("UAddc", 0)],
        WRAP_MAX => &[("UMax", 1), ("integer select", 0)],
        CLAMPED => &[("UMin", 1)],
        UNCLAMPED => &[("UMin", 0)],
        _ => &[],
    };
    for &(k, n) in wanted.iter().chain(&[("fast-math flags", 0)]) {
        if get(k) != n {
            println!("  {}: {} {k}, not {n}", p.name, get(k));
            fits = false;
        }
    }
    println!(
        "  {}: {}",
        p.name,
        shape.iter().filter(|s| s.1 != 0).map(|(n, c)| format!("{n} {c}")).collect::<Vec<_>>().join(", ")
    );
    if !fits {
        println!("{}", p.text);
    }
    fits
}

/// The f32 values whose every pair is tried: zeros, denormals (the least,
/// the greatest and some between), the least normals, small normals whose
/// products leave the normal range, ones, the greatest finite value,
/// infinities, and quiet and signalling NaNs with several payloads, each of
/// both signs.
fn special_floats() -> Vec<u32> {
    let magnitudes = [
        0x0000_0000u32,
        0x0000_0001,
        0x0000_0002,
        0x0000_0400,
        0x0040_0000,
        0x007f_fffe,
        0x007f_ffff,
        0x0080_0000,
        0x0080_0001,
        0x1f80_0000,
        0x2000_0000,
        0x3f00_0000,
        0x3f7f_ffff,
        0x3f80_0000,
        0x7f7f_ffff,
        0x7f80_0000,
        0x7fc0_0000,
        0x7fc0_0001,
        0x7fd5_5555,
        0x7fff_ffff,
        0x7f80_0001,
        0x7f80_0002,
        0x7fa0_0000,
        0x7fbf_ffff,
    ];
    magnitudes.iter().flat_map(|&m| [m, m | 0x8000_0000]).collect()
}

/// Words for the integer forms: zero, small ones, the edges of the 2 GiB
/// clamp and of the sign, and the top of the range.
fn special_words() -> Vec<u32> {
    vec![
        0, 1, 2, 3, 4, 0x3f, 0x40, 479, 480, 481, 0x1000, 0x7fff_ffbf, 0x7fff_ffc0, 0x7fff_ffc1, 0x7fff_ffff, 0x8000_0000,
        0x8000_0001, 0xdead_beef, 0xffff_fe1f, 0xffff_fe20, 0xffff_fe21, 0xffff_ffbf, 0xffff_ffc0, 0xffff_fffc, 0xffff_fffe,
        0xffff_ffff,
    ]
}

/// Xorshift with a fixed start: the same pairs on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A float across every exponent alike (zeros and denormals, normals,
    /// infinities and NaNs), or one of `special` one time in eight.
    fn float(&mut self, special: &[u32]) -> u32 {
        let r = self.next();
        if r.is_multiple_of(8) {
            return special[(r >> 8) as usize % special.len()];
        }
        let sign = (r >> 3 & 1) as u32;
        let exponent = (r >> 4 & 0xff) as u32;
        let mantissa = (r >> 12) as u32 & 0x7f_ffff;
        sign << 31 | exponent << 23 | mantissa
    }
}

/// Every ordered pair of `special`, then `RANDOM_PAIRS` pairs made by `make`,
/// then the first pairs again up to a whole number of groups.
fn pairs(special: &[u32], mut make: impl FnMut() -> (u32, u32)) -> Vec<u32> {
    let mut v = Vec::with_capacity(2 * (special.len() * special.len() + RANDOM_PAIRS + GROUP));
    for &a in special {
        for &b in special {
            v.extend([a, b]);
        }
    }
    for _ in 0..RANDOM_PAIRS {
        let (a, b) = make();
        v.extend([a, b]);
    }
    let mut again = 0;
    while v.len() / 2 % GROUP != 0 {
        v.extend([v[again], v[again + 1]]);
        again += 2;
    }
    v
}

/// The adapter under test: the one whose name contains
/// `VICITY_EXACT_ADAPTER`, else the hardware adapter with the most memory of
/// its own.
fn adapter() -> (IDXGIAdapter1, String) {
    let wanted = std::env::var("VICITY_EXACT_ADAPTER").ok();
    // SAFETY: plain DXGI enumeration with valid out values.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let mut best: Option<(IDXGIAdapter1, String, usize)> = None;
        let mut i = 0;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let d = a.GetDesc1().unwrap();
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
            let name = String::from_utf16_lossy(&d.Description[..end]);
            let version = a.CheckInterfaceSupport(&IDXGIDevice::IID).map_or_else(
                |_| "?".to_owned(),
                |v| format!("{}.{}.{}.{}", v >> 48 & 0xffff, v >> 32 & 0xffff, v >> 16 & 0xffff, v & 0xffff),
            );
            let label = format!("{name} (vendor {:#06x}, device {:#06x}, driver {version})", d.VendorId, d.DeviceId);
            let fits = wanted.as_deref().is_none_or(|w| name.contains(w));
            if fits && best.as_ref().is_none_or(|b| d.DedicatedVideoMemory > b.2) {
                best = Some((a, label, d.DedicatedVideoMemory));
            }
        }
        let (a, label, _) = best.expect("a hardware adapter (VICITY_EXACT_ADAPTER)");
        (a, label)
    }
}

/// `D3D12\D3D12Core.dll` beside this program, copied (with the debug layer
/// of the same version) from `VICITY_AGILITY_DIR` when that is set; before
/// any D3D12 call, as the loader looks for it at the first. Checks first that
/// this program exports what the loader reads.
fn agility_beside() -> PathBuf {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // SAFETY: this program's own module and null-terminated names.
    let exported = |name: &[u8]| unsafe { GetProcAddress(GetModuleHandleW(std::ptr::null()), name.as_ptr()).is_some() };
    assert!(
        exported(b"D3D12SDKVersion\0") && exported(b"D3D12SDKPath\0"),
        "this program does not export D3D12SDKVersion and D3D12SDKPath"
    );
    let dir = std::env::current_exe().unwrap().parent().unwrap().join("D3D12");
    let core = dir.join("D3D12Core.dll");
    if let Some(from) = std::env::var_os("VICITY_AGILITY_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&dir).unwrap();
        for file in ["D3D12Core.dll", "d3d12SDKLayers.dll"] {
            let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
            // A copy of the same size is left as it is (another test may have it loaded).
            if from.join(file).exists() && size(&from.join(file)) != size(&dir.join(file)) {
                std::fs::copy(from.join(file), dir.join(file)).unwrap();
            }
        }
    }
    assert!(core.exists(), "no {} (set VICITY_AGILITY_DIR to the game's bin\\D3D12)", core.display());
    core
}

/// The file `D3D12Core.dll` was loaded from in this process.
fn loaded_core() -> String {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let name: Vec<u16> = "D3D12Core.dll\0".encode_utf16().collect();
    let mut path = [0u16; 1024];
    // SAFETY: a null-terminated name and a buffer of the length given.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        assert!(!module.is_null(), "D3D12Core.dll is not loaded");
        let n = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
        String::from_utf16_lossy(&path[..n])
    }
}

/// A buffer of `bytes` in the PC's memory, written back by the CPU's cache
/// (so read and written by the CPU directly) and open to the card's
/// unordered access; its mapping.
fn shared_buffer(device: &ID3D12Device, bytes: usize) -> (ID3D12Resource, *mut u8) {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut b: Option<ID3D12Resource> = None;
    let mut p = std::ptr::null_mut();
    // SAFETY: a plain buffer and its whole mapping.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut b).unwrap();
        let b = b.unwrap();
        b.Map(0, None, Some(&mut p)).unwrap();
        (b, p.cast())
    }
}

/// The card, its queue and the two buffers the programs use.
struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    done: u64,
    input: (ID3D12Resource, *mut u8),
    output: (ID3D12Resource, *mut u8),
    capacity: usize,
    out_dir: Option<PathBuf>,
}

impl Card {
    /// Writes the pairs `words` (two words a pair) for the next runs.
    fn load(&mut self, words: &[u32]) {
        assert!(words.len() / 2 <= self.capacity);
        // SAFETY: within the mapping, which no run reads meanwhile.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), self.input.1.cast::<u32>(), words.len()) };
    }

    /// `p` run over the first `n` pairs: its result word for each.
    fn run(&mut self, p: &Program, n: usize) -> Vec<u32> {
        // SAFETY: a pipeline from DXC's validated container with its own
        // root signature; buffers alive and large enough for `n` pairs; the
        // results read only after the fence says the work is done.
        unsafe {
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, &p.dxil).unwrap();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: p.dxil.as_ptr().cast(), BytecodeLength: p.dxil.len() },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&desc).unwrap();
            drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
            if let Some(dir) = &self.out_dir
                && let Ok(blob) = pso.GetCachedBlob()
            {
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                std::fs::write(dir.join(format!("{}.blob", p.name)), bytes).unwrap();
            }
            let alloc: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(0, self.input.0.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(1, self.output.0.GetGPUVirtualAddress());
            assert_eq!(n % GROUP, 0, "{}: pairs for whole groups only", p.name);
            let mut base = 0;
            while base < n {
                list.SetComputeRoot32BitConstant(2, base as u32, 0);
                let groups = ((n - base) / GROUP).min(MOST_GROUPS);
                list.Dispatch(groups as u32, 1, 1);
                base += groups * GROUP;
            }
            list.Close().unwrap();
            // A slot no thread wrote differs between two runs in a row.
            std::ptr::write_bytes(self.output.1, if self.done.is_multiple_of(2) { 0x5a } else { 0xa5 }, n * 4);
            self.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            self.done += 1;
            self.queue.Signal(&self.fence, self.done).unwrap();
            let start = std::time::Instant::now();
            while self.fence.GetCompletedValue() < self.done {
                if let Err(e) = self.device.GetDeviceRemovedReason() {
                    panic!("{}: the device was removed: {e}", p.name);
                }
                assert!(start.elapsed().as_secs() < 120, "{}: no end after two minutes", p.name);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            std::slice::from_raw_parts(self.output.1.cast::<u32>(), n).to_vec()
        }
    }
}

/// Where `x` and `y` differ, with the pair of each: the count and the first few.
fn compare(what: &str, pairs: &[u32], x: &[u32], y: &[u32]) -> usize {
    let mut n = 0;
    for i in 0..x.len() {
        if x[i] != y[i] {
            if n < 12 {
                println!(
                    "  DIFFERENT {what}: a {:#010x} b {:#010x}: {:#010x} against {:#010x}",
                    pairs[2 * i],
                    pairs[2 * i + 1],
                    x[i],
                    y[i]
                );
            }
            n += 1;
        }
    }
    println!("{what}: {} pairs, {n} different", x.len());
    n
}

fn is_nan(x: u32) -> bool {
    x & 0x7f80_0000 == 0x7f80_0000 && x & 0x7f_ffff != 0
}

#[test]
#[ignore = "requires the card under test, DXC (DXC) and the game's Agility runtime (VICITY_AGILITY_DIR)"]
fn exact_forms_give_the_same_bits_on_the_card() {
    let core = agility_beside();
    let (adapter, label) = adapter();
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a device on the chosen adapter with a live out value.
    unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
    let device = device.unwrap();
    let loaded = loaded_core();
    println!("adapter: {label}");
    println!("D3D12Core.dll: {loaded} ({} bytes)", std::fs::metadata(&core).map_or(0, |m| m.len()));
    // The loader may name the folder as the export does (`deps\.\D3D12\`).
    assert!(
        std::fs::canonicalize(&loaded).ok() == std::fs::canonicalize(&core).ok(),
        "the runtime is not the Agility SDK's beside the program ({})",
        core.display()
    );

    let work = std::env::temp_dir().join(format!("vicity-exact-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let out_dir = std::env::var_os("VICITY_EXACT_OUT").map(PathBuf::from);
    if let Some(d) = &out_dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let floats = special_floats();
    let words = special_words();
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    let float_pairs = pairs(&floats, || (rng.float(&floats), rng.float(&floats)));
    let word_pairs = pairs(&words, || {
        let r = rng.next();
        (r as u32, (r >> 32) as u32)
    });
    let capacity = float_pairs.len().max(word_pairs.len()) / 2;
    // SAFETY: a queue and a fence of a live device.
    let (queue, fence) = unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        (queue, fence)
    };
    let mut card = Card {
        input: shared_buffer(&device, capacity * 8),
        output: shared_buffer(&device, capacity * 4),
        device,
        queue,
        fence,
        done: 0,
        capacity,
        out_dir: out_dir.clone(),
    };
    let mut misfits = Vec::new();
    let mut build = |form: u32, denorm: Option<&str>| {
        let p = compile(&work, form, denorm);
        if !check_form(&p, form, denorm) {
            misfits.push(p.name.clone());
        }
        if let Some(d) = &out_dir {
            std::fs::write(d.join(format!("{}.dxil", p.name)), &p.dxil).unwrap();
            std::fs::write(d.join(format!("{}.ll", p.name)), &p.text).unwrap();
        }
        p
    };

    let mut nan_rule_broken = Vec::new();
    let mut different = 0;
    let mut pairs_compared = 0;
    let n = float_pairs.len() / 2;
    let specials = floats.len() * floats.len();
    println!("legacy multiply: {specials} pairs of {} special values and {RANDOM_PAIRS} random pairs, {n} in all", floats.len());
    let kinds: [(&str, fn(u32) -> bool); 4] = [
        ("a NaN", is_nan),
        ("a signalling NaN", |x| is_nan(x) && x & 0x40_0000 == 0),
        ("a denormal", |x| x & 0x7f80_0000 == 0 && x & 0x7f_ffff != 0),
        ("a zero", |x| x & 0x7fff_ffff == 0),
    ];
    for (kind, is) in kinds {
        let k = float_pairs.chunks(2).filter(|ab| is(ab[0]) || is(ab[1])).count();
        println!("  pairs with {kind} source: {k}");
    }
    card.load(&float_pairs);
    for denorm in [None, Some("preserve"), Some("ftz")] {
        let mode = denorm.unwrap_or("default (none named, as the translator)");
        println!("mode {mode}:");
        let programs: Vec<Program> =
            [LEGACY_TWO_TESTS, LEGACY_MIN, PRODUCT, A_IS_ZERO, MIN_OF_MAGNITUDES].into_iter().map(|f| build(f, denorm)).collect();
        let results: Vec<Vec<u32>> = programs.iter().map(|p| card.run(p, n)).collect();
        let (two_tests, min_test, product, a_zero, least) = (&results[0], &results[1], &results[2], &results[3], &results[4]);
        different += compare(&format!("legacy multiply, mode {mode}, two tests against the minimum"), &float_pairs, two_tests, min_test);
        pairs_compared += n;
        // What the mode does, read from the special pairs.
        let at = |a: u32, b: u32| {
            floats.iter().position(|&x| x == a).unwrap() * floats.len() + floats.iter().position(|&x| x == b).unwrap()
        };
        println!(
            "  least denormal == 0: {}; least normal x 0.5 = {:#010x}; least denormal x 1 = {:#010x}; greatest denormal x 1 = {:#010x}",
            a_zero[at(1, 0x3f80_0000)] == 1,
            product[at(0x0080_0000, 0x3f00_0000)],
            product[at(1, 0x3f80_0000)],
            product[at(0x007f_ffff, 0x3f80_0000)]
        );
        // The card's products against the CPU's (IEEE, denormals kept), NaNs counted alike whatever
        // their bits; a product that differs where a source or the CPU's product is a denormal,
        // counted apart.
        let (mut same, mut nan_bits, mut by_denormal, mut other) = (0usize, 0usize, 0usize, 0usize);
        let denormal = |x: u32| x & 0x7f80_0000 == 0 && x & 0x7f_ffff != 0;
        for i in 0..n {
            let (a, b) = (float_pairs[2 * i], float_pairs[2 * i + 1]);
            let want = (f32::from_bits(a) * f32::from_bits(b)).to_bits();
            if product[i] == want {
                same += 1;
            } else if is_nan(product[i]) && is_nan(want) {
                nan_bits += 1;
            } else if denormal(a) || denormal(b) || denormal(want) {
                by_denormal += 1;
            } else {
                other += 1;
            }
        }
        println!(
            "  product against the CPU: {same} the same bits, {nan_bits} NaNs of other bits, {by_denormal} other with a denormal, {other} other"
        );
        // FMin of a NaN and a number gives the number (D3D's rule), on every special pair.
        let (mut nan_pairs, mut number_given) = (0, 0);
        for i in 0..specials {
            let (a, b) = (float_pairs[2 * i], float_pairs[2 * i + 1]);
            if is_nan(a) != is_nan(b) {
                nan_pairs += 1;
                let number = if is_nan(a) { b } else { a } & 0x7fff_ffff;
                let flushed = if number < 0x0080_0000 { 0 } else { number };
                if least[i] == number || least[i] == flushed {
                    number_given += 1;
                }
            }
        }
        println!("  FMin(|NaN|, |x|) = |x| for {number_given} of {nan_pairs} special pairs with one NaN");
        if number_given != nan_pairs {
            nan_rule_broken.push(mode);
        }
    }

    let n = word_pairs.len() / 2;
    println!("integer forms: {} pairs of {} special words and {RANDOM_PAIRS} random pairs, {n} in all", words.len() * words.len(), words.len());
    card.load(&word_pairs);
    let integer_forms: [(u32, u32, &str, fn(u32, u32) -> u32); 2] = [
        (WRAP_SELECT, WRAP_MAX, "wrap guard", |off, shift| off.max(off.wrapping_add(shift))),
        (CLAMPED, UNCLAMPED, "table offset clamp", |x, _| (x.wrapping_add(480) >> 5) << 2),
    ];
    for (old, new, what, reference) in integer_forms {
        let (po, pn) = (build(old, None), build(new, None));
        let (ro, rn) = (card.run(&po, n), card.run(&pn, n));
        let want: Vec<u32> = (0..n).map(|i| reference(word_pairs[2 * i], word_pairs[2 * i + 1])).collect();
        different += compare(&format!("{what}, old form against new form"), &word_pairs, &ro, &rn);
        different += compare(&format!("{what}, old form against the CPU"), &word_pairs, &ro, &want);
        pairs_compared += n;
    }
    let _ = std::fs::remove_dir_all(&work);
    println!("all: {pairs_compared} pairs of old and new forms compared, {different} differences");
    assert!(misfits.is_empty(), "programs not of the translator's form: {misfits:?}");
    assert!(nan_rule_broken.is_empty(), "FMin of a NaN and a number did not give the number in mode {nan_rule_broken:?}");
    assert_eq!(different, 0, "the forms gave different bits");
}
