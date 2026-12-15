//! ViCity launcher: a window over the install's `vicity.ini` that prepares and
//! starts the game itself (`start`, a port of `vicity.ps1`'s Play).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Keep the game backend and its commands out of the macOS design preview.
#[cfg(not(target_os = "macos"))]
include!("backend.rs");

#[cfg(target_os = "macos")]
fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .append_invoke_initialization_script(";window.__VICITY_PREVIEW__ = true;")
        .run(tauri::generate_context!())
        .expect("could not start the ViCity preview"); // i18n-ignore: macOS design preview only, never shown to players
}
