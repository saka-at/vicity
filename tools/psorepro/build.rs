//! The D3D12 loader reads two data exports of the program and loads the Agility SDK's runtime from the
//! path they name, as for `vicity-engine` (`apps/vicity/build.rs`): the pipelines are made through the
//! same runtime the game uses. `D3D12\` beside the program holds `D3D12Core.dll` of that version.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        println!("cargo:rustc-link-arg-bins=/NOIMPLIB");
        println!("cargo:rustc-link-arg-bins=/NOEXP");
    }
}
