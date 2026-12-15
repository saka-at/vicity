//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut d3d12ma = cc::Build::new();
    d3d12ma
        .cpp(true)
        .std("c++17")
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false);
    // C++ exceptions unwound (`/EHsc`): the shim's cache catches an insert that throws, and MSVC
    // unwinds none by default (its warning C4530, which `-W0` hides). D3D12 Memory Allocator's
    // sources are built so as well.
    if d3d12ma.get_compiler().is_like_msvc() {
        d3d12ma.flag("-EHsc");
    }
    d3d12ma.compile("vicity_d3d12ma");
    cc::Build::new()
        .file("d3d12ma/seh_guard.c")
        .warnings(false)
        .compile("vicity_seh_guard");
}
